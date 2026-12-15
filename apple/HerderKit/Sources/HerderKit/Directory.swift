import Foundation
import Herder

/// Everyone across the fleet, one person per person: you with your passkey and devices, then
/// your teammates, each with a role on each machine. The People page draws it.
struct Directory: Equatable {
    /// A machine or hub, a column of the grid.
    struct Column: Equatable, Identifiable {
        let id: HostId
        let name: String
        /// Hubs keep backups and secrets; a member has nothing to do on one.
        var hub = false
    }

    /// A person and their role on each machine they can use; a machine they cannot is missing.
    struct Person: Equatable, Identifiable {
        let id: String
        let name: String
        var roles: [HostId: Role]
    }

    /// One of your devices: a Mac, an iPhone, or a terminal signed in with `herder login`.
    struct Device: Equatable, Identifiable {
        enum Kind: Equatable { case mac, phone, terminal }
        let id: String
        let kind: Kind
        /// The name its app gives it, "Tomas’s MacBook Pro"; nil for one that connected only
        /// before apps named their devices, and for a terminal.
        var name: String?
        /// Where a terminal runs.
        var host: String?
        var lastSeen: Date?
        /// The device showing this.
        var current = false
        /// Its pairing on each machine, to sign it out of every one.
        var paired: [HostId: [String]] = [:]
        /// The device as your hub knows it, which a machine of yours trusts to turn the
        /// machine on for it (`trust_device`); nil for one your hub does not know.
        var card: DeviceCard?
    }

    /// Whether you have a passkey, and where it is kept when that is known.
    enum Passkey: Equatable {
        case none
        case stored(in: String?)
    }

    var columns: [Column]
    var me: Person
    var passkey = Passkey.none
    var devices: [Device] = []
    var teammates: [Person] = []
    /// Each teammate's devices, by their person id.
    var theirDevices: [String: [Device]] = [:]

    var everyone: [Person] { [me] + teammates }

    /// `person`'s devices: yours, or a teammate's.
    func devices(of person: Person) -> [Device] {
        person.id == me.id ? devices : theirDevices[person.id] ?? []
    }

    /// The directory of one machine: its column, and the people who can use it.
    func only(_ hostId: HostId) -> Directory {
        var only = self
        only.columns = columns.filter { $0.id == hostId }
        only.teammates = teammates.filter { $0.roles[hostId] != nil }
        return only
    }

    /// "3 people · 5 machines".
    var status: String {
        let people = everyone.count == 1 ? "1 person" : "\(everyone.count) people"
        let machines = columns.count == 1 ? "1 machine" : "\(columns.count) machines"
        return "\(people) · \(machines)"
    }

    /// The machines that run sessions, where a member has something to do.
    private var hosts: [Column] { columns.filter { !$0.hub } }

    /// A person's role across the fleet, as their row's menu says it.
    enum FleetRole: Equatable {
        case owner, member, custom

        var title: String {
            switch self {
            case .owner: "Owner"
            case .member: "Member"
            case .custom: "Custom"
            }
        }
    }

    /// Owner when they own every machine, member when they are a member of every one that runs
    /// sessions, and custom for anything narrower or mixed.
    func fleetRole(_ person: Person) -> FleetRole {
        if !columns.isEmpty, columns.allSatisfy({ person.roles[$0.id] == .owner }) { return .owner }
        if !hosts.isEmpty, hosts.allSatisfy({ person.roles[$0.id] == .member }),
           !columns.contains(where: { person.roles[$0.id] == .owner }) { return .member }
        return .custom
    }

    /// The line under a person's name: "Owner of every machine", "All machines", "Owner on
    /// draugelis · member elsewhere".
    func scope(_ person: Person) -> String {
        switch fleetRole(person) {
        case .owner: return "Owner of every machine"
        case .member: return "All machines"
        case .custom: break
        }
        let owned = columns.filter { person.roles[$0.id] == .owner }
        let member = hosts.filter { person.roles[$0.id] == .member }
        // A hub named after its machine says so already ("draugelis · Hub").
        let named = owned.filter { hub in !hub.hub || !owned.contains { !$0.hub && hub.name.hasPrefix($0.name) } }
        if owned.isEmpty && member.isEmpty { return "No machines yet" }
        if owned.isEmpty { return "Member on \(Self.list(member.map(\.name)))" }
        let owner = "Owner on \(Self.list(named.map(\.name)))"
        if member.isEmpty { return owner }
        let elsewhere = hosts.filter { person.roles[$0.id] != .owner }
        return member == elsewhere ? "\(owner) · member elsewhere" : "\(owner) · member on \(Self.list(member.map(\.name)))"
    }

