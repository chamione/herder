//! The live model catalog: models.dev's database of models and prices, fetched at most once a
//! day and cached in the data directory, so pickers and the price table follow providers'
//! releases without a herder release. herder still curates the pickers: per provider, the
//! newest model of each line it names. Clients keep a bundled list for a host without one.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use herder_adapters::price::{Price, Rates};
use herder_protocol::{Provider, ProviderModel};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::providers::Providers;

/// Where the catalog comes from.
pub const URL: &str = "https://models.dev/api.json";

/// How old the cached catalog may get before it is fetched again.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// How often the cache's age is checked, the first time this long after the daemon starts.
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const FIRST_CHECK: Duration = Duration::from_secs(60);

const TIMEOUT: Duration = Duration::from_secs(30);

/// The most of models.dev herder reads; the whole database is a few megabytes.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// A line of models a picker offers: its models.dev family, and a few words on it.
struct Line {
    family: &'static str,
    detail: Option<&'static str>,
    /// The model `(id, name)` offered while models.dev lists none of the family, for a line
    /// limited to some accounts that it may leave out.
    fallback: Option<(&'static str, &'static str)>,
}

const fn line(family: &'static str, detail: Option<&'static str>) -> Line {
    Line {
        family,
        detail,
        fallback: None,
    }
}

/// What herder offers of each provider: the models.dev provider whose models its CLI takes,
/// the prefix its CLI wants on their ids, models the CLI takes by another name, and the lines,
/// in picker order. Cursor's models are not in models.dev, so clients keep its bundled list.
struct Curated {
    provider: Provider,
    source: &'static str,
    prefix: &'static str,
    aliases: &'static [(&'static str, &'static str, Option<&'static str>)],
    lines: &'static [Line],
}

const CURATED: &[Curated] = &[
    Curated {
        provider: Provider::Claude,
        source: "anthropic",
        prefix: "",
        // The Claude CLI's alias for its newest Opus, which new sessions start on.
        aliases: &[("opus", "Claude Opus (latest)", Some("Most capable"))],
        lines: &[
            line("claude-opus", None),
            line("claude-sonnet", Some("Fast, for everyday work")),
            line("claude-fable", None),
            // Verified organizations only; models.dev does not list it.
            Line {
                family: "claude-mythos",
                detail: Some("Verified organizations only"),
                fallback: Some(("claude-mythos-5-2", "Claude Mythos 5.2")),
            },
            line("claude-haiku", Some("Fastest")),
        ],
    },
    Curated {
        provider: Provider::Codex,
        source: "openai",
        prefix: "",
        aliases: &[],
        lines: &[
            line("gpt-sol", Some("Most capable")),
            line("gpt-luna", None),
        ],
    },
    Curated {
        provider: Provider::Grok,
        source: "xai",
        prefix: "",
        aliases: &[],
        lines: &[line("grok", None)],
    },
    Curated {
        provider: Provider::Opencode,
        source: "opencode",
        prefix: "opencode/",
        aliases: &[],
        lines: &[
            line("claude-opus", None),
            line("claude-sonnet", None),
            line("gpt-sol", None),
            line("grok", None),
            line("kimi", None),
            line("glm", None),
        ],
    },
];

/// The models.dev providers whose prices herder keeps, the first naming a model winning.
const PRICED: [&str; 4] = ["anthropic", "openai", "xai", "opencode"];

/// The parts of models.dev herder uses, by its provider id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog(BTreeMap<String, Source>);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Source {
    models: BTreeMap<String, Model>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Model {
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_date: Option<String>,
    /// `deprecated`, `beta`, or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost: Option<Cost>,
}

/// US dollars per million tokens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Cost {
    #[serde(flatten)]
    rates: CostRates,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tiers: Vec<CostTier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct CostRates {
    input: f64,
    output: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_write: Option<f64>,
}

/// The rates for a prompt over `tier.size` tokens, when `tier.kind` is `context`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct CostTier {
    #[serde(flatten)]
    rates: CostRates,
    tier: TierKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TierKind {
    #[serde(rename = "type")]
    kind: String,
    size: u64,
}

impl CostRates {
    /// The rates, a missing cache rate as plain input: models.dev names no discount.
    fn rates(&self) -> Rates {
        Rates {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read.unwrap_or(self.input),
            cache_write: self.cache_write.unwrap_or(self.input),
        }
    }
}

