import XCTest

@testable import VideoPipelineCore

final class SupervisorMachineTests: XCTestCase {
    private let t0 = Date(timeIntervalSince1970: 1_000_000)

    private func makeMachine(grace: TimeInterval = 60) -> SupervisorMachine {
        SupervisorMachine(stop: StopPolicy(gracePeriod: grace))
    }

    /// Start and spawn at `time`; returns the machine in state `starting`.
    private func started(at time: Date) -> SupervisorMachine {
        var machine = makeMachine()
        _ = machine.handle(.startRequested, now: time)
        _ = machine.handle(.spawned(pid: 10), now: time)
        return machine
    }

    private func running(at time: Date) -> SupervisorMachine {
        var machine = started(at: time)
        _ = machine.handle(.timer(.startupCheck, generation: machine.generation), now: time.addingTimeInterval(3))
        return machine
    }

    func testStartSpawnsThenStartupCheckMakesItRunning() {
        var machine = makeMachine()
        XCTAssertEqual(machine.state, .stopped)
        let startEffects = machine.handle(.startRequested, now: t0)
        XCTAssertEqual(machine.state, .starting)
        XCTAssertTrue(startEffects.contains(.spawn))

        let spawnEffects = machine.handle(.spawned(pid: 10), now: t0)
        XCTAssertEqual(spawnEffects, [.schedule(.startupCheck, after: 3, generation: machine.generation)])
        XCTAssertEqual(machine.state, .starting)

        _ = machine.handle(.timer(.startupCheck, generation: machine.generation), now: t0.addingTimeInterval(3))
        XCTAssertEqual(machine.state, .running)
    }

    func testStartWhileRunningIsIgnored() {
        var machine = running(at: t0)
        XCTAssertEqual(machine.handle(.startRequested, now: t0), [])
        XCTAssertEqual(machine.state, .running)
    }

    func testCrashDuringStartingSchedulesRetry() {
        var machine = started(at: t0)
        let effects = machine.handle(.exited(.exited(1), lastLine: "boom"), now: t0.addingTimeInterval(1))
        XCTAssertEqual(machine.state, .failed(message: "exited with code 1: boom", retryInSeconds: 2))
        XCTAssertTrue(effects.contains(.sendKillGroup))
        XCTAssertTrue(effects.contains(.schedule(.retryDue, after: 2, generation: machine.generation)))
    }

    func testCrashWhileRunningWithoutLastLine() {
        var machine = running(at: t0)
        _ = machine.handle(.exited(.signaled(11), lastLine: nil), now: t0.addingTimeInterval(30))
        XCTAssertEqual(machine.state, .failed(message: "killed by signal 11", retryInSeconds: 2))
    }

    func testRetryDueSpawnsAgain() {
        var machine = started(at: t0)
        _ = machine.handle(.exited(.exited(1), lastLine: nil), now: t0)
        let effects = machine.handle(.timer(.retryDue, generation: machine.generation), now: t0.addingTimeInterval(2))
        XCTAssertEqual(machine.state, .starting)
        XCTAssertTrue(effects.contains(.spawn))
    }

    func testBackoffGrowsAndEndsInManualFailure() {
        var machine = makeMachine()
        _ = machine.handle(.startRequested, now: t0)
        var time = t0
        for expected in [2, 4, 8, 16, 32] {
            _ = machine.handle(.spawned(pid: 10), now: time)
            time = time.addingTimeInterval(1)
            _ = machine.handle(.exited(.exited(1), lastLine: "boom"), now: time)
            XCTAssertEqual(machine.state, .failed(message: "exited with code 1: boom", retryInSeconds: expected))
            time = time.addingTimeInterval(Double(expected))
            _ = machine.handle(.timer(.retryDue, generation: machine.generation), now: time)
            XCTAssertEqual(machine.state, .starting)
        }
        _ = machine.handle(.spawned(pid: 10), now: time)
        let effects = machine.handle(.exited(.exited(1), lastLine: "boom"), now: time.addingTimeInterval(1))
        XCTAssertEqual(machine.state, .failedManual(message: "exited with code 1: boom"))
        XCTAssertFalse(effects.contains { if case .schedule = $0 { return true } else { return false } })
    }

    func testStableRunResetsAttempts() {
        var machine = makeMachine()
        _ = machine.handle(.startRequested, now: t0)
        // Two quick crashes: delays 2 and 4.
        for expected in [2, 4] {
            _ = machine.handle(.spawned(pid: 10), now: t0)
            _ = machine.handle(.exited(.exited(1), lastLine: nil), now: t0.addingTimeInterval(1))
            XCTAssertEqual(machine.state, .failed(message: "exited with code 1", retryInSeconds: expected))
            _ = machine.handle(.timer(.retryDue, generation: machine.generation), now: t0.addingTimeInterval(10))
        }
        // The third run lasts 61 s, so the next crash starts a new series with delay 2.
        let spawnTime = t0.addingTimeInterval(100)
        _ = machine.handle(.spawned(pid: 10), now: spawnTime)
        _ = machine.handle(.exited(.exited(1), lastLine: nil), now: spawnTime.addingTimeInterval(61))
        XCTAssertEqual(machine.state, .failed(message: "exited with code 1", retryInSeconds: 2))
        XCTAssertEqual(machine.attempts, 1)
    }

    func testStopSendsTermAndSchedulesKillDeadline() {
        var machine = running(at: t0)
        let effects = machine.handle(.stopRequested, now: t0.addingTimeInterval(10))
        XCTAssertEqual(machine.state, .stopping)
        XCTAssertTrue(effects.contains(.sendTerm))
        XCTAssertTrue(effects.contains(.schedule(.killDeadline, after: 60, generation: machine.generation)))
        XCTAssertFalse(effects.contains(.sendKillGroup))
    }

