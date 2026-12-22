import Foundation
import Herder
@testable import HerderKit
import Testing

/// Made-up jobs on home-hub, the same as the Linux app's `jobs::fixtures`: a nightly job with
/// a run going and one run of each outcome, a paused weekly one, and a one-shot that ran.
enum JobFixtures {
    static func run(_ id: String, _ job: String, fired: String, _ state: RunState, host: HostId? = nil,
                    ended: String? = nil, message: String? = nil) -> ScheduleRun {
        ScheduleRun(runId: id, runFor: .job(job), firedAt: fired, state: state, hostId: host,
                    sessionId: host.map { _ in "s-\(id)" }, leaseUntil: nil, endedAt: ended, message: message)
    }

    static let runs: [ScheduleRun] = [
        run("r5", "j-nightly", fired: "2026-12-17T01:00:00Z", .running, host: "trash-can-01"),
        run("r4", "j-nightly", fired: "2026-12-16T01:00:00Z", .done, host: "work-mbp", ended: "2026-12-16T01:42:00Z"),
        run("r3", "j-nightly", fired: "2026-12-15T01:00:00Z", .failed, host: "trash-can-01", ended: "2026-12-15T01:05:00Z",
            message: "cargo test failed in herder-daemon"),
        run("r2", "j-nightly", fired: "2026-12-14T01:00:00Z", .missed, ended: "2026-12-14T13:00:00Z"),
        run("r1", "j-nightly", fired: "2026-12-13T01:00:00Z", .skipped, ended: "2026-12-13T01:00:00Z"),
    ]

    static func spec(_ name: String, _ when: ScheduleTime, provider: Provider? = nil, needs: [Need] = []) -> ScheduleSpec {
        ScheduleSpec(name: name, prompt: "Find improvements and fixes in herder and open a PR for each one. Fixes to the Apple apps go to a Mac as children.",
                     when: when, timezone: "Europe/Vilnius", projectId: "herder", provider: provider, model: nil,
                     needs: needs, deadlineSecs: 12 * 3600)
    }

    static func job(_ id: ScheduleId, _ spec: ScheduleSpec, paused: Bool = false, next: String? = nil,
                    last: ScheduleRun?) -> ScheduleSummary {
        ScheduleSummary(schedule: Schedule(scheduleId: id, spec: spec, paused: paused, createdBy: "u-owner",
                                           createdAt: "2026-12-01T09:00:00Z"),
                        nextFire: next, lastRun: last)
    }

    static let jobs: [ScheduleSummary] = [
        job("j-deps", spec("Update dependencies", .cron("0 9 * * 1")), paused: true,
            last: run("w1", "j-deps", fired: "2026-12-14T07:00:00Z", .done, host: "trash-can-01", ended: "2026-12-14T07:20:00Z")),
        job("j-nightly", spec("Nightly fixes", .cron("0 3 * * *"), provider: "claude", needs: [.macos]),
            next: "2026-12-18T01:00:00Z", last: runs[0]),
        job("j-release", spec("Cut the 0.30 release", .at("2026-12-16T08:00:00Z")),
            last: run("o1", "j-release", fired: "2026-12-16T08:00:00Z", .done, host: "trash-can-01", ended: "2026-12-16T08:31:00Z")),
    ]

    /// A hub that answers from the fixtures and records what it was sent. Scheduled jobs is
    /// on unless `enabled` says otherwise.
    @MainActor final class Hub {
        var sent: [CommandBody] = []
        var integration: ScheduledJobs

        init(enabled: Bool = true) {
            integration = ScheduledJobs(enabled: enabled)
        }

        func model() -> HubJobs {
            HubJobs(hub: "h-hub") { [self] command in
                sent.append(command)
                switch command {
                case .getScheduledJobs: return .scheduledJobs(integration: integration)
                case .setScheduledJobs(let enabled):
                    integration = ScheduledJobs(enabled: enabled)
                    return .scheduledJobs(integration: integration)
                case .listSchedules: return .schedules(schedules: JobFixtures.jobs)
                case .getSchedule(let id):
                    let job = JobFixtures.jobs.first { $0.schedule.scheduleId == id }!
                    return .schedule(schedule: job, runs: id == "j-nightly" ? JobFixtures.runs : [job.lastRun].compactMap(\.self))
                case .runSchedule: return .scheduleRun(run: JobFixtures.runs[0])
                case .pauseSchedule, .editSchedule, .addSchedule:
                    return .schedule(schedule: JobFixtures.jobs[1], runs: [])
                default: return .applied
                }
            }
        }
    }
}

