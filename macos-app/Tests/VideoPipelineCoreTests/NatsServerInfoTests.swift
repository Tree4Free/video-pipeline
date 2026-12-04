import Foundation
import XCTest

@testable import VideoPipelineCore

final class NatsServerInfoTests: XCTestCase {
    func testParsesRealisticInfoLine() {
        let line =
            "INFO {\"server_id\":\"NABC\",\"server_name\":\"nas\",\"version\":\"2.11.0\","
            + "\"proto\":1,\"tls_required\":true,\"auth_required\":true}\r\n"
        let info = NatsServerInfo.parse(line: line)
        XCTAssertEqual(info?.serverName, "nas")
        XCTAssertEqual(info?.version, "2.11.0")
        XCTAssertEqual(info?.tlsRequired, true)
        XCTAssertEqual(info?.authRequired, true)
        XCTAssertEqual(info?.tlsAvailable, false)
    }

    func testMissingBooleansDefaultToFalse() {
        let info = NatsServerInfo.parse(line: "INFO {\"version\":\"2.10.1\"}")
        XCTAssertEqual(info, NatsServerInfo(serverName: nil, version: "2.10.1"))
    }

    func testRejectsNonInfoLines() {
        XCTAssertNil(NatsServerInfo.parse(line: "-ERR 'Authorization Violation'\r\n"))
        XCTAssertNil(NatsServerInfo.parse(line: "HTTP/1.1 400 Bad Request"))
        XCTAssertNil(NatsServerInfo.parse(line: ""))
        XCTAssertNil(NatsServerInfo.parse(line: "INFO"))
    }

    func testRejectsBrokenJSON() {
        XCTAssertNil(NatsServerInfo.parse(line: "INFO {\"server_name\":\"nas\""))
        XCTAssertNil(NatsServerInfo.parse(line: "INFO not json"))
        XCTAssertNil(NatsServerInfo.parse(line: "INFO {\"tls_required\":\"yes\"}"))
    }

    private func endpoint(_ url: String) -> NatsEndpoint {
        guard case .success(let value) = NatsEndpoint.parse(url) else {
            preconditionFailure("bad test URL")
        }
        return value
    }

    func testEvaluateTlsUrl() {
        let required = NatsServerInfo(tlsRequired: true)
        XCTAssertEqual(NatsServerInfo.evaluate(required, endpoint: endpoint("tls://nas:4222")), .ok(required))
        let available = NatsServerInfo(tlsAvailable: true)
        XCTAssertEqual(NatsServerInfo.evaluate(available, endpoint: endpoint("tls://nas:4222")), .ok(available))
        let plain = NatsServerInfo()
        guard case .tlsMismatch = NatsServerInfo.evaluate(plain, endpoint: endpoint("tls://nas:4222")) else {
            return XCTFail("expected tlsMismatch")
        }
    }

    func testEvaluateNatsUrl() {
        let plain = NatsServerInfo()
        XCTAssertEqual(NatsServerInfo.evaluate(plain, endpoint: endpoint("nats://nas:4222")), .ok(plain))
        let required = NatsServerInfo(tlsRequired: true)
        XCTAssertEqual(
            NatsServerInfo.evaluate(required, endpoint: endpoint("nats://nas:4222")),
            .tlsMismatch("server requires TLS, use tls://"))
    }
}
