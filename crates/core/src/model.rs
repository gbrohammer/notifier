/// What happened. The string form is what the database stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Claude wants to know something about a task that the user typed.
    Question,
    Mention,
    ReviewRequested,
    /// A review that many people were asked for, see [`crate::reviews`].
    TeamReview,
    Assigned,
    /// Something is broken in production and assigned to the user.
    Incident,
    /// The same, in a service that the user follows, and in the hands of someone else.
    Alert,
    BuildFailed,
    /// Something keeps a pull request from being merged.
    Blocked,
    ChangesRequested,
    Approved,
    Comment,
    BotComment,
    /// A ticket whose status does not fit the work, see [`crate::check`].
    Outdated,
    /// A ticket got another status.
    Moved,
    /// A task appeared without an event of its own. Not stored.
    Created,
    /// A task closed by itself. Not stored.
    Closed,
}

impl Kind {
    pub const ALL: [Kind; 17] = [
        Kind::Question,
        Kind::Mention,
        Kind::ReviewRequested,
        Kind::TeamReview,
        Kind::Assigned,
        Kind::Incident,
        Kind::Alert,
        Kind::BuildFailed,
        Kind::Blocked,
        Kind::ChangesRequested,
        Kind::Approved,
        Kind::Comment,
        Kind::BotComment,
        Kind::Outdated,
        Kind::Moved,
        Kind::Created,
        Kind::Closed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Question => "question",
            Kind::Mention => "mention",
            Kind::ReviewRequested => "review_requested",
            Kind::TeamReview => "team_review",
            Kind::Assigned => "assigned",
            Kind::Incident => "incident",
            Kind::Alert => "alert",
            Kind::BuildFailed => "build_failed",
            Kind::Blocked => "blocked",
            Kind::ChangesRequested => "changes_requested",
            Kind::Approved => "approved",
            Kind::Comment => "comment",
            Kind::BotComment => "bot_comment",
            Kind::Outdated => "outdated",
            Kind::Moved => "moved",
            Kind::Created => "created",
            Kind::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Question => "Question",
            Kind::Mention => "Mention",
            Kind::ReviewRequested => "Review",
            Kind::TeamReview => "Team review",
            Kind::Assigned => "Assigned",
            Kind::Incident => "Incident",
            Kind::Alert => "Followed incident",
            Kind::BuildFailed => "Build",
            Kind::Blocked => "Blocked",
            Kind::ChangesRequested => "Changes",
            Kind::Approved => "Approved",
            Kind::Comment => "Comment",
            Kind::BotComment => "Bot",
            Kind::Outdated => "Status",
            Kind::Moved => "Ticket",
            Kind::Created => "New",
            Kind::Closed => "Done",
        }
    }

    /// Does this wait for the user to act?
    pub fn needs_you(self) -> bool {
        matches!(
            self,
            Kind::Question
                | Kind::Mention
                | Kind::ReviewRequested
                | Kind::Assigned
                | Kind::Incident
                | Kind::BuildFailed
                | Kind::Blocked
                | Kind::ChangesRequested
                | Kind::Outdated
        )
    }

    /// True for conditions that hold or stop holding, as opposed to one-off events.
    pub fn is_state(self) -> bool {
        matches!(self, Kind::ReviewRequested | Kind::TeamReview | Kind::Assigned | Kind::Incident | Kind::Alert | Kind::BuildFailed | Kind::Blocked)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Todo,
    InProgress,
    Waiting,
    Done,
}

impl Status {
    pub const ALL: [Status; 4] = [Status::Todo, Status::InProgress, Status::Waiting, Status::Done];

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Todo => "todo",
            Status::InProgress => "in_progress",
            Status::Waiting => "waiting",
            Status::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Status {
        match s {
            "in_progress" => Status::InProgress,
            "waiting" => Status::Waiting,
            "done" => Status::Done,
            _ => Status::Todo,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Todo => "To do",
            Status::InProgress => "In progress",
            Status::Waiting => "Waiting",
            Status::Done => "Done",
        }
    }
}

/// What kind of work a task is: what to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Task,
    Reply,
    Review,
    Coding,
    Fix,
    Merge,
    Testing,
    Ticket,
}

