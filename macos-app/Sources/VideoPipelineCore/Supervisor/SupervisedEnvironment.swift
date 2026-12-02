import Foundation

/// The environment of a supervised child: the settings environment (`ChildEnvironment.make`) plus
/// `VP_EXIT_WITH_PARENT=1` (#277), so the service exits when the app dies, even after `kill -9`.
/// The child must be the app's direct child for this to work (see `PosixProcessLauncher`).
public func supervisedEnvironment(_ environment: [String: String]) -> [String: String] {
    var result = environment
    result["VP_EXIT_WITH_PARENT"] = "1"
    return result
}
