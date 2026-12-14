import Foundation
import XCTest

@testable import VideoPipelineCore

final class AppUpdateTests: XCTestCase {
    private let sha = String(repeating: "ab", count: 32)

    private func releaseJSON(
        tag: String, draft: Bool = false, prerelease: Bool = false, assetName: String = UpdateFeed.archiveName,
        digest: String? = nil, url: String? = nil
    ) -> String {
        let digestValue = digest.map { "\"\($0)\"" } ?? "null"
        let downloadURL = url ?? "https://github.com/Tree4Free/video-pipeline/releases/download/\(tag)/\(assetName)"
        return """
            {"tag_name": "\(tag)", "draft": \(draft), "prerelease": \(prerelease),
             "html_url": "https://github.com/Tree4Free/video-pipeline/releases/tag/\(tag)", "body": "notes",
             "assets": [{"name": "\(assetName)", "size": 1234, "digest": \(digestValue),
                         "browser_download_url": "\(downloadURL)"}]}
            """
    }

    private func decode(_ releases: [String]) throws -> [AppRelease] {
        try UpdateFeed.releases(fromJSON: Data("[\(releases.joined(separator: ","))]".utf8))
    }

    func testParseTag() {
        XCTAssertEqual(UpdateFeed.parseTag("macos-app-v0.1.0-build.123")?.version, "0.1.0")
        XCTAssertEqual(UpdateFeed.parseTag("macos-app-v0.1.0-build.123")?.build, 123)
        XCTAssertEqual(UpdateFeed.parseTag("macos-app-v1.2.0-rc.1-build.7")?.version, "1.2.0-rc.1")
        XCTAssertNil(UpdateFeed.parseTag("v0.1.0"))
        XCTAssertNil(UpdateFeed.parseTag("macos-app-v0.1.0"))
        XCTAssertNil(UpdateFeed.parseTag("macos-app-v-build.3"))
        XCTAssertNil(UpdateFeed.parseTag("macos-app-v0.1.0-build."))
        XCTAssertNil(UpdateFeed.parseTag("macos-app-v0.1.0-build.12a"))
        XCTAssertNil(UpdateFeed.parseTag("macos-app-v0.1.0-build.0"))
        XCTAssertNil(UpdateFeed.parseTag("macos-app-v0.1.0-build.-4"))
    }

    func testSha256FromDigest() {
        XCTAssertEqual(UpdateFeed.sha256Hex(fromDigest: "sha256:" + sha.uppercased()), sha)
        XCTAssertNil(UpdateFeed.sha256Hex(fromDigest: nil))
        XCTAssertNil(UpdateFeed.sha256Hex(fromDigest: "sha512:" + sha))
        XCTAssertNil(UpdateFeed.sha256Hex(fromDigest: "sha256:abc"))
        XCTAssertNil(UpdateFeed.sha256Hex(fromDigest: "sha256:" + String(repeating: "zz", count: 32)))
    }

    func testDecodesAppRelease() throws {
        let releases = try decode([releaseJSON(tag: "macos-app-v0.1.0-build.42", digest: "sha256:\(sha)")])
        XCTAssertEqual(releases.count, 1)
        let release = try XCTUnwrap(releases.first)
        XCTAssertEqual(release.build, 42)
        XCTAssertEqual(release.displayVersion, "0.1.0 (42)")
        XCTAssertEqual(release.archiveSHA256, sha)
        XCTAssertEqual(release.archiveSize, 1234)
        XCTAssertEqual(release.notes, "notes")
        XCTAssertEqual(
            release.archiveURL.absoluteString,
            "https://github.com/Tree4Free/video-pipeline/releases/download/macos-app-v0.1.0-build.42/"
                + UpdateFeed.archiveName)
    }

    func testSkipsUnusableReleases() throws {
        let digest = "sha256:\(sha)"
        let releases = try decode([
            releaseJSON(tag: "macos-app-v0.1.0-build.1", draft: true, digest: digest),
            releaseJSON(tag: "macos-app-v0.1.0-build.2", prerelease: true, digest: digest),
            releaseJSON(tag: "v0.7.0", digest: digest),
            releaseJSON(tag: "macos-app-v0.1.0-build.3", assetName: "other.zip", digest: digest),
            releaseJSON(tag: "macos-app-v0.1.0-build.4"),
            releaseJSON(tag: "macos-app-v0.1.0-build.5", digest: digest, url: "http://example.com/a.zip"),
            releaseJSON(tag: "macos-app-v0.1.0-build.6", digest: digest),
        ])
        XCTAssertEqual(releases.map(\.build), [6])
    }

    func testRejectsMalformedJSON() {
        XCTAssertThrowsError(try UpdateFeed.releases(fromJSON: Data("{\"message\": \"rate limited\"}".utf8)))
    }

    func testNewest() throws {
        let digest = "sha256:\(sha)"
        let releases = try decode([
            releaseJSON(tag: "macos-app-v0.1.0-build.10", digest: digest),
            releaseJSON(tag: "macos-app-v0.1.0-build.30", digest: digest),
            releaseJSON(tag: "macos-app-v0.1.0-build.20", digest: digest),
        ])
        XCTAssertEqual(UpdateFeed.newest(in: releases, newerThan: 5)?.build, 30)
        XCTAssertEqual(UpdateFeed.newest(in: releases, newerThan: 29)?.build, 30)
        XCTAssertNil(UpdateFeed.newest(in: releases, newerThan: 30))
        XCTAssertNil(UpdateFeed.newest(in: [], newerThan: 0))
    }

