import Herder

/// The models the model menu offers per provider, by their CLI names, with the default a new
/// session starts on. Models a machine has used are offered too.
enum ModelCatalog {
    struct Model: Hashable {
        let id: String
        let name: String
        /// A few words on when to pick it, where that helps.
        var detail: String?
    }

    /// The providers herder knows, in the order the menu lists them.
    static let knownProviders: [Provider] = ["claude", "codex", "gemini", "cursor", "grok", "opencode"]

    /// The catalog bundled with herder, shared with the TUI and Linux through the client core.
    private static let bundled = providerCatalog()

    /// A provider's bundled models, for a machine whose daemon serves none.
    static func models(_ provider: Provider) -> [Model] {
        bundled.first { $0.provider == provider }?.models.map {
            Model(id: $0.id, name: $0.name, detail: $0.detail)
        } ?? []
    }

    /// The models a machine's daemon serves for a provider from its live catalog, else the
    /// bundled ones.
    static func models(_ provider: Provider, served: [ProviderModel]) -> [Model] {
        served.isEmpty ? models(provider) : served.map { Model(id: $0.id, name: $0.name, detail: $0.detail) }
    }

    /// The model new sessions of a provider start on; `""` is the provider's own default.
    /// Claude's is `opus`, its CLI's alias for the newest Opus.
    static func defaultModel(_ provider: Provider) -> String {
        bundled.first { $0.provider == provider }?.defaultModel ?? ""
    }

    /// A model's name for the menu: the catalog's, else a Claude model's name read from its id
    /// ("claude-opus-4-5" is "Claude Opus 4.5"), else its id.
    static func name(_ id: String, provider: Provider?) -> String {
        if id.isEmpty { return "\(providerName(provider ?? "")) default" }
        return models(provider ?? "").first { $0.id == id }?.name ?? claudeName(id) ?? id
    }

    /// "claude-<family>-<major>[-<minor>][-<date>]" as people write it, as the catalog names
    /// the current ones; nil for any other id.
    private static func claudeName(_ id: String) -> String? {
        var parts = id.split(separator: "-").map(String.init)
        guard parts.count >= 3, parts[0] == "claude", ["opus", "sonnet", "haiku", "fable"].contains(parts[1]) else {
            return nil
        }
        if let last = parts.last, last.count == 8, last.allSatisfy(\.isNumber) { parts.removeLast() }
        let version = parts.dropFirst(2)
        guard (1...2).contains(version.count), version.allSatisfy({ !$0.isEmpty && $0.allSatisfy(\.isNumber) }) else {
            return nil
        }
        return "Claude \(parts[1].capitalized) \(version.joined(separator: "."))"
    }

    /// A model's name beside its provider's logo, as the composer shows it: without the
    /// provider's name it would repeat ("Opus 5.5", "Default").
    static func shortName(_ id: String, provider: Provider?) -> String {
        let full = name(id, provider: provider)
        let prefix = providerName(provider ?? "") + " "
        guard full.hasPrefix(prefix), full.count > prefix.count else { return full }
        let rest = full.dropFirst(prefix.count)
        return rest.prefix(1).uppercased() + rest.dropFirst()
    }

    /// A provider's name as people write it.
    static func providerName(_ provider: Provider) -> String {
        switch provider {
        case "claude": "Claude"
        case "codex": "Codex"
        case "gemini": "Gemini"
        case "cursor": "Cursor"
        case "grok": "Grok"
        case "opencode": "OpenCode"
        default: provider.prefix(1).uppercased() + provider.dropFirst()
        }
    }

    /// A provider's models in the menu.
    struct Group: Hashable, Identifiable {
        let provider: Provider
        let models: [Model]
        var id: Provider { provider }
    }

    /// One entry of the menu: a model of a provider.
    struct Choice: Hashable {
        let provider: Provider
        let model: String
    }

    /// The menu's groups: one per provider, known providers first, each with the models the
    /// machine serves (else the bundled catalog's), then the ones used with it, then the one in
    /// use. The provider's default comes last where asked for, and always for a provider the
    /// catalog has no models for.
    static func groups(
        providers: [Provider], current: Choice?, used: [Provider: [String]], offersDefault: Bool,
        served: [Provider: [ProviderModel]] = [:]
    ) -> [Group] {
        let ordered = Array(Set(providers)).sorted { a, b in
            let (i, j) = (knownProviders.firstIndex(of: a) ?? .max, knownProviders.firstIndex(of: b) ?? .max)
            return i == j ? a < b : i < j
        }
        return ordered.map { provider in
            var models = models(provider, served: served[provider] ?? [])
            var extra = used[provider] ?? []
            if let current, current.provider == provider { extra.append(current.model) }
            for id in extra where !id.isEmpty && !models.contains(where: { $0.id == id }) {
                models.append(Model(id: id, name: id))
            }
            if offersDefault || models.isEmpty || current == Choice(provider: provider, model: "") {
                models.append(Model(id: "", name: name("", provider: provider)))
            }
            return Group(provider: provider, models: models)
        }
    }

    /// The groups with only the models whose name, id, detail or provider has every word of
    /// the query; groups left empty drop out.
    static func filter(_ groups: [Group], _ query: String) -> [Group] {
        let words = query.lowercased().split(separator: " ")
        guard !words.isEmpty else { return groups }
        return groups.compactMap { group in
            let models = group.models.filter { model in
                let haystack = [model.name, model.id, model.detail ?? "", providerName(group.provider)]
                    .joined(separator: " ").lowercased()
                return words.allSatisfy { haystack.contains($0) }
            }
            return models.isEmpty ? nil : Group(provider: group.provider, models: models)
        }
    }
}
