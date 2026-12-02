import XCTest

@testable import VideoPipelineCore

final class ServiceLogTests: XCTestCase {
    private var directory = ""

    override func setUpWithError() throws {
        directory = NSTemporaryDirectory() + "vp-servicelog-" + UUID().uuidString
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(atPath: directory)
    }

    private func read(_ path: String) -> String? {
        try? String(contentsOfFile: path, encoding: .utf8)
    }

    func testRingBufferKeepsLastElements() {
        var ring = RingBuffer<Int>(capacity: 3)
        for value in 1...5 {
            ring.append(value)
        }
        XCTAssertEqual(ring.elements, [3, 4, 5])
    }

    func testLogLocation() {
        XCTAssertEqual(LogLocation.directory(homeDirectory: "/Users/me"), "/Users/me/Library/Logs/VideoPipeline")
        XCTAssertEqual(LogLocation.directory(homeDirectory: "/Users/me/"), "/Users/me/Library/Logs/VideoPipeline")
        XCTAssertEqual(
            LogLocation.filePath(for: .hashWorker, homeDirectory: "/Users/me"),
            "/Users/me/Library/Logs/VideoPipeline/hash-worker.log")
        XCTAssertEqual(
            LogLocation.filePath(for: .encoder, homeDirectory: "/Users/me"),
            "/Users/me/Library/Logs/VideoPipeline/encoder.log")
    }

    func testFileCreatesDirectoryAndAppends() {
        let path = directory + "/sub/encoder.log"
        let file = RotatingLogFile(path: path)
        file.write(line: "one")
        file.write(line: "two")
        XCTAssertEqual(read(path), "one\ntwo\n")
    }

    func testRotationKeepsConfiguredNumberOfFiles() {
        let path = directory + "/x.log"
        // Each line is 7 bytes ("line-N\n"); two lines fit in 14 bytes.
        let file = RotatingLogFile(path: path, maxBytes: 14, keep: 2)
        for number in 1...7 {
            file.write(line: "line-\(number)")
        }
        XCTAssertEqual(read(path), "line-7\n")
        XCTAssertEqual(read(path + ".1"), "line-5\nline-6\n")
        XCTAssertEqual(read(path + ".2"), "line-3\nline-4\n")
        XCTAssertNil(read(path + ".3"))
    }

    func testExistingFileIsAppendedAndRotatedAfterReopen() {
        let path = directory + "/x.log"
        let first = RotatingLogFile(path: path, maxBytes: 14, keep: 2)
        first.write(line: "line-1")
        first.write(line: "line-2")
        let second = RotatingLogFile(path: path, maxBytes: 14, keep: 2)
        second.write(line: "line-3")
        XCTAssertEqual(read(path), "line-3\n")
        XCTAssertEqual(read(path + ".1"), "line-1\nline-2\n")
    }

    func testServiceLogRingAndSupervisorPrefix() {
        let path = directory + "/hash-worker.log"
        let clock = { Date(timeIntervalSince1970: 0) }
        let log = ServiceLog(filePath: path, ringCapacity: 2, clock: clock)
        log.appendChild("a")
        log.appendChild("b")
        log.appendSupervisor("hello")
        XCTAssertEqual(log.recentLines(), ["b", "1970-01-01T00:00:00Z [supervisor] hello"])
        XCTAssertEqual(read(path), "a\nb\n1970-01-01T00:00:00Z [supervisor] hello\n")
    }
}
