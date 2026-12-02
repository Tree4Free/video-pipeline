import Foundation
import XCTest

@testable import VideoPipelineCore

final class LiveStatusTests: XCTestCase {
    private let t0 = Date(timeIntervalSince1970: 1_000_000)

    private func at(_ seconds: TimeInterval) -> Date {
        t0.addingTimeInterval(seconds)
    }

    private func line(_ event: StatusEvent, time: Date? = nil) -> StatusLine {
        StatusLine(
            subject: "vp.test", type: "test", source: "encoder@mac", time: time, dataOmitted: false, event: event)
    }

    private func beat(
        _ status: String, detail: String? = nil, interval: Double? = nil, at time: Date
    ) -> StatusLine {
        line(.heartbeat(Heartbeat(status: status, statusDetail: detail, intervalS: interval)), time: time)
    }

    private func progress(
        _ id: String, _ percent: Double, eta: Double? = nil, profile: String? = "av1"
    ) -> StatusEvent {
        .encodeProgress(EncodeProgress(videoID: id, profile: profile, percent: percent, etaS: eta))
    }

    // MARK: - Jobs

    func testStartedProgressCompleted() {
        var status = LiveStatus()
        status.apply(line(.encodeStarted(JobRef(videoID: "V1", profile: "av1"))), now: at(0))
        XCTAssertEqual(status.sortedJobs().map(\.videoID), ["V1"])
        XCTAssertEqual(status.jobs["V1"]?.percent, 0)

        status.apply(line(progress("V1", 10, eta: 300)), now: at(5))
        XCTAssertEqual(status.jobs["V1"]?.percent, 10)
        XCTAssertEqual(status.jobs["V1"]?.etaS, 300)
        XCTAssertEqual(status.jobs["V1"]?.startedAt, at(0))
        XCTAssertEqual(status.jobs["V1"]?.updatedAt, at(5))

        status.apply(line(progress("V1", 55, eta: 120)), now: at(10))
        XCTAssertEqual(status.jobs["V1"]?.percent, 55)
        XCTAssertEqual(status.jobs["V1"]?.etaS, 120)
        XCTAssertEqual(status.jobs["V1"]?.startedAt, at(0))
        XCTAssertEqual(status.processedCount, 0)

        status.apply(line(.encodeCompleted(JobRef(videoID: "V1"))), now: at(15))
        XCTAssertTrue(status.jobs.isEmpty)
        XCTAssertEqual(status.processedCount, 1)
        XCTAssertNil(status.lastFailure)
    }

    func testFailedWithAndWithoutRetry() {
        var status = LiveStatus()
        status.apply(line(.encodeStarted(JobRef(videoID: "V1"))), now: at(0))
        status.apply(line(.encodeFailed(JobRef(videoID: "V1"), error: "boom", willRetry: true)), now: at(1))
        XCTAssertTrue(status.jobs.isEmpty)
        XCTAssertEqual(status.lastFailure, "V1: boom (will retry)")
        XCTAssertEqual(status.processedCount, 0)

        status.apply(line(.encodeFailed(JobRef(videoID: "V2"), error: "bad input", willRetry: false)), now: at(2))
        XCTAssertEqual(status.lastFailure, "V2: bad input")
    }

    func testProgressWithoutStartedInsertsTheJob() {
        var status = LiveStatus()
        status.apply(line(progress("V1", 40, eta: 60, profile: "hevc")), now: at(7))
        let job = status.jobs["V1"]
        XCTAssertEqual(job?.percent, 40)
        XCTAssertEqual(job?.profile, "hevc")
        XCTAssertEqual(job?.startedAt, at(7))
    }

    func testProgressKeepsKnownProfileAndPercentWhenFieldsAreMissing() {
        var status = LiveStatus()
        status.apply(line(.encodeStarted(JobRef(videoID: "V1", profile: "av1"))), now: at(0))
        status.apply(line(progress("V1", 30)), now: at(1))
        status.apply(line(.encodeProgress(EncodeProgress(videoID: "V1"))), now: at(2))
        XCTAssertEqual(status.jobs["V1"]?.profile, "av1")
        XCTAssertEqual(status.jobs["V1"]?.percent, 30)
        XCTAssertNil(status.jobs["V1"]?.etaS)
    }

    func testCompletedForUnknownJobOnlyCounts() {
        var status = LiveStatus()
        status.apply(line(.encodeCompleted(JobRef(videoID: "V9"))), now: at(0))
        XCTAssertTrue(status.jobs.isEmpty)
        XCTAssertEqual(status.processedCount, 1)
    }

    func testJobsWithoutUpdateAreDroppedAfterTenIntervals() {
        var status = LiveStatus()
        status.apply(line(.encodeStarted(JobRef(videoID: "V1"))), now: at(0))
        status.apply(line(.encodeStarted(JobRef(videoID: "V2"))), now: at(50))
        // Default interval 10 s: the limit is 100 s after the last update.
        status.apply(beat("running", at: at(100)), now: at(100))
        XCTAssertEqual(Set(status.jobs.keys), ["V1", "V2"])
        status.apply(beat("running", at: at(101)), now: at(101))
        XCTAssertEqual(Set(status.jobs.keys), ["V2"])
        status.dropStaleJobs(now: at(151))
        XCTAssertTrue(status.jobs.isEmpty)
    }

    func testRejectedSetsLastFailure() {
        var status = LiveStatus()
        status.apply(line(.videoRejected(videoID: "V9", reason: "NO_VIDEO_STREAM")), now: at(0))
        XCTAssertEqual(status.lastFailure, "V9: rejected (NO_VIDEO_STREAM)")
        status.apply(line(.videoRejected(videoID: nil, reason: nil)), now: at(1))
        XCTAssertEqual(status.lastFailure, "unknown video: rejected (unknown reason)")
        XCTAssertEqual(status.processedCount, 0)
    }

