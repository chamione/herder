# P40 · Web app

People use herder from a browser with no app installed: the same fleet, sessions, settings
and administration as the Mac app. The browser is an ordinary herder **device**. It holds its
own device key and reaches every machine over the same end-to-end mutual TLS as the apps, so
neither the hub nor anything in between sees inside or gains new authority.

## Decisions

### The browser is a device

- `herder-client-core` compiles to `wasm32-unknown-unknown` and runs in the browser:
  rustls, the device key, the protocol, the cache and the supervisor. The browser's only
  transport is a WebSocket, so the web app reaches a machine through a `wss://` address
  of it or of its hub (a tunnel or a reverse proxy with a web-PKI certificate,
  [public-access.md](../public-access.md)). It runs the same pinned, mutual TLS inside the
  WebSocket's binary frames, as the apps already do through a tunnel. Hub relay
  ([hub-relay.md](../hub-relay.md)) then reaches every other machine.
- The tunnel listener admits WebSocket upgrades whose `Origin` is the web app's
  (`https://herder.sh`) or a loopback `http://` origin (for `trunk serve`), and refuses every
  other origin with 403. That is safe because the inner mutual TLS, with the pinned daemon
  certificate and a device key no other page can reach, still authenticates every connection.
- A machine with no `wss://` address can't be reached from the browser. The web app says
  so and links to the remote access setup. Browsers can't set custom headers on a
  WebSocket, so a front door such as Cloudflare Access works only through its browser
  cookie, not through service-token headers.
- The device key lives in the browser's IndexedDB for the web app's origin. Each browser
  profile is its own device, listed under its person like any other. An owner can revoke it
  the same way.
- No contract changes are needed to connect: the browser signs in with the existing
  `SignIn` methods. Any client-core API added for the browser goes through its own
  `[CONTRACT]` issue.

### Where it's served: `https://herder.sh/app/`

- herder's passkeys belong to the relying party `herder.sh` (`PASSKEY_RP_ID`). A browser can
  use them only on a `herder.sh` origin. Serving the app from `herder.sh` lets a person
  **sign in, claim a machine and accept an invite with a passkey in the browser alone**.
  That is what "without apps" requires. Synced passkeys (iCloud Keychain, Google Password
  Manager) are the same ones the apps use.
- `herder.sh` serves only static files: the WASM bundle and its HTML shell, published by the
  Pages workflow from each release. It never sees traffic to machines. The browser
  connects directly to the person's machines and hub.
- The app shares its origin with the marketing site, which comes from the same repository
  and release, so they are equally trusted. If the app later moves to its own origin, its
  browsers sign in again.
- A hub does not serve the web app in this phase.

### Built in Rust with Leptos

- The UI is a new crate, `herder-web` (Leptos, client-side rendering, built with `trunk`).
  It calls `herder-client-core` directly, as the Linux app does, so a protocol or core
  change that breaks it fails `ci` in the same PR. There is no binding layer and no
  JavaScript toolchain.
- It follows the Apple apps' design ([apple-design.md](../apple-design.md)): light and dark,
  and responsive from phone to desktop. A narrow window folds its panes as the Mac's does.
- `docs/screens.toml` gains a `web` column beside `apple` and `linux`, with the same
  `// screen: <id>` tags and `scripts/screens.py` checks. A screen not yet in the web app is
  `web = { todo = "P40.<n>" }`. AGENTS.md's "Apps" rule covers the web app too once a
  screen is level.

### Full parity, grown in layers

The web app aims for everything the Mac app does. Each layer lands on a web app that works
end to end:

1. Foundation: client-core on WASM, the `herder-web` shell, signing in, publishing to
   `herder.sh/app/`, and the `web` column in `screens.toml`.
2. The window and its lists, starting a session, a session (transcript, composer,
   approvals, questions, children, artifacts, checkpoints, pull requests).
3. Terminals, for owners only (xterm.js-equivalent rendering of the existing terminal
   stream). Members never see one.
4. Hub and machines, providers and accounts.
5. People, devices and passkeys, including approving other devices and browsers from the
   web app.
6. Integrations and bots, projects, skills, activity and shortcuts.

### No diagnostics from the browser

The web app sends no diagnostics: `herder-client-core` records none on wasm32 (its Sentry and
PostHog clients do not run in a browser), and the web app adds none. So it never asks whether
to send them: the Diagnostics question is `na` in the `web` column. If the web app ever sends
diagnostics, this decision changes first, and the question comes with it.

### Keyboard shortcuts in the browser

A browser keeps its own shortcuts (Ctrl or ⌘ with a letter, digit or Tab, and some function
keys), and a page can't reliably take them. So the web app's shortcuts are single keys, as
many web apps' are, which act only while no text field has the focus: `N` for a new session,
`R` to reconnect, `?` for the cheat sheet, `,` for Shortcut settings and `1`–`4` for the Board,
Machines, Integrations and Skills. Rebinding refuses a key the browser keeps. The keys are
kept in the browser's `localStorage`, per browser profile, as the apps keep theirs per device.

### Commands that need a passkey

The web client signs a command that needs a fresh passkey assertion (keeping a secret on a
hub, opening a terminal) with the browser's passkey, as the apps sign with Face ID: it opens
`herder-client-core` with the browser's WebAuthn as its `Authenticator`.

Native-only screens (the iPhone tab bar, the pairing QR scanner, nearby-device popups) get
`web = { na = "<why>" }` with a browser equivalent where one exists: a pasted link in
place of a scanned QR code, for example.

## Done when

- [ ] A person with no app opens `https://herder.sh/app/`, signs in with a passkey, and sees
      every machine of their fleet through their hub.
- [ ] A person with only a browser claims a fresh hub, and an invited member joins one.
- [ ] They start a session, follow its transcript live, answer its approvals and questions,
      and open its pull requests, all from a phone-sized and a desktop-sized window.
- [ ] An owner opens a terminal. A member sees no terminal anywhere.
- [ ] Every entry in `docs/screens.toml` has a `web` value that is a tagged item or `na`,
      with no `todo` left.
- [ ] Tests run the web client against daemons and a hub with the fake adapter, with no real
      provider. The WASM build and its tests run in `ci`.

## Implementation rules

One implementation issue per branch and PR. Keep phase codes in issue and PR titles.
Separate public protocol, store and client-core contract changes into their own
`[CONTRACT]` issues. Record changes to these product decisions here before implementing
them.
