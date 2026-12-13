import Herder
import SwiftUI

/// The composer's settings button: the provider's logo and the model's name, opening the
/// session's settings (model, account, machine, permissions) in a popover.
// screen: model-picker
struct ModelPicker: View {
    let groups: [ModelCatalog.Group]
    let current: ModelCatalog.Choice
    var sections: [SettingsSection] = []
    let choose: (ModelCatalog.Choice) -> Void
    @State private var open = false
    @State private var hovering = false

    var body: some View {
        Button { open.toggle() } label: {
            HStack(spacing: Space.p6) {
                ProviderMark(provider: current.provider, size: 14)
                Text(ModelCatalog.shortName(current.model, provider: current.provider)).lineLimit(1)
                Image(systemName: "chevron.down").font(.caption2.weight(.semibold)).foregroundStyle(Theme.tertiary)
            }
            .composerMenuLabel(active: open || hovering)
        }
        .buttonStyle(.plain)
        // The model's name truncates only as a last resort, rather than widening the composer
        // past a phone's width.
        .fixedSize(horizontal: false, vertical: true)
        .onHover { hovering = $0 }
        .help(ListFormatter.localizedString(byJoining: ["Model"] + sections.map { $0.kind.rawValue.lowercased() }))
        .accessibilityLabel(ModelCatalog.name(current.model, provider: current.provider))
        .accessibilityIdentifier("model-picker")
        // Opens upward: the composer sits at the bottom, and iOS keeps a popover on the edge
        // it is given, so one opening downward is squeezed into the strip under the composer.
        .popover(isPresented: $open, arrowEdge: .bottom) {
            ModelMenu(groups: groups, current: current, sections: sections) { choice in
                open = false
                choose(choice)
            } dismiss: {
                open = false
            }
            .presentationCompactAdaptation(.popover)
        }
    }
}

/// One row of a settings section: an account or a machine.
struct SettingsOption: Hashable, Identifiable {
    let id: String
    let title: String
    /// A second line under the title, as "API key" under an account on an API server's key.
    var subtitle: String?
    var detail: String?
    /// The provider an account signs in to, shown as its mark.
    var provider: Provider?
    /// The busiest usage window's share, 0 to 100, for an account that reports usage.
    var usage: Double?
    var current = false
    /// Why it cannot be picked, if it cannot.
    var unavailable: String?
    /// What to pick within it instead, as a machine's accounts; it opens them when picked.
    var children: [SettingsOption] = []

    /// A machine's accounts, one row per login, grouped by provider: a machine's own login and
    /// a hub login signed in as the same email are one row, the current one, else the one not
    /// signed out there, else the first. A row is named by its email, else its label; an
    /// account on an API server's key says "API key" under it. A provider the machine has Hub
    /// of (`Account.hubProxy`) shows Hub first, then "Use a specific account", which opens the
    /// hub's logins with their usage for pinning one, then the machine's own.
    static func accounts(_ accounts: [Account], current: AccountId?) -> [SettingsOption] {
        let login = { (account: Account) in
            account.endpoint != nil && account.hubLogin == nil
                ? account.accountId
                : ProviderAccounts.person(account).map { "\(account.provider)/\($0)" } ?? account.accountId
        }
        var order: [String] = []
        var picked: [String: Account] = [:]
        for account in accounts {
            let key = login(account)
            guard let held = picked[key] else {
                order.append(key)
                picked[key] = account
                continue
            }
            if held.accountId != current
                && (account.accountId == current || held.needsLogin != nil && account.needsLogin == nil) {
                picked[key] = account
            }
        }
        let rows = order.compactMap { picked[$0] }
        var providers: [Provider] = []
        for row in rows where !providers.contains(row.provider) { providers.append(row.provider) }
        return providers.flatMap { provider -> [SettingsOption] in
            let mine = rows.filter { $0.provider == provider }
            guard let hub = mine.first(where: \.hubProxy) else { return mine.map { option($0, current: current) } }
            let logins = mine.filter { $0.hubLogin != nil }
            var options = [SettingsOption(id: hub.accountId, title: title(of: hub), subtitle: hubSubtitle(logins.count),
                                          provider: provider, current: hub.accountId == current)]
            if !logins.isEmpty {
                let pinned = logins.first { $0.accountId == current }
                options.append(SettingsOption(id: "\(hub.accountId)/specific", title: "Use a specific account",
                                              subtitle: pinned.map(title(of:)),
                                              children: logins.map { option($0, current: current) }))
            }
            return options + mine.filter { !$0.hubProxy && $0.hubLogin == nil }.map { option($0, current: current) }
        }
    }