impl Category {
    pub const ALL: [Category; 8] = [
        Category::Task,
        Category::Reply,
        Category::Review,
        Category::Coding,
        Category::Fix,
        Category::Merge,
        Category::Testing,
        Category::Ticket,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::Task => "task",
            Category::Reply => "reply",
            Category::Review => "review",
            Category::Coding => "coding",
            Category::Fix => "fix",
            Category::Merge => "merge",
            Category::Testing => "testing",
            Category::Ticket => "ticket",
        }
    }

    pub fn parse(s: &str) -> Option<Category> {
        Category::ALL.into_iter().find(|c| c.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::Task => "Task",
            Category::Reply => "Reply",
            Category::Review => "Review",
            Category::Coding => "Coding",
            Category::Fix => "Fix",
            Category::Merge => "Merge",
            Category::Testing => "Testing",
            Category::Ticket => "Ticket",
        }
    }
}

/// An event found on an item. `key` identifies it across syncs.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub key: String,
    pub kind: Kind,
    pub text: String,
    pub url: String,
    pub at: i64,
    /// The user has already dealt with it, for example by replying.
    pub handled: bool,
    pub said: Said,
}

/// A comment in full, and what others wrote after it. Empty for events that are no comment.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Said {
    /// Who wrote it, and where if that is not clear.
    pub lead: String,
    pub text: String,
    /// How it calls the user, for a mention.
    pub you: String,
    /// The first ones after it, the oldest first.
    pub replies: Vec<Reply>,
    /// How many there are, with those that are left out.
    pub total: usize,
    pub last_by: String,
    pub last_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Reply {
    pub who: String,
    pub at: i64,
    pub text: String,
}

impl Said {
    pub const REPLIES: usize = 5;

    /// Add what was written after a moment.
    pub fn since(mut self, at: i64, all: impl Iterator<Item = Reply>) -> Said {
        let mut later: Vec<Reply> = all.filter(|r| r.at > at && !r.text.is_empty()).collect();
        later.sort_by_key(|r| r.at);
        if let Some(last) = later.last() {
            (self.last_by, self.last_at, self.total) = (last.who.clone(), last.at, later.len());
        }
        later.truncate(Said::REPLIES);
        self.replies = later;
        self
    }
}

#[derive(Debug, Clone, Default)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub status: Status,
    pub due_at: Option<i64>,
    pub snoozed_until: Option<i64>,
    /// Chosen by the user; otherwise see [`crate::view::category`].
    pub category: Option<Category>,
    /// The user's own pull request.
    pub mine: bool,
    /// GitHub would let it be merged now: approved, checks passed, no conflicts.
    pub ready: bool,
    pub group_id: Option<i64>,
    /// The user took it out of a group, so it stays out.
    pub group_fixed: bool,
    pub created_at: i64,
    pub done_at: Option<i64>,
    /// False when it closed by itself. None for tasks from before this was kept.
    pub done_by_user: Option<bool>,
    /// How it ended or what it waits for, see [`crate::notes`].
    pub note: Option<String>,
    /// The state that the note is about.
    pub note_for: Option<String>,
    /// What the user typed, with spelling and grammar put right.
    pub said: Option<String>,
    /// Claude has yet to look at it, see [`crate::intake`].
    pub looking: bool,
    pub ticket: Option<TicketState>,
    /// Where the user's own pull request stands.
    pub standing: Option<String>,
}

/// Where the Jira ticket behind a task is.
#[derive(Debug, Clone, PartialEq)]
pub struct TicketState {
    pub key: String,
    /// As the team calls it.
    pub status: String,
    pub stage: crate::boards::Stage,
    /// End of the sprint it is in.
    pub sprint_end: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct StoredEvent {
    pub id: i64,
    pub kind: Kind,
    pub text: String,
    pub url: String,
    pub at: i64,
    pub read: bool,
    pub resolved: bool,
    pub said: Said,
    /// Someone else answered, so it no longer waits for the user.
    pub answered: bool,
}

impl StoredEvent {
    pub fn waits(&self) -> bool {
        !self.resolved && !self.answered && self.kind.needs_you()
    }
}

#[derive(Debug, Clone)]
pub struct Link {
    pub kind: String,
    pub reference: String,
    pub url: String,
}

/// Something that appeared during a sync and may deserve a popup.
#[derive(Debug, Clone)]
pub struct Fresh {
    pub task_id: i64,
    pub task_title: String,
    pub kind: Kind,
    pub text: String,
    pub url: String,
}
