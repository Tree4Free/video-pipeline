import Foundation
import XCTest

@testable import VideoPipelineCore

final class ChildEnvironmentTests: XCTestCase {
    private let bin = "/Applications/VideoPipeline.app/Contents/Resources/bin"

    private func settings() -> AppSettings {
        var s = AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
        s.storageRoot = "/Volumes/media"
        s.natsCAFile = "/Users/me/ca.pem"
        return s
    }

    private func tools() -> ResolvedTools {
        ResolvedTools.resolve(overrides: ToolOverrides(), bundleBinDirectory: bin)
    }

    private let base = [
        "HOME": "/Users/me", "USER": "me", "LOGNAME": "me", "TMPDIR": "/tmp/x", "LANG": "en_US.UTF-8",
        "SECRET_TOKEN": "leak", "PATH": "/opt/homebrew/bin",
    ]

    func testEncoderKeys() {
        let env = ChildEnvironment.make(
            role: .encoder, settings: settings(), password: "pw", tools: tools(), base: base)
        XCTAssertEqual(
            env.keys.sorted(),
            [
                "HOME", "LANG", "LOGNAME", "PATH", "RUST_LOG", "TMPDIR", "USER", "VP_FFMPEG", "VP_FFPROBE",
                "VP_INSTANCE", "VP_LOG_FORMAT", "VP_NATS_CA_FILE", "VP_NATS_PASSWORD", "VP_NATS_URL", "VP_NATS_USER",
                "VP_STORAGE_ROOT", "VP_SVTAV1", "VP_WORKDIR",
            ])
        XCTAssertEqual(env["VP_NATS_USER"], "encoder")
        XCTAssertEqual(env["VP_NATS_PASSWORD"], "pw")
        XCTAssertEqual(env["VP_FFMPEG"], bin + "/ffmpeg")
        XCTAssertEqual(env["VP_SVTAV1"], bin + "/SvtAv1EncApp")
        XCTAssertEqual(env["VP_WORKDIR"], "/Users/me/Library/Application Support/VideoPipeline/encoder-work")
        XCTAssertEqual(env["VP_INSTANCE"], "mac")
        XCTAssertEqual(env["RUST_LOG"], "info")
        XCTAssertEqual(env["VP_LOG_FORMAT"], "json")
    }

    func testHasherKeys() {
        let env = ChildEnvironment.make(
            role: .hashWorker, settings: settings(), password: "pw", tools: tools(), base: base)
        XCTAssertEqual(
            env.keys.sorted(),
            [
                "HOME", "LANG", "LOGNAME", "PATH", "TMPDIR", "USER", "VP_INSTANCE", "VP_LOG_FORMAT", "VP_LOG_LEVEL",
                "VP_NATS_CA_FILE", "VP_NATS_PASSWORD", "VP_NATS_URL", "VP_NATS_USER", "VP_STORAGE_ROOT",
            ])
        XCTAssertEqual(env["VP_NATS_USER"], "hash-worker")
        XCTAssertEqual(env["VP_LOG_LEVEL"], "INFO")
    }

    func testPasswordOnlyTogetherWithUser() {
        var s = settings()
        let noPassword = ChildEnvironment.make(role: .encoder, settings: s, password: nil, tools: tools(), base: base)
        XCTAssertNil(noPassword["VP_NATS_PASSWORD"])
        XCTAssertNil(noPassword["VP_NATS_USER"])
        let emptyPassword = ChildEnvironment.make(
            role: .encoder, settings: s, password: "", tools: tools(), base: base)
        XCTAssertNil(emptyPassword["VP_NATS_PASSWORD"])
        s.encoderNatsUser = ""
        let noUser = ChildEnvironment.make(role: .encoder, settings: s, password: "pw", tools: tools(), base: base)
        XCTAssertNil(noUser["VP_NATS_PASSWORD"])
        XCTAssertNil(noUser["VP_NATS_USER"])
    }

    func testOptionalValuesOmitted() {
        var s = settings()
        s.natsCAFile = ""
        s.storageRoot = ""
        let env = ChildEnvironment.make(role: .encoder, settings: s, password: "pw", tools: tools(), base: base)
        XCTAssertNil(env["VP_NATS_CA_FILE"])
        XCTAssertNil(env["VP_STORAGE_ROOT"])
        XCTAssertNil(env["VP_XAV"])
    }

    func testXavOnlyWithOverride() {
        var overrides = ToolOverrides()
        overrides.xav = "/opt/xav"
        let t = ResolvedTools.resolve(overrides: overrides, bundleBinDirectory: bin)
        let env = ChildEnvironment.make(role: .encoder, settings: settings(), password: "pw", tools: t, base: base)
        XCTAssertEqual(env["VP_XAV"], "/opt/xav")
        let hasher = ChildEnvironment.make(
            role: .hashWorker, settings: settings(), password: "pw", tools: t, base: base)
        XCTAssertNil(hasher["VP_XAV"])
    }

    func testPathStartsWithBinAndHasNoHomebrew() {
        let env = ChildEnvironment.make(
            role: .hashWorker, settings: settings(), password: "pw", tools: tools(), base: base)
        let path = env["PATH"] ?? ""
        XCTAssertTrue(path.hasPrefix(bin + ":"))
        XCTAssertFalse(path.contains("/opt/homebrew"))
        XCTAssertTrue(path.hasSuffix("/usr/bin:/bin:/usr/sbin:/sbin"))
    }

    func testOverriddenFfmpegDirectoryIsOnPath() {
        var overrides = ToolOverrides()
        overrides.ffmpeg = "/opt/tools/ffmpeg"
        let t = ResolvedTools.resolve(overrides: overrides, bundleBinDirectory: bin)
        let env = ChildEnvironment.make(
            role: .hashWorker, settings: settings(), password: "pw", tools: t, base: base)
        XCTAssertEqual(env["PATH"], "\(bin):/opt/tools:/usr/bin:/bin:/usr/sbin:/sbin")
    }

    func testOnlyWhitelistedBaseVariablesPassThrough() {
        let env = ChildEnvironment.make(
            role: .encoder, settings: settings(), password: "pw", tools: tools(), base: base)
        XCTAssertNil(env["SECRET_TOKEN"])
        XCTAssertEqual(env["HOME"], "/Users/me")
        XCTAssertEqual(env["TMPDIR"], "/tmp/x")
    }

    func testLogLevelMapping() {
        var s = settings()
        s.logLevel = .trace
        let encoder = ChildEnvironment.make(role: .encoder, settings: s, password: "pw", tools: tools(), base: base)
        XCTAssertEqual(encoder["RUST_LOG"], "trace")
        let hasher = ChildEnvironment.make(role: .hashWorker, settings: s, password: "pw", tools: tools(), base: base)
        XCTAssertEqual(hasher["VP_LOG_LEVEL"], "DEBUG")
        s.logLevel = .warn
        let warn = ChildEnvironment.make(role: .hashWorker, settings: s, password: "pw", tools: tools(), base: base)
        XCTAssertEqual(warn["VP_LOG_LEVEL"], "WARNING")
    }

    func testResolveFallsBackToBareNames() {
        let t = ResolvedTools.resolve(overrides: ToolOverrides(), bundleBinDirectory: nil)
        XCTAssertEqual(t.ffmpeg, "ffmpeg")
        XCTAssertEqual(t.svtav1, "SvtAv1EncApp")
        XCTAssertNil(t.binDirectory)
    }

    func testBundleLayout() {
        XCTAssertEqual(BundleLayout.binDirectory(appBundlePath: "/Applications/VideoPipeline.app/"), bin)
    }
}
