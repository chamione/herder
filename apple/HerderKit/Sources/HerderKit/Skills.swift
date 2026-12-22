import Foundation
import Herder

/// The skill library as the machines have it: each machine's, and every skill with the
/// machines that have it and whether each has it enabled. A machine linked to a hub has the
/// hub's library, shared by every machine linked to it, so a change made through one reaches
/// them all; a machine that is not keeps its own, and the app writes to each of those.
struct SkillLibrary: Equatable {
    /// One machine's library.
    struct Checkout: Equatable, Identifiable {
        var id: HostId { hostId }
        let hostId: HostId
        let name: String
        let connected: Bool
        let owner: Bool
        /// Whether the machine has reported its library yet.
        let reported: Bool
        /// Whether its library is the hub's rather than its own.
        let hub: Bool

        /// Whether the user may change the library through this machine now.
        var writable: Bool { connected && owner && reported }

        /// Why the user can't change the library through this machine, in their words; nil when
        /// they can.
        var readOnlyReason: String? {
            if !owner { return "Only \(name)'s owners can turn its skills on or off" }
            if !connected { return "\(name) is offline" }
            if !reported { return "\(name) hasn't reported its skills yet" }
            return nil
        }
    }

    /// A skill on one machine.
    struct Presence: Equatable, Identifiable {
        var id: HostId { hostId }
        let hostId: HostId
        let machine: String
        let enabled: Bool
        /// The providers whose CLIs load it there; none while it is disabled.
        let providers: [Provider]
        /// Whether the user may enable or disable it there now.
        let changeable: Bool
    }

    /// A skill of the library.
    struct Skill: Equatable, Identifiable {
        var id: String { name }
        let name: String
        let description: String
        /// The machines that have it, in the machines' order.
        var machines: [Presence]

        /// Every provider it reaches on any machine, by name.
        var providers: [Provider] { Array(Set(machines.flatMap(\.providers))).sorted() }
    }

    /// Every machine but a hub, which runs no agents.
    let checkouts: [Checkout]
    /// Every skill on any machine, by name.
    let skills: [Skill]

    init(_ machines: [Machine]) {
        let daemons = machines.filter(\.hosts.isEmpty)
        checkouts = daemons.map { machine in
            Checkout(hostId: machine.hostId, name: machine.name, connected: machine.connection == .connected,
                     owner: machine.role == .owner, reported: machine.skills != nil,
                     hub: machine.skills?.hub ?? false)
        }
        var skills: [String: Skill] = [:]
        for (machine, checkout) in zip(daemons, checkouts) {
            for skill in machine.skills?.skills ?? [] {
                let presence = Presence(hostId: machine.hostId, machine: machine.name, enabled: skill.enabled,
                                        providers: skill.providers, changeable: checkout.writable)
                skills[skill.name, default: Skill(name: skill.name, description: skill.description, machines: [])]
                    .machines.append(presence)
            }
        }
        self.skills = skills.values.sorted { $0.name < $1.name }
    }

    /// Whether the library is the hub's: synced through it to every machine linked to it.
    var hub: Bool { checkouts.contains(where: \.hub) }

    /// The first machine the user owns that is connected, as long as one is.
    var writer: HostId? { checkouts.first(where: \.writable)?.hostId }

    /// The machines a write goes to: one with the hub's library, as the hub applies the change
    /// everywhere, and every machine with its own library the user can write to.
    var writers: [HostId] {
        let writable = checkouts.filter(\.writable)
        let throughHub = writable.first(where: \.hub)?.hostId
        return writable.filter { !$0.hub || $0.hostId == throughHub }.map(\.hostId)
    }

    /// The machines a change of the skill `name` reaches, by name: every machine with the hub's
    /// library once one of them is written to, and those with their own that are written to.
    func reach(of name: String) -> [String] {
        let written = Set(writers)
        let viaHub = checkouts.contains { $0.hub && written.contains($0.hostId) }
        return checkouts.filter { $0.hub ? viaHub : written.contains($0.hostId) }.map(\.name)
    }