impl Catalog {
    /// models.dev's `api.json`, keeping only the providers herder offers or prices.
    pub fn parse(json: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Any {
            #[serde(default)]
            models: serde_json::Value,
        }
        let all: BTreeMap<String, Any> =
            serde_json::from_str(json).map_err(|err| format!("not models.dev's JSON: {err}"))?;
        let mut kept = BTreeMap::new();
        for (id, source) in all {
            if !PRICED.contains(&id.as_str()) {
                continue;
            }
            // A model herder cannot read is skipped, not the whole catalog.
            let models = match source.models {
                serde_json::Value::Object(models) => models
                    .into_iter()
                    .filter_map(|(key, model)| Some((key, serde_json::from_value(model).ok()?)))
                    .collect(),
                _ => BTreeMap::new(),
            };
            kept.insert(id, Source { models });
        }
        Ok(Self(kept))
    }

    /// The models each provider's pickers offer: its aliases, then the newest model of each
    /// line. A provider the catalog has none for is left out.
    pub fn offered(&self) -> HashMap<Provider, Vec<ProviderModel>> {
        let mut offered = HashMap::new();
        for curated in CURATED {
            let Some(source) = self.0.get(curated.source) else {
                continue;
            };
            let lines: Vec<ProviderModel> = curated
                .lines
                .iter()
                .filter_map(|line| {
                    let (id, name) = match newest(source, line.family) {
                        Some(model) => (model.id.as_str(), model.name.as_str()),
                        None => line.fallback?,
                    };
                    Some(ProviderModel {
                        id: format!("{}{id}", curated.prefix),
                        name: name.to_owned(),
                        detail: line.detail.map(str::to_owned),
                    })
                })
                .collect();
            // Fallbacks alone are no catalog: the bundled list serves better.
            if !curated
                .lines
                .iter()
                .any(|line| newest(source, line.family).is_some())
            {
                continue;
            }
            let aliases = curated
                .aliases
                .iter()
                .map(|(id, name, detail)| ProviderModel {
                    id: (*id).to_owned(),
                    name: (*name).to_owned(),
                    detail: detail.map(str::to_owned),
                });
            offered.insert(curated.provider.clone(), aliases.chain(lines).collect());
        }
        offered
    }

    /// Every priced model's price, by its id.
    pub fn prices(&self) -> HashMap<String, Price> {
        let mut prices = HashMap::new();
        for source in PRICED.iter().filter_map(|id| self.0.get(*id)) {
            for model in source.models.values() {
                let Some(cost) = &model.cost else { continue };
                let tiers = cost
                    .tiers
                    .iter()
                    .filter(|tier| tier.tier.kind == "context")
                    .map(|tier| (tier.tier.size, tier.rates.rates()))
                    .collect();
                prices.entry(model.id.clone()).or_insert(Price {
                    rates: cost.rates.rates(),
                    tiers,
                });
            }
        }
        prices
    }
}

/// The newest current model of `family` in `source`. A deprecated model is skipped, and so is
/// a variant: a model whose id is another one's of the family plus a suffix, such as
/// `-healthcare` or a `-YYYYMMDD` snapshot, but not a version's next number (`claude-opus-5`
/// and `claude-opus-5-6`).
fn newest<'a>(source: &'a Source, family: &str) -> Option<&'a Model> {
    let family: Vec<&Model> = source
        .models
        .values()
        .filter(|model| model.family.as_deref() == Some(family))
        .filter(|model| model.status.as_deref() != Some("deprecated"))
        .collect();
    family
        .iter()
        .filter(|model| {
            !family.iter().any(|other| {
                model
                    .id
                    .strip_prefix(other.id.as_str())
                    .and_then(|rest| rest.strip_prefix('-'))
                    .is_some_and(|suffix| {
                        !suffix.bytes().all(|b| b.is_ascii_digit()) || suffix.len() == 8
                    })
            })
        })
        .max_by(|a, b| (&a.release_date, &b.id).cmp(&(&b.release_date, &a.id)))
        .copied()
}

/// The cached catalog at `path`; `None` when there is none or it cannot be read.
pub fn load(path: &Path) -> Option<Catalog> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text)
        .map_err(|err| debug!("ignoring the model catalog {}: {err}", path.display()))
        .ok()
}

/// Whether the catalog cached at `path` is missing or older than [`MAX_AGE`].
fn stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .is_none_or(|age| age > MAX_AGE)
}

