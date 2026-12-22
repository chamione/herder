//! A machine's page as the web app words it: how this browser reaches it (its connection
//! card and round trips), what fits on it, and where its herder update stands. Unit tests
//! cover the words; the page itself is `machine_view`.

use herder_client_core::{ConnectionQuality, ConnectionState, Machine, RouteKind, route_kind};
use herder_protocol::{PermissionMode, Timestamp, UpdateStage};

/// How good a link is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Good,
    Fair,
    Poor,
}

impl Level {
    /// The class of its dot: a colour and a shape.
    pub fn class(self) -> &'static str {
        match self {
            Level::Good => "online",
            Level::Fair => "connecting",
            Level::Poor => "offline",
        }
    }
}

/// A link's verdict from its round trips.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub level: Level,
    pub summary: String,
    pub advice: String,
}

/// The verdict on `quality`, as the apps give it; `None` until a round trip was measured.
pub fn verdict(quality: &ConnectionQuality) -> Option<Verdict> {
    let average = quality.average_rtt_ms?;
    let (low, high) = (
        quality.min_rtt_ms.unwrap_or(average),
        quality.max_rtt_ms.unwrap_or(average),
    );
    let spread = high.saturating_sub(low);
    let (level, summary, advice) = if quality.missed_pongs > 0 {
        (
            Level::Poor,
            format!(
                "{} ping{} went unanswered",
                quality.missed_pongs,
                if quality.missed_pongs == 1 { "" } else { "s" }
            ),
            "The network drops packets or the machine stalls. Check its load, and its network \
             or VPN.",
        )
    } else if average >= 300 {
        (
            Level::Poor,
            format!("Slow: {average} ms on average"),
            "Sending and streaming will lag. A direct route (not relayed) or a closer network \
             helps.",
        )
    } else if spread >= 200 && spread > average {
        (
            Level::Fair,
            format!("Unsteady: {low}–{high} ms"),
            "Round trips vary a lot, often Wi-Fi or a busy uplink.",
        )
    } else if average >= 120 {
        (Level::Fair, format!("Usable: {average} ms on average"), "")
    } else {
        (Level::Good, format!("Fast: {average} ms on average"), "")
    };
    Some(Verdict {
        level,
        summary,
        advice: advice.to_owned(),
    })
}

/// The numbers of the round trips: the latest, the average, the range and the pings missed.
pub fn trip_stats(quality: &ConnectionQuality) -> [(&'static str, String); 4] {
    let ms = |value: Option<u32>| value.map_or("—".to_owned(), |ms| format!("{ms} ms"));
    [
        ("Round trip", ms(quality.last_rtt_ms)),
        ("Average", ms(quality.average_rtt_ms)),
        (
            "Range",
            match (quality.min_rtt_ms, quality.max_rtt_ms) {
                (Some(low), Some(high)) => format!("{low}–{high} ms"),
                _ => "—".to_owned(),
            },
        ),
        ("Missed", quality.missed_pongs.to_string()),
    ]
}

/// A round trip's bar class: fast, usable or slow.
pub fn trip_class(ms: u32) -> &'static str {
    match ms {
        300.. => "poor",
        120.. => "fair",
        _ => "good",
    }
}

/// The name of the route an address takes.
pub fn route_name(address: &str, machines: &[Machine]) -> String {
    match route_kind(address.to_owned()) {
        RouteKind::HomeNetwork => "Local network".to_owned(),
        RouteKind::OwnVpn { .. } => "Your WireGuard".to_owned(),
        RouteKind::Direct => "Internet".to_owned(),
        RouteKind::SystemVpn => "Tailscale".to_owned(),
        RouteKind::HubWireGuard => "herder’s VPN".to_owned(),
        RouteKind::Tunnel => "Tunnel".to_owned(),
        RouteKind::Hub { hub } => format!(
            "Through {}",
            machines
                .iter()
                .find(|m| m.host_id == hub)
                .map_or("a hub", |m| m.name.as_str())
        ),
        RouteKind::CloudflareRelay => "Cloudflare relay".to_owned(),
    }
}

/// An address as a row shows it: a route through a hub names the hub.
pub fn address_label(address: &str, machines: &[Machine]) -> String {
    match route_kind(address.to_owned()) {
        RouteKind::Hub { .. } => route_name(address, machines).to_lowercase(),
        _ => address.to_owned(),
    }
}

