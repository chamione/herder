import Foundation
import Herder
import Observation
import SwiftUI
#if os(iOS)
import UIKit
#endif
#if os(macOS)
import SystemConfiguration
#endif

/// A link Add a machine takes, scanned, pasted or opened: a request to approve, or the machines
/// another device of yours shares.
enum PairLink: Hashable {
    /// `herder://own` of `herder claim`, or `herder://login` of `herder login`.
    case approve(ApprovalRequest)
    /// `herder://fleet` of Add a Device on another device of yours: its machines, to sign in to
    /// as you.
    case fleet(FleetLink)

    /// Nil for a link of another scheme or kind, or one missing what it needs.
    init?(url: URL) {
        guard url.scheme?.lowercased() == "herder" else { return nil }
        if url.host()?.lowercased() == "fleet" {
            guard let link = try? parseFleetLink(link: url.absoluteString), !link.machines.isEmpty else { return nil }
            self = .fleet(link)
        } else if let request = ApprovalRequest(url: url) {
            self = .approve(request)
        } else {
            return nil
        }
    }

    /// The sheet that takes it: the approval, or signing in to the shared machines.
    var sheet: AppSheet {
        switch self {
        case .approve(let request): .approve(request)
        case .fleet(let link): .join(link)
        }
    }
}

/// The link Add a machine takes in text from a QR code or the clipboard: alone, or somewhere in
/// a copy of the command's output. Nil when there is none.
func pairLink(in text: String) -> PairLink? {
    text.split(whereSeparator: \.isWhitespace)
        .lazy
        .map { $0.trimmingCharacters(in: CharacterSet(charactersIn: "'\"<>()`")) }
        .compactMap { URL(string: $0).flatMap(PairLink.init(url:)) }
        .first
}

/// Signing this device in to the machines another device of yours shares, a row per machine,
/// the hub first. Each machine is reached first, before any Face ID, so one that cannot be
/// reached says why while the rest sign in; when none can, one line says so for all. Then one
/// button signs in to every machine reached, one after the other, each with your passkey: Face
/// ID asks once per machine, as each asks its own challenge. A machine this device has already
/// is shown as added and left alone. Closing Face ID stops, leaving the rest to sign in again.
/// One Try Again tries every machine that needs you again.
@MainActor @Observable
final class FleetJoin {
    enum State: Equatable {
        /// On this device already, by this name.
        case added(String)
        /// Being reached, before signing in.
        case checking
        /// Reached: signing in is next.
        case ready
        /// Reached only through the hub, which this device is not signed in to yet: it is
        /// signed in to through the hub right after the hub.
        case throughHub
        /// Face ID was closed on it; the others went on.
        case cancelled
        /// No address of it answered.
        case unreachable
        case signingIn
        /// Signed in, by this name.
        case signedIn(String)
        /// It knows you by another passkey: which, and where it is kept ("Tomas in 1Password").
        case otherPasskey(String)
        /// It knows nobody by the passkey signed with: its owners, to ask.
        case unknownPerson(owners: [String])
        /// The passkey signed without Face ID, which every machine needs.
        case notVerified
        case failed(String)

        /// Whether signing in is still to do, or to try again.
        var pending: Bool {
            switch self {
            case .added, .signedIn, .signingIn: false
            case .checking, .ready, .throughHub, .cancelled, .unreachable, .otherPasskey, .unknownPerson, .notVerified,
                 .failed: true
            }
        }

        /// Whether it waits on you: a cause shown with its fix.
        var needsYou: Bool {
            switch self {
            case .unreachable, .cancelled, .otherPasskey, .unknownPerson, .notVerified, .failed: true
            case .added, .checking, .ready, .throughHub, .signingIn, .signedIn: false
            }
        }

        /// Whether only someone else can fix it, so trying again now cannot help: a machine
        /// whose owners have yet to add you.
        var waitsOnSomeoneElse: Bool {
            if case .unknownPerson = self { true } else { false }
        }
    }

    struct Row: Identifiable, Equatable {
        let machine: FleetMachine
        var state: State
        /// How each of its routes failed, as client-core says it, while it can't be reached.
        var reason: String? = nil
        /// Whether the hub of the link could not be reached either when it failed.
        var hubDown = false
        var id: String { machine.fingerprint }

        /// Why it can't be reached, from how its routes failed.
        var cause: Cause { FleetJoin.cause(machine, reason: reason, hubDown: hubDown) }

        /// How the route to the address it shows failed, as client-core said it: "timed out";
        /// the whole reason when that route is not named in it.
        var why: String? {
            guard let reason, !reason.isEmpty else { return nil }
            let shown = machine.hosts.first { !$0.hasPrefix(MachineRow.hubRoute) }
            return shown.flatMap { FleetJoin.reason(of: $0, in: reason) } ?? reason
        }

        /// The machine's name on this device once on it, else the one the link gives it, else
        /// its address.
        var name: String {
            switch state {
            case .added(let name), .signedIn(let name): name
            default: FleetJoin.name(machine)
            }
        }
    }

    /// Reaches a machine, without signing in: throws `Unreachable` when no address answers.
    typealias Check = @MainActor (FleetMachine) async throws -> Void
    /// Signs this device in to a machine with your passkey: its name.
    typealias SignIn = @MainActor (FleetMachine) async throws -> String
    /// Signs this device in to several machines at once, with one Face ID: how each went, in
    /// their order, its name or why not.
    typealias SignInAll = @MainActor ([FleetMachine]) async -> [Result<String, Error>]

    /// Who shared the machines, and the passkeys of theirs that sign in.
    let person: FleetPerson
    private(set) var rows: [Row]
    private(set) var running = false
    /// Whether signing in started at least once.
    private(set) var started = false
    private let reach: Check
    private let signer: SignIn
    private let signAll: SignInAll
    /// Whether the link brings a hub this device is not on: the sheet then shows only the
    /// hub, and once on it signs in to every other machine through it, in the background,
    /// with one more Face ID. One that fails shows on the Machines list, not here.
    let hubFirst: Bool
    /// Signing in to the machines behind the hub, in the background, is under way.
    private(set) var addingBehindHub = false
    /// Where the machines left are kept for the Machines list (`UnsignedMachines`).
    var defaults = UserDefaults.standard
    /// This device's WireGuard configs, which a device away from home brings to reach its
    /// machines' home addresses (`OwnVpnFacts`).
    var wireGuard = WireGuardConfigs()