    /// "a", "a and b", "a, b and c".
    nonisolated static func list(_ names: [String]) -> String {
        switch names.count {
        case 0: ""
        case 1: names[0]
        default: names.dropLast().joined(separator: ", ") + " and " + (names.last ?? "")
        }
    }
}

extension Directory.Device {
    /// "This Mac", "iPhone", "Terminal on trash-can-01".
    var title: String {
        switch kind {
        case .mac: current ? "This Mac" : name ?? "Mac"
        case .phone: current ? "This iPhone" : name ?? "iPhone"
        case .terminal: host.map { "Terminal on \($0)" } ?? "Terminal"
        }
    }

    /// "On 1 machine", "On 5 machines".
    var reach: String {
        paired.count == 1 ? "On 1 machine" : "On \(paired.count) machines"
    }

    /// "today", "2 hours ago", "Oct 27".
    func seen(now: Date, calendar: Calendar = .current) -> String {
        guard let lastSeen else { return "not yet" }
        if current || now.timeIntervalSince(lastSeen) < 60 { return "today" }
        let hours = Int(now.timeIntervalSince(lastSeen) / 3600)
        if calendar.isDate(lastSeen, inSameDayAs: now) || hours < 12 {
            return hours < 1 ? "just now" : hours == 1 ? "1 hour ago" : "\(hours) hours ago"
        }
        return lastSeen.formatted(.dateTime.month(.abbreviated).day())
    }
}

extension Directory {
    /// The fleet's people from each machine's, one person per person id. Your devices are yours
    /// across the machines, by kind.
    static func merging(_ people: [HostId: [PersonInfo]], columns: [Column], me: PersonId?,
                        thisClient: String, thisName: String? = nil) -> Directory {
        var found: [PersonId: Person] = [:]
        var order: [PersonId] = []
        var keyed = false
        for column in columns {
            for info in people[column.id] ?? [] {
                if found[info.personId] == nil {
                    found[info.personId] = Person(id: info.personId, name: info.name, roles: [:])
                    order.append(info.personId)
                }
                found[info.personId]?.roles[column.id] = info.role
                if info.personId == me, !info.passkeys.isEmpty { keyed = true }
            }
        }
        let mine = me.flatMap { found[$0] } ?? Person(id: me ?? "", name: "You", roles: [:])
        let devices = { (personId: String) in
            columns.flatMap { column in
                (people[column.id] ?? []).filter { $0.personId == personId }.flatMap(\.devices).map { (column.id, $0) }
            }
        }
        let teammates = order.filter { $0 != mine.id }.compactMap { found[$0] }
        let hubs = Set(columns.filter(\.hub).map(\.id))
        // A teammate's device is never the one showing this.
        let theirs = teammates.map { ($0.id, Self.devices(devices($0.id), hubs: hubs, thisClient: "", thisName: nil)) }
        return Directory(columns: columns, me: mine, passkey: keyed ? .stored(in: nil) : .none,
                         devices: Self.devices(devices(mine.id), hubs: hubs, thisClient: thisClient, thisName: thisName),
                         teammates: teammates,
                         theirDevices: Dictionary(theirs) { first, _ in first })
    }

