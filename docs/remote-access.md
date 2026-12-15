# Reaching your machines from anywhere

Goal: from a phone or laptop on any network, reach every machine with the same security as
at home, through whichever of several routes the user has, chosen per user, without
fighting the device's other VPNs, and without draining the phone.

Basecamp: P27 · Remote access options. Builds on [public-access.md](public-access.md)
(P23, P26: public addresses, proxy headers, the reach check) and
[hub-relay.md](hub-relay.md) (P24, P26.8: the hub forwards a stream to any machine by path).
Supersedes P26.9 (QUIC, dropped) and parks iroh ("Later · Revisit iroh").

## The routes

A machine is reached by one of these, best first:

| Rank | Route | Address form | What carries it | Set up |
| --- | --- | --- | --- | --- |
| 0 | **Home network** | `192.168.1.10:7447` | The LAN | Nothing |
| 1 | **Own VPN** | `wg://<tunnel>/192.168.1.10:7447` | herder's built-in WireGuard client, to the user's WireGuard server (e.g. a UniFi router) | Import the server's config once (QR or `.conf`) |
| 2 | Direct, public | `home.example.net:7447` | A port forward or TCP proxy | A public address (P26.1) |
| 3 | **System VPN** | `100.101.102.103:7447`, `box.tail1234.ts.net:7447` | Tailscale, ZeroTier, a VPN the OS runs | Nothing in herder |
| 4 | **Hub via herder's WireGuard** | `wg://hub/10.247.0.1:7447` (on the hub only) | herder's built-in WireGuard client, to the hub's own WireGuard endpoint | The owner turns it on; one UDP port forwarded to the hub |
| 5 | Tunnel URL | `wss://hub.example.com` | Cloudflare Tunnel, hand-configured (P23) or managed by herder (P27.6) | A tunnel; managed: a Cloudflare token |
| 6 | Through the hub | `hub://<hub host id>` (on other machines) | The hub's relay (P24), the hub reached by its own best route | Nothing |
| 7 | **Durable Object relay** | `relay+wss://herder-relay.<account>.workers.dev` | A Worker and Durable Object in the user's Cloudflare account (P27.5) | A Cloudflare token |

The ranks are the order `herder-client-core` sorts a machine's addresses into
(`address::rank`): home network > own VPN > system VPN > hub via herder's WireGuard > hub
via a tunnel URL or the Durable Object relay. Routes through the hub compose: a machine's
`hub://` address dials the hub at the hub's own addresses, in the hub's order, so "a machine
through the hub, the hub through herder's WireGuard" is `hub://` on the machine and
`wg://hub/…` on the hub, and ranks above "through the hub, the hub through its tunnel URL"
without a route kind of its own.

Whatever the route, the connection inside it is the same: TLS 1.3 pinning the machine's
certificate and presenting this device's certificate, the WebSocket, the hello
([public-access.md](public-access.md), "How a connection works today"). Every carrier below
sees ciphertext, and every machine authenticates and authorizes exactly as on its LAN.

### Own VPN: herder's built-in WireGuard client (P27.3)

For a user who already runs a WireGuard server, typically on their router (UniFi, OPNsense,
a Fritz!Box, `wg-quick` on a Pi). herder carries **only its own connections** through it,
in userspace: no system VPN profile, no TUN device, no route table change. A laptop that
must keep a corporate Cloudflare WARP (or any other VPN) on keeps it, and herder still
reaches home.

- **Configured**: the user exports a peer config on the router and imports it once into
  herder, as a QR code (the iPhone app's camera) or the `.conf` text (a file or a paste in
  the apps' Hub tab, or `herder vpn import <name> <file>` in a terminal; the TUI shares the
  profile). `herder vpn list` and `herder vpn remove <id>` list and remove them. It is a standard `wg-quick` config:
  `[Interface] PrivateKey, Address` (`DNS`, `MTU` read, `DNS` ignored) and one `[Peer]
  PublicKey, PresharedKey?, Endpoint, AllowedIPs, PersistentKeepalive?` (kept while the
  tunnel is up, 25 s when unset or 0: a mobile carrier's NAT forgets an idle UDP mapping in
  about 30 s, sooner than herder's idle pings come, and then the server's packets go nowhere).
- **Stored**: in `<config_dir>/wireguard.json`, mode 0600 in the 0700 config dir, beside the
  device keys in `machines.json`, and only there: the private key never leaves the device,
  is never sent to another machine, and never goes in a fleet link. Removing the tunnel
  deletes it. On a Mac or a Linux box that runs a daemon, the daemon on the same device reads
  the same file, as the same user (below, The daemon is the brain): one import serves the
  apps, the TUI and the daemon.
- **Used**: client-core adds `wg://<tunnel>/<address>` to a machine, right after its home
  network addresses, for each of the machine's home-network (rank 0) addresses inside the
  tunnel's `AllowedIPs`. At home the plain address answers first; away it fails fast (no
  route, or no answer within its head start) and the tunnel's answers. A config with
  `AllowedIPs = 0.0.0.0/0` covers every home address, which is what a router's default
  export says.
