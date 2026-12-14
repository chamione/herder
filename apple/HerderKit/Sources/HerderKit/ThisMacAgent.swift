#if os(macOS)
import Foundation
import Herder
import ServiceManagement
import SwiftUI

/// herder's daemon as a LaunchAgent of this app (P28.20): only the direct-download Mac app,
/// which is not sandboxed, bundles the `herder` binary (Contents/Helpers/herder) and the
/// agent's plist (Contents/Library/LaunchAgents), so "Run agents on this Mac" is one switch
/// there. The TestFlight build has neither and keeps This Mac's Terminal step.
@MainActor @Observable
final class ThisMacAgent {
    static let shared = ThisMacAgent()

    /// The plist's name, and the label `herder service install` gives the same daemon.
    nonisolated static let label = "sh.herder.daemon"

    /// Whether this build bundles the daemon: the direct-download build.
    nonisolated static let bundled = FileManager.default.fileExists(atPath: plist.path)
        && FileManager.default.isExecutableFile(atPath: binary.path)

    nonisolated static let binary = Bundle.main.bundleURL.appending(path: "Contents/Helpers/herder")
    nonisolated private static let plist = Bundle.main.bundleURL.appending(path: "Contents/Library/LaunchAgents/\(label).plist")
    /// Where `herder service install` puts the same daemon's agent.
    private static let cliPlist = URL.homeDirectory.appending(path: "Library/LaunchAgents/\(label).plist")

    private let service = SMAppService.agent(plistName: "\(label).plist")
    /// The agent's state as last read.
    private(set) var status: SMAppService.Status = .notRegistered
    private(set) var error: String?
    /// This Mac's daemon is `herder service install`'s, on herder's own config: the app's
    /// updates don't reach it, and Switch hands it to the app (`switchToApp`).
    private(set) var terminalInstall = false
    /// Switch is moving the daemon to the app.
    private(set) var switching = false
    /// Switch moved it, in this run of the app.
    private(set) var switched = false
    /// Switch waits for the sessions running on this Mac to finish (`switchWhenIdle`).
    private(set) var waiting = false
    private var waiter: Task<Void, Never>?

    /// Whether This Mac's page and Hub › Updates show Switch, or how it went.
    var offersSwitch: Bool { Self.bundled && (terminalInstall || waiting || switching || switched) }

    var on: Bool { status == .enabled || status == .requiresApproval }
    /// macOS waits for the person to allow herder in Login Items.
    var needsApproval: Bool { status == .requiresApproval }

    private init() { refresh() }

    func refresh() {
        status = service.status
        terminalInstall = Self.bundled && Self.terminalProgram != nil
    }

    /// The binary `herder service install`'s agent runs, when it runs `herder daemon` on the
    /// default config, as the app's agent does; nil with no such agent, or one run another way.
    private static var terminalProgram: String? {
        guard let data = try? Data(contentsOf: cliPlist),
              let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
              let arguments = plist["ProgramArguments"] as? [String],
              arguments.count == 2, arguments[1] == "daemon", !arguments[0].contains(".app/")
        else { return nil }
        return arguments[0]
    }

    /// Where the install script puts `herder`, which Switch links to the app's binary.
    nonisolated private static let localBinary = URL.homeDirectory.appending(path: ".local/bin/herder")

    /// The sessions running on `host`, this Mac, which switching stops.
    static func running(_ fleet: Fleet, on host: HostId) -> Int {
        Int(fleet.machines.first { $0.hostId == host }?.resources?.runningTurns ?? 0)
    }

    /// Switch: moves the daemon to the app once no session runs on `host`, this Mac, as a
    /// herder update waits for idle; switching restarts the daemon, which stops them.
    func switchWhenIdle(fleet: Fleet, host: HostId) {
        guard terminalInstall, !waiting, !switching else { return }
        waiting = true
        waiter = Task {
            while !Task.isCancelled, Self.running(fleet, on: host) > 0 {
                try? await Task.sleep(for: .seconds(2))
            }
            guard !Task.isCancelled else { return }
            waiting = false
            await switchToApp()
        }
    }

