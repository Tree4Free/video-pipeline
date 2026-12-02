import Foundation
import XCTest

@testable import VideoPipelineCore

final class InstanceNameTests: XCTestCase {
    func testValidHosts() {
        for host in ["mac", "Mac-mini", "mac.fritz.box", "a", "m_1", "0abc"] {
            XCTAssertTrue(InstanceName.isValidHost(host), host)
        }
        XCTAssertTrue(InstanceName.isValidHost(String(repeating: "a", count: 253)))
    }

    func testInvalidHosts() {
        for host in ["", "-mac", ".mac", "_mac", "my mac", "mäc", "mac@host", "mac/1"] {
            XCTAssertFalse(InstanceName.isValidHost(host), host)
        }
        XCTAssertFalse(InstanceName.isValidHost(String(repeating: "a", count: 254)))
    }

    func testDefaultHostSanitises() {
        XCTAssertEqual(InstanceName.defaultHost(from: "Mac-mini.local"), "Mac-mini")
        XCTAssertEqual(InstanceName.defaultHost(from: "Tom's Mac"), "Tom-s-Mac")
        XCTAssertEqual(InstanceName.defaultHost(from: "M\u{FC}ller"), "M-ller")
        XCTAssertEqual(InstanceName.defaultHost(from: "--mac"), "mac")
        XCTAssertEqual(InstanceName.defaultHost(from: ""), "mac")
        XCTAssertEqual(InstanceName.defaultHost(from: ".local"), "mac")
    }

    func testDefaultHostIsAlwaysValid() {
        for name in ["", "!!!", "Mac mini 2", "é", String(repeating: "x", count: 400)] {
            XCTAssertTrue(InstanceName.isValidHost(InstanceName.defaultHost(from: name)), name)
        }
    }
}
