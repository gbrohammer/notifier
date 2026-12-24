# What changed

Each version needs a section here. The pipeline shows it on the GitHub release, and the app links to it after an update.

## 0.1.7

- Click a comment to read all of it here, without opening the browser.
- A mention shows how many comments came after it and who wrote last. Unfold it to read them.
- When someone else already answered, Claude removes the badge of the mention. The task stays in the list, and the badge returns when a later comment needs you.
- Open leads to the comment that waits for you, not to the top of the ticket or pull request.

## 0.1.6

- Filter tasks by status, such as in progress.
- The settings show the last error of a tool that does not work. Before, "Not working" could stay without a reason after switching the tool off and on.
- One lost connection no longer spoils a whole check of Jira and Confluence.

## 0.1.5

- Tickets of the current sprint that are still to do have their own group, one for each board.
- Claude points out tickets whose status no longer fits their pull requests and branches. You can dismiss it, or write why the status is right. It is only asked when something changed, and you can switch it off under Settings > General.
- Start on a ticket can move it in Jira as well. It tells you what will change and asks first.

## 0.1.4

- Search and filter all tasks, snoozed and done ones as well, with the magnifier or Ctrl+F. Filter by where a task comes from and by type, and sort by urgency or age.
- Reviews that three or more people were asked for are no longer left out. They have their own group, "Team reviews", and do not count as waiting for you. Settings > General has the choices. Those that Notifier closed before come back; what you marked as done stays done.
- Marking a Jira or Confluence task as done also dismisses its notifications there. Under Settings > General you can choose to mark them as read or leave them instead.
- This also happens once for the tasks that you marked as done before this version, on GitHub as well. What came in after you finished a task stays.
- Notifier follows the light or dark setting of your system. Settings > General can now fix it to one of them.
- Done tasks are deleted after 3 months. Choose another time, or keep them always, under Settings > General.

## 0.1.3

- After an update, a "What's new" button shows what changed. It is also under Settings > General.
- Claude groups more when the list no longer fits in the window. Choose how much under Settings > General, and which connections are never grouped.
- PagerDuty: the incidents assigned to you appear as tasks, grouped by service. Connect it with your own API key under Settings > Tools.
- PagerDuty can also show every incident of services that you choose.
- Done on an incident asks for a comment and then resolves it, or reassigns it to someone else.
- Long titles no longer run out of the window: a row shows two lines, and the whole title once it is open.
- Changing something under Settings > Tools starts a check when you leave the settings.

## 0.1.2

- Choose what happens to the GitHub notification when you mark a task as done: remove it, mark it as read or leave it (Settings > General).
- The Update button works at once, also while Notifier is reading Jira.
- Looking for updates no longer runs into GitHub's request limit when you are not signed in to `gh`.

## 0.1.1

- The number on the tray icon is no longer cut off on high-resolution screens under Linux.

## 0.1.0

- First version: mentions, reviews, failed builds and tickets from GitHub, Jira and Confluence in one list.