    /// Switch Now: switches without waiting, which stops the sessions running on this Mac.
    func switchNow() async {
        waiter?.cancel()
        waiter = nil
        waiting = false
        await switchToApp()
    }

    /// Switch Now's confirmation: how many sessions stop on `host`, this Mac.
    func switchingNow(fleet: Fleet, host: HostId) -> DestructiveAction {
        let running = Self.running(fleet, on: host)
        let machine = fleet.machines.first { $0.hostId == host }
        let name = machine?.name ?? host
        var consequences = ["herder restarts on \(name), run by the app."]
        if running > 0 {
            consequences.append(running == 1 ? "The session running on \(name) stops."
                                : "The \(running) sessions running on \(name) stop.")
        }
        return DestructiveAction(
            verb: "Switch", object: "herder", identity: machine?.herderVersion.map { "herder \($0)" } ?? "herder",
            scope: .machine(name), preposition: "on",
            consequences: consequences,
            recovery: "Resume them once it is back; their conversations stay on \(name).") {
            Task { await self.switchNow() }
            return nil
        }
    }

    /// Moves this Mac's daemon from the Terminal install to the app's agent, which updates with
    /// the app: boots the Terminal agent out and removes its plist, registers the app's under
    /// the same label (the daemon reads the same data and config from the home dir), and waits
    /// for it to answer. ~/.local/bin/herder becomes a link to the app's binary, so `herder` in
    /// Terminal follows the app too.
    func switchToApp() async {
        refresh()
        guard terminalInstall, !switching, let program = Self.terminalProgram else { return }
        error = nil
        switching = true
        defer {
            switching = false
            refresh()
        }
        // Fails when launchd had not loaded it, which leaves nothing to stop.
        _ = await Self.launchctl(["bootout", "gui/\(getuid())/\(Self.label)"])
        do {
            try FileManager.default.removeItem(at: Self.cliPlist)
        } catch {
            self.error = error.localizedDescription
            return
        }
        if service.status == .enabled {
            await recover()
        } else {
            do {
                try service.register()
                Self.agentVersion = Self.version
            } catch {
                self.error = error.localizedDescription
            }
        }
        if error != nil { return }
        refresh()
        if needsApproval { SMAppService.openSystemSettingsLoginItems() }
        if program == Self.localBinary.path { Self.linkLocalBinary() }
        var deadline = ContinuousClock.now + .seconds(15)
        while !(await LocalHerder.listening()) {
            // Waiting for the person to allow herder in Login Items does not count.
            refresh()
            if needsApproval { deadline = ContinuousClock.now + .seconds(15) }
            if ContinuousClock.now > deadline {
                error = whyNotAnswering()
                return
            }
            try? await Task.sleep(for: .seconds(1))
        }
        switched = true
    }

    /// Replaces the Terminal install's ~/.local/bin/herder, a file of its own, with a link to
    /// the app's binary; a link already there is left alone.
    private static func linkLocalBinary() {
        let files = FileManager.default
        guard (try? files.destinationOfSymbolicLink(atPath: localBinary.path)) == nil else { return }
        try? files.removeItem(at: localBinary)
        try? files.createSymbolicLink(at: localBinary, withDestinationURL: binary)
    }

    /// Runs `launchctl` with `arguments`; whether it succeeded.
    nonisolated private static func launchctl(_ arguments: [String]) async -> Bool {
        await Task.detached {
            let launchctl = Process()
            launchctl.executableURL = URL(filePath: "/bin/launchctl")
            launchctl.arguments = arguments
            launchctl.standardOutput = FileHandle.nullDevice
            launchctl.standardError = FileHandle.nullDevice
            guard (try? launchctl.run()) != nil else { return false }
            launchctl.waitUntilExit()
            return launchctl.terminationStatus == 0
        }.value
    }

    /// Registers the agent, which starts the daemon; macOS may first ask to allow it in Login
    /// Items, which opens.
    func turnOn() {
        error = nil
        if FileManager.default.fileExists(atPath: Self.cliPlist.path) {
            error = "herder already runs here, installed from Terminal. Switch it to the app on This Mac’s page."
            return
        }
        do {
            try service.register()
            Self.agentVersion = Self.version
        } catch {
            self.error = error.localizedDescription
        }
        refresh()
        if needsApproval { SMAppService.openSystemSettingsLoginItems() }
    }