/// Fetches the catalog from `url` and caches it at `path`. Blocks on the network.
pub fn fetch(url: &str, path: &Path) -> Result<Catalog, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    let mut body = String::new();
    agent
        .get(url)
        .call()
        .map_err(|err| format!("cannot reach {url}: {err}"))?
        .body_mut()
        .as_reader()
        .take(MAX_BYTES)
        .read_to_string(&mut body)
        .map_err(|err| format!("cannot read {url}: {err}"))?;
    let catalog = Catalog::parse(&body)?;
    let json = serde_json::to_string(&catalog).map_err(|err| err.to_string())?;
    std::fs::write(path, json).map_err(|err| format!("cannot cache {}: {err}", path.display()))?;
    Ok(catalog)
}

/// Offers `catalog`'s models through `providers` and prices with it.
pub fn apply(catalog: &Catalog, providers: &Providers) {
    herder_adapters::price::set_live(catalog.prices());
    providers.set_models(catalog.offered());
}

/// Uses the catalog cached at `path` at once, then [`refresh`]es it from [`URL`] every
/// [`CHECK_INTERVAL`], until `shutdown`.
pub async fn run(
    path: PathBuf,
    providers: Providers,
    shutdown: tokio_util::sync::CancellationToken,
) {
    if let Some(catalog) = load(&path) {
        apply(&catalog, &providers);
    }
    let start = tokio::time::Instant::now() + FIRST_CHECK;
    let mut every = tokio::time::interval_at(start, CHECK_INTERVAL);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = every.tick() => refresh(URL, &path, &providers).await,
        }
    }
}

