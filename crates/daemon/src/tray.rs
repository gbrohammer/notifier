//! Icon in the system tray. A click opens or closes the window.

use crate::window::Window;
use ksni::blocking::{Handle, TrayMethods};
use notifier_core::view;

pub struct Tray {
    needs: usize,
    /// Something is wrong with one of the tools.
    problem: Option<String>,
    window: Window,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "notifier".into()
    }

    fn title(&self) -> String {
        "Notifier".into()
    }

    fn icon_name(&self) -> String {
        if self.needs > 0 || self.problem.is_some() { "notification-active-symbolic" } else { "notification-inactive-symbolic" }.into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let description = self.problem.clone().unwrap_or_else(|| view::headline(self.needs));
        ksni::ToolTip { title: "Notifier".into(), description, ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.window.toggle();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: "Open or close tasks".into(),
                activate: Box::new(|t: &mut Tray| t.window.toggle()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit until next login".into(),
                activate: Box::new(|_| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub fn start() -> Option<Handle<Tray>> {
    // At login the panel may start later than this service.
    match (Tray { needs: 0, problem: None, window: Window::default() }).assume_sni_available(true).spawn() {
        Ok(handle) => Some(handle),
        Err(e) => {
            eprintln!("no tray icon: {e}");
            None
        }
    }
}

pub fn update(handle: &Handle<Tray>, needs: usize, problem: Option<String>) {
    handle.update(|t| {
        t.window.is_open();
        t.needs = needs;
        t.problem = problem;
    });
}
