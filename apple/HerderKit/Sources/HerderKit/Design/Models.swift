import Foundation
import Herder

/// A session's state as the user sees it: the TUI's statuses, with a pending approval or
/// question folded into `needsYou`, and an idle session this device has not opened since its
/// turn finished `done` (`DoneSessions`).
enum SessionState: Hashable {
    case running, waiting, needsYou, idle, done, error, archived, moved

    var label: String {
        switch self {
        case .running: "Running"
        case .waiting: "Waiting for capacity"
        case .needsYou: "Needs you"
        case .idle: "Idle"
        case .done: "Done"
        case .error: "Error"
        case .archived: "Archived"
        case .moved: "Moved"
        }
    }

    /// Whether the machine takes a new title: archived and moved sessions are read-only.
    var renamable: Bool { self != .archived && self != .moved }
}

/// One row of a session list.
struct SessionSummary: Hashable, Identifiable {
    var id: SessionKey { key }
    let key: SessionKey
    let title: String
    let project: String
    /// The project's id, for its icon; `nil` until the machine has seen its repository.
    var projectId: String?
    let branch: String
    var worktree = ""
    /// The machine it runs on: the machine's name, or for a hub the host's.
    let machine: String
    var machineOffline = false
    /// Listed from a hub's copy: this device has no connection to the host it runs on.
    var fromHub = false
    let state: SessionState
    let activity: String
    let age: String
    /// When it last did something; `nil` until its events have loaded.
    var updatedAt: Date?
    var prs: [PullRequest] = []
    var depth = 0
    var children = 0
    var childrenNeedYou = 0
    /// The provider's own agents to list under it (`NativeAgent.listed`).
    var agents: [NativeAgent] = []
    /// The chat threads linked to it, in the order they were linked.
    var threads: [ThreadLink] = []
    /// The bot that started it; `nil` for one started from the apps or by an agent, and for a
    /// child, whose task's top says.
    var origin: SessionOrigin?
    /// Whether events it missed are still on their way; see `SessionModel.catchingUp(to:)`.
    var catchingUp = false
    /// What it is about, a sentence or two its machine wrote; `nil` until it has one.
    var summary: String?
}

/// An approval or a question waiting on the user: the one its session pins, with how many
/// wait behind it.
struct PendingRequest: Hashable, Identifiable {
    enum Kind: Hashable {
        case approval(summary: String)
        case question(text: String, choices: [String], multiSelect: Bool)
    }

    /// Which of the questions asked together this is, and of how many.
    struct Step: Hashable {
        let number: Int
        let of: Int
    }

    var id: String { "\(session.key.hostId)/\(session.key.sessionId)/\(requestId)" }
    /// The approval or question id.
    let requestId: String
    let session: SessionSummary
    let kind: Kind
    let since: Date
    let age: String
    var reason: String?
    var note: String?
    /// The session's other requests, answered after this one.
    var more = 0
    /// For an agent's `store_secret`, what to store: Allow puts it on the hub.
    var secret: SecretStoreRequest?
    /// For an agent's `request_secret`, the secret the owner types: Store puts it on the hub.
    var secretRequest: SecretRequest?
    var step: Step?
}

struct UsageWindowSummary: Hashable, Identifiable {
    var id: String { label }
    let label: String
    let percent: Double
    let resets: String
}

struct AccountSummary: Hashable, Identifiable {
    var id: String { accountId }
    let accountId: String
    let label: String
    let provider: String
    let sessions: Int
    let usage: [UsageWindowSummary]
}

struct FleetHostSummary: Hashable, Identifiable {
    var id: String { name }
    let name: String
    let online: Bool
    let lastSeen: String
    let sessions: Int
}

struct MachineSummary: Hashable, Identifiable {
    var id: HostId { hostId }
    let hostId: HostId
    let name: String
    let connection: ConnectionState
    let role: Role?
    /// Percentages, once the daemon has reported its resources.
    let cpu: Double?
    let memory: Double?
    let running: Int
    /// The host's turns against its limit, once it has reported them; a hub has none.
    var turns: TurnLoad?
    let sessions: Int
    let accounts: [AccountSummary]
    let hosts: [FleetHostSummary]
    let pinned: Bool
    /// Whether it is a hub, which backs up the machines rather than running sessions.
    var hub = false
    /// Its sessions that were running, waiting for capacity or waiting for you when it was last
    /// heard from: the work that stalls while it is offline.
    var openWork = 0

    var connected: Bool { connection == .connected }
}
