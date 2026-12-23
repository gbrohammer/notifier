use notifier_core::{config::Config, done, model::Status, store::Store};
use notify_rust::{Notification, Timeout};

#[cfg(windows)]
const APP_ID: &str = "GBrohammer.Notifier";

/// Linux wants the click on the popup itself declared; elsewhere it would be a second button.
const DEFAULT_ACTION: bool = cfg!(target_os = "linux");

/// Give popups the app's name.
pub fn register() {
    #[cfg(windows)]
    {
        let key = format!(r"HKCU\Software\Classes\AppUserModelId\{APP_ID}");
        let mut c = notifier_core::tools::command("reg");
        c.args(["add", &key, "/v", "DisplayName", "/d", "Notifier", "/f"]);
        if let Err(e) = c.output() {
            eprintln!("popups will not carry the app's name: {e}");
        }
    }
    #[cfg(target_os = "macos")]
    if let Err(e) = notify_rust::set_application("io.github.gbrohammer.notifier") {
        eprintln!("popups will not carry the app's name: {e}");
    }
}

/// A desktop popup, optionally about one task.
pub struct Popup {
    task: Option<(i64, String)>,
    title: String,
    body: String,
    brief: bool,
    /// Offer to open the tools page.
    setup: bool,
    /// Offer to answer in the window.
    answer: bool,
    /// Offer to install a new version.
    update: bool,
    /// Offer to show what changed in this version.
    news: bool,
}

impl Popup {
    pub fn info(title: &str, body: &str) -> Popup {
        Popup { task: None, title: title.into(), body: body.into(), brief: true, setup: false, answer: false, update: false, news: false }
    }

    pub fn task(id: i64, title: &str, body: &str, url: &str) -> Popup {
        Popup { task: Some((id, url.into())), title: title.into(), body: body.into(), brief: false, setup: false, answer: false, update: false, news: false }
    }

    pub fn setup(title: &str, body: &str) -> Popup {
        Popup { brief: false, setup: true, ..Popup::info(title, body) }
    }

    pub fn update(version: &str) -> Popup {
        Popup { brief: false, update: true, ..Popup::info(&format!("Notifier {version} is available"), "The update takes a few seconds.") }
    }

    pub fn updated(version: &str) -> Popup {
        Popup { news: true, ..Popup::info("Notifier is up to date", &format!("Now running version {version}.")) }
    }

    /// A question from Claude. A click opens the task in the window, where it can be answered.
    pub fn question(id: i64, question: &str, heading: &str) -> Popup {
        Popup { answer: true, ..Popup::task(id, question, heading, "") }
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
        #[cfg(windows)]
        n.app_id(APP_ID);
        if let Some((_, url)) = &self.task {
            if !self.brief {
                // Stays on screen until dealt with, so that it cannot be missed.
                n.timeout(Timeout::Never);
            }
            if self.answer {
                if DEFAULT_ACTION {
                    n.action("default", "Answer");
                }
                n.action("answer", "Answer");
            }
            if !url.is_empty() {
                if DEFAULT_ACTION {
                    n.action("default", "Open");
                }
                n.action("open", "Open");
            }
            if !self.brief {
                n.action("snooze", "Snooze…").action("done", "Done");
            }
        }
        if self.setup {
            if DEFAULT_ACTION {
                n.action("default", "Fix");
            }
            n.timeout(Timeout::Never).action("setup", "Fix");
        }
        if self.update {
            if DEFAULT_ACTION {
                n.action("default", "Update");
            }
            n.timeout(Timeout::Never).action("update", "Update");
        }
        if self.news {
            if DEFAULT_ACTION {
                n.action("default", "What's new");
            }
            n.action("news", "What's new");
        }
        let handle = match n.show() {
            Ok(h) => h,
            Err(e) => return eprintln!("could not show a popup: {e}"),
        };
        if self.setup || self.update || self.news || self.task.is_some() {
            let (setup, answer, update, news) = (self.setup, self.answer, self.update, self.news);
            let (id, url) = self.task.unwrap_or_default();
            // Waits for a click; ends when the popup closes.
            let wait = move || {
                handle.wait_for_action(|action| {
                    let done = match action {
                        "default" | "setup" if setup => open_setup(),
                        // The background program sees this within seconds.
                        "default" | "update" if update => Store::open_default().and_then(|s| s.set_state("update_now", "install")),
                        "default" | "news" if news => notifier_core::open_url(&notifier_core::update::notes_page()),
                        "default" | "answer" if answer => open_task(id),
                        _ => act(action, id, &url),
                    };
                    if let Err(e) = done {
                        eprintln!("popup action {action}: {e:#}");
                    }
                })
            };
            if let Err(e) = std::thread::Builder::new().stack_size(512 * 1024).spawn(wait) {
                eprintln!("popup buttons will not work: {e}");
            }
        }
    }
}

/// Show the tools page. If the window is open already, its top line leads there.
fn open_setup() -> anyhow::Result<()> {
    crate::window::start(&["--setup"])?.wait()?;
    Ok(())
}

fn open_task(id: i64) -> anyhow::Result<()> {
    crate::window::start(&["--task", &id.to_string()])?.wait()?;
    Ok(())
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
            let mut store = Store::open_default()?;
            if done::form(done::PROVIDERS, &store, &Config::load()?, id)?.is_none() {
                store.set_status(id, Status::Done, now)?;
                return Ok(());
            }
            // An open window sees this too.
            store.set_state("ask_done", &id.to_string())?;
            crate::window::start(&[])?.wait()?;
        }
        _ => {}
    }
    Ok(())
}

/// A second popup with the snooze choices as buttons.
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

/// Popups accept simple markup, and the text comes from other people.
fn escape(s: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        return s.into();
    }
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