    /// Reads, imports and removes this device's WireGuard configs; does nothing by default.
    struct WireGuardConfigs {
        var tunnels: @MainActor () -> [RemoteOptions.Tunnel] = { [] }
        var importConfig: @MainActor (String, String) throws -> Void = { _, _ in }
        var removeTunnel: @MainActor (String) throws -> Void = { _ in }
    }

    /// `known` names a machine this device has already, by its fingerprint. `here` are the
    /// names this device answers to (`MachineRow.localNames`): a machine of the link by one of
    /// them that this device does not have is this device's old self, from before it was reset,
    /// and is left out. Every other machine starts out being reached (`check()`).
    init(_ link: FleetLink, known: (String) -> String?, here: Set<String> = [], check: @escaping Check,
         signAll: SignInAll? = nil, signIn: @escaping SignIn) {
        person = link.person
        rows = FleetJoin.machines(link.machines, known: known, here: here)
            .map { Row(machine: $0, state: known($0.fingerprint).map(State.added) ?? .checking) }
        reach = check
        signer = signIn
        self.signAll = signAll ?? { machines in
            var results: [Result<String, Error>] = []
            for machine in machines {
                do { results.append(.success(try await signIn(machine))) } catch { results.append(.failure(error)) }
            }
            return results
        }
        hubFirst = rows.contains { row in
            guard row.machine.pass != nil else { return false }
            if case .added = row.state { return false }
            return true
        }
    }

    /// The rows the sheet shows: with a hub to sign in to first, the hub alone; else every
    /// machine.
    var shown: [Row] { hubFirst ? rows.filter { $0.machine.pass != nil } : rows }

    /// Whether the row at `index` shows.
    private func shows(_ index: Int) -> Bool { !hubFirst || rows[index].machine.pass != nil }

    /// The machines of a link to show, a row each, the hub first: one listed again, by its host
    /// id or certificate, or by its name at the same address, is left out, as is this device's
    /// old self.
    ///
    /// A link carries a machine's host id only when a hub relays to it, so a machine set up
    /// again under a new certificate is told apart from its old self by name and address. An
    /// older sharer lists both, in the order it added them: the later one stays.
    nonisolated static func machines(_ machines: [FleetMachine], known: (String) -> String?,
                                     here: Set<String>) -> [FleetMachine] {
        var seen: Set<String> = []
        let unique = machines.filter { machine in
            seen.insert(machine.fingerprint).inserted
                && machine.hostId.map { seen.insert("host:\($0)").inserted } ?? true
        }
        var places: Set<String> = []
        let placed = unique.reversed().filter { machine in
            guard let place = place(machine) else { return true }
            return places.insert(place).inserted
        }.reversed()
        let names = Set(here.map(plainName))
        let kept = placed.filter { machine in
            let oldSelf = known(machine.fingerprint) == nil
                && machine.name.map { names.contains(plainName($0)) } == true
            return !oldSelf
        }
        return kept.filter { $0.pass != nil } + kept.filter { $0.pass == nil }
    }

    /// A machine's name and the address it shows, lowercased: nil without a name.
    private nonisolated static func place(_ machine: FleetMachine) -> String? {
        guard let name = machine.name, !name.isEmpty else { return nil }
        let host = machine.hosts.first { !$0.hasPrefix("hub://") } ?? machine.hosts.first ?? ""
        return "\(plainName(name))@\(host.lowercased())"
    }

    /// `name` lowercased, its letters and digits only, without ".local": "MacBook-Air.local",
    /// "MacBookAir" and "macbook air" are one name, as a Mac's host name and its daemon's
    /// machine name may write it.
    nonisolated static func plainName(_ name: String) -> String {
        var name = name.lowercased()
        if name.hasSuffix(".local") { name = String(name.dropLast(".local".count)) }
        return String(name.unicodeScalars.filter { CharacterSet.alphanumerics.contains($0) }.map(Character.init))
    }

    /// The names this device goes by besides its host name (`MachineRow.localNames`): on a Mac,
    /// its computer name and, for "Tomas’s MacBook Air", "MacBook Air", which a Mac set up
    /// again under another name still shares with its old self. Read from the system's
    /// configuration, with no lookup.
    static let deviceNames: Set<String> = {
        #if os(macOS)
        guard let computer = SCDynamicStoreCopyComputerName(nil, nil) as String? else { return [] }
        var names: Set<String> = [computer]
        for mark in ["’s ", "'s "] {
            if let range = computer.range(of: mark, options: .backwards) {
                names.insert(String(computer[range.upperBound...]))
            }
        }
        if let local = SCDynamicStoreCopyLocalHostName(nil) as String? { names.insert(local) }
        return names
        #else
        return []
        #endif
    }()

    /// Whether this device holds a WireGuard config of the user's own server, as of the last
    /// try: machines are then reached through it, and the line over the list says how it does.
    private(set) var tunnelled = false

    /// Reaches every machine still to reach, all at once.
    func check() async {
        await check(rows.indices.filter { shows($0) && rows[$0].state == .checking })
    }

    private func check(_ indices: [Int]) async {
        tunnelled = wireGuard.tunnels().contains { $0.hub == nil }
        await withTaskGroup(of: Void.self) { group in
            for index in indices {
                group.addTask { await self.check(at: index) }
            }
        }
        // The hub is checked at the same time as the machines behind it.
        noteHub()
    }

    private func check(at index: Int) async {
        rows[index].state = .checking
        do {
            try await reach(rows[index].machine)
            rows[index].state = .ready
        } catch {
            note(error, at: index)
            let state = Self.state(of: error)
            // A machine behind the hub is reached once this device is on the hub, which comes
            // first: it is tried through the hub then, and does not look broken till then.
            rows[index].state = state == .unreachable && waitsForHub(rows[index]) ? .throughHub : state
        }
    }

    /// Whether `row`'s machine is reached through a hub this device is not on yet: one the
    /// link brings, or one client-core said this device is not signed in to.
    private func waitsForHub(_ row: Row) -> Bool {
        guard row.machine.hosts.contains(where: { $0.hasPrefix(MachineRow.hubRoute) }) else { return false }
        return row.cause == .signInToHub
            || rows.contains { $0.machine.pass != nil && $0.state != .unreachable && $0.state.pending }
    }

    /// Signs in to each machine reached, in the link's order, the hub first; then, on the hub,
    /// to each machine reached through it, in the same pass. A machine that fails, or whose
    /// Face ID was closed, says so on its row, and the rest go on.
    func run() async {
        guard !running else { return }
        running = true
        started = true
        defer { running = false }
        for index in rows.indices where shows(index) && rows[index].state == .ready {
            await signIn(at: index)
        }
        if hubFirst {
            startBehindHub()
            return
        }
        await throughHub()
    }

