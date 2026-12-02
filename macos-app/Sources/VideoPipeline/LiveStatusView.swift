import SwiftUI
import VideoPipelineCore

/// Live status of one running service (#283): heartbeat, pause/degraded state and jobs. Re-rendered every
/// 5 s so "x s ago" and the stale warning stay current while the window is open.
struct LiveStatusView: View {
    let role: ServiceRole

    @EnvironmentObject var model: SupervisorModel

    private static let maxVisibleJobs = 3

    var body: some View {
        TimelineView(.periodic(from: .now, by: 5)) { context in
            content(now: context.date)
        }
    }

    @ViewBuilder
    private func content(now: Date) -> some View {
        let live = model.liveStatus(for: role)
        VStack(alignment: .leading, spacing: 2) {
            heartbeatLine(live, now: now)
            if live.isPaused && live.freshness(now: now) == .fresh {
                Text("Paused via web UI – resume there")
                    .font(.caption)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .background(Color.yellow.opacity(0.3), in: Capsule())
            }
            switch role {
            case .encoder:
                encoderJobs(live)
            case .hashWorker:
                Text("Active jobs: \(live.activeJobs ?? 0) · Hashed since start: \(live.processedCount)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if let failure = live.lastFailure {
                Text("Last problem: \(failure)")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                    .textSelection(.enabled)
            }
        }
    }

    @ViewBuilder
    private func heartbeatLine(_ live: LiveStatus, now: Date) -> some View {
        switch live.freshness(now: now) {
        case .none:
            Text("Waiting for first heartbeat…")
                .font(.caption)
                .foregroundStyle(.secondary)
        case .fresh:
            Text("\(live.statusLabel) · \(live.heartbeatAge(now: now))")
                .font(.caption)
                .foregroundStyle(live.heartbeatStatus == "degraded" ? Color.orange : Color.secondary)
        case .stale:
            let age = LiveStatus.duration(now.timeIntervalSince(live.lastHeartbeat ?? now))
            Text("No heartbeat for \(age)")
                .font(.caption)
                .foregroundStyle(.orange)
        }
    }

    @ViewBuilder
    private func encoderJobs(_ live: LiveStatus) -> some View {
        let jobs = live.sortedJobs()
        ForEach(jobs.prefix(LiveStatusView.maxVisibleJobs), id: \.videoID) { job in
            VStack(alignment: .leading, spacing: 1) {
                Text(live.jobLine(job))
                    .font(.caption)
                    .lineLimit(1)
                ProgressView(value: min(max(job.percent, 0), 100), total: 100)
            }
        }
        if jobs.count > LiveStatusView.maxVisibleJobs {
            Text("+\(jobs.count - LiveStatusView.maxVisibleJobs) more")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        if jobs.isEmpty && live.processedCount > 0 {
            Text("Completed since start: \(live.processedCount)")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }
}
