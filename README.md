# Notifier

Turns GitHub mentions, review requests and failed builds into tasks that stay
until you handle them. See [PLAN.md](PLAN.md) for what comes next.

## Install

Needs Rust and a signed-in GitHub CLI (`gh auth login`).

```sh
cargo build --release
install -Dm755 -t ~/.local/bin target/release/notifier target/release/notifier-daemon
notifier service install
```

To update, run the same three commands.

## Use

```sh
notifier                    # open tasks, those that need you first
notifier show 3             # events and links of one task
notifier open 3             # open its page
notifier add Call Tom --due "tomorrow 10:00"
notifier start 3            # also: wait, todo, done
notifier snooze 3 2h
notifier link 3 ABC-123
notifier service status     # also: install, uninstall
```

## Settings

Optional, in `~/.config/notifier/config.toml`. Restart the service after a change
with `systemctl --user restart notifier`. These are the defaults:

```toml
poll_seconds = 60
reminder_hours = 4        # 0 turns reminders off
team_reviews = false      # also count review requests to your teams
review_max_people = 2     # skip reviews where more people were asked; 0 lists all
popups = ["mention", "review_requested", "assigned", "build_failed"]
extra_bots = []           # bots that use normal accounts
ticket_projects = []      # e.g. ["ABC"]; empty accepts any plausible key
gh = "gh"
```

Tasks are stored in `~/.local/share/notifier/notifier.db`, readable only by you.
