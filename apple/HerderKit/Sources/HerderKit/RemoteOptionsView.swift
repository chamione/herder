import Herder
import SwiftUI
import UniformTypeIdentifiers

/// What the Remote access page does, as closures, so it is drawn in tests without a fleet.
struct RemoteActions {
    /// Asks the hub again what it sets up.
    var refresh: @MainActor () -> Void = {}
    /// Pins a machine's address, disables it or puts it back in the race.
    var setRoute: @MainActor (HostId, String, RouteChoice) throws -> Void = { _, _, _ in }
    /// Sets a machine's addresses in the order they are tried.
    var setAddresses: @MainActor (HostId, [String]) throws -> Void = { _, _ in }
    /// Imports a WireGuard config's text under a name.
    var importConfig: @MainActor (String, String) throws -> Void = { _, _ in }
    var removeTunnel: @MainActor (String) throws -> Void = { _ in }
    /// Puts a machine's address first and reconnects it through that address now.
    var connectThrough: @MainActor (HostId, String) async throws -> Void = { _, _ in }
    /// Sets what the hub sets up (owners).
    var setSettings: @MainActor (RemoteAccessSettings) async throws -> Void = { _ in }
    /// Keeps the Cloudflare API token on the hub (owners).
    var putToken: @MainActor (String) async throws -> Void = { _ in }
    /// Signs in with a browser to the login proxy in front of the hub's tunnel at an address:
    /// the closure shows the proxy's login page, cancelled once the hub has the token.
    var signInToFrontDoor: @MainActor (String, @escaping @MainActor (URL) async -> Void) async throws -> Void = { _, _ in }
}

/// Your machines, as rows on the Remote access page: each one's route in use and round trip;
/// a tap opens its routes in the order they are tried, each to pin, disable or move.
struct MachineRoutesList: View {
    let machines: [MachineRoutes]
    let actions: RemoteActions
    @State private var open: HostId?
    @State private var error: String?

    /// `open` starts that machine's routes open, as a screenshot shows them.
    init(machines: [MachineRoutes], actions: RemoteActions, open: HostId? = nil) {
        self.machines = machines
        self.actions = actions
        _open = State(initialValue: open)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(machines.enumerated()), id: \.element.id) { index, machine in
                if index > 0 { RowDivider() }
                DisclosureRow(title: machine.name, value: machine.line,
                              isExpanded: Binding(get: { open == machine.hostId },
                                                  set: { open = $0 ? machine.hostId : nil })) {
                    RouteMark(state: machine.route == nil ? .notSetUp : .working)
                } content: {
                    routes(machine)
                }
                .accessibilityIdentifier("remote-access-machine")
            }
            if let error {
                Callout(.danger, title: error).padding(Theme.cellPadding)
            }
        }
        .accessibilityIdentifier("remote-access-machines")
    }

    /// The machine's routes, first tried first, each with its choice.
    private func routes(_ machine: MachineRoutes) -> some View {
        let addresses = machine.entries.map(\.address)
        return VStack(alignment: .leading, spacing: Space.p12) {
            ForEach(Array(machine.entries.enumerated()), id: \.element.id) { index, entry in
                HStack(spacing: Space.p8) {
                    Text("\(index + 1)").font(Theme.meta.monospacedDigit()).foregroundStyle(Theme.tertiary)
                        .frame(width: 16, alignment: .trailing)
                    VStack(alignment: .leading, spacing: Space.p2) {
                        HStack(spacing: Space.p6) {
                            Text(entry.name).font(Theme.label).foregroundStyle(Theme.text).lineLimit(1)
                            if entry.inUse { Badge("In use", tone: .success) }
                        }
                        Text(entry.address).font(Theme.monoSmall).foregroundStyle(Theme.tertiary)
                            .lineLimit(1).truncationMode(.middle)
                    }
                    .opacity(entry.choice == .disabled ? 0.5 : 1)
                    Spacer(minLength: Space.p8)
                    Menu {
                        Picker("Use", selection: Binding(get: { entry.choice }, set: { choice in
                            perform { try actions.setRoute(machine.hostId, entry.address, choice) }
                        })) {
                            Text("Automatic").tag(RouteChoice.auto)
                            Text("Use Only This").tag(RouteChoice.pinned)
                            Text("Don’t Use").tag(RouteChoice.disabled)
                        }
                        .pickerStyle(.inline)
                        Divider()
                        Button("Try Earlier", systemImage: "arrow.up") {
                            perform { try actions.setAddresses(machine.hostId, Self.moving(addresses, from: index, by: -1)) }
                        }
                        .disabled(index == 0)
                        Button("Try Later", systemImage: "arrow.down") {
                            perform { try actions.setAddresses(machine.hostId, Self.moving(addresses, from: index, by: 1)) }
                        }
                        .disabled(index == addresses.count - 1)
                    } label: {
                        HStack(spacing: Space.p4) {
                            Text(MachineRoutes.label(entry.choice))
                            Image(systemName: "chevron.up.chevron.down").imageScale(.small).foregroundStyle(Theme.tertiary)
                        }
                    }
                    .menuStyle(.button)
                    .buttonStyle(.secondary)
                    .controlSize(.small)
                    .menuIndicator(.hidden)
                    .fixedSize()
                    .accessibilityIdentifier("remote-access-route-choice")
                }
            }
        }
    }

    /// `addresses` with the one at `index` moved `by` places, kept in bounds.
    static func moving(_ addresses: [String], from index: Int, by offset: Int) -> [String] {
        var addresses = addresses
        let to = min(max(index + offset, 0), addresses.count - 1)
        addresses.swapAt(index, to)
        return addresses
    }

    private func perform(_ action: () throws -> Void) {
        do {
            try action()
            error = nil
        } catch {
            self.error = describe(error)
        }
    }
}

