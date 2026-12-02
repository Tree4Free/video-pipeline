import Foundation
import XCTest

@testable import VideoPipelineCore

final class LaunchSpecTests: XCTestCase {
    private let app = "/Applications/VideoPipeline.app"
    private let base = ["HOME": "/Users/me", "USER": "me", "SECRET_TOKEN": "leak"]

    private func settings() -> AppSettings {
        AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
    }

    private func spec(
        _ role: ServiceRole, settings: AppSettings? = nil, password: String? = "pw",
        bundle: String? = "/Applications/VideoPipeline.app", binExists: Bool = true
    ) -> (LaunchCommand, [String: String]) {
        launchSpec(
            role: role, settings: settings ?? self.settings(), password: password,
            appBundlePath: bundle, bundleBinExists: binExists, base: base)
    }

    func testEncoderInBundle() {
        let (command, env) = spec(.encoder)
        XCTAssertEqual(command, LaunchCommand(executable: app + "/Contents/Resources/bin/vp-encoder"))
        XCTAssertEqual(env["VP_EXIT_WITH_PARENT"], "1")
        XCTAssertEqual(env["VP_FFMPEG"], app + "/Contents/Resources/bin/ffmpeg")
        XCTAssertNil(env["SECRET_TOKEN"])
    }

    func testHasherInBundle() {
        let (command, env) = spec(.hashWorker)
        XCTAssertEqual(command.executable, app + "/Contents/Resources/python/bin/python3")
        XCTAssertEqual(command.arguments, ["-I", "-B", "-u", "-m", "hash_service", "worker"])
        XCTAssertEqual(env["VP_EXIT_WITH_PARENT"], "1")
    }

    func testSameKeysAsChildEnvironmentPlusExitWithParent() {
        let s = settings()
        let tools = ResolvedTools.resolve(
            overrides: s.toolOverrides, bundleBinDirectory: app + "/Contents/Resources/bin")
        for role in ServiceRole.allCases {
            let plain = ChildEnvironment.make(role: role, settings: s, password: "pw", tools: tools, base: base)
            let (_, env) = spec(role)
            XCTAssertEqual(Set(env.keys), Set(plain.keys).union(["VP_EXIT_WITH_PARENT"]))
        }
    }

    func testWithoutBundleBinNoBundledPaths() {
        let (command, env) = spec(.encoder, binExists: false)
        XCTAssertEqual(command.executable, "vp-encoder")
        XCTAssertEqual(env["VP_FFMPEG"], "ffmpeg")
        let (noBundle, env2) = spec(.hashWorker, bundle: nil, binExists: true)
        XCTAssertEqual(noBundle, LaunchCommand(executable: "vp-hash-service", arguments: ["worker"]))
        XCTAssertEqual(env2["VP_EXIT_WITH_PARENT"], "1")
        let (encoder, env3) = spec(.encoder, bundle: nil, binExists: true)
        XCTAssertEqual(encoder.executable, "vp-encoder")
        XCTAssertEqual(env3["VP_SVTAV1"], "SvtAv1EncApp")
    }

    func testOverrides() {
        var s = settings()
        s.toolOverrides = ToolOverrides(vpEncoder: "/dev/vp-encoder", hashWorker: "/dev/vp-hash-service")
        XCTAssertEqual(spec(.encoder, settings: s).0.executable, "/dev/vp-encoder")
        XCTAssertEqual(
            spec(.hashWorker, settings: s).0,
            LaunchCommand(executable: "/dev/vp-hash-service", arguments: ["worker"]))
    }

    func testPasswordOnlyWithUserAndPassword() {
        XCTAssertEqual(spec(.encoder).1["VP_NATS_PASSWORD"], "pw")
        XCTAssertNil(spec(.encoder, password: nil).1["VP_NATS_PASSWORD"])
        XCTAssertNil(spec(.encoder, password: "").1["VP_NATS_PASSWORD"])
        var s = settings()
        s.encoderNatsUser = ""
        XCTAssertNil(spec(.encoder, settings: s).1["VP_NATS_PASSWORD"])
    }
}
