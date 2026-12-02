import Foundation
import XCTest

@testable import VideoPipelineCore

final class LaunchCommandTests: XCTestCase {
    private let app = "/Applications/VideoPipeline.app"

    func testBundledHasherUsesEmbeddedPython() {
        let command = LaunchCommand.hasher(overrides: ToolOverrides(), appBundlePath: app)
        XCTAssertEqual(command.executable, app + "/Contents/Resources/python/bin/python3")
        XCTAssertEqual(command.arguments, ["-I", "-B", "-u", "-m", "hash_service", "worker"])
    }

    func testHashWorkerOverrideWins() {
        let command = LaunchCommand.hasher(
            overrides: ToolOverrides(hashWorker: "/dev/venv/bin/vp-hash-service"), appBundlePath: app)
        XCTAssertEqual(command, LaunchCommand(executable: "/dev/venv/bin/vp-hash-service", arguments: ["worker"]))
    }

    func testEmptyOverrideCountsAsUnset() {
        let command = LaunchCommand.hasher(overrides: ToolOverrides(hashWorker: ""), appBundlePath: app)
        XCTAssertEqual(command.executable, app + "/Contents/Resources/python/bin/python3")
    }

    func testWithoutBundleUsesPath() {
        let command = LaunchCommand.hasher(overrides: ToolOverrides(), appBundlePath: nil)
        XCTAssertEqual(command, LaunchCommand(executable: "vp-hash-service", arguments: ["worker"]))
    }

    func testEncoderUsesResolvedPathWithoutArguments() {
        let tools = ResolvedTools.resolve(
            overrides: ToolOverrides(), bundleBinDirectory: BundleLayout.binDirectory(appBundlePath: app))
        let command = LaunchCommand.encoder(tools: tools)
        XCTAssertEqual(command.executable, app + "/Contents/Resources/bin/vp-encoder")
        XCTAssertEqual(command.arguments, [])
    }

    func testPythonExecutableIgnoresTrailingSlash() {
        XCTAssertEqual(
            BundleLayout.pythonExecutable(appBundlePath: app + "/"),
            app + "/Contents/Resources/python/bin/python3")
    }
}
