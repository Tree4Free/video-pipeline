import XCTest

@testable import VideoPipelineCore

final class SupervisedEnvironmentTests: XCTestCase {
    func testAddsExitWithParentAndKeepsOtherKeys() {
        let result = supervisedEnvironment(["VP_NATS_URL": "tls://nas:4222", "A": "b"])
        XCTAssertEqual(result["VP_EXIT_WITH_PARENT"], "1")
        XCTAssertEqual(result["VP_NATS_URL"], "tls://nas:4222")
        XCTAssertEqual(result["A"], "b")
        XCTAssertEqual(result.count, 3)
    }

    func testOverridesExistingValue() {
        XCTAssertEqual(supervisedEnvironment(["VP_EXIT_WITH_PARENT": "0"])["VP_EXIT_WITH_PARENT"], "1")
    }
}
