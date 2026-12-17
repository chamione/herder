//! Reactive failover: which account a session rotates to when its turn hits a usage limit, or
//! cannot reach its endpoint.
//!
//! Only a turn that fails with `limit_reached` or `unreachable` triggers it, never usage
//! percentages alone. An unreachable account is passed over for [`UNREACHABLE`]. The
//! session then rotates to the best available account ([`best`]) and retries the failed turn's
//! prompt there, once ([`super::actor`]). Every account takes part, but a fallback account
//! ([`super::AccountConfig::fallback`]) comes after every other available one, whatever its
//! room: it is used only once every rotating account of the provider is limited. On a host
//! whose hub gives it logins, Hub (the hub's proxy, which picks a login with room itself) comes
//! first, then the hub's logins, then every account of the host's own, which runs only once
//! the hub's accounts of the provider are limited, or when the hub has none of the provider. An account is
//! available when it is of the session's own provider, is not the failing one, has an adapter,
//! and is not limited: no window of its usage ([`crate::usage`]) is at 100% before it resets,
//! it has not hit a limit since its reset time, nor been unreachable in the last
//! [`UNREACHABLE`], and it has not failed to log in since it last worked ([`Limits`]). An
//! endpoint account reports no usage, so it ranks as one whose usage is not known. Among rotating or fallback accounts alike, those whose usage is known
//! come before those whose usage is not,
//! which may be used up or logged out without herder knowing. Among them the one refilled
//! soonest is best, as what it has left is lost at its reset anyway; then the one with the most
//! quota left, then by id. The session keeps its model, so a failover never changes provider or
//! model. A session pinned to its account (created with `failover_pin`, else by
//! [`FailoverConfig::pin`]) never fails over.
//!
//! A `create_session` naming a provider instead of an account starts on its best available
//! account the same way.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use herder_protocol::{AccountId, Provider, Timestamp, UsageWindow};
use serde::Deserialize;
use tokio::sync::watch;

use super::{Accounts, Adapters};
use crate::usage::Windows;

/// How long an account that hit its limit is passed over when its provider gives no reset time.
pub const UNKNOWN_RESET: Duration = Duration::from_secs(30 * 60);

/// How long an account whose endpoint could not be reached is passed over; a session with no
/// other account to move to retries on it after that.
pub const UNREACHABLE: Duration = Duration::from_secs(3 * 60);

/// How sessions fail over: the `[failover]` table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FailoverConfig {
    /// Whether sessions stay on their account when it hits a limit.
    pub pin: bool,
}

impl FailoverConfig {
    /// The settings as clients see them.
    pub fn settings(&self) -> herder_protocol::FailoverSettings {
        herder_protocol::FailoverSettings { pin: self.pin }
    }
}

/// Accounts failover passes over: those that hit a limit, until they may be chosen again, and
/// those that need logging in again, since when, until they work again. Sessions on an account
/// that needs logging in hold their prompts until it is cleared ([`Limits::logins`]).
#[derive(Debug)]
pub(crate) struct Limits {
    until: Mutex<HashMap<AccountId, Timestamp>>,
    logged_out: watch::Sender<BTreeMap<AccountId, Timestamp>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            until: Mutex::default(),
            logged_out: watch::Sender::new(BTreeMap::new()),
        }
    }
}

impl Limits {
    /// `account_id` hit its limit at `now`: it is passed over until the latest reset of its
    /// windows at 100%, or for [`UNKNOWN_RESET`] when none says. A hit only ever extends the
    /// wait: one without a reset time must not cut short a known later one, such as a weekly
    /// window's.
    pub(crate) fn hit(&self, account_id: &AccountId, windows: &[UsageWindow], now: Timestamp) {
        let until = windows
            .iter()
            .filter(|window| window.used_percent >= 100.0)
            .filter_map(|window| window.resets_at)
            .filter(|resets_at| *resets_at > now)
            .max()
            .unwrap_or_else(|| now + UNKNOWN_RESET);
        let mut limits = lock(&self.until);
        let entry = limits.entry(account_id.clone()).or_insert(until);
        *entry = (*entry).max(until);
    }

    /// `account_id` could not reach its endpoint at `now`: it is passed over until
    /// [`UNREACHABLE`] from now, or longer if it already was, until the returned time.
    pub(crate) fn unreachable(&self, account_id: &AccountId, now: Timestamp) -> Timestamp {
        let mut limits = lock(&self.until);
        let entry = limits
            .entry(account_id.clone())
            .or_insert(now + UNREACHABLE);
        *entry = (*entry).max(now + UNREACHABLE);
        *entry
    }

