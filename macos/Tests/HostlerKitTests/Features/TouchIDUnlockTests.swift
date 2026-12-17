import Foundation
import Testing
@testable import HostlerKit

/// Touch ID (R2.6): offered only with an item and a signed app; the automatic prompt happens
/// once per service instance seen locked; a read that returns after the store turned unlocked
/// sends nothing (P-18); the item goes only on a wrong key (P-8).
@Suite(.timeLimit(.minutes(1))) @MainActor struct TouchIDUnlockTests {
    @Test func offeredOnlyWithAnItemAndASignedApp() {
        #expect(TouchIDFixture().touchID.isOffered)
        #expect(!TouchIDFixture(saved: nil).touchID.isOffered)
        #expect(TouchIDFixture(saved: nil).touchID.canRemember)
        let adHoc = TouchIDFixture(availability: .needsSignedApp)
        #expect(!adHoc.touchID.isOffered)
        #expect(!adHoc.touchID.canRemember)
        #expect(adHoc.touchID.needsSignedApp)
        let broken = TouchIDFixture(availability: .unavailable(-50))
        #expect(!broken.touchID.isOffered)
        #expect(!broken.touchID.needsSignedApp)
    }

    @Test func noHomeOffersNothing() {
        let f = TouchIDFixture()
        let touchID = TouchIDUnlock(keychain: f.keychain, home: "", client: f.base.client,
                                    limit: f.base.limit, log: f.base.log, isLocked: { true })
        touchID.refresh()
        #expect(!touchID.isOffered)
        #expect(!touchID.canRemember)
    }

    @Test func nothingIsReadBeforeRefresh() {
        let f = TouchIDFixture()
        let touchID = TouchIDUnlock(keychain: f.keychain, home: TouchIDFixture.home,
                                    client: f.base.client, limit: f.base.limit, log: f.base.log,
                                    isLocked: { true })
        #expect(!touchID.isOffered)
        touchID.refresh()
        #expect(touchID.isOffered)
    }

    @Test func oneAutomaticPromptPerInstance() async throws {
        let f = TouchIDFixture()
        f.touchID.observe(instance: "A", state: .locked)
        await f.touchID.automaticPrompt?.value
        #expect(f.keychain.reads.count == 1)
        #expect(f.keychain.reads.first?.reason == TouchIDUnlock.unlockReason)
        #expect(await f.transport.count(.secretsUnlock) == 1)
        // The same instance again (a lock, a reconnect): no second prompt.
        f.touchID.observe(instance: "A", state: .locked)
        #expect(f.keychain.reads.count == 1)
        // A new service instance asks once more.
        f.touchID.observe(instance: "B", state: .locked)
        await f.touchID.automaticPrompt?.value
        #expect(f.keychain.reads.count == 2)
    }

    @Test func aCancelledPromptIsNotRepeatedForThatInstance() async {
        let f = TouchIDFixture()
        f.keychain.readFailure = .cancelled
        f.touchID.observe(instance: "A", state: .locked)
        await f.touchID.automaticPrompt?.value
        f.touchID.observe(instance: "A", state: .locked)
        #expect(f.keychain.reads.count == 1)
        #expect(await f.transport.calls.isEmpty)
        #expect(f.keychain.items[TouchIDFixture.home] != nil)
        #expect(f.touchID.message == nil)
    }

    @Test func noPromptWhileUnlockedEvenAfterALaterLock() {
        let f = TouchIDFixture()
        f.touchID.observe(instance: "A", state: .unlocked)
        f.touchID.observe(instance: "A", state: .locked)
        #expect(f.keychain.reads.isEmpty)
        #expect(f.touchID.automaticPrompt == nil)
    }

    @Test func noPromptWithoutAnItemOrAState() {
        let f = TouchIDFixture(saved: nil)
        f.touchID.observe(instance: "A", state: .locked)
        f.touchID.observe(instance: nil, state: .locked)
        f.touchID.observe(instance: "B", state: nil)
        f.touchID.observe(instance: "C", state: .missing)
        #expect(f.keychain.reads.isEmpty)
    }

    @Test func aReadThatReturnsAfterTheStoreUnlockedSendsNothing() async throws {
        let f = TouchIDFixture()
        f.keychain.holdRead = true
        f.touchID.observe(instance: "A", state: .locked)
        try await storeSoon("the read waits") { f.keychain.readWaiting == 1 }
        // The CLI unlocked meanwhile.
        f.lockState.value = .unlocked
        f.keychain.releaseRead()
        await f.touchID.automaticPrompt?.value
        #expect(await f.transport.calls.isEmpty)
        #expect(f.touchID.message == nil)
    }

    @Test func aWrongKeyFromTheAutomaticPromptRemovesTheItemAndSaysSo() async {
        let f = TouchIDFixture(saved: "an old password")
        f.touchID.observe(instance: "A", state: .locked)
        await f.touchID.automaticPrompt?.value
        #expect(f.keychain.deletes == [TouchIDFixture.home])
        #expect(!f.touchID.hasItem)
        #expect(f.touchID.message == .savedPasswordRemoved)
        #expect(HostlerAppError.savedPasswordRemoved.errorDescription
            == "The saved password no longer opens the database; it was removed. Type the master password.")
    }

    @Test func anUnreadableKeyFileOrACorruptFileKeepsTheItem() async {
        for reason in ["key_file_unreadable", "unsupported_format", "corrupt"] {
            let f = TouchIDFixture()
            await f.transport.queue(.service(HostlerError(
                code: .unlockFailed, message: "the key file cannot be read",
                details: .object(["reason": .string(reason)]), recovery: nil)), for: .secretsUnlock)
            guard case .failed = await f.touchID.unlock() else {
                Issue.record("\(reason) did not fail")
                continue
            }
            #expect(f.keychain.deletes.isEmpty, "\(reason)")
            #expect(f.touchID.hasItem, "\(reason)")
        }
    }

    @Test func forgetAndAReplacedDatabaseRemoveTheItem() {
        let f = TouchIDFixture()
        f.touchID.forget()
        #expect(f.keychain.deletes == [TouchIDFixture.home])
        #expect(!f.touchID.isOffered)
        let g = TouchIDFixture()
        g.touchID.databaseReplaced()
        #expect(g.keychain.items.isEmpty)
        // With no item there is nothing to delete.
        let h = TouchIDFixture(saved: nil)
        h.touchID.databaseReplaced()
        #expect(h.keychain.deletes.isEmpty)
    }

    @Test func rememberSavesForThisHomeOnly() {
        let f = TouchIDFixture(saved: nil)
        #expect(f.touchID.remember(SecretText("correct horse")))
        #expect(f.keychain.saves == [TouchIDFixture.home])
        #expect(f.touchID.isOffered)
        let adHoc = TouchIDFixture(saved: nil, availability: .needsSignedApp)
        #expect(!adHoc.touchID.remember(SecretText("correct horse")))
        #expect(adHoc.keychain.saves.isEmpty)
    }

    @Test func theLimitsWaitSendsNothing() async {
        let f = TouchIDFixture()
        await f.transport.set { $0.limitedMs = 5_000 }
        guard case .limited = await f.touchID.unlock() else { Issue.record("not limited"); return }
        #expect(f.keychain.items[TouchIDFixture.home] != nil)
        guard case .limited = await f.touchID.unlock() else { Issue.record("not limited"); return }
        #expect(f.keychain.reads.count == 1)
        #expect(await f.transport.count(.secretsUnlock) == 1)
    }

    @Test func nothingReadReachesTheLog() async {
        let f = TouchIDFixture(saved: "saved-marker-4410")
        _ = await f.touchID.unlock()
        #expect(!f.base.log.lines.isEmpty)
        for line in f.base.log.lines { #expect(!line.contains("marker-4410")) }
    }

    // MARK: - A service restart through a real store (review T4-R1-1)

    /// The app is live on instance A, unlocked, with a saved password. The service restarts as
    /// B, locked. While the resync reads, the store names B but still holds A's `.unlocked`:
    /// nothing may be decided then. After the cutover (B, `.locked`) exactly one prompt runs.
    @Test func aRestartPromptsOnceAfterTheResyncNotBefore() async throws {
        let service = FakeServiceTransport()
        await service.set { $0.instance = "A"; $0.lock = .unlocked }
        let store = HostlerStore(client: HostlerClient(transport: service),
                                 notifier: FakeNotifier(), gitHead: FakeGitHead(branches: [:]),
                                 sleep: { _ in })
        let f = TouchIDFixture()
        let touchID = TouchIDUnlock(
            keychain: f.keychain, home: TouchIDFixture.home, client: f.base.client,
            limit: f.base.limit, log: f.base.log,
            isLocked: { store.isLive && store.model.secrets?.state == .locked })
        touchID.refresh()

        store.connected(instance: "A", connection: 1)
        touchID.follow(store)  // reading: nothing yet
        try await storeSoon("live on A") { store.isLive }
        touchID.follow(store)
        #expect(f.keychain.reads.isEmpty)

        store.dropped(connection: 1)
        touchID.follow(store)
        await service.set { $0.instance = "B"; $0.lock = .locked }
        await service.holdReads()
        store.connected(instance: "B", connection: 2)
        #expect(store.model.instance == "B")
        #expect(store.model.secrets?.state == .unlocked)  // A's, stale
        touchID.follow(store)
        #expect(touchID.automaticPrompt == nil)

        await service.release()
        try await storeSoon("live on B") { store.isLive && store.model.secrets?.state == .locked }
        touchID.follow(store)
        touchID.follow(store)
        await touchID.automaticPrompt?.value
        #expect(f.keychain.reads.count == 1)
        #expect(await f.transport.count(.secretsUnlock) == 1)
    }

    // MARK: - "Turn On…" while unlocked (the owner, after Forget)

    /// A fixture whose store says unlocked, as it is when "Turn On…" is offered.
    func unlocked(saved: String? = nil,
                  availability: KeychainAvailability = .available) -> TouchIDFixture {
        let f = TouchIDFixture(saved: saved, availability: availability)
        f.lockState.value = .unlocked
        return f
    }

    @Test func turnOnWithAWrongPasswordSavesNothing() async {
        let f = unlocked()
        f.touchID.turnOnPassword.text = "not it 3307"
        #expect(await f.touchID.turnOn() == false)
        #expect(f.keychain.saves.isEmpty)
        #expect(!f.touchID.isOffered)
        #expect(f.touchID.turnOnPassword.isEmpty)
        #expect(f.touchID.turnOnError == .service(message: "Wrong master password or key file.",
                                                  recovery: "Check the password and the key file, then try again."))
        #expect(await f.transport.methods == [.secretsProve])
        for line in f.base.log.lines { #expect(!line.contains("3307")) }
    }

    @Test func turnOnProvesThenSaves() async throws {
        let f = unlocked()
        f.touchID.turnOnPassword.text = "correct horse"
        #expect(await f.touchID.turnOn())
        #expect(await f.transport.methods == [.secretsProve])
        #expect(f.keychain.saves == [TouchIDFixture.home])
        #expect(f.keychain.items[TouchIDFixture.home] == SecretText("correct horse"))
        #expect(f.touchID.isOffered)
        #expect(f.touchID.turnOnPassword.isEmpty)
        #expect(f.touchID.turnOnError == nil)
    }

    @Test func turnOnClearsTheFieldOnEveryExit() async {
        // Empty: nothing is sent.
        let f = unlocked()
        #expect(await f.touchID.turnOn() == false)
        #expect(f.touchID.turnOnError == .emptyValue(field: "The master password"))
        #expect(await f.transport.calls.isEmpty)
        // Cancel.
        f.touchID.turnOnPassword.text = "typed"
        f.touchID.cancelTurnOn()
        #expect(f.touchID.turnOnPassword.isEmpty)
        #expect(f.touchID.turnOnError == nil)
        // No signed app: nothing is sent.
        let adHoc = unlocked(availability: .needsSignedApp)
        adHoc.touchID.turnOnPassword.text = "correct horse"
        #expect(await adHoc.touchID.turnOn() == false)
        #expect(adHoc.touchID.turnOnPassword.isEmpty)
        #expect(await adHoc.transport.calls.isEmpty)
    }

    /// Review T4-R4-3: the lockout shows as the limit's countdown (the sheet's `ProofWaitLine`);
    /// while it runs nothing is sent and what is typed stays for after it.
    @Test func theLockoutShowsAsTheCountdownAndKeepsTheField() async {
        let f = unlocked()
        await f.transport.set { $0.limitedMs = 5_000 }
        f.touchID.turnOnPassword.text = "correct horse"
        #expect(await f.touchID.turnOn() == false)
        #expect(f.touchID.turnOnPassword.isEmpty)
        #expect(f.touchID.turnOnError == nil)
        #expect(f.touchID.limit.waitText == ProofLimit.waitText(seconds: 5))
        f.touchID.turnOnPassword.text = "correct horse"
        #expect(await f.touchID.turnOn() == false)
        #expect(f.touchID.turnOnPassword.text == "correct horse")
        #expect(await f.transport.count(.secretsProve) == 1)
        #expect(f.keychain.saves.isEmpty)
        f.base.clock.advance(by: 5)
        await f.transport.set { $0.limitedMs = nil }
        #expect(await f.touchID.turnOn())
        #expect(f.keychain.saves == [TouchIDFixture.home])
    }

    // MARK: Review T4-R4-1: a proof that returns after a cancel, a lock or a replace saves nothing

    @MainActor struct HeldProof {
        let transfer = TransferFixture()
        let keychain = FakeKeychain()
        let lockState = TouchIDFixture.Box(LockState.unlocked)
        let touchID: TouchIDUnlock

        init() {
            let lockState = lockState
            touchID = TouchIDUnlock(keychain: keychain, home: TouchIDFixture.home,
                                    client: transfer.client, limit: transfer.limit,
                                    log: transfer.log, isLocked: { lockState.value == .locked })
            touchID.refresh()
        }

        /// Types the right password, starts Turn On, and waits until the proof is held.
        func start() async throws -> Task<Bool, Never> {
            await transfer.transport.set { $0.holdProve = true }
            touchID.turnOnPassword.text = "correct horse"
            let touchID = touchID
            let running = Task { await touchID.turnOn() }
            try await storeSoon("the proof is held") { await transfer.transport.proveWaiting == 1 }
            return running
        }
    }

    @Test func aCancelDuringTheProofSavesNothing() async throws {
        let h = HeldProof()
        let running = try await h.start()
        h.touchID.cancelTurnOn()
        await h.transfer.transport.releaseProve()
        #expect(await running.value == false)
        #expect(h.keychain.saves.isEmpty)
        #expect(!h.touchID.isOffered)
        #expect(h.touchID.turnOnError == nil)
        #expect(h.touchID.turnOnPassword.isEmpty)
    }

    @Test func aLockDuringTheProofSavesNothing() async throws {
        let h = HeldProof()
        let running = try await h.start()
        h.lockState.value = .locked
        await h.transfer.transport.releaseProve()
        #expect(await running.value == false)
        #expect(h.keychain.saves.isEmpty)
    }

    @Test func aReplaceDuringTheProofSavesNothing() async throws {
        let h = HeldProof()
        let running = try await h.start()
        h.touchID.databaseReplaced()
        await h.transfer.transport.releaseProve()
        #expect(await running.value == false)
        #expect(h.keychain.saves.isEmpty)
    }

    @Test func aCancelledFailedProofLeavesNoStaleError() async throws {
        let h = HeldProof()
        await h.transfer.values.set { $0.masterPassword = "another" }
        let running = try await h.start()
        h.touchID.cancelTurnOn()
        await h.transfer.transport.releaseProve()
        #expect(await running.value == false)
        #expect(h.touchID.turnOnError == nil)
    }
}
