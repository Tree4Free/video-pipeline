import Foundation

/// Summary of both services for the menu-bar icon.
public enum OverallStatus: Equatable, Sendable {
    case off
    case active
    case error

    /// Any error wins over active; active means at least one service is not stopped.
    public static func from(_ states: [ServiceState]) -> OverallStatus {
        var result = OverallStatus.off
        for state in states {
            switch state {
            case .failed, .failedManual:
                return .error
            case .starting, .running, .stopping:
                result = .active
            case .stopped:
                break
            }
        }
        return result
    }
}

extension ServiceState {
    /// Short text for the menu-bar window.
    public var label: String {
        switch self {
        case .stopped: return "Stopped"
        case .starting: return "Starting…"
        case .running: return "Running"
        case .stopping: return "Stopping…"
        case .failed(_, let retry):
            if let seconds = retry { return "Error – retrying in \(seconds) s" }
            return "Error – retrying"
        case .failedManual: return "Error – start manually"
        }
    }

    public var errorMessage: String? {
        switch self {
        case .failed(let message, _): return message
        case .failedManual(let message): return message
        case .stopped, .starting, .running, .stopping: return nil
        }
    }

    /// A process runs or may run soon: everything except stopped and "start manually".
    /// A `failed` state with a pending retry counts as active.
    public var isActive: Bool {
        switch self {
        case .stopped, .failedManual: return false
        case .starting, .running, .stopping, .failed: return true
        }
    }

    /// "The user wants it on": starting, running, or crashed with an automatic retry pending.
    public var isOn: Bool {
        switch self {
        case .starting, .running: return true
        case .failed(_, let retry): return retry != nil
        case .stopped, .stopping, .failedManual: return false
        }
    }
}

/// Roles to start at launch: the ones the user left on and that have no start blockers, in stable order.
public func rolesToRestore(
    desired: Set<ServiceRole>,
    blockers: [ServiceRole: [ValidationIssue]]
) -> [ServiceRole] {
    ServiceRole.allCases.filter { role in
        desired.contains(role) && (blockers[role] ?? []).isEmpty
    }
}

/// True when a service is starting or running with settings that differ from the current ones.
public func needsRestart(startedWith: AppSettings?, current: AppSettings, state: ServiceState) -> Bool {
    guard let started = startedWith else { return false }
    switch state {
    case .starting, .running: return started != current
    case .stopped, .stopping, .failed, .failedManual: return false
    }
}