    /// This app's build, and the one whose daemon the agent last started.
    private static let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? ""
    private static var agentVersion: String? {
        get { UserDefaults.standard.string(forKey: "thisMacAgentVersion") }
        set { UserDefaults.standard.set(newValue, forKey: "thisMacAgentVersion") }
    }

    /// Unregisters the agent, which stops the daemon and the sessions on this Mac.
    func turnOff() async {
        error = nil
        do {
            try await service.unregister()
        } catch {
            self.error = error.localizedDescription
        }
        refresh()
    }

    /// After an update replaced the app, and the daemon in it, restarts the daemon so it runs
    /// the new binary: launchd keeps the old one running until it exits.
    func restartIfUpdated() {
        guard Self.bundled, service.status == .enabled, Self.version != Self.agentVersion else { return }
        Self.agentVersion = Self.version
        let kickstart = Process()
        kickstart.executableURL = URL(filePath: "/bin/launchctl")
        kickstart.arguments = Self.kickstart
        try? kickstart.run()
    }

    /// `launchctl kickstart -k` of the agent: starts its daemon, or starts it again.
    nonisolated private static var kickstart: [String] { ["kickstart", "-k", "gui/\(getuid())/\(label)"] }

    /// Starts the daemon of an agent macOS has registered but that does not run: kickstarts it,
    /// and when launchd does not know the job, as when the record outlived an earlier copy of
    /// the app, registers the agent afresh.
    func recover() async {
        error = nil
        guard Self.bundled, service.status == .enabled else { return }
        if await Self.launchctl(Self.kickstart) { return }
        try? await service.unregister()
        do {
            try service.register()
            Self.agentVersion = Self.version
        } catch {
            self.error = error.localizedDescription
        }
        refresh()
    }

    /// Why the daemon does not answer, in one line: what macOS says of the agent, else the
    /// daemon's last error in its log.
    func whyNotAnswering() -> String {
        refresh()
        switch status {
        case .requiresApproval:
            return "Allow herder in System Settings › Login Items."
        case .notRegistered, .notFound:
            return "macOS didn’t register herder to run in the background. Try again, or restart this Mac first."
        default:
            return Self.lastLoggedError() ?? "herder started but isn’t answering."
        }
    }

    /// The daemon's own log, as `settle_app_agent` (herder-daemon) opens it.
    private static let log = URL.homeDirectory.appending(path: "Library/Logs/herder/daemon.log")

    /// The last error among the last lines of the daemon's log: a tracing ERROR line, or the
    /// `herder: …` line it prints when it exits on one.
    private static func lastLoggedError() -> String? {
        guard let handle = try? FileHandle(forReadingFrom: log) else { return nil }
        defer { try? handle.close() }
        let end = (try? handle.seekToEnd()) ?? 0
        try? handle.seek(toOffset: end > 8192 ? end - 8192 : 0)
        guard let data = try? handle.readToEnd() else { return nil }
        let lines = String(decoding: data, as: UTF8.self).split(separator: "\n").suffix(40)
        guard let line = lines.last(where: { $0.hasPrefix("herder: ") || $0.contains(" ERROR ") })
        else { return nil }
        return line.trimmingCharacters(in: .whitespaces)
    }

