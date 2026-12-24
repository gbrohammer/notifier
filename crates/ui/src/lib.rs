//! The task window: design A, on the right of the main screen.

use anyhow::{Context, Result};
use notifier_core::model::{Category, Kind, Status};
use notifier_core::boards::Stage;
use notifier_core::groups::Level;
use notifier_core::find::{self, Find, Sort, Source};
use notifier_core::inbox::Inbox;
use notifier_core::reviews;
use notifier_core::store::Store;
use notifier_core::view::{self, Tone};
use notifier_core::config::Config;
use notifier_core::tools::{Access, Tool};
use notifier_core::{autostart, check, config, done, groups, intake, notes, now, open_url, pagerduty, sync, tools, update, when};
use slint::winit_030::{WinitWindowAccessor, winit};
use slint::{ComponentHandle, Model as _, ModelRc, PhysicalPosition, PhysicalSize, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

slint::include_modules!();

const WIDTH: f64 = 480.0;
/// The settings page has a menu on the left.
const SETTINGS_WIDTH: f64 = 720.0;
const MARGIN: f64 = 12.0;
/// Room for a panel at the bottom or top of the screen.
const PANEL: f64 = 56.0;

/// Minutes between checks that the settings page offers.
const INTERVALS: [(i64, &str); 4] = [(15, "15 min"), (30, "30 min"), (45, "45 min"), (60, "1 hour")];

/// Most people asked for a review that is still meant for the user, as the settings page offers it.
const PEOPLE: [(usize, &str); 4] = [(2, "3 or more"), (4, "5 or more"), (7, "8 or more"), (0, "Never")];

/// Colours that the settings page offers, in the order that `use-theme` in main.slint knows.
const THEMES: [(&str, &str); 3] = [("system", "Same as system"), ("light", "Light"), ("dark", "Dark")];

/// Days to keep done tasks that the settings page offers.
const KEEP: [(i64, &str); 5] = [(30, "1 month"), (90, "3 months"), (180, "6 months"), (365, "1 year"), (0, "Always")];

struct State {
    store: Store,
    open: Option<i64>,
    open_groups: HashSet<i64>,
    /// Comments that are shown in full.
    unfolded: HashSet<i64>,
    /// Show done and snoozed tasks, not the open ones.
    away: bool,
    find: Find,
    /// The rows on screen, and what they print, to change only what is different.
    rows: Rc<VecModel<TaskRow>>,
    prints: Vec<(i32, String)>,
    /// A question about finishing a task that is not on screen yet, and the one that is.
    ask: Option<(i64, done::Form)>,
    asked: Option<(i64, done::Form)>,
}

fn flip<T: PartialEq>(list: &mut Vec<T>, value: T) {
    match list.iter().position(|x| *x == value) {
        Some(at) => drop(list.remove(at)),
        None => list.push(value),
    }
}

/// Mark a task as done, or put the question of its service on screen first.
fn finish(s: &mut State, id: i64) -> Result<()> {
    match done::form(done::PROVIDERS, &s.store, &Config::load()?, id)? {
        Some(form) => s.ask = Some((id, form)),
        None => {
            s.store.set_status(id, Status::Done, now())?;
            s.open = None;
        }
    }
    Ok(())
}

/// The same for starting a task.
fn begin(s: &mut State, id: i64) -> Result<()> {
    match done::start_form(done::PROVIDERS, &s.store, id)? {
        Some(form) => s.ask = Some((id, form)),
        None => drop(s.store.set_status(id, Status::InProgress, now())?),
    }
    Ok(())
}

/// All services whose name contains the text, with those that the user follows ticked.
fn show_services(ui: &Main, store: &Store, text: &str) {
    let (mut all, followed) = (pagerduty::services(store).unwrap_or_default(), pagerduty::followed(store).unwrap_or_default());
    // One that is gone from PagerDuty can still be unticked.
    all.extend(followed.iter().filter(|f| !all.iter().any(|s| s.0 == f.0)).cloned().collect::<Vec<_>>());
    ui.set_pd_services(all.len() as i32);
    let text = text.trim().to_lowercase();
    let found = all.iter().filter(|s| s.1.to_lowercase().contains(&text));
    let row = |s: &(String, String)| ServiceRow { id: s.0.as_str().into(), name: s.1.as_str().into(), on: followed.iter().any(|f| f.0 == s.0) };
    update_model(&ui.get_pd_found(), found.map(row).collect(), |m| ui.set_pd_found(m));
    let names: Vec<&str> = followed.iter().map(|f| f.1.as_str()).collect();
    ui.set_pd_followed(if names.is_empty() { "No services".into() } else { names.join(", ").into() });
}

/// Change only the rows that differ, so that nothing on screen loses its place.
fn update_model<T: Clone + PartialEq + 'static>(old: &ModelRc<T>, new: Vec<T>, set: impl FnOnce(ModelRc<T>)) {
    if old.row_count() != new.len() {
        return set(model(new));
    }
    for (i, row) in new.into_iter().enumerate() {
        if old.row_data(i).as_ref() != Some(&row) {
            old.set_row_data(i, row);
        }
    }
}

/// The first people, or whatever there is to pick, whose name contains the text.
fn matches(form: &done::Form, choice: usize, text: &str) -> ModelRc<PickRow> {
    let text = text.trim().to_lowercase();
    let options = form.choices.get(choice).and_then(|c| c.pick.as_ref()).map(|p| p.1.as_slice()).unwrap_or_default();
    let found = options.iter().enumerate().filter(|(_, o)| o.1.to_lowercase().contains(&text));
    model(found.take(5).map(|(i, o)| PickRow { index: i as i32, name: o.1.as_str().into() }).collect())
}

fn show_question(ui: &Main, state: &RefCell<State>) {
    let mut s = state.borrow_mut();
    let Some((id, form)) = s.ask.take() else { return };
    ui.set_ask_title(form.title.as_str().into());
    ui.set_ask_task(s.store.task(id).map(|t| t.title).unwrap_or_default().into());
    ui.set_ask_choices(model(
        form.choices
            .iter()
            .map(|c| DoneChoice {
                label: c.label.as_str().into(),
                note: c.note.as_str().into(),
                needs_comment: c.comment == done::Comment::Required,
                takes_comment: c.comment != done::Comment::None,
                pick: c.pick.as_ref().map(|p| p.0).unwrap_or_default().into(),
            })
            .collect(),
    ));
    ui.set_ask_problem("".into());
    ui.set_ask_busy(false);
    ui.set_ask_matches(matches(&form, 0, ""));
    ui.set_asking(true);
    s.asked = Some((id, form));
}

