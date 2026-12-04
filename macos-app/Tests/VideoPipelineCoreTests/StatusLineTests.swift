import Foundation
import XCTest

@testable import VideoPipelineCore

final class StatusLineTests: XCTestCase {
    private static let repoRoot = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().deletingLastPathComponent()

    private func exampleData(_ name: String) throws -> Data {
        try Data(contentsOf: StatusLineTests.repoRoot.appendingPathComponent("schemas/examples/\(name).v1.json"))
    }

    private func exampleObject(_ name: String) throws -> [String: Any] {
        let raw = try JSONSerialization.jsonObject(with: try exampleData(name))
        return try XCTUnwrap(raw as? [String: Any])
    }

    /// The line the writer produces (#303): `{"subject", "event"[, "data_omitted"]}`.
    private func wrapped(subject: String, event: [String: Any], omitted: Bool = false) throws -> String {
        var object: [String: Any] = ["subject": subject, "event": event]
        if omitted {
            object["data_omitted"] = true
        }
        let data = try JSONSerialization.data(withJSONObject: object)
        return String(decoding: data, as: UTF8.self)
    }

    private let exampleVideoID = "01JD7W3K5Q8Z9X2M4N6P8R0T1V"
    // 2026-11-23T19:44:12.381Z and 2026-11-23T08:00:00Z
    private let exampleTime = 1_795_463_052.381
    private let exampleStart = 1_795_420_800.0

    // MARK: - Examples from schemas/examples

    func testHeartbeatExample() throws {
        let event = StatusLine.parseEnvelope(type: "service.heartbeat", json: try exampleData("service.heartbeat"))
        guard case .heartbeat(let beat)? = event else {
            return XCTFail("expected heartbeat, got \(String(describing: event))")
        }
        XCTAssertEqual(beat.status, "running")
        XCTAssertNil(beat.statusDetail)
        XCTAssertEqual(beat.intervalS, 10)
        XCTAssertEqual(beat.activeJobs, 2)
        XCTAssertEqual(try XCTUnwrap(beat.startedAt).timeIntervalSince1970, exampleStart, accuracy: 0.001)
    }

    func testProgressExample() throws {
        let event = StatusLine.parseEnvelope(type: "encode.progress", json: try exampleData("encode.progress"))
        XCTAssertEqual(
            event,
            .encodeProgress(
                EncodeProgress(
                    videoID: exampleVideoID, profile: "av1-svt-essential", attempt: 1, percent: 42.5, fps: 31.2,
                    speed: 1.25, etaS: 420)))
    }

    func testOtherEncodeExamples() throws {
        let ref = JobRef(videoID: exampleVideoID, profile: "av1-svt-essential", attempt: 1)
        XCTAssertEqual(
            StatusLine.parseEnvelope(type: "encode.started", json: try exampleData("encode.started")),
            .encodeStarted(ref))
        XCTAssertEqual(
            StatusLine.parseEnvelope(type: "encode.completed", json: try exampleData("encode.completed")),
            .encodeCompleted(ref))
        XCTAssertEqual(
            StatusLine.parseEnvelope(type: "encode.failed", json: try exampleData("encode.failed")),
            .encodeFailed(ref, error: "SvtAv1EncApp exited with code 1", willRetry: true))
    }

    func testVideoExamples() throws {
        XCTAssertEqual(
            StatusLine.parseEnvelope(type: "video.hashed", json: try exampleData("video.hashed")),
            .videoHashed(videoID: exampleVideoID))
        XCTAssertEqual(
            StatusLine.parseEnvelope(type: "video.rejected", json: try exampleData("video.rejected")),
            .videoRejected(videoID: exampleVideoID, reason: "NO_VIDEO_STREAM"))
    }

    func testWrappedExampleKeepsEnvelopeFields() throws {
        let line = try wrapped(subject: "vp.encode.progress", event: try exampleObject("encode.progress"))
        let parsed = try XCTUnwrap(StatusLine.parse(line))
        XCTAssertEqual(parsed.subject, "vp.encode.progress")
        XCTAssertEqual(parsed.type, "encode.progress")
        XCTAssertEqual(parsed.source, "encoder@macmini")
        XCTAssertFalse(parsed.dataOmitted)
        XCTAssertEqual(try XCTUnwrap(parsed.time).timeIntervalSince1970, exampleTime, accuracy: 0.001)
        guard case .encodeProgress(let progress) = parsed.event else {
            return XCTFail("expected progress")
        }
        XCTAssertEqual(progress.percent, 42.5)
    }

