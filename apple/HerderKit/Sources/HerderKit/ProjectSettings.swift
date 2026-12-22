import Herder
import SwiftUI

/// A project's settings page: its name and icon, the permissions, account and setup command new
/// sessions start with on each machine, where it is cloned and where it could be, and removing it
/// from a machine. Each machine's owners change its settings; changes apply as they are made.
// screen: project-settings
struct ProjectSettingsPage: View {
    let fleet: Fleet
    let projectId: String
    @State private var addingMachine = false
    @State private var hostId: HostId?
    /// The machines a clone is running on.
    @State private var cloning: Set<HostId> = []
    @State private var removing: DestructiveAction?
    @State private var error: String?
    @Environment(\.pages) private var pages

    var body: some View {
        let group = fleet.lists.projects.first { $0.id == projectId }
        let machines = fleet.machines.filter { $0.projects.contains { $0.projectId == projectId } }
        let machine = machines.first { $0.hostId == hostId } ?? machines.first
        let reach = ProjectReach(projectId: projectId, machines: fleet.liveMachines)
        DetailPage(title: group?.name ?? "Project", status: status(machines)) {
            ProjectIcon(projectId: group?.projectId, name: group?.name, image: fleet.projectIcon(group?.projectId),
                        size: 34)
        } actions: {
            PaneButton(title: "Add to machine", symbol: "plus") { addingMachine = true }
        } content: {
            if let machine, let project = machine.projects.first(where: { $0.projectId == projectId }) {
                if machine.role != .owner {
                    Callout(.info, title: "Only \(machine.name)’s owners can change these settings")
                }
                ProjectSettingsForm(fleet: fleet, machine: machine, project: project, machines: machines,
                                    shown: Binding(get: { machine.hostId }, set: { hostId = $0 }))
                    .id(machine.hostId)
            } else {
                EmptyState(symbol: "folder", title: "No connected machine has this project",
                           message: "Connect to one of its machines to change its settings.")
            }
            machinesList(reach)
            skillsLink
            tasksLink
            if let error {
                Callout(.danger, title: "That didn’t work", message: error)
            }
            if !reach.clones.isEmpty {
                dangerZone(reach.clones)
            }
        }
        .sheet(isPresented: $addingMachine) {
            ProjectPicker(fleet: fleet, newProject: true, picked: { selection in
                hostId = selection.hostId
                addingMachine = false
            }, existingProjectId: projectId)
        }
        .destructiveConfirmation($removing)
        // Removed from its last machine: nothing is left to set.
        .onChange(of: machines.isEmpty) { if machines.isEmpty { pages.close() } }
    }

    /// "On 2 machines · github.com/acme/web".
    private func status(_ machines: [Machine]) -> String {
        [machines.count == 1 ? "On 1 machine" : "On \(machines.count) machines", projectId].joined(separator: " · ")
    }

    /// Each machine with its clones and sessions, then each it could be cloned onto.
    private func machinesList(_ reach: ProjectReach) -> some View {
        SettingsList(title: "Machines") {
            ForEach(Array(reach.clones.enumerated()), id: \.element.id) { index, clone in
                if index > 0 { RowDivider() }
                DataRow(title: clone.name, subtitle: clone.paths.joined(separator: " · "), open: nil) {
                    Text(clone.sessions == 1 ? "1 session" : "\(clone.sessions) sessions")
                        .font(Theme.meta).foregroundStyle(Theme.secondary).monospacedDigit()
                } menu: {
                    ForEach(clone.paths, id: \.self) { path in
                        Button(clone.paths.count == 1 ? "Copy path" : "Copy \(path)") { Clipboard.string = path }
                    }
                }
            }
            if let remote = reach.remote {
                ForEach(Array(reach.missing.enumerated()), id: \.element.id) { index, machine in
                    if index > 0 || !reach.clones.isEmpty { RowDivider() }
                    DataRow(title: machine.name, subtitle: detail(machine, remote: remote)) {
                        if cloning.contains(machine.hostId) {
                            ProgressView().controlSize(.small)
                        } else {
                            Button("Clone") { Task { await clone(remote, on: machine.hostId) } }
                                .buttonStyle(.secondary)
                                .controlSize(.small)
                                .disabled(!machine.owner || !machine.connected)
                        }
                    }
                }
            }
        }
    }

