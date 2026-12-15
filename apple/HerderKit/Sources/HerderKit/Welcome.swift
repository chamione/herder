import Herder
import Observation
import SwiftUI
#if os(iOS)
import UIKit
#endif

/// Welcome: the first launch of a device with no machines. It asks one question, new to herder
/// or already using it. Someone new goes through three steps, each with one button forward:
/// their name (the person's and the passkey's), installing herder on a machine, and approving
/// it with a passkey made then. Someone who already uses herder sets up from their other device:
/// nearby, or with the QR code or link it shows. Either way they sign in to its machines here,
/// in Welcome, so they never become a second person with a second passkey.
@MainActor @Observable
final class WelcomeFlow {
    enum Step: Equatable {
        /// New to herder, or already using it.
        case choice
        /// Your name, for the person and the passkey's label.
        case name
        /// Installing herder on a machine, and taking the link it prints.
        case machine
        /// Making the machine yours with a new passkey.
        case approve
        /// The machine is yours: one next step.
        case done
        /// Waiting on a device of yours nearby to send its machines (`NearbyJoin`).
        case nearby
        /// Scanning or pasting the code another device of yours shows.
        case code
        /// Signing in to the machines another device of yours shared (`shared`).
        case signIn
        /// Signed in: this Mac runs agents too, on the direct-download Mac app only.
        case runAgents
    }

    /// Where the first machine's herder comes from, which decides what to run there.
    enum Install: CaseIterable {
        /// Installed now, on Linux or a Mac.
        case linuxOrMac
        /// herder's image, on Kubernetes or Docker.
        case container
        /// The machine runs herder already.
        case hasHerder
    }

    /// Makes the machine of `request` yours, as a new person called `name` with a passkey made
    /// now: its host id.
    typealias Approve = @MainActor (_ request: ApprovalRequest, _ name: String) async throws -> HostId?

    var step = Step.choice
    var name: String
    var install = Install.linuxOrMac
    /// The machine the scanned or pasted link offers.
    private(set) var request: ApprovalRequest?
    private(set) var approving = false
    /// What went wrong with the link or the approval, to show above the buttons.
    private(set) var problem: String?
    /// The machine, once yours.
    private(set) var machine: HostId?
    /// The machines another device of yours shared, to sign in to.
    private(set) var shared: FleetLink?

    init(name: String = Fleet.deviceUserName) {
        self.name = name
    }

    /// The name as it will be saved.
    var person: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// Which of You · Machine · Approve the step is, and 3 once all are done; nil for the choice.
    var progress: Int? {
        switch step {
        case .choice, .nearby, .code, .signIn, .runAgents: nil
        case .name: 0
        case .machine: 1
        case .approve: 2
        case .done: 3
        }
    }

    /// Whether a machine added another way ends Welcome: not while the new path is approving
    /// its machine or showing it is done, nor while signing in to shared machines, whose first
    /// one signed in is not the last, nor while this Mac starts running agents.
    var yieldsToAMachine: Bool { ![Step.approve, .done, .signIn, .runAgents].contains(step) }

    /// Whether signing in ends by this Mac running agents too: only the direct-download Mac app
    /// bundles herder's daemon.
    static var asksToRunAgents: Bool {
        #if os(macOS)
        ThisMacAgent.bundled
        #else
        false
        #endif
    }

    /// Signed in to your other device's machines: this Mac runs agents too, where it can; false
    /// when Welcome is done.
    func signedIn() -> Bool {
        guard Self.asksToRunAgents else { return false }
        go(.runAgents)
        return true
    }

    func begin() { go(.name) }

    /// Asks a device of yours nearby for its machines.
    func findNearby() { go(.nearby) }

    /// Scans or pastes the code another device of yours shows instead.
    func useCode() { go(.code) }

    /// Signs in to the machines another device of yours shared, here in Welcome.
    func signIn(_ link: FleetLink) {
        shared = link
        go(.signIn)
    }

    func confirmName() {
        guard !person.isEmpty else { return }
        go(.machine)
    }

    func back() {
        switch step {
        case .choice, .done, .runAgents: break
        case .name, .nearby, .code: go(.choice)
        case .signIn:
            shared = nil
            go(.choice)
        case .machine: go(.name)
        case .approve: go(.machine)
        }
    }

