import Foundation

/// The last lines of the worker log in memory, plus a log file with one rotation.
public final class LogBuffer: @unchecked Sendable {
    public let capacity: Int
    public let fileURL: URL?
    public let maxFileBytes: Int

    private let lock = NSLock()
    private var lines: [String] = []

    public init(capacity: Int = 2000, fileURL: URL? = nil, maxFileBytes: Int = 5 * 1024 * 1024) {
        self.capacity = max(1, capacity)
        self.fileURL = fileURL
        self.maxFileBytes = maxFileBytes
    }

    public func append(_ line: String) {
        lock.lock()
        defer { lock.unlock() }
        lines.append(line)
        if lines.count > capacity {
            lines.removeFirst(lines.count - capacity)
        }
        write(line)
    }

    /// The buffered lines, oldest first.
    public var snapshot: [String] {
        lock.lock()
        defer { lock.unlock() }
        return lines
    }

    private func write(_ line: String) {
        guard let url = fileURL else { return }
        let manager = FileManager.default
        try? manager.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        if let size = (try? manager.attributesOfItem(atPath: url.path))?[.size] as? Int, size >= maxFileBytes {
            let old = url.appendingPathExtension("1")
            try? manager.removeItem(at: old)
            try? manager.moveItem(at: url, to: old)
        }
        if !manager.fileExists(atPath: url.path) {
            _ = manager.createFile(atPath: url.path, contents: nil)
        }
        guard let handle = try? FileHandle(forWritingTo: url) else { return }
        defer { try? handle.close() }
        _ = try? handle.seekToEnd()
        try? handle.write(contentsOf: Data((line + "\n").utf8))
    }
}