    func testWrappedLineForEveryHandledType() throws {
        let names: [(type: String, subject: String)] = [
            ("service.heartbeat", "vp.service.heartbeat"),
            ("encode.started", "vp.encode.started"),
            ("encode.progress", "vp.encode.progress"),
            ("encode.completed", "vp.encode.completed"),
            ("encode.failed", "vp.encode.failed"),
            ("video.hashed", "vp.video.hashed"),
            ("video.rejected", "vp.video.rejected"),
        ]
        for name in names {
            let line = try wrapped(subject: name.subject, event: try exampleObject(name.type))
            let parsed = try XCTUnwrap(StatusLine.parse(line), name.type)
            XCTAssertEqual(parsed.type, name.type)
            XCTAssertNotEqual(parsed.event, .other, name.type)
        }
    }

    func testDataOmittedCountsHashedAndRejectedWithoutId() throws {
        var hashed = try exampleObject("video.hashed")
        hashed["data"] = NSNull()
        let hashedLine = try StatusLine.parse(try wrapped(subject: "vp.video.hashed", event: hashed, omitted: true))
        XCTAssertEqual(hashedLine?.event, .videoHashed(videoID: nil))
        XCTAssertEqual(hashedLine?.dataOmitted, true)

        var rejected = try exampleObject("video.rejected")
        rejected["data"] = NSNull()
        let rejectedLine = StatusLine.parse(try wrapped(subject: "vp.video.rejected", event: rejected, omitted: true))
        XCTAssertEqual(rejectedLine?.event, .videoRejected(videoID: nil, reason: nil))

        var progress = try exampleObject("encode.progress")
        progress["data"] = NSNull()
        let progressLine = StatusLine.parse(try wrapped(subject: "vp.encode.progress", event: progress, omitted: true))
        XCTAssertEqual(progressLine?.event, .other)
        XCTAssertEqual(progressLine?.dataOmitted, true)
    }

    // MARK: - Shared vectors (#303)

