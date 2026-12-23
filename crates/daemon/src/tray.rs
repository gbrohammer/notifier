//! Icon in the system tray. A click opens or closes the window.

use ksni::blocking::{Handle, TrayMethods};
use notifier_core::view;
use std::process::{Child, Command, Stdio};

pub struct Tray {
    needs: usize,
    /// The window is its own program, so its memory is free while it is closed.
    window: Option<Child>,
}

impl Tray {
    fn window_open(&mut self) -> bool {
        let open = self.window.as_mut().is_some_and(|w| matches!(w.try_wait(), Ok(None)));
        if !open {
            self.window = None;
        }
        open
    }

    fn toggle(&mut self) {
        if self.window_open() {
            if let Some(mut w) = self.window.take() {
                let _ = w.kill();
                let _ = w.wait();
            }
            return;
        }
        let started = std::env::current_exe().and_then(|exe| {
            Command::new(exe.with_file_name("notifier-ui")).stdin(Stdio::null()).spawn()
        });
        match started {
            Ok(w) => self.window = Some(w),
            Err(e) => eprintln!("could not open the window: {e}"),
        }
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "notifier".into()
    }

    fn title(&self) -> String {
        "Notifier".into()
    }

    fn icon_name(&self) -> String {
        if self.needs > 0 { "notification-active-symbolic" } else { "notification-inactive-symbolic" }.into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Notifier".into(), description: view::headline(self.needs), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.toggle();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: "Open or close tasks".into(),
                activate: Box::new(|t: &mut Tray| t.toggle()),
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
    match (Tray { needs: 0, window: None }).assume_sni_available(true).spawn() {
        Ok(handle) => Some(handle),
        Err(e) => {
            eprintln!("no tray icon: {e}");
            None
        }
    }
}

pub fn update(handle: &Handle<Tray>, needs: usize) {
    handle.update(|t| {
        t.window_open();
        t.needs = needs;
    });
}