    func testHashedCountsEvenWithoutId() {
        var status = LiveStatus()
        status.apply(line(.videoHashed(videoID: "V1")), now: at(0))
        status.apply(line(.videoHashed(videoID: nil)), now: at(1))
        status.apply(line(.other), now: at(2))
        XCTAssertEqual(status.processedCount, 2)
    }

    func testSortedJobsByStartThenId() {
        var status = LiveStatus()
        status.apply(line(.encodeStarted(JobRef(videoID: "B"))), now: at(2))
        status.apply(line(.encodeStarted(JobRef(videoID: "C"))), now: at(1))
        status.apply(line(.encodeStarted(JobRef(videoID: "A"))), now: at(2))
        XCTAssertEqual(status.sortedJobs().map(\.videoID), ["C", "A", "B"])
    }

    // MARK: - Heartbeat

    func testStatusLabels() {
        var status = LiveStatus()
        XCTAssertEqual(status.statusLabel, "Starting…")
        XCTAssertFalse(status.isPaused)

        status.apply(beat("running", at: at(0)), now: at(0))
        XCTAssertEqual(status.statusLabel, "Running")

        status.apply(beat("paused", at: at(10)), now: at(10))
        XCTAssertEqual(status.statusLabel, "Paused (web UI)")
        XCTAssertTrue(status.isPaused)

        status.apply(beat("degraded", detail: "storage_root not reachable", at: at(20)), now: at(20))
        XCTAssertEqual(status.statusLabel, "Degraded: storage_root not reachable")
        XCTAssertFalse(status.isPaused)

        status.apply(beat("degraded", at: at(30)), now: at(30))
        XCTAssertEqual(status.statusLabel, "Degraded")

        status.apply(beat("draining", at: at(40)), now: at(40))
        XCTAssertEqual(status.statusLabel, "Draining")

        status.apply(beat("running", at: at(50)), now: at(50))
        XCTAssertEqual(status.statusLabel, "Running")
        XCTAssertNil(status.statusDetail)
    }

    func testHeartbeatTakesIntervalAndActiveJobs() {
        var status = LiveStatus()
        XCTAssertEqual(status.intervalS, 10)
        status.apply(
            line(.heartbeat(Heartbeat(status: "running", intervalS: 5, activeJobs: 2)), time: at(0)), now: at(1))
        XCTAssertEqual(status.intervalS, 5)
        XCTAssertEqual(status.activeJobs, 2)
        XCTAssertEqual(status.lastHeartbeat, at(0))
        // A heartbeat without time uses the local clock; one without interval keeps the last value.
        status.apply(line(.heartbeat(Heartbeat(status: "running"))), now: at(9))
        XCTAssertEqual(status.lastHeartbeat, at(9))
        XCTAssertEqual(status.intervalS, 5)
        XCTAssertNil(status.activeJobs)
    }

    func testFreshnessAroundThreeIntervals() {
        var status = LiveStatus()
        XCTAssertEqual(status.freshness(now: at(0)), .none)
        status.apply(beat("running", interval: 10, at: at(0)), now: at(0))
        XCTAssertEqual(status.freshness(now: at(0)), .fresh)
        XCTAssertEqual(status.freshness(now: at(30)), .fresh)
        XCTAssertEqual(status.freshness(now: at(31)), .stale)
    }

    func testHeartbeatAgeText() {
        var status = LiveStatus()
        XCTAssertEqual(status.heartbeatAge(now: at(0)), "no heartbeat yet")
        status.apply(beat("running", at: at(0)), now: at(0))
        XCTAssertEqual(status.heartbeatAge(now: at(5)), "last heartbeat 5 s ago")
        XCTAssertEqual(status.heartbeatAge(now: at(125)), "last heartbeat 2 min ago")
        XCTAssertEqual(status.heartbeatAge(now: at(-3)), "last heartbeat 0 s ago")
    }

    // MARK: - Formatting and reset

    func testJobLine() {
        let job = JobProgress(
            videoID: "01JD7W3K5Q8Z9X2M4N6P8R0T1V", profile: "av1-svt-essential", percent: 42.4, etaS: 420,
            startedAt: at(0), updatedAt: at(0))
        let status = LiveStatus()
        XCTAssertEqual(status.jobLine(job), "6P8R0T1V · av1-svt-essential · 42 % · ETA 7 min")
        var bare = job
        bare.profile = nil
        bare.etaS = nil
        XCTAssertEqual(status.jobLine(bare), "6P8R0T1V · 42 %")
    }

    func testDurationFormatting() {
        XCTAssertEqual(LiveStatus.duration(0), "0 s")
        XCTAssertEqual(LiveStatus.duration(59.9), "59 s")
        XCTAssertEqual(LiveStatus.duration(60), "1 min")
        XCTAssertEqual(LiveStatus.duration(3599), "59 min")
        XCTAssertEqual(LiveStatus.duration(3600), "1 h")
        XCTAssertEqual(LiveStatus.duration(7500), "2 h 5 min")
        XCTAssertEqual(LiveStatus.duration(-5), "0 s")
    }

    func testResetClearsEverything() {
        var status = LiveStatus()
        status.apply(beat("paused", at: at(0)), now: at(0))
        status.apply(line(.encodeStarted(JobRef(videoID: "V1"))), now: at(0))
        status.apply(line(.videoHashed(videoID: "V2")), now: at(0))
        XCTAssertNotEqual(status, LiveStatus())
        status = LiveStatus()
        XCTAssertEqual(status, LiveStatus())
        XCTAssertNil(status.heartbeatStatus)
        XCTAssertEqual(status.processedCount, 0)
    }
}
