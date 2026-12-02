import Foundation

/// One running encode as shown in the window.
public struct JobProgress: Equatable, Sendable {
    public var videoID: String
    public var profile: String?
    public var percent: Double
    public var etaS: Double?
    public var startedAt: Date
    public var updatedAt: Date

    public init(
        videoID: String, profile: String?, percent: Double, etaS: Double?, startedAt: Date, updatedAt: Date
    ) {
        self.videoID = videoID
        self.profile = profile
        self.percent = percent
        self.etaS = etaS
        self.startedAt = startedAt
        self.updatedAt = updatedAt
    }
}

/// How recent the last heartbeat is.
public enum Freshness: Equatable, Sendable {
    /// No heartbeat seen since the start.
    case none
    case fresh
    /// Older than `staleFactor` heartbeat intervals.
    case stale
}

/// Live state of one service, built from the status-pipe lines. Pure reducer: no clock, no I/O.
///
/// The pipe is lossy (bounded queue in the writer), so every transition tolerates gaps: progress for an
/// unknown job inserts it, completion of an unknown job only counts, and jobs that stop receiving
/// updates are dropped after `jobTimeoutFactor` heartbeat intervals.
public struct LiveStatus: Equatable, Sendable {
    public static let defaultIntervalS: Double = 10
    /// Heartbeat older than this many intervals counts as stale (the catalog's offline factor).
    public static let staleFactor: Double = 3
    /// A job without update for this many intervals is dropped (its `completed` was probably lost).
    public static let jobTimeoutFactor: Double = 10

    public var heartbeatStatus: String?
    public var statusDetail: String?
    public var lastHeartbeat: Date?
    public var intervalS: Double = LiveStatus.defaultIntervalS
    public var activeJobs: Int?
    public var jobs: [String: JobProgress] = [:]
    /// Videos hashed (hasher) or encodes completed (encoder) since the service started.
    public var processedCount: Int = 0
    public var lastFailure: String?

    public init() {}

    public mutating func apply(_ line: StatusLine, now: Date) {
        dropStaleJobs(now: now)
        switch line.event {
        case .heartbeat(let beat):
            heartbeatStatus = beat.status
            statusDetail = beat.statusDetail
            lastHeartbeat = line.time ?? now
            activeJobs = beat.activeJobs
            if let interval = beat.intervalS, interval > 0 {
                intervalS = interval
            }
        case .encodeStarted(let ref):
            jobs[ref.videoID] = JobProgress(
                videoID: ref.videoID, profile: ref.profile, percent: 0, etaS: nil, startedAt: now, updatedAt: now)
        case .encodeProgress(let progress):
            let started = jobs[progress.videoID]?.startedAt ?? now
            jobs[progress.videoID] = JobProgress(
                videoID: progress.videoID,
                profile: progress.profile ?? jobs[progress.videoID]?.profile,
                percent: progress.percent ?? jobs[progress.videoID]?.percent ?? 0,
                etaS: progress.etaS,
                startedAt: started,
                updatedAt: now)
        case .encodeCompleted(let ref):
            jobs[ref.videoID] = nil
            processedCount += 1
        case .encodeFailed(let ref, let error, let willRetry):
            jobs[ref.videoID] = nil
            lastFailure = "\(ref.videoID): \(error)" + (willRetry ? " (will retry)" : "")
        case .videoHashed:
            processedCount += 1
        case .videoRejected(let videoID, let reason):
            lastFailure = "\(videoID ?? "unknown video"): rejected (\(reason ?? "unknown reason"))"
        case .other:
            break
        }
    }

    /// Drops jobs that did not update for `jobTimeoutFactor` intervals.
    public mutating func dropStaleJobs(now: Date) {
        let limit = LiveStatus.jobTimeoutFactor * intervalS
        jobs = jobs.filter { now.timeIntervalSince($0.value.updatedAt) <= limit }
    }

    public func freshness(now: Date) -> Freshness {
        guard let last = lastHeartbeat else { return .none }
        return now.timeIntervalSince(last) > LiveStatus.staleFactor * intervalS ? .stale : .fresh
    }

    /// Running jobs by start time (then video id, for a stable order).
    public func sortedJobs() -> [JobProgress] {
        jobs.values.sorted {
            $0.startedAt != $1.startedAt ? $0.startedAt < $1.startedAt : $0.videoID < $1.videoID
        }
    }

    public var isPaused: Bool { heartbeatStatus == "paused" }

    /// "Running", "Paused (web UI)", "Degraded: <detail>" or "Starting…" when no heartbeat arrived yet.
    public var statusLabel: String {
        guard let status = heartbeatStatus else { return "Starting…" }
        switch status {
        case "running": return "Running"
        case "paused": return "Paused (web UI)"
        case "degraded":
            if let detail = statusDetail, !detail.isEmpty {
                return "Degraded: \(detail)"
            }
            return "Degraded"
        default: return status.prefix(1).uppercased() + String(status.dropFirst())
        }
    }

    /// "last heartbeat 5 s ago", or "no heartbeat yet".
    public func heartbeatAge(now: Date) -> String {
        guard let last = lastHeartbeat else { return "no heartbeat yet" }
        return "last heartbeat \(LiveStatus.duration(max(0, now.timeIntervalSince(last)))) ago"
    }

    /// "<short id> · <profile> · 42 % · ETA 7 min"; parts that are unknown are left out.
    public func jobLine(_ job: JobProgress) -> String {
        var parts = [LiveStatus.shortID(job.videoID)]
        if let profile = job.profile {
            parts.append(profile)
        }
        parts.append("\(Int(job.percent.rounded())) %")
        if let eta = job.etaS {
            parts.append("ETA " + LiveStatus.duration(eta))
        }
        return parts.joined(separator: " · ")
    }

    /// Last 8 characters: the ULID prefix is the (shared) timestamp, the tail differs.
    public static func shortID(_ id: String) -> String {
        String(id.suffix(8))
    }

    /// "5 s", "7 min", "2 h 5 min"; rounded down to whole seconds below one minute.
    public static func duration(_ seconds: Double) -> String {
        let total = Int(max(0, seconds))
        if total < 60 {
            return "\(total) s"
        }
        let minutes = total / 60
        if minutes < 60 {
            return "\(minutes) min"
        }
        let hours = minutes / 60
        let rest = minutes % 60
        return rest == 0 ? "\(hours) h" : "\(hours) h \(rest) min"
    }
}
