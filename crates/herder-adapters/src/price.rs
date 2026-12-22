//! herder's API price table, for turns whose CLI reports tokens but no cost.
//!
//! Prices are the providers' list prices for their API, in US dollars per million tokens. The
//! daemon sets the live table from the model catalog it fetches (models.dev), which also knows
//! long-context tiers; a model it lacks falls back to the table bundled with this release. A
//! model neither knows gets no cost: its tokens still count, its cost does not.
//!
//! Models are matched on their bare id: a `provider/` prefix (OpenCode's `anthropic/...`), a
//! `[1m]`-style context suffix and a trailing `-YYYYMMDD` snapshot date are dropped first, so
//! `anthropic/claude-haiku-4-5-20251001` prices as `claude-haiku-4-5`.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use herder_protocol::TurnUsage;

/// What each kind of token costs, in US dollars per million.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    /// Input tokens, not read from or written to the cache.
    pub input: f64,
    /// Output tokens.
    pub output: f64,
    /// Input tokens read from the cache.
    pub cache_read: f64,
    /// Input tokens written to the cache.
    pub cache_write: f64,
}

/// A model's price: its rates, and the rates for a request whose prompt is longer.
#[derive(Clone, Debug, PartialEq)]
pub struct Price {
    /// The rates for a prompt no longer than every tier's size.
    pub rates: Rates,
    /// `(size, rates)`: the rates for a prompt of more than `size` tokens.
    pub tiers: Vec<(u64, Rates)>,
}

/// The live table the daemon sets from its model catalog, by bare id.
static LIVE: RwLock<Option<HashMap<String, Price>>> = RwLock::new(None);

/// Prices models from `prices`, keyed by bare id, before the bundled table.
pub fn set_live(prices: HashMap<String, Price>) {
    *LIVE.write().unwrap_or_else(PoisonError::into_inner) = Some(prices);
}

/// A Claude model: cache writes cost 1.25× input (the 5-minute cache).
const fn claude(input: f64, output: f64, cache_read: f64) -> Rates {
    Rates {
        input,
        output,
        cache_read,
        cache_write: input * 1.25,
    }
}

/// An OpenAI model: cached input costs a tenth of input, and there is no cache-write charge.
const fn openai(input: f64, output: f64) -> Rates {
    Rates {
        input,
        output,
        cache_read: input / 10.0,
        cache_write: 0.0,
    }
}

/// The table bundled with this release, for models the live table lacks.
const BUNDLED: &[(&str, Rates)] = &[
    ("claude-fable-5-2", claude(8.0, 40.0, 0.2)),
    ("claude-fable-5-1", claude(10.0, 50.0, 0.25)),
    ("claude-fable-5", claude(10.0, 50.0, 1.0)),
    ("claude-opus-5-6", claude(4.0, 20.0, 0.2)),
    ("claude-opus-5-5", claude(4.0, 20.0, 0.2)),
    ("claude-opus-5", claude(5.0, 25.0, 0.5)),
    ("claude-opus-4-8", claude(5.0, 25.0, 0.5)),
    ("claude-opus-4-7", claude(5.0, 25.0, 0.5)),
    ("claude-opus-4-6", claude(5.0, 25.0, 0.5)),
    ("claude-opus-4-5", claude(5.0, 25.0, 0.5)),
    ("claude-opus-4-1", claude(15.0, 75.0, 1.5)),
    ("claude-opus-4", claude(15.0, 75.0, 1.5)),
    ("claude-sonnet-5-6", claude(2.0, 10.0, 0.1)),
    ("claude-sonnet-5-5", claude(2.0, 10.0, 0.1)),
    ("claude-sonnet-5", claude(2.0, 10.0, 0.2)),
    ("claude-sonnet-4-6", claude(3.0, 15.0, 0.3)),
    ("claude-sonnet-4-5", claude(3.0, 15.0, 0.3)),
    ("claude-sonnet-4", claude(3.0, 15.0, 0.3)),
    ("claude-haiku-5-5", claude(0.1, 0.5, 0.01)),
    ("claude-haiku-4-5", claude(1.0, 5.0, 0.1)),
    ("gpt-5", openai(1.25, 10.0)),
    ("gpt-5-codex", openai(1.25, 10.0)),
    ("gpt-5.1", openai(1.25, 10.0)),
    ("gpt-5.1-codex", openai(1.25, 10.0)),
    ("gpt-5-mini", openai(0.25, 2.0)),
    ("gpt-5.1-codex-mini", openai(0.25, 2.0)),
];

/// What `usage`, one request's tokens, costs on `model` at its API prices; `None` for a model
/// no table knows. A prompt longer than a tier's size is priced at that tier.
pub fn estimate(model: &str, usage: &TurnUsage) -> Option<f64> {
    let prompt = usage.input + usage.cache_read + usage.cache_write;
    let rates = rates(bare(model), |price| {
        price
            .tiers
            .iter()
            .filter(|(size, _)| prompt > *size)
            .max_by_key(|(size, _)| *size)
            .map_or(price.rates, |(_, rates)| *rates)
    })?;
    Some(cost(&rates, usage))
}

/// `usage` with its cost estimated, when the CLI gave none. `usage` adds up a turn's requests,
/// whose own prompt lengths are unknown, so it is priced at the base rates: summed prompts
/// would cross a long-context tier that no single request did.
pub(crate) fn fill(mut usage: TurnUsage, model: Option<&str>) -> TurnUsage {
    if usage.cost_usd.is_none() {
        usage.cost_usd = model
            .and_then(|model| rates(bare(model), |price| price.rates))
            .map(|rates| cost(&rates, &usage));
        usage.cost_estimated = usage.cost_usd.is_some();
    }
    usage
}

