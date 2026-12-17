import Foundation
import HostlerKit
import Testing
@testable import Hostler

/// P7d's wiring in `AppModel` (R2.1, R2.6): the window has its own unlock form, cleared when the
/// main window closes; Touch ID asks once by itself per service instance seen locked; a
/// replace noticed in `replaced_files` removes the saved password; nothing reaches the real
/// Keychain (a `MemoryKeychain`).
@Suite(.timeLimit(.minutes(1))) @MainActor struct AppModelKeychainTests {
    static let home = "/tmp/hostler-app-model"

    func model(saved: Bool = true) -> (AppModel, MemoryKeychain) {
        let keychain = MemoryKeychain()
        if saved { keychain.items[Self.home] = SecretText("correct horse") }
        let model = AppModel(env: .fake(
            connection: AppModelConnectionTests.environment(AppModelConnectionTests.Counter()),
            keychain: keychain))
        model.touchID.refresh()
        return (model, keychain)
    }

    @Test func touchIDIsPerTheConnectionsHome() throws {
        let (model, _) = model()
        let store = try #require(model.store)
        #expect(store.home == Self.home)
        #expect(model.touchID.home == Self.home)
        #expect(model.touchID.isOffered)
        #expect(model.unlock.touchID === model.touchID)
        #expect(model.windowUnlock.touchID === model.touchID)
        #expect(model.gate.touchID === model.touchID)
    }

    /// The automatic prompt across a reconnect is driven through a real `HostlerStore` in
    /// `TouchIDUnlockTests.aRestartPromptsOnceAfterTheResyncNotBefore` (HostlerKit, which has the
    /// fake service); here: the store that is not live is never believed.
    @Test func aStoreThatIsNotLiveDecidesNothing() throws {
        let (model, keychain) = model()
        let store = try #require(model.store)
        store.connected(instance: "B", connection: 1)
        #expect(!store.isLive)
        model.touchID.follow(store)
        #expect(keychain.reads == 0)
        #expect(model.touchID.automaticPrompt == nil)
    }

    @Test func anUnlockByAnyRouteClearsBothForms() {
        let (model, _) = model()
        model.lockStateSeen(.locked)
        model.unlock.password.text = "typed in the popover"
        model.windowUnlock.password.text = "typed in the window"
        model.windowUnlock.confirmation.text = "typed in the window"
        model.lockStateSeen(.unlocked)
        #expect(model.unlock.password.isEmpty)
        #expect(model.windowUnlock.password.isEmpty)
        #expect(model.windowUnlock.confirmation.isEmpty)
    }

    @Test func aReplacedFileSeenWhileRunningRemovesTheSavedPassword() {
        let (model, keychain) = model()
        // The files kept before the app started are no news.
        model.replacedSeen(["/h/hostler.kdbx.replaced-1"])
        #expect(keychain.deletes.isEmpty)
        model.replacedSeen(["/h/hostler.kdbx.replaced-1"])
        #expect(keychain.deletes.isEmpty)
        model.replacedSeen(["/h/hostler.kdbx.replaced-1", "/h/hostler.kdbx.replaced-2"])
        #expect(keychain.deletes == [Self.home])
        #expect(!model.touchID.isOffered)
    }

    @Test func mainWindowClosedClearsTheWindowsFormsOnly() {
        let (model, _) = model()
        model.windowUnlock.password.text = "typed in the window"
        model.windowUnlock.confirmation.text = "typed in the window"
        model.unlock.password.text = "typed in the popover"
        model.recreate.password.text = "typed"
        model.export.password.text = "typed"
        model.importer.archivePassword.text = "typed"
        model.importer.newPassword.text = "typed"
        model.touchID.turnOnPassword.text = "typed"
        model.mainWindowClosed()
        #expect(model.touchID.turnOnPassword.isEmpty)
        #expect(model.windowUnlock.password.isEmpty)
        #expect(model.windowUnlock.confirmation.isEmpty)
        #expect(model.recreate.password.isEmpty)
        #expect(model.export.password.isEmpty)
        #expect(model.importer.archivePassword.isEmpty)
        #expect(model.importer.newPassword.isEmpty)
        #expect(model.unlock.password.text == "typed in the popover")
    }

    @Test func theTwoFormsAreSeparate() {
        let (model, _) = model()
        #expect(model.unlock !== model.windowUnlock)
        #expect(model.unlock.password !== model.windowUnlock.password)
        #expect(model.windowUnlock.limit === model.limit)
    }

    @Test func nothingReadsTheKeychainBeforeStart() {
        let keychain = MemoryKeychain()
        keychain.items[Self.home] = SecretText("correct horse")
        let model = AppModel(env: .fake(
            connection: AppModelConnectionTests.environment(AppModelConnectionTests.Counter()),
            keychain: keychain))
        #expect(!model.touchID.isOffered)
        #expect(keychain.reads == 0)
    }
}
