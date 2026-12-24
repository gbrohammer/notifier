//! Reviews that a whole team was asked for. They have a place of their own, so that they do not
//! drown the requests that are meant for the user.

use crate::config::Config;
use crate::model::{Event, Kind};
use crate::store::Store;
use anyhow::Result;

pub const GROUP: &str = "reviews:team";
pub const NAME: &str = "Team reviews";
pub const SUMMARY: &str = "Many people were asked to review these.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Group,
    /// Between the other tasks.
    List,
    Skip,
}

impl Place {
    pub const ALL: [(Place, &str, &str); 3] =
        [(Place::Group, "group", "In a group"), (Place::List, "list", "Between other tasks"), (Place::Skip, "skip", "Leave out")];

    pub fn chosen(store: &Store) -> Result<Place> {
        let set = store.state("team_reviews")?;
        Ok(Place::ALL.iter().find(|p| set.as_deref() == Some(p.1)).map_or(Place::Group, |p| p.0))
    }
}

/// The most people that can be asked for it to be meant for the user: the choice in the window,
/// or else the settings file.
pub fn max_people(store: &Store, config: &Config) -> Result<usize> {
    Ok(store.state("review_max_people")?.and_then(|n| n.parse().ok()).unwrap_or(config.review_max_people))
}

/// Changes when everything has to be looked at again.
pub fn rules(place: Place, config: &Config) -> String {
    format!("{} {place:?}", config.rules())
}

/// Does this belong with the team reviews? Not when something on it is meant for the user.
pub fn is_team(events: &[Event]) -> bool {
    events.iter().any(|e| e.kind == Kind::TeamReview) && !events.iter().any(|e| !e.handled && e.kind.needs_you())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_overrides_the_file() {
        let s = Store::in_memory().unwrap();
        let config = Config { review_max_people: 7, ..Config::default() };
        assert_eq!((Place::chosen(&s).unwrap(), max_people(&s, &config).unwrap()), (Place::Group, 7));
        s.set_state("team_reviews", "skip").unwrap();
        s.set_state("review_max_people", "4").unwrap();
        assert_eq!((Place::chosen(&s).unwrap(), max_people(&s, &config).unwrap()), (Place::Skip, 4));
    }

    #[test]
    fn a_mention_makes_it_personal() {
        let e = |kind, handled| Event { key: "k".into(), kind, text: String::new(), url: String::new(), at: 1, handled, said: Default::default() };
        assert!(is_team(&[e(Kind::TeamReview, false)]));
        assert!(is_team(&[e(Kind::TeamReview, false), e(Kind::Mention, true)]));
        assert!(!is_team(&[e(Kind::TeamReview, false), e(Kind::Mention, false)]));
        assert!(!is_team(&[e(Kind::ReviewRequested, false)]));
    }
}
