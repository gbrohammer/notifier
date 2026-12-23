use notifier_core::model::Status;
use notifier_core::store::Store;
use notify_rust::{Notification, Timeout};

/// A desktop popup, optionally about one task.
pub struct Popup {
    task: Option<(i64, String)>,
    title: String,
    body: String,
    brief: bool,
}

impl Popup {
    pub fn info(title: &str, body: &str) -> Popup {
        Popup { task: None, title: title.into(), body: body.into(), brief: true }
    }

    pub fn task(id: i64, title: &str, body: &str, url: &str) -> Popup {
        Popup { task: Some((id, url.into())), title: title.into(), body: body.into(), brief: false }
    }

    /// Disappears by itself after a few seconds.
    pub fn brief(mut self) -> Popup {
        self.brief = true;
        self
    }

    pub fn show(self) {
        let mut n = Notification::new();
        n.appname("Notifier").summary(&self.title).body(&escape(&self.body));
        n.icon("preferences-desktop-notification");
        if let Some((_, url)) = &self.task {
            if !self.brief {
                // Stays on screen until dealt with, so that it cannot be missed.
                n.timeout(Timeout::Never);
            }
            if !url.is_empty() {
                n.action("default", "Open").action("open", "Open");
            }
            if !self.brief {
                n.action("snooze", "Snooze…").action("done", "Done");
            }
        }
        let handle = match n.show() {
            Ok(h) => h,
            Err(e) => return eprintln!("could not show a popup: {e}"),
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some((id, url)) = self.task {
            // Waits for a click; ends when the popup closes.
            let wait = move || {
                handle.wait_for_action(|action| {
                    if let Err(e) = act(action, id, &url) {
                        eprintln!("popup action {action}: {e:#}");
                    }
                })
            };
            if let Err(e) = std::thread::Builder::new().stack_size(512 * 1024).spawn(wait) {
                eprintln!("popup buttons will not work: {e}");
            }
        }
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let _ = handle;
    }
}

fn act(action: &str, id: i64, url: &str) -> anyhow::Result<()> {
    let now = notifier_core::now();
    match action {
        "default" | "open" => {
            Store::open_default()?.mark_read(id)?;
            notifier_core::open_url(url)?;
        }
        "snooze" => {
            ask_how_long(id)?;
        }
        "done" => {
            Store::open_default()?.set_status(id, Status::Done, now)?;
        }
        _ => {}
    }
    Ok(())
}

/// A second popup with the snooze choices as buttons.
#[cfg(all(unix, not(target_os = "macos")))]
fn ask_how_long(id: i64) -> anyhow::Result<()> {
    let title = Store::open_default()?.task(id)?.title;
    let choices = notifier_core::when::snooze_choices_now();
    let mut n = Notification::new();
    n.appname("Notifier").summary("Snooze for how long?").body(&escape(&title)).timeout(Timeout::Never);
    n.icon("preferences-desktop-notification");
    for (i, (label, _)) in choices.iter().enumerate() {
        n.action(&i.to_string(), label);
    }
    let mut picked = None;
    n.show()?.wait_for_action(|a| picked = a.parse::<usize>().ok());
    if let Some((_, until)) = picked.and_then(|i| choices.get(i)) {
        Store::open_default()?.snooze(id, *until)?;
    }
    Ok(())
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn ask_how_long(_: i64) -> anyhow::Result<()> {
    Ok(())
}

/// Popups accept simple markup, and the text comes from other people.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
