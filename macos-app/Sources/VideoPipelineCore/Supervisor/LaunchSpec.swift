import Foundation

/// Command and complete environment of one supervised child. The only code path that combines
/// `ResolvedTools`, `LaunchCommand`, `ChildEnvironment.make` and `supervisedEnvironment`, so the result
/// always contains `VP_EXIT_WITH_PARENT=1`. Pure function, no I/O.
///
/// - Parameters:
///   - appBundlePath: path of the `.app`, or `nil` when not running from a bundle (development).
///   - bundleBinExists: whether `<bundle>/Contents/Resources/bin` exists; ignored without a bundle.
public func launchSpec(
    role: ServiceRole,
    settings: AppSettings,
    password: String?,
    appBundlePath: String?,
    bundleBinExists: Bool,
    base: [String: String]
) -> (LaunchCommand, [String: String]) {
    var binDirectory: String?
    if let bundle = appBundlePath, bundleBinExists {
        binDirectory = BundleLayout.binDirectory(appBundlePath: bundle)
    }
    let tools = ResolvedTools.resolve(overrides: settings.toolOverrides, bundleBinDirectory: binDirectory)
    let command: LaunchCommand
    switch role {
    case .encoder:
        command = LaunchCommand.encoder(tools: tools)
    case .hashWorker:
        command = LaunchCommand.hasher(overrides: settings.toolOverrides, appBundlePath: appBundlePath)
    }
    let environment = ChildEnvironment.make(
        role: role, settings: settings, password: password, tools: tools, base: base)
    return (command, supervisedEnvironment(environment))
}