    /// `account_id` failed to log in at `now`: it needs logging in again, and is passed over,
    /// until it works again. Whether that is news, as it worked until now.
    pub(crate) fn logged_out(&self, account_id: &AccountId, now: Timestamp) -> bool {
        self.logged_out.send_if_modified(|logged_out| {
            if logged_out.contains_key(account_id) {
                return false;
            }
            logged_out.insert(account_id.clone(), now);
            true
        })
    }

    /// `account_id` worked: it was logged in again, a turn on it completed, or it reported its
    /// usage. Whether that is news, as it needed logging in until now.
    pub(crate) fn worked(&self, account_id: &AccountId) -> bool {
        self.logged_out
            .send_if_modified(|logged_out| logged_out.remove(account_id).is_some())
    }

    /// Since when `account_id` needs logging in again, if it does.
    pub(crate) fn needs_login(&self, account_id: &AccountId) -> Option<Timestamp> {
        self.logged_out.borrow().get(account_id).copied()
    }

    /// Every account that needs logging in again, kept current as accounts fail and work.
    pub(crate) fn logins(&self) -> watch::Receiver<BTreeMap<AccountId, Timestamp>> {
        self.logged_out.subscribe()
    }

    /// Whether `account_id` is logged out, or hit a limit that has not reset by `now`.
    pub(crate) fn limited(&self, account_id: &AccountId, now: Timestamp) -> bool {
        self.needs_login(account_id).is_some()
            || lock(&self.until)
                .get(account_id)
                .is_some_and(|until| *until > now)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Every update is a single insert or remove that leaves it consistent, even mid-panic.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What an account is picked from.
pub(crate) struct Choice<'a> {
    pub(crate) accounts: &'a Accounts,
    pub(crate) adapters: &'a Adapters,
    pub(crate) usage: &'a Windows,
    pub(crate) limits: &'a Limits,
    pub(crate) now: Timestamp,
}

/// The available account of `provider` with known usage and the most quota left, other than
/// `except`, if any is available: Hub, which picks one of the hub's logins itself, then one of
/// those logins, and one of the host's own accounts only when none of the hub's is; a fallback
/// account only when no rotating one is.
pub(crate) fn best(
    choice: &Choice<'_>,
    provider: &Provider,
    except: Option<&AccountId>,
) -> Option<AccountId> {
    choice.adapters.get(provider)?;
    choice
        .accounts
        .iter()
        .filter(|(id, account)| {
            account.provider == *provider
                && Some(*id) != except
                && !choice.limits.limited(id, choice.now)
        })
        .filter_map(|(id, account)| {
            let usage = choice.usage.get(id);
            Some((
                (hub_rank(id), account.fallback),
                usage.is_none(),
                room(usage, choice.now)?,
                id,
            ))
        })
        // Hub first, then the hub's logins, then rotating accounts, then known usage, then refilled
        // soonest, then most quota left; ids break ties, as the map is ordered by id.
        .min_by(|(a_rank, a_unknown, a, _), (b_rank, b_unknown, b, _)| {
            a_rank
                .cmp(b_rank)
                .then(a_unknown.cmp(b_unknown))
                .then_with(|| match (a.refilled, b.refilled) {
                    (Some(a), Some(b)) => a.cmp(&b),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                })
                .then(b.left.total_cmp(&a.left))
        })
        .map(|(_, _, _, id)| id.clone())
}

/// Where account `id` comes in the order [`best`] picks in: Hub, the hub's logins, the rest.
fn hub_rank(id: &AccountId) -> u8 {
    if super::is_hub_proxy_account(id) {
        0
    } else if super::is_hub_login_account(id) {
        1
    } else {
        2
    }
}

/// What an account has left.
struct Room {
    /// Its fullest window's share left, in percent.
    left: f64,
    /// When its last window still in use resets, if any says: from then on it is full again.
    refilled: Option<Timestamp>,
}

/// The room on an account with `windows`, or `None` when a window is used up and has not reset
/// by `now`. Windows that reset are empty.
fn room(windows: Option<&Vec<UsageWindow>>, now: Timestamp) -> Option<Room> {
    let mut used: f64 = 0.0;
    let mut refilled = None;
    for window in windows.into_iter().flatten() {
        if window.resets_at.is_some_and(|resets_at| resets_at <= now) {
            continue;
        }
        if window.used_percent >= 100.0 {
            return None;
        }
        used = used.max(window.used_percent);
        refilled = refilled.max(window.resets_at);
    }
    Some(Room {
        left: 100.0 - used,
        refilled,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use herder_adapters::fake::FakeAdapter;

    use super::*;
    use crate::session::AccountConfig;

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    fn window(used_percent: f64, resets_at: &str) -> UsageWindow {
        UsageWindow {
            window: "five_hour".into(),
            used_percent,
            resets_at: Some(at(resets_at)),
        }
    }

    fn accounts(entries: &[(&str, Provider)]) -> Accounts {
        entries
            .iter()
            .map(|(id, provider)| {
                let account = AccountConfig {
                    provider: provider.clone(),
                    label: id.to_string(),
                    config_dir: None,
                    fallback: false,
                    endpoint: None,
                };
                (AccountId::new(*id), account)
            })
            .collect()
    }

    fn adapters(providers: &[Provider]) -> Adapters {
        let mut adapters = Adapters::new();
        for provider in providers {
            adapters.register(provider.clone(), Arc::new(FakeAdapter::new("/nowhere")));
        }
        adapters
    }

    struct Case {
        accounts: Accounts,
        adapters: Adapters,
        usage: Windows,
        limits: Limits,
        now: Timestamp,
    }

    impl Case {
        fn new(entries: &[(&str, Provider)]) -> Self {
            Self {
                accounts: accounts(entries),
                adapters: adapters(&[Provider::Claude, Provider::Codex, Provider::Cursor]),
                usage: Windows::new(),
                limits: Limits::default(),
                now: at("2026-10-02T12:00:00Z"),
            }
        }

        fn next(&self, failing: &str) -> Option<String> {
            let choice = Choice {
                accounts: &self.accounts,
                adapters: &self.adapters,
                usage: &self.usage,
                limits: &self.limits,
                now: self.now,
            };
            let provider = &self.accounts[&AccountId::new(failing)].provider;
            best(&choice, provider, Some(&AccountId::new(failing))).map(|id| id.to_string())
        }

        fn any(&self, provider: Provider) -> Option<String> {
            let choice = Choice {
                accounts: &self.accounts,
                adapters: &self.adapters,
                usage: &self.usage,
                limits: &self.limits,
                now: self.now,
            };
            best(&choice, &provider, None).map(|id| id.to_string())
        }

        fn usage(&mut self, id: &str, windows: Vec<UsageWindow>) {
            self.usage.insert(AccountId::new(id), windows);
        }

        fn fallback(&mut self, id: &str) {
            if let Some(account) = self.accounts.get_mut(&AccountId::new(id)) {
                account.fallback = true;
            }
        }
    }

    #[test]
    fn an_unreachable_account_is_passed_over_for_a_while_and_a_limit_is_not_cut_short() {
        let mut case = Case::new(&[("a", Provider::Claude), ("b", Provider::Claude)]);
        let a = AccountId::new("a");
        assert_eq!(
            case.limits.unreachable(&a, case.now),
            case.now + UNREACHABLE
        );
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("b"));
        case.now += UNREACHABLE;
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("a"));
        // An unreachable endpoint never shortens a limit's longer wait.
        case.limits.hit(&a, &[], case.now);
        assert_eq!(
            case.limits.unreachable(&a, case.now),
            case.now + UNKNOWN_RESET
        );
        assert!(case.limits.needs_login(&a).is_none());
    }

    #[test]
    fn a_fallback_account_is_used_only_once_every_rotating_one_is_limited() {
        let mut case = Case::new(&[
            ("a", Provider::Claude),
            ("b", Provider::Claude),
            ("c", Provider::Claude),
        ]);
        case.fallback("a");
        // A rotating account comes first even with less room left, or usage unknown.
        case.usage("a", vec![window(0.0, "2026-10-02T13:00:00Z")]);
        case.usage("b", vec![window(90.0, "2026-10-02T15:00:00Z")]);
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("b"));
        assert_eq!(case.next("c").as_deref(), Some("b"));
        assert_eq!(case.next("b").as_deref(), Some("c"));
        // Once every rotating one is at its limit or logged out, the fallback takes over.
        case.usage("b", vec![window(100.0, "2026-10-02T15:00:00Z")]);
        assert_eq!(case.next("c").as_deref(), Some("a"));
        case.limits.logged_out(&AccountId::new("c"), case.now);
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("a"));
        // As soon as a rotating one is available again, it is preferred.
        case.limits.worked(&AccountId::new("c"));
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("c"));
        case.limits.hit(&AccountId::new("c"), &[], case.now);
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("a"));
    }

    #[test]
    fn the_hubs_logins_come_before_the_hosts_own_accounts() {
        let mut case = Case::new(&[
            ("claude-main", Provider::Claude),
            ("vault-claude-ada", Provider::Claude),
            ("vault-claude-bo", Provider::Claude),
            ("codex", Provider::Codex),
        ]);
        // Even a fallback hub login with less room left comes before the host's own.
        case.fallback("vault-claude-ada");
        case.usage("claude-main", vec![window(0.0, "2026-10-02T13:00:00Z")]);
        case.usage(
            "vault-claude-ada",
            vec![window(80.0, "2026-10-02T13:00:00Z")],
        );
        case.usage(
            "vault-claude-bo",
            vec![window(90.0, "2026-10-02T13:00:00Z")],
        );
        assert_eq!(
            case.any(Provider::Claude).as_deref(),
            Some("vault-claude-bo")
        );
        assert_eq!(case.next("claude-main").as_deref(), Some("vault-claude-bo"));
        assert_eq!(
            case.next("vault-claude-bo").as_deref(),
            Some("vault-claude-ada")
        );
        // Only once every hub login is limited does the host's own run.
        case.usage(
            "vault-claude-ada",
            vec![window(100.0, "2026-10-02T13:00:00Z")],
        );
        assert_eq!(case.next("vault-claude-bo").as_deref(), Some("claude-main"));
        // A provider the hub has no login of runs on the host's own.
        assert_eq!(case.any(Provider::Codex).as_deref(), Some("codex"));
    }

    #[test]
    fn hub_comes_first_then_the_hubs_logins() {
        let case = Case::new(&[
            ("claude-main", Provider::Claude),
            ("hub-claude", Provider::Claude),
            ("vault-claude-ada", Provider::Claude),
        ]);
        // Hub picks a login with room itself: a new session starts on it.
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("hub-claude"));
        assert_eq!(case.next("claude-main").as_deref(), Some("hub-claude"));
        // Off Hub at a limit, a pinned hub login comes before the host's own.
        assert_eq!(case.next("hub-claude").as_deref(), Some("vault-claude-ada"));
    }

    #[test]
    fn the_same_providers_account_with_most_quota_left_comes_first() {
        let mut case = Case::new(&[
            ("a", Provider::Claude),
            ("b", Provider::Claude),
            ("c", Provider::Claude),
            ("d", Provider::Claude),
        ]);
        // Unknown usage counts as untouched; ties go by id.
        assert_eq!(case.next("a").as_deref(), Some("b"));
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("a"));
        case.usage("a", vec![window(50.0, "2026-10-02T15:00:00Z")]);
        case.usage("b", vec![window(80.0, "2026-10-02T15:00:00Z")]);
        case.usage("c", vec![window(10.0, "2026-10-02T15:00:00Z")]);
        case.usage("d", vec![window(30.0, "2026-10-02T15:00:00Z")]);
        assert_eq!(case.next("a").as_deref(), Some("c"));
        // Every account takes part, without opting in.
        assert_eq!(case.next("c").as_deref(), Some("d"));
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("c"));
        // A window used up excludes the account until it resets.
        case.usage("c", vec![window(100.0, "2026-10-02T15:00:00Z")]);
        assert_eq!(case.next("a").as_deref(), Some("d"));
        // Once it resets it is available again, behind those whose quota runs out at 15:00.
        case.usage("c", vec![window(100.0, "2026-10-02T11:00:00Z")]);
        assert_eq!(case.next("a").as_deref(), Some("d"));
        case.limits.logged_out(&AccountId::new("b"), case.now);
        case.limits.logged_out(&AccountId::new("d"), case.now);
        assert_eq!(case.next("a").as_deref(), Some("c"));
    }

    #[test]
    fn accounts_of_other_providers_are_never_chosen() {
        let mut case = Case::new(&[
            ("claude-a", Provider::Claude),
            ("codex", Provider::Codex),
            ("cursor", Provider::Cursor),
        ]);
        assert_eq!(case.next("claude-a"), None);
        assert_eq!(case.next("codex"), None);
        assert_eq!(case.any(Provider::Grok), None);
        // Without its provider's adapter, a session has nowhere to go.
        case.accounts = accounts(&[
            ("claude-a", Provider::Claude),
            ("claude-b", Provider::Claude),
        ]);
        case.adapters = adapters(&[Provider::Codex]);
        assert_eq!(case.next("claude-a"), None);
        assert_eq!(case.any(Provider::Claude), None);
    }

    #[test]
    fn an_account_that_hit_its_limit_waits_for_its_reset() {
        let mut case = Case::new(&[
            ("a", Provider::Claude),
            ("b", Provider::Claude),
            ("c", Provider::Claude),
        ]);
        // The reset of its used-up window, as reported.
        let used_up = [window(100.0, "2026-10-02T14:00:00Z")];
        case.limits.hit(&AccountId::new("b"), &used_up, case.now);
        // No reset time known: thirty minutes.
        case.limits.hit(&AccountId::new("a"), &[], case.now);
        assert_eq!(case.next("c"), None);
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("c"));
        case.now = at("2026-10-02T12:31:00Z");
        assert_eq!(case.next("c").as_deref(), Some("a"));
        assert_eq!(case.next("a").as_deref(), Some("c"));
        case.now = at("2026-10-02T14:00:01Z");
        assert_eq!(case.next("a").as_deref(), Some("b"));
    }

    #[test]
    fn the_account_refilled_soonest_is_used_first() {
        let mut case = Case::new(&[
            ("a", Provider::Claude),
            ("b", Provider::Claude),
            ("c", Provider::Claude),
            ("d", Provider::Claude),
        ]);
        let weekly = |used_percent, resets_at: &str| UsageWindow {
            window: "seven_day".into(),
            ..window(used_percent, resets_at)
        };
        // "b" is full again in two days, "c" only in six: what "b" has left is lost sooner.
        case.usage(
            "b",
            vec![
                window(20.0, "2026-10-02T14:00:00Z"),
                weekly(70.0, "2026-10-04T12:00:00Z"),
            ],
        );
        case.usage(
            "c",
            vec![
                window(0.0, "2026-10-02T13:00:00Z"),
                weekly(10.0, "2026-10-08T12:00:00Z"),
            ],
        );
        // "d" says nothing about its resets, so it waits behind both.
        case.usage(
            "d",
            vec![UsageWindow {
                resets_at: None,
                ..window(0.0, "2026-10-02T13:00:00Z")
            }],
        );
        assert_eq!(case.next("a").as_deref(), Some("b"));
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("b"));
        assert_eq!(case.next("b").as_deref(), Some("c"));
        case.usage("c", vec![weekly(100.0, "2026-10-08T12:00:00Z")]);
        assert_eq!(case.next("b").as_deref(), Some("d"));
    }

    #[test]
    fn accounts_of_known_usage_come_before_unknown_ones() {
        let mut case = Case::new(&[
            ("a", Provider::Claude),
            ("b", Provider::Claude),
            ("c", Provider::Claude),
        ]);
        // "a" was never read, perhaps because its probe cannot log in; "b" has room left.
        case.usage("b", vec![window(90.0, "2026-10-02T15:00:00Z")]);
        assert_eq!(case.next("c").as_deref(), Some("b"));
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("b"));
        // Unknown ones still take over when no known one is available.
        case.usage("b", vec![window(100.0, "2026-10-02T15:00:00Z")]);
        assert_eq!(case.next("c").as_deref(), Some("a"));
    }

    #[test]
    fn a_logged_out_account_waits_until_it_works_again() {
        let case = Case::new(&[("a", Provider::Claude), ("b", Provider::Claude)]);
        let b = AccountId::new("b");
        assert!(case.limits.logged_out(&b, case.now));
        // A later failure is no news, and keeps the time it first failed.
        assert!(
            !case
                .limits
                .logged_out(&b, case.now + Duration::from_secs(60))
        );
        assert_eq!(case.limits.needs_login(&b), Some(case.now));
        assert_eq!(case.next("a"), None);
        assert_eq!(case.any(Provider::Claude).as_deref(), Some("a"));
        assert!(case.limits.worked(&b));
        assert!(!case.limits.worked(&b));
        assert_eq!(case.limits.needs_login(&b), None);
        assert_eq!(case.next("a").as_deref(), Some("b"));
    }

    #[test]
    fn a_later_hit_never_shortens_the_wait() {
        let mut case = Case::new(&[("a", Provider::Claude), ("b", Provider::Claude)]);
        let weekly = [window(100.0, "2026-10-08T12:00:00Z")];
        case.limits.hit(&AccountId::new("b"), &weekly, case.now);
        // A hit without a reset time keeps the weekly wait, not thirty minutes.
        case.now = at("2026-10-02T13:00:00Z");
        case.limits.hit(&AccountId::new("b"), &[], case.now);
        case.now = at("2026-10-02T14:00:00Z");
        assert_eq!(case.next("a"), None);
        case.now = at("2026-10-08T12:00:01Z");
        assert_eq!(case.next("a").as_deref(), Some("b"));
    }
}
