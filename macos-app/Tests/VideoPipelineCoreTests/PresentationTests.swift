import Foundation
import XCTest

@testable import VideoPipelineCore

final class PresentationTests: XCTestCase {
    private let failed = ServiceState.failed(message: "boom", retryInSeconds: 4)
    private let manual = ServiceState.failedManual(message: "gave up")

    func testOverallStatus() {
        XCTAssertEqual(OverallStatus.from([]), .off)
        XCTAssertEqual(OverallStatus.from([.stopped, .stopped]), .off)
        XCTAssertEqual(OverallStatus.from([.stopped, .running]), .active)
        XCTAssertEqual(OverallStatus.from([.starting, .stopping]), .active)
        XCTAssertEqual(OverallStatus.from([.stopped, failed]), .error)
        XCTAssertEqual(OverallStatus.from([.running, manual]), .error)
        XCTAssertEqual(OverallStatus.from([manual, .running]), .error)
    }

    func testOverallStatusWithStorage() {
        XCTAssertEqual(OverallStatus.from([.running], storage: .ok), .active)
        XCTAssertEqual(OverallStatus.from([.running], storage: .missing), .warning)
        XCTAssertEqual(OverallStatus.from([.stopped, .starting], storage: .timedOut), .warning)
        XCTAssertEqual(OverallStatus.from([.running], storage: .notSet), .warning)
        // Services off: unreachable storage alone is not a warning for the icon.
        XCTAssertEqual(OverallStatus.from([.stopped, .stopped], storage: .missing), .off)
        XCTAssertEqual(OverallStatus.from([], storage: .missing), .off)
        // An error wins over the storage warning.
        XCTAssertEqual(OverallStatus.from([.running, failed], storage: .missing), .error)
        XCTAssertEqual(OverallStatus.from([manual, .running], storage: .missing), .error)
        // `from(_:)` is unchanged.
        XCTAssertEqual(OverallStatus.from([.running]), .active)
    }

    func testStorageLabels() {
        XCTAssertEqual(StorageRootStatus.ok.label, "Reachable")
        XCTAssertEqual(StorageRootStatus.notSet.label, "Not set")
        XCTAssertEqual(StorageRootStatus.missing.label, "Not mounted / missing")
        XCTAssertEqual(StorageRootStatus.notADirectory.label, "Not a directory")
        XCTAssertEqual(StorageRootStatus.notReadable.label, "Not readable")
        XCTAssertEqual(StorageRootStatus.timedOut.label, "Not responding")
    }

    func testLabels() {
        XCTAssertEqual(ServiceState.stopped.label, "Stopped")
        XCTAssertEqual(ServiceState.starting.label, "Starting…")
        XCTAssertEqual(ServiceState.running.label, "Running")
        XCTAssertEqual(ServiceState.stopping.label, "Stopping…")
        XCTAssertEqual(failed.label, "Error – retrying in 4 s")
        XCTAssertEqual(ServiceState.failed(message: "x", retryInSeconds: nil).label, "Error – retrying")
        XCTAssertEqual(manual.label, "Error – start manually")
    }

    func testErrorMessage() {
        XCTAssertNil(ServiceState.stopped.errorMessage)
        XCTAssertNil(ServiceState.running.errorMessage)
        XCTAssertEqual(failed.errorMessage, "boom")
        XCTAssertEqual(manual.errorMessage, "gave up")
    }

    func testIsOn() {
        XCTAssertFalse(ServiceState.stopped.isOn)
        XCTAssertTrue(ServiceState.starting.isOn)
        XCTAssertTrue(ServiceState.running.isOn)
        XCTAssertFalse(ServiceState.stopping.isOn)
        XCTAssertTrue(failed.isOn)
        XCTAssertFalse(ServiceState.failed(message: "x", retryInSeconds: nil).isOn)
        XCTAssertFalse(manual.isOn)
    }

    func testIsActive() {
        XCTAssertFalse(ServiceState.stopped.isActive)
        XCTAssertFalse(manual.isActive)
        XCTAssertTrue(ServiceState.starting.isActive)
        XCTAssertTrue(ServiceState.running.isActive)
        XCTAssertTrue(ServiceState.stopping.isActive)
        XCTAssertTrue(failed.isActive)
    }

    func testRolesToRestore() {
        let issue = ValidationIssue(field: .natsURL, message: "bad")
        XCTAssertEqual(rolesToRestore(desired: [], blockers: [:]), [])
        XCTAssertEqual(
            rolesToRestore(desired: [.hashWorker, .encoder], blockers: [:]), [.encoder, .hashWorker])
        XCTAssertEqual(
            rolesToRestore(desired: [.hashWorker, .encoder], blockers: [.encoder: [issue]]), [.hashWorker])
        XCTAssertEqual(
            rolesToRestore(desired: [.encoder], blockers: [.hashWorker: [issue], .encoder: []]), [.encoder])
        XCTAssertEqual(rolesToRestore(desired: [.encoder], blockers: [.encoder: [issue]]), [])
    }

    func testNeedsRestart() {
        let base = AppSettings.defaults(hostName: "mini", homeDirectory: "/Users/me")
        var changed = base
        changed.natsURL = "tls://other:4222"
        XCTAssertFalse(needsRestart(startedWith: nil, current: changed, state: .running))
        XCTAssertFalse(needsRestart(startedWith: base, current: changed, state: .stopped))
        XCTAssertFalse(needsRestart(startedWith: base, current: changed, state: .stopping))
        XCTAssertFalse(needsRestart(startedWith: base, current: base, state: .running))
        XCTAssertTrue(needsRestart(startedWith: base, current: changed, state: .running))
        XCTAssertTrue(needsRestart(startedWith: base, current: changed, state: .starting))
    }
}
