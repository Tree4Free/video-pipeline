import Foundation
import XCTest

@testable import VideoPipelineCore

final class NatsEndpointTests: XCTestCase {
    func testTlsWithPort() throws {
        let e = try NatsEndpoint.parse("tls://nas.local:4222").get()
        XCTAssertEqual(e, NatsEndpoint(host: "nas.local", port: 4222, usesTLS: true))
    }

    func testDefaultPort() throws {
        let e = try NatsEndpoint.parse("nats://10.0.0.2").get()
        XCTAssertEqual(e, NatsEndpoint(host: "10.0.0.2", port: 4222, usesTLS: false))
    }

    func testIPv6() throws {
        let e = try NatsEndpoint.parse("tls://[fd00::1]:4333").get()
        XCTAssertEqual(e, NatsEndpoint(host: "fd00::1", port: 4333, usesTLS: true))
    }

    func testRejectsInvalid() {
        for url in [
            "http://x", "nas.local:4222", "tls://", "tls://:4222", "tls://host:0", "tls://host:70000",
            "tls://host:abc", "tls://user:pw@host", "",
        ] {
            if case .success = NatsEndpoint.parse(url) {
                XCTFail("should be rejected: \(url)")
            }
        }
    }
}