    func testSharedVectors() throws {
        let url = StatusLineTests.repoRoot.appendingPathComponent(
            "crates/common/tests/fixtures/status_pipe/vectors.json")
        let root = try XCTUnwrap(try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let vectors = try XCTUnwrap(root["vectors"] as? [[String: Any]])
        XCTAssertEqual(vectors.count, 6)
        var parsedCount = 0
        for vector in vectors {
            let name = try XCTUnwrap(vector["name"] as? String)
            let expect = try XCTUnwrap(vector["expect"] as? String)
            if expect == "dropped" {
                continue
            }
            var event = try XCTUnwrap(vector["envelope"] as? [String: Any])
            let omitted = expect == "data_omitted"
            if omitted {
                event["data"] = NSNull()
            }
            let line = try wrapped(subject: try XCTUnwrap(vector["subject"] as? String), event: event, omitted: omitted)
            let parsed = try XCTUnwrap(StatusLine.parse(line), name)
            XCTAssertEqual(parsed.dataOmitted, omitted, name)
            XCTAssertEqual(parsed.type, event["type"] as? String, name)
            XCTAssertEqual(parsed.source, event["source"] as? String, name)
            XCTAssertNotNil(parsed.time, name)
            parsedCount += 1
        }
        // 3 full vectors + 2 data_omitted vectors; the sixth is dropped by the writer.
        XCTAssertEqual(parsedCount, 5)
    }

    func testSharedVectorMapping() throws {
        let beat =
            #"{"subject":"vp.service.heartbeat","event":{"id":"A","source":"encoder@nas-01","#
            + #""time":"2026-01-01T00:00:00.000Z","type":"service.heartbeat","version":1,"#
            + #""data":{"service":"encoder","instance":"encoder@nas-01","status":"running"}}}"#
        let parsed = try XCTUnwrap(StatusLine.parse(beat))
        XCTAssertEqual(parsed.event, .heartbeat(Heartbeat(status: "running")))
        XCTAssertEqual(try XCTUnwrap(parsed.time).timeIntervalSince1970, 1_767_225_600, accuracy: 0.001)

        // The vectors' progress and non-ASCII heartbeat carry no video_id / status: parsed, but not mapped.
        let progress =
            #"{"subject":"vp.encode.progress","event":{"source":"encoder@nas-01","#
            + #""time":"2026-01-01T00:00:01.500Z","type":"encode.progress","data":{"percent":42.5,"fps":12.25}}}"#
        let progressLine = try XCTUnwrap(StatusLine.parse(progress))
        XCTAssertEqual(progressLine.event, .other)
        XCTAssertEqual(try XCTUnwrap(progressLine.time).timeIntervalSince1970, 1_767_225_601.5, accuracy: 0.001)
    }

    func testLongestWriterLinePassesTheLineSplitterIntact() throws {
        let base = #"{"subject":"vp.x","event":{"type":"other.thing","pad":""}}"#
        let pad = String(repeating: "x", count: 16_383 - base.utf8.count)
        let line = #"{"subject":"vp.x","event":{"type":"other.thing","pad":"\#(pad)"}}"#
        XCTAssertEqual(line.utf8.count, 16_383)
        var splitter = LineSplitter()
        let lines = splitter.append(Data((line + "\n").utf8))
        XCTAssertEqual(lines, [line])
        XCTAssertEqual(StatusLine.parse(lines[0])?.event, StatusEvent.other)
    }

    // MARK: - Robustness

    func testUnknownTypeIsOther() throws {
        let line = StatusLine.parse(#"{"subject":"vp.trash.added","event":{"type":"trash.added","data":{"a":1}}}"#)
        XCTAssertEqual(line?.type, "trash.added")
        XCTAssertEqual(line?.event, .other)
        XCTAssertEqual(line?.source, "")
        XCTAssertNil(line?.time)
    }

    func testInvalidLinesAreNil() {
        let invalid = [
            "", "not json", "[]", "42", "{}",
            #"{"subject":"x"}"#,
            #"{"event":{"type":"a"}}"#,
            #"{"subject":1,"event":{"type":"a"}}"#,
            #"{"subject":"x","event":"text"}"#,
            #"{"subject":"x","event":{}}"#,
            #"{"subject":"x","event":{"type":5}}"#,
        ]
        for text in invalid {
            XCTAssertNil(StatusLine.parse(text), text)
        }
        XCTAssertNil(StatusLine.parseEnvelope(type: "service.heartbeat", json: Data("[1]".utf8)))
        XCTAssertNil(StatusLine.parseEnvelope(type: "service.heartbeat", json: Data("nope".utf8)))
    }

    func testWrongDataTypesGiveOther() {
        let line = StatusLine.parse(
            #"{"subject":"x","event":{"type":"service.heartbeat","data":{"status":5}}}"#)
        XCTAssertEqual(line?.event, .other)
        let progress = StatusLine.parse(
            #"{"subject":"x","event":{"type":"encode.progress","data":{"video_id":"V","percent":"half"}}}"#)
        XCTAssertEqual(progress?.event, .other)
    }

    func testUnknownFieldsAreIgnored() {
        let line = StatusLine.parse(
            #"{"subject":"vp.x","future":true,"event":{"type":"encode.progress","extra":[1],"#
                + #""data":{"video_id":"V","new_field":{"a":1},"percent":10}}}"#)
        XCTAssertEqual(line?.event, .encodeProgress(EncodeProgress(videoID: "V", percent: 10)))
    }

    func testHeartbeatDetailAndMinimalData() {
        let line = StatusLine.parse(
            #"{"subject":"x","event":{"type":"service.heartbeat","data":{"status":"degraded","#
                + #""status_detail":"storage_root not reachable","interval_s":5}}}"#)
        XCTAssertEqual(
            line?.event,
            .heartbeat(Heartbeat(status: "degraded", statusDetail: "storage_root not reachable", intervalS: 5)))
    }

    func testFailedWithoutOptionalFields() {
        let line = StatusLine.parse(
            #"{"subject":"x","event":{"type":"encode.failed","data":{"video_id":"V"}}}"#)
        XCTAssertEqual(line?.event, .encodeFailed(JobRef(videoID: "V"), error: "unknown error", willRetry: false))
    }

    func testDatesWithAndWithoutFraction() {
        XCTAssertEqual(StatusLine.parseDate("2026-01-01T00:00:00Z")?.timeIntervalSince1970, 1_767_225_600)
        XCTAssertEqual(StatusLine.parseDate("2026-01-01T00:00:01.500Z")?.timeIntervalSince1970, 1_767_225_601.5)
        XCTAssertNil(StatusLine.parseDate("yesterday"))
    }
}
