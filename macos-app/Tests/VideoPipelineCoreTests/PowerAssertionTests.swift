import Foundation
import XCTest

@testable import VideoPipelineCore

private final class MockPowerAPI: PowerAssertionAPI {
    /// Results handed out by `create`, in order; `nil` simulates a refusal. After the last one: refusal.
    var results: [UInt32?] = [1]
    var created: [String] = []
    var released: [UInt32] = []

    func create(reason: String) -> UInt32? {
        created.append(reason)
        return results.isEmpty ? nil : results.removeFirst()
    }

    func release(_ id: UInt32) {
        released.append(id)
    }
}

final class PowerAssertionTests: XCTestCase {
    func testHoldsOnlyOnceAndReleasesOnce() {
        let api = MockPowerAPI()
        let controller = PowerAssertionController(api: api, reason: "why")
        XCTAssertFalse(controller.isHeld)

        controller.update(shouldHold: true)
        controller.update(shouldHold: true)
        XCTAssertTrue(controller.isHeld)
        XCTAssertEqual(api.created, ["why"])
        XCTAssertEqual(api.released, [])

        controller.update(shouldHold: false)
        controller.update(shouldHold: false)
        XCTAssertFalse(controller.isHeld)
        XCTAssertEqual(api.created.count, 1)
        XCTAssertEqual(api.released, [1])
    }

    func testReleaseWithoutHoldingDoesNothing() {
        let api = MockPowerAPI()
        let controller = PowerAssertionController(api: api, reason: "why")
        controller.update(shouldHold: false)
        XCTAssertEqual(api.created, [])
        XCTAssertEqual(api.released, [])
    }

    func testFailedCreateIsRetriedOnNextUpdate() {
        let api = MockPowerAPI()
        api.results = [nil, 7]
        let controller = PowerAssertionController(api: api, reason: "why")

        controller.update(shouldHold: true)
        XCTAssertFalse(controller.isHeld)
        XCTAssertEqual(api.created.count, 1)

        controller.update(shouldHold: true)
        XCTAssertTrue(controller.isHeld)
        XCTAssertEqual(api.created.count, 2)

        controller.update(shouldHold: false)
        XCTAssertEqual(api.released, [7])
    }

    func testHoldsAgainAfterRelease() {
        let api = MockPowerAPI()
        api.results = [1, 2]
        let controller = PowerAssertionController(api: api, reason: "why")
        controller.update(shouldHold: true)
        controller.update(shouldHold: false)
        controller.update(shouldHold: true)
        XCTAssertTrue(controller.isHeld)
        XCTAssertEqual(api.released, [1])
        controller.update(shouldHold: false)
        XCTAssertEqual(api.released, [1, 2])
    }

    func testShouldPreventSleep() {
        let failedRetry = ServiceState.failed(message: "x", retryInSeconds: 4)
        let failedManual = ServiceState.failedManual(message: "x")
        XCTAssertFalse(shouldPreventSleep(states: [], enabled: true))
        XCTAssertFalse(shouldPreventSleep(states: [.stopped, .stopped], enabled: true))
        XCTAssertTrue(shouldPreventSleep(states: [.running, .stopped], enabled: true))
        XCTAssertTrue(shouldPreventSleep(states: [.stopped, .starting], enabled: true))
        XCTAssertTrue(shouldPreventSleep(states: [.stopping], enabled: true))
        XCTAssertTrue(shouldPreventSleep(states: [failedRetry], enabled: true))
        XCTAssertFalse(shouldPreventSleep(states: [failedManual], enabled: true))
        XCTAssertFalse(shouldPreventSleep(states: [.running, .running], enabled: false))
    }
}
