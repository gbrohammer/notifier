//! Icon in the system tray. A click opens or closes the window.

use crate::window::Window;
use ksni::blocking::{Handle, TrayMethods};
use notifier_core::{config, view};
use std::path::Path;

pub struct Tray {
    needs: usize,
    /// Tasks with news that was not looked at.
    unseen: usize,
    /// Something is wrong with one of the tools.
    problem: Option<String>,
    window: Window,
    /// Folder with the icons that are drawn here.
    icons: String,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "notifier".into()
    }

    fn title(&self) -> String {
        "Notifier".into()
    }

    fn icon_theme_path(&self) -> String {
        self.icons.clone()
    }

    fn icon_name(&self) -> String {
        let Some(name) = icon(Path::new(&self.icons), self.needs > 0 || self.problem.is_some(), self.unseen) else {
            // Every desktop has this one.
            return "notification-active-symbolic".into();
        };
        name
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

/// Draw the bell, with the number of tasks with news, and give the name of its file. Panels
/// draw a separate badge tiny or cut off, so the number is part of the picture. The bell takes
/// the colour of the panel.
fn icon(folder: &Path, active: bool, unseen: usize) -> Option<String> {
    let label = if unseen > 9 { "9+".into() } else { unseen.to_string() };
    let name = match (unseen, active) {
        (0, false) => "notifier-tray-quiet".into(),
        (0, true) => "notifier-tray-active".into(),
        _ => format!("notifier-tray-{}", unseen.min(10)),
    };
    let more = match (unseen, active) {
        (0, false) => String::new(),
        (0, true) => r#"<path d="M3.5 7.5C3.6 5.6 4.4 4 5.8 2.8M18.5 7.5C18.4 5.6 17.6 4 16.2 2.8" class="ColorScheme-Text" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>"#.into(),
        _ => format!(
            r##"<circle cx="15" cy="15" r="7" fill="#d12c24"/><text x="15" y="{}" text-anchor="middle" font-family="sans-serif" font-weight="bold" font-size="{}" fill="#ffffff">{label}</text>"##,
            if unseen > 9 { 18.2 } else { 18.9 },
            if unseen > 9 { 9 } else { 11 },
        ),
    };
    // Make room for the number.
    let shift = if unseen > 0 { "translate(-2.5 -1.5)" } else { "translate(0 0)" };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="22" height="22" viewBox="0 0 22 22"><style type="text/css" id="current-color-scheme">.ColorScheme-Text{{color:#dfdfdf;}}</style><path transform="{shift}" d="M11 3C7.9 3 6.3 5.3 6.3 8.3V12.4L4.4 15.3H17.6L15.7 12.4V8.3C15.7 5.3 14.1 3 11 3ZM9.2 17.6A1.9 1.9 0 0 0 12.8 17.6" class="ColorScheme-Text" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" stroke-linecap="round"/>{more}</svg>"##
    );
    let file = folder.join(format!("{name}.svg"));
    if std::fs::read_to_string(&file).ok().as_deref() != Some(&svg) {
        std::fs::create_dir_all(folder).ok()?;
        std::fs::write(&file, svg).ok()?;
    }
    Some(name)
}

pub fn start() -> Option<Handle<Tray>> {
    let icons = config::data_dir().map(|d| d.join("icons").display().to_string()).unwrap_or_default();
    // At login the panel may start later than this service.
    match (Tray { needs: 0, unseen: 0, problem: None, window: Window::default(), icons }).assume_sni_available(true).spawn() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_an_icon_for_each_state() {
        let folder = std::env::temp_dir().join(format!("notifier-icons-{}", std::process::id()));
        let names = [(false, 0), (true, 0), (true, 3), (true, 12)].map(|(a, n)| icon(&folder, a, n).unwrap());
        assert_eq!(names, ["notifier-tray-quiet", "notifier-tray-active", "notifier-tray-3", "notifier-tray-10"]);
        let text = std::fs::read_to_string(folder.join("notifier-tray-10.svg")).unwrap();
        assert!(text.contains(">9+<"));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