    /// On the hub now, signs in to every other machine through it, in the background, with
    /// one Face ID; keeps those that fail for the Machines list, with why.
    private func startBehindHub() {
        let onHub = rows.contains { row in
            guard row.machine.pass != nil else { return false }
            if case .signedIn = row.state { return true }
            return false
        }
        let others = rows.indices.filter { !shows($0) && rows[$0].state.pending }
        guard onHub, !others.isEmpty, !addingBehindHub else { return }
        addingBehindHub = true
        for index in others { rows[index].state = .signingIn }
        // Not tied to the sheet: closing it does not stop it.
        Task { await addBehindHub(others) }
    }

    /// Signs in to the machines at `indices`, behind the hub, and says how each went.
    func addBehindHub(_ indices: [Int]) async {
        let results = await signAll(indices.map { rows[$0].machine })
        for (index, result) in zip(indices, results) {
            switch result {
            case .success(let name): rows[index].state = .signedIn(name)
            case .failure(let error) where isCancelled(error): rows[index].state = .cancelled
            case .failure(let error):
                note(error, at: index)
                rows[index].state = Self.state(of: error)
            }
        }
        addingBehindHub = false
        keepUnsigned(defaults)
        // Each that failed says why on the Machines list.
        var reasons: [String: String?] = [:]
        for index in indices {
            let row = rows[index]
            reasons[row.machine.fingerprint] = row.state.pending
                ? row.status(device: Self.device, biometry: Biometry.name) : nil
        }
        UnsignedMachines.note(reasons, defaults)
    }

    /// Once this device is on a hub, the machines behind it are reached through it: each is
    /// tried again, and signed in to once it answers. One still not reached says why.
    private func throughHub() async {
        // A link names its hub only by the pass it carries, so any machine signed in to may be it.
        let onHub = rows.contains { !$0.state.pending && $0.state != .signingIn }
        let behind = rows.indices.filter { index in
            rows[index].state == .throughHub
                || rows[index].state == .unreachable
                && rows[index].machine.hosts.contains { $0.hasPrefix(MachineRow.hubRoute) }
        }
        if onHub && !behind.isEmpty {
            await check(behind)
            for index in behind where rows[index].state == .ready {
                await signIn(at: index)
            }
        }
        // No hub to go through after all: it says why it can't be reached.
        for index in behind where rows[index].state == .throughHub {
            rows[index].state = .unreachable
        }
    }

    /// A row's own Sign In, or Try Again: reaches the machine again when it needs to, then
    /// signs in to it once it answers; signing in to a hub then tries the machines behind it.
    func signIn(_ id: Row.ID) async {
        guard !running, let index = rows.firstIndex(where: { $0.id == id }), rows[index].state.pending else { return }
        running = true
        started = true
        defer { running = false }
        if rows[index].state != .ready { await check([index]) }
        guard rows[index].state == .ready else { return }
        await signIn(at: index)
        await throughHub()
    }

    /// The machines Try Again tries: those that need you, but for one only its owners can fix.
    private var retryable: [Int] {
        rows.indices.filter { rows[$0].state.needsYou && !rows[$0].state.waitsOnSomeoneElse }
    }

    /// Whether Try Again has something to try.
    var canRetry: Bool { !running && !retryable.isEmpty }

    /// The button a row has of its own: Try Again for one that needs you and that trying again
    /// may fix, Sign In for one reached and left waiting once signing in started; nil for the
    /// rest, which need nothing or only someone else.
    func action(for row: Row) -> String? {
        if row.state.needsYou && !row.state.waitsOnSomeoneElse { return "Try Again" }
        if row.state == .ready && started { return "Sign In" }
        return nil
    }

    /// Try Again: reaches every machine that needs you again, all at once, then, once signing
    /// in has started, signs in to those that answer.
    func retry() async {
        let again = retryable
        guard !running, !again.isEmpty else { return }
        running = true
        defer { running = false }
        await check(again)
        guard started else { return }
        for index in again where rows[index].state == .ready {
            await signIn(at: index)
        }
        await throughHub()
    }

    /// Whether to offer a WireGuard config: a machine could not be reached.
    var offersWireGuard: Bool { !running && rows.contains { $0.state == .unreachable } }

    /// Imports a WireGuard config as `name`, then tries every machine that needs you again at
    /// once, through it: the task doing so.
    @discardableResult
    func importWireGuard(name: String, config: String) throws -> Task<Void, Never> {
        try wireGuard.importConfig(name, config)
        tunnelled = true
        return Task { await retry() }
    }

    /// Removes the imported WireGuard config `id`.
    func removeWireGuard(_ id: String) throws {
        try wireGuard.removeTunnel(id)
        tunnelled = wireGuard.tunnels().contains { $0.hub == nil }
    }

    /// Signs in to the machine at `index`; how it went shows on its row.
    private func signIn(at index: Int) async {
        rows[index].state = .signingIn
        do {
            rows[index].state = .signedIn(try await signer(rows[index].machine))
        } catch where isCancelled(error) {
            rows[index].state = .cancelled
        } catch {
            note(error, at: index)
            rows[index].state = Self.state(of: error)
        }
    }

    /// Keeps how the routes of the machine at `index` failed, and whether the link's hub,
    /// which its route through the hub needs, could not be reached either.
    private func note(_ error: Error, at index: Int) {
        if case .Unreachable(let detail)? = error as? HerderError {
            rows[index].reason = detail
        } else {
            rows[index].reason = nil
        }
        noteHub()
    }

    /// Notes on each machine that can't be reached whether the link's hub can't be either.
    private func noteHub() {
        let down = rows.contains { $0.machine.pass != nil && $0.state == .unreachable }
        for index in rows.indices {
            rows[index].hubDown = down
            // With the hub out of reach, a machine behind it can't be reached either: it says so.
            if down && rows[index].state == .throughHub { rows[index].state = .unreachable }
        }
    }

    /// Why a machine of a link can't be reached, from how its routes failed, not guessed from
    /// the address it shows.
    enum Cause: Equatable {
        /// It is linked to a hub, the route away from home, and the hub could not reach it:
        /// why, as the hub said.
        case throughHub(String?)
        /// It is linked to a hub, and the hub itself could not be reached.
        case hubDown
        /// It is linked to a hub this device is not signed in to yet.
        case signInToHub
        /// Its only addresses are Tailscale's.
        case tailscale
        /// It is on a home network this device is not on.
        case network
        case anywhere
    }

