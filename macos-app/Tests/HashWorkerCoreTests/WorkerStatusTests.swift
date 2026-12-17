import XCTest

@testable import HashWorkerCore

final class WorkerStatusTests: XCTestCase {
    func testFollowsAJob() {
        var status = WorkerStatus()
        XCTAssertEqual(status.summary, "Stopped")
        status.processStarted()
        XCTAssertTrue(status.isRunning)
        status.apply(.connecting(server: "http://nas:8080"))
        XCTAssertEqual(status.summary, "Connecting to http://nas:8080…")
        status.apply(
            .connected(
                workerID: "mac", serverVersion: "0.1.0", profileID: "p", maxConcurrent: 2, sourceAccess: "download"))
        XCTAssertEqual(status.summary, "Connected, waiting for videos")
        XCTAssertEqual(status.grantedConcurrency, 2)
        status.apply(.settings(name: "Mac", maxConcurrent: 3, weight: 80, revision: 2))
        XCTAssertEqual(status.grantedConcurrency, 3)
        XCTAssertEqual(status.weight, 80)
        status.apply(.jobStarted(jobID: 1, file: "work/1/original.mp4"))
        status.apply(.jobStarted(jobID: 2, file: "work/2/original.mkv"))
        status.apply(.progress(jobID: 1, percent: 140, frames: 10))
        XCTAssertEqual(status.summary, "Hashing 2 videos")
        XCTAssertEqual(status.jobs.map(\.name), ["original.mp4", "original.mkv"])
        XCTAssertEqual(status.jobs[0].percent, 100)
        XCTAssertTrue(status.isBusy)
        status.apply(.jobDone(jobID: 1, frames: 10, elapsedSeconds: 1))
        status.apply(.jobFailed(jobID: 2, message: "broken", retryable: false))
        XCTAssertEqual(status.completed, 1)
        XCTAssertEqual(status.failed, 1)
        XCTAssertEqual(status.lastError, "broken")
        XCTAssertFalse(status.isBusy)
    }

    func testFatalErrorsStayVisible() {
        var status = WorkerStatus()
        status.processStarted()
        status.apply(.error(code: "unauthorized", message: "the token is not valid", fatal: true))
        status.processEnded(exitCode: 3, byUser: false, restartIn: nil)
        XCTAssertEqual(status.phase, .failed(message: "the token is not valid"))
        XCTAssertFalse(status.isRunning)
    }

    func testEndStates() {
        var status = WorkerStatus()
        status.processStarted()
        status.apply(.jobStarted(jobID: 1, file: "a"))
        status.processEnded(exitCode: 137, byUser: false, restartIn: 5)
        XCTAssertEqual(status.phase, .waitingToRestart(seconds: 5))
        XCTAssertTrue(status.jobs.isEmpty)
        status.processStarted()
        status.processEnded(exitCode: 0, byUser: true, restartIn: nil)
        XCTAssertEqual(status.phase, .stopped)
        status.processStarted()
        status.processEnded(exitCode: 1, byUser: false, restartIn: nil)
        XCTAssertEqual(status.phase, .failed(message: "The worker ended with exit code 1."))
        status.launchFailed("missing binary")
        XCTAssertEqual(status.summary, "Stopped: missing binary")
    }
}
