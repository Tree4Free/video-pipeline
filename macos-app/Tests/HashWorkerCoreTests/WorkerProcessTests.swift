import XCTest

@testable import HashWorkerCore

/// Runs `/bin/sh` scripts in place of the worker.
final class WorkerProcessTests: XCTestCase {
    private final class Recorder: @unchecked Sendable {
        let lock = NSLock()
        var status: [String] = []
        var logs: [String] = []
        var exit: (Int32, Bool)?
        let ended = XCTestExpectation(description: "process ended")

        func add(status line: String) { lock.withLock { status.append(line) } }
        func add(log line: String) { lock.withLock { logs.append(line) } }
        func end(_ code: Int32, _ byUser: Bool) {
            lock.withLock { exit = (code, byUser) }
            ended.fulfill()
        }
    }

    private func run(_ script: String) -> (WorkerProcess, Recorder) {
        let process = WorkerProcess()
        let recorder = Recorder()
        process.onStatusLine = { recorder.add(status: $0) }
        process.onLogLine = { recorder.add(log: $0) }
        process.onExit = { recorder.end($0, $1) }
        let spec = LaunchSpec(
            executable: URL(fileURLWithPath: "/bin/sh"), arguments: ["-c", script],
            environment: ["PATH": "/usr/bin:/bin"])
        XCTAssertNoThrow(try process.start(spec))
        return (process, recorder)
    }

    func testDeliversOutputAndExitCode() async {
        let (_, recorder) = run("echo '{\"event\":\"idle\"}'; echo 'a log line' >&2; printf 'no newline'; exit 7")
        await fulfillment(of: [recorder.ended], timeout: 10)
        XCTAssertEqual(recorder.status, ["{\"event\":\"idle\"}", "no newline"])
        XCTAssertEqual(recorder.logs, ["a log line"])
        XCTAssertEqual(recorder.exit?.0, 7)
        XCTAssertEqual(recorder.exit?.1, false)
    }

    /// Like `vp-hash-worker --exit-with-parent`: the script ends when its stdin closes.
    func testStopClosesStdin() async {
        let (process, recorder) = run("trap '' TERM; while read line; do :; done; exit 0")
        try? await Task.sleep(nanoseconds: 200_000_000)
        XCTAssertTrue(process.isRunning)
        await process.stop(timeout: 10)
        await fulfillment(of: [recorder.ended], timeout: 10)
        XCTAssertEqual(recorder.exit?.0, 0)
        XCTAssertEqual(recorder.exit?.1, true)
    }

    func testStopKillsAfterTheTimeout() async {
        let (process, recorder) = run("trap '' TERM; while :; do sleep 0.1; done")
        try? await Task.sleep(nanoseconds: 200_000_000)
        await process.stop(timeout: 0.5)
        await fulfillment(of: [recorder.ended], timeout: 10)
        XCTAssertEqual(recorder.exit?.0, 128 + 9)
        XCTAssertFalse(process.isRunning)
    }

    func testMissingBinaryThrows() {
        let process = WorkerProcess()
        let spec = LaunchSpec(
            executable: URL(fileURLWithPath: "/nonexistent/vp-hash-worker"), arguments: [], environment: [:])
        XCTAssertThrowsError(try process.start(spec))
    }

    func testLogBufferKeepsTheLastLines() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let file = dir.appendingPathComponent("worker.log")
        let buffer = LogBuffer(capacity: 3, fileURL: file, maxFileBytes: 20)
        for i in 1...5 {
            buffer.append("line \(i)")
        }
        XCTAssertEqual(buffer.snapshot, ["line 3", "line 4", "line 5"])
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.appendingPathExtension("1").path))
        try FileManager.default.removeItem(at: dir)
    }
}