    /// Why `machine` can't be reached: `reason` is client-core's, each route's address with
    /// how it failed ("10.0.4.2:7447: timed out; hub://h1: …"); `hubDown` whether the link's hub
    /// could not be reached either.
    nonisolated static func cause(_ machine: FleetMachine, reason: String?, hubDown: Bool) -> Cause {
        if let hub = machine.hosts.first(where: { $0.hasPrefix(MachineRow.hubRoute) }) {
            let why = reason.flatMap { Self.reason(of: hub, in: $0) }
            if hubDown { return .hubDown }
            if why?.contains("not signed in to the hub") == true { return .signInToHub }
            return .throughHub(why)
        }
        let scopes = machine.hosts.map(AddressScope.init)
        if !scopes.isEmpty && scopes.allSatisfy({ $0 == .vpn }) { return .tailscale }
        return scopes.contains(.network) ? .network : .anywhere
    }

    /// How the route to `address` failed, in client-core's `reason`, where each route's
    /// failure follows its address and the next one follows "; ".
    nonisolated static func reason(of address: String, in reason: String) -> String? {
        guard let start = reason.range(of: "\(address): ") else { return nil }
        var rest = reason[start.upperBound...]
        // The next route starts with an address: a host, an IP or a scheme's.
        if let next = rest.range(of: #"; (\[[0-9a-fA-F:]+\]|[A-Za-z0-9.+-]+://|[A-Za-z0-9.-]+:[0-9]+)"#,
                                 options: .regularExpression) {
            rest = rest[..<next.lowerBound]
        }
        let why = rest.trimmingCharacters(in: .whitespaces)
        return why.isEmpty ? nil : why
    }

    nonisolated static func state(of error: Error) -> State {
        switch error as? HerderError {
        case .Unreachable?: return .unreachable
        case .SignInRefused(let refusal, _)?:
            switch refusal {
            case .otherPasskey(let passkeys): return .otherPasskey(passkeyPlaces(passkeys))
            case .unknownPerson(let owners): return .unknownPerson(owners: owners)
            case .userNotVerified: return .notVerified
            }
        default: return .failed(describe(error))
        }
    }

    /// "Tomas in 1Password": the passkeys a machine knows you by, by where they are kept when
    /// this app knows the place, else by their labels.
    nonisolated static func passkeyPlaces(_ passkeys: [RefusedPasskey]) -> String {
        let kept = passkeys.compactMap { passkey in
            passkey.aaguid.flatMap { passkeyStore(aaguid: $0) }.map { "\(passkey.label) in \($0)" }
        }
        let places = unique(kept.isEmpty ? passkeys.map(\.label) : kept)
        return places.isEmpty ? "another passkey" : places.joined(separator: " or ")
    }

    private nonisolated static func unique(_ items: [String]) -> [String] {
        items.reduce(into: []) { if !$0.contains($1) { $0.append($1) } }
    }

    /// The machines this device does not have yet, as the link listed them.
    var toJoin: Int { shown.filter { if case .added = $0.state { false } else { true } }.count }
    var signedIn: Int { shown.filter { if case .signedIn = $0.state { true } else { false } }.count }
    var pending: Int { shown.filter(\.state.pending).count }
    var ready: Int { shown.filter { $0.state == .ready }.count }
    /// The machines the one button signs in to: those reached, and those reached through the
    /// hub once on it.
    var toSign: Int { shown.filter { $0.state == .ready || $0.state == .throughHub }.count }

    /// How many Touch ID prompts the one button brings: with a hub, one for the hub and one
    /// for the batch of the machines behind it, when any is left; else one per machine, as
    /// each daemon asks its own challenge, bound to its own connection.
    var prompts: Int {
        guard hubFirst else { return toSign }
        let behind = rows.indices.contains { !shows($0) && rows[$0].state.pending }
        return behind ? 2 : 1
    }

    /// The one button: what it does and how many prompts it brings, "Sign in to your hub
    /// (Touch ID twice: your hub, then 3 machines through it)", "Sign in to 2 machines (Touch
    /// ID once per machine: 2)".
    func signInTitle(biometry: String) -> String {
        if hubFirst {
            let behind = rows.indices.filter { !shows($0) && rows[$0].state.pending }.count
            guard behind > 0 else { return "Sign in to your hub (\(biometry) once)" }
            let them = behind == 1 ? "1 machine" : "\(behind) machines"
            return "Sign in to your hub (\(biometry) twice: your hub, then \(them) through it)"
        }
        if toSign == 1 { return "Sign in to 1 machine (\(biometry) once)" }
        return "Sign in to \(toSign) machines (\(biometry) once per machine: \(toSign))"
    }
    /// The machines that need you, by name.
    var left: [String] { shown.filter(\.state.needsYou).map(\.name) }

    /// Whether no machine answered: every one this device does not have yet was tried, and
    /// could not be reached. One line then says why for all of them (`unreachable(device:)`).
    var noneAnswered: Bool {
        let tried = shown.filter { if case .added = $0.state { false } else { true } }
        return !tried.isEmpty && tried.allSatisfy { $0.state == .unreachable }
    }

    /// The one line over the list, with its tone: how the imported WireGuard does while this
    /// device has one, as every machine is reached through it, else why no machine answered
    /// when none did. Nil when there is nothing to say for all of them.
    func topLine(device: String) -> (tone: Tone, text: String)? {
        if tunnelled {
            let answered = shown.contains { row in
                switch row.state {
                case .ready, .signingIn, .signedIn: true
                default: false
                }
            }
            if shown.contains(where: { $0.state == .checking }) && !answered {
                return (.info, "Connecting through WireGuard…")
            }
            return noneAnswered
                ? (.warning, "WireGuard is on but your router didn’t answer: check the VPN on your router.")
                : nil
        }
        return unreachable(device: device).map { (.warning, $0) }
    }

    /// The one line over the list when no machine answered and no WireGuard is imported, else
    /// nil.
    func unreachable(device: String) -> String? {
        guard noneAnswered, !tunnelled else { return nil }
        let what = hubFirst ? "your hub" : shown.contains { $0.machine.pass != nil } ? "your hub or machines"
            : shown.count == 1 ? "your machine" : "your machines"
        let they = shown.count == 1 ? "it’s" : "they’re"
        // Tailscale only where it is the only way to every one of them.
        let tried = shown.filter { $0.state == .unreachable }
        if tried.allSatisfy({ $0.cause == .tailscale }) {
            return "This \(device) can’t reach \(what). Turn on Tailscale."
        }
        return "This \(device) can’t reach \(what). Join the Wi-Fi \(they) on, or import your router’s WireGuard config."
    }

    /// Where the sheet stands, for `FlowProgress`: Sign in (1) while signing in is to do, past
    /// Done (3) once nothing is left.
    var step: Int { pending == 0 ? 3 : 1 }

