//! Tray icon on Windows and macOS. Both want it on the main thread, with an event loop.

use crate::window::Window;
use notifier_core::view;
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::WindowId;

pub enum Msg {
    State(usize, Option<String>),
    Toggle,
    Menu(MenuEvent),
}

struct App {
    window: Window,
    tray: Option<TrayIcon>,
    toggle: MenuItem,
    quit: MenuItem,
    proxy: EventLoopProxy<Msg>,
    active: bool,
}

/// 44 x 44 pixels. macOS colours it like the menu bar; Windows shows this blue, which stands
/// out on light and dark taskbars.
fn icon(active: bool) -> Icon {
    let alpha: &[u8] = if active { include_bytes!("bell-active.a8") } else { include_bytes!("bell.a8") };
    let rgba = alpha.iter().flat_map(|a| [0x2f, 0x8f, 0xd0, *a]).collect();
    Icon::from_rgba(rgba, 44, 44).expect("the icon has the wrong size")
}

fn set_icon(tray: &TrayIcon, active: bool) {
    #[cfg(target_os = "macos")]
    let _ = tray.set_icon_templated(Some(icon(active)));
    #[cfg(windows)]
    let _ = tray.set_icon(Some(icon(active)));
}

/// Runs until the user quits. `work` gets a way to report the state.
pub fn run(work: impl FnOnce(EventLoopProxy<Msg>) + Send + 'static) -> anyhow::Result<()> {
    let mut builder = EventLoop::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let events = builder.build()?;
    let proxy = events.create_proxy();
    let p = proxy.clone();
    std::thread::spawn(move || work(p));
    let mut app = App {
        window: Window::default(),
        tray: None,
        toggle: MenuItem::new("Open or close tasks", true, None),
        quit: MenuItem::new("Quit", true, None),
        proxy,
        active: false,
    };
    Ok(events.run_app(&mut app)?)
}

impl App {
    fn create(&mut self) -> anyhow::Result<TrayIcon> {
        let (click, menu_event) = (self.proxy.clone(), self.proxy.clone());
        TrayIconEvent::set_event_handler(Some(move |e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                let _ = click.send_event(Msg::Toggle);
            }
        }));
        MenuEvent::set_event_handler(Some(Arc::new(move |e| {
            let _ = menu_event.send_event(Msg::Menu(e));
        })));
        let menu = Menu::new();
        menu.append_items(&[&self.toggle, &self.quit])?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Notifier")
            .with_icon(icon(false))
            .build()?;
        set_icon(&tray, false);
        Ok(tray)
    }
}

impl ApplicationHandler<Msg> for App {
    fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
        if cause == StartCause::Init {
            match self.create() {
                Ok(t) => self.tray = Some(t),
                Err(e) => eprintln!("no tray icon: {e:#}"),
            }
        }
    }

    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn user_event(&mut self, _: &ActiveEventLoop, msg: Msg) {
        match msg {
            Msg::Toggle => self.window.toggle(),
            Msg::Menu(e) if e.id == *self.toggle.id() => self.window.toggle(),
            Msg::Menu(e) if e.id == *self.quit.id() => std::process::exit(0),
            Msg::Menu(_) => {}
            Msg::State(needs, problem) => {
                self.window.is_open();
                let active = needs > 0 || problem.is_some();
                let Some(tray) = &self.tray else { return };
                let _ = tray.set_tooltip(Some(format!("Notifier: {}", problem.unwrap_or_else(|| view::headline(needs)))));
                if active != self.active {
                    self.active = active;
                    set_icon(tray, active);
                }
            }
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}