/// Your WireGuard server, through herder's own WireGuard client: each imported config with its
/// status, and the form that imports one from a QR code, a file or its text. A QR code, from
/// the camera or a screenshot (chosen, dropped, or pasted on the Mac), is imported at once.
struct OwnVpnFacts: View {
    let access: FleetReach
    let actions: RemoteActions
    @Binding var importing: Bool
    /// Whether scanning the router's QR code comes first, as setup offers it: **Scan QR Code…**
    /// is the button, and a file or the config's text one step in.
    var scanFirst = false
    private var options: RemoteOptions { access.options }
    @State private var choosingFile = false
    @State private var scanning = false
    @State private var name = ""
    @State private var config: String
    @State private var error: String?
    /// The config **Try It Now** is reconnecting through.
    @State private var trying: String?
    @State private var removal: DestructiveAction?

    /// `config` fills the form with that text, as a screenshot shows it.
    init(access: FleetReach, actions: RemoteActions, importing: Binding<Bool>, scanFirst: Bool = false,
         config: String = "") {
        self.access = access
        self.actions = actions
        _importing = importing
        self.scanFirst = scanFirst
        _config = State(initialValue: config)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            switch options.gateway {
            case .through:
                Text("This Mac’s herder uses these configs, for the app and for itself.")
                    .font(Theme.meta).foregroundStyle(Theme.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("remote-access-gateway")
            case .down:
                Callout(.warning, title: "This Mac’s herder isn’t answering",
                        message: "The app connects directly until it’s back.")
                    .accessibilityIdentifier("remote-access-gateway")
            case .direct:
                EmptyView()
            }
            if !options.imported.isEmpty {
                // Flat in the open row: a box here would be a card inside the group's card.
                VStack(spacing: 0) {
                    ForEach(Array(options.imported.enumerated()), id: \.element.id) { index, tunnel in
                        if index > 0 { RowDivider() }
                        row(tunnel)
                    }
                }
            }
            if importing {
                form
            } else if scanFirst {
                HStack(spacing: Space.p8) {
                    Button("Scan QR Code…") { scanning = true }
                        .buttonStyle(.primary)
                        .accessibilityIdentifier("remote-access-scan-vpn")
                    Button("File or Text…") { importing = true }
                        .buttonStyle(.secondary)
                        .accessibilityIdentifier("remote-access-import-vpn")
                }
                .controlSize(.small)
            } else {
                Button(options.imported.isEmpty ? "Import WireGuard config…" : "Import Another…") { importing = true }
                    .buttonStyle(.secondary).controlSize(.small)
                    .accessibilityIdentifier("remote-access-import-vpn")
            }
            if let error {
                Callout(.danger, title: error)
            }
        }
        .destructiveConfirmation($removal)
        .fileImporter(isPresented: $choosingFile, allowedContentTypes: [.item]) { result in
            if case .success(let url) = result { read(url) }
        }
        #if os(iOS)
        .fullScreenCover(isPresented: $scanning) { scanner }
        #else
        .sheet(isPresented: $scanning) { scanner }
        .onDrop(of: [.fileURL, .image], isTargeted: nil) { providers in dropped(providers) }
        #endif
    }

