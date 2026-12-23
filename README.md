# Notifier

Turns GitHub mentions, review requests and failed builds into tasks that stay
until you handle them. See [PLAN.md](PLAN.md) for what comes next.

## Install

Download the file for your system from
[Releases](https://github.com/gbrohammer/notifier/releases/latest). Each one is
complete; there is nothing else to install for the app itself.

| System | File | First start |
|---|---|---|
| Windows 10 and 11 | `Notifier-windows-x86_64.exe` | Put it where it can stay, then open it. If SmartScreen warns: More info, Run anyway |
| macOS 12 or newer | `Notifier-macos-universal.zip` | Unpack, move to Applications, open. macOS blocks it once: allow it under System Settings, Privacy & Security |
| Linux (x86-64) | `Notifier-linux-x86_64.AppImage` | `chmod +x`, put it where it can stay, then open it |

The warnings appear because the files are not signed with a paid Windows or Apple
certificate. To check yourself that a file was built from this repository:

```sh
gh attestation verify FILE -R gbrohammer/notifier
```

## Set up

The first start opens a page that checks the command-line tools Notifier reads from,
and helps to install them and sign in:

| Tool | For | |
|---|---|---|
| `gh` | GitHub mentions, reviews and builds | required |
| `twg` | Jira and Confluence (planned) | optional |
| `claude` | explains tool errors; later, sums up tasks | optional |

Tools that are already there are switched on. Switch one off and it is no longer
checked and never asks for anything. A badge on the gear shows when a tool needs you.

## Window

Click the bell in the system tray to open or close the task window, on the right of
the main screen. Esc closes it too. It only uses memory while it is open.

The gear opens the settings: the tools, starting at login, and updates.

## Updates

Once a day, Notifier looks for a new release here. It installs a file only after
checking that this repository's release workflow built it, then restarts itself. You
can switch this off in the settings.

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

In a terminal the program is called `notifier`; use the path of the downloaded file
instead if you have not renamed it.

## Tool errors

If a tool keeps failing for another reason than being signed out or offline, its error
text is sent to Claude, which explains it in the settings. Claude only suggests;
nothing is run for you. Turn this off with `ai_errors = false`.

## Settings

Optional, in `~/.config/notifier/config.toml` on Linux,
`~/Library/Application Support/notifier/config.toml` on macOS and
`%APPDATA%\notifier\config\config.toml` on Windows. Restart Notifier after a change. These are the defaults:

```toml
check_minutes = 15
reminder_hours = 4        # 0 turns reminders off
team_reviews = false      # also count review requests to your teams
review_max_people = 2     # skip reviews where more people were asked; 0 lists all
popups = ["mention", "review_requested", "assigned", "build_failed"]
toasts = true             # short messages for all other new or changed tasks
ai_errors = true          # let Claude read unexpected tool errors and suggest a fix
ai_model = "haiku"
extra_bots = []           # bots that use normal accounts
ticket_projects = []      # e.g. ["ABC"]; empty accepts any plausible key
gh = "gh"
```

Tasks are stored on your computer only, on Linux in `~/.local/share/notifier/notifier.db`.

## Build

Needs Rust. On Linux, `notifier service install` starts a copy built this way at login;
such a copy does not update itself.

```sh
cargo build --release
install -Dm755 -t ~/.local/bin target/release/notifier
notifier service install
```

To publish a version, run `packaging/release.sh 0.2.0`.

The window is made with [Slint](https://slint.dev).