    /// Under Hub: "3 accounts · picks one with room".
    static func hubSubtitle(_ logins: Int) -> String {
        "\(logins == 1 ? "1 account" : "\(logins) accounts") · picks one with room"
    }

    /// One account's row: its usage, and "API key" under an account on an API server's key.
    private static func option(_ account: Account, current: AccountId?) -> SettingsOption {
        let busiest = account.usage.max { $0.usedPercent < $1.usedPercent }
        return SettingsOption(
            id: account.accountId, title: title(of: account),
            subtitle: account.endpoint != nil && account.hubLogin == nil ? "API key" : nil,
            detail: busiest.map { "\(Lists.usageLabel($0.window)) \(Int(max(0, 100 - $0.usedPercent).rounded()))% left" },
            provider: account.provider, usage: busiest?.usedPercent, current: account.accountId == current)
    }

    /// What names an account: Hub for the hub's proxy, else its email, else its label. A
    /// session on Hub runs on whichever login the proxy picks, which the machine cannot tell.
    static func title(of account: Account) -> String {
        account.hubProxy ? "Hub" : account.email ?? ProviderAccounts.person(account) ?? account.label
    }

    /// The machines, the current one first; the others say why they cannot be picked.
    static func machines(_ machines: [Machine], current: HostId, unavailable: (Machine) -> String?) -> [SettingsOption] {
        machines.sorted { $0.hostId == current && $1.hostId != current }.map { machine in
            let reason = machine.hostId == current ? nil : unavailable(machine)
            return SettingsOption(id: machine.hostId, title: machine.name, detail: reason,
                                  current: machine.hostId == current, unavailable: reason)
        }
    }
}

/// A settings section after the models: the accounts or the machines, and what picking one
/// does.
struct SettingsSection: Identifiable {
    enum Kind: String {
        case account = "Account", machine = "Machine", permissions = "Permissions"

        var symbol: String {
            switch self {
            case .account: "person.crop.circle"
            case .machine: "desktopcomputer"
            case .permissions: "lock"
            }
        }
    }

    let kind: Kind
    let options: [SettingsOption]
    /// What picking another option does, when that is more than a switch.
    var hint: String?
    /// A line under the options, as what happens when an account hits its limit.
    var caption: String?
    /// A last row that is not an option, as "Fork Session" under the machines.
    var action: Action?
    /// Picks an option's child: the option, then the child.
    var chooseChild: ((SettingsOption.ID, SettingsOption.ID) -> Void)?
    let choose: (SettingsOption.ID) -> Void
    var id: Kind { kind }

    /// A machine's accounts (`SettingsOption.accounts`), saying under them that a session
    /// moves on at a limit when it has another account of the menu's to move to; Hub's
    /// logins, under "Use a specific account", are the proxy's to rotate. Picking one of them
    /// pins the session to it.
    static func accounts(_ accounts: [Account], current: AccountId?,
                         choose: @escaping (SettingsOption.ID) -> Void) -> SettingsSection {
        let options = SettingsOption.accounts(accounts, current: current)
        let providers = options.compactMap(\.provider)
        let rotates = Set(providers).contains { provider in providers.filter { $0 == provider }.count > 1 }
        return SettingsSection(kind: .account, options: options,
                               caption: rotates ? "If an account hits its limit, the session moves to the next." : nil,
                               chooseChild: { _, login in choose(login) },
                               choose: choose)
    }