    /// "Sign in to your 5 machines", then how it went.
    func title(device: String) -> String {
        if hubFirst {
            return signedIn > 0 ? "This \(device) is on your hub" : "Sign in to your hub"
        }
        if toJoin == 0 { return "Your machines are on this \(device) already" }
        if started && !running && pending == 0 {
            return rows.count == 1 ? "This \(device) is on your machine" : "This \(device) is on all \(rows.count) machines"
        }
        if started && !running && ready == 0 { return "Signed in to \(signedIn) of \(toJoin)" }
        return toJoin == 1 ? "Sign in to your machine" : "Sign in to your \(toJoin) machines"
    }

    /// The line under the title: who shared these, or what is left.
    var subtitle: String {
        if hubFirst {
            if signedIn == 0 {
                return "Your other machines are added through your hub once you’re on it."
            }
            return addingBehindHub
                ? "Adding your other machines through your hub…"
                : "Your other machines were added through your hub. Any that couldn’t be are on your Machines list, with why."
        }
        guard started, !running, ready == 0 else {
            return "Another device of yours shared these. Each one lets you in with your passkey."
        }
        let needs = left.count
        // Done: the title and every row say so already.
        if needs == 0 { return "" }
        return "\(needs == 1 ? "One needs" : "\(needs.spelled) need") you. Fix \(needs == 1 ? "it" : "them") here, or later from your Machines list."
    }

    /// The footer's one line: what Face ID asks, or what is left to do.
    func hint(biometry: String) -> String {
        if shown.contains(where: { $0.state == .checking }) { return "Reaching each machine first…" }
        if running { return "Signed in to \(signedIn) of \(toJoin)…" }
        // A machine that can't be reached says so in its own row.
        if ready > 0 { return ready > 1 ? "\(biometry) asks once for each machine it can reach." : "" }
        if started && !left.isEmpty { return "Left to do: \(Self.list(left)). Each stays on your Machines list to sign in to." }
        return ""
    }

    /// "a", "a and b", "a, b and c".
    nonisolated static func list(_ names: [String]) -> String {
        guard names.count > 1 else { return names.first ?? "" }
        return names.dropLast().joined(separator: ", ") + " and " + (names.last ?? "")
    }
}

private extension Int {
    /// "Two" for 2, up to nine; digits beyond.
    var spelled: String {
        let words = ["Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine"]
        return words.indices.contains(self) ? words[self] : "\(self)"
    }
}

extension FleetJoin.Row {
    /// What happened, in plain words: the cause, for one that needs you. `device` is "iPhone",
    /// `biometry` "Face ID". `briefly` leaves out why it can't be reached, said once for every
    /// machine when none answered.
    func status(device: String, biometry: String, briefly: Bool = false) -> String {
        switch state {
        case .added: "Already on this \(device)"
        case .checking: "Checking…"
        case .ready: "Waiting for you to sign in"
        case .throughHub: "Connects through your hub once you’re signed in to it"
        case .cancelled: "\(biometry) was closed"
        case .signingIn: "Signing in…"
        case .signedIn: "Signed in"
        case .unreachable where briefly: "Can’t reach it"
        case .unreachable:
            switch cause {
            case .throughHub(let why): "Can’t reach it through your hub: \(why ?? "the hub couldn’t reach it")"
            case .hubDown: "Can’t reach it through your hub: the hub itself can’t be reached"
            case .signInToHub: "Can’t reach it through your hub: this \(device) isn’t signed in to your hub yet"
            // Said as its route failed, never guessed from the address.
            case .tailscale, .network, .anywhere: "Can’t reach it: \(why ?? "no address of it answered")"
            }
        case .otherPasskey(let places): "Knows you by another passkey: \(places)"
        case .unknownPerson(let owners): owners.first.map { "Ask \($0) to add you" } ?? "Ask its owner to add you"
        case .notVerified: "\(biometry) was skipped, try again"
        case .failed(let why): "Couldn’t sign in: \(why)"
        }
    }

    /// What to do about it, where the button alone does not say; nothing `briefly`, as for
    /// `status`.
    func fix(biometry: String, briefly: Bool = false) -> String {
        switch state {
        case .unreachable where briefly: ""
        case .unreachable:
            switch cause {
            case .throughHub: "Check that it’s on and linked to your hub, then try again."
            case .hubDown: "Reach your hub first: join its Wi-Fi or import your router’s WireGuard config, then try again."
            case .signInToHub: "Sign in to your hub first, then try again."
            case .tailscale: "Its only addresses are Tailscale’s: check Tailscale is on, then try again."
            case .network: "Join the Wi-Fi it’s on, or import your router’s WireGuard config, then try again."
            case .anywhere: "Join the network it is on, then try again."
            }
        case .otherPasskey:
            "Try again and pick that passkey."
        case .unknownPerson(let owners):
            // The status names the first owner; the fix adds only what it doesn't say.
            owners.isEmpty
                ? "If it is yours, run `herder claim` on it."
                : owners.count == 1 ? "" : "Its other owners: \(ListFormatter.localizedString(byJoining: Array(owners.dropFirst())))."
        case .notVerified:
            "Your password manager signed without \(biometry), and machines need it. Try again and confirm with \(biometry)."
        case .added, .checking, .ready, .throughHub, .cancelled, .signingIn, .signedIn, .failed: ""
        }
    }
}

/// The password manager a passkey lives in, by the AAGUID of the authenticator that made it;
/// nil for one this app does not know.
func passkeyStore(aaguid: String) -> String? {
    switch aaguid.lowercased() {
    case "fbfc3007-154e-4ecc-8c0b-6e020557d7bd", "dd4ec289-e01d-41c9-bb89-70fa845d4bf2": "Apple Passwords"
    case "bada5566-a7aa-401f-bd96-45619a55120d": "1Password"
    case "ea9b8d66-4d01-1d21-3ce4-b6b48cb575d4": "Google Password Manager"
    case "d548826e-79b4-db40-a3d8-11116f7e8349": "Bitwarden"
    case "531126d6-e717-415c-9320-3d9aa6981239": "Dashlane"
    default: nil
    }
}

extension Fleet {
    /// Reaches `machine` of a shared fleet without signing in: throws `Unreachable` when no
    /// address answers. The connection opened to check closes at once.
    func reach(_ machine: FleetMachine) async throws {
        _ = try await client.signInShared(machine: machine, passkeys: [])
    }