    /// Takes the link in text pasted. See `take(_:)` of a link.
    func take(_ text: String?) {
        let text = text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard let link = pairLink(in: text) else {
            if step == .code {
                problem = text.isEmpty ? "Copy the link your other device shows, then paste it."
                    : "That is not a herder link. On your other device, tap Add › A device of yours, then Copy Link."
            } else {
                problem = text.isEmpty ? "Copy the herder://own link the machine prints, then paste it."
                    : "That is not the herder://own link the machine prints."
            }
            return
        }
        take(link)
    }

    /// Takes a link scanned or pasted: the machines another device of yours shares go on to
    /// sign in to them as you; on the new path, a new machine's goes on to approve it.
    func take(_ link: PairLink) {
        switch link {
        case .fleet(let shared):
            signIn(shared)
        case .approve where step == .code:
            problem = "That code is a machine’s. Scan the one your other device shows under Add › A device of yours."
        case .approve(let request) where request.kind == .machine:
            self.request = request
            go(.approve)
        case .approve(let request) where request.kind == .browser:
            problem = "That code signs a browser in. Add a machine first, then approve the browser from You."
        case .approve:
            problem = "That code signs a terminal in. The new machine prints its own code when herder is installed, or with `herder claim`."
        }
    }

    /// Makes the machine yours with `approve`. Closing the passkey prompt leaves it to try again.
    func approve(with approve: Approve) async {
        guard let request, !approving else { return }
        approving = true
        problem = nil
        defer { approving = false }
        do {
            machine = try await approve(request, person)
            step = .done
        } catch where isCancelled(error) {
            return
        } catch {
            problem = describe(error)
        }
    }

    private func go(_ step: Step) {
        problem = nil
        self.step = step
    }
}

extension WelcomeFlow.Install {
    var title: String {
        switch self {
        case .linuxOrMac: "Linux or Mac"
        case .container: "Kubernetes or Docker"
        case .hasHerder: "It already runs herder"
        }
    }

    var command: String {
        switch self {
        case .linuxOrMac: "curl -fsSL https://herder.sh/install | sh\nherder service install"
        case .container: "kubectl exec -it <pod> -- /herder claim"
        case .hasHerder: MachineSource.claimCommand
        }
    }
}

extension EnvironmentValues {
    /// The device Welcome is on, as it names it ("iPhone"); nil for this one.
    @Entry var welcomeDevice: String?
}

/// Welcome, on a fleet with no machines: the flow's step, full screen, in place of the fleet.
/// `existing` opens Add a machine, to approve one with a passkey you have; `invite`, where
/// there is one, opens a teammate's invite; `finish` ends Welcome, opening what the done step
/// chose. Signing in to another device's machines happens here, not in a sheet over Welcome.
// screen: welcome
struct WelcomeView: View {
    let flow: WelcomeFlow
    let fleet: Fleet
    let existing: () -> Void
    var invite: (() -> Void)?
    let finish: (AppSheet?) -> Void
    @State private var scanning = false
    /// Asking a device nearby, while Welcome waits on one.
    @State private var nearby: NearbyJoin?
    /// Signing in to the machines another device of yours shared.
    @State private var join: FleetJoin?

    var body: some View {
        Group {
            #if os(iOS)
            if scanning {
                PairScanner(scanned: { scanned($0) }, close: { scanning = false })
            } else {
                screen
            }
            #else
            screen
            #endif
        }
        .onAppear { Launch.mark(.content) }
        // On appearing too, not only on a change: Welcome drawn again on the nearby step, as
        // after a layout change, would otherwise show "Looking" with nothing searching.
        .task(id: flow.step == .nearby) { search(flow.step == .nearby) }
        .onDisappear {
            search(false)
            // What is left shows on the Machines list, with Sign In.
            join?.keepUnsigned()
        }
        .task(id: flow.shared) {
            guard let link = flow.shared else {
                join = nil
                return
            }
            let signingIn = FleetJoin(fleet: fleet, link: link)
            join = signingIn
            await signingIn.check()
        }
    }

    /// Starts asking devices nearby, or stops.
    private func search(_ on: Bool) {
        if on, nearby == nil {
            let name = MultipeerTransport.deviceName
            let search = NearbyJoin(transport: MultipeerTransport(.search, name: name), name: name) { [flow] in flow.signIn($0) }
            nearby = search
            search.start()
        } else if !on {
            nearby?.stop()
            nearby = nil
        }
    }

