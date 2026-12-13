import Herder
import SwiftUI

// What a machine lacks to get a project's code (`Machine.needs`), as its daemon checks every
// minute, and as a clone refused for it says (`needs_developer_tools`, `needs_github`): one
// plain line with its fix, on the machine's page and in a draft that could not start, with
// the machine's own words behind Details.

extension HostNeed {
    /// "MacBookAir needs Apple’s developer tools to get this project", or "… projects" on
    /// the machine's page.
    func title(on machine: String, project: Bool = false) -> String {
        let what = project ? "this project" : "projects"
        return switch self {
        case .developerTools: "\(machine) needs Apple’s developer tools to get \(what)"
        case .git: "\(machine) needs git to get \(what)"
        case .github: "\(machine) can’t reach GitHub with SSH"
        }
    }

    /// The fix, in a line: what Install does, then what is left to do there once asked.
    func fix(on machine: String, asked: Bool) -> String {
        switch self {
        case .developerTools where asked: "Finish the installer on \(machine), then try again."
        case .developerTools: "Install opens Apple’s installer on \(machine)."
        case .git: "Install git on \(machine) with its package manager, then try again."
        case .github:
            "Public projects still clone over HTTPS. For a private one, run gh auth login on \(machine), "
                + "or add its SSH key to GitHub."
        }
    }

    /// The need a clone on `machine` was refused for, if that is why `error` failed.
    static func of(_ error: any Error, on machine: Machine?) -> HostNeed? {
        guard case .Rejected(let info)? = error as? HerderError else { return nil }
        switch info.code {
        case .needsDeveloperTools: return machine?.needs.contains(.git) == true ? .git : .developerTools
        case .needsGithub: return .github
        default: return nil
        }
    }
}

extension Fleet {
    /// Asks `hostId`, a Mac, to install Apple's developer tools: Apple's installer shows there,
    /// for someone there to finish. `developerToolsAsked` keeps that it was, so the need's
    /// line says to finish it there.
    func installDeveloperTools(on hostId: HostId) {
        Task {
            do {
                _ = try await client.send(hostId: hostId, command: .installDeveloperTools)
                developerToolsAsked.insert(hostId)
            } catch HerderError.Rejected(let info) where info.code == .conflict {
                // Installed meanwhile: the machine's next check clears the need.
                developerToolsAsked.insert(hostId)
            } catch {
                let name = machines.first { $0.hostId == hostId }?.name ?? hostId
                toast = .failure("Couldn’t open Apple’s installer on \(name)", error)
            }
        }
    }
}

/// A need's fix beside it: **Install** for Apple's developer tools, for an owner of a machine
/// that is connected, again if the installer was closed unfinished; nothing for the rest,
/// whose line says what to do.
struct HostNeedFix: View {
    let fleet: Fleet
    let machine: Machine
    let need: HostNeed
    var primary = true

    var body: some View {
        if need == .developerTools {
            Button("Install") { fleet.installDeveloperTools(on: machine.hostId) }
                .buttonStyle(HerderButtonStyle(primary ? .primary : .secondary))
                .controlSize(.small)
                .disabled(machine.role != .owner || machine.connection != .connected)
        }
    }
}
