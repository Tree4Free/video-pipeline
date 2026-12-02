import Foundation

/// The messages of all issues that belong to one settings field, in order. The settings window shows them
/// directly below the field.
public func messages(_ issues: [ValidationIssue], for field: SettingsField) -> [String] {
    issues.filter { $0.field == field }.map { $0.message }
}