    /// Signs this device in to `machine` of a shared fleet with one of `person`'s passkeys: its
    /// name. The hub's sign-in pass, and the routes through the hub, go with it.
    func join(_ machine: FleetMachine, as person: FleetPerson, with authenticator: Authenticator) async throws -> String {
        let pending = try await client.signInShared(machine: machine, passkeys: person.passkeys)
        let assertion = try await authenticator.sign(pending.challenge())
        let hostId = try await pending.finish(signIn: .passkey(assertion: assertion)).hostId
        return client.machines().first { $0.hostId == hostId }?.name ?? FleetJoin.name(machine)
    }

    /// Signs this device in to each of `machines`, reached through the hub it is on, with one
    /// Face ID: each asks its challenge, bound to its own connection, and one assertion signs
    /// them all, as a batch, which each machine takes for its own. How each went, in order.
    func joinAll(_ machines: [FleetMachine], as person: FleetPerson,
                 with authenticator: Authenticator) async -> [Result<String, Error>] {
        var results: [Result<String, Error>] = []
        var pendings: [(index: Int, pending: PendingSignIn)] = []
        for machine in machines {
            do {
                let pending = try await client.signInShared(machine: machine, passkeys: person.passkeys)
                pendings.append((results.count, pending))
                results.append(.failure(HerderError.Local(detail: "not signed in")))
            } catch {
                results.append(.failure(error))
            }
        }
        guard var batch = pendings.first?.pending.challenge() else { return results }
        do {
            var bytes = Data()
            for (_, pending) in pendings {
                guard let challenge = Data(base64URL: pending.challenge().challenge) else {
                    throw HerderError.Local(detail: "the machine sent a challenge that is not base64url")
                }
                bytes += challenge
            }
            batch.challenge = bytes.base64URLEncodedString()
            batch.expiresAt = pendings.map { $0.pending.challenge().expiresAt }.min() ?? batch.expiresAt
            let assertion = try await authenticator.sign(batch)
            for (index, pending) in pendings {
                do {
                    let hostId = try await pending.finish(signIn: .passkey(assertion: assertion)).hostId
                    results[index] = .success(client.machines().first { $0.hostId == hostId }?.name
                                              ?? FleetJoin.name(machines[index]))
                } catch {
                    results[index] = .failure(error)
                }
            }
        } catch {
            for (index, _) in pendings { results[index] = .failure(error) }
        }
        return results
    }

    /// Whether this device may share its machines: one of them knows it as a person.
    var canShare: Bool { client.machines().contains { $0.personId != nil } }

    /// The link that adds another device of yours to every machine this one has, naming you
    /// and your passkeys, as your connected machines list them.
    func shareLink() async throws -> String {
        let link = try await client.share()
        return fleetLinkToString(link: link)
    }
}

extension FleetJoin {
    /// Signing `fleet` in to the machines of `link`, as its person.
    convenience init(fleet: Fleet, link: FleetLink, authenticator: Authenticator = passkeyAuthenticator()) {
        self.init(link, known: { fleet.machine(fingerprint: $0)?.name },
                  here: MachineRow.localNames.union(FleetJoin.deviceNames),
                  check: { try await fleet.reach($0) },
                  signAll: { await fleet.joinAll($0, as: link.person, with: authenticator) },
                  signIn: { try await fleet.join($0, as: link.person, with: authenticator) })
        wireGuard = WireGuardConfigs(tunnels: { fleet.wireGuardTunnels() },
                                     importConfig: { try fleet.importWireGuard(name: $0, config: $1) },
                                     removeTunnel: { try fleet.removeWireGuard($0) })
    }

    /// "10.0.4.17": where a machine is, its first address but a route through a hub.
    nonisolated static func address(_ machine: FleetMachine) -> String {
        ApprovalRequest.address(shown(machine))
    }

    /// The address of `machine` the sheet shows, as the link gives it: "10.0.4.17:7447".
    private nonisolated static func shown(_ machine: FleetMachine) -> String {
        machine.hosts.first { !$0.hasPrefix(MachineRow.hubRoute) } ?? machine.hosts.first ?? ""
    }

    /// "devbox": the name the sharing device gives a machine, else its address.
    nonisolated static func name(_ machine: FleetMachine) -> String {
        machine.name.flatMap { $0.isEmpty ? nil : $0 } ?? address(machine)
    }

    /// "iPhone": what this device is, as the sheet names it.
    @MainActor static var device: String {
        #if os(macOS)
        "Mac"
        #else
        UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone"
        #endif
    }
}

/// Add › A device of yours: waits for the new device. It says what to do there, shows a
/// request from a new Mac or iPhone nearby right here, in place of the card that pops up on its
/// own (`NearbyApproval`, which it hears every device again for), and under it, as the
/// fallback, the `herder://fleet` link of every machine this device has as a QR code to scan
/// or a link to copy. The link is read from your connected machines as the sheet opens.
// screen: add-device
struct AddDeviceSheet: View {
    let fleet: Fleet
    @State private var link: Result<FleetLink, Error>?
    @Environment(\.nearbyApproval) private var nearby

    static let title = "Waiting for your new device…"
    static let subtitle = "On the new device, open herder and choose Set up from my other device."

    var body: some View {
        SheetScaffold(title: Self.title, subtitle: Self.subtitle, height: 760, hint: "") {
            if let nearby { NearbyRequestCard(approval: nearby) }
            switch link {
            case .success(let link)?: AddDeviceContent(link: link)
            case .failure(let error)?: Callout(.danger, title: "Couldn’t make the code", message: describe(error))
            case nil: ProgressView().frame(maxWidth: .infinity, minHeight: 120)
            }
        } footer: {
            AddDeviceButtons(link: shared)
        }
        .task {
            do { link = .success(try await fleet.client.share()) } catch { link = .failure(error) }
        }
        .onAppear { nearby?.forgive() }
        .onDisappear { nearby?.resume() }
    }

    private var shared: FleetLink? {
        if case .success(let link)? = link { link } else { nil }
    }
}