    @ViewBuilder private var screen: some View {
        #if os(macOS)
        if flow.step == .runAgents {
            RunAgentsStep(fleet: fleet) { finish(nil) }
        } else {
            welcomeScreen
        }
        #else
        welcomeScreen
        #endif
    }

    private var welcomeScreen: some View {
        WelcomeScreen(flow: flow, invite: invite, existing: existing, nearby: nearby, join: join, scan: scan,
                      paste: { flow.take(Clipboard.string) },
                      approve: { await flow.approve { request, name in
                          try await fleet.approve(request, with: passkeyAuthenticator(), newPasskey: name)
                      } },
                      finish: finish)
    }

    private var scan: (() -> Void)? {
        #if os(iOS)
        { scanning = true }
        #else
        nil
        #endif
    }

    private func scanned(_ link: PairLink) {
        scanning = false
        flow.take(link)
    }
}

/// Welcome's step as the flow stands, drawn from the flow and what its buttons do alone, so a
/// test can draw each step without a fleet.
struct WelcomeScreen: View {
    let flow: WelcomeFlow
    var invite: (() -> Void)?
    let existing: () -> Void
    /// Asking a device of yours nearby, while the nearby step is on.
    var nearby: NearbyJoin?
    /// Signing in to the machines another device of yours shared, on the sign-in step.
    var join: FleetJoin?
    /// Opens the camera, where there is one.
    var scan: (() -> Void)?
    let paste: () -> Void
    let approve: () async -> Void
    let finish: (AppSheet?) -> Void
    var biometry = Biometry.name
    @Environment(\.touchLayout) private var compact
    @Environment(\.welcomeDevice) private var device
    @Environment(\.exploreDemo) private var explore
    @FocusState private var naming: Bool

    /// Where a passkey made now is kept: the platform's own store, unless a password manager
    /// is set to keep passkeys, which the system asks about as it saves it.
    static let passkeyHome = "Apple Passwords or your password manager"

    var body: some View {
        switch flow.step {
        case .choice: choice
        case .name: nameStep
        case .machine: machineStep
        case .approve: approveStep
        case .done: doneStep
        case .nearby: nearbyStep
        case .code: codeStep
        case .signIn: signInStep
        // WelcomeView draws it, with the fleet it runs on.
        case .runAgents: EmptyView()
        }
    }

    /// "iPhone": this device, as Welcome names it.
    private var here: String { device ?? Self.thisDevice }
    /// The device someone who already uses herder most likely has it on.
    private var other: String { here == "Mac" ? "iPhone" : "Mac" }

    @MainActor static var thisDevice: String {
        #if os(iOS)
        UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone"
        #else
        "Mac"
        #endif
    }

    // MARK: Welcome

