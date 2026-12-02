import Dispatch
import Foundation

/// Periodically checks that `storage_root` is reachable, without ever blocking the caller.
///
/// Every check runs on a global queue. If it has not returned after `timeout`, `.timedOut` is published. A hung
/// check (for example `stat` on a dead SMB mount) cannot be cancelled, so no further check of the same path is
/// started until it returns; this bounds the cost to one blocked thread per path. Its late result is then
/// published like any other. Results for a path that is no longer the current one are dropped.
public final class StorageMonitor: @unchecked Sendable {
    private let interval: TimeInterval
    private let timeout: TimeInterval
    private let scheduler: SupervisorScheduler
    private let check: @Sendable (String) -> StorageRootStatus
    private let onChange: @Sendable (StorageRootStatus) -> Void
    private let callbackQueue: DispatchQueue
    private let workQueue: DispatchQueue

    private let lock = NSLock()
    private var path: String
    private var running = false
    private var current = StorageRootStatus.notSet
    /// Paths with a check that has not returned yet, with the id of that check.
    private var inFlight: [String: Int] = [:]
    private var nextCheckID = 0
    private var tickTimer: TimerHandle?
    private var timeoutTimer: (id: Int, handle: TimerHandle)?

    /// - Parameters:
    ///   - callbackQueue: queue for `onChange` (the app passes main; tests pass their own serial queue).
    ///   - workQueue: queue the blocking `check` runs on.
    public init(
        path: String,
        interval: TimeInterval = 30,
        timeout: TimeInterval = StorageRootStatus.defaultTimeout,
        scheduler: SupervisorScheduler,
        callbackQueue: DispatchQueue = .main,
        workQueue: DispatchQueue = .global(),
        check: @escaping @Sendable (String) -> StorageRootStatus = {
            StorageRootStatus.check($0, files: FileManagerFileChecker())
        },
        onChange: @escaping @Sendable (StorageRootStatus) -> Void
    ) {
        self.path = path
        self.interval = interval
        self.timeout = timeout
        self.scheduler = scheduler
        self.callbackQueue = callbackQueue
        self.workQueue = workQueue
        self.check = check
        self.onChange = onChange
    }

    /// The last published status (`.notSet` before the first result).
    public var status: StorageRootStatus {
        lock.lock()
        defer { lock.unlock() }
        return current
    }

    /// Runs a check now and then every `interval` seconds.
    public func start() {
        lock.lock()
        defer { lock.unlock() }
        guard !running else { return }
        running = true
        startCheckLocked()
        scheduleTickLocked()
    }

    /// Stops the timers. A check that is still blocked finishes on its own; its late result is still published.
    public func stop() {
        lock.lock()
        defer { lock.unlock() }
        running = false
        tickTimer?.cancel()
        tickTimer = nil
        timeoutTimer?.handle.cancel()
        timeoutTimer = nil
    }

    /// Checks now (for example after wake). Ignored while a check of the current path is still in flight.
    public func checkNow() {
        lock.lock()
        defer { lock.unlock() }
        startCheckLocked()
    }

    /// Switches to another path and checks it. The same path again does nothing.
    public func setPath(_ newPath: String) {
        lock.lock()
        defer { lock.unlock() }
        guard newPath != path else { return }
        path = newPath
        timeoutTimer?.handle.cancel()
        timeoutTimer = nil
        if inFlight[newPath] != nil {
            // An earlier check of this path is still blocked (A -> B -> A): report it as not responding.
            publishLocked(.timedOut)
        } else if running {
            startCheckLocked()
        }
    }

    // MARK: - Internals (the `Locked` functions need `lock` held)

    private func startCheckLocked() {
        let checkedPath = path
        guard inFlight[checkedPath] == nil else { return }
        nextCheckID += 1
        let id = nextCheckID
        inFlight[checkedPath] = id
        timeoutTimer?.handle.cancel()
        let handle = scheduler.schedule(after: timeout) { [weak self] in
            self?.checkTimedOut(path: checkedPath, id: id)
        }
        timeoutTimer = (id, handle)
        let work = check
        workQueue.async { [weak self] in
            let result = work(checkedPath)
            self?.checkFinished(path: checkedPath, id: id, result: result)
        }
    }

    private func scheduleTickLocked() {
        tickTimer = scheduler.schedule(after: interval) { [weak self] in
            self?.tick()
        }
    }

    private func tick() {
        lock.lock()
        defer { lock.unlock() }
        guard running else { return }
        startCheckLocked()
        scheduleTickLocked()
    }

    private func checkTimedOut(path timedPath: String, id: Int) {
        lock.lock()
        defer { lock.unlock() }
        guard inFlight[timedPath] == id, timedPath == path else { return }
        publishLocked(.timedOut)
    }

    private func checkFinished(path finishedPath: String, id: Int, result: StorageRootStatus) {
        lock.lock()
        defer { lock.unlock() }
        if inFlight[finishedPath] == id {
            inFlight[finishedPath] = nil
        }
        if let timer = timeoutTimer, timer.id == id {
            timer.handle.cancel()
            timeoutTimer = nil
        }
        guard finishedPath == path else { return }
        publishLocked(result)
    }

    private func publishLocked(_ status: StorageRootStatus) {
        guard status != current else { return }
        current = status
        let callback = onChange
        // Enqueued while the lock is held, so callbacks arrive in the order of the changes.
        callbackQueue.async { callback(status) }
    }
}
