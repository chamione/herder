import Foundation
import Herder
@testable import HerderKit
import Testing

/// A machine's hub work, as the fake answers for it: it records what it is sent and keeps the
/// settings it is given unless `refusal` is set.
@MainActor final class FakeHubWorkHost {
    var sent: [CommandBody] = []
    var settings = HubWorkSettings(maxPermission: .fullAccess)
    var refusal: String?

    func model() -> MachineHubWork {
        MachineHubWork { [self] command in
            sent.append(command)
            switch command {
            case .setHubWork(let new):
                if let refusal { throw HerderError.Rejected(info: ErrorInfo(code: .badRequest, message: refusal)) }
                settings = new
            default:
                break
            }
            return .hubWork(settings: settings)
        }
    }
}

@MainActor
struct HubWorkTests {
    @Test func reloadReadsHowTheMachineTakesHubWork() async {
        let host = FakeHubWorkHost()
        let work = host.model()
        await work.reload()
        guard case .loaded(let settings) = work.settings else {
            Issue.record("not loaded")
            return
        }
        #expect(settings == HubWorkSettings(maxPermission: .fullAccess))
        #expect(host.sent == [.getHubWork])
    }

    @Test func loweringTheHighestPermissionGoesToTheMachine() async throws {
        let host = FakeHubWorkHost()
        let work = host.model()
        await work.reload()
        let lower = HubWorkSettings(maxPermission: .autoEdit)
        try await work.apply(lower)
        #expect(host.sent.last == .setHubWork(settings: lower))
        guard case .loaded(let settings) = work.settings else {
            Issue.record("not loaded")
            return
        }
        #expect(settings == lower)
    }

    @Test func markingTheMachine247KeepsItsHighestPermission() async throws {
        let host = FakeHubWorkHost()
        host.settings = HubWorkSettings(maxPermission: .autoEdit)
        let work = host.model()
        await work.reload()
        guard case .loaded(var settings) = work.settings else {
            Issue.record("not loaded")
            return
        }
        #expect(!settings.alwaysOn)
        settings.alwaysOn = true
        try await work.apply(settings)
        #expect(host.sent.last == .setHubWork(settings: HubWorkSettings(maxPermission: .autoEdit, alwaysOn: true)))
    }

    @Test func aRefusedChangeGoesBackToWhatTheMachineHas() async {
        let host = FakeHubWorkHost()
        host.refusal = "cannot write daemon.toml"
        let work = host.model()
        await work.reload()
        await #expect(throws: (any Error).self) {
            try await work.apply(HubWorkSettings(maxPermission: .ask))
        }
        guard case .loaded(let settings) = work.settings else {
            Issue.record("not loaded")
            return
        }
        #expect(settings.maxPermission == .fullAccess)
    }
}