    private var choice: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(spacing: Space.p12) {
                    Wordmark()
                        .aspectRatio(Wordmark.size.width / Wordmark.size.height, contentMode: .fit)
                        .frame(maxWidth: compact ? 160 : 180)
                        .padding(.bottom, Space.p20)
                        .accessibilityHidden(true)
                    Text("Welcome to herder")
                        .font(Font.welcomeTitle)
                        .foregroundStyle(Theme.text)
                    Text("Run your coding agents on your own machines, and drive them from anywhere.")
                        .font(Theme.body)
                        .foregroundStyle(Theme.secondary)
                    if !compact {
                        choices.frame(maxWidth: 280).padding(.top, Space.p24)
                    }
                }
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: welcomeColumn)
                .padding(.horizontal, Theme.margin)
                .padding(.top, compact ? 120 : 96)
                .padding(.bottom, Space.p24)
                .frame(maxWidth: .infinity)
            }
            if compact {
                choices
                    .frame(maxWidth: welcomeColumn)
                    .padding(.horizontal, Theme.margin)
                    .padding(.bottom, Space.p12)
                    .frame(maxWidth: .infinity)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .layer(.canvas)
    }

    /// New to herder, the one primary action; already using it, from your other device nearby,
    /// with its code as the quiet way round; and, quieter still, an invite and the demo.
    private var choices: some View {
        VStack(spacing: Space.p8) {
            WelcomeButton(title: "Get started", wide: true) { flow.begin() }
                .accessibilityIdentifier("welcome-new")
            WelcomeButton(title: "Set up from my other device", kind: .secondary, wide: true) { flow.findNearby() }
                .accessibilityIdentifier("welcome-nearby")
            Button("Use a QR code or link instead") { flow.useCode() }
                .buttonStyle(.ghost)
                .controlSize(.small)
                .accessibilityIdentifier("welcome-code")
            if invite != nil || explore != nil {
                HStack(spacing: Space.p4) {
                    if let invite {
                        Button("Open an invite", action: invite)
                            .accessibilityIdentifier("welcome-invite")
                    }
                    if let explore {
                        Button("Explore the demo", action: explore)
                            .accessibilityIdentifier("explore-demo")
                    }
                }
                .buttonStyle(.ghost)
                .padding(.top, Space.p4)
            }
        }
    }

    // MARK: From your other device

    /// Where the other device shows its code, whichever it is.
    static let onYourOtherDevice = "Open herder on your iPhone or Mac and tap Add › A device of yours."

    /// Waiting on a device of yours nearby: what to do there, then one status line for each
    /// step (looking, found and connecting, the code to check while you approve there), and how
    /// it ended with what to do and Try Again. The QR code or link stays the way round
    /// throughout. Once it sends your machines, signing in follows.
    private var nearbyStep: some View {
        let state = nearby?.state ?? .searching
        return WelcomePage(title: "Set up from your other device",
                           subtitle: "Open herder on your iPhone or Mac nearby. It will ask you to approve.",
                           back: { flow.back() }) {
            switch state {
            case .off, .searching, .connecting:
                HStack(spacing: Space.p8) {
                    ProgressView().controlSize(.small)
                    Text(state.line).font(Theme.body).foregroundStyle(Theme.secondary)
                }
                .accessibilityIdentifier("nearby-searching")
            case .matching(let name, let code):
                KeyValueList(keyWidth: 88) {
                    KeyValueRow(key: "Code") {
                        Text(code)
                            .font(.system(.title3, design: .monospaced).weight(.semibold))
                            .foregroundStyle(Theme.text)
                            .accessibilityIdentifier("nearby-code")
                    }
                    KeyValueRow(key: "Device") { WelcomeValue(text: name) }
                }
                .padding(Theme.cellPadding)
                .surface()
                if let help = state.help {
                    Text(help).font(Theme.body).foregroundStyle(Theme.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            case .joined:
                HStack(spacing: Space.p6) {
                    Image(systemName: "checkmark.circle.fill").foregroundStyle(Theme.success)
                    Text(state.line).foregroundStyle(Theme.secondary)
                }
                .font(Theme.body)
            case .notFound:
                // Still looking: the spinner stays, with what to check.
                HStack(spacing: Space.p8) {
                    ProgressView().controlSize(.small)
                    Text("Still looking…").font(Theme.body).foregroundStyle(Theme.secondary)
                }
                Callout(.warning, title: state.line, message: state.help ?? "")
                    .accessibilityIdentifier("nearby-problem")
            case .unreachable, .declined, .lost:
                Callout(.warning, title: state.line, message: state.help ?? "")
                    .accessibilityIdentifier("nearby-problem")
            case .failed:
                Callout(.danger, title: state.line, message: state.help ?? "")
                    .accessibilityIdentifier("nearby-problem")
            }
        } dock: {
            if state.retries, let nearby {
                WelcomeButton(title: "Try Again", symbol: "arrow.clockwise") { nearby.retry() }
                    .accessibilityIdentifier("nearby-retry")
            }
            WelcomeButton(title: "Use a QR code or link instead", kind: .ghost) { flow.useCode() }
                .accessibilityIdentifier("welcome-code")
        }
    }

    /// The code your other device shows, scanned with the camera or its link pasted.
    private var codeStep: some View {
        WelcomePage(title: "Use the code on your other device",
                    subtitle: "\(Self.onYourOtherDevice) It shows a QR code, and Copy Link.",
                    back: { flow.back() }) {
            if let problem = flow.problem {
                Callout(.danger, title: "That link didn’t work", message: problem)
                    .accessibilityIdentifier("welcome-problem")
            }
        } dock: {
            if let scan {
                WelcomeButton(title: "Scan the code", symbol: "camera", action: scan)
                    .accessibilityIdentifier("welcome-scan")
                WelcomeButton(title: "Paste a link instead", kind: .ghost, action: paste)
                    .accessibilityIdentifier("welcome-paste")
            } else {
                WelcomeButton(title: "Paste the link", symbol: "doc.on.clipboard", action: paste)
                    .accessibilityIdentifier("welcome-paste")
            }
        }
    }

    /// Signing in to the machines your other device sent: each machine with how it went, and
    /// the one button forward, Sign in, then Done once one is on this device.
    @ViewBuilder private var signInStep: some View {
        if let join {
            WelcomePage(title: join.title(device: here), subtitle: join.subtitle, hint: join.hint(biometry: biometry),
                        back: join.running || join.signedIn > 0 ? nil : { flow.back() }) {
                JoinFleetContent(join: join, device: here, biometry: biometry, showsProgress: false)
            } dock: {
                if join.toSign > 0 || join.running || !join.started && join.pending > 0 {
                    WelcomeButton(title: join.signInTitle(biometry: biometry), symbol: biometry == "Touch ID" ? "touchid" : "faceid",
                                  busy: join.running) {
                        Task { await join.run() }
                    }
                    .disabled(join.running || join.ready == 0)
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("join-fleet")
                } else if join.signedIn > 0 {
                    WelcomeButton(title: join.pending > 0 ? "Finish later" : "Done") {
                        join.keepUnsigned()
                        if !flow.signedIn() { finish(nil) }
                    }
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("join-done")
                }
            }
        } else {
            WelcomePage(back: { flow.back() }) {
                ProgressView().frame(maxWidth: .infinity, minHeight: 120)
            } dock: {
                EmptyView()
            }
        }
    }

    // MARK: 1 of 3 · You

    private var nameStep: some View {
        WelcomePage(progress: 0, title: "What should we call you?", back: { flow.back() }) {
            FormField(label: "Your name", help: "Teammates see this name, and your passkey is saved under it.") {
                TextInput(placeholder: "Name", text: Bindable(flow).name)
                    #if os(iOS)
                    .textContentType(.name)
                    #endif
                    .focused($naming)
                    .onSubmit { flow.confirmName() }
                    .accessibilityIdentifier("welcome-name")
            }
            .onAppear { naming = true }
            Button("I already have a herder passkey", action: existing)
                .buttonStyle(.ghost)
                .controlSize(.small)
                .padding(.leading, -Space.p8)
                .accessibilityIdentifier("welcome-use-passkey")
        } dock: {
            WelcomeButton(title: "Continue") { flow.confirmName() }
                .disabled(flow.person.isEmpty)
                .accessibilityIdentifier("welcome-continue")
        }
    }

    // MARK: 2 of 3 · Machine

    private var machineStep: some View {
        WelcomePage(progress: 1, title: "Install herder on a machine",
                    subtitle: "The machine runs your agents: a server, a desktop or a Mac.", back: { flow.back() }) {
            FormField(label: "Where it runs") {
                Picker("Where it runs", selection: Bindable(flow).install) {
                    ForEach(WelcomeFlow.Install.allCases, id: \.self) { Text($0.title).tag($0) }
                }
                .labelsHidden()
                .pickerStyle(.menu)
                .fixedSize()
            }
            FormField(label: "Run this there", help: scan == nil
                      ? "It prints a herder://own link. Copy it, then paste it here."
                      : "It prints a QR code. Keep it on screen, then scan it.") {
                CommandBlock(command: flow.install.command)
            }
            if let problem = flow.problem {
                Callout(.danger, title: "That link didn’t work", message: problem)
                    .accessibilityIdentifier("welcome-problem")
            }
        } dock: {
            if let scan {
                WelcomeButton(title: "Scan the code", symbol: "camera", action: scan)
                    .accessibilityIdentifier("welcome-scan")
                WelcomeButton(title: "Paste a link instead", kind: .ghost, action: paste)
                    .accessibilityIdentifier("welcome-paste")
            } else {
                WelcomeButton(title: "Paste the link", symbol: "doc.on.clipboard", action: paste)
                    .accessibilityIdentifier("welcome-paste")
            }
        }
    }

    // MARK: 3 of 3 · Approve

    private var approveStep: some View {
        WelcomePage(progress: 2, title: "Make \(flow.request?.name ?? "it") yours",
                    subtitle: "Check that the code matches the one on the machine’s screen.",
                    hint: "Uses \(biometry) once.", back: { flow.back() }) {
            if let request = flow.request {
                KeyValueList(keyWidth: 88) {
                    // What the user checks against the machine's screen comes first, and largest.
                    KeyValueRow(key: "Code") {
                        Text(request.spokenCode)
                            .font(.system(.title3, design: .monospaced).weight(.semibold))
                            .foregroundStyle(Theme.text)
                            .textSelection(.enabled)
                            .accessibilityIdentifier("approval-code")
                    }
                    // The rest wraps rather than cut: a name the user checks is read whole.
                    KeyValueRow(key: "Machine") { WelcomeValue(text: request.name) }
                    if !request.about.isEmpty && request.about != request.name {
                        KeyValueRow(key: "Address") { WelcomeValue(text: request.about, mono: true) }
                    }
                    KeyValueRow(key: "Passkey") { WelcomeValue(text: "\(flow.person) (new)") }
                }
                .padding(Theme.cellPadding)
                .surface()
            }
            Text("You’ll own this machine: you can do everything on it, terminals included. Your passkey is saved in \(Self.passkeyHome).")
                .font(Theme.meta)
                .foregroundStyle(Theme.tertiary)
                .fixedSize(horizontal: false, vertical: true)
            if let problem = flow.problem {
                Callout(.danger, title: "The machine wasn’t approved", message: problem)
                    .accessibilityIdentifier("welcome-problem")
            }
        } dock: {
            WelcomeButton(title: "Create passkey and approve", symbol: biometry == "Touch ID" ? "touchid" : "faceid",
                          busy: flow.approving) {
                Task { await approve() }
            }
            .disabled(flow.approving)
            .accessibilityIdentifier("welcome-approve")
        }
    }

    // MARK: Done

    private var doneStep: some View {
        let name = flow.request?.name ?? "Your machine"
        return WelcomePage(progress: 3) {
            VStack(alignment: .leading, spacing: Space.p8) {
                HStack(spacing: Space.p6) {
                    Image(systemName: "checkmark.circle.fill").foregroundStyle(Theme.success)
                    Text("Approved").foregroundStyle(Theme.secondary)
                }
                .font(Theme.meta)
                .accessibilityHidden(true)
                Text("\(name) is yours")
                    .font(Font.welcomeTitle)
                    .foregroundStyle(Theme.text)
                    .accessibilityIdentifier("welcome-done")
                Text("Your passkey “\(flow.person)” is saved in \(Self.passkeyHome).")
                    .font(Theme.body).foregroundStyle(Theme.secondary)
            }
            .fixedSize(horizontal: false, vertical: true)
            .padding(.bottom, Space.p12)
            SectionHeader("Next")
            SettingsGroup {
                next("Add another machine", symbol: "server.rack", .addMachine())
                RowDivider()
                next("Use herder on your \(other)", symbol: other == "Mac" ? "laptopcomputer" : "iphone", .addDevice)
                if let machine = flow.machine {
                    RowDivider()
                    next("Invite a teammate", symbol: "person.2", .invite(machine))
                }
            }
        } dock: {
            WelcomeButton(title: "Start a session") { finish(.newSession) }
                .keyboardShortcut(.defaultAction)
                .accessibilityIdentifier("welcome-start")
        }
    }

    private func next(_ title: String, symbol: String, _ sheet: AppSheet) -> some View {
        SummaryRow(title: title, open: { finish(sheet) }) {
            Image(systemName: symbol).foregroundStyle(Theme.secondary).frame(width: 22)
        } accessory: {
            EmptyView()
        }
    }
}

/// A value on the approval card, on as many lines as it needs, so a long machine or person
/// name shows whole. Trails on the Mac, where the card puts values at the row's end.
private struct WelcomeValue: View {
    let text: String
    var mono = false
    @Environment(\.touchLayout) private var touch

    var body: some View {
        Text(text)
            .font(mono ? Theme.mono : Theme.body)
            .foregroundStyle(Theme.text)
            .multilineTextAlignment(touch ? .leading : .trailing)
            .fixedSize(horizontal: false, vertical: true)
            .textSelection(.enabled)
    }
}

extension Font {
    /// A Welcome step's title: larger than a page's toolbar title, as a setup assistant's, in
    /// the system's title style so it follows Dynamic Type.
    static let welcomeTitle = Font.title2.bold()
}

/// The column Welcome reads in, on wide screens.
private let welcomeColumn: CGFloat = 520

/// A Welcome step's frame: the progress over its title, the scrolling content, and the dock with
/// its one forward button, at the bottom of a phone's screen or on the right on the Mac, where
/// Back sits on the left. On a phone Back is a chevron at the top.
struct WelcomePage<Content: View, Dock: View>: View {
    /// Which of You · Machine · Approve is on; 3 once all are done.
    var progress: Int?
    var title = ""
    var subtitle = ""
    /// One line about the forward button: under it on a phone, beside it on the Mac.
    var hint = ""
    var back: (() -> Void)?
    @ViewBuilder var content: Content
    @ViewBuilder var dock: Dock
    @Environment(\.touchLayout) private var compact

    static var steps: [String] { ["You", "Machine", "Approve"] }

    var body: some View {
        VStack(spacing: 0) {
            if compact {
                // A navigation bar's Back, its height kept on every step so nothing below moves.
                HStack {
                    if let back {
                        Button(action: back) {
                            Label("Back", systemImage: "chevron.left")
                        }
                        .buttonStyle(.borderless)
                        .accessibilityIdentifier("welcome-back")
                    }
                    Spacer()
                }
                .frame(height: Theme.rowHeight)
                .padding(.horizontal, Theme.margin)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: Space.p20) {
                    if let progress { FlowProgress(steps: Self.steps, current: progress).padding(.bottom, Space.p12) }
                    if !title.isEmpty {
                        VStack(alignment: .leading, spacing: Space.p6) {
                            Text(title)
                                .font(Font.welcomeTitle)
                                .foregroundStyle(Theme.text)
                            if !subtitle.isEmpty {
                                Text(subtitle).font(Theme.body).foregroundStyle(Theme.secondary)
                            }
                        }
                        .fixedSize(horizontal: false, vertical: true)
                    }
                    content
                }
                .frame(maxWidth: welcomeColumn, alignment: .leading)
                .padding(.horizontal, Theme.margin)
                .padding(.top, compact ? Space.p12 : Space.p48)
                .padding(.bottom, Space.p24)
                .frame(maxWidth: .infinity)
            }
            if compact {
                VStack(spacing: Space.p8) {
                    dock
                    if !hint.isEmpty {
                        Text(hint).font(Theme.meta).foregroundStyle(Theme.tertiary).multilineTextAlignment(.center)
                    }
                }
                .frame(maxWidth: welcomeColumn)
                .padding(.horizontal, Theme.margin)
                .padding(.top, Space.p8)
                .padding(.bottom, Space.p12)
                .frame(maxWidth: .infinity)
            } else {
                HStack(spacing: Space.p12) {
                    if let back {
                        WelcomeButton(title: "Back", kind: .secondary, action: back)
                            .keyboardShortcut(.cancelAction)
                            .accessibilityIdentifier("welcome-back")
                    }
                    Spacer()
                    if !hint.isEmpty {
                        Text(hint).font(Theme.meta).foregroundStyle(Theme.tertiary)
                    }
                    dock
                }
                .frame(maxWidth: welcomeColumn)
                .padding(.horizontal, Theme.margin)
                .padding(.vertical, Space.p24)
                .frame(maxWidth: .infinity)
                .overlay(alignment: .top) { Theme.stroke.frame(height: 1) }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .layer(.canvas)
    }
}

/// A Welcome button in herder's button style: full width and large on a phone, where it docks
/// at the bottom; its own width on the Mac. While `busy`, a spinner leads its title.
struct WelcomeButton: View {
    let title: String
    var symbol: String?
    var kind = HerderButtonStyle.Kind.primary
    var busy = false
    /// Fills the width it is given; a phone's dock always does.
    var wide = false
    let action: () -> Void
    @Environment(\.touchLayout) private var compact

    var body: some View {
        Button(action: action) {
            HStack(spacing: Space.p6) {
                if busy {
                    ProgressView().controlSize(.small).tint(kind == .primary ? Theme.onAccent : Theme.text)
                } else if let symbol {
                    Image(systemName: symbol).imageScale(.small)
                }
                Text(title)
            }
            .frame(maxWidth: compact || wide ? .infinity : nil)
        }
        .buttonStyle(HerderButtonStyle(kind))
        .controlSize(compact ? .large : .regular)
    }
}