    private func detail(_ machine: ProjectReach.Missing, remote: String) -> String {
        if cloning.contains(machine.hostId) { return "Cloning \(remote)…" }
        if !machine.owner { return "Not cloned · only its owners can clone it there" }
        if !machine.connected { return "Not cloned · connect to it to clone it there" }
        return "Not cloned · clones \(remote) into its projects folder"
    }

    private func clone(_ remote: String, on hostId: HostId) async {
        cloning.insert(hostId)
        defer { cloning.remove(hostId) }
        do {
            _ = try await fleet.cloneProject(remote, into: nil, on: hostId)
            error = nil
        } catch {
            self.error = describe(error)
        }
    }

    /// The skills the project checks in, and the way to the Skills screen, where the library's
    /// skills and MCP servers are turned on per machine.
    private var skillsLink: some View {
        let count = ProjectSkills.all(fleet.liveMachines).first { $0.projectId == projectId }?.skills.count ?? 0
        return SettingsList(title: "MCP servers & skills") {
            DataRow(title: count == 0 ? "No checked-in skills" : count == 1 ? "1 checked-in skill" : "\(count) checked-in skills",
                    subtitle: "The library and MCP servers are set per machine", open: { pages.open(.skills) }) {
                EmptyView()
            }
            .accessibilityIdentifier("project-skills-link")
        }
    }

    /// The project's Basecamp and Jira tasks on each hub, each opening them; none without a hub.
    @ViewBuilder private var tasksLink: some View {
        let hubs = fleet.scheduledJobsHubs
        if !hubs.isEmpty {
            SettingsList(title: "Tasks", caption: "Basecamp and Jira tasks the hub runs in this project.") {
                ForEach(Array(hubs.enumerated()), id: \.element.hostId) { index, hub in
                    if index > 0 { RowDivider() }
                    DataRow(title: "Sources, prompt and how they run", subtitle: "On \(hub.name)",
                            open: { pages.open(.projectTasks(hub: hub.hostId, projectId: projectId)) }) {
                        EmptyView()
                    }
                    .accessibilityIdentifier("project-tasks-\(hub.hostId)")
                }
            }
        }
    }

    /// Removing the project from one of its machines, once its sessions there are archived.
    private func dangerZone(_ clones: [ProjectReach.Clone]) -> some View {
        DangerZone {
            SettingRow(label: "Remove from a machine", hint: "The clones stay on disk; you can add it again") {
                Menu {
                    ForEach(clones) { clone in
                        Button(clone.live == 0 ? clone.name
                               : "\(clone.name) · archive its \(clone.live) live session\(clone.live == 1 ? "" : "s") first") {
                            removing = removal(from: clone)
                        }
                        .disabled(!clone.owner || clone.live > 0)
                    }
                } label: {
                    Text("Remove…")
                }
                .menuStyle(.button).buttonStyle(.danger).menuIndicator(.hidden)
                .fixedSize()
                .disabled(!clones.contains { $0.owner })
            }
        }
    }

    /// What removing the project from `clone`'s machine asks first.
    private func removal(from clone: ProjectReach.Clone) -> DestructiveAction {
        let name = fleet.lists.projects.first { $0.id == projectId }?.name ?? "the project"
        return DestructiveAction(
            verb: "Remove", object: "project", identity: name, scope: .machine(clone.name),
            consequences: ["Its clones stay on disk. Archived sessions keep their history."],
            recovery: "Add the project to \(clone.name) again.") {
            await remove(from: clone.hostId)
            return nil
        }
    }

    private func remove(from hostId: HostId) async {
        do {
            try await fleet.removeProject(projectId, on: hostId)
            error = nil
        } catch {
            self.error = describe(error)
        }
    }
}

