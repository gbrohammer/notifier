/// What happened. The string form is what the database stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Mention,
    ReviewRequested,
    Assigned,
    BuildFailed,
    ChangesRequested,
    Approved,
    Comment,
    BotComment,
    SignIn,
    /// A task appeared without an event of its own. Not stored.
    Created,
    /// A task closed by itself. Not stored.
    Closed,
}

impl Kind {
    pub const ALL: [Kind; 11] = [
        Kind::Mention,
        Kind::ReviewRequested,
        Kind::Assigned,
        Kind::BuildFailed,
        Kind::ChangesRequested,
        Kind::Approved,
        Kind::Comment,
        Kind::BotComment,
        Kind::SignIn,
        Kind::Created,
        Kind::Closed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Mention => "mention",
            Kind::ReviewRequested => "review_requested",
            Kind::Assigned => "assigned",
            Kind::BuildFailed => "build_failed",
            Kind::ChangesRequested => "changes_requested",
            Kind::Approved => "approved",
            Kind::Comment => "comment",
            Kind::BotComment => "bot_comment",
            Kind::SignIn => "sign_in",
            Kind::Created => "created",
            Kind::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Mention => "Mention",
            Kind::ReviewRequested => "Review",
            Kind::Assigned => "Assigned",
            Kind::BuildFailed => "Build",
            Kind::ChangesRequested => "Changes",
            Kind::Approved => "Approved",
            Kind::Comment => "Comment",
            Kind::BotComment => "Bot",
            Kind::SignIn => "Sign in",
            Kind::Created => "New",
            Kind::Closed => "Done",
        }
    }

    /// Does this wait for the user to act?
    pub fn needs_you(self) -> bool {
        matches!(
            self,
            Kind::Mention
                | Kind::ReviewRequested
                | Kind::Assigned
                | Kind::BuildFailed
                | Kind::ChangesRequested
                | Kind::SignIn
        )
    }

    /// True for conditions that hold or stop holding, as opposed to one-off events.
    pub fn is_state(self) -> bool {
        matches!(self, Kind::ReviewRequested | Kind::Assigned | Kind::BuildFailed | Kind::SignIn)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Todo,
    InProgress,
    Waiting,
    Done,
}

impl Status {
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
}

#[derive(Debug, Clone)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub status: Status,
    pub due_at: Option<i64>,
    pub snoozed_until: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct StoredEvent {
    pub kind: Kind,
    pub text: String,
    pub url: String,
    pub at: i64,
    pub read: bool,
    pub resolved: bool,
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
