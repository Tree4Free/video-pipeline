import Foundation

/// A started child process.
public protocol ChildProcess: AnyObject {
    var pid: Int32 { get }
    /// SIGTERM to the child only: the service shuts down gracefully and stops its own children.
    func terminate()
    /// SIGKILL to the child's whole process group. Errors (no such group) are ignored.
    func killGroup()
}

/// Starts child processes. The real implementation (`posix_spawn`) lives in the app target;
/// tests use a fake.
public protocol ProcessLauncher {
    /// Starts `command` directly (no shell) in its own process group. `output` receives merged
    /// stdout/stderr chunks on an arbitrary thread; `exit` is called once, on an arbitrary thread,
    /// after the process ended (and its output was drained, as far as possible).
    ///
    /// `status` (optional) receives the chunks the child writes to its status pipe (`VP_STATUS_PIPE`,
    /// #303), on an arbitrary thread. The launcher creates the pipe and sets the variable; without a
    /// handler (or if the pipe cannot be created) the child runs without a status channel. The exit
    /// report does not wait for the status reader.
    func launch(
        _ command: LaunchCommand,
        environment: [String: String],
        output: @escaping (Data) -> Void,
        status: ((Data) -> Void)?,
        exit: @escaping (ExitStatus) -> Void
    ) throws -> ChildProcess
}

public protocol TimerHandle: AnyObject {
    func cancel()
}

public protocol SupervisorScheduler {
    /// Runs `block` once after `delay` seconds on an arbitrary thread, unless cancelled.
    func schedule(after delay: TimeInterval, _ block: @escaping () -> Void) -> TimerHandle
}

public final class DispatchSupervisorScheduler: SupervisorScheduler {
    private final class Handle: TimerHandle {
        private let item: DispatchWorkItem

        init(_ item: DispatchWorkItem) {
            self.item = item
        }

        func cancel() {
            item.cancel()
        }
    }

    private let queue: DispatchQueue

    public init(queue: DispatchQueue = DispatchQueue(label: "videopipeline.supervisor.timers")) {
        self.queue = queue
    }

    public func schedule(after delay: TimeInterval, _ block: @escaping () -> Void) -> TimerHandle {
        let item = DispatchWorkItem(block: block)
        queue.asyncAfter(deadline: .now() + delay, execute: item)
        return Handle(item)
    }
}
