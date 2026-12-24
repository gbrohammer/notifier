# Notifier

Turns GitHub, Jira and Confluence into one short to-do list: mentions, review
requests, failed builds, blocked merges and the tickets assigned to you. Tasks stay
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
| PagerDuty | incidents assigned to you; needs your own API key, no program | optional |
| `twg` | Jira tickets, and mentions in Jira and Confluence | optional |
| `claude` | words, groups and sums up tasks, reads your Jira boards, explains tool errors | optional |

Tools that are already there are switched on. Switch one off and it is no longer
checked and never asks for anything. A badge on the gear shows when a tool needs you.

## Window

Click the bell in the system tray to open or close the task window, on the right of
the main screen. Esc closes it too. It only uses memory while it is open.

The gear opens the settings: tools, boards, starting at login, how often to check
(every 15 to 60 minutes) and updates.

The icon left of a task shows what it asks of you: reply, review, code, fix, merge,
test or look at a ticket. A click changes it. Marking a task as done also marks its GitHub notification as read, and
dismisses its notifications in Jira and Confluence; the settings can change both. Done tasks are deleted after 3 months, or
when you choose. The number on the tray icon counts tasks
with news you have not seen.

## Search and filter

The magnifier, or Ctrl+F, unfolds a search field and filters: where a task comes from, what
type it is, and its status, such as in progress. They work together, and cover snoozed and done tasks too. You can also sort by
urgency or by age. Esc clears it all.

## Mentions

Click a mention to read the whole comment, and the first five that came after it. Open leads to
the comment itself. When the later comments already answer what you were asked, Claude takes
the badge away. The task stays in the list, and the badge returns when a later comment needs you.
Without Claude, the badge stays until you look.
This works for GitHub and Jira; from Confluence only the words around the mention are known.

## Team reviews

When three or more people were asked for a review, it goes to the group "Team reviews". Those
make no lasting popup and do not count as waiting for you, until someone mentions you there.
Under General in the settings you can change the number, list them between your other tasks,
or leave them out.

## Your pull requests

The line under a pull request says where it stands. Notifier tells you when a build
fails, changes are requested, or something blocks the merge: conflicts, an outdated
branch, open review comments or a rule on the target branch.

## Jira

Tickets assigned to you become tasks when they are in the active sprint of their team
or already going on. Tickets on a board without sprints appear once they can be
started. When a ticket moves, so does its task. Tickets of the current sprint that nobody
started are in a group, one for each board.

Start on a ticket asks whether to move it in Jira too, and names the status it will get.
"Only start it here" leaves Jira alone. Notifier never changes a ticket without asking.

Claude can point out a ticket whose status no longer fits, such as one still in progress
while its pull request was merged. It goes by the ticket and its last comments, and by the
pull requests and branches on GitHub that name it. It is only asked again when one of
these changes. Dismiss what it says, or write why the status is right.

When you mark a task as done, only the notifications about its own ticket or comment are
dismissed, and only those from before the last check. Finishing a pull request leaves the
notifications of its ticket alone.

Every team names its statuses differently, so Claude reads what each one means. See
and correct that under Boards in the settings.

## Claude

Each of these can be switched off under General in the settings. Claude only gets the
texts it needs, and can neither use tools nor change anything.

- A task you type is corrected and gets a short title. Related pages on GitHub are
  linked. If something is unclear, the task asks you a question. You can also add
  context to any task.
- Related tasks are grouped. Ungroup takes one out, and it stays out.
- Tickets with a status that looks wrong are pointed out, see Jira above.
- Finished and snoozed tasks get one sentence on how they ended or what they wait for.

## Updates

Once an hour, Notifier looks for a new release here. When there is one, you get a
message and an Update button next to the gear. Nothing is installed before you click
it. With a signed-in `gh`, the update is only installed if this repository's release
workflow built it; without `gh`, its checksum must match the one on GitHub. Notifier then
restarts itself. You can switch the check off in the settings.

## Use

```sh
notifier                    # open tasks, those that need you first
notifier show 3             # events and links of one task
notifier open 3             # open its page
notifier add Call Tom --due "tomorrow 10:00"
notifier start 3            # also: wait, todo, done
notifier snooze 3 2h         # or: tomorrow, change (until something changes)
notifier link 3 ABC-123
notifier tell 3 It is about the login page   # add context, or answer a question
notifier boards             # what the statuses of your Jira boards mean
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
team_reviews = false      # also list review requests to your teams on GitHub
review_max_people = 2     # with more people asked it is a team review; 0 for never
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
