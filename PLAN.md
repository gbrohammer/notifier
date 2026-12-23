# Notifier: plan

A small desktop app that stops you missing things: mentions, review requests,
failed builds and ticket changes become tasks that stay until you handle them.

## Principles

- Low RAM. The daemon has no UI code, and runs the command-line tools you are
  already signed in to. It stores no tokens.
- Popups are rare. Direct mentions, review requests, assignments and failed
  builds on your own PRs pop up. Everything else is a badge.
- AI is optional. Everything works without it.
- Missing data never closes a task. Only a definite answer from the source does.

## Parts

| Part | Job |
|---|---|
| `notifier-core` | database, sources, rules |
| `notifier-daemon` | polls, shows popups and reminders, tray icon, updates |
| `notifier-ui` | Slint window, its own process, only in memory while open |
| `notifier` | the one program, with all of the above and the command line |

| Source | Through |
|---|---|
| GitHub | `gh` |
| Jira and Confluence | `twg notifications --output json` |
| AI | `claude -p`, no tools, no connected services, fixed JSON schema |

## Steps

1. **GitHub**: popups, automatic and manual tasks, snooze, reminders, badges,
   ticket key detection, command-line tool. Read-only towards GitHub.
2. **Jira and Confluence**: notifications, ticket links, ticket status changes.
3. **AI**: one-line and longer summaries, estimated progress, link suggestions,
   quick add in plain language, daily digest, `notifier continue`.
4. **Slint window**: design A. The first version is done; the progress bar, longer
   summaries and Continue in Claude come with step 3.

## Task behaviour

- Status: to do, in progress, waiting, done. Can always be changed by hand.
- Review requests close once the review is submitted or the PR is closed.
- Review requests sent to more than two people are not listed, since that usually
  means the whole team was added. A mention on such a PR still is.
- Mentions stay until ticked off, or until you reply in the same thread.
- A build failure clears when the check passes.
- A new mention or review request reopens a finished task.
- A tool that is signed out or missing shows on the Tools page and as a badge on the
  gear, not as a task. A tool that is switched off is left alone.
- Snooze: 3 hours, end of day (17:00), tomorrow (9:00), or until something changes.
- Every new or changed task shows a short message. Those that need you stay on screen.
- Unexpected tool errors are explained by Claude, on by default. The error text is
  sent; nothing Claude suggests is run.

## Settings page

Menu on the left, panel on the right. Tools: installed, signed in, on or off; also the
first page a new user sees. General: start at login, updates, version.

## Ticket status changes (step 2)

- Suggested when work starts, a PR opens, or a PR merges. Asks first; a rule can
  be made automatic once trusted.
- Only for tickets assigned to you. Fixed rules, never AI. Every change is logged.
- Status names are mapped once per Jira project.
- If someone moves the ticket in Jira, Jira wins.

## AI (step 3)

- New items are grouped into one call. If Claude is unavailable, the plain
  notification and task still appear.
- Text from other people is untrusted: AI only suggests, and cannot hide a mention.
- Each task can own a Claude Code session (`--session-id`, `--resume`), opened in
  the terminal in the right folder. Nothing runs on its own.
- Check first that company rules allow sending private repo and Jira text.

## Window: design A (step 4)

Collapsed row: title, one sentence, a small progress bar, and one badge with the
number of new events. Badge colour: red for a failed build, blue when someone
needs you, grey for other updates. No badge when nothing is new.

Expanded: status, estimate in words ("About half done", never a percentage),
fuller summary, Needs you, Updates, Links, and the buttons Continue in Claude,
Snooze and Done.

Bottom line: Show done. Follows the system's light or dark setting.

With AI off, the sentence is the latest event, and the bar only shows progress
you set yourself.

