import Foundation
import XCTest

@testable import VideoPipelineCore

final class LegacyServicesTests: XCTestCase {
    private let home = "/Users/me"
    private let agentEncoder = "/Users/me/Library/LaunchAgents/com.tree4free.vp.encoder.plist"
    private let agentHasher = "/Users/me/Library/LaunchAgents/com.tree4free.vp.hash-worker.plist"
    private let daemonEncoder = "/Library/LaunchDaemons/com.tree4free.vp.encoder.plist"
    private let daemonHasher = "/Library/LaunchDaemons/com.tree4free.vp.hash-worker.plist"

    func testNothingInstalled() {
        XCTAssertEqual(LegacyServices.installedPlists(homeDirectory: home, files: FakeFiles()), [])
    }

    func testAgentOnly() {
        let files = FakeFiles(files: [agentEncoder])
        XCTAssertEqual(LegacyServices.installedPlists(homeDirectory: home, files: files), [agentEncoder])
    }

    func testDaemonOnly() {
        let files = FakeFiles(files: [daemonHasher])
        XCTAssertEqual(LegacyServices.installedPlists(homeDirectory: home, files: files), [daemonHasher])
    }

    func testBothLabelsInBothPlaces() {
        let files = FakeFiles(files: [agentEncoder, agentHasher, daemonEncoder, daemonHasher])
        XCTAssertEqual(
            LegacyServices.installedPlists(homeDirectory: home, files: files),
            [agentEncoder, agentHasher, daemonEncoder, daemonHasher])
    }

    func testOtherHomeDirectoryIsNotMatched() {
        let files = FakeFiles(files: [agentEncoder])
        XCTAssertEqual(LegacyServices.installedPlists(homeDirectory: "/Users/other", files: files), [])
    }
}
