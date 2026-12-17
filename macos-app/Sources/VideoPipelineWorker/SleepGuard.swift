import Foundation
import IOKit
import IOKit.pwr_mgt

/// Keeps the Mac from idle sleep while it is held. The reason shows up in
/// `pmset -g assertions`. The display may still sleep, and closing the lid still sleeps.
final class SleepGuard {
    private var assertionID: IOPMAssertionID?

    var isHeld: Bool { assertionID != nil }

    func set(_ hold: Bool) {
        if hold && assertionID == nil {
            var id = IOPMAssertionID(0)
            let result = IOPMAssertionCreateWithName(
                kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
                IOPMAssertionLevel(kIOPMAssertionLevelOn),
                "Video Pipeline Worker is hashing videos" as CFString,
                &id)
            if result == kIOReturnSuccess {
                assertionID = id
            }
        } else if !hold, let id = assertionID {
            _ = IOPMAssertionRelease(id)
            assertionID = nil
        }
    }

    deinit {
        set(false)
    }
}
