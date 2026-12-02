import Foundation
import XCTest

@testable import VideoPipelineCore

final class ServiceRoleTests: XCTestCase {
    func testServiceNamesExistInSchema() throws {
        // <repo>/macos-app/Tests/VideoPipelineCoreTests/ServiceRoleTests.swift -> <repo>
        let repoRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let schemaURL = repoRoot.appendingPathComponent("schemas/defs/service-name.schema.json")
        let data = try Data(contentsOf: schemaURL)
        let json = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let allowed = try XCTUnwrap(json["enum"] as? [String])
        for role in ServiceRole.allCases {
            XCTAssertTrue(allowed.contains(role.serviceName), "\(role.serviceName) missing in schema")
        }
    }

    func testInstanceName() {
        XCTAssertEqual(ServiceRole.encoder.instanceName(host: "macmini"), "encoder@macmini")
        XCTAssertEqual(ServiceRole.hashWorker.instanceName(host: "macmini"), "hash-worker@macmini")
    }

    func testVersion() {
        XCTAssertEqual(
            AppInfo.version(infoDictionary: ["CFBundleShortVersionString": "1.2.3", "CFBundleVersion": "42"]),
            "1.2.3 (42)"
        )
        XCTAssertEqual(AppInfo.version(infoDictionary: ["CFBundleShortVersionString": "1.2.3"]), "1.2.3")
        XCTAssertEqual(AppInfo.version(infoDictionary: nil), "dev")
    }
}
