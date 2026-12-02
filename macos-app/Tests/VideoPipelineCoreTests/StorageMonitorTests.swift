import Foundation
import XCTest

@testable import VideoPipelineCore

/// A controllable `check`: per-path results and optional gates that block the call until released.
private final class FakeCheck: @unchecked Sendable {
    private let lock = NSLock()
    private var results: [String: StorageRootStatus] = [:]
    private var gates: [String: DispatchSemaphore] = [:]
    private var recorded: [String] = []

    func setResult(_ status: StorageRootStatus, for path: String) {
        lock.lock()
        results[path] = status
        lock.unlock()
    }

    /// The next (and every later) call for `path` blocks until `unblock`.
    func block(_ path: String) {
        lock.lock()
        gates[path] = DispatchSemaphore(value: 0)
        lock.unlock()
    }

    func unblock(_ path: String) {
        lock.lock()
        let gate = gates.removeValue(forKey: path)
        lock.unlock()
        gate?.signal()
    }

    var calls: [String] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    func run(_ path: String) -> StorageRootStatus {
        lock.lock()
        recorded.append(path)
        let gate = gates[path]
        lock.unlock()
        gate?.wait()
        lock.lock()
        defer { lock.unlock() }
        return results[path] ?? .missing
    }
}

private final class ChangeRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var recorded: [StorageRootStatus] = []

    func append(_ status: StorageRootStatus) {
        lock.lock()
        recorded.append(status)
        lock.unlock()
    }

    var changes: [StorageRootStatus] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }
}

final class StorageMonitorTests: XCTestCase {
    private let fake = FakeCheck()
    private let recorder = ChangeRecorder()
    private let scheduler = ManualScheduler()
    private let callbackQueue = DispatchQueue(label: "test.storage.callbacks")

    private func makeMonitor(path: String = "/m") -> StorageMonitor {
        let fake = self.fake
        let recorder = self.recorder
        return StorageMonitor(
            path: path,
            interval: 30,
            timeout: 5,
            scheduler: scheduler,
            callbackQueue: callbackQueue,
            check: { fake.run($0) },
            onChange: { recorder.append($0) })
    }

    private func waitUntil(_ message: String, _ condition: () -> Bool, line: UInt = #line) {
        let deadline = Date().addingTimeInterval(3)
        while !condition() && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.005)
        }
        XCTAssertTrue(condition(), message, line: line)
    }

    /// Waits until all `onChange` callbacks enqueued so far have run, then returns the recorded changes.
    private func flushedChanges() -> [StorageRootStatus] {
        callbackQueue.sync {}
        return recorder.changes
    }

    func testFirstCheckPublishesStatus() {
        fake.setResult(.ok, for: "/m")
        let monitor = makeMonitor()
        XCTAssertEqual(monitor.status, .notSet)
        monitor.start()
        waitUntil("status ok") { monitor.status == .ok }
        XCTAssertEqual(flushedChanges(), [.ok])
        XCTAssertEqual(fake.calls, ["/m"])
    }

    func testOnChangeOnlyFiresOnChange() {
        fake.setResult(.ok, for: "/m")
        let monitor = makeMonitor()
        monitor.start()
        waitUntil("status ok") { monitor.status == .ok }

        scheduler.advance(by: 30)
        waitUntil("second check") { self.fake.calls.count == 2 }
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertEqual(flushedChanges(), [.ok])

        fake.setResult(.missing, for: "/m")
        scheduler.advance(by: 30)
        waitUntil("status missing") { monitor.status == .missing }
        XCTAssertEqual(flushedChanges(), [.ok, .missing])
    }

    func testHangingCheckPublishesTimedOutAndStartsNoSecondCheck() {
        fake.block("/m")
        fake.setResult(.ok, for: "/m")
        let monitor = makeMonitor()
        monitor.start()
        waitUntil("first check started") { self.fake.calls.count == 1 }
        XCTAssertEqual(monitor.status, .notSet)

        // The timeout timer is due at 5 s and publishes without waiting for the check.
        scheduler.advance(by: 5)
        XCTAssertEqual(monitor.status, .timedOut)

        // The tick at 30 s must not start a second check while the first is still blocked.
        scheduler.advance(by: 30)
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertEqual(fake.calls.count, 1)
        XCTAssertEqual(monitor.status, .timedOut)

        // The late result is published once the check returns.
        fake.unblock("/m")
        waitUntil("late result") { monitor.status == .ok }
        XCTAssertEqual(flushedChanges(), [.timedOut, .ok])

        // Checks resume with the next tick (at 60 s).
        scheduler.advance(by: 30)
        waitUntil("check after recovery") { self.fake.calls.count == 2 }
    }

    func testCheckNowIsIgnoredWhileCheckIsInFlight() {
        fake.block("/m")
        fake.setResult(.ok, for: "/m")
        let monitor = makeMonitor()
        monitor.start()
        waitUntil("first check started") { self.fake.calls.count == 1 }
        monitor.checkNow()
        monitor.checkNow()
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertEqual(fake.calls.count, 1)

        fake.unblock("/m")
        waitUntil("status ok") { monitor.status == .ok }
        monitor.checkNow()
        waitUntil("check after return") { self.fake.calls.count == 2 }
    }

    func testSetPathChecksNewPathAndIgnoresOldResult() {
        fake.block("/a")
        fake.setResult(.ok, for: "/a")
        fake.setResult(.missing, for: "/b")
        let monitor = makeMonitor(path: "/a")
        monitor.start()
        waitUntil("check of /a started") { self.fake.calls == ["/a"] }

        monitor.setPath("/b")
        waitUntil("status of /b") { monitor.status == .missing }

        fake.unblock("/a")
        Thread.sleep(forTimeInterval: 0.1)
        XCTAssertEqual(monitor.status, .missing)
        XCTAssertEqual(flushedChanges(), [.missing])
        XCTAssertEqual(fake.calls, ["/a", "/b"])
    }

    func testSetPathToSamePathDoesNothing() {
        fake.setResult(.ok, for: "/m")
        let monitor = makeMonitor()
        monitor.start()
        waitUntil("status ok") { monitor.status == .ok }
        monitor.setPath("/m")
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertEqual(fake.calls, ["/m"])
    }

    func testReturningToHangingPathReportsTimedOut() {
        fake.block("/a")
        fake.setResult(.ok, for: "/b")
        fake.setResult(.notReadable, for: "/a")
        let monitor = makeMonitor(path: "/a")
        monitor.start()
        waitUntil("check of /a started") { self.fake.calls == ["/a"] }

        monitor.setPath("/b")
        waitUntil("status of /b") { monitor.status == .ok }

        // /a is still blocked: no new check, and the status says so.
        monitor.setPath("/a")
        XCTAssertEqual(monitor.status, .timedOut)
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertEqual(fake.calls, ["/a", "/b"])

        fake.unblock("/a")
        waitUntil("late result of /a") { monitor.status == .notReadable }
        XCTAssertEqual(flushedChanges(), [.ok, .timedOut, .notReadable])
    }

    func testStopCancelsTheTimers() {
        fake.setResult(.ok, for: "/m")
        let monitor = makeMonitor()
        monitor.start()
        waitUntil("status ok") { monitor.status == .ok }
        monitor.stop()
        scheduler.advance(by: 100)
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertEqual(fake.calls, ["/m"])
    }
}
