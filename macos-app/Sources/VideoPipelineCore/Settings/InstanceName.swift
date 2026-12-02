import Foundation

/// Rules for the host part of `<service>@<host>`, matching the envelope `source` pattern
/// `^[A-Za-z0-9][A-Za-z0-9._-]{0,252}$` (`schemas/envelope.schema.json`, `crates/common/src/nats/envelope.rs`).
public enum InstanceName {
    public static let maxHostLength = 253
    public static let fallbackHost = "mac"

    private static func isAlphanumeric(_ scalar: Unicode.Scalar) -> Bool {
        (scalar.value >= 0x30 && scalar.value <= 0x39)
            || (scalar.value >= 0x41 && scalar.value <= 0x5A)
            || (scalar.value >= 0x61 && scalar.value <= 0x7A)
    }

    private static func isAllowedInner(_ scalar: Unicode.Scalar) -> Bool {
        isAlphanumeric(scalar) || scalar == "." || scalar == "_" || scalar == "-"
    }

    public static func isValidHost(_ host: String) -> Bool {
        let scalars = Array(host.unicodeScalars)
        guard let first = scalars.first, scalars.count <= maxHostLength, isAlphanumeric(first) else {
            return false
        }
        for scalar in scalars where !isAllowedInner(scalar) {
            return false
        }
        return true
    }

    /// Derives a valid host name from the machine's host name (`Mac-mini.local` -> `Mac-mini`).
    public static func defaultHost(from hostName: String) -> String {
        var name = hostName
        if name.lowercased().hasSuffix(".local") {
            name = String(name.dropLast(".local".count))
        }
        var mapped = String.UnicodeScalarView()
        for scalar in name.unicodeScalars {
            mapped.append(isAllowedInner(scalar) ? scalar : "-")
        }
        var result = Array(String(mapped).unicodeScalars)
        while let first = result.first, !isAlphanumeric(first) {
            result.removeFirst()
        }
        if result.count > maxHostLength {
            result = Array(result.prefix(maxHostLength))
        }
        var text = String.UnicodeScalarView()
        text.append(contentsOf: result)
        let value = String(text)
        return value.isEmpty ? fallbackHost : value
    }
}
