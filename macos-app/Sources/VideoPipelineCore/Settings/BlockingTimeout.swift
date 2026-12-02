import Dispatch
import Foundation

private final class OnceBox<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<T?, Never>?

    init(_ continuation: CheckedContinuation<T?, Never>) {
        self.continuation = continuation
    }

    /// Resumes the continuation the first time only.
    func finish(_ value: T?) {
        lock.lock()
        let pending = continuation
        continuation = nil
        lock.unlock()
        pending?.resume(returning: value)
    }
}

/// Runs blocking `work` on a background queue and returns its result, or `nil` after `timeout` seconds.
///
/// A hanging `work` (for example a `stat` on a dead SMB mount) keeps running on its thread after the timeout;
/// that is accepted for manual check buttons. The caller is never blocked.
public func runBlocking<T: Sendable>(timeout: TimeInterval, _ work: @escaping @Sendable () -> T) async -> T? {
    await withCheckedContinuation { (continuation: CheckedContinuation<T?, Never>) in
        let box = OnceBox<T>(continuation)
        DispatchQueue.global().async {
            box.finish(work())
        }
        DispatchQueue.global().asyncAfter(deadline: .now() + timeout) {
            box.finish(nil)
        }
    }
}