/// Whether this browser can connect through `address`: a browser has only WebSockets, so a
/// tunnel's `wss://` address or a route through a hub (docs/specs/web-app.md).
pub fn browser_reaches(address: &str) -> bool {
    address.starts_with("wss://")
        || address.starts_with("ws://")
        || matches!(
            route_kind(address.to_owned()),
            RouteKind::Hub { .. } | RouteKind::Tunnel
        )
}

/// What the connection card says about `machine`, row by row: label, value, and whether the
/// value is an address. A row with nothing to say is left out.
pub fn connection_rows(
    machine: &Machine,
    machines: &[Machine],
    now: Timestamp,
) -> Vec<(&'static str, String, bool)> {
    let mut rows = Vec::new();
    let connected = machine.connection == ConnectionState::Connected;
    if let (true, Some(address)) = (connected, &machine.address) {
        rows.push((
            "Route",
            format!("{} · WebSocket", route_name(address, machines)),
            false,
        ));
        if !matches!(route_kind(address.clone()), RouteKind::Hub { .. }) {
            rows.push(("Address", address.clone(), true));
        }
    }
    let quality = &machine.quality;
    if let (true, Some(last)) = (connected, quality.last_rtt_ms) {
        let average = quality
            .average_rtt_ms
            .map(|average| format!(" · {average} ms on average"))
            .unwrap_or_default();
        rows.push(("Round trip", format!("{last} ms{average}"), false));
        if let Some(verdict) = verdict(quality).filter(|v| v.level != Level::Good) {
            let said: Vec<&str> = [verdict.summary.as_str(), verdict.advice.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
            rows.push(("Link", said.join(". "), false));
        }
    }
    if let (true, Some(since)) = (connected, quality.connected_since) {
        rows.push((
            "Connected for",
            duration(now.as_second() - since.as_second()),
            false,
        ));
    }
    if quality.reconnects > 0 {
        rows.push((
            "Reconnects",
            format!("{} since the app opened", quality.reconnects),
            false,
        ));
    }
    if let ConnectionState::Disconnected { error } = &machine.connection
        && !error.is_empty()
    {
        rows.push(("Why", explain(error), false));
    }
    if !machine.addresses.iter().any(|a| browser_reaches(a)) {
        rows.push((
            "Browser",
            "No wss:// address: a browser reaches a machine only through a tunnel or its hub. \
             Add one under Public addresses, or link it to a hub."
                .to_owned(),
            false,
        ));
    }
    rows
}

/// A disconnection as the person can act on it.
pub fn explain(error: &str) -> String {
    if error.contains("not signed in to the hub") {
        return "Sign in to your hub first: this browser reaches it through the hub.".to_owned();
    }
    let digits = |rest: &str| rest.chars().take_while(char::is_ascii_digit).collect();
    let theirs: Option<String> = error
        .split_once("this daemon speaks ")
        .map(|(_, rest)| digits(rest));
    let ours: Option<String> = error
        .split_once("protocol version ")
        .map(|(_, rest)| digits(rest));
    match (theirs, ours) {
        (Some(theirs), Some(ours)) => format!(
            "Runs a different herder (protocol {theirs}; this app speaks {ours}). Update one of \
             them to connect."
        ),
        _ => error.to_owned(),
    }
}

/// `seconds` as "42s", "3m 5s" or "2h 10m".
pub fn duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m {s}s"),
        _ => format!("{h}h {m}m"),
    }
}

/// About how many turns fit on a machine at once: a core and 2 GB of memory each, leaving a
/// quarter of its cores to everything else.
pub fn fit(cores: u32, memory_bytes: u64) -> u64 {
    (u64::from(cores) * 3 / 4).min(memory_bytes >> 31).max(1)
}

/// "16 GB, 8 cores · about 6 fit", under "Turns at once".
pub fn fit_hint(cores: u32, memory_bytes: u64) -> String {
    let memory = (memory_bytes + (1 << 29)) >> 30;
    format!(
        "{memory} GB, {cores} cores · about {} fit",
        fit(cores, memory_bytes)
    )
}

