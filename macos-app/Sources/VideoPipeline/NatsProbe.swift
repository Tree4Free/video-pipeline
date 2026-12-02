import Foundation
import Network
import Security
import VideoPipelineCore

enum NatsProbeError: Error, Equatable {
    case unreachable(String)
    case timedOut
}

/// Reads the first line a NATS server sends. Abstracted so the check logic does not depend on sockets.
protocol NatsProbing: Sendable {
    /// Connects over plain TCP and returns the first line (up to 4 KiB) the server sends.
    func fetchInfo(_ endpoint: NatsEndpoint, timeout: TimeInterval) async -> Result<String, NatsProbeError>
}

/// Shared state of one probe. The continuation is resumed exactly once, whichever of "line received",
/// "error" or "timeout" happens first.
private final class ProbeState: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Result<String, NatsProbeError>, Never>?
    private var buffer = Data()
    private let connection: NWConnection
    private let maxBytes = 4096

    init(connection: NWConnection, continuation: CheckedContinuation<Result<String, NatsProbeError>, Never>) {
        self.connection = connection
        self.continuation = continuation
    }

    func finish(_ result: Result<String, NatsProbeError>) {
        lock.lock()
        let pending = continuation
        continuation = nil
        lock.unlock()
        guard let pending = pending else { return }
        connection.cancel()
        pending.resume(returning: result)
    }

    func receiveMore() {
        connection.receive(minimumIncompleteLength: 1, maximumLength: maxBytes) { [self] data, _, isComplete, error in
            if let error = error {
                finish(.failure(.unreachable(error.localizedDescription)))
                return
            }
            lock.lock()
            if let data = data { buffer.append(data) }
            let snapshot = buffer
            lock.unlock()
            let hasLine = snapshot.contains(UInt8(ascii: "\n"))
            if hasLine || snapshot.count >= maxBytes {
                finish(.success(String(decoding: snapshot, as: UTF8.self)))
            } else if isComplete {
                if snapshot.isEmpty {
                    finish(.failure(.unreachable("connection closed by server")))
                } else {
                    finish(.success(String(decoding: snapshot, as: UTF8.self)))
                }
            } else {
                receiveMore()
            }
        }
    }
}

/// `NWConnection` based probe: plain TCP, no TLS, no login. A NATS server sends `INFO {...}` first.
final class NWNatsProbe: NatsProbing, @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.tree4free.videopipeline.nats-probe")

    func fetchInfo(_ endpoint: NatsEndpoint, timeout: TimeInterval) async -> Result<String, NatsProbeError> {
        guard let port = NWEndpoint.Port(rawValue: UInt16(clamping: endpoint.port)) else {
            return .failure(.unreachable("invalid port"))
        }
        let connection = NWConnection(host: NWEndpoint.Host(endpoint.host), port: port, using: .tcp)
        return await withCheckedContinuation { continuation in
            let state = ProbeState(connection: connection, continuation: continuation)
            connection.stateUpdateHandler = { newState in
                switch newState {
                case .ready:
                    state.receiveMore()
                case .waiting(let error), .failed(let error):
                    state.finish(.failure(.unreachable(error.localizedDescription)))
                default:
                    break
                }
            }
            queue.asyncAfter(deadline: .now() + timeout) {
                state.finish(.failure(.timedOut))
            }
            connection.start(queue: queue)
        }
    }
}

/// The NATS check of the settings window: TCP connect, read `INFO`, compare TLS with the URL scheme.
struct NatsChecker {
    let probe: NatsProbing

    func check(url: String, timeout: TimeInterval = 5) async -> NatsCheckResult {
        let endpoint: NatsEndpoint
        switch NatsEndpoint.parse(url) {
        case .failure(let error): return .unreachable(error.description)
        case .success(let parsed): endpoint = parsed
        }
        switch await probe.fetchInfo(endpoint, timeout: timeout) {
        case .failure(.timedOut): return .unreachable("no answer within \(Int(timeout)) s")
        case .failure(.unreachable(let reason)): return .unreachable(reason)
        case .success(let line):
            guard let info = NatsServerInfo.parse(line: line) else { return .notNats }
            return NatsServerInfo.evaluate(info, endpoint: endpoint)
        }
    }
}

/// Outcome of the CA file check.
enum CAFileStatus: Equatable, Sendable {
    case notSet
    case unreadable
    case noCertificate
    case ok(subject: String, count: Int)
}

enum CAFileCheck {
    /// Reads the file and parses its certificates with Security.framework. Runs off the main actor.
    static func check(path: String?, timeout: TimeInterval = 5) async -> CAFileStatus {
        guard let path = path, !path.isEmpty else { return .notSet }
        let result = await runBlocking(timeout: timeout) { () -> CAFileStatus in
            guard let data = FileManager.default.contents(atPath: path),
                let text = String(data: data, encoding: .utf8)
            else { return .unreadable }
            let certificates = PEM.certificateDERs(in: text).compactMap {
                SecCertificateCreateWithData(nil, $0 as CFData)
            }
            guard let first = certificates.first else { return .noCertificate }
            let subject = SecCertificateCopySubjectSummary(first) as String? ?? "unknown subject"
            return .ok(subject: subject, count: certificates.count)
        }
        return result ?? .unreadable
    }
}
