import Foundation

/// Minimal PEM reader for the CA file check. Extracts the DER bytes; parsing the certificate itself is left to
/// the app target (`SecCertificateCreateWithData`).
public enum PEM {
    private static let beginMarker = "-----BEGIN CERTIFICATE-----"
    private static let endMarker = "-----END CERTIFICATE-----"

    /// The DER data of every `CERTIFICATE` block. Other blocks (private keys, ...) are ignored. Returns `[]`
    /// when there is no certificate block or when any block holds invalid base64.
    public static func certificateDERs(in text: String) -> [Data] {
        var result: [Data] = []
        var rest = Substring(text)
        while let begin = rest.range(of: beginMarker) {
            let afterBegin = rest[begin.upperBound...]
            guard let end = afterBegin.range(of: endMarker) else { return [] }
            let body = afterBegin[afterBegin.startIndex..<end.lowerBound]
            let compact = String(body.filter { !$0.isWhitespace })
            guard !compact.isEmpty, let data = Data(base64Encoded: compact) else { return [] }
            result.append(data)
            rest = afterBegin[end.upperBound...]
        }
        return result
    }
}