/// Where an update of the machine's herder stands, in words; `None` before one started.
pub fn update_text(update: Option<&UpdateStage>) -> Option<String> {
    Some(match update? {
        UpdateStage::WaitingForIdle { running_turns } => match running_turns {
            1 => "Waiting for 1 turn to finish".to_owned(),
            n => format!("Waiting for {n} turns to finish"),
        },
        UpdateStage::Downloading { from, to } => format!("Downloading {to} (from {from})"),
        UpdateStage::Restarting { to, .. } => format!("Restarting on {to}"),
        UpdateStage::UpToDate { version } => format!("Up to date: {version}"),
        UpdateStage::Failed { reason } => format!("Update failed: {reason}"),
    })
}

/// Whether an update is underway: started, and not yet ended up to date or failed.
pub fn updating(update: Option<&UpdateStage>) -> bool {
    matches!(
        update,
        Some(
            UpdateStage::WaitingForIdle { .. }
                | UpdateStage::Downloading { .. }
                | UpdateStage::Restarting { .. }
        )
    )
}

/// The permission modes, least first, as the apps list them.
pub const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AutoEdit,
    PermissionMode::FullAccess,
];

/// A permission mode, in words.
pub fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "Read only",
        PermissionMode::Ask => "Ask",
        PermissionMode::AutoEdit => "Auto edit",
        PermissionMode::FullAccess => "Full access",
    }
}

/// A permission mode, as a form's value.
pub fn mode_key(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "read_only",
        PermissionMode::Ask => "ask",
        PermissionMode::AutoEdit => "auto_edit",
        PermissionMode::FullAccess => "full_access",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quality(average: u32, low: u32, high: u32, missed: u32) -> ConnectionQuality {
        ConnectionQuality {
            last_rtt_ms: Some(average),
            average_rtt_ms: Some(average),
            min_rtt_ms: Some(low),
            max_rtt_ms: Some(high),
            missed_pongs: missed,
            ..ConnectionQuality::default()
        }
    }

    #[test]
    fn a_link_is_judged_by_its_round_trips() {
        assert_eq!(verdict(&ConnectionQuality::default()), None);
        let said = |q| verdict(&q).map(|v| (v.level, v.summary));
        assert_eq!(
            said(quality(40, 30, 60, 0)),
            Some((Level::Good, "Fast: 40 ms on average".into()))
        );
        assert_eq!(
            said(quality(150, 140, 170, 0)),
            Some((Level::Fair, "Usable: 150 ms on average".into()))
        );
        assert_eq!(
            said(quality(90, 20, 400, 0)),
            Some((Level::Fair, "Unsteady: 20–400 ms".into()))
        );
        assert_eq!(
            said(quality(350, 300, 400, 0)),
            Some((Level::Poor, "Slow: 350 ms on average".into()))
        );
        assert_eq!(
            said(quality(40, 30, 60, 2)),
            Some((Level::Poor, "2 pings went unanswered".into()))
        );
    }

    #[test]
    fn what_fits_on_a_machine_leaves_room_for_everything_else() {
        assert_eq!(fit_hint(8, 16 << 30), "16 GB, 8 cores · about 6 fit");
        assert_eq!(fit_hint(16, 8 << 30), "8 GB, 16 cores · about 4 fit");
        assert_eq!(fit(1, 1 << 30), 1);
    }

    #[test]
    fn a_browser_reaches_tunnels_and_hubs_only() {
        assert!(browser_reaches("wss://box.example.com"));
        assert!(browser_reaches("hub://home-hub"));
        assert!(!browser_reaches("192.168.1.4:7447"));
        assert!(!browser_reaches("box.tailnet.ts.net:7447"));
    }

    #[test]
    fn a_protocol_mismatch_says_to_update() {
        assert_eq!(
            explain("this daemon speaks 9, this client protocol version 8"),
            "Runs a different herder (protocol 9; this app speaks 8). Update one of them to \
             connect."
        );
        assert_eq!(explain("refused"), "refused");
        assert_eq!(duration(3725), "1h 2m");
        assert_eq!(duration(65), "1m 5s");
    }

    #[test]
    fn an_update_says_where_it_stands() {
        assert_eq!(update_text(None), None);
        let waiting = UpdateStage::WaitingForIdle { running_turns: 2 };
        assert_eq!(
            update_text(Some(&waiting)).as_deref(),
            Some("Waiting for 2 turns to finish")
        );
        assert!(updating(Some(&waiting)));
        let done = UpdateStage::UpToDate {
            version: "0.9.0".into(),
        };
        assert_eq!(
            update_text(Some(&done)).as_deref(),
            Some("Up to date: 0.9.0")
        );
        assert!(!updating(Some(&done)));
    }
}
