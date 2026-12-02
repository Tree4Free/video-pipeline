import Foundation
import XCTest

@testable import VideoPipelineCore

private struct BlockingFiles: FileChecking {
    func fileExists(_ path: String) -> Bool { false }
    func directoryExists(_ path: String) -> Bool {
        Thread.sleep(forTimeInterval: 2)
        return true
    }
    func isReadable(_ path: String) -> Bool { true }
    func isExecutable(_ path: String) -> Bool { false }
}

final class StorageRootCheckTests: XCTestCase {
    func testNotSet() {
        XCTAssertEqual(StorageRootStatus.check("", files: FakeFiles()), .notSet)
    }

    func testMissing() {
        XCTAssertEqual(StorageRootStatus.check("/Volumes/media", files: FakeFiles()), .missing)
    }

    func testFileInsteadOfDirectory() {
        let files = FakeFiles(files: ["/Volumes/media"])
        XCTAssertEqual(StorageRootStatus.check("/Volumes/media", files: files), .notADirectory)
    }

    func testNotReadable() {
        let files = FakeFiles(directories: ["/Volumes/media"], unreadable: ["/Volumes/media"])
        XCTAssertEqual(StorageRootStatus.check("/Volumes/media", files: files), .notReadable)
    }

    func testOk() {
        let files = FakeFiles(directories: ["/Volumes/media"])
        XCTAssertEqual(StorageRootStatus.check("/Volumes/media", files: files), .ok)
    }

    func testWithTimeoutReturnsStatus() async {
        let files = FakeFiles(directories: ["/Volumes/media"])
        let status = await StorageRootStatus.checkWithTimeout("/Volumes/media", files: files, timeout: 2)
        XCTAssertEqual(status, .ok)
    }

    func testBlockingFilesTimeOut() async {
        let start = Date()
        let status = await StorageRootStatus.checkWithTimeout("/Volumes/media", files: BlockingFiles(), timeout: 0.2)
        XCTAssertEqual(status, .timedOut)
        XCTAssertLessThan(Date().timeIntervalSince(start), 1)
    }
}