    /// The camera, looking for the QR code of a WireGuard config, which it imports at once.
    private var scanner: some View {
        QRScanner(
            hint: "Point the camera at the QR code your router shows for this device’s WireGuard config.",
            rejected: "That QR code holds no WireGuard config.",
            otherwise: "Choose the .conf file, or a screenshot of the code, instead.",
            close: { scanning = false }
        ) { payload in
            guard isWireGuardConfig(payload) else { return false }
            config = payload
            importConfig()
            return true
        }
    }

    /// An imported config's row: its mark, name and status (why it is not in use, when it is
    /// not), **Try It Now** while a machine it reaches is connected over another route, and its
    /// removal in the menu.
    private func row(_ tunnel: RemoteOptions.Tunnel) -> some View {
        let working = tunnel.up || access.tunnelUses[tunnel.id]?.contains(where: \.carried) == true
        // Unbroken, so an endpoint wraps after its dots and keeps its port in view.
        return DataRow(title: tunnel.name, subtitle: access.status(tunnel).unbroken) {
            RouteMark(state: working ? .working : .idle)
        } accessories: {
            if let use = access.tryable(tunnel) {
                Button(trying == tunnel.id ? "Trying…" : "Try It Now") {
                    run(tunnel.id) { try await actions.connectThrough(use.hostId, use.address) }
                }
                .buttonStyle(.secondary).controlSize(.small)
                .disabled(trying != nil)
                .accessibilityIdentifier("remote-access-try-vpn")
            }
        } menu: {
            Button("Remove from This Device…", systemImage: "trash", role: .destructive) { remove(tunnel) }
                .accessibilityIdentifier("remote-access-remove-vpn")
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            FormField(label: "Name", optional: true) {
                TextInput(placeholder: "Home router", text: $name)
            }
            FormField(label: "Config", help: "Its private key stays on this device. Only herder’s connections use it, so another VPN here stays on.") {
                TextInput(placeholder: "[Interface]\nPrivateKey = …\n\n[Peer]\nEndpoint = …", text: $config, mono: true,
                          lines: 4...10)
            }
            // One row where it fits; on a narrow phone, or with large text, the sources over
            // the buttons.
            ViewThatFits(in: .horizontal) {
                HStack(spacing: Space.p8) {
                    sources
                    Spacer(minLength: 0)
                    finish
                }
                VStack(alignment: .leading, spacing: Space.p8) {
                    HStack(spacing: Space.p8) { sources }
                    HStack(spacing: Space.p8) { finish }
                }
            }
            .controlSize(.small)
        }
    }

    /// Where a config comes from: the camera first, a QR code being how routers hand it out;
    /// then a file, the config or a screenshot of its code; on the Mac a pasted screenshot.
    @ViewBuilder private var sources: some View {
        // The primary button until there is text to import.
        Button("Scan QR Code…") { scanning = true }
            .buttonStyle(HerderButtonStyle(config.isEmpty ? .primary : .secondary))
            .accessibilityIdentifier("remote-access-scan-vpn")
        Button("Choose File…") { choosingFile = true }.buttonStyle(.secondary)
        #if os(macOS)
        Button("Paste Image") { pasteImage() }
            .buttonStyle(.secondary)
            .help("Imports the QR code in a screenshot you copied.")
        #endif
    }

