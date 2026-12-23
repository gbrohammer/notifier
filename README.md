# Notifier

Turns GitHub mentions, review requests and failed builds into tasks that stay
until you handle them. See [PLAN.md](PLAN.md) for what comes next.

## Install

Needs Rust and a signed-in GitHub CLI (`gh auth login`).

```sh
cargo build --release
install -Dm755 -t ~/.local/bin target/release/notifier{,-daemon,-ui}
notifier service install
```

To update, run the same three commands.

## Window

Click the bell in the system tray to open or close the task window, on the right of
the main screen. Esc closes it too. It only uses memory while it is open.

## Use

```sh
notifier                    # open tasks, those that need you first
notifier show 3             # events and links of one task
notifier open 3             # open its page
notifier add Call Tom --due "tomorrow 10:00"
notifier start 3            # also: wait, todo, done
notifier snooze 3 2h         # or: tomorrow, change (until something changes)
notifier link 3 ABC-123
notifier service status     # also: install, uninstall
```

## Signing in

If `gh`, `twg` or `claude` is signed out, a task tells you what to run. It closes by
itself after you sign in. Being offline does not count, and tools you have not
installed are ignored, except `gh`.

If a tool keeps failing for another reason, its error text is sent to Claude, which
writes the task. Claude only suggests; nothing is run for you.

## Settings

Optional, in `~/.config/notifier/config.toml`. Restart the service after a change
with `systemctl --user restart notifier`. These are the defaults:

```toml
poll_seconds = 60
reminder_hours = 4        # 0 turns reminders off
team_reviews = false      # also count review requests to your teams
review_max_people = 2     # skip reviews where more people were asked; 0 lists all
popups = ["mention", "review_requested", "assigned", "build_failed", "sign_in"]
toasts = true             # short messages for all other new or changed tasks
ai_errors = true          # let Claude read unexpected tool errors and suggest a fix
ai_model = "haiku"
extra_bots = []           # bots that use normal accounts
ticket_projects = []      # e.g. ["ABC"]; empty accepts any plausible key
gh = "gh"
```

Tasks are stored in `~/.local/share/notifier/notifier.db`, readable only by you.