    func testCurrentBuild() {
        XCTAssertEqual(UpdateFeed.currentBuild(infoDictionary: ["CFBundleVersion": "96"]), 96)
        XCTAssertNil(UpdateFeed.currentBuild(infoDictionary: ["CFBundleVersion": "@BUILD@"]))
        XCTAssertNil(UpdateFeed.currentBuild(infoDictionary: ["CFBundleVersion": "0"]))
        XCTAssertNil(UpdateFeed.currentBuild(infoDictionary: nil))
    }

    func testInstallBlocker() {
        XCTAssertNil(UpdateInstaller.installBlocker(appPath: "/Applications/VideoPipeline.app", parentWritable: true))
        XCTAssertEqual(
            UpdateInstaller.installBlocker(appPath: "/Applications/VideoPipeline.app", parentWritable: false),
            .notWritable(folder: "/Applications"))
        XCTAssertEqual(
            UpdateInstaller.installBlocker(
                appPath: "/private/var/folders/x/T/AppTranslocation/ABC/d/VideoPipeline.app", parentWritable: false),
            .translocated)
        XCTAssertEqual(
            UpdateInstaller.installBlocker(appPath: "/tmp/.build/release/VideoPipeline", parentWritable: true),
            .notBundled)
    }

    func testSwapArgumentsPassPathsPositionally() {
        let args = UpdateInstaller.swapArguments(
            pid: 42, installedApp: "/Applications/Video Pipeline.app", newApp: "/tmp/x/$(evil).app",
            backup: "/tmp/x/old.app", relaunch: true)
        XCTAssertEqual(args.count, 8)
        XCTAssertEqual(args[0], "-c")
        XCTAssertEqual(args[1], UpdateInstaller.swapScript)
        XCTAssertEqual(
            Array(args[2...]),
            [
                "sh", "42", "/Applications/Video Pipeline.app", "/tmp/x/$(evil).app", "/tmp/x/old.app", "1",
            ])
        XCTAssertFalse(UpdateInstaller.swapScript.contains("Applications"))
    }

    /// Runs the real script with stubbed `open`/`xattr` against a finished pid.
    func testSwapScriptReplacesAppAndRelaunches() throws {
        let result = try runSwap(relaunch: true)
        XCTAssertEqual(result.status, 0)
        XCTAssertEqual(result.marker, "new")
        XCTAssertEqual(result.backupMarker, "old")
        XCTAssertEqual(result.opened, [result.app])
    }

    func testSwapScriptWithoutRelaunch() throws {
        let result = try runSwap(relaunch: false)
        XCTAssertEqual(result.status, 0)
        XCTAssertEqual(result.marker, "new")
        XCTAssertEqual(result.opened, [])
    }

    func testSwapScriptRollsBackWhenNewAppIsMissing() throws {
        let result = try runSwap(relaunch: true, removeNewApp: true)
        XCTAssertEqual(result.status, 1)
        XCTAssertEqual(result.marker, "old")
        XCTAssertEqual(result.opened, [result.app])
    }

    private struct SwapResult {
        let status: Int32
        let app: String
        let marker: String?
        let backupMarker: String?
        let opened: [String]
    }

    private func runSwap(relaunch: Bool, removeNewApp: Bool = false) throws -> SwapResult {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let stubs = root.appendingPathComponent("bin")
        try FileManager.default.createDirectory(at: stubs, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let opened = root.appendingPathComponent("opened")
        for tool in ["open", "xattr"] {
            let stub = stubs.appendingPathComponent(tool)
            let body = tool == "open" ? "echo \"$1\" >> \"\(opened.path)\"\n" : "exit 0\n"
            try ("#!/bin/sh\n" + body).write(to: stub, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: stub.path)
        }
        let app = root.appendingPathComponent("Video Pipeline.app")
        let new = root.appendingPathComponent("staging/VideoPipeline.app")
        let old = root.appendingPathComponent("staging/old.app")
        try FileManager.default.createDirectory(at: app, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: new, withIntermediateDirectories: true)
        try "old".write(to: app.appendingPathComponent("marker"), atomically: true, encoding: .utf8)
        try "new".write(to: new.appendingPathComponent("marker"), atomically: true, encoding: .utf8)
        if removeNewApp { try FileManager.default.removeItem(at: new) }

        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        // A pid that has certainly exited: a just-finished child.
        let finished = Process()
        finished.executableURL = URL(fileURLWithPath: "/bin/sh")
        finished.arguments = ["-c", "exit 0"]
        try finished.run()
        finished.waitUntilExit()
        process.arguments = UpdateInstaller.swapArguments(
            pid: finished.processIdentifier, installedApp: app.path, newApp: new.path, backup: old.path,
            relaunch: relaunch)
        process.environment = ["PATH": "\(stubs.path):/usr/bin:/bin"]
        try process.run()
        process.waitUntilExit()

        let openedText = (try? String(contentsOf: opened, encoding: .utf8)) ?? ""
        return SwapResult(
            status: process.terminationStatus, app: app.path,
            marker: try? String(contentsOf: app.appendingPathComponent("marker"), encoding: .utf8),
            backupMarker: try? String(contentsOf: old.appendingPathComponent("marker"), encoding: .utf8),
            opened: openedText.split(separator: "\n").map(String.init))
    }
}
