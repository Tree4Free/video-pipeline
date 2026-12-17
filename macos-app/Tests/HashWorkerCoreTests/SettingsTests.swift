import XCTest

@testable import HashWorkerCore

final class SettingsTests: XCTestCase {
    func testDefaultsNeedServerAndToken() {
        let issues = WorkerSettings().issues(hasToken: false)
        XCTAssertEqual(issues.count, 2, "\(issues)")
    }

    func testValidSettings() {
        let settings = WorkerSettings(serverURL: "http://nas.local:8080", concurrency: 4)
        XCTAssertEqual(settings.issues(hasToken: true), [])
        XCTAssertEqual(WorkerSettings(serverURL: "https://videos.home/").issues(hasToken: true), [])
    }

    func testInvalidSettings() {
        XCTAssertEqual(WorkerSettings(serverURL: "nas.local:8080").issues(hasToken: true).count, 1)
        XCTAssertEqual(WorkerSettings(serverURL: "ftp://nas").issues(hasToken: true).count, 1)
        XCTAssertEqual(WorkerSettings(serverURL: "http://nas/api").issues(hasToken: true).count, 1)
        XCTAssertEqual(WorkerSettings(serverURL: "http://nas", concurrency: 0).issues(hasToken: true).count, 1)
        XCTAssertEqual(WorkerSettings(serverURL: "http://nas", access: .shared).issues(hasToken: true).count, 1)
        XCTAssertEqual(
            WorkerSettings(serverURL: "http://nas", sharedRoot: "Volumes/videos").issues(hasToken: true).count, 1)
    }

    func testStoreRoundTrip() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "SettingsTests-\(UUID().uuidString)"))
        let store = SettingsStore(defaults: defaults)
        XCTAssertEqual(store.load(), WorkerSettings())
        let settings = WorkerSettings(
            serverURL: "http://nas:8080", workerName: "Mac", concurrency: 3, access: .shared,
            sharedRoot: "/Volumes/videos", runOnLaunch: false, preventSleep: false)
        store.save(settings)
        XCTAssertEqual(store.load(), settings)
    }
}