/// The rates for bare id `model`: `pick` from the live table's price, else the bundled ones.
fn rates(model: &str, pick: impl FnOnce(&Price) -> Rates) -> Option<Rates> {
    let live = LIVE.read().unwrap_or_else(PoisonError::into_inner);
    if let Some(price) = live.as_ref().and_then(|live| live.get(model)) {
        return Some(pick(price));
    }
    BUNDLED
        .iter()
        .find(|(id, _)| *id == model)
        .map(|(_, rates)| *rates)
}

fn cost(rates: &Rates, usage: &TurnUsage) -> f64 {
    (usage.input as f64 * rates.input
        + usage.output as f64 * rates.output
        + usage.cache_read as f64 * rates.cache_read
        + usage.cache_write as f64 * rates.cache_write)
        / 1_000_000.0
}

/// What was spent since `spent`, given the running `total` a CLI reports; `spent` moves on to
/// `total`. A total that went down, as after the CLI restarted its count, counts as nothing.
pub(crate) fn spent_since(spent: &mut f64, total: f64) -> f64 {
    let since = (total - *spent).max(0.0);
    *spent = total;
    since
}

/// `model` without a provider prefix, context suffix or snapshot date.
fn bare(model: &str) -> &str {
    let model = model.rsplit_once('/').map_or(model, |(_, id)| id);
    let model = model.split_once('[').map_or(model, |(id, _)| id);
    match model.rsplit_once('-') {
        Some((id, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => id,
        _ => model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage() -> TurnUsage {
        TurnUsage {
            input: 1_000_000,
            output: 100_000,
            cache_read: 2_000_000,
            cache_write: 400_000,
            ..TurnUsage::default()
        }
    }

    #[test]
    fn a_known_model_is_priced_per_token_kind() {
        // 1M × $1 + 0.1M × $5 + 2M × $0.10 + 0.4M × $1.25.
        let cost = estimate("claude-haiku-4-5", &usage()).unwrap();
        assert!((cost - 2.2).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn sonnet_5_5_cache_reads_cost_ten_cents() {
        let reads = TurnUsage {
            cache_read: 1_000_000,
            ..TurnUsage::default()
        };
        let cost = estimate("claude-sonnet-5-5", &reads).unwrap();
        assert!((cost - 0.1).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn prefixes_suffixes_and_snapshot_dates_are_ignored() {
        let plain = estimate("claude-sonnet-4-5", &usage());
        assert!(plain.is_some());
        for model in [
            "claude-sonnet-4-5-20250929",
            "anthropic/claude-sonnet-4-5",
            "claude-sonnet-4-5[1m]",
        ] {
            assert_eq!(estimate(model, &usage()), plain, "{model}");
        }
        // A version is not a date, so `gpt-5.1` is not `gpt-5`.
        assert_ne!(
            estimate("gpt-5-mini", &usage()),
            estimate("gpt-5", &usage())
        );
    }

    #[test]
    fn fill_estimates_a_missing_cost() {
        let filled = fill(usage(), Some("claude-haiku-4-5"));
        assert!(filled.cost_estimated);
        assert!((filled.cost_usd.unwrap() - 2.2).abs() < 1e-9);
    }

    #[test]
    fn an_unknown_model_keeps_its_tokens_and_gets_no_cost() {
        for model in [Some("gpt-6-luna"), None] {
            let filled = fill(usage(), model);
            assert_eq!(filled, usage(), "{model:?}");
        }
    }

    #[test]
    fn the_live_table_prices_first_and_a_long_prompt_takes_its_tier() {
        let rates = |input: f64| Rates {
            input,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
        };
        // An id of its own, so other tests in this process see the bundled table.
        set_live(HashMap::from([(
            "live-test-model".to_owned(),
            Price {
                rates: rates(0.1),
                tiers: vec![(100_000, rates(0.5))],
            },
        )]));
        let prompt = |input: u64| TurnUsage {
            input,
            ..TurnUsage::default()
        };
        let short = estimate("live-test-model", &prompt(100_000)).unwrap();
        assert!((short - 0.01).abs() < 1e-9, "{short}");
        let long = estimate("anthropic/live-test-model", &prompt(200_000)).unwrap();
        assert!((long - 0.1).abs() < 1e-9, "{long}");
        // A turn's total is many requests, so it stays on the base rate.
        let filled = fill(prompt(200_000), Some("live-test-model"));
        assert!((filled.cost_usd.unwrap() - 0.02).abs() < 1e-9);
        // A model the live table lacks keeps its bundled price.
        assert!(estimate("claude-haiku-4-5", &usage()).is_some());
    }

    #[test]
    fn spent_since_takes_the_difference_of_running_totals() {
        let mut spent = 0.0;
        assert_eq!(spent_since(&mut spent, 0.25), 0.25);
        assert_eq!(spent_since(&mut spent, 0.75), 0.5);
        assert_eq!(spent_since(&mut spent, 0.5), 0.0);
        assert_eq!(spent, 0.5);
    }

    #[test]
    fn fill_keeps_the_cli_s_own_cost() {
        let reported = TurnUsage {
            cost_usd: Some(0.5),
            ..usage()
        };
        assert_eq!(fill(reported.clone(), Some("claude-haiku-4-5")), reported);
    }
}