/// The settings page that was asked for, other than the tools.
fn page_asked(args: &[String]) -> Option<i32> {
    args.iter().find_map(|a| match a.as_str() {
        "--general" => Some(1),
        "--boards" => Some(2),
        _ => None,
    })
}

/// Opens the window and returns when it is closed.
pub fn run(args: &[String]) -> Result<()> {
    let store = Store::open_default()?;
    let lock = std::fs::File::create(config::data_dir()?.join("ui.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    select_backend()?;
    let ui = Main::new()?;
    // `notifier window --task 3` starts with that task open.
    let first_run = store.state("onboarded")?.is_none();
    let setup = first_run || page_asked(args).is_some() || args.iter().any(|a| a == "--setup");
    let page = page_asked(args);
    let open = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--task", id] => id.parse().ok(),
        _ => None,
    };
    let find = match args {
        [name, text] if name == "--find" => Find { text: text.clone(), ..Find::default() },
        _ => Find::default(),
    };
    // A popup can be about a task that just ended.
    let away = open.and_then(|id| store.task(id).ok()).is_some_and(|t| view::section(&t, now()).is_some());
    let state = Rc::new(RefCell::new(State { store, open, open_groups: HashSet::new(), unfolded: HashSet::new(), away, find, rows: Rc::default(), prints: vec![], ask: None, asked: None }));
    ui.set_tasks(ModelRc::from(state.borrow().rows.clone()));
    ui.set_setup(setup);
    ui.set_first_run(first_run && page.is_none());
    ui.set_section(page.unwrap_or(0));
    refresh(&ui, &state);
    let checker = Checker::default();
    if setup {
        checker.start(&ui, true);
    }

    // Run something on the state, then show the result or the error.
    let run = {
        let (weak, state) = (ui.as_weak(), state.clone());
        move |f: &dyn Fn(&mut State) -> Result<()>| {
            let Some(ui) = weak.upgrade() else { return };
            let result = f(&mut state.borrow_mut());
            ui.set_problem(result.err().map(|e| format!("{e:#}")).unwrap_or_default().into());
            refresh(&ui, &state);
            show_question(&ui, &state);
        }
    };
    let r = run.clone();
    ui.on_add(move |title| r(&|s| if title.trim().is_empty() { Ok(()) } else { s.store.add_task(&title, None, now()).map(drop) }));
    let r = run.clone();
    ui.on_toggle(move |id| {
        r(&|s| {
            let id = i64::from(id);
            if id < 0 {
                // An open task keeps its group open, so close that as well.
                let inside = match s.open {
                    Some(t) => s.store.task(t)?.group_id == Some(-id),
                    None => false,
                };
                if inside && let Some(old) = s.open.take() {
                    s.store.mark_read(old)?;
                    s.open_groups.remove(&-id);
                    return Ok(());
                }
                if !s.open_groups.remove(&-id) {
                    s.open_groups.insert(-id);
                }
                return Ok(());
            }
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
    ui.set_find_text(state.borrow().find.text.as_str().into());
    ui.set_find_open(state.borrow().find.is_active());
    let r = run.clone();
    ui.on_find(move |text| {
        r(&|s| {
            s.find.text = text.to_string();
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_find_clear(move || {
        r(&|s| {
            s.find = Find::default();
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_find_source(move |i| {
        r(&|s| {
            if let Some(c) = Source::ALL.get(i as usize) {
                flip(&mut s.find.sources, c.0);
            }
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_find_category(move |i| {
        r(&|s| {
            if let Some(c) = Category::ALL.get(i as usize) {
                flip(&mut s.find.categories, *c);
            }
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_find_status(move |i| {
        r(&|s| {
            if let Some(c) = Status::ALL.get(i as usize) {
                flip(&mut s.find.statuses, *c);
            }
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_find_sort(move |i| {
        r(&|s| match Sort::ALL.get(i as usize) {
            Some(c) => s.store.set_state("list_sort", c.1),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.on_act(move |id, what| {
        r(&|s| {
            let id = i64::from(id);
            if what == "ungroup" {
                return s.store.dissolve_group(-id);
            }
            if what == "skip" {
                return s.store.skip_question(id);
            }
            if what == "dismiss" {
                return s.store.dismiss_flag(id);
            }
            if what == "leave" {
                return s.store.leave_group(id);
            }
            if what == "done" {
                return finish(s, id);
            }
            if what == "start" {
                return begin(s, id);
            }
            s.store.set_status(id, Status::Todo, now())?;
            s.open = None;
            Ok(())
        })
    });
    let (weak, asked) = (ui.as_weak(), state.clone());
    ui.on_search_ask(move |choice, text| {
        if let (Some(ui), Some((_, form))) = (weak.upgrade(), &asked.borrow().asked) {
            ui.set_ask_matches(matches(form, choice as usize, &text));
        }
    });
    let (weak, asked) = (ui.as_weak(), state.clone());
    ui.on_answer_done(move |choice, comment, pick| {
        let Some(ui) = weak.upgrade() else { return };
        let Some((id, form)) = asked.borrow().asked.clone() else { return };
        let Some(choice) = form.choices.get(choice as usize) else { return };
        let pick = choice.pick.as_ref().and_then(|p| p.1.get(pick as usize)).map(|o| o.0.clone()).unwrap_or_default();
        let answer = done::Answer { choice: choice.id.clone(), comment: comment.trim().into(), pick };
        ui.set_ask_busy(true);
        ui.set_ask_problem("".into());
        // The service can take a while to answer.
        let weak = weak.clone();
        std::thread::spawn(move || {
            let result = Store::open_default()
                .and_then(|mut s| match form.step {
                    done::Step::Start => done::start(done::PROVIDERS, &mut s, id, &answer, now()),
                    done::Step::Done => done::finish(done::PROVIDERS, &mut s, &Config::load()?, id, &answer, now()),
                });
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_ask_busy(false);
                match result {
                    Ok(_) => ui.set_asking(false),
                    Err(e) => ui.set_ask_problem(format!("{e:#}").into()),
                }
                ui.invoke_refresh();
            });
        });
    });
    let r = run.clone();
    ui.on_snooze(move |id, choice| {
        r(&|s| {
            if let Some((_, until)) = when::snooze_choices_now().get(choice as usize) {
                if id < 0 {
                    s.store.snooze_group(i64::from(-id), *until)?;
                } else {
                    s.store.snooze(id.into(), *until)?;
                }
                s.open = None;
            }
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_unfold(move |event| {
        r(&|s| {
            let event = i64::from(event);
            if !s.unfolded.remove(&event) {
                s.unfolded.insert(event);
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
            s.away = !s.away;
            if let Some(old) = s.open.take() {
                s.store.mark_read(old)?;
            }
            Ok(())
        })
    });
    let r = run.clone();
    ui.on_refresh(move || r(&|_| Ok(())));
    let (r, weak, check) = (run.clone(), ui.as_weak(), checker.clone());
    let sized = state.clone();
    ui.on_show_setup(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_setup(on);
        ui.set_first_run(false);
        ui.window().with_winit_window(|w| place(&ui, w, &sized.borrow().store));
        if on {
            check.start(&ui, true);
        }
        r(&|s| {
            if !on {
                tools::settled(&s.store)?;
            }
            s.store.set_state("onboarded", "1")
        });
    });
    let fixing: Rc<Cell<Option<std::time::Instant>>> = Rc::default();
    let (r, clicked) = (run.clone(), fixing.clone());
    ui.on_fix_tool(move |name| {
        clicked.set(Some(std::time::Instant::now() + Duration::from_secs(900)));
        r(&|s| {
            let known = s.store.tools()?;
            let Some(t) = known.iter().find(|t| name == t.tool.name()) else { return Ok(()) };
            match t.tool.command(t.access) {
                Some(command) => tools::run_in_terminal(command),
                None => open_url(t.tool.page()),
            }
        })
    });
    let r = run.clone();
    ui.on_pd_disconnect(move || {
        r(&|s| {
            pagerduty::disconnect(&s.store)?;
            s.store.set_tool(Tool::PagerDuty, Access::Missing, None, now()).map(drop)
        })
    });
    let weak = ui.as_weak();
    ui.on_pd_connect(move |client| {
        let weak = weak.clone();
        std::thread::spawn(move || {
            let work = || -> Result<()> {
                let mut store = Store::open_default()?;
                store.set_state("pagerduty_waiting", &(now() + 90).to_string())?;
                let result = pagerduty::connect(&store, &client);
                store.set_state("pagerduty_waiting", "")?;
                result?;
                store.set_tool(Tool::PagerDuty, Access::Ok, None, now())?;
                store.enable_tool(Tool::PagerDuty, true, now())?;
                store.set_state("sync_now", "1")
            };
            let result = work();
            let worked = result.is_ok();
            let problem = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.invoke_refresh();
                ui.set_problem(problem.into());
                if worked {
                    // The key is in the password store now.
                    ui.set_pd_client("".into());
                }
            });
        });
    });
    let r = run.clone();
    ui.on_enable_tool(move |name, on| {
        r(&|s| match Tool::parse(&name) {
            Some(tool) => {
                s.store.enable_tool(tool, on, now())?;
                if on { tools::changed(&s.store, Some(tool)) } else { Ok(()) }
            }
            None => Ok(()),
        })
    });
    let names = Category::ALL.iter().map(|c| c.label()).chain(["Automatic"]).map(Into::into).collect();
    ui.set_categories(model(names));
    let r = run.clone();
    ui.on_categorise(move |id, choice| {
        r(&|s| s.store.set_category(id.into(), Category::ALL.get(choice as usize).copied()).map(drop))
    });
    ui.set_version(update::VERSION.into());
    ui.set_can_update(update::supported());
    let r = run.clone();
    ui.set_interval_choices(model(INTERVALS.iter().map(|i| i.1.into()).collect()));
    ui.on_pick_interval(move |i| {
        r(&|s| match INTERVALS.get(i as usize) {
            Some((minutes, _)) => s.store.set_state("check_minutes", &minutes.to_string()),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.set_inbox_choices(model(Inbox::ALL.iter().map(|c| c.2.into()).collect()));
    ui.on_pick_inbox(move |i| {
        r(&|s| match Inbox::ALL.get(i as usize) {
            Some(c) => s.store.set_state("done_inbox", c.1),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.on_pick_atlassian_inbox(move |i| {
        r(&|s| match Inbox::ALL.get(i as usize) {
            Some(c) => s.store.set_state("done_atlassian", c.1),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.set_theme_choices(model(THEMES.iter().map(|t| t.1.into()).collect()));
    ui.on_pick_theme(move |i| {
        r(&|s| match THEMES.get(i as usize) {
            Some(t) => s.store.set_state("theme", t.0),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.set_team_places(model(reviews::Place::ALL.iter().map(|p| p.2.into()).collect()));
    ui.on_pick_team_place(move |i| {
        r(&|s| match reviews::Place::ALL.get(i as usize) {
            Some(p) => {
                s.store.set_state("team_reviews", p.1)?;
                tools::changed(&s.store, None)
            }
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.set_people_choices(model(PEOPLE.iter().map(|p| p.1.into()).collect()));
    ui.on_pick_people(move |i| {
        r(&|s| match PEOPLE.get(i as usize) {
            Some((n, _)) => {
                s.store.set_state("review_max_people", &n.to_string())?;
                tools::changed(&s.store, None)
            }
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.set_keep_choices(model(KEEP.iter().map(|k| k.1.into()).collect()));
    ui.on_pick_keep(move |i| {
        r(&|s| match KEEP.get(i as usize) {
            Some((days, _)) => s.store.set_state("keep_done", &days.to_string()),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.on_check_now(move || r(&|s| s.store.set_state("sync_now", "1")));
    let r = run.clone();
    ui.set_stages(model(Stage::ALL.iter().map(|x| x.label().into()).collect()));
    ui.on_set_stage(move |project, status, i| {
        r(&|s| match Stage::ALL.get(i as usize) {
            Some(stage) => s.store.fix_board(&project, &status, *stage, now()),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.on_set_ai_intake(move |on| r(&|s| s.store.set_state("ai_intake", if on { "on" } else { "off" })));
    let r = run.clone();
    let weak = ui.as_weak();
    ui.on_tell(move |id, text| {
        r(&|s| s.store.tell(id.into(), &text, now()));
        if let Some(ui) = weak.upgrade().filter(|ui| ui.get_problem().is_empty()) {
            ui.set_draft("".into());
        }
    });
    let r = run.clone();
    ui.on_set_ai_notes(move |on| r(&|s| s.store.set_state("ai_notes", if on { "on" } else { "off" })));
    let r = run.clone();
    ui.on_set_ai_check(move |on| r(&|s| check::enable(&mut s.store, on)));
    ui.set_level_choices(model(Level::ALL.iter().map(|l| l.2.into()).collect()));
    let pick = run.clone();
    ui.on_pick_level(move |long, i| {
        pick(&|s| match Level::ALL.get(i as usize) {
            Some(l) => {
                s.store.set_state(if long { "groups_long" } else { "groups_level" }, l.1)?;
                s.store.set_state("group_now", "1")
            }
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.on_set_grouped(move |name, on| {
        r(&|s| match Tool::parse(&name) {
            Some(tool) => groups::leave_out(&s.store, tool, !on),
            None => Ok(()),
        })
    });
    let r = run.clone();
    ui.on_pd_follow(move |id, on| r(&|s| pagerduty::follow(&s.store, &id, on)));
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_pd_search(move |text| {
        if let Some(ui) = weak.upgrade() {
            show_services(&ui, &st.borrow().store, &text);
        }
    });
    let r = run.clone();
    ui.on_set_ai_groups(move |on| r(&|s| s.store.set_state("ai_groups", if on { "on" } else { "off" })));
    let r = run.clone();
    ui.on_set_auto_update(move |on| r(&|s| s.store.set_state("auto_update", if on { "on" } else { "off" })));
    let r = run.clone();
    ui.on_check_update(move || {
        // The background program does the work, because it is the one to restart.
        r(&|s| {
            s.store.set_state("update_status", "Checking…")?;
            s.store.set_state("update_now", "1")
        })
    });
    let r = run.clone();
    ui.on_install_update(move || r(&|s| s.store.set_state("update_now", "install")));
    ui.on_whats_new(|| {
        std::thread::spawn(|| open_url(&update::notes_page()).unwrap_or_else(|e| eprintln!("{e:#}")));
    });
    ui.set_autostart(autostart::enabled());
    let weak = ui.as_weak();
    ui.on_set_autostart(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_problem(autostart::set(on).err().map(|e| format!("{e:#}")).unwrap_or_default().into());
        ui.set_autostart(autostart::enabled());
    });
    let end = state.clone();
    ui.on_dismiss(move || {
        let s = end.borrow();
        if let Some(id) = s.open {
            let _ = s.store.mark_read(id);
        }
        let _ = slint::quit_event_loop();
    });

    let waiting = fixing.clone();
    let timer = Timer::default();
    let timed = state.clone();
    let weak = ui.as_weak();
    let (mut seen, mut ticks) = (0, 0);
    timer.start(TimerMode::Repeated, Duration::from_millis(300), move || {
        if let Some(ui) = weak.upgrade() {
            // Show what another program wrote at once. Redraw now and then for "5 min ago".
            ticks = (ticks + 1) % 10;
            // After a click on Install or Sign in, watch until the tool is ready.
            if ticks == 0 && waiting.get().is_some_and(|until| std::time::Instant::now() < until) {
                let ready = timed.borrow().store.tools().is_ok_and(|all| all.iter().all(|t| t.access == Access::Ok || t.enabled == Some(false)));
                if ready {
                    waiting.set(None);
                } else {
                    checker.start(&ui, false);
                }
            }
            let version = timed.borrow().store.data_version().unwrap_or(seen);
            if version == seen && ticks != 0 {
                return;
            }
            seen = version;
            // The program was replaced: continue as the new one.
            let installed = timed.borrow().store.state("update_installed").ok().flatten();
            if installed.is_some_and(|v| !v.is_empty() && v != update::VERSION) {
                let new = autostart::program().and_then(|p| Ok(std::process::Command::new(p).arg("window").spawn()?));
                match new {
                    Ok(_) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(e) => eprintln!("could not open the new window: {e}"),
                }
                return;
            }
            // Done was clicked in a popup, and the service has a question.
            let wanted = timed.borrow().store.state("ask_done").ok().flatten().and_then(|id| id.parse().ok());
            if let Some(id) = wanted {
                let mut s = timed.borrow_mut();
                if let Err(e) = s.store.set_state("ask_done", "").and_then(|_| finish(&mut s, id)) {
                    ui.set_problem(format!("{e:#}").into());
                }
            }
            let wanted = timed.borrow().store.state("ask_start").ok().flatten().and_then(|id| id.parse().ok());
            if let Some(id) = wanted {
                let mut s = timed.borrow_mut();
                if let Err(e) = s.store.set_state("ask_start", "").and_then(|_| begin(&mut s, id)) {
                    ui.set_problem(format!("{e:#}").into());
                }
            }
            show_question(&ui, &timed);
            refresh(&ui, &timed);
        }
    });

    let placed = state.clone();
    // Open where it was last time. Moving it afterwards would show.
    let last = state.borrow().store.state(place_key(&ui))?;
    let last: Vec<i32> = last.iter().flat_map(|p| p.split(' ')).filter_map(|n| n.parse().ok()).collect();
    if let [x, y, width, height] = last[..] {
        ui.window().set_size(PhysicalSize::new(width as u32, height as u32));
        ui.window().set_position(PhysicalPosition::new(x, y));
    }
    ui.show()?;
    let weak = ui.as_weak();
    slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        if let Ok(window) = ui.window().winit_window().await {
            place(&ui, &window, &placed.borrow().store);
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
    // Closed from the settings.
    tools::settled(&Store::open_default()?)
}

/// Asks the tools for their state in the background.
#[derive(Clone, Default)]
struct Checker {
    busy: Arc<AtomicBool>,
}

impl Checker {
    /// Check every tool, or only those that were not ready last time.
    fn start(&self, ui: &Main, all: bool) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let (busy, weak) = (self.busy.clone(), ui.as_weak());
        std::thread::spawn(move || {
            std::thread::scope(|s| {
                for tool in Tool::ALL {
                    s.spawn(move || {
                        if let Err(e) = check(tool, all) {
                            eprintln!("{}: {e:#}", tool.name());
                        }
                    });
                }
            });
            busy.store(false, Ordering::Release);
            let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_refresh());
        });
    }
}

fn check(tool: Tool, all: bool) -> Result<()> {
    let mut store = Store::open_default()?;
    let old = store.tools()?.into_iter().find(|t| t.tool == tool).map(|t| t.access);
    if store.tool_is_off(tool)? || (!all && old == Some(Access::Ok)) {
        return Ok(());
    }
    if tool == Tool::PagerDuty {
        store.set_state("pagerduty_lacks", &pagerduty::missing().unwrap_or_default())?;
    }
    let (access, _) = tool.check(Config::load()?.program(tool));
    // The daemon knows more about a tool that is signed in but keeps failing.
    if access == Access::Ok && old == Some(Access::Failing) {
        return Ok(());
    }
    store.set_tool(tool, access, tool.problem(access), now())?;
    if access == Access::Ok && old.is_some_and(|o| o != Access::Ok) {
        // Just installed or signed in: use it now.
        store.set_state("sync_now", "1")?;
    }
    Ok(())
}

fn board_rows(store: &Store) -> Result<Vec<BoardRow>> {
    let boards = store.boards()?;
    Ok(boards
        .iter()
        .map(|b| {
            let sprints: Vec<String> = b.sprints.iter().map(|s| format!("{}: {} to {}", s.name, when::day(s.start + 1), when::day(s.end))).collect();
            let statuses = b.flow.statuses.iter().filter_map(|s| b.meaning(&s.name)).map(|m| StageRow {
                name: m.status.as_str().into(),
                stage: Stage::ALL.iter().position(|x| *x == m.stage).unwrap_or(0) as i32,
                sure: m.sure,
            });
            BoardRow {
                project: b.project.as_str().into(),
                name: b.name.as_str().into(),
                sprint: if sprints.is_empty() { "No active sprint".into() } else { sprints.join("\n").into() },
                statuses: model(statuses.collect()),
            }
        })
        .collect())
}

fn tool_rows(store: &Store) -> Result<Vec<ToolRow>> {
    let known = store.tools()?;
    let waiting = store.state("pagerduty_waiting")?.and_then(|t| t.parse().ok()).is_some_and(|t: i64| t > now());
    let lacks = store.state("pagerduty_lacks")?.filter(|t| !t.is_empty());
    Ok(Tool::ALL
        .into_iter()
        .map(|tool| {
            let state = known.iter().find(|t| t.tool == tool);
            let access = state.map(|t| t.access);
            let off = state.is_some_and(|t| t.enabled == Some(false));
            let web = tool == Tool::PagerDuty;
            let error = store.tool_error(tool).ok().flatten().filter(|_| !off && matches!(access, Some(Access::Ok | Access::Unknown | Access::Failing)));
            let failing = access == Some(Access::Failing);
            let command = access.and_then(|a| tool.command(a)).filter(|_| !off).unwrap_or_default();
            ToolRow {
                name: tool.name().into(),
                service: if web { tool.service().into() } else { format!("{} ({})", tool.service(), tool.name()).into() },
                steps: if web { pagerduty::STEPS } else { "" }.into(),
                connected: web && access == Some(Access::Ok),
                waiting: web && waiting,
                purpose: tool.purpose().into(),
                status: match access {
                    _ if off => "Off",
                    Some(Access::Ok | Access::Unknown) if error.is_some() => "Last check failed",
                    Some(Access::Ok) if web => "Connected",
                    Some(Access::Missing) if web => "Not set up",
                    _ => access.map_or("Checking…", Access::label),
                }
                .into(),
                // Signed out and missing speak for themselves.
                problem: state.filter(|t| t.access == Access::Failing).and_then(|t| t.problem.clone()).or(lacks.clone().filter(|_| web))
                    .into_iter()
                    .chain(error.clone().map(|e| if failing { format!("Last error: {e}") } else { format!("{}. Notifier keeps trying.", e.trim_end_matches('.')) }))
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into(),
                command: command.into(),
                fix: match access {
                    _ if off => "",
                    Some(Access::Missing) if command.is_empty() => "Open install page",
                    Some(Access::Missing) => "Install",
                    Some(Access::SignedOut) => "Sign in",
                    _ => "",
                }
                .into(),
                tone: match access {
                    _ if off => 2,
                    Some(Access::Ok) if error.is_some() => 2,
                    Some(Access::Ok) => 0,
                    Some(Access::SignedOut | Access::Failing) => 1,
                    Some(Access::Missing) if tool.required() => 1,
                    _ => 2,
                },
                found: state.is_some_and(|t| t.enabled.is_some()),
                enabled: !off,
            }
        })
        .collect())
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
    #[cfg(target_os = "macos")]
    {
        // No icon in the Dock.
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        let mut events = winit::event_loop::EventLoop::with_user_event();
        events.with_activation_policy(ActivationPolicy::Accessory);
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
            #[cfg(windows)]
            {
                use winit::platform::windows::WindowAttributesExtWindows;
                a.with_skip_taskbar(true)
            }
            #[cfg(target_os = "macos")]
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

/// The settings page is wider than the list.
fn place_key(ui: &Main) -> &'static str {
    if ui.get_setup() { "place_settings" } else { "place" }
}

/// Right edge of the main screen, almost full height.
fn place(ui: &Main, window: &winit::window::Window, store: &Store) {
    let Some(m) = window.primary_monitor().or_else(|| window.available_monitors().next()) else { return };
    let scale = window.scale_factor();
    let px = |v: f64| (v * scale).round() as i32;
    let (size, at) = (m.size(), m.position());
    let width = px(if ui.get_setup() { SETTINGS_WIDTH } else { WIDTH }).min(size.width as i32);
    let height = (size.height as i32 - 2 * px(PANEL)).max(px(300.0));
    let x = at.x + size.width as i32 - width - px(MARGIN);
    let y = at.y + size.height as i32 - height - px(PANEL);
    let size = PhysicalSize::new(width as u32, height as u32);
    if ui.window().size() != size {
        ui.window().set_size(size);
    }
    if ui.window().position() != PhysicalPosition::new(x, y) {
        ui.window().set_position(PhysicalPosition::new(x, y));
    }
    if !ui.get_setup() {
        // Without the top and bottom of the window, and with rows of one line.
        let room = ((f64::from(height) / scale - 190.0) / 66.0).max(0.0) as usize;
        let known = store.state("list_room").ok().flatten();
        if known.as_deref() != Some(&room.to_string())
            && let Err(e) = store.set_state("list_room", &room.to_string())
        {
            eprintln!("{e:#}");
        }
    }
    if let Err(e) = store.set_state(place_key(ui), &format!("{x} {y} {width} {height}")) {
        eprintln!("{e:#}");
    }
    window.focus_window();
}

fn refresh(ui: &Main, state: &RefCell<State>) {
    let mut s = state.borrow_mut();
    ui.set_away(s.away);
    let every = s.store.check_every(&Config::load().unwrap_or_default()).unwrap_or(900);
    ui.set_interval(INTERVALS.iter().position(|i| i.0 * 60 == every).map_or(-1, |i| i as i32));
    let theme = s.store.state("theme").ok().flatten();
    let theme = THEMES.iter().position(|t| theme.as_deref() == Some(t.0)).unwrap_or(0) as i32;
    if ui.get_theme() != theme {
        ui.invoke_use_theme(theme);
    }
    let team = reviews::Place::chosen(&s.store).ok();
    ui.set_team_place(reviews::Place::ALL.iter().position(|p| Some(p.0) == team).map_or(-1, |i| i as i32));
    let people = reviews::max_people(&s.store, &Config::load().unwrap_or_default()).ok();
    ui.set_people(PEOPLE.iter().position(|p| Some(p.0) == people).map_or(-1, |i| i as i32));
    let keep = s.store.keep_done().unwrap_or(-1);
    ui.set_keep(KEEP.iter().position(|k| k.0 == keep).map_or(-1, |i| i as i32));
    let place = |inbox: anyhow::Result<Inbox>| inbox.ok().and_then(|x| Inbox::ALL.iter().position(|c| c.0 == x)).map_or(-1, |i| i as i32);
    ui.set_inbox(place(Inbox::github(&s.store)));
    ui.set_atlassian_inbox(place(Inbox::atlassian(&s.store)));
    let at = |long| groups::chosen(&s.store, long).ok().and_then(|l| Level::ALL.iter().position(|x| x.0 == l)).map_or(-1, |i| i as i32);
    ui.set_level(at(false));
    ui.set_level_long(at(true));
    let never = groups::left_out(&s.store).unwrap_or_default();
    let used = s.store.tools().unwrap_or_default();
    let sources = groups::SOURCES.iter().filter(|t| used.iter().any(|u| u.tool == **t && u.access != Access::Missing && u.enabled != Some(false)));
    let sources = sources.map(|t| GroupedRow { name: t.name().into(), service: t.service().into(), on: !never.contains(t) }).collect();
    update_model(&ui.get_grouped(), sources, |m| ui.set_grouped(m));
    show_services(ui, &s.store, &ui.get_pd_query());
    let last = s.store.state("github_last_sync").ok().flatten().and_then(|t| t.parse().ok());
    ui.set_last_check(last.map(|t| format!("Last checked {}.", when::show(t))).unwrap_or_default().into());
    ui.set_ai_intake(intake::enabled(&s.store).unwrap_or(false));
    match board_rows(&s.store) {
        Ok(rows) => {
            let text = |rows: &[BoardRow]| -> String {
                rows.iter().map(|b| format!("{}{}{}{:?}", b.project, b.name, b.sprint, b.statuses.iter().collect::<Vec<_>>())).collect()
            };
            if text(&ui.get_boards().iter().collect::<Vec<_>>()) != text(&rows) {
                ui.set_boards(model(rows));
            }
        }
        Err(e) => ui.set_problem(format!("{e:#}").into()),
    }
    ui.set_activity(s.store.activity(now()).ok().flatten().unwrap_or_default().into());
    ui.set_ai_notes(notes::enabled(&s.store).unwrap_or(false));
    ui.set_ai_check(check::enabled(&s.store).unwrap_or(false));
    ui.set_ai_groups(groups::enabled(&s.store).unwrap_or(false));
    ui.set_auto_update(s.store.state("auto_update").ok().flatten().is_none_or(|v| v != "off"));
    ui.set_update_ready(s.store.state("update_ready").ok().flatten().unwrap_or_default().into());
    ui.set_update_status(s.store.state("update_status").ok().flatten().unwrap_or_default().into());
    match (tool_rows(&s.store), s.store.tools()) {
        (Ok(rows), Ok(known)) => {
            // Replace the lists only after a change, so that focus stays where it is.
            if !ui.get_tools().iter().eq(rows.iter().cloned()) {
                ui.set_ready(rows.first().is_some_and(|gh| gh.tone == 0));
                ui.set_tools(model(rows));
            }
            ui.set_alerts(known.iter().filter(|t| t.problem.is_some()).count() as i32);
        }
        (Err(e), _) | (_, Err(e)) => ui.set_problem(format!("{e:#}").into()),
    }
    match rows(&s) {
        Err(e) => ui.set_problem(format!("{e:#}").into()),
        Ok(List { headline, footer, found, sources, categories, statuses, sort, rows: tasks }) => {
            // The end of the day drops out of the menu in the afternoon.
            let choices: Vec<_> = when::snooze_choices_now().iter().map(|c| c.0.into()).collect();
            if ui.get_snooze_choices().row_count() != choices.len() {
                ui.set_snooze_choices(model(choices));
            }
            ui.set_found(found.into());
            update_model(&ui.get_find_sources(), sources, |m| ui.set_find_sources(m));
            update_model(&ui.get_find_categories(), categories, |m| ui.set_find_categories(m));
            update_model(&ui.get_find_statuses(), statuses, |m| ui.set_find_statuses(m));
            update_model(&ui.get_find_sorts(), sort, |m| ui.set_find_sorts(m));
            ui.set_headline(headline.into());
            ui.set_footer(footer.into());
            let State { rows, prints, .. } = &mut *s;
            show_rows(rows, prints, tasks);
        }
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// What the list of tasks shows.
struct List {
    headline: String,
    footer: String,
    /// How many tasks match, while something is looked for.
    found: String,
    sources: Vec<Chip>,
    categories: Vec<Chip>,
    statuses: Vec<Chip>,
    sort: Vec<Chip>,
    rows: Vec<TaskRow>,
}

/// The filters that make a difference, and those that are on.
fn chips(all: impl Iterator<Item = (&'static str, bool, bool)>) -> Vec<Chip> {
    let all = all.enumerate().filter(|(_, (_, used, on))| *used || *on);
    all.map(|(i, (label, _, on))| Chip { index: i as i32, label: label.into(), on }).collect()
}

fn rows(s: &State) -> Result<List> {
    let now = now();
    let (mut needs, mut done, mut snoozed) = (0, 0, 0);
    let all = find::entries(&s.store, now)?;
    for e in &all {
        match e.section {
            None => needs += usize::from(view::needs_you(&e.task, &e.events)),
            Some(view::Section::Snoozed) => snoozed += 1,
            Some(_) => done += 1,
        }
    }
    let chosen = Sort::chosen(&s.store)?;
    let sources = chips(Source::ALL.iter().map(|c| (c.1, all.iter().any(|e| e.source == c.0), s.find.sources.contains(&c.0))));
    let categories = chips(Category::ALL.iter().map(|c| (c.label(), all.iter().any(|e| e.category == *c), s.find.categories.contains(c))));
    let statuses = chips(Status::ALL.iter().map(|c| (c.label(), all.iter().any(|e| e.task.status == *c), s.find.statuses.contains(c))));
    let sort = chips(Sort::ALL.iter().map(|c| (c.2, true, c.0 == chosen)));
    let total = all.len();
    let shown = find::pick(all, &s.find, chosen, s.away, &s.store.groups()?);
    let found = match (s.find.is_active(), shown.len()) {
        (false, _) => String::new(),
        (true, 0) => "No task matches".into(),
        (true, n) => format!("{n} of {total} tasks, with snoozed and done ones"),
    };
    let mut out = vec![];
    let mut group_of = vec![];
    let never = groups::left_out(&s.store)?;
    // Has a setting of its own.
    let team = s.store.fixed_group(reviews::GROUP)?;
    let claude_groups = groups::enabled(&s.store)?;
    let mut last = None;
    let claude = s.store.tools()?.iter().any(|t| t.tool == Tool::Claude && t.access == Access::Ok && t.enabled != Some(false));
    let (ai, checks) = (claude && intake::enabled(&s.store)?, claude && check::enabled(&s.store)?);
    // Not Claude's groups, so they stay when those are switched off.
    let sprints = s.store.fixed_groups_like(sync::SPRINT)?;
    for find::Entry { task: t, events, links, section, category, .. } in shown {
        let is_done = t.status == Status::Done;
        let first_of = section.filter(|x| last.replace(*x) != Some(*x));
        let open = s.open == Some(t.id);
        let (badge, tone) = view::badge(&events).map_or((0, 0), |(n, tone)| (n as i32, tone_number(tone)));
        let mut status = t.status.label().to_string();
        if section == Some(view::Section::Snoozed) {
            status += &format!(", snoozed until {}", when::show(t.snoozed_until.unwrap_or(now)));
        }
        if let Some(d) = t.due_at {
            status += &format!(", due {}", when::show(d));
        }
        let (first, rest) = if open { view::rows(&events) } else { (vec![], vec![]) };
        let talk = if open { s.store.talk(t.id)? } else { vec![] };
        let open_question = s.store.question(t.id)?;
        let flag = s.store.flag(t.id)?;
        // The open question has its own place.
        let end = talk.len() - usize::from(open_question.is_some() && talk.last().is_some_and(|l| l.kind == "question"));
        let talk = talk[..end].iter().map(|l| TalkRow { you: l.kind != "question", text: l.text.as_str().into() }).collect();
        let may_group = |g: &i64| Some(*g) == team || (claude_groups || sprints.contains(g)) && groups::source(&links).is_none_or(|l| !never.contains(&l));
        // What was searched for should not hide behind a group.
        group_of.push(t.group_id.filter(|g| section.is_none() && s.find.text.trim().is_empty() && may_group(g)));
        out.push(TaskRow {
            id: t.id as i32,
            title: t.title.as_str().into(),
            line: if section.is_some() { view::away_line(&t, &events) } else { view::line(&t, &events).unwrap_or_default() }.into(),
            said: t.said.as_deref().filter(|_| open).unwrap_or_default().into(),
            talk: model(talk),
            question: open_question.unwrap_or_default().into(),
            looking: t.looking && if flag.is_some() { checks } else { ai },
            flag: flag.unwrap_or_default().into(),
            section: first_of.map(|x| x.label()).unwrap_or_default().into(),
            away: section.is_some(),
            status: format!("{}, {}", category.label(), lower(&status)).into(),
            category: Category::ALL.iter().position(|c| *c == category).unwrap_or(0) as i32,
            badge,
            tone,
            progress: -1,
            open,
            done: is_done,
            started: t.status == Status::InProgress,
            target: view::page(&events, &links).unwrap_or_default().into(),
            page: links.iter().map(|l| l.url.as_str()).find(|u| !u.is_empty()).unwrap_or_default().into(),
            needs: model(first.iter().map(|r| event_row(r, &s.unfolded, now)).collect()),
            updates: model(rest.iter().map(|r| event_row(r, &s.unfolded, now)).collect()),
            group: false,
            child: false,
            fresh: false,
            links: model(links.iter().map(|l| LinkRow { name: l.reference.as_str().into(), url: l.url.as_str().into() }).collect()),
        });
    }
    let footer = if s.away { "Back to open tasks".into() } else { format!("Show snoozed ({snoozed}) and done ({done})") };
    let headline = if s.away { "Snoozed and done".into() } else { view::headline(needs) };
    let rows = grouped(s, out, &group_of)?;
    Ok(List { headline, footer, found, sources, categories, statuses, sort, rows })
}

/// Put the tasks of a group behind one row, at the place of the first and so most urgent one.
fn grouped(s: &State, rows: Vec<TaskRow>, group_of: &[Option<i64>]) -> Result<Vec<TaskRow>> {
    let groups = s.store.groups()?;
    let mut members: HashMap<i64, Vec<TaskRow>> = HashMap::new();
    for (row, group) in rows.iter().zip(group_of) {
        if let Some(g) = group {
            members.entry(*g).or_default().push(row.clone());
        }
    }
    let mut out = vec![];
    for (row, group) in rows.into_iter().zip(group_of) {
        let known = group.and_then(|g| groups.iter().find(|x| x.id == g));
        // One task alone is not a group.
        let Some(g) = known.filter(|g| members.get(&g.id).is_none_or(|m| m.len() > 1)) else {
            out.push(row);
            continue;
        };
        // Placed with the first member already.
        let Some(tasks) = members.remove(&g.id) else { continue };
        let open = s.open_groups.contains(&g.id) || tasks.iter().any(|t| t.open);
        let urgent = tasks.iter().find(|t| t.tone == 1 || t.tone == 2);
        let line = urgent.map_or(g.summary.as_str(), |t| t.line.as_str());
        out.push(TaskRow {
            id: -(g.id as i32),
            title: g.name.as_str().into(),
            line: format!("{} tasks. {line}", tasks.len()).into(),
            category: Category::ALL.len() as i32,
            badge: tasks.iter().map(|t| t.badge).sum(),
            tone: tasks.iter().map(|t| t.tone).filter(|t| *t > 0).min().unwrap_or(0),
            progress: -1,
            open,
            group: true,
            ..Default::default()
        });
        if open {
            out.extend(tasks.into_iter().map(|t| TaskRow { child: true, ..t }));
        }
    }
    Ok(out)
}

/// Bring the list on screen up to date row by row. What did not change is left alone, so that
/// nothing jumps, and a text field keeps its cursor.
fn show_rows(shown: &VecModel<TaskRow>, prints: &mut Vec<(i32, String)>, new: Vec<TaskRow>) {
    let first = prints.is_empty();
    let mut place = 0;
    while place < prints.len() {
        if new.iter().any(|t| t.id == prints[place].0) {
            place += 1;
        } else {
            prints.remove(place);
            shown.remove(place);
        }
    }
    // Another page of the list: everything is new, so nothing should slide.
    let other = first || prints.is_empty();
    for (i, mut t) in new.into_iter().enumerate() {
        let print = print(&t);
        match prints.iter().position(|p| p.0 == t.id) {
            Some(at) => {
                if at != i {
                    let (p, row) = (prints.remove(at), shown.remove(at));
                    prints.insert(i, p);
                    shown.insert(i, row);
                }
                if prints[i].1 != print {
                    shown.set_row_data(i, t);
                    prints[i].1 = print;
                }
            }
            None => {
                t.fresh = !other;
                prints.insert(i, (t.id, print));
                shown.insert(i, t);
            }
        }
    }
}

/// Everything a row shows. Nested models compare by address, so their content is printed.
fn print(t: &TaskRow) -> String {
    let events: Vec<EventRow> = t.needs.iter().chain(t.updates.iter()).collect();
    let (talk, links): (Vec<TalkRow>, Vec<LinkRow>) = (t.talk.iter().collect(), t.links.iter().collect());
    let flat = TaskRow { needs: ModelRc::default(), updates: ModelRc::default(), links: ModelRc::default(), talk: ModelRc::default(), ..t.clone() };
    format!("{flat:?}{events:?}{}{talk:?}{links:?}", t.needs.row_count())
}

fn lower(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_lowercase().chain(c).collect()).unwrap_or_default()
}

fn tone_number(t: Tone) -> i32 {
    match t {
        Tone::Broken => 1,
        Tone::NeedsYou => 2,
        Tone::Quiet => 3,
    }
}

fn event_row(r: &view::Row, unfolded: &HashSet<i64>, now: i64) -> EventRow {
    let e = r.event;
    let tone = match e.kind {
        _ if e.resolved || e.answered => 3,
        Kind::BuildFailed => 1,
        k if k.needs_you() => 2,
        _ => 3,
    };
    let times = if r.times > 1 { format!(" ({} times)", r.times) } else { String::new() };
    let (said, open) = (&e.said, unfolded.contains(&e.id));
    let place = match e.url.as_str() {
        u if u.starts_with("https://github.com/") => "Open in GitHub",
        u if u.contains("/wiki/") => "Open in Confluence",
        u if u.contains("/browse/") => "Open in Jira",
        _ => "Open in the browser",
    };
    let later = said.replies.iter().map(|r| ReplyRow { who: r.who.as_str().into(), text: r.text.as_str().into(), when: when::ago(r.at, now).into() });
    EventRow {
        id: e.id as i32,
        folds: !said.text.is_empty(),
        open,
        full: if open { said.text.as_str().into() } else { "".into() },
        since: view::since(e, now).into(),
        replies: model(if open { later.collect() } else { vec![] }),
        more: match said.total.saturating_sub(said.replies.len()) {
            n if open && n > 0 => format!("and {n} more").into(),
            _ => "".into(),
        },
        place: place.into(),
        kind: e.kind.label().into(),
        text: if open { said.lead.clone() } else { format!("{}{times}", e.text) }.into(),
        when: when::ago(e.at, now).into(),
        url: e.url.as_str().into(),
        tone,
        new: r.new,
    }
}
