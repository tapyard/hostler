import Foundation
import HostlerKit
import Testing
@testable import Hostler

/// A notification click before any view could open a window reveals the popover; its
/// appearance then opens the window the click asked for, once (P2-5, review T6-3).
@Suite @MainActor struct PopoverRoutingTests {
    @Test func aFirstSecretsClickOpensTheMainWindowFromThePopover() {
        let host = FakeStatusItemHost()
        let model = AppModel(env: .fake(makeStatusItem: { _ in host }))
        model.start()
        model.open(.secrets)
        #expect(host.revealPanelCount == 1)
        #expect(PopoverView.pendingWindow(model) == WindowID.main)
        // The section stays for MainWindow to take.
        #expect(model.requestedSection == .secrets)
        model.requestedSection = nil // MainWindow took it
        #expect(PopoverView.pendingWindow(model) == nil)
    }

    @Test func aFirstAboutClickOpensAboutOnce() {
        let host = FakeStatusItemHost()
        let model = AppModel(env: .fake(makeStatusItem: { _ in host }))
        model.start()
        model.open(.about)
        #expect(PopoverView.pendingWindow(model) == WindowID.about)
        #expect(!model.aboutRequested)
        #expect(PopoverView.pendingWindow(model) == nil)
    }

    @Test func aPlainPopoverOpensNothing() {
        let model = AppModel(env: .fake())
        #expect(PopoverView.pendingWindow(model) == nil)
    }
}
