# The hub relays to every machine

Goal: expose one thing, the hub, at a public hostname, and reach every machine through it
from any network: no VPN, no Tailscale, no open port and no `cloudflared` on the machines,
laptops behind NAT included. Same security as a direct connection, and no worse on a bad
network.

Basecamp: P24 · The hub relays to every machine. Builds on
[public-access.md](public-access.md) (P23).

## What exists

- A client reaches a daemon over TLS 1.3 with the daemon's pinned certificate and its own
  device certificate, then a WebSocket and a hello. Through a Cloudflare Tunnel the same
  connection runs inside the binary frames of an outer WebSocket (P23), so Cloudflare
  relays ciphertext.
- Every host that is linked to a hub keeps an outbound control connection to it
  (`herder-protocol::replication`). The relay below sends a host no command. Since
  [P36](specs/scheduled-jobs.md) the hub does send work (scheduled runs and children) over
  this connection, but only to its owner's hosts ticked in its **Scheduled jobs** integration.
- The hub's CLIProxyAPI serves hosts' endpoint accounts at an address hosts must be able
  to dial (`cliproxyapi_endpoint`).

## Keeping control responsive during backup

Replication version 3 requires the host and hub to upgrade together. Control pairs the
device and registers presence, relay, provider accounts, work and secrets. With session
backup enabled the same device opens a second authenticated WebSocket with `backup_only`.
That socket can reconnect independently. It cannot register a relay, request secrets or
keep a disconnected machine online.

The backup hello returns durable event cursors and summary hashes. Hashes skip unchanged
metadata only. Every reconnect resumes events at the hub's cursors, including after a
restore. A host visits each session once per pass and waits for replies after 32 batches
or 256 KiB across all sessions. A larger indivisible record travels alone. A WebSocket
pong confirms that the hub has read preceding frames. Only a journal acknowledgement
advances the durable cursor.

### Checking an upgrade

1. Keep the existing pairing and upgrade the hub and hosts in the same maintenance
   window. Mixed replication versions disconnect after exchanging hellos.
2. Check for `hub control connected` in the host log. Open a new relay connection and
   check that the host lists the provider accounts the hub grants it.
3. Check backup independently. Create a test session, wait for it to appear on the hub,
   then verify that another change arrives after the session returns to idle. The
   machine page shows when the latest backed-up change happened.
4. If the host logs `backup paused`, inspect the reported error. A reachable hub or
   a working relay alone cannot tell you whether the journal is up to date.

## Design

```
app ───TLS(hub cert, device cert) + WS GET /machines/<host>──▶ hub ◀───TLS(hub cert, host's device cert) + WS GET /streams/<id>──── host
 │                                                             │                                                                  │
 └────────────────── TLS 1.3 (pinned host cert + device cert) + WebSocket + hello, end to end ────────────────────────────────────┘
```

The WebSocket upgrade request's path names the route (`herder-protocol::relay::RelayRoute`),
so a relayed connection needs no message of its own before the stream:

1. **The app asks the hub for the machine by path.** It opens an ordinary connection to
   the hub (direct, through a port forward or reverse proxy, or through the hub's tunnel
   URL), authenticated as every hub connection is, and sends the upgrade request for
   `/machines/<host_id>`. It does not wait for the answer: the first frames of its TLS
   to the host go out right behind the request.
