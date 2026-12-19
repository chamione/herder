import Foundation
import Herder
import Observation

/// A hub's scheduled jobs (`docs/specs/scheduled-jobs.md`): the list with each job's next run
/// and latest run, and the open job with its run history. Owners change them; each change goes
/// to the hub, then what is shown is asked again. The pages ask again every 15 seconds while
/// open, as the hub's live list is not kept by the client yet.
@MainActor @Observable
final class HubJobs {
    typealias Send = @MainActor (CommandBody) async throws -> CommandResult

    let hub: HostId
    private let send: Send
    private(set) var jobs: Load<[ScheduleSummary]> = .asking
    /// The open job and its runs, newest first, by its id.
    private(set) var job: [ScheduleId: Load<(summary: ScheduleSummary, runs: [ScheduleRun])>] = [:]
    /// The hub's Scheduled jobs integration: whether it is on, and its owners' machines with
    /// which of them run its work.
    private(set) var integration: Load<ScheduledJobs> = .asking

    init(hub: HostId, send: @escaping Send) {
        self.hub = hub
        self.send = send
    }

    /// The jobs of `hub`, sent through `fleet`.
    convenience init(fleet: Fleet, hub: HostId) {
        let client = fleet.client
        self.init(hub: hub) { try await client.send(hostId: hub, command: $0) }
    }

    /// Asks the hub for its jobs.
    func reload() async {
        do {
            guard case .schedules(let schedules) = try await send(.listSchedules) else {
                throw HerderError.Local(detail: "the hub did not list its jobs")
            }
            jobs = .loaded(schedules)
        } catch {
            jobs = .failed(describe(error))
        }
    }

    /// Asks the hub for the job `id` and its runs.
    func reload(_ id: ScheduleId) async {
        do {
            guard case .schedule(let summary, let runs) = try await send(.getSchedule(scheduleId: id)) else {
                throw HerderError.Local(detail: "the hub did not send the job")
            }
            job[id] = .loaded((summary, runs))
        } catch {
            job[id] = .failed(describe(error))
        }
    }

    func add(_ spec: ScheduleSpec) async throws {
        _ = try await send(.addSchedule(spec: spec))
        await reload()
    }

    func edit(_ id: ScheduleId, _ spec: ScheduleSpec) async throws {
        try await change(id, .editSchedule(scheduleId: id, spec: spec))
    }

    func setPaused(_ id: ScheduleId, _ paused: Bool) async throws {
        try await change(id, .pauseSchedule(scheduleId: id, paused: paused))
    }

    func runNow(_ id: ScheduleId) async throws {
        try await change(id, .runSchedule(scheduleId: id))
    }

    func delete(_ id: ScheduleId) async throws {
        _ = try await send(.deleteSchedule(scheduleId: id))
        job[id] = nil
        await reload()
    }

    /// Asks the hub how its Scheduled jobs integration stands; a failure shows only while
    /// nothing is known.
    func reloadIntegration() async {
        do {
            integration = .loaded(try await integrationAnswer(.getScheduledJobs))
        } catch {
            if case .loaded = integration { return }
            integration = .failed(describe(error))
        }
    }

    /// Turns the integration on or off, with `hosts` the machines that run its work.
    func setIntegration(enabled: Bool, hosts: [HostId]) async throws {
        integration = .loaded(try await integrationAnswer(.setScheduledJobs(enabled: enabled, hosts: hosts)))
        if enabled { await reload() }
    }

    /// Ticks or unticks `host`, keeping the integration as it is otherwise.
    func setAllowed(_ host: HostId, _ allowed: Bool) async throws {
        guard case .loaded(let now) = integration else { return }
        var hosts = now.machines.filter(\.allowed).map(\.hostId).filter { $0 != host }
        if allowed { hosts.append(host) }
        // The jobs stay as they are: only who runs them changed.
        integration = .loaded(try await integrationAnswer(.setScheduledJobs(enabled: now.enabled, hosts: hosts)))
    }

    private func integrationAnswer(_ command: CommandBody) async throws -> ScheduledJobs {
        guard case .scheduledJobs(let integration) = try await send(command) else {
            throw HerderError.Local(detail: "the hub did not say how Scheduled jobs stands")
        }
        return integration
    }

