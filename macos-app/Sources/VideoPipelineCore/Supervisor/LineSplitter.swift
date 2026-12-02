import Foundation

/// Turns arbitrary chunks of process output into lines.
public struct LineSplitter {
    public let maxLineBytes: Int
    private var buffer = Data()

    public init(maxLineBytes: Int = 16 * 1024) {
        self.maxLineBytes = maxLineBytes
    }

    /// Complete lines in `data` (`\n` or `\r\n` terminated). A line reaching `maxLineBytes` is cut there.
    public mutating func append(_ data: Data) -> [String] {
        var lines: [String] = []
        for byte in data {
            if byte == 0x0A {
                lines.append(takeLine())
            } else {
                buffer.append(byte)
                if buffer.count >= maxLineBytes {
                    lines.append(takeLine())
                }
            }
        }
        return lines
    }

    /// The unterminated remainder (at EOF), if any.
    public mutating func flush() -> [String] {
        buffer.isEmpty ? [] : [takeLine()]
    }

    private mutating func takeLine() -> String {
        var bytes = buffer
        buffer.removeAll(keepingCapacity: true)
        if bytes.last == 0x0D {
            bytes.removeLast()
        }
        return String(decoding: bytes, as: UTF8.self)
    }
}
