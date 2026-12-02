import Foundation
import XCTest

@testable import VideoPipelineCore

final class AppSettingsTests: XCTestCase {
    func testDefaults() {
        let s = AppSettings.defaults(hostName: "Mac-mini.local", homeDirectory: "/Users/me")
        XCTAssertEqual(s.natsURL, "tls://nas.local:4222")
        XCTAssertEqual(s.encoderNatsUser, "encoder")
        XCTAssertEqual(s.hasherNatsUser, "hash-worker")
        XCTAssertEqual(s.instanceHost, "Mac-mini")
        XCTAssertEqual(s.storageRoot, "")
        XCTAssertEqual(s.encoderWorkdir, "/Users/me/Library/Application Support/VideoPipeline/encoder-work")
        XCTAssertEqual(s.logLevel, .info)
        XCTAssertNil(s.natsCAFile)
    }

    func testNatsUserPerRole() {
        var s = AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
        s.encoderNatsUser = "enc"
        s.hasherNatsUser = "hash"
        XCTAssertEqual(s.natsUser(for: .encoder), "enc")
        XCTAssertEqual(s.natsUser(for: .hashWorker), "hash")
    }

    func testJSONRoundTrip() throws {
        var s = AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
        s.natsCAFile = "/Users/me/ca.pem"
        s.storageRoot = "/Volumes/media"
        s.logLevel = .debug
        s.toolOverrides.ffmpeg = "/opt/ffmpeg"
        let data = try JSONEncoder().encode(s)
        XCTAssertEqual(try JSONDecoder().decode(AppSettings.self, from: data), s)
    }

    func testDecodingMissingKeysUsesDefaultsAndIgnoresUnknownKeys() throws {
        let json = #"{"natsURL":"nats://10.0.0.2","somethingNew":42}"#
        let s = try JSONDecoder().decode(AppSettings.self, from: Data(json.utf8))
        XCTAssertEqual(s.natsURL, "nats://10.0.0.2")
        XCTAssertEqual(s.encoderNatsUser, "encoder")
        XCTAssertEqual(s.hasherNatsUser, "hash-worker")
        XCTAssertEqual(s.logLevel, .info)
        XCTAssertEqual(s.version, AppSettings.currentVersion)
    }

    func testEncodedSettingsContainNoPasswordKey() throws {
        let s = AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
        let data = try JSONEncoder().encode(s)
        let text = String(decoding: data, as: UTF8.self).lowercased()
        XCTAssertFalse(text.contains("password"))
    }

    func testLogLevelMapping() {
        XCTAssertEqual(LogLevel.trace.rustFilter, "trace")
        XCTAssertEqual(LogLevel.trace.pythonLevel, "DEBUG")
        XCTAssertEqual(LogLevel.warn.rustFilter, "warn")
        XCTAssertEqual(LogLevel.warn.pythonLevel, "WARNING")
        XCTAssertEqual(LogLevel.error.pythonLevel, "ERROR")
        XCTAssertEqual(LogLevel.info.pythonLevel, "INFO")
    }
}
