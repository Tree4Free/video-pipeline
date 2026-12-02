import Foundation

/// The OS call that keeps the Mac from idle sleep. The app implements it with IOKit; tests use a mock.
public protocol PowerAssertionAPI {
    /// Creates an assertion with a human-readable reason and returns its id, or `nil` when the OS refuses.
    func create(reason: String) -> UInt32?
    func release(_ id: UInt32)
}

/// Holds at most one power assertion. `update` is idempotent: it creates only when none is held,
/// releases only when one is held, and retries a failed create on the next call.
/// Not thread-safe; use it from one actor (the app calls it on main).
public final class PowerAssertionController {
    private let api: PowerAssertionAPI
    private let reason: String
    private var heldID: UInt32?

    public init(api: PowerAssertionAPI, reason: String) {
        self.api = api
        self.reason = reason
    }

    public var isHeld: Bool { heldID != nil }

    public func update(shouldHold: Bool) {
        if shouldHold {
            if heldID == nil {
                heldID = api.create(reason: reason)
            }
        } else if let id = heldID {
            api.release(id)
            heldID = nil
        }
    }
}

/// Sleep is prevented while the setting is on and at least one service is active
/// (starting, running, stopping, or crashed with a retry pending).
public func shouldPreventSleep(states: [ServiceState], enabled: Bool) -> Bool {
    enabled && states.contains { $0.isActive }
}