    @ViewBuilder private var finish: some View {
        Button("Cancel") { close() }.buttonStyle(.ghost)
        Button("Import") { importConfig() }
            .buttonStyle(HerderButtonStyle(config.isEmpty ? .secondary : .primary))
            .disabled(config.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            .accessibilityIdentifier("remote-access-import-vpn-save")
    }

    /// Asks before removing `tunnel` from this device, saying which machines lose it.
    private func remove(_ tunnel: RemoteOptions.Tunnel) {
        let carried = access.tunnelUses[tunnel.id]?.filter(\.carried).map(\.name) ?? []
        let removeTunnel = actions.removeTunnel
        removal = Self.removal(of: tunnel, carried: carried) {
            do {
                try removeTunnel(tunnel.id)
                return nil
            } catch {
                return describe(error)
            }
        }
    }

    /// The removal of `tunnel` from this device, naming the machines it carries now.
    static func removal(of tunnel: RemoteOptions.Tunnel, carried: [String],
                        perform: @escaping @MainActor () async -> String?) -> DestructiveAction {
        var consequences: [String] = []
        if !carried.isEmpty {
            consequences.append("\(FleetReach.joined(carried)) \(carried.count == 1 ? "reconnects" : "reconnect") over another route.")
        }
        return DestructiveAction(
            verb: "Remove", object: "WireGuard config", identity: tunnel.name, detail: tunnel.endpoint,
            scope: .device, consequences: consequences,
            irreversible: "Its private key is deleted from this device. To use it again, add a new client "
                + "for this device on your WireGuard server and import that config.", perform: perform)
    }

    /// Runs `action` for the config `id`, its error under the rows.
    private func run(_ id: String, _ action: @escaping () async throws -> Void) {
        trying = id
        Task {
            do {
                try await action()
                error = nil
            } catch {
                self.error = describe(error)
            }
            trying = nil
        }
    }

    /// Imports `config`, named as typed, and closes the form.
    private func importConfig() {
        perform {
            try actions.importConfig(name.isEmpty ? "WireGuard" : name, config)
            close()
        }
    }

    /// The QR code of a WireGuard config in the image `data` holds, imported at once.
    private func importImage(_ data: Data) {
        guard let payload = QRImage.payloads(in: data).first(where: isWireGuardConfig) else {
            error = "That image holds no QR code of a WireGuard config."
            return
        }
        config = payload
        importConfig()
    }

    #if os(macOS)
    /// A screenshot copied to the clipboard, or an image file copied in the Finder.
    private func pasteImage() {
        let board = NSPasteboard.general
        let file = (board.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL])?.first
        if let file, UTType(filenameExtension: file.pathExtension)?.conforms(to: .image) == true {
            read(file)
        } else if let data = board.data(forType: .png) ?? board.data(forType: .tiff) {
            importImage(data)
        } else {
            error = "The clipboard holds no image. Copy a screenshot of the QR code first."
        }
    }

    /// A file or an image dropped on the section: read as Choose File… reads it.
    private func dropped(_ providers: [NSItemProvider]) -> Bool {
        guard let provider = providers.first else { return false }
        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            _ = provider.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                Task { @MainActor in read(url) }
            }
        } else {
            _ = provider.loadDataRepresentation(for: .image) { data, _ in
                guard let data else { return }
                Task { @MainActor in importImage(data) }
            }
        }
        return true
    }
    #endif

    /// A `.conf` file's text into the form, named after the file; an image, a screenshot of
    /// the config's QR code, imported at once.
    private func read(_ url: URL) {
        if UTType(filenameExtension: url.pathExtension)?.conforms(to: .image) == true {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            guard let data = try? Data(contentsOf: url) else {
                error = "Couldn’t read \(url.lastPathComponent)."
                return
            }
            importImage(data)
            return
        }
        do {
            config = try SecretInput(contentsOf: url).text
            if name.isEmpty { name = url.deletingPathExtension().lastPathComponent }
            error = nil
        } catch {
            self.error = describe(error)
        }
    }

    private func close() {
        importing = false
        name = ""
        config = ""
        error = nil
    }

    private func perform(_ action: () throws -> Void) {
        do {
            try action()
            error = nil
        } catch {
            self.error = describe(error)
        }
    }
}