    /// Picks an entry of the section: another option, one of an option's children, or its
    /// action; the current option, and one with children, change nothing.
    func perform(_ entry: ModelMenu.Entry) {
        switch entry {
        case .option(_, let id):
            if let option = options.first(where: { $0.id == id }), !option.current, option.children.isEmpty {
                choose(id)
            }
        case .child(_, let parent, let id): chooseChild?(parent, id)
        case .action: action?.run()
        default: break
        }
    }

    /// Whether `entry` opens an option's children rather than picking it.
    func opens(_ entry: ModelMenu.Entry) -> Bool {
        guard case .option(_, let id) = entry else { return false }
        return options.first { $0.id == id }?.children.isEmpty == false
    }

    /// The entries the arrow keys move through: the options that can be picked, the children
    /// of the `expanded` one, and the action.
    func entries(expanded: SettingsOption.ID?) -> [ModelMenu.Entry] {
        options.filter { $0.unavailable == nil }.flatMap { option in
            [ModelMenu.Entry.option(kind, option.id)]
                + (option.id == expanded ? option.children.map { .child(kind, option.id, $0.id) } : [])
        } + (action?.enabled == true ? [.action(kind)] : [])
    }

    struct Action {
        let title: String
        let symbol: String
        var enabled = true
        let run: () -> Void
    }
}

/// The settings menu: models grouped by provider under its logo, the current one checked, a
/// filter when the list is long, and "Other…" for a model by name; then the account and
/// machine sections. Up and down move, return picks, escape closes.
struct ModelMenu: View {
    let groups: [ModelCatalog.Group]
    let current: ModelCatalog.Choice
    var sections: [SettingsSection] = []
    let choose: (ModelCatalog.Choice) -> Void
    let dismiss: () -> Void
    @State private var query = ""
    /// Typing a model by name rather than filtering.
    @State private var custom = false
    @State private var highlighted: Entry?
    /// The option whose children show.
    @State private var expanded: SettingsOption.ID?
    @FocusState private var focus: Focus?

    private enum Focus { case field, list }

    enum Entry: Hashable {
        /// The settings section it is in, if any.
        var section: SettingsSection.Kind? {
            switch self {
            case .option(let kind, _), .child(let kind, _, _), .action(let kind): kind
            default: nil
            }
        }

        case model(ModelCatalog.Choice)
        case other
        case option(SettingsSection.Kind, SettingsOption.ID)
        /// A child of an option: the option, then the child.
        case child(SettingsSection.Kind, SettingsOption.ID, SettingsOption.ID)
        case action(SettingsSection.Kind)
    }

    /// Lists this long get a filter.
    static let filterFrom = 7

