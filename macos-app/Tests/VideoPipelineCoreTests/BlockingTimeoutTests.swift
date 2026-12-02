import Foundation
import XCTest

@testable import VideoPipelineCore

final class BlockingTimeoutTests: XCTestCase {
    func testFastWorkReturnsValue() async {
        let value = await runBlocking(timeout: 2) { 42 }
        XCTAssertEqual(value, 42)
    }

    func testSlowWorkTimesOut() async {
        let start = Date()
        let value: Int? = await runBlocking(timeout: 0.2) {
            Thread.sleep(forTimeInterval: 2)
            return 1
        }
        XCTAssertNil(value)
        XCTAssertLessThan(Date().timeIntervalSince(start), 1)
    }

    func testResumesExactlyOnceWhenWorkFinishesNearTimeout() async {
        for _ in 0..<20 {
            let value: Int? = await runBlocking(timeout: 0.01) {
                Thread.sleep(forTimeInterval: 0.01)
                return 7
            }
            XCTAssertTrue(value == nil || value == 7)
        }
    }
}
