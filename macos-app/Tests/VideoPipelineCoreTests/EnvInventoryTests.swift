import Foundation
import XCTest

@testable import VideoPipelineCore

/// Fails when a service starts reading a new `VP_*` variable that `ChildEnvironment` does not know about.
final class EnvInventoryTests: XCTestCase {
    private let streamNames: Set<String> = ["VP_EVENTS", "VP_HASH", "VP_ENCODE"]

    private func variables(in text: String) -> Set<String> {
        var found: Set<String> = []
        var current = ""
        func flush() {
            // Skip prefixes such as "VP_NATS_" used in prose.
            if current.hasPrefix("VP_") && !current.hasSuffix("_") { found.insert(current) }
            current = ""
        }
        var previous: Character = " "
        for ch in text {
            let isName = (ch >= "A" && ch <= "Z") || (ch >= "0" && ch <= "9") || ch == "_"
            if isName {
                if current.isEmpty {
                    let isWordStart = !(previous.isLetter || previous.isNumber || previous == "_")
                    if isWordStart && ch == "V" { current = "V" }
                } else {
                    current.append(ch)
                }
            } else {
                flush()
            }
            previous = ch
        }
        flush()
        return found
    }

    func testAllVariablesReadByServicesAreKnown() throws {
        let repoRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let roots = ["crates/common/src", "crates/encoder/src", "python/hash-service/src/hash_service"]
        var found: Set<String> = []
        var scanned = 0
        for root in roots {
            let directory = repoRoot.appendingPathComponent(root).path
            let enumerator = try XCTUnwrap(FileManager.default.enumerator(atPath: directory), directory)
            for case let relative as String in enumerator {
                guard relative.hasSuffix(".rs") || relative.hasSuffix(".py") else { continue }
                let path = directory + "/" + relative
                guard let text = try? String(contentsOfFile: path, encoding: .utf8) else { continue }
                scanned += 1
                found.formUnion(variables(in: text))
            }
        }
        XCTAssertGreaterThan(scanned, 10)
        found.subtract(streamNames)
        XCTAssertTrue(found.contains("VP_NATS_URL"), "scan found nothing: \(found)")
        let unknown = found.subtracting(ChildEnvironment.knownVariables)
        XCTAssertTrue(unknown.isEmpty, "Unknown VP_* variables, add them to ChildEnvironment: \(unknown.sorted())")
    }

    func testSetVariablesAreKnown() {
        var s = AppSettings.defaults(hostName: "mac", homeDirectory: "/Users/me")
        s.storageRoot = "/Volumes/media"
        s.natsCAFile = "/ca.pem"
        s.toolOverrides.xav = "/xav"
        let t = ResolvedTools.resolve(overrides: s.toolOverrides, bundleBinDirectory: "/bin")
        for role in ServiceRole.allCases {
            let env = ChildEnvironment.make(role: role, settings: s, password: "pw", tools: t, base: [:])
            for key in env.keys where key.hasPrefix("VP_") {
                XCTAssertTrue(ChildEnvironment.knownVariables.contains(key), key)
            }
        }
    }
}
