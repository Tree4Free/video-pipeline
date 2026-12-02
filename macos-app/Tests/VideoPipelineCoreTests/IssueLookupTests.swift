import Foundation
import XCTest

@testable import VideoPipelineCore

final class IssueLookupTests: XCTestCase {
    func testMessagesAreFilteredByField() {
        let issues = [
            ValidationIssue(field: .natsUser(.encoder), message: "User is required"),
            ValidationIssue(field: .natsUser(.hashWorker), message: "User must not contain whitespace"),
            ValidationIssue(field: .natsUser(.encoder), message: "second"),
            ValidationIssue(field: .storageRoot, message: "Storage root is required"),
        ]
        XCTAssertEqual(messages(issues, for: .natsUser(.encoder)), ["User is required", "second"])
        XCTAssertEqual(messages(issues, for: .natsUser(.hashWorker)), ["User must not contain whitespace"])
        XCTAssertEqual(messages(issues, for: .natsURL), [])
    }
}
