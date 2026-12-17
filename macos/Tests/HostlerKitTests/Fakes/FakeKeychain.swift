import Foundation
@testable import HostlerKit

/// The Keychain as the Touch ID features see it (P7d R2.6): an item per home, a scripted
/// availability and read answer, and a read that can be held until the test releases it.
@MainActor
final class FakeKeychain: MasterPasswordStoring {
    var availabilityAnswer: KeychainAvailability = .available
    /// The saved passwords by home.
    var items: [String: SecretText] = [:]
    /// When set, `read` fails with it (a cancel, a missing entitlement).
    var readFailure: KeychainFailure?
    /// While true, `read` waits until `releaseRead()`.
    var holdRead = false
    private var readWaiters: [CheckedContinuation<Void, Never>] = []
    private(set) var reads: [(home: String, reason: String)] = []
    private(set) var saves: [String] = []
    private(set) var deletes: [String] = []

    func availability() -> KeychainAvailability { availabilityAnswer }

    func hasItem(home: String) -> Bool { items[home] != nil }

    func save(_ password: SecretText, home: String) throws(KeychainFailure) {
        saves.append(home)
        items[home] = password
    }

    func read(home: String, reason: String) async throws(KeychainFailure) -> SecretText {
        reads.append((home, reason))
        if holdRead { await withCheckedContinuation { readWaiters.append($0) } }
        if let readFailure { throw readFailure }
        guard let item = items[home] else { throw .notFound }
        return item
    }

    func delete(home: String) {
        deletes.append(home)
        items[home] = nil
    }

    var readWaiting: Int { readWaiters.count }

    func releaseRead() {
        holdRead = false
        let waiting = readWaiters
        readWaiters = []
        waiting.forEach { $0.resume() }
    }
}

/// The values features wired with Touch ID: a gate fixture's service, clock and limit, a fake
/// Keychain, the app's `TouchIDUnlock`, a gate and an unlock form that use it.
@MainActor
struct TouchIDFixture {
    static let home = "/tmp/hostler-touch-id-tests"

    let base = GateFixture()
    let keychain = FakeKeychain()
    /// What the store says; `TouchIDUnlock` checks it after the read (P-18).
    let lockState = Box(LockState.locked)
    let touchID: TouchIDUnlock
    let gate: PersonGate
    let unlock: UnlockController

    final class Box<Value> {
        var value: Value
        init(_ value: Value) { self.value = value }
    }

    init(saved: String? = "correct horse",
         availability: KeychainAvailability = .available) {
        keychain.availabilityAnswer = availability
        if let saved { keychain.items[Self.home] = SecretText(saved) }
        let lockState = lockState
        touchID = TouchIDUnlock(keychain: keychain, home: Self.home, client: base.client,
                                limit: base.limit, log: base.log,
                                isLocked: { lockState.value == .locked })
        touchID.refresh()
        let grants = base.grants
        gate = PersonGate(client: base.client, clock: base.clock, limit: base.limit,
                          grant: { grants.grant }, log: base.log, touchID: touchID)
        unlock = UnlockController(client: base.client, limit: base.limit,
                                  openPanel: NoPanel(), log: base.log, touchID: touchID)
    }

    var transport: FakeValuesTransport { base.transport }
}

/// An open panel that is never answered with a file.
@MainActor
final class NoPanel: OpenPanelPresenting {
    func chooseFile(message: String) async -> URL? { nil }
    func chooseArchive(message: String) async -> URL? { nil }
    func chooseSaveLocation(message: String, defaultName: String) async -> URL? { nil }
    func moveToTrash(_ url: URL) async -> Bool { false }
}

/// An open panel with scripted answers that records what it was asked.
@MainActor
final class ScriptedPanel: OpenPanelPresenting {
    var file: URL?
    var archive: URL?
    var saveLocation: URL?
    private(set) var trashed: [URL] = []
    private(set) var savesAsked: [String] = []

    func chooseFile(message: String) async -> URL? { file }
    private(set) var archivesAsked = 0
    func chooseArchive(message: String) async -> URL? {
        archivesAsked += 1
        return archive
    }
    func chooseSaveLocation(message: String, defaultName: String) async -> URL? {
        savesAsked.append(defaultName)
        return saveLocation
    }
    func moveToTrash(_ url: URL) async -> Bool {
        trashed.append(url)
        return true
    }
}
