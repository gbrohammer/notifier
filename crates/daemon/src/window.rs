//! The task window is its own process, so its memory is free while it is closed.

use std::process::{Child, Command, Stdio};

#[derive(Default)]
pub struct Window(Option<Child>);

impl Window {
    /// Also collects a window that the user has closed.
    pub fn is_open(&mut self) -> bool {
        let open = self.0.as_mut().is_some_and(|w| matches!(w.try_wait(), Ok(None)));
        if !open {
            self.0 = None;
        }
        open
    }

    pub fn toggle(&mut self) {
        if self.is_open() {
            if let Some(mut w) = self.0.take() {
                let _ = w.kill();
                let _ = w.wait();
            }
            return;
        }
        match start(&[]) {
            Ok(w) => self.0 = Some(w),
            Err(e) => eprintln!("could not open the window: {e}"),
        }
    }
}

pub fn start(args: &[&str]) -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?).arg("window").args(args).stdin(Stdio::null()).spawn()
}
