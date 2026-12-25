# linux

The herder app for Linux: GTK 4 and libadwaita, on `herder-client-core` directly, laid out and
styled as the Mac app (`apple/`, `docs/apple-design.md`), dark as it is. It opens the same
profile as the TUI (`$XDG_CONFIG_HOME/herder`), so machines added in either show in both.

- **Welcome:** a device with no machines opens on it, as the Mac app does: **I already use
  herder** signs this device in from a link an app of yours shares, with a code that app
  approves; **I'm new to herder** says how to install herder on a first machine. A
  `herder://` link opened with the app (it handles the scheme) fills in Add a Machine.
- **Sidebar:** Board (badged amber with the requests waiting on you), Chats, Hub, Integrations, then
  every project merged across machines with its live counts (amber waiting, blue running), and
  a dot per machine at the foot.
- **List pane:** the section's requests first, each approval answered with Deny or Allow and a
  question with its choices; then its tasks by day of last activity, each with its state glyph,
  title, what it is doing, project, branch and machine, a task tree's agents folded under it
  and the archived tasks last. The search filters them.
- **Session:** beside the list, its transcript with tool calls that unfold, its pull requests,
  the pending request, and the composer with the account, model and permission mode.
- **Hub:** each hub with the machines that sync to it set in under it (its connection, how
  far it is reached and what it keeps), then the other machines, each opening its page with
  its connection, address, sessions and herder, to reconnect, rename or forget; then each
  hub's remote access: herder's WireGuard on it, which an owner turns on or off and this
  device uses or not, and its Cloudflare tunnel and relay. Its one **Add** asks what to add:
  **A device of yours** shows the `herder://fleet` link of every machine as a QR code to scan
  on the new device, with **Copy Link**; **A machine** signs this device in from the `herder://fleet` link an app of
  yours shares, or by address and fingerprint, as `herder login` does: an app of yours approves
  it with its passkey.
- **Integrations** (owners of a machine): the machines' Slack and Telegram bots, each with how
  it stands (one this device can't manage says why), opening its page: its people and their
  roles, what new threads run on, and removing it; then the catalog, where Slack and
  Telegram install through **Add Bot** and the rest are coming soon. The logos are the Mac
  app's files (`apple/HerderKit/Sources/HerderKit/Resources/IntegrationLogos`, with their
  licences in its `NOTICE.md`).
- **New Session** (<kbd>Ctrl</kbd>+<kbd>N</kbd>): a project on a connected machine, or a chat,
  and the first prompt.

Under 1000 sp the sidebar slides over; under 680 sp the list and the session take turns.

`herder-gtk --demo` opens the demo fleet the Mac app offers (`apple/scripts/record-demo.sh`),
with no profile and no connection.

## Install

herder's package repos install it with herder itself (the root README's install section,
`packaging/repo/README.md`); then open herder from the launcher or run `herder-gtk`. The
`herder` AUR package (`packaging/aur/README.md`) has the same files.

## Build

It is a member of the root workspace, built only on Linux (elsewhere the binary just says
so). Install the GTK 4 and libadwaita dev packages (`libgtk-4-dev libadwaita-1-dev` on
Debian/Ubuntu, `gtk4 libadwaita` on Arch), then:

```sh
cargo run -p herder-gtk            # or: cargo run -p herder-gtk -- --demo
```

To give it its icon in the launcher, put the binary on your `PATH` and install its desktop
entry and icon:

```sh
install -Dm644 linux/data/sh.herder.Herder.desktop ~/.local/share/applications/sh.herder.Herder.desktop
install -Dm644 linux/data/icons/hicolor/scalable/apps/sh.herder.Herder.svg \
  ~/.local/share/icons/hicolor/scalable/apps/sh.herder.Herder.svg
```

## Test

The window tests need a display: CI runs them under `xvfb-run`. Locally, use broadway:

```sh
gtk4-broadwayd :23 & B=$!    # GTK 4's daemon; `broadwayd` is GTK 3's and never draws
GDK_BACKEND=broadway BROADWAY_DISPLAY=:23 cargo test -p herder-gtk
kill $B                      # only yours: `pkill` would stop other sessions' daemons too
```

Pick a display number no other session uses. Set `GDK_BACKEND` explicitly, as a desktop session presets it to Wayland. The same goes for
`xvfb-run`: without `GDK_BACKEND=x11`, GTK opens the windows on the Wayland desktop instead. No browser needs to
be attached and `GSK_RENDERER` stays unset: a screenshot test presents its widget in a window,
lets it settle for about a second, then `screenshots::capture` asks for frames until one comes
(`design_gallery_screenshots` is the pattern, light and dark through
`adw::StyleManager::set_color_scheme`). One test drives a full turn against a real daemon with
the fake adapter.
`cargo test -p herder-gtk screenshots -- --ignored` renders the demo fleet into
`docs/screenshots/p8-8/`; `design_gallery_screenshots` renders the design system's gallery
(`herder-gtk --design-gallery`) into `docs/screenshots/ds-1/`.

Broadway crashes (`decode_nodes: assertion failed (node != NULL)`) when an `adw::Dialog` that
opens on a `gtk::Entry` is presented: `confirm_destructive` with typing, and the import forms.
Render the dialog's content inline in a window of its own instead (`design::confirmation`, as the
gallery does). The crash also comes now and then after expander or scroll changes; run again.
