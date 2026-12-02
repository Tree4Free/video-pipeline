import Foundation
import IOKit
import IOKit.pwr_mgt
import VideoPipelineCore

/// Prevents idle system sleep through IOKit. The reason text shows up in `pmset -g assertions`.
/// The display may still sleep; closing a lid or choosing "Sleep" from the Apple menu is not prevented.
final class IOKitPowerAssertion: PowerAssertionAPI {
    func create(reason: String) -> UInt32? {
        var assertionID = IOPMAssertionID(0)
        let result = IOPMAssertionCreateWithName(
            kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
            IOPMAssertionLevel(kIOPMAssertionLevelOn),
            reason as CFString,
            &assertionID)
        return result == kIOReturnSuccess ? assertionID : nil
    }

    func release(_ id: UInt32) {
        _ = IOPMAssertionRelease(IOPMAssertionID(id))
    }
}