/// herder's WireGuard on the hub: to every device, whether it uses it (every device signed in
/// to the hub joins it on its own); to an owner, its
/// endpoint and port, to turn it on, change it or turn it off.
struct HubWireGuardFacts: View {
    let options: RemoteOptions
    let hubName: String
    let actions: RemoteActions
    @State private var endpoint = ""
    @State private var port = ""
    @State private var editing = false
    @State private var error: String?
    @State private var removal: DestructiveAction?

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            if let on = options.hubWireGuard {
                VStack(spacing: 0) {
                    SettingRow(label: options.enrolled ? "This device uses it away from home"
                                   : "This device joins it on its next connection", hint: on) {
                        EmptyView()
                    }
                    .accessibilityIdentifier("remote-access-hub-wireguard-status")
                }
            }
            if options.owner, options.answered {
                if editing || options.hubWireGuard == nil {
                    form
                } else {
                    HStack(spacing: Space.p8) {
                        Button("Change…") { edit() }.buttonStyle(.secondary)
                        Button("Turn off on hub…") { turnOff() }
                            .buttonStyle(.danger)
                            .accessibilityIdentifier("remote-access-hub-wireguard-off")
                    }
                    .controlSize(.small)
                }
            }
            if let error {
                Callout(.danger, title: error)
            }
        }
        .destructiveConfirmation($removal)
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            FormField(label: "Router’s public name and port", help: "A dynamic DNS name is fine.") {
                TextInput(placeholder: "home.example.net:\(RemoteOptions.defaultPort)", text: $endpoint, mono: true)
            }
            FormField(label: "UDP port on the hub", help: "Forward it on your router to \(hubName).", optional: true) {
                TextInput(placeholder: "\(RemoteOptions.defaultPort)", text: $port, mono: true)
            }
            HStack(spacing: Space.p8) {
                if editing {
                    Button("Cancel") { editing = false }.buttonStyle(.ghost)
                }
                Button(options.hubWireGuard == nil ? "Turn On" : "Save") {
                    let settings = WireGuardSettings(port: UInt16(port) ?? RemoteOptions.defaultPort,
                                                     endpoint: endpoint.trimmingCharacters(in: .whitespaces))
                    run {
                        try await actions.setSettings(options.settings(wireGuard: settings))
                        editing = false
                    }
                }
                .buttonStyle(.primary)
                .disabled(!endpoint.contains(":"))
                .accessibilityIdentifier("remote-access-hub-wireguard-on")
            }
            .controlSize(.small)
        }
        .onAppear(perform: fill)
    }

    private func fill() {
        endpoint = options.wireGuardEndpoint
        port = options.wireGuardPort.map(String.init) ?? ""
    }

    private func edit() {
        fill()
        editing = true
    }

    /// Asks before turning it off on the hub, for every device and machine that uses it.
    private func turnOff() {
        let settings = options.settings(wireGuard: nil)
        let setSettings = actions.setSettings
        removal = Self.turningOff(options.hubWireGuard ?? options.wireGuardEndpoint, on: hubName) {
            do {
                try await setSettings(settings)
                return nil
            } catch {
                return describe(error)
            }
        }
    }

    /// Turning the hub's WireGuard at `endpoint` off, for every device and machine that uses it.
    static func turningOff(_ endpoint: String, on hubName: String,
                           perform: @escaping @MainActor () async -> String?) -> DestructiveAction {
        DestructiveAction(
            verb: "Turn off", object: "Hub WireGuard", identity: endpoint,
            scope: .hub(hubName), preposition: "on",
            consequences: ["Every device and machine that uses it loses this route and reconnects another way."],
            irreversible: "The hub’s WireGuard keys and every device’s pairing are deleted. Turned on again, it "
                + "has new keys, and each device joins it again on its next connection.", perform: perform)
    }

    private func run(_ action: @escaping () async throws -> Void) {
        Task {
            do {
                try await action()
                error = nil
            } catch {
                self.error = describe(error)
            }
        }
    }
}

