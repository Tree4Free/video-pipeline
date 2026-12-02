import Foundation
import XCTest

@testable import VideoPipelineCore

struct FakeFiles: FileChecking {
    var files: Set<String> = []
    var directories: Set<String> = []
    var unreadable: Set<String> = []
    var executables: Set<String> = []

    func fileExists(_ path: String) -> Bool { files.contains(path) }
    func directoryExists(_ path: String) -> Bool { directories.contains(path) }
    func isReadable(_ path: String) -> Bool { !unreadable.contains(path) }
    func isExecutable(_ path: String) -> Bool { executables.contains(path) }
}

final class SettingsValidationTests: XCTestCase {
    private let allPasswords: Set<ServiceRole> = [.encoder, .hashWorker]

    private func validSettings() -> AppSettings {
        var s = AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
        s.storageRoot = "/Volumes/media"
        return s
    }

    private func fields(_ issues: [ValidationIssue]) -> [SettingsField] {
        issues.map { $0.field }
    }

    func testValidSettingsHaveNoIssues() {
        XCTAssertEqual(validate(validSettings(), storedPasswords: allPasswords, files: FakeFiles()), [])
    }

    func testBadURL() {
        var s = validSettings()
        s.natsURL = "http://nas"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.natsURL])
    }

    func testCAFile() {
        var s = validSettings()
        s.natsCAFile = "relative.pem"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.natsCAFile])
        s.natsCAFile = "/ca.pem"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.natsCAFile])
        XCTAssertEqual(
            validate(s, storedPasswords: allPasswords, files: FakeFiles(files: ["/ca.pem"])), [])
        let unreadable = FakeFiles(files: ["/ca.pem"], unreadable: ["/ca.pem"])
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: unreadable)), [.natsCAFile])
        s.natsCAFile = ""
        XCTAssertEqual(validate(s, storedPasswords: allPasswords, files: FakeFiles()), [])
    }

    func testUserAndPassword() {
        var s = validSettings()
        s.encoderNatsUser = ""
        s.hasherNatsUser = "has space"
        let f = fields(validate(s, storedPasswords: [], files: FakeFiles()))
        XCTAssertTrue(f.contains(.natsUser(.encoder)))
        XCTAssertTrue(f.contains(.natsUser(.hashWorker)))
        XCTAssertTrue(f.contains(.natsPassword(.encoder)))
        XCTAssertTrue(f.contains(.natsPassword(.hashWorker)))
    }

    func testInstanceHost() {
        var s = validSettings()
        s.instanceHost = "bad host"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.instanceHost])
    }

    func testStorageRoot() {
        var s = validSettings()
        s.storageRoot = ""
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.storageRoot])
        s.storageRoot = "media"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.storageRoot])
        // A directory that does not exist (unmounted share) is not a settings error.
        s.storageRoot = "/Volumes/not-mounted"
        XCTAssertEqual(validate(s, storedPasswords: allPasswords, files: FakeFiles()), [])
    }

    func testWorkdirRules() {
        var s = validSettings()
        s.encoderWorkdir = "/Volumes/scratch/work"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.encoderWorkdir])
        s.encoderWorkdir = "/Volumes/media/work/"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.encoderWorkdir])
        s.storageRoot = "/data/media"
        s.encoderWorkdir = "/data/media/work"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.encoderWorkdir])
        s.encoderWorkdir = "/data/media-work"
        XCTAssertEqual(validate(s, storedPasswords: allPasswords, files: FakeFiles()), [])
        s.encoderWorkdir = ""
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.encoderWorkdir])
        s.encoderWorkdir = "~/work"
        XCTAssertEqual(fields(validate(s, storedPasswords: allPasswords, files: FakeFiles())), [.encoderWorkdir])
    }

    func testToolOverrides() {
        var s = validSettings()
        s.toolOverrides.ffmpeg = "ffmpeg"
        s.toolOverrides.svtav1 = "/opt/svt"
        s.toolOverrides.xav = ""
        let f = fields(validate(s, storedPasswords: allPasswords, files: FakeFiles()))
        XCTAssertEqual(f, [.toolOverride(.ffmpeg), .toolOverride(.svtav1)])
        let ok = validate(s, storedPasswords: allPasswords, files: FakeFiles(executables: ["/opt/svt"]))
        XCTAssertEqual(fields(ok), [.toolOverride(.ffmpeg)])
    }

    func testIssuesFilteredPerRole() {
        var s = validSettings()
        s.toolOverrides.vpEncoder = "/opt/vp-encoder"
        s.toolOverrides.hashWorker = "/opt/hash"
        let all = validate(s, storedPasswords: [], files: FakeFiles())
        let encoder = fields(issues(all, for: .encoder))
        let hasher = fields(issues(all, for: .hashWorker))
        XCTAssertTrue(encoder.contains(.natsPassword(.encoder)))
        XCTAssertFalse(encoder.contains(.natsPassword(.hashWorker)))
        XCTAssertTrue(encoder.contains(.toolOverride(.vpEncoder)))
        XCTAssertFalse(encoder.contains(.toolOverride(.hashWorker)))
        XCTAssertTrue(hasher.contains(.natsPassword(.hashWorker)))
        XCTAssertFalse(hasher.contains(.natsPassword(.encoder)))
        XCTAssertTrue(hasher.contains(.toolOverride(.hashWorker)))
        XCTAssertFalse(hasher.contains(.toolOverride(.vpEncoder)))
    }

    func testIssuesForRoleKeepsSharedAndWorkdirOnlyForEncoder() {
        var s = validSettings()
        s.natsURL = "bad"
        s.encoderWorkdir = ""
        let all = validate(s, storedPasswords: allPasswords, files: FakeFiles())
        XCTAssertEqual(fields(issues(all, for: .encoder)), [.natsURL, .encoderWorkdir])
        XCTAssertEqual(fields(issues(all, for: .hashWorker)), [.natsURL])
    }
}