- **Carried**: a userspace WireGuard device (`boringtun`'s `Tunn`, see Crates) on one UDP
  socket, and a userspace TCP/IP stack (`smoltcp`) whose TCP sockets client-core's dial
  uses instead of a kernel `TcpStream`. The rest of the dial (TLS, upgrade, hello) is
  unchanged.
- **On a mobile network** (P28.12): a handshake initiation that gets no answer is sent again
  after 1 s, then 2 s and 4 s, not boringtun's 5 s, which is a connection's whole connect
  timeout. On `Client::wake` (foreground, or the network changed) each tunnel that is up
  sends from a fresh UDP socket, on whatever path the system routes now, handshakes at once,
  and sends again the TCP data of the last 2 s, which the old path may have lost and TCP
  would otherwise resend only after its retransmission timer (1 s at least, doubling). The
  server follows the device to its new address, as WireGuard roams; the hub's endpoint does
  on any authenticated packet, a keepalive included.

### Hub via herder's WireGuard (P27.4)

For a user with a hub at home and no VPN of their own: the hub runs a userspace WireGuard
endpoint on one UDP port. Once its owner turns it on, every device signed in to the hub
joins it on its own, on its next connection: there is no per-device switch.

- **Hub side**: `GetRemoteAccess`/`SetRemoteAccess` (owners) turn on
  `RemoteAccessSettings::wireguard`: the UDP `port` it binds (default 51900, clear of
  the 51820 a cluster's WireGuard takes) and the `endpoint` devices send to
  (`home.example.net:51900`, the router's public name and the
  forwarded port). The hub generates its WireGuard key once, in its data dir. No pod
  privileges: a UDP socket, no TUN, no `NET_ADMIN`. It refuses a port something else in its
  network namespace already holds, such as a node's WireGuard interface, and names it; in
  a pod that is the pod's own namespace, so the node's ports are the cluster admin's to
  check (`deploy/README.md`). The router forwards that one UDP port
  to the hub (`deploy/hub.yaml` has it on the Service; `deploy/README.md`, herder's
  WireGuard, has the steps and the patch for a hub already running). Each hub has its own:
  the apps set it on that hub's page (Hub › the hub › Remote access, or Needs you's “Or run herder’s own VPN on the hub…” while nothing reaches the machines from outside; that card leads with the router's VPN), and a terminal signed
  in to the hub with `herder hub wireguard on --endpoint home.example.net:51900 [--port
  51900] [--machine <hub>]`, `off` and `status`.
- **Enrolled on its own**: on each connection to a hub, client-core asks it
  `GetRemoteAccess`, which tells any client device whether the hub's WireGuard is on
  (`wireguard: Some(WireGuardOffer { endpoint, enrolled })`) and whether this device has a key
  there. While it is on and the device has no current key (`enrolled` false, or a saved
  enrollment for another endpoint), client-core generates an X25519 key on the device and sends
  its public key with `EnrollWireGuard` on that ordinary, authenticated connection (at home, or
  through the tunnel URL). The hub stores that key on the paired device's record (`auth.json`,
  beside its certificate fingerprint), gives it a tunnel address from `10.247.0.0/16`, and
  answers `WireGuardEnrolled` with the hub's public key, the endpoint and the addresses. The
  device saves the enrollment with that machine in `machines.json` (private key included, never
  sent anywhere) and adds `wg://hub/<hub address>` to the hub's addresses at rank 4. While it is
  off (`wireguard: None`), the device deletes its local key and that address, as a host does.
  A `SetRemoteAccess` sent through the client asks again at once, so the owner's own device
  follows the change without reconnecting. The apps show it read-only on the hub's Remote
  access: "This device uses it away from home", or "This device joins it on its next
  connection".
- **Hosts too (P26.37)**: a host linked to the hub reaches it the same way when the hub's
  address fails, as from a laptop away from home. It makes a WireGuard key of its own once,
  kept beside its hub device key in `<data_dir>/hub-wireguard.json` (0600), and sends the
  public half on every replication hello (`HostHello::wireguard_key`). The hub enrolls it on
  the host's device record as it does a client's and answers with `HubHello::wireguard`, or
  without it while its WireGuard is off, and the host forgets any enrollment it had. Every
  connection the host makes to the hub (replication, relay streams, the CLIProxyAPI relay
  its hub logins run through, the session read) tries the hub's address for 5 s, then the
  tunnel; for 5 minutes after the address failed, the tunnel goes first. The tunnel closes
  once the address answers and nothing runs in it. Inside, the host authenticates with its
  device key as on the hub's address, so it gets nothing it could not reach there.
- **Hosts through an imported WireGuard**: a host whose machine has a WireGuard config
  imported into herder (`herder vpn import`, or the apps' Remote access › Import WireGuard
  config…, kept in the client profile's `wireguard.json`, `$XDG_CONFIG_HOME/herder` or
  `~/.config/herder`, or `profile_dir` in `daemon.toml`, which the daemon of the same user
  reads) reaches its hub through it too,
  as the apps on that machine do. The same rule applies to every connection the host makes to
  the hub: when the hub's address does not answer in 5 s, the connection goes through the hub's
  own WireGuard if the host is enrolled, else through the first imported config whose
  `AllowedIPs` cover the hub's address, to that address inside it. The tunnel closes, as the
  hub's does, once the address answers and nothing runs in it. The replicator logs the way it
  went: `wireguard=false` at the address, `wireguard=hub`, or `wireguard=imported:<name>`.
- **Revoked with the device**: the key lives on the device's record, so `RevokeDevice`,
  `RevokePerson` or a re-enrollment drops the peer at once, and its session with it.
- **Silent to strangers**: the endpoint answers only a handshake initiation from an
  enrolled key. A packet without a valid MAC1 (which takes the hub's public key, given only
  to enrolled devices) is dropped unanswered, as is a valid initiation from a key not
  enrolled. A port scan sees a closed UDP port.
- **Inside the tunnel**: only TCP to `10.247.0.1` on the hub's herder port (its `listen`
  port) is accepted; everything else is dropped. The hub's userspace stack hands each
  accepted connection to the same `serve` path a TCP socket gets, so the inner herder TLS
  and device authentication run as on the LAN, and `hub://` routes to every machine work
  through it unchanged: the hub never forwards IP packets to the LAN.

### System VPN

Tailscale, ZeroTier, a corporate or OS VPN: they already work, since the machine lists
their addresses and the OS routes them. herder recognizes Tailscale's addresses for ranking
(`100.64.0.0/10`, `fd7a:115c:a1e0::/48`, `*.ts.net`).

### Hub via a tunnel URL, hand-made or managed (P27.6)

The hub's `wss://` public address (P23, P26.1). P27.6 lets the hub create and run it
itself through the Cloudflare API instead of a hand-configured `cloudflared`:
`RemoteAccessSettings::cloudflare` with `tunnel_hostname` set. The hub runs a pinned
`cloudflared` with the tunnel's token, publishes the hostname as one of its public
addresses (so devices follow it with nothing to type), and reports the tunnel's state in
`RemoteAccess::tunnel`. An optional Cloudflare Access in front stays a proxy header (P26.2,
P27.7).

### Durable Object relay (P27.5)

For a user without a public IP or control of their router, and without a domain: a small
Worker and Durable Object, source in the repo, that the hub deploys to the user's own
Cloudflare account through the API (`RemoteAccessSettings::cloudflare` with `relay`), on
`workers.dev`.

- **Who connects**: hosts linked to the hub and the hub itself keep one WebSocket out to
  the Worker each, at `/hosts/<host id>` (control). A client connects out to
  `/machines/<host id>` and starts its inner TLS right behind the upgrade, as on the hub's
  relay. The Durable Object for that host tells the host's control socket
  `{"open":"<stream id>","device":"<the token's sub>","client":"<the device's IP>"}`, the
  host dials `/streams/<stream id>`, and the Durable Object
  pairs the two sockets and copies binary frames between them. It is the hub relay's shape
  (P24) on Cloudflare's edge, so the host serves the stream with the same code.