/// Cloudflare: to everyone, the tunnel's and the relay's state; to owners, the account and API
/// token once, then the tunnel's hostname and the relay, to set up, change or remove.
struct CloudflareFacts: View {
    let options: RemoteOptions
    let hubName: String
    let actions: RemoteActions
    @State private var account = ""
    @State private var token = ""
    @State private var hostname = ""
    @State private var relay = false
    @State private var editing = false
    @State private var error: String?
    @State private var removal: DestructiveAction?

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            if options.tunnel != nil || options.relay != nil {
                KeyValueList(keyWidth: 110) {
                    if let tunnel = options.tunnel { status("Tunnel", tunnel) }
                    if let relay = options.relay { status("Relay", relay) }
                }
            }
            if options.owner, options.answered {
                if editing {
                    form
                } else {
                    HStack(spacing: Space.p8) {
                        Button(options.cloudflare == nil ? "Set Up…" : "Change…") { edit() }
                            .buttonStyle(.secondary)
                            .accessibilityIdentifier("remote-access-cloudflare-set-up")
                        if options.cloudflare != nil {
                            Button("Remove from hub…") { remove() }
                                .buttonStyle(.danger)
                                .accessibilityIdentifier("remote-access-cloudflare-remove")
                        }
                    }
                    .controlSize(.small)
                }
            }
            if let error {
                Callout(.danger, title: error)
            }
        }
        .destructiveConfirmation($removal)
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            FormField(label: "Account ID") {
                TextInput(placeholder: "0123456789abcdef", text: $account, mono: true)
            }
            FormField(label: "API token",
                      help: options.cloudflareToken == nil
                          ? "With Workers Scripts, Cloudflare Tunnel and DNS edit. It stays on the hub, as a secret no device reads back."
                          : "Kept on the hub. Type a new one to replace it.") {
                TextInput(placeholder: options.cloudflareToken == nil ? "" : "Kept", text: $token, mono: true, secure: true)
            }
            FormField(label: "Tunnel hostname", help: "On your zone, for a tunnel.", optional: true) {
                TextInput(placeholder: "hub.example.com", text: $hostname, mono: true)
            }
            FormField(label: "Relay", help: "For no public IP and no domain, on workers.dev.") {
                Toggle("Relay", isOn: $relay).labelsHidden().toggleStyle(.settings)
            }
            HStack(spacing: Space.p8) {
                Button("Cancel") { editing = false }.buttonStyle(.ghost)
                Button("Set Up") { save() }
                    .buttonStyle(.primary)
                    .disabled(!complete)
                    .accessibilityIdentifier("remote-access-cloudflare-save")
            }
            .controlSize(.small)
        }
    }

    private func edit() {
        account = options.cloudflareAccount
        hostname = options.tunnelHostname
        relay = options.relayOn
        token = ""
        editing = true
    }

    /// An account, a token (typed, or kept), and a tunnel or the relay.
    private var complete: Bool {
        !account.trimmingCharacters(in: .whitespaces).isEmpty
            && (!token.isEmpty || options.cloudflareToken != nil)
            && (relay || !hostname.trimmingCharacters(in: .whitespaces).isEmpty)
    }

    private func save() {
        let typed = token
        token = ""
        let host = hostname.trimmingCharacters(in: .whitespaces)
        let settings = CloudflareSettings(accountId: account.trimmingCharacters(in: .whitespaces),
                                          apiToken: options.cloudflareToken ?? RemoteOptions.tokenRef, relay: relay,
                                          tunnelHostname: host.isEmpty ? nil : host)
        run {
            if !typed.isEmpty { try await actions.putToken(typed) }
            try await actions.setSettings(options.settings(cloudflare: settings))
            editing = false
        }
    }

    /// Asks before the hub takes its tunnel and relay down, for every device that uses them.
    private func remove() {
        var consequences: [String] = []
        if !options.tunnelHostname.isEmpty {
            consequences.append("The hub deletes its tunnel at \(options.tunnelHostname).")
        }
        if options.relayOn {
            consequences.append("The hub deletes its relay from your Cloudflare account.")
        }
        consequences.append("Devices connected through them reconnect another way.")
        let settings = options.settings(cloudflare: nil)
        let setSettings = actions.setSettings
        removal = DestructiveAction(
            verb: "Remove", object: "Cloudflare",
            identity: options.tunnelHostname.isEmpty ? "relay" : options.tunnelHostname,
            scope: .hub(hubName), consequences: consequences,
            recovery: "Set it up again; the API token stays in the hub’s secrets.") {
            do {
                try await setSettings(settings)
                return nil
            } catch {
                return describe(error)
            }
        }
    }

    private func status(_ label: String, _ status: RemoteOptions.Status) -> some View {
        KeyValueRow(key: label) {
            HStack(spacing: Space.p6) {
                RouteMark(state: status.state)
                Text(Self.said(status)).font(Theme.body).foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    /// "hub.example.com", "Setting up hub.example.com…", "Failed: The token lacks …".
    static func said(_ status: RemoteOptions.Status) -> String {
        let host = URL(string: status.url)?.host ?? status.url
        let message = status.error ?? "Cloudflare refused it"
        return switch status.state {
        case .working: host
        case .wontWork: "Failed: \(message.prefix(1).uppercased())\(message.dropFirst())"
        default: "Setting up \(host)…"
        }
    }

    private func run(_ action: @escaping () async throws -> Void) {
        Task {
            do {
                try await action()
                error = nil
            } catch {
                self.error = describe(error)
            }
        }
    }
}