/// The fallback under the nearby request: the link as a QR code, and what it holds.
struct AddDeviceContent: View {
    let link: FleetLink

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Or scan this code")
            if let code = QRCode.image(fleetLinkToString(link: link)) {
                Image(decorative: code, scale: 1)
                    .interpolation(.none)
                    .resizable()
                    .frame(width: 180, height: 180)
                    .padding(Space.p12)
                    .background(.white, in: .rect(cornerRadius: Radius.lg))
                    .frame(maxWidth: .infinity)
                    .accessibilityLabel("QR code of the link")
            }
            Text(Self.note(machines: link.machines.count))
                .font(Theme.meta).foregroundStyle(Theme.tertiary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    /// What to do with the code, and what it holds.
    static func note(machines: Int) -> String {
        let yours = machines == 1 ? "your machine’s name and address" : "the names and addresses of your \(machines) machines"
        return "Scan it with the new device’s camera, or copy the link and paste it in herder there. "
            + "It holds \(yours), not keys: each machine still asks the new device for your passkey."
    }
}

/// A new device nearby, on Add › A device of yours and in the card that pops up on its own:
/// while none asks, that this one is looking; once one is found, that it connects; then its
/// request, the code both screens show, and Not now or Approve; then that the link went, that
/// the device went away before it finished, or why it could not look, with Try Again. It names
/// the other device as it names itself, never assuming its kind.
// screen: nearby-request
struct NearbyRequestCard: View {
    let approval: NearbyApproval
    var biometry = Biometry.name
    /// "Mac": this device, as the card names it.
    var device = FleetJoin.device

    var body: some View {
        switch approval.state {
        case .asking(let request), .approving(let request):
            card(request)
        case .listening:
            status("Looking for new devices nearby…", hint: "Keep the new device close to this \(device).")
                .accessibilityIdentifier("nearby-listening")
        case .connecting(let name):
            status("Found \(name), connecting…", hint: "Its request shows here in a moment.")
                .accessibilityIdentifier("nearby-connecting")
        case .sent(let name):
            Callout(.success, title: "Sent to \(name)", message: "Finish on \(name): it signs in to each machine with your passkey.")
        case .dropped(let name):
            Callout(.warning, title: "Lost \(name)",
                    message: "It went away before it finished. On \(name), choose Set up from my other device again.")
                .accessibilityIdentifier("nearby-dropped")
        case .failed(let why):
            Callout(tone: .danger, title: "Couldn’t look for devices nearby", message: why) {
                Button("Try Again") { approval.retry() }
                    .accessibilityIdentifier("nearby-retry")
            }
        case .off:
            EmptyView()
        }
    }

    /// A spinner, what this device is doing, and a hint under it.
    private func status(_ line: String, hint: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
            ProgressView().controlSize(.small)
            VStack(alignment: .leading, spacing: Space.p2) {
                Text(line).font(Theme.body).foregroundStyle(Theme.secondary)
                Text(hint).font(Theme.meta).foregroundStyle(Theme.tertiary)
            }
            .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func card(_ request: NearbyRequest) -> some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            Text("\(request.name) wants to join your machines")
                .font(Theme.label).foregroundStyle(Theme.text)
                .fixedSize(horizontal: false, vertical: true)
            KeyValueList(keyWidth: 88) {
                KeyValueRow(key: "Code") {
                    Text(request.code)
                        .font(.system(.title3, design: .monospaced).weight(.semibold))
                        .foregroundStyle(Theme.text)
                        .accessibilityIdentifier("nearby-code")
                }
            }
            Text("Approve only if \(request.name) shows the same code.")
                .font(Theme.meta).foregroundStyle(Theme.tertiary)
                .fixedSize(horizontal: false, vertical: true)
            if let problem = approval.problem {
                Text(problem).font(Theme.meta).foregroundStyle(Theme.failure)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: Space.p8) {
                Spacer()
                ActionButton(title: "Not now", style: .secondary) { approval.notNow() }
                    .accessibilityIdentifier("nearby-not-now")
                ActionButton(title: "Approve with \(biometry)", style: .primary) { await approval.approve() }
                    .accessibilityIdentifier("nearby-approve")
            }
        }
        .padding(Theme.cellPadding)
        .surface()
        .accessibilityElement(children: .contain)
    }
}

/// The card that pops up on its own while herder is in the foreground and a new device nearby
/// asks: `NearbyRequestCard`, then Done once the link went or the device went away. A bottom sheet on iPhone, a sheet
/// over the window on the Mac. Closing it is Not now.
// screen: nearby-popup
struct NearbyPopup: View {
    let approval: NearbyApproval
    var biometry = Biometry.name
    var device = FleetJoin.device

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            NearbyRequestCard(approval: approval, biometry: biometry, device: device)
            if approval.state.closes {
                HStack {
                    Spacer()
                    ActionButton(title: "Done", style: .primary) { approval.resume() }
                        .frame(maxWidth: 120)
                        .keyboardShortcut(.defaultAction)
                }
            }
        }
        .padding(Theme.margin)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .layer(.sheet)
    }
}

extension EnvironmentValues {
    /// Listening for a new device nearby while herder is in the foreground; nil while there is
    /// nothing to share.
    @Entry var nearbyApproval: NearbyApproval?
}

/// Copy Link, then Done.
struct AddDeviceButtons: View {
    let link: FleetLink?
    @State private var copied = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        Spacer()
        if let link {
            ActionButton(title: copied ? "Copied" : "Copy Link", style: .secondary) {
                Clipboard.string = fleetLinkToString(link: link)
                copied = true
            }
            .frame(maxWidth: 140)
            .task(id: copied) {
                guard copied else { return }
                try? await Task.sleep(for: .seconds(1.5))
                copied = false
            }
        }
        ActionButton(title: "Done", style: .primary) { dismiss() }
            .frame(maxWidth: 120)
            .keyboardShortcut(.defaultAction)
    }
}

/// Signing in to the machines of a `herder://fleet` link, with your passkey.
// screen: join-fleet
struct JoinFleetSheet: View {
    @State private var join: FleetJoin

    init(fleet: Fleet, link: FleetLink) {
        _join = State(initialValue: FleetJoin(fleet: fleet, link: link))
    }

    var body: some View {
        JoinFleetView(join: join)
            .task { await join.check() }
            // What is left shows on the Machines list, with Sign In, once the sheet closes.
            .onDisappear { join.keepUnsigned() }
    }
}

/// Signing in to a shared fleet: where it stands (Scan · Sign in · Done), who it signs in as,
/// each machine with how it went and its fix, and the one button that signs in.
struct JoinFleetView: View {
    let join: FleetJoin
    var biometry = Biometry.name
    var device = FleetJoin.device

    var body: some View {
        SheetScaffold(title: join.title(device: device), subtitle: join.subtitle, height: 760,
                      hint: join.hint(biometry: biometry)) {
            JoinFleetContent(join: join, device: device, biometry: biometry)
        } footer: {
            JoinFleetButtons(join: join, biometry: biometry)
        }
    }
}

/// The sheet's body: progress, who it signs in as, the machines. Welcome draws it without the
/// progress, as signing in there follows no scan.
struct JoinFleetContent: View {
    let join: FleetJoin
    let device: String
    let biometry: String
    var showsProgress = true

