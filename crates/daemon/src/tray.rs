//! Icon in the system tray. A click opens or closes the window.

use crate::badge;
use crate::window::Window;
use ksni::blocking::{Handle, TrayMethods};
use notifier_core::view;

pub struct Tray {
    needs: usize,
    /// Tasks with news that was not looked at.
    unseen: usize,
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

    fn overlay_icon_pixmap(&self) -> Vec<ksni::Icon> {
        let Some(pixels) = badge::pixels(self.unseen) else { return vec![] };
        let data = pixels.iter().flat_map(|[r, g, b, a]| [*a, *r, *g, *b]).collect();
        vec![ksni::Icon { width: badge::SIZE as i32, height: badge::SIZE as i32, data }]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let description = self.problem.clone().unwrap_or_else(|| view::tray_text(self.needs, self.unseen));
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
    match (Tray { needs: 0, unseen: 0, problem: None, window: Window::default() }).assume_sni_available(true).spawn() {
        Ok(handle) => Some(handle),
        Err(e) => {
            eprintln!("no tray icon: {e}");
            None
        }
    }
}

pub fn update(handle: &Handle<Tray>, needs: usize, unseen: usize, problem: Option<String>) {
    handle.update(|t| {
        t.window.is_open();
        t.needs = needs;
        t.unseen = unseen;
        t.problem = problem;
    });
}