    private func change(_ id: ScheduleId, _ command: CommandBody) async throws {
        _ = try await send(command)
        await reload(id)
        await reload()
    }
}

/// How the Jobs pages say a job and its runs, the same words as the Linux app's `jobs.rs`.
enum JobWords {
    private static let days = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]

    /// A cron expression in words, read in the job's timezone: "Every day at 03:00",
    /// "Weekdays at 09:30", "Every 15 minutes". One it cannot say plainly is shown as it is.
    static func cron(_ expr: String) -> String {
        let fields = expr.split(whereSeparator: \.isWhitespace).map(String.init)
        let plain = "Cron \(fields.joined(separator: " "))"
        guard fields.count == 5, fields[3] == "*" else { return plain }
        let (minute, hour, dom, dow) = (fields[0], fields[1], fields[2], fields[4])
        func number(_ field: String, _ max: Int) -> Int? {
            guard field.allSatisfy(\.isNumber), let n = Int(field), n <= max else { return nil }
            return n
        }
        if hour == "*" && dom == "*" && dow == "*" {
            if minute == "*" { return "Every minute" }
            if minute.hasPrefix("*/"), let step = number(String(minute.dropFirst(2)), 59) {
                return step == 1 ? "Every minute" : "Every \(step) minutes"
            }
            if let m = number(minute, 59) { return "Every hour at :" + String(format: "%02d", m) }
            return plain
        }
        guard let m = number(minute, 59), let h = number(hour, 23) else { return plain }
        let at = String(format: "%02d:%02d", h, m)
        switch (dom, dow) {
        case ("*", "*"): return "Every day at \(at)"
        case ("*", "1-5"): return "Weekdays at \(at)"
        case ("*", "0,6"), ("*", "6,0"), ("*", "6-7"), ("*", "6,7"): return "Weekends at \(at)"
        case ("*", let list):
            let names = list.split(separator: ",").map { number(String($0), 7).map { days[$0 % 7] } }
            guard !names.isEmpty, names.allSatisfy({ $0 != nil }) else { return plain }
            let found = names.compactMap(\.self)
            if found.count == 1 { return "Every \(found[0]) at \(at)" }
            return "\(ListFormatter.localizedString(byJoining: found.map { $0 + "s" })) at \(at)"
        case (let day, "*"):
            guard let day = number(day, 31), day > 0 else { return plain }
            return "Monthly on day \(day) at \(at)"
        default:
            return plain
        }
    }

    /// `date` in `timezone`: "17 Dec 2026, 03:00". In UTC when the timezone is unknown.
    static func local(_ date: Date, timezone: String) -> String {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_GB")
        formatter.timeZone = TimeZone(identifier: timezone) ?? TimeZone(identifier: "UTC")
        formatter.dateFormat = "d MMM yyyy, HH:mm"
        return formatter.string(from: date)
    }

    static func local(_ timestamp: String, timezone: String) -> String {
        Timestamp.date(timestamp).map { local($0, timezone: timezone) } ?? timestamp
    }

    /// When a job fires, with its timezone: "Every day at 03:00 · Europe/Vilnius".
    static func when(_ spec: ScheduleSpec) -> String {
        switch spec.when {
        case .cron(let expr): "\(cron(expr)) · \(spec.timezone)"
        case .at(let at): "Once, \(local(at, timezone: spec.timezone)) · \(spec.timezone)"
        }
    }

    /// "in 5 h".
    static func until(_ date: Date, now: Date) -> String {
        let seconds = max(0, Int(date.timeIntervalSince(now)))
        switch seconds {
        case ..<60: return "in under a minute"
        case ..<3600: return "in \(seconds / 60) min"
        case ..<86400: return "in \(seconds / 3600) h"
        default: return "in \(seconds / 86400) d"
        }
    }

    /// What the list and page say of a job's next run.
    static func next(_ job: ScheduleSummary, now: Date) -> String {
        if job.schedule.paused { return "Paused" }
        guard let next = job.nextFire, let date = Timestamp.date(next) else { return "No run ahead" }
        return "Next \(until(date, now: now)) (\(local(date, timezone: job.schedule.spec.timezone)))"
    }

    /// A run's outcome, and the tone of its dot.
    static func outcome(_ state: RunState) -> (text: String, tone: Tone) {
        switch state {
        case .pending: ("Waiting for a machine", .info)
        case .running: ("Running", .info)
        case .done: ("Done", .success)
        case .failed: ("Failed", .danger)
        case .skipped: ("Skipped: the previous run was still going", .warning)
        case .missed: ("Missed: no machine took it in time", .warning)
        }
    }

    /// "3 min", "6 h", as a span is said.
    static func span(_ seconds: Int) -> String {
        switch seconds {
        case ..<60: "1 min"
        case ..<3600: "\(seconds / 60) min"
        case ..<86400: "\(seconds / 3600) h"
        default: "\(seconds / 86400) d"
        }
    }

    /// What a machine may need, in the sheet's order, with its name.
    static let needs: [(need: Need, name: String)] = [(.macos, "macOS"), (.linux, "Linux"), (.xcode, "Xcode")]

    /// The providers a job may pick.
    static let providers: [Provider] = ["claude", "codex", "cursor", "gemini", "grok", "opencode"]
}