    var body: some View {
        if showsProgress {
            FlowProgress(steps: ["Scan", "Sign in", "Done"], current: join.step)
        }
        if let line = join.topLine(device: device) {
            Callout(line.tone, title: line.text)
                .accessibilityIdentifier("join-unreachable")
        }
        if join.toJoin > 0 {
            Text("Signs in as \(join.person.name), with the passkey your other device uses.")
                .font(Theme.body).foregroundStyle(Theme.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        SettingsGroup {
            ForEach(Array(join.shown.enumerated()), id: \.element.id) { index, row in
                if index > 0 { RowDivider() }
                JoinRow(row: row, device: device, biometry: biometry, briefly: join.noneAnswered,
                        action: join.action(for: row), busy: join.running) {
                    Task { await join.signIn(row.id) }
                }
            }
        }
        if join.canRetry {
            Button("Try Again") { Task { await join.retry() } }
                .buttonStyle(.secondary)
                .controlSize(.small)
                .accessibilityIdentifier("join-retry")
        }
        if join.offersWireGuard {
            JoinWireGuard(join: join)
        }
    }
}

/// Away from home, the router's WireGuard config brought here: the import of Remote access
/// (`OwnVpnFacts`), which tries every machine again through it once imported.
private struct JoinWireGuard: View {
    let join: FleetJoin
    @State private var importing = false
    @State private var tunnels: [RemoteOptions.Tunnel] = []

    var body: some View {
        var options = RemoteOptions()
        options.tunnels = tunnels
        let join = join
        return SettingsGroup {
            VStack(alignment: .leading, spacing: Space.p8) {
                Text("Away from home? Scan the WireGuard QR code your router shows for this device, and herder reaches your machines through it.")
                    .font(Theme.meta).foregroundStyle(Theme.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                OwnVpnFacts(access: FleetReach(machines: [], options: options),
                            actions: RemoteActions(
                                importConfig: { name, config in
                                    try join.importWireGuard(name: name, config: config)
                                    tunnels = join.wireGuard.tunnels()
                                },
                                removeTunnel: { id in
                                    try join.removeWireGuard(id)
                                    tunnels = join.wireGuard.tunnels()
                                }),
                            importing: $importing, scanFirst: true)
            }
            .padding(Theme.cellPadding)
        }
        .accessibilityIdentifier("join-wireguard")
        .task { tunnels = join.wireGuard.tunnels() }
    }
}

/// Sign In with Face ID while machines are reached and waiting; Finish Later while some need
/// you, which leaves them on the Machines list with Sign In; Done once nothing is left.
struct JoinFleetButtons: View {
    let join: FleetJoin
    let biometry: String
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        Spacer()
        if join.toSign > 0 || join.running || !join.started && join.pending > 0 {
            if join.started && !join.running {
                close("Finish Later", style: .secondary).frame(maxWidth: 140)
            }
            ActionButton(title: join.signInTitle(biometry: biometry), style: .primary) { await join.run() }
                .frame(maxWidth: 300)
                .disabled(join.running || join.ready == 0)
                .keyboardShortcut(.defaultAction)
                .accessibilityIdentifier("join-fleet")
        } else if join.pending > 0 {
            close("Finish Later", style: .primary).frame(maxWidth: 160).keyboardShortcut(.defaultAction)
        } else {
            close("Done", style: .primary).frame(maxWidth: 120).keyboardShortcut(.defaultAction)
        }
    }

    private func close(_ title: String, style: ActionButton.Style) -> some View {
        ActionButton(title: title, style: style) { dismiss() }
    }
}

/// A machine of a shared fleet: its name, how it went, and for one that needs you, the fix.
/// Its address is secondary, beside it.
private struct JoinRow: View {
    let row: FleetJoin.Row
    let device: String
    let biometry: String
    /// Whether to leave out why it can't be reached, said once over the list.
    let briefly: Bool
    /// Its own button's title, Sign In or Try Again; nil for none.
    let action: String?
    /// Whether signing in is under way, which the button waits for.
    let busy: Bool
    let act: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: Space.p12) {
            JoinMark(state: mark)
            VStack(alignment: .leading, spacing: Space.p2) {
                Text(row.name).font(Theme.label).foregroundStyle(Theme.text).lineLimit(1)
                Text(joinRowLine(row.status(device: device, biometry: biometry, briefly: briefly),
                                 address: row.name == address ? "" : address))
                    .font(Theme.meta)
                    .foregroundStyle(Theme.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                let fix = row.fix(biometry: biometry, briefly: briefly)
                if !fix.isEmpty {
                    Text(LocalizedStringKey(fix)).font(Theme.meta).foregroundStyle(Theme.tertiary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: 0)
            if let action {
                Button(action, action: act)
                    .buttonStyle(.secondary)
                    .controlSize(.small)
                    .fixedSize()
                    .disabled(busy)
                    .accessibilityIdentifier("join-row-action-\(row.id)")
            }
        }
        .padding(.horizontal, Theme.cellPadding)
        .padding(.vertical, Space.p12)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("join-\(row.id)")
    }

    private var address: String { FleetJoin.address(row.machine) }

    private var mark: JoinMark.Kind {
        switch row.state {
        case .added, .signedIn: .done
        case .checking, .signingIn: .working
        case .ready: .ready
        case .throughHub: .waiting
        case .cancelled: .needsYou
        case .unreachable, .otherPasskey, .unknownPerson, .notVerified: .needsYou
        case .failed: .failed
        }
    }
}

/// A join row's second line: how it went, then the machine's address when its name is not
/// already the address: "Signed in · 192.168.1.20".
func joinRowLine(_ status: String, address: String) -> String {
    address.isEmpty ? status : "\(status) · \(address)"
}

/// How joining a machine went, as one mark shared by joining from an invite and from another
/// device's code: ✓ green once on it, a spinner while working, a hollow circle while it waits,
/// a filled one once reached, an amber ⚠ when it needs you, ✕ red for an unexplained failure.
struct JoinMark: View {
    enum Kind { case done, waiting, working, ready, needsYou, failed }
    let state: Kind

    var body: some View {
        Group {
            switch state {
            case .working: ProgressView().controlSize(.small)
            case .done: Image(systemName: "checkmark.circle.fill").foregroundStyle(Theme.success)
            case .waiting: Image(systemName: "circle.dashed").foregroundStyle(Theme.tertiary)
            case .ready: Image(systemName: "circle.fill").foregroundStyle(Theme.success).imageScale(.small)
            case .needsYou: Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.attention)
            case .failed: Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.failure)
            }
        }
        .font(.body)
        .frame(width: 20, height: 20)
        .accessibilityHidden(true)
    }
}