    /// The daemon's `herder://own` link, which makes the passkey here its owner: what
    /// `herder claim` prints.
    static func claimLink() async throws -> PairLink {
        let binary = Self.binary
        let output = try await Task.detached {
            let claim = Process()
            claim.executableURL = binary
            claim.arguments = ["claim"]
            let pipe = Pipe()
            claim.standardOutput = pipe
            claim.standardError = pipe
            try claim.run()
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            claim.waitUntilExit()
            return String(decoding: data, as: UTF8.self)
        }.value
        guard let link = pairLink(in: output) else {
            throw ThisMacClaimError(message: output.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        return link
    }
}

/// `herder claim` printed no link: what it printed instead.
struct ThisMacClaimError: LocalizedError {
    let message: String
    var errorDescription: String? { message.isEmpty ? "herder claim printed no link" : message }
}

/// On a launch of the direct-download Mac app after an update, restarts its daemon on the new
/// binary.
@MainActor public func restartThisMacAgentIfUpdated() {
    guard ThisMacAgent.bundled else { return }
    ThisMacAgent.shared.restartIfUpdated()
}

/// This Mac's daemon installed from Terminal, which the app's updates don't reach, on This
/// Mac's page: Switch hands it to the app (`ThisMacAgent.switchToApp`), then offers the
/// `herder` command. Declining leaves the Version row's Update, which updates it where it is.
struct SwitchToAppRow: View {
    let fleet: Fleet
    /// This Mac.
    let hostId: HostId
    /// The herder this Mac runs.
    let version: String?
    @State private var agent = ThisMacAgent.shared
    @State private var confirming: DestructiveAction?

    var body: some View {
        SettingRow(label: "herder on this Mac", hint: hint, saved: agent.error.map { SaveState.failed($0) }) {
            if agent.switching {
                ProgressView().controlSize(.small)
            } else if agent.waiting {
                Button("Switch Now…") { confirming = agent.switchingNow(fleet: fleet, host: hostId) }
                    .buttonStyle(.secondary)
                    .controlSize(.small)
                    .accessibilityIdentifier("switch-to-app-now")
            } else if agent.terminalInstall {
                Button("Switch") { agent.switchWhenIdle(fleet: fleet, host: hostId) }
                    .buttonStyle(.secondary)
                    .controlSize(.small)
                    .accessibilityIdentifier("switch-to-app")
            }
        }
        .destructiveConfirmation($confirming)
        if agent.switched {
            InstallCommandLineToolButton()
                .padding(.horizontal, Theme.cellPadding)
                .padding(.vertical, Space.p8)
        }
    }

    private var hint: String {
        if agent.switching { return "Moving herder to the app…" }
        if agent.waiting { return Self.waitingHint }
        if agent.switched { return "The app runs herder now, and updates it with itself." }
        return Self.question(version)
    }

    /// While Switch waits for this Mac's sessions, here and in Hub › Updates.
    static let waitingHint = "Switches when nothing is running here."

    /// Switch's question, here and in Hub › Updates.
    static func question(_ version: String?) -> String {
        let installed = version.map { "herder on this Mac is \($0), installed from Terminal." }
            ?? "herder on this Mac is installed from Terminal."
        return installed + " Let the app run it, so it updates with the app?"
    }
}

/// The one switch that runs herder's daemon on this Mac; turning it off asks first.
struct RunAgentsHereRow: View {
    @State private var agent = ThisMacAgent.shared
    @State private var confirmingOff = false

    var body: some View {
        SettingRow(label: "Run agents on this Mac", hint: hint, saved: agent.error.map { SaveState.failed($0) }) {
            Toggle("Run agents on this Mac", isOn: Binding(get: { agent.on }, set: { on in
                if on { agent.turnOn() } else { confirmingOff = true }
            }))
            .labelsHidden()
            .toggleStyle(.settings)
            .accessibilityIdentifier("run-agents-here")
        }
        .task {
            // Follows Login Items, where the person allows it or turns it off.
            while !Task.isCancelled {
                agent.refresh()
                try? await Task.sleep(for: .seconds(2))
            }
        }
        .confirmationDialog("Stop running agents on this Mac?", isPresented: $confirmingOff) {
            Button("Stop", role: .destructive) { Task { await agent.turnOff() } }
        } message: {
            Text("herder stops on this Mac, and so do the sessions running here.")
        }
    }

    private var hint: String {
        if agent.needsApproval { return "Allow herder in System Settings › Login Items" }
        return agent.on ? "Starts at every login" : "Starts herder in the background"
    }
}

/// Welcome's last step after signing in, on the direct-download Mac app: this Mac runs agents
/// too, with nothing to choose. It turns the agent on, approves the daemon it starts with your
/// passkey, which links it to your hub and lets your other devices in (herder-client-core),
/// then says so in one line. Skip leaves that switch to Add › This Mac.
struct RunAgentsStep: View {
    let fleet: Fleet
    /// Ends Welcome.
    let done: () -> Void
    @State private var agent = ThisMacAgent.shared
    /// Bumped by Try Again; the work runs while this step shows.
    @State private var attempt = 0
    @State private var running = false
    /// What it is doing, in one line.
    @State private var progress: String?
    @State private var problem: String?
    /// This Mac runs agents and is yours.
    @State private var approved = false

    var body: some View {
        WelcomePage(title: approved ? "You’re all set" : "Setting up this Mac",
                    subtitle: approved ? Self.doneLine : "Sessions you start from your other devices can run here.",
                    hint: running || approved ? "" : "Uses \(Biometry.name) once.") {
            if running && agent.needsApproval {
                HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                    Text("Allow herder in System Settings › Login Items.")
                        .font(Theme.body).foregroundStyle(Theme.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Button("Open System Settings") { SMAppService.openSystemSettingsLoginItems() }
                        .buttonStyle(.secondary)
                        .controlSize(.small)
                }
                .accessibilityIdentifier("run-agents-login-items")
            } else if let progress {
                HStack(spacing: Space.p8) {
                    ProgressView().controlSize(.small)
                    Text(progress).font(Theme.body).foregroundStyle(Theme.secondary)
                }
                .accessibilityIdentifier("run-agents-progress")
            }
            if let problem {
                Callout(Tone.danger, title: "Agents aren’t running here", message: problem)
                    .accessibilityIdentifier("run-agents-problem")
            }
            if approved { InstallCommandLineToolButton() }
        } dock: {
            if approved {
                WelcomeButton(title: "Done", action: done)
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("run-agents-done")
            } else if !running {
                WelcomeButton(title: "Skip", kind: .secondary, action: done)
                    .accessibilityIdentifier("run-agents-not-now")
                WelcomeButton(title: "Try Again") { attempt += 1 }
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("run-agents-here")
            }
        }
        .task(id: attempt) { await run() }
    }

    /// How long the daemon may take to answer before this step says why it does not.
    private static let patience = Duration.seconds(15)

    /// The one line Welcome ends with.
    static let doneLine = "This Mac runs agents too. You can turn it off on its page."

    /// Turns the agent on, waits for its daemon and approves it with your passkey. Closing the
    /// passkey prompt leaves it to try again.
    private func run() async {
        running = true
        problem = nil
        defer {
            running = false
            progress = nil
        }
        agent.refresh()
        if !agent.on {
            agent.turnOn()
            if let error = agent.error {
                problem = error
                return
            }
        } else if !(await LocalHerder.listening()) {
            // Registered but not running, as when macOS kept the record of an earlier copy.
            await agent.recover()
            if let error = agent.error {
                problem = error
                return
            }
        }
        do {
            progress = "Starting herder on this Mac…"
            var deadline = ContinuousClock.now + Self.patience
            while !(await LocalHerder.listening()) {
                // Follows Login Items, where macOS may ask to allow herder first: waiting for
                // the person does not count.
                agent.refresh()
                if agent.needsApproval { deadline = ContinuousClock.now + Self.patience }
                if ContinuousClock.now > deadline {
                    problem = agent.whyNotAnswering()
                    return
                }
                try await Task.sleep(for: .seconds(1))
            }
            // Already yours, as after Skip and Add › This Mac.
            let local = { (address: String) in MachineRow.isLocal(address, names: MachineRow.loopback) }
            if fleet.machines.contains(where: { $0.addresses.contains(where: local) }) {
                approved = true
                return
            }
            progress = "Approving this Mac…"
            guard case .approve(let request) = try await ThisMacAgent.claimLink(), request.kind == .machine
            else { throw ThisMacClaimError(message: "") }
            guard try await fleet.approve(request, with: passkeyAuthenticator()) != nil else { return }
        } catch {
            if !isCancelled(error) { problem = describe(error) }
            return
        }
        approved = true
    }
}
#endif