/// What the create and edit sheet holds, as typed.
struct JobForm: Equatable {
    var name = ""
    var prompt = ""
    var project: ProjectId?
    /// Whether it repeats on `cron`, else fires once at `at`.
    var repeats = true
    var cron = "0 3 * * *"
    /// "2026-12-24 09:00", in `timezone`.
    var at = ""
    var timezone = TimeZone.current.identifier
    var provider: Provider?
    var model = ""
    var needs: [Need] = []
    var deadlineSecs: UInt64 = 12 * 60 * 60

    init(project: ProjectId?) {
        self.project = project
    }

    /// The job as it is, to edit.
    init(_ spec: ScheduleSpec) {
        name = spec.name
        prompt = spec.prompt
        project = spec.projectId
        switch spec.when {
        case .cron(let expr):
            repeats = true
            cron = expr
        case .at(let at):
            repeats = false
            cron = ""
            self.at = Timestamp.date(at).map { Self.format($0, timezone: spec.timezone) } ?? ""
        }
        timezone = spec.timezone
        provider = spec.provider
        model = spec.model ?? ""
        needs = spec.needs
        deadlineSecs = spec.deadlineSecs
    }

    private static func formatter(_ timezone: String) -> DateFormatter {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(identifier: timezone)
        formatter.dateFormat = "yyyy-MM-dd HH:mm"
        return formatter
    }

    static func format(_ date: Date, timezone: String) -> String {
        formatter(timezone).string(from: date)
    }

    /// The job's spec, or what to fix first.
    func spec() -> Result<ScheduleSpec, HerderError> {
        func problem(_ text: String) -> Result<ScheduleSpec, HerderError> { .failure(.Local(detail: text)) }
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty || name.contains("\n") { return problem("Give the job a name, on one line.") }
        let prompt = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        if prompt.isEmpty { return problem("Write the prompt each run starts with.") }
        guard let project else { return problem("Pick the project each run works on.") }
        let timezone = timezone.trimmingCharacters(in: .whitespaces)
        guard TimeZone(identifier: timezone) != nil else {
            return problem("“\(timezone)” is not a timezone herder knows. Use an IANA name, such as Europe/Vilnius.")
        }
        let when: ScheduleTime
        if repeats {
            let fields = cron.split(whereSeparator: \.isWhitespace)
            guard fields.count == 5 else {
                return problem("A schedule is 5 fields: minute, hour, day of month, month, day of week, such as 0 3 * * * for every day at 03:00.")
            }
            when = .cron(fields.joined(separator: " "))
        } else {
            guard let date = Self.formatter(timezone).date(from: at.trimmingCharacters(in: .whitespaces)) else {
                return problem("Give the time as 2026-12-24 09:00.")
            }
            when = .at(date.ISO8601Format())
        }
        let model = model.trimmingCharacters(in: .whitespaces)
        return .success(ScheduleSpec(name: name, prompt: prompt, when: when, timezone: timezone, projectId: project,
                                     provider: provider, model: model.isEmpty ? nil : model, needs: needs,
                                     deadlineSecs: deadlineSecs))
    }
}