/// The project's appearance, shared by every machine, and the settings new sessions start with
/// on the shown one of `machines`.
struct ProjectSettingsForm: View {
    let fleet: Fleet
    let machine: Machine
    let project: Project
    let machines: [Machine]
    @Binding var shown: HostId
    @State private var name = ""
    @State private var mode: PermissionMode?
    @State private var account: AccountId?
    @State private var setup = ""
    @State private var iconBackground: String?
    @State private var privateArtifacts = false
    @State private var loaded = false
    @State private var error: String?
    @State private var saves = Autosave()
    @FocusState private var editingSetup: Bool
    @FocusState private var editingName: Bool

    var body: some View {
        let owner = machine.role == .owner
        VStack(alignment: .leading, spacing: Space.p24) {
            SettingsList(title: "Appearance") {
                ProjectIconRow(fleet: fleet, project: project, background: iconBackground,
                               error: $error)
                RowDivider()
                SettingRow(label: "Name", hint: "Blank goes back to the repository's", saved: saves["Name"]) {
                    TextField(defaultName, text: $name)
                        .textFieldStyle(.plain)
                        .font(Theme.body)
                        .foregroundStyle(Theme.text)
                        .multilineTextAlignment(.leading)
                        .autocorrectionDisabled()
                        .focused($editingName)
                        .onSubmit { saveAppearance("Name") }
                        .padding(.horizontal, Space.p8)
                        .frame(maxWidth: 240, minHeight: ControlHeight.md)
                        .surface(radius: Radius.sm, fill: Theme.field, border: Theme.strokeStrong)
                }
                RowDivider()
                SettingRow(label: "Background", hint: "Fills the tile behind the icon", saved: saves["Background"]) {
                    ValueMenu(title: "Background", selection: $iconBackground, label: Self.backgroundLabel(iconBackground)) {
                        ForEach(Self.backgrounds, id: \.colour) { Text($0.label).tag($0.colour) }
                        if let iconBackground, !Self.backgrounds.contains(where: { $0.colour == iconBackground }) {
                            Text(iconBackground).tag(Optional(iconBackground))
                        }
                    }
                }
            }
            .disabled(!owner)
            SettingsList(title: "New sessions") {
                if machines.count > 1 {
                    SettingRow(label: "On", hint: "Each machine keeps its own") {
                        ValueMenu(title: "Machine", selection: $shown, label: machine.name) {
                            ForEach(machines, id: \.hostId) { Text($0.name).tag($0.hostId) }
                        }
                    }
                    .accessibilityIdentifier("project-settings-machine")
                    RowDivider()
                }
                Group {
                    SettingRow(label: "Permissions", hint: "What agents may do without asking", saved: saves["Permissions"]) {
                        // No mode set starts sessions asking, as Ask does. A menu where the four
                        // segments do not fit, as on a phone.
                        let selection = Binding(get: { mode ?? .ask }, set: { mode = $0 })
                        let modes = [PermissionMode.readOnly, .ask, .autoEdit, .fullAccess]
                        ViewThatFits(in: .horizontal) {
                            Picker("Permissions", selection: selection) {
                                ForEach(modes, id: \.self) { Text($0.label).tag($0) }
                            }
                            .pickerStyle(.segmented)
                            .labelsHidden()
                            .fixedSize()
                            ValueMenu(title: "Permissions", selection: selection, label: (mode ?? .ask).label) {
                                ForEach(modes, id: \.self) { Text($0.label).tag($0) }
                            }
                        }
                    }
                    RowDivider()
                    SettingRow(label: "Account", hint: "Rotates to another when it runs out", saved: saves["Account"]) {
                        ValueMenu(title: "Account", selection: $account, label: accountLabel) {
                            Text("Most room left").tag(AccountId?.none)
                            ForEach(machine.accounts.sorted { $0.hubProxy && !$1.hubProxy }, id: \.accountId) { account in
                                Text("\(account.label) · \(ModelCatalog.providerName(account.provider))")
                                    .tag(Optional(account.accountId))
                            }
                        }
                    }
                    RowDivider()
                    SettingRow(label: "Setup command", hint: "Runs once in each new worktree", saved: saves["Setup command"]) {
                        TextField("make bootstrap", text: $setup)
                            .textFieldStyle(.plain)
                            .font(Theme.mono)
                            .foregroundStyle(Theme.text)
                            .multilineTextAlignment(.leading)
                            .autocorrectionDisabled()
                            .focused($editingSetup)
                            .onSubmit { save("Setup command") }
                            .padding(.horizontal, Space.p8)
                            .frame(maxWidth: 240, minHeight: ControlHeight.md)
                            .surface(radius: Radius.sm, fill: Theme.field, border: Theme.strokeStrong)
                    }
                    RowDivider()
                    SettingRow(label: "Keep artifacts private", hint: "Shown in the thread, never uploaded for a public link",
                               saved: saves["Keep private"]) {
                        Toggle("Keep artifacts private", isOn: $privateArtifacts)
                            .labelsHidden()
                            .toggleStyle(.settings)
                            .accessibilityIdentifier("private-artifacts")
                    }
                }
                .disabled(!owner)
            }
            if let error {
                Callout(.danger, title: "That didn’t save", message: error)
            }
        }
        .onAppear {
            name = project.name
            mode = project.defaultPermissionMode
            account = project.defaultAccount
            setup = project.setupCommand ?? ""
            iconBackground = project.iconBackground
            privateArtifacts = project.privateArtifacts
            loaded = true
        }
        .onChange(of: mode) { if loaded { save("Permissions") } }
        .onChange(of: iconBackground) { if loaded { saveAppearance("Background") } }
        .onChange(of: account) { if loaded { save("Account") } }
        .onChange(of: privateArtifacts) { if loaded { save("Keep private") } }
        .onChange(of: editingSetup) { if !editingSetup { save("Setup command") } }
        .onChange(of: editingName) { if !editingName { saveAppearance("Name") } }
    }