- **Authenticated before it forwards**: every upgrade carries `Authorization: Bearer
  <token>`, a [`RelayGrant`] the hub issued: `v1.<claims>.<mac>`, where `claims` is
  base64url JSON `{"sub": "<device or host id>", "kind": "client" | "host", "exp": <unix
  seconds>}` and `mac` is base64url HMAC-SHA256 over `v1.<claims>` with a secret the hub
  generated and set as the Worker's secret binding at deploy. The Worker refuses (401,
  before any Durable Object is touched) a missing, malformed, expired or wrongly signed
  token, a `client` token on `/hosts/` or `/streams/`, and a `host` token whose `sub` is not
  the path's host. Client tokens last 24 hours and client-core renews one (`GetRelayToken`)
  whenever it is connected to the hub and its token is over half used; host tokens last 7
  days and the hub re-sends them on the replication connection (`HubMessage::RelayGrant`).
  A revoked device cannot renew, and is refused by every machine inside anyway.
- **Forwards ciphertext only**: the Worker never sees a key of the inner TLS. It holds the
  HMAC secret only, which lets it decide who may knock, never who gets in.
- **Address**: `relay+wss://<worker host>` (`relay+ws://` for a local `workerd` in tests),
  added by client-core, rank 7, to every machine the hub lists as relayed and to the hub
  itself, once the hub's `RemoteAccess::relay` is up.

