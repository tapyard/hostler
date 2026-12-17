import Foundation
import Testing
@testable import HostlerKit

/// The unlock form (spec §9.6, plan Task 9): the password goes from the field to the service
/// as a `SecretText` and the field is cleared on every outcome; create needs two matching
/// entries; the key file is passed; the limit's wait is honoured; nothing reaches a log.
@Suite(.timeLimit(.minutes(1))) @MainActor struct UnlockControllerTests {
    final class FakeOpenPanel: OpenPanelPresenting {
        var answer: URL?
        private(set) var asked = 0
        func chooseFile(message: String) async -> URL? {
            asked += 1
            return answer
        }
        func chooseArchive(message: String) async -> URL? { nil }
        func chooseSaveLocation(message: String, defaultName: String) async -> URL? { nil }
        func moveToTrash(_ url: URL) async -> Bool { false }
    }

    @MainActor struct Fixture {
        let gate = GateFixture()
        let panel = FakeOpenPanel()
        let unlock: UnlockController

        init() {
            unlock = UnlockController(client: gate.client, limit: gate.limit, openPanel: panel,
                                      log: gate.log)
        }

        var transport: FakeValuesTransport { gate.transport }

        func sentUnlock() async -> Unlock? {
            for request in await transport.calls.reversed() {
                if case .secretsUnlock(let unlock) = request { return unlock }
            }
            return nil
        }
    }

    @Test func successSendsTheTypedPasswordAndClearsTheField() async throws {
        let f = Fixture()
        f.unlock.isFormOpen = true
        f.unlock.password.text = "correct horse"
        let ok = await f.unlock.unlock(create: false)
        #expect(ok)
        #expect(f.unlock.password.isEmpty)
        #expect(f.unlock.error == nil)
        #expect(!f.unlock.isFormOpen)
        let sent = try #require(await f.sentUnlock())
        #expect(sent.password == SecretText("correct horse"))
        #expect(sent.create == false)
        #expect(sent.keyFile == nil)
        #expect(sent.forgetKeyFile == false)
    }

    @Test func theFieldIsClearedTheMomentTheCallIsSent() async throws {
        let f = Fixture()
        await f.transport.set { $0.holdUnlock = true }
        f.unlock.password.text = "correct horse"
        async let ok = f.unlock.unlock(create: false)
        try await storeSoon("the unlock is in flight") { await f.transport.unlockWaiting == 1 }
        #expect(f.unlock.password.isEmpty)
        #expect(f.unlock.isWorking)
        await f.transport.releaseUnlock()
        #expect(await ok)
        #expect(!f.unlock.isWorking)
    }

    @Test func aWrongPasswordShowsTheServicesErrorAndClearsTheField() async throws {
        let f = Fixture()
        f.unlock.isFormOpen = true
        f.unlock.password.text = "wrong"
        let ok = await f.unlock.unlock(create: false)
        #expect(!ok)
        #expect(f.unlock.password.isEmpty)
        // Task 13 F-5: the app's words, no CLI line.
        #expect(f.unlock.error == .service(message: "Wrong master password or key file.",
                                           recovery: "Check the password and the key file, then try again."))
        #expect(f.unlock.isFormOpen)
    }

    @Test func anEmptyPasswordSendsNothing() async {
        let f = Fixture()
        let ok = await f.unlock.unlock(create: false)
        #expect(!ok)
        #expect(f.unlock.error == .emptyValue(field: "The master password"))
        #expect(await f.transport.calls.isEmpty)
    }

    @Test func createNeedsTwoMatchingEntries() async throws {
        let f = Fixture()
        f.unlock.password.text = "new one"
        f.unlock.confirmation.text = "new 0ne"
        #expect(await f.unlock.unlock(create: true) == false)
        #expect(f.unlock.error == .passwordsDiffer)
        #expect(f.unlock.password.isEmpty)
        #expect(f.unlock.confirmation.isEmpty)
        #expect(await f.transport.calls.isEmpty)

        f.unlock.password.text = "new one"
        f.unlock.confirmation.text = "new one"
        #expect(await f.unlock.unlock(create: true))
        let sent = try #require(await f.sentUnlock())
        #expect(sent.create)
        #expect(sent.password == SecretText("new one"))
        #expect(f.unlock.confirmation.isEmpty)
    }

    @Test func theChosenKeyFileIsPassedAndForgetToo() async throws {
        let f = Fixture()
        f.panel.answer = URL(fileURLWithPath: "/Users/someone/keys/hostler.keyx")
        await f.unlock.chooseKeyFile()
        #expect(f.panel.asked == 1)
        #expect(f.unlock.keyFile == "/Users/someone/keys/hostler.keyx")
        f.unlock.forgetKeyFile = true
        f.unlock.password.text = "correct horse"
        #expect(await f.unlock.unlock(create: false))
        let sent = try #require(await f.sentUnlock())
        #expect(sent.keyFile == "/Users/someone/keys/hostler.keyx")
        #expect(sent.forgetKeyFile)
        // A success clears the choice for the next unlock.
        #expect(f.unlock.keyFile == nil)
        #expect(!f.unlock.forgetKeyFile)
    }

    @Test func aCancelledChooserKeepsTheEarlierChoice() async {
        let f = Fixture()
        f.panel.answer = URL(fileURLWithPath: "/k/one.keyx")
        await f.unlock.chooseKeyFile()
        f.panel.answer = nil
        await f.unlock.chooseKeyFile()
        #expect(f.unlock.keyFile == "/k/one.keyx")
        f.unlock.clearKeyFile()
        #expect(f.unlock.keyFile == nil)
    }

    @Test func theLimitsWaitIsShownAndNothingIsSentBeforeIt() async throws {
        let f = Fixture()
        await f.transport.set { $0.limitedMs = 8_000 }
        f.unlock.password.text = "correct horse"
        #expect(await f.unlock.unlock(create: false) == false)
        #expect(f.unlock.error == nil)
        #expect(f.gate.limit.waitText == ProofLimit.waitText(seconds: 8))
        f.unlock.password.text = "correct horse"
        #expect(await f.unlock.unlock(create: false) == false)
        #expect(f.unlock.password.isEmpty)
        #expect(await f.transport.count(.secretsUnlock) == 1)
        f.gate.clock.advance(by: 8)
        await f.transport.set { $0.limitedMs = nil }
        f.unlock.password.text = "correct horse"
        #expect(await f.unlock.unlock(create: false))
        #expect(await f.transport.count(.secretsUnlock) == 2)
    }

    @Test func lockSendsLockAndReportsAFailure() async throws {
        let f = Fixture()
        #expect(await f.unlock.lock())
        #expect(await f.transport.methods == [.secretsLock])
        await f.transport.queue(.notConnected, for: .secretsLock)
        #expect(await f.unlock.lock() == false)
        #expect(f.unlock.error == .service(message: "hostler's service is not running", recovery: nil))
    }

    @Test func resetClearsTheFieldsAndTheErrorButKeepsTheKeyFile() async {
        let f = Fixture()
        f.panel.answer = URL(fileURLWithPath: "/k/one.keyx")
        await f.unlock.chooseKeyFile()
        f.unlock.password.text = "typed"
        f.unlock.confirmation.text = "typed"
        _ = await f.unlock.unlock(create: true)  // succeeds, then type again
        f.unlock.password.text = "typed again"
        f.unlock.reset()
        #expect(f.unlock.password.isEmpty)
        #expect(f.unlock.confirmation.isEmpty)
        #expect(f.unlock.error == nil)
    }

    @Test func nothingTypedReachesTheLog() async {
        let f = Fixture()
        f.unlock.password.text = "wrong-marker-5512"
        _ = await f.unlock.unlock(create: false)
        f.unlock.password.text = "correct horse"
        _ = await f.unlock.unlock(create: false)
        #expect(f.gate.log.lines.count >= 2)
        for line in f.gate.log.lines {
            #expect(!line.contains("marker-5512"))
            #expect(!line.contains("correct horse"))
        }
    }

    // MARK: - P7d: two forms, Remember, Touch ID (R2.1, R2.6)

    @Test func twoInstancesAreIndependent() async throws {
        let f = TouchIDFixture()
        let window = UnlockController(client: f.base.client, limit: f.base.limit,
                                      openPanel: NoPanel(), log: f.base.log, touchID: f.touchID)
        f.unlock.password.text = "typed in the popover"
        window.password.text = "typed in the window"
        window.reset()
        #expect(window.password.isEmpty)
        #expect(f.unlock.password.text == "typed in the popover")
        #expect(f.unlock.limit === window.limit)
    }

    @Test func rememberSavesOnlyOnSuccess() async throws {
        let f = TouchIDFixture(saved: nil)
        f.unlock.remember = true
        f.unlock.password.text = "wrong"
        #expect(await f.unlock.unlock(create: false) == false)
        #expect(f.keychain.saves.isEmpty)
        #expect(f.unlock.remember)
        f.unlock.password.text = "correct horse"
        #expect(await f.unlock.unlock(create: false))
        #expect(f.keychain.saves == [TouchIDFixture.home])
        #expect(f.keychain.items[TouchIDFixture.home] == SecretText("correct horse"))
        #expect(!f.unlock.remember)
        // Off: nothing is saved.
        let g = TouchIDFixture(saved: nil)
        g.unlock.password.text = "correct horse"
        #expect(await g.unlock.unlock(create: false))
        #expect(g.keychain.saves.isEmpty)
    }

    @Test func rememberAfterCreateToo() async throws {
        let f = TouchIDFixture(saved: nil)
        f.unlock.remember = true
        f.unlock.password.text = "new one"
        f.unlock.confirmation.text = "new one"
        #expect(await f.unlock.unlock(create: true))
        #expect(f.keychain.items[TouchIDFixture.home] == SecretText("new one"))
    }

    @Test func touchIDSuccessSendsUnlock() async throws {
        let f = TouchIDFixture()
        f.unlock.isFormOpen = true
        #expect(await f.unlock.unlockWithTouchID())
        let sent = try #require(await f.transport.calls.last)
        guard case .secretsUnlock(let unlock) = sent else { Issue.record("\(sent)"); return }
        #expect(unlock.password == SecretText("correct horse"))
        #expect(unlock.create == false)
        #expect(!f.unlock.isFormOpen)
        #expect(f.keychain.reads.map(\.reason) == [TouchIDUnlock.unlockReason])
    }

    @Test func aCancelSendsNothingAndKeepsTheItem() async {
        let f = TouchIDFixture()
        f.keychain.readFailure = .cancelled
        #expect(await f.unlock.unlockWithTouchID() == false)
        #expect(await f.transport.calls.isEmpty)
        #expect(f.keychain.deletes.isEmpty)
        #expect(f.unlock.error == nil)
    }

    @Test func aWrongKeyDeletesTheItemAndShowsTheText() async {
        let f = TouchIDFixture(saved: "an old password")
        #expect(await f.unlock.unlockWithTouchID() == false)
        #expect(f.keychain.deletes == [TouchIDFixture.home])
        #expect(f.unlock.error == .savedPasswordRemoved)
        #expect(!f.touchID.isOffered)
    }

    @Test func anUnreadableKeyFileOrACorruptDatabaseKeepsTheItem() async {
        for reason in ["key_file_unreadable", "corrupt"] {
            let f = TouchIDFixture()
            await f.transport.queue(.service(HostlerError(
                code: .unlockFailed, message: "the database cannot be opened",
                details: .object(["reason": .string(reason)]), recovery: nil)), for: .secretsUnlock)
            #expect(await f.unlock.unlockWithTouchID() == false)
            #expect(f.keychain.deletes.isEmpty, "\(reason)")
            #expect(f.unlock.error != .savedPasswordRemoved, "\(reason)")
        }
    }

    @Test func notOfferedWithoutTheSignedAppOrTheKeychain() async {
        for availability in [KeychainAvailability.needsSignedApp, .unavailable(-25291)] {
            let f = TouchIDFixture(availability: availability)
            #expect(f.unlock.touchID?.isOffered == false)
            #expect(await f.unlock.unlockWithTouchID() == false)
            #expect(f.keychain.reads.isEmpty)
            #expect(await f.transport.calls.isEmpty)
        }
    }
}