/// Fetches the catalog from `url` into `path` and uses it, when the cached one is missing or
/// older than [`MAX_AGE`] and this host has a provider CLI to offer models for. A failed fetch
/// keeps the last catalog.
async fn refresh(url: &str, path: &Path, providers: &Providers) {
    if !stale(path) || !providers.snapshot().iter().any(|status| status.installed) {
        return;
    }
    let fetched = {
        let (url, path) = (url.to_owned(), path.to_owned());
        tokio::task::spawn_blocking(move || fetch(&url, &path)).await
    };
    match fetched {
        Ok(Ok(catalog)) => apply(&catalog, providers),
        Ok(Err(err)) => debug!("cannot fetch the model catalog: {err}"),
        Err(err) => debug!("the model catalog fetch failed: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;

    use super::*;

    /// models.dev's providers herder reads, recorded on 2026-12-22 and trimmed to the fields it
    /// reads, with OpenCode's models cut to the lines herder offers and one provider it skips.
    const RECORDED: &str = include_str!("../fixtures/models.dev.json");

    fn catalog() -> Catalog {
        Catalog::parse(RECORDED).unwrap()
    }

    fn ids(models: &[ProviderModel]) -> Vec<&str> {
        models.iter().map(|model| model.id.as_str()).collect()
    }

    #[test]
    fn pickers_offer_the_newest_current_model_of_each_line() {
        let offered = catalog().offered();
        assert_eq!(
            ids(&offered[&Provider::Claude]),
            [
                "opus",
                "claude-opus-5-6",
                "claude-sonnet-5-6",
                "claude-fable-5-2",
                "claude-mythos-5-2",
                "claude-haiku-5-5"
            ]
        );
        // models.dev lists no Mythos, which verified organizations still get.
        let mythos = &offered[&Provider::Claude][4];
        assert_eq!(mythos.name, "Claude Mythos 5.2");
        assert_eq!(
            mythos.detail.as_deref(),
            Some("Verified organizations only")
        );
        assert_eq!(offered[&Provider::Claude][0].name, "Claude Opus (latest)");
        assert_eq!(offered[&Provider::Claude][2].name, "Claude Sonnet 5.6");
        // `gpt-6.2-sol-healthcare` is newer, but a variant of `gpt-6.2-sol`.
        assert_eq!(
            ids(&offered[&Provider::Codex]),
            ["gpt-6.2-sol", "gpt-6-luna"]
        );
        // `grok-4.20-…` sorts above `grok-4.7` by number, but was released before it.
        assert_eq!(ids(&offered[&Provider::Grok]), ["grok-4.7"]);
        // OpenCode's ids carry its prefix; its deprecated `grok-code` is gone.
        assert_eq!(
            ids(&offered[&Provider::Opencode]),
            [
                "opencode/claude-opus-5-6",
                "opencode/claude-sonnet-5-6",
                "opencode/gpt-6.2-sol",
                "opencode/grok-4.7",
                "opencode/kimi-k3",
                "opencode/glm-5.3"
            ]
        );
        assert!(!offered.contains_key(&Provider::Cursor));
    }

    #[test]
    fn prices_carry_cache_rates_and_long_context_tiers() {
        let prices = catalog().prices();
        let sonnet = &prices["claude-sonnet-5-5"];
        assert_eq!(sonnet.rates.cache_read, 0.1);
        assert_eq!(sonnet.rates.cache_write, 2.5);
        assert!(sonnet.tiers.is_empty());
        let haiku = &prices["claude-haiku-5-5"];
        assert_eq!(haiku.rates.input, 0.1);
        assert_eq!(haiku.tiers.len(), 1);
        let (size, long) = haiku.tiers[0];
        assert_eq!(size, 100_000);
        assert_eq!((long.input, long.output, long.cache_read), (0.5, 2.5, 0.05));
        // OpenAI names no cache-write rate for some models: writes cost plain input.
        let mini = &prices["gpt-5.4-mini"];
        assert_eq!(mini.rates.cache_write, mini.rates.input);
        // A provider herder does not price is not read.
        assert!(!prices.contains_key("x"));
    }

    #[test]
    fn a_mythos_models_dev_lists_replaces_the_fallback() {
        let json = r#"{"anthropic": {"models": {
            "claude-mythos-6": {"id": "claude-mythos-6", "name": "Claude Mythos 6",
                "family": "claude-mythos", "release_date": "2027-01-01"}
        }}}"#;
        let offered = Catalog::parse(json).unwrap().offered();
        assert_eq!(
            ids(&offered[&Provider::Claude]),
            ["opus", "claude-mythos-6"]
        );
    }

    #[test]
    fn a_model_herder_cannot_read_is_skipped() {
        let json = r#"{"anthropic": {"models": {
            "claude-opus-9": {"id": "claude-opus-9", "name": "Claude Opus 9",
                "family": "claude-opus", "release_date": "2027-01-01"},
            "broken": {"id": 7}
        }}}"#;
        let offered = Catalog::parse(json).unwrap().offered();
        assert_eq!(
            ids(&offered[&Provider::Claude]),
            ["opus", "claude-opus-9", "claude-mythos-5-2"]
        );
        assert!(Catalog::parse("not json").is_err());
        let empty = Catalog::parse(r#"{"anthropic": {"models": {}}}"#).unwrap();
        assert!(empty.offered().is_empty());
    }

    /// Serves `body` once over HTTP on a local port, as models.dev would.
    fn serve(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api.json", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            let _ = std::io::Read::read(&mut stream, &mut request);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        url
    }

    #[test]
    fn a_fetched_catalog_is_cached_and_fresh_until_a_day_old() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        assert!(load(&path).is_none());
        assert!(stale(&path));
        let fetched = fetch(&serve(RECORDED), &path).unwrap();
        assert_eq!(fetched, catalog());
        assert_eq!(load(&path), Some(fetched));
        assert!(!stale(&path));
        let old = SystemTime::now() - MAX_AGE - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(stale(&path));
    }

    /// Providers with a fake Claude CLI that answers `--version` when `installed`, and every
    /// other provider's CLI missing, whatever this machine has on `PATH`.
    fn providers(dir: &Path, installed: bool) -> Providers {
        let claude = dir.join("claude");
        if installed {
            std::fs::write(&claude, "#!/bin/sh\necho 2.1.0\n").unwrap();
            let mut permissions = std::fs::metadata(&claude).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
            std::fs::set_permissions(&claude, permissions).unwrap();
        }
        let mut binaries: HashMap<Provider, PathBuf> = crate::accounts::PROVIDERS
            .iter()
            .map(|provider| (provider.clone(), dir.join(provider.as_str())))
            .collect();
        binaries.insert(Provider::Claude, claude);
        Providers::new(binaries, crate::accounts::Clis::new())
    }

    fn claude_models(providers: &Providers) -> Vec<ProviderModel> {
        providers
            .snapshot()
            .into_iter()
            .find(|status| status.provider == Provider::Claude)
            .unwrap()
            .models
    }

    #[tokio::test]
    async fn a_host_with_a_provider_cli_fetches_the_catalog_and_offers_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let providers = providers(dir.path(), true);
        refresh(&serve(RECORDED), &path, &providers).await;
        assert!(path.exists());
        assert_eq!(claude_models(&providers)[0].id, "opus");
    }

    #[tokio::test]
    async fn a_host_without_a_provider_cli_fetches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let providers = providers(dir.path(), false);
        refresh(&serve(RECORDED), &path, &providers).await;
        assert!(!path.exists());
        assert!(claude_models(&providers).is_empty());
    }
}