    func testStopDuringStartingAlsoSendsTerm() {
        var machine = started(at: t0)
        let effects = machine.handle(.stopRequested, now: t0)
        XCTAssertEqual(machine.state, .stopping)
        XCTAssertTrue(effects.contains(.sendTerm))
    }

    func testExitBeforeDeadlineStopsAndSweepsGroup() {
        var machine = running(at: t0)
        _ = machine.handle(.stopRequested, now: t0.addingTimeInterval(10))
        let stopGeneration = machine.generation
        let effects = machine.handle(.exited(.exited(0), lastLine: nil), now: t0.addingTimeInterval(12))
        XCTAssertEqual(machine.state, .stopped)
        XCTAssertTrue(effects.contains(.sendKillGroup))
        XCTAssertTrue(effects.contains(.cancelTimers))
        // The kill deadline of the finished stop is stale and must do nothing.
        XCTAssertEqual(machine.handle(.timer(.killDeadline, generation: stopGeneration), now: t0), [])
        XCTAssertEqual(machine.state, .stopped)
    }

    func testKillDeadlineSendsSigkillThenExitStops() {
        var machine = running(at: t0)
        _ = machine.handle(.stopRequested, now: t0.addingTimeInterval(10))
        let deadline = SupervisorEvent.timer(.killDeadline, generation: machine.generation)
        let effects = machine.handle(deadline, now: t0.addingTimeInterval(70))
        XCTAssertTrue(effects.contains(.sendKillGroup))
        XCTAssertEqual(machine.state, .stopping)
        _ = machine.handle(.exited(.signaled(9), lastLine: nil), now: t0.addingTimeInterval(70))
        XCTAssertEqual(machine.state, .stopped)
    }

    func testStopGracePeriodIsConfigurable() {
        var machine = makeMachine(grace: 5)
        _ = machine.handle(.startRequested, now: t0)
        _ = machine.handle(.spawned(pid: 10), now: t0)
        let effects = machine.handle(.stopRequested, now: t0)
        XCTAssertTrue(effects.contains(.schedule(.killDeadline, after: 5, generation: machine.generation)))
    }

    func testStopDuringRetryWaitCancelsRetry() {
        var machine = started(at: t0)
        _ = machine.handle(.exited(.exited(1), lastLine: nil), now: t0)
        let retryGeneration = machine.generation
        let effects = machine.handle(.stopRequested, now: t0)
        XCTAssertEqual(machine.state, .stopped)
        XCTAssertTrue(effects.contains(.cancelTimers))
        XCTAssertEqual(machine.handle(.timer(.retryDue, generation: retryGeneration), now: t0), [])
        XCTAssertEqual(machine.state, .stopped)
    }

    func testStopWhenStoppedOrFailedManualDoesNothing() {
        var machine = makeMachine()
        XCTAssertEqual(machine.handle(.stopRequested, now: t0), [])
        _ = machine.handle(.startRequested, now: t0)
        _ = machine.handle(.spawnFailed("no such file"), now: t0)
        XCTAssertEqual(machine.handle(.stopRequested, now: t0), [])
        XCTAssertEqual(machine.state, .failedManual(message: "no such file"))
    }

    func testStaleStartupCheckIsIgnored() {
        var machine = started(at: t0)
        let oldGeneration = machine.generation
        _ = machine.handle(.exited(.exited(1), lastLine: nil), now: t0)
        XCTAssertEqual(machine.handle(.timer(.startupCheck, generation: oldGeneration), now: t0), [])
        XCTAssertEqual(machine.state, .failed(message: "exited with code 1", retryInSeconds: 2))
    }

    func testSpawnFailureIsManualFailure() {
        var machine = makeMachine()
        _ = machine.handle(.startRequested, now: t0)
        let effects = machine.handle(.spawnFailed("Cannot start /x: No such file or directory"), now: t0)
        XCTAssertEqual(machine.state, .failedManual(message: "Cannot start /x: No such file or directory"))
        XCTAssertFalse(effects.contains(.spawn))
    }

    func testManualStartFromManualFailureResetsAttempts() {
        var machine = makeMachine()
        _ = machine.handle(.startRequested, now: t0)
        var time = t0
        for _ in 0..<6 {
            _ = machine.handle(.spawned(pid: 10), now: time)
            time = time.addingTimeInterval(1)
            _ = machine.handle(.exited(.exited(1), lastLine: nil), now: time)
            _ = machine.handle(.timer(.retryDue, generation: machine.generation), now: time)
        }
        XCTAssertEqual(machine.state, .failedManual(message: "exited with code 1"))
        let effects = machine.handle(.startRequested, now: time)
        XCTAssertTrue(effects.contains(.spawn))
        XCTAssertEqual(machine.attempts, 0)
        _ = machine.handle(.spawned(pid: 10), now: time)
        _ = machine.handle(.exited(.exited(1), lastLine: nil), now: time.addingTimeInterval(1))
        XCTAssertEqual(machine.state, .failed(message: "exited with code 1", retryInSeconds: 2))
    }

    func testManualStartDuringBackoffRestartsImmediately() {
        var machine = started(at: t0)
        _ = machine.handle(.exited(.exited(1), lastLine: nil), now: t0)
        let effects = machine.handle(.startRequested, now: t0)
        XCTAssertEqual(machine.state, .starting)
        XCTAssertTrue(effects.contains(.cancelTimers))
        XCTAssertTrue(effects.contains(.spawn))
    }
}