struct JobsTests {
    @Test func cronReadsInWords() {
        #expect(JobWords.cron("0 3 * * *") == "Every day at 03:00")
        #expect(JobWords.cron("30 9 * * 1-5") == "Weekdays at 09:30")
        #expect(JobWords.cron("0 9 * * 1") == "Every Monday at 09:00")
        #expect(JobWords.cron("*/15 * * * *") == "Every 15 minutes")
        #expect(JobWords.cron("5 * * * *") == "Every hour at :05")
        #expect(JobWords.cron("0 6 1 * *") == "Monthly on day 1 at 06:00")
        #expect(JobWords.cron("0 6 1 1 *") == "Cron 0 6 1 1 *")
    }

    @Test func aOneShotReadsInItsTimezone() {
        #expect(JobWords.when(JobFixtures.spec("x", .at("2026-12-24T07:00:00Z")))
            == "Once, 24 Dec 2026, 09:00 · Europe/Vilnius")
    }

    @Test func aPausedJobSaysSoInsteadOfItsNextRun() {
        let now = Timestamp.date("2026-12-17T10:00:00Z")!
        #expect(JobWords.next(JobFixtures.jobs[1], now: now) == "Next in 15 h (18 Dec 2026, 03:00)")
        #expect(JobWords.next(JobFixtures.jobs[0], now: now) == "Paused")
    }

    @Test func theFormMakesASpecOrSaysWhatToFix() throws {
        var form = JobForm(project: "herder")
        form.name = "Nightly fixes"
        form.prompt = "Open a PR for each fix."
        form.cron = "0  3 * * *"
        form.timezone = "Europe/Vilnius"
        let spec = try form.spec().get()
        #expect(spec.when == .cron("0 3 * * *"))
        #expect(spec.model == nil)
        #expect(try JobForm(spec).spec().get() == spec)
        var once = form
        once.repeats = false
        once.at = "2026-12-24 09:00"
        guard case .at(let at) = try once.spec().get().when else {
            Issue.record("a one-shot spec fires at a time")
            return
        }
        #expect(Timestamp.date(at) == Timestamp.date("2026-12-24T07:00:00Z"))
        var shortCron = form
        shortCron.cron = "0 3 * *"
        var noName = form
        noName.name = " "
        var badZone = form
        badZone.timezone = "Mars/Olympus"
        var noProject = form
        noProject.project = nil
        let broken: [JobForm] = [shortCron, noName, badZone, noProject]
        for form in broken {
            #expect((try? form.spec().get()) == nil)
        }
    }

    @MainActor @Test func turningScheduledJobsOnAndOffGoesToTheHub() async throws {
        let hub = JobFixtures.Hub(enabled: false)
        let jobs = hub.model()
        await jobs.reloadIntegration()
        guard case .loaded(let off) = jobs.integration else { Issue.record("not read"); return }
        #expect(!off.enabled)
        try await jobs.setIntegration(enabled: true)
        #expect(hub.sent.contains(.setScheduledJobs(enabled: true)))
        guard case .loaded(let on) = jobs.integration else { Issue.record("not read"); return }
        #expect(on.enabled)
        guard case .loaded = jobs.jobs else { Issue.record("the jobs are asked once it is on"); return }
        try await jobs.setIntegration(enabled: false)
        #expect(hub.sent.last == .setScheduledJobs(enabled: false))
    }

    @Test func integrationsSaysHowScheduledJobsStands() {
        #expect(IntegrationStatus.jobs([]).text == "Needs a hub")
        let off = IntegrationStatus.jobs([.off])
        #expect(off.text == "Off" && off.setUp)
        #expect(IntegrationStatus.jobs([.off, .on]).text == "On")
        #expect(IntegrationStatus.jobs([.on, .on]).text == "On for 2 hubs")
    }

    @MainActor @Test func anOwnersActionsGoToTheHub() async throws {
        let hub = JobFixtures.Hub()
        let jobs = hub.model()
        await jobs.reload()
        guard case .loaded(let list) = jobs.jobs else { Issue.record("no jobs"); return }
        #expect(list.map(\.schedule.spec.name) == ["Update dependencies", "Nightly fixes", "Cut the 0.30 release"])
        try await jobs.setPaused("j-nightly", true)
        try await jobs.runNow("j-nightly")
        try await jobs.delete("j-nightly")
        #expect(hub.sent.contains(.pauseSchedule(scheduleId: "j-nightly", paused: true)))
        #expect(hub.sent.contains(.runSchedule(scheduleId: "j-nightly")))
        #expect(hub.sent.contains(.deleteSchedule(scheduleId: "j-nightly")))
    }
}