    /// Where a change of the skill `name` lands, for its confirmation: every machine when it
    /// reaches all of them, else the ones it reaches.
    func scope(of name: String) -> Scope {
        let names = reach(of: name)
        if names.count > 1 && names.count == checkouts.count { return .allMachines }
        return .machine(ListFormatter.localizedString(byJoining: names))
    }

    /// The page's status sentence: "14 in library · synced through your hub".
    var status: String {
        guard !checkouts.isEmpty else { return "" }
        return "\(skills.count) in library · \(hub ? "synced through your hub" : "not synced")"
    }
}

/// A session's project skills, the ones checked in to its repository, with the project.
struct ProjectSkills: Equatable, Identifiable {
    var id: String { projectId }
    /// Empty for sessions whose project is not known yet.
    let projectId: ProjectId
    let name: String
    /// By path, each once however many sessions see it.
    let skills: [SessionSkill]

    /// The project skills of every project with a session that sees some, by project name.
    static func all(_ machines: [Machine]) -> [ProjectSkills] {
        var found: [ProjectId: (name: String, skills: [String: SessionSkill])] = [:]
        for machine in machines {
            for head in machine.sessions {
                let skills = (machine.sessionSkills[head.sessionId] ?? []).filter { $0.source == .project }
                guard !skills.isEmpty else { continue }
                let projectId = head.projectId ?? ""
                let name = machine.projects.first { $0.projectId == projectId }?.name
                    ?? (projectId.isEmpty ? "No project yet" : projectId)
                found[projectId, default: (name: name, skills: [:])].skills.merge(
                    skills.map { ($0.path ?? $0.name, $0) }, uniquingKeysWith: { first, _ in first })
            }
        }
        return found.map { projectId, entry in
            ProjectSkills(projectId: projectId, name: entry.name,
                          skills: entry.skills.sorted { $0.key < $1.key }.map(\.value))
        }
        .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }
}

/// A skill as the app writes it: one `SKILL.md`, its front matter naming and describing it.
struct SkillDocument: Equatable {
    var name = ""
    var description = ""
    var body = ""

    /// Most characters a skill name may have, as the protocol allows.
    static let maxNameCharacters = 64

    /// Whether `name` may name a skill, as the daemon checks it: lowercase ASCII letters,
    /// digits and hyphens, neither starting nor ending with a hyphen nor holding two in a row.
    static func isValidName(_ name: String) -> Bool {
        !name.isEmpty && name.count <= maxNameCharacters
            && name.allSatisfy { $0.isASCII && ($0.isLowercase || $0.isNumber || $0 == "-") }
            && !name.hasPrefix("-") && !name.hasSuffix("-") && !name.contains("--")
    }

    /// The `SKILL.md`: front matter with the name and the description on one line, then the body.
    var markdown: String {
        let description = description.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }.joined(separator: " ")
        let body = body.trimmingCharacters(in: .whitespacesAndNewlines)
        return "---\nname: \(name)\ndescription: \(Self.yamlScalar(description))\n---\n\n\(body)\n"
    }

    var files: [SkillFile] {
        [SkillFile(path: "SKILL.md", data: Data(markdown.utf8), executable: false)]
    }

    /// `text` as a YAML scalar on one line: bare when YAML reads it back unchanged, quoted
    /// otherwise.
    static func yamlScalar(_ text: String) -> String {
        let special = ": ", comment = " #"
        let plain = !text.isEmpty && !text.contains(special) && !text.contains(comment) && !text.hasSuffix(":")
            && !"-?:,[]{}#&*!|>'\"%@`".contains(text.first ?? " ")
        if plain { return text }
        if !text.contains("\"") && !text.contains("\\") { return "\"\(text)\"" }
        return "'\(text.replacingOccurrences(of: "'", with: "''"))'"
    }
}

/// A skill folder picked on this device, as `put_skill` takes it: every file in it but the
/// hidden ones, with paths relative to it.
enum SkillFolder {
    struct Unreadable: LocalizedError {
        let errorDescription: String?
    }

