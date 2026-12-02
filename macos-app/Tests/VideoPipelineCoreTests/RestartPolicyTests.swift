import XCTest

@testable import VideoPipelineCore

final class RestartPolicyTests: XCTestCase {
    func testDefaultDelaysDoubleThenGiveUp() {
        let policy = RestartPolicy()
        XCTAssertEqual((1...5).map { policy.delay(forAttempt: $0) }, [2, 4, 8, 16, 32])
        XCTAssertNil(policy.delay(forAttempt: 6))
    }

    func testDelayIsCappedAtMaxDelay() {
        let policy = RestartPolicy(maxAttempts: 5, baseDelay: 2, factor: 2, maxDelay: 10)
        XCTAssertEqual((1...5).map { policy.delay(forAttempt: $0) }, [2, 4, 8, 10, 10])
    }

    func testInvalidAttemptHasNoDelay() {
        XCTAssertNil(RestartPolicy().delay(forAttempt: 0))
    }

    func testStopPolicyDefaults() {
        XCTAssertEqual(StopPolicy.default(for: .encoder).gracePeriod, 60)
        XCTAssertEqual(StopPolicy.default(for: .hashWorker).gracePeriod, 30)
    }

    func testExitStatusDescriptionAndWaitStatus() {
        XCTAssertEqual(ExitStatus.exited(1).description, "exited with code 1")
        XCTAssertEqual(ExitStatus.signaled(9).description, "killed by signal 9")
        XCTAssertEqual(ExitStatus(waitStatus: 0), .exited(0))
        XCTAssertEqual(ExitStatus(waitStatus: 0x0100), .exited(1))
        XCTAssertEqual(ExitStatus(waitStatus: 9), .signaled(9))
        // Signal 6 with the core-dump bit (0x80) set.
        XCTAssertEqual(ExitStatus(waitStatus: 0x86), .signaled(6))
    }
}
