import Foundation
import XCTest

@testable import VideoPipelineCore

final class PEMTests: XCTestCase {
    // Core only extracts the bytes, so any valid base64 payload works as a fixture.
    private let bodyA = "AQIDBAUGBwgJCgsMDQ4PEA=="
    private let bodyB = "EBESExQVFhcYGRobHB0eHw=="

    private func block(_ body: String, label: String = "CERTIFICATE", eol: String = "\n") -> String {
        "-----BEGIN \(label)-----\(eol)\(body)\(eol)-----END \(label)-----\(eol)"
    }

    func testOneCertificate() {
        let ders = PEM.certificateDERs(in: block(bodyA))
        XCTAssertEqual(ders, [Data(base64Encoded: bodyA)!])
        XCTAssertEqual(ders.first?.count, 16)
    }

    func testTwoCertificates() {
        let ders = PEM.certificateDERs(in: block(bodyA) + "\n" + block(bodyB))
        XCTAssertEqual(ders, [Data(base64Encoded: bodyA)!, Data(base64Encoded: bodyB)!])
    }

    func testCRLFLineEndings() {
        let ders = PEM.certificateDERs(in: block(bodyA, eol: "\r\n"))
        XCTAssertEqual(ders, [Data(base64Encoded: bodyA)!])
    }

    func testWrappedBase64Lines() {
        let wrapped = String(bodyA.prefix(8)) + "\n" + String(bodyA.dropFirst(8))
        XCTAssertEqual(PEM.certificateDERs(in: block(wrapped)), [Data(base64Encoded: bodyA)!])
    }

    func testPrivateKeyBlockIsIgnored() {
        let text = block(bodyB, label: "PRIVATE KEY") + block(bodyA)
        XCTAssertEqual(PEM.certificateDERs(in: text), [Data(base64Encoded: bodyA)!])
        XCTAssertEqual(PEM.certificateDERs(in: block(bodyB, label: "PRIVATE KEY")), [])
    }

    func testInvalidBase64() {
        XCTAssertEqual(PEM.certificateDERs(in: block("!!!not base64!!!")), [])
    }

    func testEmptyAndTruncated() {
        XCTAssertEqual(PEM.certificateDERs(in: ""), [])
        XCTAssertEqual(PEM.certificateDERs(in: "just text"), [])
        XCTAssertEqual(PEM.certificateDERs(in: "-----BEGIN CERTIFICATE-----\n\(bodyA)\n"), [])
        XCTAssertEqual(PEM.certificateDERs(in: block("")), [])
    }
}
