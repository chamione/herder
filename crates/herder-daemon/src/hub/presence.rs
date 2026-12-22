//! Who has an artifact open in the web viewer right now. Each open viewer checks in every
//! few seconds with a token of its browser's own; a viewer not heard from for
//! [`STALE`] has left. Held in memory only: it is what is happening, not a record.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use herder_protocol::PersonId;

/// How long a viewer counts as watching after it last checked in.
pub(super) const STALE: Duration = Duration::from_secs(25);
/// Most viewers counted on one artifact, and most artifacts watched at once: the rest are
/// not counted, so a flood of tokens cannot grow the hub's memory.
const MAX_VIEWERS: usize = 500;
const MAX_ARTIFACTS: usize = 10_000;

/// A viewer: who is signed in on it, if anyone, and when it last checked in.
struct Seen {
    person: Option<(PersonId, String)>,
    at: Instant,
}

/// Who else is watching, as one viewer sees it.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Watching {
    /// How many other people: each signed-in person once, each other browser once.
    pub(super) others: usize,
    /// The names of the signed-in people among them, sorted; only for a signed-in viewer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) people: Option<Vec<String>>,
}

#[derive(Default)]
pub(super) struct Presence {
    artifacts: Mutex<HashMap<String, HashMap<String, Seen>>>,
}

impl Presence {
    /// Records that `viewer`, with `person` signed in, has `artifact` open at `now`, and
    /// answers who else does.
    pub(super) fn beat(
        &self,
        artifact: &str,
        viewer: &str,
        person: Option<(PersonId, String)>,
        now: Instant,
    ) -> Watching {
        let mut artifacts = self
            .artifacts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        artifacts.retain(|_, viewers| {
            viewers.retain(|_, seen| now.duration_since(seen.at) < STALE);
            !viewers.is_empty()
        });
        let named = person.is_some();
        let me = person.as_ref().map(|(id, _)| id.clone());
        if artifacts.len() < MAX_ARTIFACTS || artifacts.contains_key(artifact) {
            let viewers = artifacts.entry(artifact.to_owned()).or_default();
            if viewers.len() < MAX_VIEWERS || viewers.contains_key(viewer) {
                viewers.insert(viewer.to_owned(), Seen { person, at: now });
            }
        }
        let mut people = HashMap::new();
        let mut guests = 0;
        for (token, seen) in artifacts.get(artifact).into_iter().flatten() {
            match &seen.person {
                Some((id, _)) if Some(id) == me.as_ref() => {}
                Some((id, name)) => {
                    people.insert(id.clone(), name.clone());
                }
                None if token != viewer => guests += 1,
                None => {}
            }
        }
        let others = people.len() + guests;
        Watching {
            others,
            people: named.then(|| {
                let mut names: Vec<String> = people.into_values().collect();
                names.sort();
                names
            }),
        }
    }

    /// Forgets `viewer` on `artifact`: its page closed or went to the background.
    pub(super) fn leave(&self, artifact: &str, viewer: &str) {
        let mut artifacts = self
            .artifacts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(viewers) = artifacts.get_mut(artifact) {
            viewers.remove(viewer);
            if viewers.is_empty() {
                artifacts.remove(artifact);
            }
        }
    }
}

/// Whether `token` is a viewer token a page makes: 16 to 64 letters and digits.
pub(super) fn valid_token(token: &str) -> bool {
    (16..=64).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: &str) -> Option<(PersonId, String)> {
        Some((PersonId::new(id), id.to_uppercase()))
    }

    #[test]
    fn each_viewer_sees_the_others_once_and_only_members_see_names() {
        let presence = Presence::default();
        let now = Instant::now();
        let a = "artifact";
        assert_eq!(
            presence.beat(a, "tab1", person("ana"), now),
            Watching {
                others: 0,
                people: Some(vec![])
            }
        );
        // Ana's second tab is still Ana.
        presence.beat(a, "tab2", person("ana"), now);
        presence.beat(a, "guest1", None, now);
        presence.beat(a, "guest2", None, now);
        let ben = presence.beat(a, "tab3", person("ben"), now);
        assert_eq!(
            ben,
            Watching {
                others: 3,
                people: Some(vec!["ANA".to_owned()])
            }
        );
        // A guest counts the others but sees no names.
        assert_eq!(
            presence.beat(a, "guest1", None, now),
            Watching {
                others: 3,
                people: None
            }
        );
        // Another artifact is watched by nobody else.
        assert_eq!(presence.beat("other", "guest1", None, now).others, 0);
    }

    #[test]
    fn a_viewer_that_leaves_or_goes_quiet_stops_counting() {
        let presence = Presence::default();
        let now = Instant::now();
        presence.beat("a", "guest1", None, now);
        presence.beat("a", "guest2", None, now);
        presence.leave("a", "guest2");
        assert_eq!(presence.beat("a", "guest1", None, now).others, 0);
        presence.beat("a", "guest2", None, now);
        let later = now + STALE;
        assert_eq!(presence.beat("a", "guest1", None, later).others, 0);
    }

    #[test]
    fn tokens_are_what_pages_make() {
        assert!(valid_token("0123456789abcdefABCDEF"));
        assert!(!valid_token("short"));
        assert!(!valid_token("0123456789abcdef-"));
        assert!(!valid_token(&"a".repeat(65)));
    }
}
