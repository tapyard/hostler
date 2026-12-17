import Foundation
import HostlerKit

@MainActor
final class FakeWindowRaiser: WindowRaising {
    var hasEligibleWindows = false
    var hasMainWindow = false
    private(set) var raiseAllCount = 0

    func raiseAll() { raiseAllCount += 1 }
}