    private var filtered: [ModelCatalog.Group] { custom ? [] : ModelCatalog.filter(groups, query) }
    /// The sections show while the menu is not filtering.
    private var shownSections: [SettingsSection] { custom || !typed.isEmpty ? [] : sections }
    private var entries: [Entry] {
        filtered.flatMap { group in group.models.map { Entry.model(.init(provider: group.provider, model: $0.id)) } }
            + (custom ? [] : [.other])
            + shownSections.flatMap { $0.entries(expanded: expanded) }
    }
    private var showsField: Bool { custom || groups.map(\.models.count).reduce(0, +) >= Self.filterFrom }
    private var typed: String { query.trimmingCharacters(in: .whitespaces) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if showsField {
                field
                Rectangle().fill(Theme.stroke).frame(height: 1)
            }
            if custom {
                Text("Return uses it with \(ModelCatalog.providerName(current.provider)). Escape goes back.")
                    .font(Theme.meta)
                    .foregroundStyle(Theme.tertiary)
                    .padding(.horizontal, Space.p12)
                    .padding(.vertical, Space.p12)
            } else {
                list
            }
        }
        .frame(width: 340)
        .layer(.sheet)
        .focusable(!showsField)
        .focusEffectDisabled()
        .focused($focus, equals: .list)
        .onKeyPress(keys: [.upArrow, .downArrow, .return, .escape], action: key)
        .onAppear {
            highlighted = .model(current)
            focus = showsField ? .field : .list
        }
        .onChange(of: query) {
            highlighted = query.isEmpty ? .model(current) : entries.first
        }
    }

    private var field: some View {
        HStack(spacing: 8) {
            Image(systemName: custom ? "character.cursor.ibeam" : "magnifyingglass")
                .foregroundStyle(Theme.tertiary)
            TextField(custom ? "Model name, as the CLI writes it" : "Search models", text: $query)
                .textFieldStyle(.plain)
                .foregroundStyle(Theme.text)
                .focused($focus, equals: .field)
                .onKeyPress(keys: [.upArrow, .downArrow, .return, .escape], action: key)
                .accessibilityIdentifier("model-search")
        }
        .font(Theme.body)
        .padding(.horizontal, Space.p12)
        .frame(height: ControlHeight.lg)
    }

    private var list: some View {
        ScrollViewReader { proxy in
            ScrollView {
                ModelMenuRows(groups: filtered, current: current, sections: shownSections, query: typed,
                              highlighted: $highlighted, expanded: $expanded, pick: activate)
            }
            .frame(maxHeight: 520)
            .fixedSize(horizontal: false, vertical: true)
            .onChange(of: highlighted) {
                if let highlighted { proxy.scrollTo(highlighted) }
            }
        }
    }

    private func key(_ press: KeyPress) -> KeyPress.Result {
        switch press.key {
        case .upArrow: move(-1)
        case .downArrow: move(1)
        case .return: activate(highlighted)
        default:
            if custom {
                custom = false
                query = ""
                focus = showsField ? .field : .list
            } else {
                dismiss()
            }
        }
        return .handled
    }

    private func move(_ step: Int) {
        let entries = entries
        guard !entries.isEmpty else { return }
        let index = highlighted.flatMap { entries.firstIndex(of: $0) } ?? (step > 0 ? -1 : entries.count)
        highlighted = entries[(index + step + entries.count) % entries.count]
    }

    private func activate(_ entry: Entry?) {
        if custom || entry == .other {
            if !typed.isEmpty {
                choose(.init(provider: current.provider, model: typed))
            } else if !custom {
                custom = true
                focus = .field
            }
        } else if case .model(let choice) = entry {
            choose(choice)
        } else if let entry, let section = sections.first(where: { $0.kind == entry.section }) {
            if section.opens(entry), case .option(_, let id) = entry {
                expanded = expanded == id ? nil : id
                return
            }
            dismiss()
            section.perform(entry)
        }
    }
}

/// The menu's rows: under "Model" a heading with the logo per provider, its models, then
/// "Other…"; then each settings section.
struct ModelMenuRows: View {
    let groups: [ModelCatalog.Group]
    let current: ModelCatalog.Choice
    var sections: [SettingsSection] = []
    let query: String
    @Binding var highlighted: ModelMenu.Entry?
    @Binding var expanded: SettingsOption.ID?
    let pick: (ModelMenu.Entry) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            if !sections.isEmpty { MenuHeading(title: "Model") }
            ForEach(groups) { group in
                HStack(spacing: Space.p6) {
                    ProviderMark(provider: group.provider, size: 13)
                    Text(ModelCatalog.providerName(group.provider))
                        .font(Theme.caption)
                        .foregroundStyle(Theme.tertiary)
                }
                .padding(.horizontal, Space.p8)
                .padding(.top, group.id == groups.first?.id ? Space.p4 : Space.p12)
                .padding(.bottom, Space.p4)
                ForEach(group.models, id: \.id) { model in
                    let choice = ModelCatalog.Choice(provider: group.provider, model: model.id)
                    MenuRow(entry: .model(choice), highlighted: $highlighted, pick: pick) {
                        Text(model.name).foregroundStyle(Theme.text).lineLimit(1)
                        Spacer(minLength: 8)
                        if let detail = model.detail {
                            Text(detail).font(Theme.meta).foregroundStyle(Theme.tertiary).lineLimit(1)
                        }
                        Checkmark(shown: choice == current)
                    }
                }
            }
            if !groups.isEmpty { MenuDivider() }
            MenuRow(entry: .other, highlighted: $highlighted, pick: pick) {
                Image(systemName: "pencil")
                    .foregroundStyle(Theme.secondary)
                    .frame(width: 16)
                Text(query.isEmpty ? "Other model…" : "Use \u{201C}\(query)\u{201D}")
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer()
            }
            ForEach(sections) { section in
                MenuDivider()
                SettingsSectionRows(section: section, highlighted: $highlighted, expanded: $expanded, pick: pick)
            }
        }
        .padding(Space.p4)
    }
}

