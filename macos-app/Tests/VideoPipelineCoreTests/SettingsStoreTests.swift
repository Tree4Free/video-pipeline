import Foundation
import XCTest

@testable import VideoPipelineCore

final class SettingsStoreTests: XCTestCase {
    private func makeDefaults() -> (UserDefaults, String) {
        let suite = "vp-test-" + UUID().uuidString
        return (UserDefaults(suiteName: suite)!, suite)
    }

    func testUserDefaultsRoundTrip() throws {
        let (defaults, suite) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = UserDefaultsSettingsStore(defaults: defaults)
        XCTAssertNil(store.load())
        var s = AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
        s.storageRoot = "/Volumes/media"
        s.logLevel = .trace
        try store.save(s)
        XCTAssertEqual(store.load(), s)
        // A second store on the same defaults sees the same data (survives "restart").
        XCTAssertEqual(UserDefaultsSettingsStore(defaults: defaults).load(), s)
    }

    func testCorruptDataLoadsAsNil() {
        let (defaults, suite) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(Data("not json".utf8), forKey: UserDefaultsSettingsStore.key)
        XCTAssertNil(UserDefaultsSettingsStore(defaults: defaults).load())
    }

    func testLoadSettingsFallsBackToDefaults() {
        let store = InMemorySettingsStore()
        let s = loadSettings(store: store, hostName: "Mac-mini.local", homeDirectory: "/Users/me")
        XCTAssertEqual(s, AppSettings.defaults(hostName: "Mac-mini.local", homeDirectory: "/Users/me"))
    }

    func testLoadSettingsFillsEmptyFields() {
        var stored = AppSettings.defaults(hostName: "x", homeDirectory: "/h")
        stored.instanceHost = ""
        stored.encoderWorkdir = ""
        stored.storageRoot = "/Volumes/media"
        let store = InMemorySettingsStore(settings: stored)
        let s = loadSettings(store: store, hostName: "mini.local", homeDirectory: "/Users/me")
        XCTAssertEqual(s.instanceHost, "mini")
        XCTAssertEqual(s.encoderWorkdir, "/Users/me/Library/Application Support/VideoPipeline/encoder-work")
        XCTAssertEqual(s.storageRoot, "/Volumes/media")
    }

    func testInMemorySecretStore() throws {
        let secrets = InMemorySecretStore()
        XCTAssertFalse(secrets.hasPassword(for: .encoder))
        XCTAssertNil(try secrets.password(for: .encoder))
        try secrets.setPassword("a", for: .encoder)
        try secrets.setPassword("b", for: .hashWorker)
        XCTAssertEqual(try secrets.password(for: .encoder), "a")
        try secrets.setPassword("c", for: .encoder)
        XCTAssertEqual(try secrets.password(for: .encoder), "c")
        XCTAssertEqual(try secrets.password(for: .hashWorker), "b")
        try secrets.deletePassword(for: .encoder)
        XCTAssertFalse(secrets.hasPassword(for: .encoder))
        XCTAssertTrue(secrets.hasPassword(for: .hashWorker))
    }

    func testSecretErrorDescriptionHasNoSecret() {
        XCTAssertFalse(SecretStoreError.failure(code: -25300).description.contains("pw"))
    }
}
