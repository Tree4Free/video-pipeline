import Foundation

/// Where the per-service log files live: `<home>/Library/Logs/VideoPipeline/`.
public enum LogLocation {
    public static func directory(homeDirectory: String) -> String {
        var home = homeDirectory
        while home.count > 1 && home.hasSuffix("/") {
            home.removeLast()
        }
        return home + "/Library/Logs/VideoPipeline"
    }

    /// `encoder.log` / `hash-worker.log`.
    public static func filePath(for role: ServiceRole, homeDirectory: String) -> String {
        directory(homeDirectory: homeDirectory) + "/" + role.serviceName + ".log"
    }
}

/// Keeps the last `capacity` elements.
public struct RingBuffer<Element> {
    public let capacity: Int
    private var items: [Element] = []

    public init(capacity: Int) {
        self.capacity = max(capacity, 1)
    }

    public mutating func append(_ element: Element) {
        items.append(element)
        if items.count > capacity {
            items.removeFirst(items.count - capacity)
        }
    }

    public var elements: [Element] { items }
}

/// Append-only log file with size-based rotation: `x.log` -> `x.log.1` -> ... -> `x.log.<keep>`;
/// the oldest file is dropped. Not thread-safe; used from the supervisor queue only.
public final class RotatingLogFile {
    public let path: String
    private let maxBytes: Int
    private let keep: Int
    private var handle: FileHandle?
    private var size = 0

    public init(path: String, maxBytes: Int = 10 * 1024 * 1024, keep: Int = 3) {
        self.path = path
        self.maxBytes = maxBytes
        self.keep = max(keep, 1)
    }

    deinit {
        try? handle?.close()
    }

    /// Appends `line` and a newline. I/O errors are swallowed: logging must never break the service.
    public func write(line: String) {
        let data = Data((line + "\n").utf8)
        guard openIfNeeded() != nil else { return }
        if size > 0 && size + data.count > maxBytes {
            rotate()
        }
        guard let handle = openIfNeeded() else { return }
        do {
            try handle.write(contentsOf: data)
            size += data.count
        } catch {
            try? handle.close()
            self.handle = nil
        }
    }

    private func openIfNeeded() -> FileHandle? {
        if let handle = handle { return handle }
        let manager = FileManager.default
        let directory = (path as NSString).deletingLastPathComponent
        try? manager.createDirectory(atPath: directory, withIntermediateDirectories: true)
        if !manager.fileExists(atPath: path) {
            _ = manager.createFile(atPath: path, contents: nil)
        }
        guard let opened = FileHandle(forWritingAtPath: path) else { return nil }
        do {
            let end = try opened.seekToEnd()
            size = Int(end)
        } catch {
            size = 0
        }
        handle = opened
        return opened
    }

    private func rotate() {
        try? handle?.close()
        handle = nil
        size = 0
        let manager = FileManager.default
        try? manager.removeItem(atPath: "\(path).\(keep)")
        var index = keep - 1
        while index >= 1 {
            let source = "\(path).\(index)"
            if manager.fileExists(atPath: source) {
                try? manager.moveItem(atPath: source, toPath: "\(path).\(index + 1)")
            }
            index -= 1
        }
        try? manager.moveItem(atPath: path, toPath: "\(path).1")
    }
}

/// Log of one service: file plus in-memory ring buffer. Child lines are stored unchanged (the
/// services log JSON); the supervisor's own lines get a timestamp and a `[supervisor]` prefix.
/// Not thread-safe; used from the supervisor queue only.
public final class ServiceLog {
    public let filePath: String
    private let file: RotatingLogFile
    private var ring: RingBuffer<String>
    private let clock: () -> Date
    private let formatter = ISO8601DateFormatter()

    public init(
        filePath: String,
        ringCapacity: Int = 500,
        maxBytes: Int = 10 * 1024 * 1024,
        keep: Int = 3,
        clock: @escaping () -> Date = Date.init
    ) {
        self.filePath = filePath
        self.file = RotatingLogFile(path: filePath, maxBytes: maxBytes, keep: keep)
        self.ring = RingBuffer(capacity: ringCapacity)
        self.clock = clock
    }

    public func appendChild(_ line: String) {
        ring.append(line)
        file.write(line: line)
    }

    public func appendSupervisor(_ message: String) {
        appendChild("\(formatter.string(from: clock())) [supervisor] \(message)")
    }

    public func recentLines() -> [String] {
        ring.elements
    }
}