/// A settings section's rows under its heading: the option's icon and name, its detail (an
/// account's usage with a meter), the current one checked. An option with children has a
/// chevron and shows them indented under it while expanded.
struct SettingsSectionRows: View {
    let section: SettingsSection
    @Binding var highlighted: ModelMenu.Entry?
    @Binding var expanded: SettingsOption.ID?
    let pick: (ModelMenu.Entry) -> Void

    var body: some View {
        MenuHeading(title: section.kind.rawValue, hint: section.hint)
        ForEach(section.options) { option in
            MenuRow(entry: .option(section.kind, option.id), highlighted: $highlighted, pick: pick) {
                if let provider = option.provider {
                    ProviderMark(provider: provider, size: 14).frame(width: 16)
                } else {
                    Image(systemName: section.kind.symbol)
                        .foregroundStyle(option.current ? Theme.text : Theme.secondary)
                        .frame(width: 16)
                }
                OptionTitle(option: option)
                Spacer(minLength: 8)
                if let usage = option.usage {
                    UsageMeter(percent: usage)
                }
                if let detail = option.detail {
                    Text(detail).font(Theme.meta).foregroundStyle(Theme.tertiary).lineLimit(1)
                }
                if option.children.isEmpty {
                    Checkmark(shown: option.current)
                } else {
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.tertiary)
                        .animation(Motion.standard, value: expanded)
                        .rotationEffect(.degrees(expanded == option.id ? 90 : 0))
                        .frame(width: 14)
                }
            }
            .disabled(option.unavailable != nil)
            .opacity(option.unavailable == nil ? 1 : 0.5)
            if expanded == option.id {
                ForEach(option.children) { child in
                    MenuRow(entry: .child(section.kind, option.id, child.id), highlighted: $highlighted, pick: pick) {
                        if let provider = child.provider {
                            ProviderMark(provider: provider, size: 13).frame(width: 16)
                        }
                        OptionTitle(option: child)
                        Spacer(minLength: 8)
                        if let usage = child.usage {
                            UsageMeter(percent: usage)
                        }
                        if let detail = child.detail {
                            Text(detail).font(Theme.meta).foregroundStyle(Theme.tertiary).lineLimit(1)
                        }
                        Checkmark(shown: child.current)
                    }
                    .padding(.leading, Space.p24)
                }
            }
        }
        if let caption = section.caption {
            Text(caption)
                .font(Theme.meta)
                .foregroundStyle(Theme.tertiary)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, Space.p8)
                .padding(.vertical, Space.p4)
        }
        if let action = section.action {
            MenuRow(entry: .action(section.kind), highlighted: $highlighted, pick: pick) {
                Image(systemName: action.symbol).foregroundStyle(Theme.secondary).frame(width: 16)
                Text(action.title).foregroundStyle(Theme.text).lineLimit(1)
                Spacer()
            }
            .disabled(!action.enabled)
            .opacity(action.enabled ? 1 : 0.5)
        }
    }
}

/// An option's title, with its subtitle under it in a smaller face.
private struct OptionTitle: View {
    let option: SettingsOption

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(option.title).foregroundStyle(Theme.text)
            if let subtitle = option.subtitle {
                Text(subtitle).font(Theme.meta).foregroundStyle(Theme.tertiary)
            }
        }
        .lineLimit(1)
        .truncationMode(.middle)
    }
}