    /// Your devices, one per kind of client and name its app gives it (`clientName`): each
    /// machine pairs a device of its own. This device is the one of its kind named `thisName`,
    /// else its kind's unnamed one, which connected only before apps named their devices. Its
    /// card is its pairing on one of `hubs`.
    private static func devices(_ devices: [(HostId, UserDevice)], hubs: Set<HostId>, thisClient: String,
                                thisName: String?) -> [Device] {
        let kinds: [(String, Device.Kind)] = [("herder-macos", .mac), ("herder-ios", .phone), ("herder-tui", .terminal),
                                              ("herder-cli", .terminal)]
        let this = thisClient.split(separator: "/").first.map(String.init)
        return kinds.flatMap { client, kind in
            let paired = devices.filter { $0.1.client.hasPrefix(client + "/") && !$0.1.hostOnly }
            let named = Dictionary(grouping: paired) { kind == .terminal ? nil : Self.deviceName(of: $0.1.client) }
            let current: String?? = client != this ? .none : named[thisName] != nil ? .some(thisName) : .some(nil)
            return named.keys.sorted { ($0 ?? "") < ($1 ?? "") }.compactMap { name -> Device? in
                let group = named[name] ?? []
                guard let last = group.map(\.1).max(by: { ($0.lastSeen ?? "") < ($1.lastSeen ?? "") }) else { return nil }
                let onHub = group.first { hubs.contains($0.0) && !$0.1.fingerprint.isEmpty }?.1
                return Device(id: name.map { "\(client) (\($0))" } ?? client, kind: kind, name: name,
                              lastSeen: last.lastSeen.flatMap(Timestamp.date), current: current == .some(name),
                              paired: Dictionary(grouping: group, by: \.0).mapValues { $0.map(\.1.deviceId) },
                              card: onHub.map { DeviceCard(fingerprint: $0.fingerprint, client: $0.client) })
            }
        }
    }

    /// The name in `client`, as an app gives it: "Tomas’s MacBook Pro" of
    /// "herder-macos/0.29.0 (Tomas’s MacBook Pro)"; nil without one.
    nonisolated static func deviceName(of client: String) -> String? {
        guard client.hasSuffix(")"), let open = client.firstIndex(of: "(") else { return nil }
        let name = client[client.index(after: open)..<client.index(before: client.endIndex)]
            .trimmingCharacters(in: .whitespaces)
        return name.isEmpty ? nil : name
    }

    /// The client an app connects as: its kind and version, and the name of its device,
    /// `herder-macos/0.29.0 (Tomas’s MacBook Pro)`, so your devices tell apart.
    nonisolated static func clientName(_ client: String, device: String) -> String {
        let device = device.filter { $0 != "(" && $0 != ")" }.trimmingCharacters(in: .whitespaces)
        return device.isEmpty ? client : "\(client) (\(device))"
    }
}

/// The fleet the mockup draws (docs/mockups/identity.html): you, Sam and Kim on three machines
/// and two hubs. The screenshot tests and previews draw it; its ids pick the mockup's avatar
/// fills.
extension Directory {
    static func demo(now: Date) -> Directory {
        let mac = Column(id: "mac", name: "this Mac")
        let trash = Column(id: "trash", name: "trash-can-01")
        let draugelis = Column(id: "draugelis", name: "draugelis")
        let hub = Column(id: "hub-0", name: "herder-hub-0 · Hub", hub: true)
        let draugelisHub = Column(id: "draugelis-hub", name: "draugelis · Hub", hub: true)
        let columns = [mac, trash, draugelis, hub, draugelisHub]
        return Directory(
            columns: columns,
            me: Person(id: "tomas-1", name: "Tomas", roles: Dictionary(uniqueKeysWithValues: columns.map { ($0.id, .owner) })),
            passkey: .stored(in: "iCloud Keychain"),
            devices: [
                Device(id: "mac", kind: .mac, lastSeen: now, current: true,
                       paired: ["mac": ["d1"], "trash": ["d2"], "draugelis": ["d3"]]),
                // Not on draugelis yet, which Hub says needs you.
                Device(id: "phone", kind: .phone, lastSeen: now.addingTimeInterval(-2 * 3600),
                       paired: ["mac": ["d4"], "trash": ["d5"]]),
                Device(id: "terminal", kind: .terminal, host: "trash-can-01", lastSeen: Timestamp.date("2026-10-27T10:00:00Z"),
                       paired: ["trash": ["d6"]]),
            ],
            teammates: [
                Person(id: "sam-13", name: "Sam", roles: ["mac": .member, "trash": .member, "draugelis": .member]),
                Person(id: "kim-6", name: "Kim", roles: ["mac": .member, "trash": .member, "draugelis": .owner,
                                                       "draugelis-hub": .owner]),
            ],
            theirDevices: [
                "kim-6": [
                    Device(id: "herder-ios", kind: .phone, lastSeen: now, paired: ["mac": ["k1"], "trash": ["k2"], "draugelis": ["k3"]]),
                    Device(id: "herder-tui", kind: .terminal, host: "draugelis", lastSeen: now, paired: ["draugelis": ["k4"]]),
                ],
            ])
    }
}
