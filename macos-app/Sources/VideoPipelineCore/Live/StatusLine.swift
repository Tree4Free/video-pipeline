import Foundation

/// A heartbeat (`service.heartbeat`). Only `status` is required.
public struct Heartbeat: Equatable, Sendable {
    public var status: String
    public var statusDetail: String?
    public var intervalS: Double?
    public var activeJobs: Int?
    public var startedAt: Date?

    public init(
        status: String, statusDetail: String? = nil, intervalS: Double? = nil, activeJobs: Int? = nil,
        startedAt: Date? = nil
    ) {
        self.status = status
        self.statusDetail = statusDetail
        self.intervalS = intervalS
        self.activeJobs = activeJobs
        self.startedAt = startedAt
    }
}

/// Identifies one encode (`encode.started`, `encode.completed`, `encode.failed`).
public struct JobRef: Equatable, Sendable {
    public var videoID: String
    public var profile: String?
    public var attempt: Int?

    public init(videoID: String, profile: String? = nil, attempt: Int? = nil) {
        self.videoID = videoID
        self.profile = profile
        self.attempt = attempt
    }
}

/// `encode.progress`.
public struct EncodeProgress: Equatable, Sendable {
    public var videoID: String
    public var profile: String?
    public var attempt: Int?
    public var percent: Double?
    public var fps: Double?
    public var speed: Double?
    public var etaS: Double?

    public init(
        videoID: String, profile: String? = nil, attempt: Int? = nil, percent: Double? = nil, fps: Double? = nil,
        speed: Double? = nil, etaS: Double? = nil
    ) {
        self.videoID = videoID
        self.profile = profile
        self.attempt = attempt
        self.percent = percent
        self.fps = fps
        self.speed = speed
        self.etaS = etaS
    }
}

/// The events the app cares about. Everything else (and events whose data does not decode) is `.other`.
public enum StatusEvent: Equatable, Sendable {
    case heartbeat(Heartbeat)
    case encodeStarted(JobRef)
    case encodeProgress(EncodeProgress)
    case encodeCompleted(JobRef)
    case encodeFailed(JobRef, error: String, willRetry: Bool)
    /// `videoID` is nil when the writer omitted the data (line too large).
    case videoHashed(videoID: String?)
    case videoRejected(videoID: String?, reason: String?)
    case other
}

/// One line of the status pipe (`VP_STATUS_PIPE`, #303):
/// `{"subject": "<nats subject>", "event": <envelope>[, "data_omitted": true]}`.
public struct StatusLine: Equatable, Sendable {
    public var subject: String
    /// Envelope `type`, e.g. `encode.progress`.
    public var type: String
    public var source: String
    public var time: Date?
    public var dataOmitted: Bool
    public var event: StatusEvent

    public init(
        subject: String, type: String, source: String, time: Date?, dataOmitted: Bool, event: StatusEvent
    ) {
        self.subject = subject
        self.type = type
        self.source = source
        self.time = time
        self.dataOmitted = dataOmitted
        self.event = event
    }

    /// Parses one line. Returns nil if it is not a JSON object with a string `subject` and an `event`
    /// object that has a string `type`. Unknown types and data that do not decode give `.other`.
    public static func parse(_ line: String) -> StatusLine? {
        guard
            let raw = try? JSONSerialization.jsonObject(with: Data(line.utf8)),
            let wrapper = raw as? [String: Any],
            let subject = wrapper["subject"] as? String,
            let envelope = wrapper["event"] as? [String: Any],
            let type = envelope["type"] as? String
        else {
            return nil
        }
        let omitted = (wrapper["data_omitted"] as? Bool) ?? false
        var event = StatusEvent.other
        if omitted {
            event = omittedEvent(type: type)
        } else if let json = try? JSONSerialization.data(withJSONObject: envelope),
            let parsed = parseEnvelope(type: type, json: json)
        {
            event = parsed
        }
        return StatusLine(
            subject: subject,
            type: type,
            source: (envelope["source"] as? String) ?? "",
            time: (envelope["time"] as? String).flatMap(parseDate),
            dataOmitted: omitted,
            event: event)
    }