/// A section's heading in a menu, with a hint on the right.
struct MenuHeading: View {
    let title: String
    var hint: String?

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
            Text(title).font(Theme.caption)
            Spacer(minLength: 0)
            if let hint { Text(hint).font(Theme.meta).lineLimit(1) }
        }
        .foregroundStyle(Theme.tertiary)
        .padding(.horizontal, Space.p8)
        .padding(.top, Space.p8)
        .padding(.bottom, Space.p4)
    }
}

/// A row of a menu: highlighted under the pointer or the arrow keys.
struct MenuRow<Content: View>: View {
    let entry: ModelMenu.Entry
    @Binding var highlighted: ModelMenu.Entry?
    let pick: (ModelMenu.Entry) -> Void
    @ViewBuilder var content: Content
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        Button { pick(entry) } label: {
            HStack(spacing: Space.p8) { content }
                .font(Theme.body)
                .padding(.horizontal, Space.p8)
                .padding(.vertical, Space.p4)
                .frame(minHeight: ControlHeight.md)
                .background(enabled && highlighted == entry ? Theme.hover : .clear, in: .rect(cornerRadius: Radius.sm))
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .onHover { if $0 && enabled { highlighted = entry } }
        .id(entry)
    }
}

private struct MenuDivider: View {
    var body: some View {
        Rectangle().fill(Theme.stroke).frame(height: 1).padding(.vertical, Space.p4)
    }
}

private struct Checkmark: View {
    let shown: Bool

    var body: some View {
        Image(systemName: "checkmark")
            .font(.caption.weight(.bold))
            .foregroundStyle(Theme.text)
            .opacity(shown ? 1 : 0)
            .frame(width: 14)
    }
}

/// How much of an account's busiest window is used, as a short bar that warms as it fills.
struct UsageMeter: View {
    let percent: Double

    var body: some View {
        Capsule().fill(Theme.stroke)
            .frame(width: 28, height: 4)
            .overlay(alignment: .leading) {
                Capsule().fill(percent >= 90 ? Theme.failure : percent >= 70 ? Theme.attention : Theme.secondary)
                    .frame(width: 28 * min(max(percent, 0), 100) / 100)
            }
    }
}

/// A footer item under the composer: an icon, the current option and a chevron, opening the
/// section's rows in a popover; a spinner for the icon while `busy`.
struct FooterMenu: View {
    let section: SettingsSection
    let text: String
    var help: String?
    var busy = false
    @State private var open = false
    @State private var hovering = false
    @State private var highlighted: ModelMenu.Entry?
    @State private var expanded: SettingsOption.ID?

    var body: some View {
        Button { open.toggle() } label: {
            HStack(spacing: Space.p4) {
                if busy {
                    ProgressView().controlSize(.mini).tint(Theme.secondary)
                } else {
                    Image(systemName: section.kind.symbol)
                }
                Text(text).lineLimit(1)
                Image(systemName: "chevron.down").font(.caption2)
            }
            .foregroundStyle(open || hovering ? Theme.secondary : Theme.tertiary)
            .contentShape(.rect)
            .hitTarget()
        }
        .buttonStyle(.plain)
        // Truncates rather than widening the footer past a phone's width.
        .fixedSize(horizontal: false, vertical: true)
        .onHover { hovering = $0 }
        .help(help ?? section.kind.rawValue)
        .popover(isPresented: $open, arrowEdge: .bottom) {
            VStack(alignment: .leading, spacing: 1) {
                SettingsSectionRows(section: section, highlighted: $highlighted, expanded: $expanded) { entry in
                    if section.opens(entry), case .option(_, let id) = entry {
                        expanded = expanded == id ? nil : id
                        return
                    }
                    open = false
                    section.perform(entry)
                }
            }
            .padding(Space.p4)
            .frame(width: 300)
            .layer(.sheet)
            .presentationCompactAdaptation(.popover)
        }
    }
}
