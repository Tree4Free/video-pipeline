import XCTest

@testable import HashWorkerCore

final class RestartPolicyTests: XCTestCase {
    func testBacksOff() {
        let policy = RestartPolicy()
        XCTAssertEqual(policy.restartDelay(exitCode: 1, byUser: false, attempt: 0), 2)
        XCTAssertEqual(policy.restartDelay(exitCode: 137, byUser: false, attempt: 2), 15)
        XCTAssertEqual(policy.restartDelay(exitCode: 1, byUser: false, attempt: 99), 60)
    }

    func testDoesNotRestartWhatCannotRecover() {
        let policy = RestartPolicy()
        XCTAssertNil(policy.restartDelay(exitCode: 1, byUser: true, attempt: 0))
        XCTAssertNil(policy.restartDelay(exitCode: 0, byUser: false, attempt: 0))
        XCTAssertNil(policy.restartDelay(exitCode: 2, byUser: false, attempt: 0))
        XCTAssertNil(policy.restartDelay(exitCode: 3, byUser: false, attempt: 0))
    }
}