    /// The icon backgrounds to choose from; any other `#rrggbb` comes from the config file.
    static let backgrounds: [(label: String, colour: String?)] = [
        ("None", nil), ("White", "#ffffff"), ("Light grey", "#e5e5e5"), ("Dark grey", "#2a2a2a"), ("Black", "#000000"),
    ]

    static func backgroundLabel(_ colour: String?) -> String {
        backgrounds.first { $0.colour == colour }?.label ?? colour ?? "None"
    }

    private var accountLabel: String {
        machine.accounts.first { $0.accountId == account }?.label ?? "Most room left"
    }

    /// The name the machine gives the project when none is set: the last segment of its id.
    private var defaultName: String {
        project.projectId.split(whereSeparator: { $0 == "/" || $0 == ":" }).last.map(String.init) ?? project.projectId
    }

    /// Saves the machine's settings for the project after a change to `row`, unless nothing changed.
    private func save(_ row: String) {
        let command = setup.trimmingCharacters(in: .whitespaces)
        guard mode != project.defaultPermissionMode || account != project.defaultAccount
                || (command.isEmpty ? nil : command) != project.setupCommand
                || privateArtifacts != project.privateArtifacts else { return }
        Task {
            await saves.save(row) {
                try await fleet.setProjectSettings(project.projectId, on: machine.hostId, name: appearanceName,
                                                   mode: mode, account: account,
                                                   setupCommand: command.isEmpty ? nil : command,
                                                   iconBackground: iconBackground, privateArtifacts: privateArtifacts)
            }
        }
    }

    /// The name as the machines get it: blank goes back to the repository's.
    private var appearanceName: String {
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        return trimmed.isEmpty ? defaultName : trimmed
    }

    /// The name and background go to every machine, as the icon does, so all devices show them.
    private func saveAppearance(_ row: String) {
        guard appearanceName != project.name || iconBackground != project.iconBackground else { return }
        Task {
            await saves.save(row) {
                try await fleet.setProjectAppearance(project.projectId, name: appearanceName, background: iconBackground)
            }
        }
    }
}
