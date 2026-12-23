//! The task window: design A, on the right of the main screen.

use anyhow::{Context, Result};
use notifier_core::model::{Kind, Status};
use notifier_core::store::Store;
use notifier_core::view::{self, Tone};
use notifier_core::{config, now, open_url, when};
use slint::winit_030::{WinitWindowAccessor, winit};
use slint::{ComponentHandle, ModelRc, PhysicalPosition, PhysicalSize, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

slint::include_modules!();

const WIDTH: f64 = 480.0;
const MARGIN: f64 = 12.0;
/// Room for a panel at the bottom or top of the screen.
const PANEL: f64 = 56.0;

struct State {
    store: Store,
    open: Option<i64>,
    show_done: bool,
    /// What is on screen, to redraw only after a change.
    shown: String,
}

fn main() -> Result<()> {
    let store = Store::open_default()?;
    let lock = std::fs::File::create(config::data_dir()?.join("ui.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    select_backend()?;
    let ui = Main::new()?;
    // `notifier-ui --task 3` starts with that task open.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let open = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--task", id] => id.parse().ok(),
        _ => None,
    };
    let state = Rc::new(RefCell::new(State { store, open, show_done: false, shown: String::new() }));
    refresh(&ui, &state);

    // Run something on the state, then show the result or the error.
    let run = {
        let (weak, state) = (ui.as_weak(), state.clone());
        move |f: &dyn Fn(&mut State) -> Result<()>| {
            let Some(ui) = weak.upgrade() else { return };
            let result = f(&mut state.borrow_mut());
            ui.set_problem(result.err().map(|e| format!("{e:#}")).unwrap_or_default().into());
            refresh(&ui, &state);
        }
    };
    let r = run.clone();
    ui.on_add(move |title| r(&|s| if title.trim().is_empty() { Ok(()) } else { s.store.add_task(&title, None, now()).map(drop) }));
    let r = run.clone();
    ui.on_toggle(move |id| {
        r(&|s| {
            let id = i64::from(id);
            // Events count as seen once the task is closed again, so that "new" stays visible
            // while reading.
            if let Some(old) = s.open.take() {
                s.store.mark_read(old)?;
                if old == id {
                    return Ok(());
                }
            }
            s.open = Some(id);
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_act(move |id, what| {
        r(&|s| {
            let id = i64::from(id);
            match what.as_str() {
                "start" => s.store.set_status(id, Status::InProgress, now())?,
                "todo" => s.store.set_status(id, Status::Todo, now())?,
                _ => s.store.set_status(id, Status::Done, now())?,
            };
            if what != "start" {
                s.open = None;
            }
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_snooze(move |id, choice| {
        r(&|s| {
            if let Some((_, until)) = when::snooze_choices_now().get(choice as usize) {
                s.store.snooze(id.into(), *until)?;
                s.open = None;
            }
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_visit(move |id, url| {
        if url.is_empty() {
            return;
        }
        r(&|s| {
            s.store.mark_read(id.into())?;
            let url = url.to_string();
            // Starting a browser can take a while.
            std::thread::spawn(move || open_url(&url).unwrap_or_else(|e| eprintln!("{e:#}")));
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_toggle_done(move || {
        r(&|s| {
            s.show_done = !s.show_done;
            Ok(())
        })
    });
    let end = state.clone();
    ui.on_dismiss(move || {
        let s = end.borrow();
        if let Some(id) = s.open {
            let _ = s.store.mark_read(id);
        }
        let _ = slint::quit_event_loop();
    });

    let timer = Timer::default();
    let weak = ui.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_secs(3), move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui, &state);
        }
    });

    ui.show()?;
    let weak = ui.as_weak();
    slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        if let Ok(window) = ui.window().winit_window().await {
            place(&ui, &window);
            if let Some(file) = std::env::var_os("NOTIFIER_SNAPSHOT") {
                Timer::single_shot(Duration::from_millis(700), move || {
                    if let Err(e) = snapshot(&ui, file.as_ref()) {
                        eprintln!("{e:#}");
                    }
                    let _ = slint::quit_event_loop();
                });
            }
        }
    })
    .context("placing the window")?;
    slint::run_event_loop()?;
    Ok(())
}

fn select_backend() -> Result<()> {
    #[allow(unused_mut)]
    let mut selector = slint::BackendSelector::new();
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some() {
        // Under Wayland a window cannot choose its own position, so go through X11.
        use winit::platform::x11::EventLoopBuilderExtX11;
        let mut events = winit::event_loop::EventLoop::with_user_event();
        events.with_x11();
        selector = selector.with_winit_event_loop_builder(events);
    }
    selector
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(|a| {
            #[cfg(target_os = "linux")]
            {
                // A utility window has no taskbar entry.
                use winit::platform::x11::{WindowAttributesExtX11, WindowType};
                a.with_x11_window_type(vec![WindowType::Utility]).with_name("notifier", "notifier")
            }
            #[cfg(not(target_os = "linux"))]
            a
        })
        .select()?;
    Ok(())
}

/// For development: draw the window to a PPM image, without touching the rest of the screen.
fn snapshot(ui: &Main, file: &std::path::Path) -> Result<()> {
    let at = ui.window().with_winit_window(|w| w.outer_position().ok()).flatten().unwrap_or_default();
    let image = ui.window().take_snapshot()?;
    println!("{}x{} at {},{}", image.width(), image.height(), at.x, at.y);
    let mut out = format!("P6 {} {} 255\n", image.width(), image.height()).into_bytes();
    out.extend(image.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]));
    Ok(std::fs::write(file, out)?)
}

/// Right edge of the main screen, almost full height.
fn place(ui: &Main, window: &winit::window::Window) {
    let Some(m) = window.primary_monitor().or_else(|| window.available_monitors().next()) else { return };
    let scale = window.scale_factor();
    let px = |v: f64| (v * scale).round() as i32;
    let (size, at) = (m.size(), m.position());
    let width = px(WIDTH).min(size.width as i32);
    let height = (size.height as i32 - 2 * px(PANEL)).max(px(300.0));
    ui.window().set_size(PhysicalSize::new(width as u32, height as u32));
    let x = at.x + size.width as i32 - width - px(MARGIN);
    let y = at.y + size.height as i32 - height - px(PANEL);
    ui.window().set_position(PhysicalPosition::new(x, y));
    window.focus_window();
}

fn refresh(ui: &Main, state: &RefCell<State>) {
    let mut s = state.borrow_mut();
    match rows(&s) {
        Err(e) => ui.set_problem(format!("{e:#}").into()),
        Ok((headline, footer, tasks)) => {
            // The end of the day drops out of the menu in the afternoon.
            let choices: Vec<_> = when::snooze_choices_now().iter().map(|c| c.0.into()).collect();
            if slint::Model::row_count(&ui.get_snooze_choices()) != choices.len() {
                ui.set_snooze_choices(model(choices));
            }
            // Nested models compare by address, so compare what they print.
            let mut shown = format!("{headline}{footer}");
            for t in &tasks {
                shown += &format!("{t:?}");
                for part in [&t.needs, &t.updates] {
                    shown += &format!("{:?}", slint::Model::iter(part).collect::<Vec<_>>());
                }
            }
            if shown != s.shown {
                s.shown = shown;
                ui.set_headline(headline.into());
                ui.set_footer(footer.into());
                ui.set_tasks(model(tasks));
            }
        }
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn rows(s: &State) -> Result<(String, String, Vec<TaskRow>)> {
    let now = now();
    let (mut needs, mut done) = (0, 0);
    let mut out = vec![];
    for t in s.store.tasks()? {
        let is_done = t.status == Status::Done;
        done += usize::from(is_done);
        let snoozed = t.snoozed_until.is_some_and(|u| u > now);
        if (is_done || snoozed) && !s.show_done {
            continue;
        }
        let events = s.store.events(t.id)?;
        needs += usize::from(!snoozed && view::needs_you(&t, &events));
        let open = s.open == Some(t.id);
        let (badge, tone) = view::badge(&events).map_or((0, 0), |(n, tone)| (n as i32, tone_number(tone)));
        let mut status = t.status.label().to_string();
        if snoozed {
            status += &format!(", snoozed until {}", when::show(t.snoozed_until.unwrap_or(now)));
        }
        if let Some(d) = t.due_at {
            status += &format!(", due {}", when::show(d));
        }
        let (first, rest) = if open { view::rows(&events) } else { (vec![], vec![]) };
        let links = s.store.links(t.id)?;
        out.push(TaskRow {
            id: t.id as i32,
            title: t.title.as_str().into(),
            line: view::line(&t, &events).unwrap_or_default().into(),
            status: status.into(),
            badge,
            tone,
            progress: -1,
            open,
            done: is_done,
            started: t.status == Status::InProgress,
            page: links.iter().map(|l| l.url.as_str()).find(|u| !u.is_empty()).unwrap_or_default().into(),
            needs: model(first.iter().map(|r| event_row(r, now)).collect()),
            updates: model(rest.iter().map(|r| event_row(r, now)).collect()),
            links: model(links.iter().map(|l| LinkRow { name: l.reference.as_str().into(), url: l.url.as_str().into() }).collect()),
        });
    }
    let footer = if s.show_done { "Hide done and snoozed".into() } else { format!("Show done ({done}) and snoozed") };
    Ok((view::headline(needs), footer, out))
}

fn tone_number(t: Tone) -> i32 {
    match t {
        Tone::Broken => 1,
        Tone::NeedsYou => 2,
        Tone::Quiet => 3,
    }
}

fn event_row(r: &view::Row, now: i64) -> EventRow {
    let e = r.event;
    let tone = match e.kind {
        _ if e.resolved => 3,
        Kind::BuildFailed | Kind::SignIn => 1,
        k if k.needs_you() => 2,
        _ => 3,
    };
    let times = if r.times > 1 { format!(" ({} times)", r.times) } else { String::new() };
    EventRow {
        kind: e.kind.label().into(),
        text: format!("{}{times}", e.text).into(),
        when: when::ago(e.at, now).into(),
        url: e.url.as_str().into(),
        tone,
        new: r.new,
    }
}