    /// The files of the folder at `url`, which has a `SKILL.md` at its top.
    static func files(at url: URL) throws -> [SkillFile] {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let base = url.standardizedFileURL.resolvingSymlinksInPath().path
        guard FileManager.default.fileExists(atPath: base + "/SKILL.md") else {
            throw Unreadable(errorDescription: "\(url.lastPathComponent) has no SKILL.md at its top.")
        }
        guard let walk = FileManager.default.enumerator(
            at: URL(fileURLWithPath: base), includingPropertiesForKeys: [.isRegularFileKey],
            options: [.skipsHiddenFiles])
        else {
            throw Unreadable(errorDescription: "\(url.lastPathComponent) cannot be read.")
        }
        var files: [SkillFile] = []
        for case let file as URL in walk {
            guard (try? file.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true else { continue }
            let path = file.standardizedFileURL.resolvingSymlinksInPath().path
            guard path.hasPrefix(base + "/") else { continue }
            files.append(SkillFile(path: String(path.dropFirst(base.count + 1)), data: try Data(contentsOf: file),
                                   executable: FileManager.default.isExecutableFile(atPath: path)))
        }
        return files.sorted { $0.path < $1.path }
    }

    /// A valid skill name made of a folder's name: lowercased, each run of other characters a
    /// hyphen.
    static func name(of folder: String) -> String {
        var name = ""
        for character in folder.lowercased() {
            if character.isASCII && (character.isLetter || character.isNumber) {
                name.append(character)
            } else if !name.isEmpty && !name.hasSuffix("-") {
                name.append("-")
            }
        }
        while name.hasSuffix("-") { name.removeLast() }
        return String(name.prefix(SkillDocument.maxNameCharacters))
    }
}

/// The skills in each account's own config dir, with the machine it is on.
struct AccountSkillList: Equatable, Identifiable {
    var id: String { "\(hostId)/\(accountId)" }
    let hostId: HostId
    let accountId: AccountId
    /// The account's label and machine, as the list heads it.
    let title: String
    let skills: [SessionSkill]

    static func all(_ machines: [Machine]) -> [AccountSkillList] {
        machines.flatMap { machine in
            (machine.skills?.accounts ?? []).map { account in
                let label = machine.accounts.first { $0.accountId == account.accountId }?.label ?? account.accountId
                return AccountSkillList(hostId: machine.hostId, accountId: account.accountId,
                                        title: "\(label) · \(machine.name)", skills: account.skills)
            }
        }
    }
}

extension Fleet {
    /// Adds the skill `name` with exactly `files` to the library, or replaces the skill of
    /// that name with it.
    func putSkill(_ name: String, files: [SkillFile]) async throws {
        try await writeSkills(.putSkill(name: name, files: files))
    }

    func deleteSkill(_ name: String) async throws {
        try await writeSkills(.deleteSkill(name: name))
    }

    /// Copies the skill folder `path` of the repository at `gitURL`, or the repository's top
    /// when `path` is empty, into the library.
    func importSkill(gitURL: String, path: String) async throws {
        try await writeSkills(.importSkill(gitUrl: gitURL, path: path.isEmpty ? nil : path))
    }

    /// Sends a change of the library to the machines it goes to ([`SkillLibrary.writers`]).
    private func writeSkills(_ command: CommandBody) async throws {
        let writers = SkillLibrary(machines).writers
        guard !writers.isEmpty else {
            throw HerderError.Local(detail: "No machine you own is connected.")
        }
        for hostId in writers {
            _ = try await client.send(hostId: hostId, command: command)
        }
    }

    /// Enables or disables a skill on one machine, or, when its library is the hub's, on every
    /// machine linked to the hub.
    func setSkillEnabled(_ name: String, _ enabled: Bool, on hostId: HostId) async throws {
        _ = try await client.send(hostId: hostId, command: .setSkillEnabled(name: name, enabled: enabled))
    }
}