    /// Maps a plain envelope (as published, not wrapped) of the given `type`. Nil if `json` is not a JSON
    /// object; `.other` for unknown types or data that does not decode.
    public static func parseEnvelope(type: String, json: Data) -> StatusEvent? {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        func data<T: Decodable>(_ kind: T.Type) -> T? {
            (try? decoder.decode(Envelope<T>.self, from: json))?.data
        }
        guard (try? JSONSerialization.jsonObject(with: json)) is [String: Any] else {
            return nil
        }
        switch type {
        case "service.heartbeat":
            guard let d = data(HeartbeatData.self) else { return StatusEvent.other }
            return .heartbeat(
                Heartbeat(
                    status: d.status,
                    statusDetail: d.statusDetail,
                    intervalS: d.intervalS,
                    activeJobs: d.load?.activeJobs,
                    startedAt: d.startedAt.flatMap(parseDate)))
        case "encode.started":
            guard let d = data(JobData.self) else { return StatusEvent.other }
            return .encodeStarted(d.ref)
        case "encode.progress":
            guard let d = data(ProgressData.self) else { return StatusEvent.other }
            return .encodeProgress(
                EncodeProgress(
                    videoID: d.videoId, profile: d.profile, attempt: d.attempt, percent: d.percent, fps: d.fps,
                    speed: d.speed, etaS: d.etaS))
        case "encode.completed":
            guard let d = data(JobData.self) else { return StatusEvent.other }
            return .encodeCompleted(d.ref)
        case "encode.failed":
            guard let d = data(FailedData.self) else { return StatusEvent.other }
            return .encodeFailed(d.ref, error: d.error ?? "unknown error", willRetry: d.willRetry ?? false)
        case "video.hashed":
            return .videoHashed(videoID: data(VideoData.self)?.videoId)
        case "video.rejected":
            let d = data(VideoData.self)
            return .videoRejected(videoID: d?.videoId, reason: d?.reason)
        default:
            return StatusEvent.other
        }
    }

    /// Events whose data the writer dropped: hashed/rejected still count, everything else is ignored.
    private static func omittedEvent(type: String) -> StatusEvent {
        switch type {
        case "video.hashed": return .videoHashed(videoID: nil)
        case "video.rejected": return .videoRejected(videoID: nil, reason: nil)
        default: return .other
        }
    }

    /// ISO 8601 with `Z`, with or without fractional seconds.
    static func parseDate(_ text: String) -> Date? {
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = fractional.date(from: text) {
            return date
        }
        let plain = ISO8601DateFormatter()
        plain.formatOptions = [.withInternetDateTime]
        return plain.date(from: text)
    }

    // MARK: - Wire types (keys are converted from snake_case)

    private struct Envelope<T: Decodable>: Decodable {
        let data: T?
    }

    private struct HeartbeatData: Decodable {
        struct Load: Decodable {
            let activeJobs: Int?
        }
        let status: String
        let statusDetail: String?
        let intervalS: Double?
        let startedAt: String?
        let load: Load?
    }

    private struct JobData: Decodable {
        let videoId: String
        let profile: String?
        let attempt: Int?

        var ref: JobRef { JobRef(videoID: videoId, profile: profile, attempt: attempt) }
    }

    private struct ProgressData: Decodable {
        let videoId: String
        let profile: String?
        let attempt: Int?
        let percent: Double?
        let fps: Double?
        let speed: Double?
        let etaS: Double?
    }

    private struct FailedData: Decodable {
        let videoId: String
        let profile: String?
        let attempt: Int?
        let error: String?
        let willRetry: Bool?

        var ref: JobRef { JobRef(videoID: videoId, profile: profile, attempt: attempt) }
    }

    private struct VideoData: Decodable {
        let videoId: String?
        let reason: String?
    }
}
