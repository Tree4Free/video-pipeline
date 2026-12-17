import XCTest

@testable import HashWorkerCore

final class LaunchSpecTests: XCTestCase {
    private let layout = BundleLayout(
        resourcesURL: URL(fileURLWithPath: "/Applications/Video Pipeline Worker.app/Contents/Resources"))

    func testTokenStaysOffTheCommandLine() {
        let settings = WorkerSettings(
            serverURL: " http://nas:8080 ", workerName: "Mac mini", concurrency: 3, access: .auto,
            sharedRoot: "/Volumes/videos")
        let spec = LaunchSpec.make(
            settings: settings, sync: SettingsSyncState(revision: 7, localChanges: true), token: "vpw_secret\n",
            layout: layout,
            workDirectory: URL(fileURLWithPath: "/tmp/work"),
            inheritedEnvironment: ["PATH": "/usr/bin", "VP_SERVER_URL": "http://other", "RUST_LOG": "debug"])
        XCTAssertEqual(
            spec.executable.path, "/Applications/Video Pipeline Worker.app/Contents/Resources/bin/vp-hash-worker")
        XCTAssertFalse(spec.arguments.contains { $0.contains("vpw_secret") })
        XCTAssertEqual(spec.environment["VP_WORKER_TOKEN"], "vpw_secret")
        XCTAssertNil(spec.environment["VP_SERVER_URL"])
        XCTAssertEqual(spec.environment["PATH"], "/usr/bin")
        XCTAssertEqual(spec.environment["RUST_LOG"], "debug")
        XCTAssertEqual(
            spec.arguments,
            [
                "--status-json", "--exit-with-parent",
                "--server", "http://nas:8080",
                "--concurrency", "3",
                "--access", "auto",
                "--work-dir", "/tmp/work",
                "--ffmpeg", "/Applications/Video Pipeline Worker.app/Contents/Resources/bin/ffmpeg",
                "--ffprobe", "/Applications/Video Pipeline Worker.app/Contents/Resources/bin/ffprobe",
                "--sync-settings",
                "--settings-revision", "7",
                "--settings-changed",
                "--name", "Mac mini",
                "--shared-root", "/Volumes/videos",
            ])
    }

    func testDownloadIgnoresTheSharedFolder() {
        let settings = WorkerSettings(serverURL: "http://nas", access: .download, sharedRoot: "/Volumes/videos")
        let spec = LaunchSpec.make(
            settings: settings, token: "t", layout: layout, workDirectory: URL(fileURLWithPath: "/tmp"),
            inheritedEnvironment: [:])
        XCTAssertFalse(spec.arguments.contains("--shared-root"))
        XCTAssertFalse(spec.arguments.contains("--name"))
        XCTAssertFalse(spec.arguments.contains("--settings-changed"))
        XCTAssertTrue(spec.arguments.contains("--sync-settings"))
        XCTAssertEqual(spec.environment["RUST_LOG"], "info")
    }
}
