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

    func testSyncStateFollowsLocalEdits() {
        let old = WorkerSettings(serverURL: "http://nas", workerName: "Mac", concurrency: 2)
        let state = SettingsSyncState(revision: 4)
        var other = old
        other.preventSleep.toggle()
        XCTAssertEqual(state.afterSaving(other, over: old), state, "other settings are not synced")
        var renamed = old
        renamed.workerName = " Mac "
        XCTAssertFalse(state.afterSaving(renamed, over: old).localChanges, "spaces do not count")
        var faster = old
        faster.concurrency = 4
        XCTAssertEqual(state.afterSaving(faster, over: old), SettingsSyncState(revision: 4, localChanges: true))
    }

    func testServerValuesAreClamped() {
        let settings = WorkerSettings(serverURL: "http://nas", workerName: "Mac", concurrency: 2)
        let synced = settings.applyingServer(name: "Studio", maxConcurrent: 500)
        XCTAssertEqual(synced.workerName, "Studio")
        XCTAssertEqual(synced.concurrency, WorkerSettings.maxConcurrency)
        XCTAssertEqual(synced.serverURL, "http://nas")
    }

    func testSyncStoreRoundTrip() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "SettingsTests-\(UUID().uuidString)"))
        let store = SettingsStore(defaults: defaults)
        XCTAssertEqual(store.loadSync(), SettingsSyncState())
        store.saveSync(SettingsSyncState(revision: 9, localChanges: true))
        XCTAssertEqual(store.loadSync(), SettingsSyncState(revision: 9, localChanges: true))
    }
}
