import XCTest

@testable import HashWorkerCore

final class StatusEventTests: XCTestCase {
    /// The fixture is written by the Rust test `status_lines_match_the_app_fixture`, so this test
    /// fails when the worker changes its status lines in a way the app does not understand.
    func testParsesEveryLineTheWorkerWrites() throws {
        let url = try XCTUnwrap(Bundle.module.url(forResource: "Fixtures/status-lines", withExtension: "jsonl"))
        let lines = try String(contentsOf: url, encoding: .utf8).split(separator: "\n").map(String.init)
        let events = lines.map(StatusEvent.parse)
        XCTAssertEqual(
            events,
            [
                .connecting(server: "http://nas.local:8080"),
                .connected(
                    workerID: "macbook", serverVersion: "0.1.0 (3f2a9c1e5b7d)", profileID: "vpdq-1",
                    maxConcurrent: 2, sourceAccess: "shared_path"),
                .settings(name: "MacBook Pro", maxConcurrent: 4, weight: 80, revision: 3),
                .idle,
                .jobStarted(jobID: 42, file: "work/7/original.mkv"),
                .progress(jobID: 42, percent: 37.5, frames: 120),
                .jobDone(jobID: 42, frames: 320, elapsedSeconds: 12.25),
                .jobFailed(jobID: 43, message: "ffmpeg failed", retryable: true),
                .error(code: "unauthorized", message: "the token is not valid", fatal: true),
                .stopped,
            ])
    }

    func testIgnoresOtherLines() {
        XCTAssertNil(StatusEvent.parse(""))
        XCTAssertNil(StatusEvent.parse("2026-12-17T10:00:00Z INFO starting"))
        XCTAssertNil(StatusEvent.parse("{\"event\":\"something_new\"}"))
        XCTAssertNil(StatusEvent.parse("{\"event\":\"progress\"}"))
        XCTAssertNil(StatusEvent.parse("{\"event\":\"settings\",\"name\":\"x\"}"))
    }
}
