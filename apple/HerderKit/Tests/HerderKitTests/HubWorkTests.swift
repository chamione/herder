import Foundation
import Herder
@testable import HerderKit
import Testing

/// A machine's hub work, as the fake answers for it: it records what it is sent and keeps the
/// settings it is given unless `refusal` is set.
@MainActor final class FakeHubWorkHost {
    var sent: [CommandBody] = []
    var settings = HubWorkSettings(run: true, maxPermission: .fullAccess)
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
        #expect(settings == HubWorkSettings(run: true, maxPermission: .fullAccess))
        #expect(host.sent == [.getHubWork])
    }

    @Test func turningRunWorkFromHubOffGoesToTheMachine() async throws {
        let host = FakeHubWorkHost()
        let work = host.model()
        await work.reload()
        let off = HubWorkSettings(run: false, maxPermission: .autoEdit)
        try await work.apply(off)
        #expect(host.sent.last == .setHubWork(settings: off))
        guard case .loaded(let settings) = work.settings else {
            Issue.record("not loaded")
            return
        }
        #expect(settings == off)
    }

    @Test func aRefusedChangeGoesBackToWhatTheMachineHas() async {
        let host = FakeHubWorkHost()
        host.refusal = "cannot write daemon.toml"
        let work = host.model()
        await work.reload()
        await #expect(throws: (any Error).self) {
            try await work.apply(HubWorkSettings(run: false, maxPermission: .ask))
        }
        guard case .loaded(let settings) = work.settings else {
            Issue.record("not loaded")
            return
        }
        #expect(settings.run)
        #expect(settings.maxPermission == .fullAccess)
    }
}
