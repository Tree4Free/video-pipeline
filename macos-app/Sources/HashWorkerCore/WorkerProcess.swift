import Foundation

#if canImport(Glibc)
    import Glibc
#elseif canImport(Darwin)
    import Darwin
#endif

/// Runs one worker process and reports its output and its end.
///
/// The worker's stdin is a pipe that only this object writes to (it never writes anything).
/// When the app ends, even by a crash or `kill -9`, the kernel closes the pipe and the worker,
/// started with `--exit-with-parent`, stops on its own. So the worker never outlives the app.
public final class WorkerProcess: @unchecked Sendable {
    /// A line of the worker's stdout (status lines).
    public var onStatusLine: (@Sendable (String) -> Void)?
    /// A line of the worker's stderr (logs).
    public var onLogLine: (@Sendable (String) -> Void)?
    /// The process ended: exit code (128 + signal number for a signal) and whether `stop()` asked
    /// for it. Called once per start.
    public var onExit: (@Sendable (Int32, Bool) -> Void)?

    private let lock = NSLock()
    private var process: Process?
    private var stdinPipe: Pipe?
    private var stoppedByUser = false

    public init() {}

    public var isRunning: Bool {
        lock.lock()
        defer { lock.unlock() }
        return process?.isRunning ?? false
    }

    /// Starts the process. Throws when it cannot be launched (missing binary, …).
    public func start(_ spec: LaunchSpec) throws {
        lock.lock()
        defer { lock.unlock() }
        guard process == nil else { return }
        let process = Process()
        process.executableURL = spec.executable
        process.arguments = spec.arguments
        process.environment = spec.environment
        let stdin = Pipe()
        let stdout = Pipe()
        let stderr = Pipe()
        process.standardInput = stdin
        process.standardOutput = stdout
        process.standardError = stderr

        // The handlers keep this object alive while the process runs; `finish` breaks the cycle.
        let outputs = DispatchGroup()
        outputs.enter()  // Released once the readers run, so an early exit waits for them.
        process.terminationHandler = { finished in
            let code: Int32 =
                finished.terminationReason == .uncaughtSignal
                ? 128 + finished.terminationStatus : finished.terminationStatus
            // Deliver the last output lines before the exit.
            outputs.notify(queue: .global()) { self.finish(code: code) }
        }
        stoppedByUser = false
        do {
            try process.run()
        } catch {
            outputs.leave()
            throw error
        }
        read(stdout, into: outputs) { line in self.onStatusLine?(line) }
        read(stderr, into: outputs) { line in self.onLogLine?(line) }
        outputs.leave()
        self.process = process
        self.stdinPipe = stdin
    }

    /// Asks the worker to stop: closes its stdin and sends SIGTERM; after `timeout` seconds
    /// it is killed. Returns when the process has ended (or at once when none runs).
    public func stop(timeout: TimeInterval = 10) async {
        let (process, stdin): (Process?, Pipe?) = {
            lock.lock()
            defer { lock.unlock() }
            stoppedByUser = true
            return (self.process, self.stdinPipe)
        }()
        guard let process else { return }
        try? stdin?.fileHandleForWriting.close()
        if process.isRunning {
            process.terminate()
        }
        let deadline = Date().addingTimeInterval(timeout)
        while process.isRunning && Date() < deadline {
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
        if process.isRunning {
            kill(process.processIdentifier, SIGKILL)
        }
        while process.isRunning {
            try? await Task.sleep(nanoseconds: 20_000_000)
        }
    }

    private func finish(code: Int32) {
        let byUser: Bool = {
            lock.lock()
            defer { lock.unlock() }
            let byUser = stoppedByUser
            try? stdinPipe?.fileHandleForWriting.close()
            process?.terminationHandler = nil
            process = nil
            stdinPipe = nil
            return byUser
        }()
        onExit?(code, byUser)
    }

    /// Reads the pipe on its own thread with blocking reads until end of file. (Blocking reads
    /// behave the same on macOS and Linux, unlike `readabilityHandler`.)
    private func read(_ pipe: Pipe, into group: DispatchGroup, line: @escaping @Sendable (String) -> Void) {
        group.enter()
        let handle = pipe.fileHandleForReading
        Thread.detachNewThread {
            var splitter = LineSplitter()
            while true {
                let data = handle.availableData
                if data.isEmpty { break }
                splitter.append(data).forEach(line)
            }
            splitter.flush().forEach(line)
            try? handle.close()
            group.leave()
        }
    }
}