2. **The hub asks the host to dial in, holding the app's bytes.** It reads the request and
   nothing after it, so the app's first frames wait in the hub's read buffer and the
   socket, bounded by TCP's window. It sends `HubMessage::RelayOpen { stream_id,
   device_id }` on the host's control connection. The host opens a dedicated outbound
   connection to the hub with its own device key and asks for `/streams/<stream_id>`.
3. **The hub answers both upgrades and splices the two.** `101` to the host, then to the
   app; from then on both connections carry binary frames only, and the hub copies each
   frame's bytes to the other side, the app's held frames first.
4. **The app and the host run a direct connection inside.** The app's TLS pins the host's
   certificate and presents its device certificate, then the WebSocket and hello. The host
   hands the stream to the same `serve` path a TCP socket or a tunnel's frames get.

A refusal is the upgrade's answer: an HTTP error status with a `RelayError` as JSON
(`relay_error.json`), then the hub closes the connection. The app's held frames are
dropped unread.

Every one of these runs inside the hub's own TLS, so a port forward, a reverse proxy and a
tunnel listener carry it alike: whatever is in front of the hub sees ciphertext, and only
the hub sees the path.

### The hub only forwards

The relay itself never drives a host. (Since [P36](specs/scheduled-jobs.md), the hub
may send work to its owner's own hosts, which is separate from the relay. It still never
drives other people's hosts.) Here it cannot:

- The inner TLS is between the app and the host. The hub holds neither's key, so it reads
  and alters nothing; a hub that tried to answer for the host fails the pin.
- The host authenticates the device by the certificate presented inside the stream and
  authorizes each command by that device's role, exactly as on a direct connection. Roles,
  passkeys and owner-only terminals are unchanged. `device_id` in `RelayOpen` is the hub's
  name for the device, used by the host for caps and logs only.
- `HubMessage::RelayOpen` asks the host for one thing: an outbound connection. It carries
  no command and no session data.

What the hub decides is whether to forward at all:

| Check | Refusal |
| --- | --- |
| The device is paired with the hub as a client (not a host device) | `forbidden` (403) |
| The host's control hello set `relay` | `unknown_host` (404) |
| The host is connected, and opens its end within 10 s | `host_offline` (503) |
| Streams open: at most 32 per device, 64 per host | `busy` (429) |

A path the hub does not know gets `404` with no body.

A host that is not connected gets 3 s to appear before `host_offline`: after a hub
restart the app and the host both reconnect, and the app must not lose that race.

A host opts out with `[hub] relay = false`. The default is on: the route only widens who
can *knock* (devices the hub knows, instead of devices on the LAN), never who gets in.

### Why each stream has its own connection

The control connection carries the request to open a stream, never its bytes.

- **Flow control is TCP's.** Each stream is its own connection on both legs, so a slow
  phone slows only its own replay. Multiplexing would need stream ids and credit windows
  written and tested by us, and the hub and host loops would have to stop handling one
  message at a time, which today is what makes a batch durable before its ack.
- **Each stream has its own queue.** A relayed terminal can send keystrokes while a
  backup socket waits for the hub to read an attachment. The streams still share link
  bandwidth, so congestion can increase latency.
- **Failures stay small.** A replication reconnect leaves open streams alone. A stream
  that breaks takes nothing else with it.
- **The hub's work is a copy loop.** One frame read, one frame written, back-pressure
  from the socket. No buffering beyond the frame in hand.

The cost is one more connection setup when a stream opens (TCP, TLS and upgrade from host
to hub). It is paid once per app connection, and the host is usually a millisecond from
the hub.

### Round trips

A direct connection costs four round trips: TCP, TLS, the upgrade, the hello. Through the
hub the app pays TCP and TLS to the hub, then sends its upgrade with the first flight of
its TLS to the host behind it, so the upgrade to the hub and the TLS to the host share a
round trip; then the upgrade to the host and the hello. Five round trips on the app's leg,
one more than direct, plus the host's dial-in on its own leg (TCP, TLS, upgrade, usually
on a short one).

A host could instead keep a spare connection to the hub open, saving the dial-in. That is
a connection per host held at all times and replaced after every stream, for three round
trips on the host's leg, which is a LAN or a datacenter for most hubs. The hub holds the
app's bytes instead; P26.8's test measures both legs.

### Layers and cost

Through the public hostname a message is wrapped, outermost first: Cloudflare's TLS, the
tunnel's WebSocket, the hub's TLS and WebSocket, the host's TLS and WebSocket. That is
about 100 bytes and two extra AES-GCM passes per message; no extra round trip once the
stream is open. Opening costs one more round trip than a direct connection on the app's
leg (see Round trips). P24.3 measures the forwarding overhead in a test, P26.8 the connect.

### How an app addresses a machine through the hub

A machine's address list (`Machine::addresses`) gains one form: `hub://<hub host id>`,
"through that hub". Client-core dials it by opening a connection to the hub machine of
that id in its own profile (racing the hub's addresses as usual, its tunnel URL included)
and asking for a stream to the machine.

- **Automatic.** When a hub lists a host with `FleetHost::relay` and the client has that
  host as a machine, client-core appends the hub's route to the machine's addresses if it
  is missing. Nothing to set up in the apps.
- **Last by default.** The route ranks after tunnel URLs: LAN, other, Tailscale, tunnel,
  hub. The user can reorder it like any address.
- **Fastest working route.** The existing race applies: direct addresses get their head
  start, the hub route answers when they do not. While connected through a later address
  the supervisor already probes earlier ones and moves back; that covers returning home.
- **Reconnects.** A relayed connection is a connection: the supervisor's grace, backoff and
  resume are unchanged, so a host or hub reconnect shows what a dropped direct connection
  shows and no more. P24.7 puts the relayed route through the bad-network harness.

`Machine::address` names the route in use, so the apps and the TUI can say "through
<hub>".

A device must already be paired with the host. Signing in to a new machine through the
hub needs links that name the hub route, which waits on P23.6.

### How a host reaches the hub from anywhere

The hub takes tunneled connections like a daemon does (`tunnel` in its config), so its
public hostname serves apps and hosts alike. A host's `[hub] address` may be a tunnel URL:

```toml
[hub]
address = "wss://hub.example.com"
```

A host that never leaves the hub's network keeps `host:port`. One that moves uses the
URL everywhere: replication is light, and at home apps still reach it directly.

In a cluster `cloudflared` is another pod, not loopback, so a hub's `tunnel` listener may
bind a non-loopback address (a host's still may not). What that gives up is the trust in `CF-Connecting-IP` behind the
per-client cap on unauthenticated connections; the total cap and the inner TLS do not
depend on it. `deploy/hub.yaml` restricts the port to the `cloudflared` namespace with a
NetworkPolicy, and the hub logs a warning for a non-loopback `tunnel`.

### The hub's CLIProxyAPI from anywhere

Only the hub is exposed, so the proxy is reached through it too:

- A hub with `cliproxyapi` and no `cliproxyapi_endpoint` sets
  `HubHello::cliproxyapi_relay`.
- The host already runs its hub logins' CLIs through a proxy of its own on loopback,
  which pins each request to its login. For each request that proxy now opens a relay
  connection to the hub at `/proxy` and speaks HTTP on it; the hub serves
  it, forwarding the request to its proxy (speaking the proxy's TLS itself when it has one)
  and streaming the answer back.
- The hub forwards everything but the proxy's management API, which stays reachable
  from the hub only.
- The proxy still checks the host's client key. The hub process sees that traffic in the
  clear, as the proxy beside it does; Cloudflare sees ciphertext. Nothing reads or stores a
  provider login.

A hub that sets `cliproxyapi_endpoint` keeps telling hosts that address, as today, and
forwards none. A host older than this ignores `cliproxyapi_relay`, so take the endpoint out
of a hub's config only once its hosts are updated. The alternative, a second public hostname for the proxy, would put it on the internet behind a
bearer key and show every prompt to Cloudflare.

Only a host device whose host holds a client key may open proxy streams, at most 64 at once.

## Is it safe on the public internet?

| Requirement | Status |
| --- | --- |
| No plaintext at the hub or Cloudflare | Inner TLS 1.3 between app and host. They see sizes and timing. |
| The hub cannot drive a host | It forwards bytes it cannot read; `RelayOpen` only asks for a connection. |
| Only known devices reach a host's handshake | The hub forwards for its paired client devices only, to hosts linked to it that opted in. |
| Host auth unchanged | Same `serve` path: device certificate, hello within 10 s, no command before the server hello. |
| Unauthenticated connections bounded | The hub's tunnel gate (P23.5) for strangers; per-device and per-host stream caps; the host counts relayed connections not yet signed in per hub device, as its tunnel gate does per client address. |
| Revocation | Revoking a device on the host works as before. Revoking it on the hub closes the route. |
| Provider login tokens | Untouched. |
| Terminals owner-only | Untouched: roles come from the host's own auth. |

## Contracts

| Change | Where |
| --- | --- |
| `herder-protocol::relay`: `RelayHello`, `RelayAnswer`, `RelayError`, `RELAY_VERSION` | this todo |
| `herder-protocol::relay::RelayRoute`, `RelayErrorCode::status`, `relay_error.json`; the hellos, answers and `RELAY_VERSION` removed | P26.8 |
| `HostHello::relay`, `HubMessage::RelayOpen`, `HubHello::cliproxyapi_relay` | this todo; optional, so it does not change `REPLICATION_VERSION` |
| `FleetHost::relay` | this todo; optional, so it does not change `PROTOCOL_VERSION` |
| `hub://` addresses in client-core | No signature change: `set_addresses` and the saved profile take more strings, as with tunnel URLs. |
| `tunnel` on a hub, `[hub] relay`, `[hub] address` as a URL | Config and daemon internals. |

Old and new builds mix: an old host sets no `relay`, so the hub sends it nothing new and
lists it without a route; an old hub skips the field and never asks.

## Todos

- **P24.1 · [CONTRACT] Hub relay design and protocol** (this doc and the types).
- **P24.2 · The hub forwards relay streams.** The relay hellos on the hub, its checks
  and caps, the splice, `FleetHost::relay`, and the hub's tunnel listener with the
  `deploy/hub.yaml` port and NetworkPolicy. Done when a paired client device and a host
  that accepted exchange bytes both ways through the hub unchanged, each refusal in the
  table above is returned for its case, closing one end closes the other, and a hub
  serves a client through its tunnel listener, all tested.
- **P24.3 · Hosts take relayed connections.** `[hub] relay`, answering `RelayOpen`,
  serving the stream as a direct connection, and `[hub] address` as a tunnel URL. Done
  when a client that can reach only the hub streams a fake-adapter session
  from a daemon through it, an unpaired device and a wrong pinned fingerprint are refused
  through it as directly, a host with `relay = false` is not listed as relayed, and a test
  reports the round-trip overhead of the relayed route over the direct one.
- **P24.4 · Client-core reaches machines through their hub.** `hub://` addresses, added
  automatically and ranked last, dialled through the hub. Done when a client whose
  machine's direct address is dead connects through the hub, moves back to the direct
  address once it answers, and the route appears in the machine's addresses only after the
  hub lists the host as relayed, all tested.
- **P24.5 · Apps and TUI name the hub route.** Done when the machine page and the address
  list show "through <hub name>" for a `hub://` address instead of the raw string, in
  the TUI and both Apple apps, with tests.
- **P24.6 · Hosts reach the hub's CLIProxyAPI through the hub.** Done when a host whose
  hub sets `cliproxyapi_relay` completes an HTTP request to a fake proxy through its
  loopback listener and the hub, a device that is not such a host is refused, and a hub
  with `cliproxyapi_endpoint` behaves as before, all tested.
- **P24.7 · Bad-network test for the relayed route.** Done when the bad-network harness
  runs its faults on the app-to-hub and hub-to-host legs of a relayed connection, a host
  or hub reconnect loses and duplicates nothing and shows no more than a direct drop
  does, and the test gates every PR.