The Cloudflare API token is entered once, as a hub secret (`PutSecret`, write-only), and
named by `CloudflareSettings::api_token`; it never goes back to a client, and machines never
get it. It needs the account permissions **Workers Scripts: Edit** (and **Account Settings:
Read**, to find the account's `workers.dev` subdomain). An account that never opened
Workers & Pages has no subdomain yet; the relay's status says to open it once.

The hub deploys the Worker as the script `herder-relay` with a SQLite-backed Durable Object
class and the secret binding `RELAY_SECRET`, enables its `workers.dev` route, and keeps
what it deployed (the account, the URL, the secret and the source's hash) in
`<data_dir>/cloudflare/relay.json`, readable by its user only. It deploys again when its
bundled source changes, so updating herder updates the relay, and when the script is gone
from the account; turning the relay off deletes the script with its Durable Objects.

**Cost.** Every socket is accepted through the WebSocket Hibernation API: between frames a
Durable Object is out of memory and billed nothing, and Cloudflare answers pings without
waking it, so the hosts' idle control sockets cost nothing. On Cloudflare's published
pricing (2026) the Workers Free plan includes SQLite-backed Durable Objects with 100,000
requests a day (each upgrade one; incoming WebSocket messages count 1 in 20) and 13,000
GB-s of duration a day (about 28 hours awake at 128 MB). One person with a phone and a
laptop, a few hours a day, stays well inside it: **free**. Only a household streaming busy
sessions all day would need Workers Paid, $5 a month. Outgoing messages and bandwidth are
not billed.

## Adding a device from anywhere (P28.13)

"Add a device" shares a `herder://fleet` link (`Client::share`). Every route above but the
home network and a system VPN needs a per-device credential (a WireGuard enrollment, a relay
token), which a new device gets only once it is signed in to the hub: a new laptop away from
home, without Tailscale, could reach no machine of the link. So the link also carries a
**sign-in pass** for the hub: a short-lived way in through the routes the hub runs.

- **Asked for**: `share()` asks its connected hub with `GetSignInPass` (a device of a person,
  or of an owner). The hub answers with what it runs: with herder's WireGuard on, a
  **temporary peer** (`WireGuardPass`): the hub generates a keypair, takes the public half as a
  peer limited exactly as an enrolled device's key (TCP to `10.247.0.1` on its herder port
  only), at an address taken from the top of `10.247.0.0/16` down while enrollments take them
  from the bottom up, and returns the private half with the tunnel address, its public key and
  the endpoint; with the Durable Object relay up, a **client token** (`RelayGrant`) lasting 15
  minutes. Nothing of a route it does not run. A device without a hub, or a hub that gives
  nothing or fails, shares the link without a pass, as before.
- **In the link**: the hub comes first, with its pass (`wgkey`, `wgpeer`, `wgip`, `wghub`,
  `wgend`; `relay`, `token`, `until`) and its host id (`id`). The machines the hub relays to
  keep their route through it, written `hub://` alone for the link's own hub, with their host
  ids (`id`), which that route and the relay name them by; their `relay+wss://` route is not in
  the link, since the new device adds it from the relay token it gets on the hub. A hub with
  both parts of a pass and five machines behind it make a link of about 1.6 KB, which a QR
  code at the apps' error correction (M, up to 2.3 KB) still carries. A link without a pass
  parses as before.
- **Used**: `Client::sign_in_shared` (the apps' join sheet) signs in to the hub first, racing
  its own addresses with the pass's routes (`wg://hub/<hub address>` through the temporary
  peer, the relay route with the pass's token), then to the other machines: their own
  addresses first, then `hub://` through the hub it is now on, and its relay. Once the hub says hello, on the
  same connection, the device enrolls a WireGuard key of its own (`EnrollWireGuard`) where the
  pass had a peer, and gets a relay token of its own (`GetRelayToken`) where it had a token,
  then saves the hub. The pass's key and token are never saved to `machines.json`.
- **Expiry**: the hub drops a temporary peer 15 minutes after making it (its connections end
  with it), and keeps peers in memory only, so a restart drops them too. The relay refuses the
  token once it expired.
- **With a hub, the hub alone** (decided 2026-12-15): when the link brings a hub (the machine
  with a pass), the Mac and iPhone sign-in shows only the hub, as one row with one button, "Sign
  in to your hub with Touch ID". Once on the hub, the app signs in to every other machine of the
  link through it, in the background, with one more Face ID. Each machine asks its own
  challenge, bound to its own connection. One assertion signs them as a batch, which each
  machine takes for its own, as a claim's does (`SignIn::Passkey` takes a batch). A machine
  that fails is kept, with why, for the Machines list, which offers Sign In or Try Again. It
  never shows during onboarding
  (`on_the_hub_one_assertion_signs_a_new_device_in_to_every_machine_behind_it`, in
  `herder-client-core/tests/hub_route.rs`). A link without a hub keeps the list of every
  machine, each row with its reason and its own Try Again. The Linux app and the TUI approve
  a code per machine, which no batch replaces: they sign in to the hub first, then to each
  machine behind it through the hub, in the same pass.
- **The hub route is the normal one** (decided 2026-12-15): with a hub, connecting through
  it is how a device reaches the machines linked to it, and a machine's direct address is
  only a shortcut when one answers. So no screen (onboarding, the Machines list, a machine's
  page; Apple and Linux) shows a machine as a problem (unreachable, a Tailscale hint, a red
  or empty dot) because its direct addresses fail while the hub route works or is about to:
  it reads "Through <hub>", as another reads "Tailscale" or "Local network". It is flagged
  only when the hub route itself fails (the hub out of reach, this device not on the hub, or
  the hub's reason for the machine), and says why. A machine its hub does not hear from is
  offline, as any machine asleep.
- **Nothing left out**: every machine a hub this device is on lists, which this device is not
  on, shows on the Machines list (Hub on Linux) with Sign in, reached through that hub, as
  does every machine signing in left.

### On Linux and in a terminal (P28.17)

The Linux app and the TUI have no passkey. They take the same link and sign in with a code
that a device of yours approves, over the pass's routes:

- **Linux app**: Machines › **Add a Machine**, paste the link, **Sign in**.
- **TUI**: press `a` (add machine) and paste the link, or paste it anywhere,
  which opens the same dialog. After each machine, Enter goes on to the next.
- **CLI**: `herder login '<herder://fleet link>'`.

Each machine is signed in to in the link's order, hub first, with `Client::log_in`. That call
takes the same routes as `sign_in_shared`: the hub through its pass, the machines behind it
through `hub://`. The device shows a code for each, as a `herder://login` link and QR, and
waits. You approve it in a herder app of yours (scan, or open the link, then Face ID), or with
`/approve <code>` in a terminal that has your passkey. Once the hub says hello, the device
enrolls its own WireGuard key and gets its own relay token on that connection, as above. The
pass is never saved. A terminal that has a passkey of its own signs in with it instead
(`sign_in_shared`), with no code.

### From a device nearby (P28.14, Apple only)

A new Mac or iPhone can get the same link from a device of yours next to it, without a QR code
or a paste. On Welcome it chooses **Set up from my other device** and browses with Apple's
Multipeer Connectivity (Bluetooth and peer-to-peer Wi-Fi; no server, no iCloud), with
Multipeer's encryption required. A device of yours that has machines to share advertises while
herder is in the foreground on it, and stops in the background (P28.16; Multipeer runs only in
the foreground anyway). A request pops up a card on its own, like a nearby accessory's setup
card, so nobody has to open **Add › A device of yours** first; that sheet stays the explicit
path, with the QR code as the fallback. At most one card shows at a time, and nothing is ever
approved without you.

- **Pairing**: the new device sends its name, an X25519 public key and a commitment (a hash) to
  a random nonce; the other answers with its key and nonce; the new device reveals its nonce.
  Both screens then show six digits of the hash of both keys and both nonces, and the person
  checks they match, as Bluetooth's numeric comparison. A device in the middle would hold two
  pairings, one with each side, and the commitment keeps it from choosing its nonce after
  seeing the other's, so the two screens show different codes all but one time in a million.
- **Approving**: the request card names the new device and shows the code, with **Not now**
  and **Approve**. Not now tells the new device no and ignores it, by peer and by the name it
  gives, for ten minutes; opening Add › A device of yours hears it again at once. Approve asks
  for the person's passkey (Face ID), then calls `share()`, pass included, and sends the link
  sealed (ChaCha20-Poly1305) with a key derived from the pairing's shared secret. The new
  device opens it and signs in to the machines in Welcome, as if it had scanned it.
- **Code**: `apple/HerderKit/Sources/HerderKit/Nearby.swift` (`NearbyApproval`, `NearbyJoin`,
  over a `NearbyTransport`; tests drive both over a fake one) and `NearbyMultipeer.swift`.

Linux keeps the QR link: Bluetooth is not worth its attack surface there.

**Relayed passkey assertions.** A device that hands a new one a fake link, with its own
machine's fingerprint, could fetch the real hub's sign-in challenge, have the new device sign
it with the person's passkey, and hand the assertion to the real hub under a device key of its
own: before P28.15 a challenge was a random value from the daemon's pool, not bound to the
connection, the device key or the fingerprint the signer pinned, and the passkey's origin is
always `https://herder.sh`. P28.15 (#985) binds it: the device signs a hash of the daemon's
challenge, the fingerprint it pinned and its own device fingerprint, and the daemon refuses an
assertion handed in on any other connection. A link from a device nearby goes through the
same join sheet and `sign_in_shared`, so its sign-in is bound too.

## A new machine joins every device of yours (P28.23)

You set up a new Mac or Linux machine and approve it with your passkey once; from then on it is
one of your machines on every device of yours, with no passkey prompt and no Add a device on
them. Two steps, both in `herder-client-core` (`discover.rs`), so every app and the TUI do it:

1. **The claim trusts your devices and links the machine to your hub.** Whichever device
   approves the claim (Welcome on the new Mac, Add › This Mac, a `herder://own` link from
   `herder service install` or `herder claim` on Linux or a Mac, `/approve` in a terminal) and
   is signed in to a hub you own, as the same person, first asks that hub for your devices
   (`list_people`, each `UserDevice` now with its certificate `fingerprint`). The claim
   (`SignIn::ClaimOwnership`) carries them as `devices`: each a `DeviceCard { fingerprint,
   client }`, your app devices and terminals on the hub, not its hosts and not the claiming
   device, at most 64. The new machine lists each under you, as a device of yours that has not
   connected yet. Once the machine says hello on the same connection, the device links it to
   the hub (`pair_hub_host` on the hub, `link_hub` on the machine, backup and secrets on), unless
   it is a hub or linked already. A failure to link is logged and leaves the machine claimed,
   as before.
2. **Your devices add it from the hub.** A host now names its daemon's certificate fingerprint
   and addresses in its replication hello (`HostHello::fingerprint`, `addresses`), and the hub
   lists them with the host (`FleetHost::fingerprint`, `addresses`), while it knows them. Each
   device connected to the hub tries each listed host it does not have, with the key it already
   holds for the hub, through the host's addresses and `hub://` (the TLS pin is the listed
   fingerprint). A host that trusts the key says hello, and the device saves it, under that key,
   with those addresses and the hub route. A host that does not refuses it ("not signed in"), and
   is tried again after 5 minutes or at the next wake. A machine forgotten on a device
   (`Client::forget`) stays forgotten there; turning it back on for that device clears that
   (`Client::unforget`).

**Per device.** Hub › You › Devices has a switch per machine for each device (P28.19). Off signs
the device out there (`revoke_device`), as before. On, with your passkey, has the machine trust
the device as the hub knows it (`trust_device` with its `DeviceCard`); the device then finds the
machine as in step 2, or, holding it under a key the machine dropped, retries it with its hub
key and keeps that. A new machine is on for every device of yours: a device that is off on
other machines gets it too, and is turned off there the same way.

**Machines claimed before this.** A machine claimed before claims linked it backs up to no
hub, so your other devices never get it. Hub's Needs you lists them on the Mac and iPhone
("2 machines aren’t on your hub", `Fleet.notOnHub`); **Link** does for each what a claim does
now: it trusts every device of yours the hub knows there (`trust_device`), then links it to
the hub (`pair_hub_host` + `link_hub`, backup and secrets on). One Face ID signs every trust:
`trust_device` takes an assertion over a batch of challenges, as a claim does, each daemon's
own challenges in it good once each. A machine whose herder is older than that is updated
first.

**Every device listed on every device.** The You page lists your devices as every machine you
are on lists them, the hub included, so a device on the hub is listed everywhere you are on the
hub, with its name ("Tomas’s MacBook Air", from the client it connects as).

**Linux** is the same minus nearby: `herder service install` prints its `herder://own` link and
QR, an iPhone or Mac of yours approves it with the passkey, and step 1 and 2 follow.

### Why this is safe

- **The passkey approves it.** The devices a machine trusts come with the claim, which the
  owner's passkey signs, bound to the claiming device's connection and the machine's certificate
  (P28.15). Later ones need a fresh assertion (`trust_device`), one over a batch of
  challenges, each bound to the trusting device's connection and its machine's certificate. Nothing else adds a device:
  a hub cannot tell a host to trust anyone, and a device cannot add itself.
- **The hub is trusted no further than before.** The claiming device takes the list of your
  devices from your hub, which it is signed in to as an owner, pinned. A hub that lied could
  add a device to the one claim being approved, nothing after; and the owner already trusts the
  hub with every route, every backup and the secrets. The hub also tells devices a host's
  fingerprint and addresses; a wrong fingerprint only fails the TLS pin, and a hub that served
  its own certificate would get a connection under a device key it cannot use anywhere else
  (TLS client auth signs the handshake; passkey assertions are bound to the pinned machine).
- **No new keys travel.** A device is trusted by the fingerprint of the key it already holds for
  the hub; its private key never leaves it. Fingerprints are public: knowing one lets nobody
  connect.
- **Revocation is unchanged.** Revoking a device on a machine refuses it there at once
  (`revoke_device`), on the hub drops its WireGuard peer and relay token; a revoked device that
  tries a host again is refused like any stranger.

## The daemon is the brain (#1107)

Where a machine runs `herder daemon` (the Mac's direct-download app with its bundled
LaunchAgent, an install from Terminal, `herder service install` on Linux), that daemon owns
every outside connection of the machine, and the apps and the TUI on it are only its UI. An
iPhone, a Mac with only the app, and a terminal on a box without a daemon connect directly,
as above, with the same client-core code.

```
app/TUI ──TLS(This Mac's cert, device cert) + WS GET /gateway/<address>──▶ daemon on the same machine ──▶ <address>, by the daemon's routes
   │                                                                                                          │
   └────────────────── TLS 1.3 (pinned far machine cert + device cert) + WebSocket + hello, end to end ───────┘
```

- **One set of connections.** Each socket a client's race would open (a machine's address,
  its own-VPN route, `wg://hub/…`, the TCP under a tunnel URL or the Cloudflare relay, the hub
  under a `hub://` route) it asks the daemon for instead: a connection to the daemon over
  loopback, with the key the daemon gave the profile, whose upgrade asks for
  `/gateway/<address>`
  (`RelayRoute::Gateway`, the hub relay's stream shape, docs/hub-relay.md). The daemon dials
  the address by its own routes: a socket for `host:port`; the WireGuard config imported on
  the machine for `wg://<tunnel>/<host:port>`; its own enrollment in herder's WireGuard on the
  hub it is linked to for `wg://hub/<ip:port>`. Once it is open the daemon answers `101` and
  copies bytes both ways. A dial that fails is refused `502` with `RelayError { code:
  unreachable }`, and the race goes on with the next address. The client's TLS to the far
  machine, the upgrade and the hello run inside, unchanged.
- **Routes stay ranked and raced as above**, by the same code (`address::rank`,
  `supervisor::race`); only where each attempt's socket comes from changes. `Machine::address`
  and its `RouteKind` show the route in use, as the daemon carried it.
- **One VPN config.** The daemon reads the WireGuard configs in the machine's herder profile,
  `~/.config/herder/wireguard.json` (`profile_dir` in `daemon.toml`), the file the Mac app, the
  Linux app, the TUI and `herder vpn import` write. Importing a config in the app stores it
  there once; the daemon carries the app's connections through it, and its own to its hub
  (Hosts through an imported WireGuard, above). One tunnel per config, in the daemon, shared
  by both: two tunnels under one key would steal the server's session from each other. So
  the daemon carries every route through an imported config, to a machine not saved yet too
  (the hub the app signs in to at setup), never only those to saved machines.
- **Finding the daemon.** At start the daemon writes `gateway.json` (0600) into the profile
  it shares with the apps: its host id, the port it listens on, its certificate's fingerprint
  and a new random key. client-core reads it again before every connection, so a daemon that
  started after the app, or restarted, is used from the next connection on, and reaches the
  daemon at `127.0.0.1:<port>`, pinned to that certificate, sending the key as `Authorization:
  Bearer`. The client need not be signed in to its own daemon: a new Mac's app signs in to its
  hub before anything else, and goes through the daemon then too (#1122). Nothing is probed.
  A daemon that refuses to be a gateway (a herder from before, a key gone stale) is not used
  until the note changes. iOS never looks. The daemon's own connection is never through
  itself.
- **Fallback.** A daemon that was found and stops answering (its service stopped, updating,
  crashed) leaves the app connecting directly, with the same routes and its own copy of the
  config, so it never bricks itself. `Client::gateway()` (`GatewayState::Through`, `Down`,
  `Direct`) tells the apps; Remote access's WireGuard section says "This Mac's herder uses
  these configs" or "This Mac's herder isn't answering: the app connects directly until it's
  back", and the TUI the same. The next connection that finds it answering goes through it
  again.

Out of scope, and still the client's own: a sign-in pass's temporary WireGuard peer (its
private key is the link's, given to this device only), and a front door's browser sign-in
to Cloudflare Access.

## Choosing a route

One connection per machine; ranked routes raced with head starts only when a new
connection is needed; never a move mid-use.

- **When**: at connect, at wake (the app back in the foreground), on a drop, and on a
  network change the app reports (a wake). Not while a working connection is in use: no
  probing of better routes to move to (P27.2).
- **How**: the existing race (`supervisor::race`): the machine's addresses in order, each
  started 300 ms after the one before or at once when every earlier one failed, the first
  to finish its hello wins, the losers are dropped before they say one.
- **Last winner first**: the address that answered last starts the race (`dial_order`), so
  a phone that is away keeps going straight to the route that worked; at home the LAN
  address still wins the race it starts in second, 300 ms behind.
- **The user's say**: per machine, `set_addresses` reorders; `set_route` pins one address
  (only it is dialled) or disables one (never dialled, and kept so a daemon's hello does
  not add it back). The apps show which route is in use (`Machine::address`, its
  `RouteKind`) and its round trip (`Machine::quality`).

## Battery

- herder's tunnels (the WireGuard device per imported config or hub enrollment, a relay's
  WebSocket) exist only while a connection or a race uses them. The tunnel's UDP socket is
  opened by the first dial through it and closed 30 s after the last connection on it ends.
  A suspended app (`Client::suspend`) keeps nothing up that it would not already.
- While a tunnel is up it sends a WireGuard keepalive (32 bytes) every `PersistentKeepalive`
  seconds, 25 s by default, so a NAT on the way keeps the device's mapping; the WireGuard
  handshake rekeys only while there is traffic. A tunnel is up only while a connection uses
  it and 30 s after, so a device that uses no route through it sends nothing.
- An idle connection is pinged every 25 s instead of 10 s (P27.2), still finding a dead link
  within P26.12's bounds.

## Security

| Requirement | How |
| --- | --- |
| End-to-end herder TLS on every route | Every carrier carries the same inner TLS 1.3 with the pinned machine certificate and the device certificate; the WireGuard endpoint, the hub relay, the Durable Object and Cloudflare's edge see ciphertext. |
| Relays refuse unauthenticated use | The hub relay forwards only for devices paired with it (P24). The Durable Object Worker forwards only for bearer tokens the hub signed, by kind and path. The hub's WireGuard endpoint answers enrolled keys only. |
| Private keys never leave the device | Device keys, imported WireGuard private keys and hub-enrollment private keys stay in the device's profile (0600). Only public keys travel: `EnrollWireGuard`. The one exception is a sign-in pass's temporary key, which the hub makes and the fleet link carries (below). |
| A fleet link grants network reach only | A sign-in pass (P28.13) lets whoever holds the link reach the hub's herder port through WireGuard, or knock on the relay, for 15 minutes: the same as anyone on the home network has. Inside, the hub's TLS, the device certificate and the person's passkey guard everything, as on the LAN. The link is shown only to the person sharing it, the temporary peer is limited like an enrolled device's key, kept in memory only and dropped after 15 minutes or at a restart, and the new device replaces the pass with routes of its own and saves none of it. |
| A passkey assertion signs one device in, on one machine | A fake fleet link could name a fake hub that asks the real hub for a sign-in challenge under the attacker's device key, has the victim sign it with Face ID, and hands the assertion in itself; every herder passkey's WebAuthn origin is `https://herder.sh`, so the origin cannot tell. So no client signs a machine's challenge itself: it signs `bind_passkey_challenge` (`herder-protocol`), SHA-256 over a fixed label and, length-prefixed, the challenge, the machine certificate fingerprint it pinned for the connection, and its own device certificate fingerprint (P28.15). The machine recomputes it from its own certificate and the certificate of the connection that hands the assertion in, and refuses any other: a relayed assertion was bound to the fake hub, or to another device. This holds for every assertion: sign-in from a fleet link or by code, claims and invites with an existing passkey, approvals, merges, passkey changes and every command that needs a fresh one. A client from before is told to update herder. |
| A login code signs one device in, on one machine | A fake fleet link could also name a fake hub that relays a terminal's or the Linux app's login to the real hub under the attacker's device key, and show the real hub's code to the victim, who approves it. So the code is not the machine's: the device commits to a random nonce in `start_login` (`login_commitment`), the machine answers `login_seed` with a random seed, the device reveals the nonce (`reveal_login`), and the machine answers `login_request` once it waits for the code. Both sides make the code with `login_code` (`herder-protocol`): SHA-256 over a fixed label and, each length-prefixed, the seed, the nonce, the certificate fingerprint the device pinned and its own certificate fingerprint. The machine computes it from its own certificate and the connection's, and waits only for that code (P28.17). A relaying fake hub must send its victim a seed before it learns the victim's nonce, and must commit to its own nonce at the real hub before it learns the real seed. So it cannot steer the 30-bit code its victim shows to the one the real hub waits for under the attacker's key. Each try costs a code the person approves and has a one-in-a-billion chance. A client from before cannot log in until it is updated. |
| A device nearby gets a link only when you approve it | The device of yours listens only while herder is in the foreground on it, never in the background; a request pops up one card at a time and is never approved by itself; Not now ignores that device for ten minutes; a request shows the new device's name and a six-digit code from a committed key agreement that both screens show, to be matched by eye; approving takes the person's passkey; the link goes sealed with the agreed key, and its sign-in pass grants only 15 minutes of reach, as above. A fake link from a device in the middle gets it nothing more: its passkey sign-in is bound to the device and the hub it pinned (P28.15). |
| A new machine trusts only the devices its owner approved | The claim carries the claimer's devices as their hub lists them, approved by the claim's passkey assertion, which is bound to the connection (P28.15); `trust_device` needs a fresh assertion and adds a device for the caller's own person only. A hub never tells a host whom to trust; it only lists hosts, and a device it lists a host to must still be trusted by that host. A hub that lied about your devices could add one to the claim being approved, and is trusted with every route and backup already (P28.23). |
| A machine the hub lists is the machine | Devices pin the fingerprint the host itself sent in its authenticated replication hello; a different certificate fails the pin. A hub serving its own would get a TLS handshake under a key usable nowhere else, and no passkey assertion (P28.23). |
| Revocation | Revoking a device on the hub drops its WireGuard peer and refuses its relay token renewals; revoking it on a machine refuses it inside every route, as today. A device signed out of a machine stays out until a passkey turns it back on. |
| No clash with other VPNs | herder's WireGuard is userspace and herder-only: no system profile, routes or DNS. |
| Provider login tokens | Untouched by every route. The Cloudflare API token is a hub secret, used by the hub only. |
| Terminals owner-only | Untouched: roles come from each machine's own auth. |
| The local gateway forwards ciphertext and grants nothing (#1107) | The daemon opens a gateway stream only for a client connected from loopback that shows the key it wrote into the profile's `gateway.json` (0600, new at every start); any other is refused `403`. Whoever can read that file can read the profile's WireGuard private keys and device keys beside it, so the key grants nothing they do not hold: a member's or another OS user's app cannot read it. It is no proxy: it opens only an address of a machine saved in the machine's profile (a route as saved, or the socket under its tunnel or relay URL, so on that machine's herder port) or of the hub it is linked to, and any route through a WireGuard config imported in the profile (`wg://<tunnel>/<ip:port>`, the hub or a machine being signed in to included: the owner holds that config anyway, and a client that opened its own tunnel with it would take the server's one peer under that key from the daemon's tunnel and back, cutting both); anything else is refused `404 unknown_host`, and the client dials that itself (a machine it is signing in to, until saved). Every refusal is logged with the peer and target. It dials only what the client could dial itself with the machine's config: it holds no key of the inner TLS, which pins the far machine's certificate and presents the client's own device key, so the far machine authenticates and authorizes the device exactly as on a direct connection. A stream ends as soon as either side ends, and a far socket gone silent is noticed by TCP keepalive or, inside a WireGuard tunnel, within 15 s. The imported WireGuard private key stays on the device, read by the daemon running as the same user from the same 0600 file. |

## Failure modes

| Failure | What the user sees |
| --- | --- |
| The router's WireGuard server is down or its UDP port blocked | The `wg://` route gets no handshake answer and loses its race; other routes answer. Its error says "no answer from <address> through the WireGuard server <endpoint> in 5s". |
| At home with the own-VPN route ranked first by the user | The race still starts the LAN address 300 ms later; the tunnel usually fails (hairpin) and the LAN wins. |
| AllowedIPs do not cover a machine | No `wg://` route is added for it. |
| The hub's UDP port is not forwarded | `wg://hub/…` never handshakes; the Hub tab's reach check (P26.3) says so for that route. |
| The device's hub enrollment was lost or replaced | The handshake is ignored; the device enrolls a new key once it next reaches the hub and `GetRemoteAccess` says not enrolled. |
| Cloudflare API token wrong or lacking scope | `RemoteAccess::relay`/`tunnel` state `failed` with Cloudflare's message. |
| The Worker is down, or the token expired while away | The `relay+wss://` route fails with the Worker's status (401 names an expired token); it renews on the next connection to the hub. |
| A route drops mid-use | The supervisor's grace and race, as for any drop; one connection, no duplicate. |
| A WireGuard tunnel goes silent (the server gave the key's peer to another device, its path is gone) | Every connection inside it hears nothing, neither data, acknowledgement nor an answer to a probe every 5 s, and is reset within 15 s (herder-wireguard). A host's replication to its hub, which pings every 5 s, also gives up after 15 s of silence whatever it waits on, logs "replication paused", and dials again. |
| The daemon on the device stops (service stopped, update, crash) | Every connection it carried ends; the supervisors race again, now directly, through the app's own sockets and the same imported config. Remote access says "This Mac's herder isn't answering". The next connection after it is back goes through it again. |
| The daemon on the device is older, a hub, or not owned by this device | It refuses `/gateway/` (404, 403); the client connects directly, as without one. |
| The daemon is not linked to the hub whose `wg://hub/` route a machine has | That route is refused `unreachable` ("this machine is linked to no hub"); the other routes answer. Link the machine to the hub. |
| The daemon's service sees another config dir than the app (`XDG_CONFIG_HOME` set only in a shell) | The app finds no `gateway.json` and connects directly (on a Mac, `~/Library/Logs/herder/app.log` says each route it tried and never "found this device's herder"); the daemon does not find the imported config, and its `wg://` routes fail. Set `profile_dir` in `daemon.toml`. |
| herder's daemon is uninstalled, its `gateway.json` left behind | The app says the daemon isn't answering and connects directly; delete the file. |

## Contract

What every P27 todo builds on. Added in P27.1; optional fields and new commands, so
`PROTOCOL_VERSION` and `REPLICATION_VERSION` stay.

**`herder-protocol::remote`** (commands answered by hubs; a daemon that has none of it
answers `unsupported`):

| Command | Who | Answer |
| --- | --- | --- |
| `GetRemoteAccess` | any client device | `CommandResult::RemoteAccess { remote_access: RemoteAccess }`: `settings` (owners only), `wireguard: Option<WireGuardOffer { endpoint, enrolled }>`, `relay`/`tunnel: Option<RouteStatus { url, state, error }>` |
| `SetRemoteAccess { settings: RemoteAccessSettings }` | owners | the same `RemoteAccess`, as applied |
| `EnrollWireGuard { public_key }` | any client device (a host enrolls on its replication hello instead) | `CommandResult::WireGuardEnrolled { enrollment: WireGuardEnrollment { endpoint, hub_public_key, address, hub_address } }` |
| `UnenrollWireGuard` | any client device | `Applied` |
| `GetRelayToken` | any client device | `CommandResult::RelayToken { grant: RelayGrant { url, token, expires_at } }` |
| `GetSignInPass` (P28.13) | a person's or an owner's device | `CommandResult::SignInPass { pass: SignInPass { wireguard: Option<WireGuardPass { private_key, enrollment }>, relay: Option<RelayGrant> } }` |

`RemoteAccessSettings { wireguard: Option<WireGuardSettings { port, endpoint }>,
cloudflare: Option<CloudflareSettings { account_id, api_token: SecretRef, relay: bool,
tunnel_hostname: Option<String> }> }`.

**P28.23** (a new machine joins every device of yours): `SignIn::ClaimOwnership::devices:
Vec<DeviceCard { fingerprint, client }>`, `CommandBody::TrustDevice { device, assertion }`
(answered `applied`), `UserDevice::fingerprint`, `FleetHost::fingerprint` and `addresses`,
`HostHello::fingerprint` and `addresses`; all optional fields and a new command, so
`PROTOCOL_VERSION` and `REPLICATION_VERSION` stay. Client API 30: `Client::unforget`.

**Replication**: `HostHello::cloudflare_relay` (the host keeps a control socket to the hub's
Durable Object relay when granted one), `HubHello::relay_grant: Option<RelayGrant>` and
`HubMessage::RelayGrant { grant }` (sent only to hosts that set it).

**#1107** (the daemon is the brain): `RelayRoute::Gateway(address)` (`/gateway/<address>`, on
a daemon, from a client on its machine) and `RelayErrorCode::Unreachable` (502); no message
changes, so `PROTOCOL_VERSION` and `REPLICATION_VERSION` stay. Client API 33:
`Client::gateway() -> GatewayState { Direct, Through { host_id }, Down { host_id, error } }`,
and `wireguard::Tunnels` (`new`, `connect`, `connect_covering`, `close_idle`), which the
daemon uses for the machine's imported configs. Daemon config: `profile_dir`.

**`herder-client-core`** (`CLIENT_API_VERSION` 24):

| Item | P27.1 | Filled in by |
| --- | --- | --- |
| `route_kind(address) -> RouteKind` (`HomeNetwork`, `OwnVpn { tunnel }`, `Direct`, `SystemVpn`, `HubWireGuard`, `Tunnel`, `Hub { hub }`, `CloudflareRelay`) | done | P27.3, P27.5 add their forms to `normalize` |
| `Client::set_route(host_id, address, RouteChoice)` (`Auto`, `Pinned`, `Disabled`), `Machine::pinned_address`, `Machine::disabled_addresses` | done | |
| `Client::import_wireguard(name, config) -> WireGuardTunnel`, `wireguard_tunnels()`, `remove_wireguard(id)`; `WireGuardTunnel { id, name, endpoint, allowed_ips, kind, up }` | parse, validate, store | P27.3: the tunnel, its routes, `up` |
| `Client::set_hub_wireguard(host_id, enabled)` | `Local` error "not available yet" | P27.4: done; removed in client API 32, devices enroll on their own on each connection |

## Crates

- **WireGuard: `boringtun` 0.7, `default-features = false`.** Only its `noise::Tunn` (the
  protocol state machine: handshakes, cookies, timers, encapsulate/decapsulate), no device,
  no TUN, no FFI. Cloudflare's, used in WARP; releases in January and May 2026 after a
  quiet 2023-2025; crypto on `ring`, which the workspace already uses. Mullvad's fork
  `gotatun` is more active (0.7 to 0.10 between August and November 2026) but its API churns
  release to release and it pulls `aws-lc-rs` (default), `eyre`, `typed-builder`,
  `windows-sys` and a TUN layer we do not use; `Tunn` is the same protocol either way, so a
  switch later is local to one module. `defguard_boringtun` is a lightly used fork.
- **TCP/IP: `smoltcp` 0.14**, with `medium-ip`, `proto-ipv4`, `proto-ipv6`, `socket-tcp`.
  No kernel interface needed, no allocation per packet, used by onetun and embassy for the
  same job.
- Both live in a new crate, **`herder-wireguard`** (P27.3): a tokio driver that pumps one
  `Tunn` per peer and one `smoltcp::Interface` on a UDP socket, and exposes connected TCP
  streams as `AsyncRead + AsyncWrite` (client: `connect(addr)`; hub: `accept()` for a
  fixed address and port). `herder-client-core` and `herder-daemon` depend on it; nothing
  else does.
- The Durable Object relay is plain JavaScript under `deploy/cloudflare-relay/` (P27.5),
  type-checked with `// @ts-check` and `tsc --noEmit` against `@cloudflare/workers-types`,
  so the hub embeds and uploads the file as it is, with no build step; its tests
  run under `workerd`/miniflare in CI, never against Cloudflare.

## Todos

- **P27.1 · [CONTRACT] Remote access design** (this doc and the contract above).
- **P27.2 · Stay on the route in use; ping less when idle.** Done (#707). Pinned and
  disabled routes came with P27.1 and are tested there.
- **P27.3 · herder's built-in WireGuard client, for any WireGuard server.** Done when a
  client connects to an in-process daemon through a test WireGuard server (in-process,
  `herder-wireguard`) with an imported config, the `wg://` route is added from
  `AllowedIPs`, ranks after the home network and races as designed, the tunnel's socket
  closes when idle, the apps (QR and file) and TUI import a config, and bad-network tests
  cover it.
- **P27.4 · herder's own WireGuard on the hub, one click.** Done when a paired device
  enrolls on its own once the owner turns it on (it enabled it with `set_hub_wireguard`
  until client API 32) and reaches a machine through `hub://` with the hub
  on `wg://hub/…` in a test; an unenrolled key's handshake gets no answer; revoking a
  device drops its peer; `deploy/hub.yaml` has the UDP port and docs say which port to
  forward.
- **P27.5 · Durable Object relay in the user's Cloudflare account.** Done when herder
  deploys, updates and removes the Worker via the API (tested against a mocked API), a
  local `workerd` relays a session end to end in a test, connections without a valid
  token (missing, expired, wrong kind or host) are refused, tokens renew, and the
  `relay+wss://` route ranks last as designed.
- **P27.6 · Managed Cloudflare Tunnel for the hub.** Done (`herder-daemon::hub::cloudflare`,
  `hub::remote_access`, which keeps the settings for every route): with the settings above:
  done when, with a token and `tunnel_hostname`, herder sets up, repairs and removes the
  tunnel and hostname (mocked API), the hub runs `cloudflared` and publishes the hostname
  as a public address, `RemoteAccess::tunnel` reports its state, and docs cover it.
- **P27.7 · Sign in to a front door with a browser.** Done as P28.7 (#724): the apps' machine
  page and the TUI's routes (`s`).
- **P27.8 · Remote access options in the Hub tab.** Done as P28.8: the apps' Remote access page
  (#714) and the TUI's remote access screen (`w` in the fleet), with `GetRemoteAccess`,
  `SetRemoteAccess`, `set_route`, `route_kind` and the WireGuard calls as their data.

[`RelayGrant`]: ../crates/herder-protocol/src/remote.rs
