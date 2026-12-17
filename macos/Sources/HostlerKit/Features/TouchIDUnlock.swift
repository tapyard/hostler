import Foundation
import Security
import Observation

/// How a Touch ID use ended.
public enum TouchIDResult<Value: Sendable>: Sendable {
    case done(Value)
    /// The person cancelled the system sheet, or nothing was offered: nothing was sent.
    case cancelled
    /// The database was unlocked while the sheet was up (P-18): the value was dropped unsent.
    case skipped
    /// The service's limit on password checks is waiting; its countdown shows.
    case limited
    case failed(HostlerAppError)
}

/// The master password kept in the Keychain for Touch ID (spec §9.6, plan R2.6), shared by the
/// popover's and the window's unlock forms and the person gate.
///
/// - Offered only when `MasterPasswordStoring.availability()` is `.available` and an item exists
///   for this app's hostler home.
/// - Saved after an unlock or create with "Save the password in the Keychain and unlock with
///   Touch ID" on (`remember(_:)`), or while unlocked with "Turn On…" (`turnOn()`).
/// - Asked once by itself per service instance seen with the database locked (`observe`);
///   after the read the store is checked again, so an unlock made meanwhile is not repeated.
/// - Deleted on a wrong key (`unlock_failed` with no `details.reason`), a replaced database and
///   Forget; never on a cancel or an unreadable key file (P-8).
@MainActor
@Observable
public final class TouchIDUnlock {
    public private(set) var availability: KeychainAvailability = .unavailable(0)
    public private(set) var hasItem = false
    /// The system sheet is up, or the read value is on its way to the service.
    public private(set) var isWorking = false
    /// The last failure of an automatic prompt, shown by the unlock forms; `nil` otherwise.
    public private(set) var message: HostlerAppError?
    /// "Turn On…" while unlocked (the owner's request after Forget): the master password typed
    /// into its sheet, the sheet's failure, and whether the proof runs.
    public let turnOnPassword = SecretEntry()
    public private(set) var turnOnError: HostlerAppError?
    public private(set) var isTurningOn = false
    /// Bumped by every cancel and replace: a proof that returns after one saves nothing.
    @ObservationIgnored private var turnOnGeneration: UInt64 = 0
    public let home: String

    @ObservationIgnored private let keychain: any MasterPasswordStoring
    @ObservationIgnored private let client: HostlerClient
    /// The service's limit on password checks, shared with the forms and the gate (the "Turn
    /// On…" sheet shows its countdown).
    public let limit: ProofLimit
    @ObservationIgnored private let log: any ValuesLogging
    @ObservationIgnored private let isLocked: @MainActor () -> Bool
    /// The service instances already decided on: asked once, or seen unlocked or missing.
    @ObservationIgnored private var decided: Set<String> = []
    /// The running automatic prompt, if any (tests wait for it).
    @ObservationIgnored public private(set) var automaticPrompt: Task<Void, Never>?

    /// - Parameter isLocked: whether the store says the database is locked now.
    public init(keychain: any MasterPasswordStoring, home: String, client: HostlerClient,
                limit: ProofLimit, log: any ValuesLogging,
                isLocked: @escaping @MainActor () -> Bool) {
        self.keychain = keychain
        self.home = home
        self.client = client
        self.limit = limit
        self.log = log
        self.isLocked = isLocked
    }

    /// The reason the system sheet gives for an unlock.
    public static let unlockReason = String(localized: "unlock the hostler secrets database",
                                            table: "Secrets")
    /// The reason the system sheet gives for the person gate.
    public static let proveReason = String(localized: "confirm it is you", table: "Secrets")

    /// The forms may offer "Save the password in the Keychain and unlock with Touch ID", and the
    /// Secrets header "Turn On…".
    public var canRemember: Bool { availability == .available && !home.isEmpty }
    /// The forms offer "Unlock with Touch ID" / "Use Touch ID".
    public var isOffered: Bool { canRemember && hasItem }
    public var needsSignedApp: Bool { availability == .needsSignedApp }

    /// Re-reads the availability and whether an item exists (both non-interactive). Not in
    /// `init`: the app calls it from `start()`, so a test host never touches the Keychain.
    public func refresh() {
        availability = keychain.availability()
        hasItem = canRemember && keychain.hasItem(home: home)
    }

    /// Saves `password` after a successful unlock or create. `true` when it was saved.
    @discardableResult
    public func remember(_ password: SecretText) -> Bool {
        save(password) == nil
    }

    /// "Turn On…" while unlocked: proves the typed master password with the service
    /// (`secrets.prove`, as the person gate does), and only then saves it. A wrong password
    /// shows the service's text and saves nothing; the field is cleared on every outcome.
    /// `true` when Touch ID is on.
    public func turnOn() async -> Bool {
        guard !isTurningOn else { return false }
        turnOnError = nil
        guard canRemember else {
            turnOnPassword.clear()
            return false
        }
        // The countdown shows in the sheet; what is typed stays for after it.
        guard !limit.isWaiting else { return false }
        guard let typed = turnOnPassword.take() else {
            turnOnError = .emptyValue(field: String(localized: "The master password",
                                                    table: "Secrets"))
            return false
        }
        let generation = turnOnGeneration
        isTurningOn = true
        defer {
            isTurningOn = false
            // Typed while the proof ran (the field is disabled then; belt and braces).
            turnOnPassword.clear()
        }
        log.event("touch id: proving before saving")
        do throws(HostlerCallError) {
            _ = try await client.secretsProve(Prove(password: typed))
        } catch {
            log.failure("touch id: the proof failed", code: PersonGate.code(error))
            let limited = limit.record(error)
            if !limited, turnOnGeneration == generation {
                turnOnError = HostlerAppError(call: error)
            }
            return false
        }
        // Cancelled, the window closed, the database replaced or locked while the proof ran:
        // the person no longer asked for this (review T4-R4-1).
        guard turnOnGeneration == generation, !isLocked() else {
            log.event("touch id: turned on meanwhile cancelled; nothing saved")
            return false
        }
        if let failure = save(typed) {
            switch failure {
            case .needsSignedApp: turnOnError = .touchIDNeedsSignedApp
            case .failed(let status): turnOnError = .keychainFailed(status)
            case .cancelled, .notFound: turnOnError = .keychainFailed(errSecParam)
            }
            return false
        }
        return true
    }

    /// The "Turn On…" sheet closed (Cancel, Esc, the window, a lock): nothing typed stays, and a
    /// proof still running saves nothing.
    public func cancelTurnOn() {
        turnOnGeneration &+= 1
        turnOnPassword.clear()
        turnOnError = nil
    }

    /// Saves the password; `nil` on success.
    private func save(_ password: SecretText) -> KeychainFailure? {
        guard canRemember else { return .needsSignedApp }
        do throws(KeychainFailure) {
            try keychain.save(password, home: home)
            hasItem = true
            message = nil
            log.event("touch id: the password was saved")
            return nil
        } catch {
            if error == .needsSignedApp { availability = .needsSignedApp }
            if case .failed(let status) = error {
                Log.ui.error("keychain: saving failed, status \(status, privacy: .public)")
            } else {
                log.event("touch id: saving failed")
            }
            return error
        }
    }

    /// Forget the Saved Password, a replaced database, or a wrong key.
    public func forget() {
        guard !home.isEmpty else { return }
        keychain.delete(home: home)
        hasItem = false
        log.event("touch id: the saved password was removed")
    }

    /// The database was replaced (by this app or noticed in `replaced_files`): the saved
    /// password opens the old one only.
    public func databaseReplaced() {
        turnOnGeneration &+= 1
        guard hasItem else { return }
        forget()
    }

    /// Unlocks with the saved password.
    public func unlock() async -> TouchIDResult<UnlockOutcome> {
        await use(reason: Self.unlockReason, unlocking: true) {
            (client: HostlerClient, password: SecretText) async throws(HostlerCallError) in
            try await client.secretsUnlock(Unlock(password: password, forgetKeyFile: false,
                                                  create: false))
        }
    }

    /// Proves the saved password for the person gate.
    public func prove() async -> TouchIDResult<ProofGrant> {
        await use(reason: Self.proveReason, unlocking: false) {
            (client: HostlerClient, password: SecretText) async throws(HostlerCallError) in
            try await client.secretsProve(Prove(password: password))
        }
    }

    /// The store after a change (`AppModel.followStore`). Only a live store is believed: while a
    /// resync reads after a reconnect, the store already names the new instance but still holds
    /// the old one's lock state, which must not decide the new instance (review T4-R1-1).
    public func follow(_ store: HostlerStore) {
        guard store.isLive else { return }
        observe(instance: store.model.instance, state: store.model.secrets?.state)
    }

    /// The store's view after a change: the first time this app run sees a service instance,
    /// it asks once by itself when the database is locked and an item exists (R2.6 "After
    /// login"). Any other first sight (unlocked, missing) decides that instance too, so a later
    /// lock never prompts by itself.
    public func observe(instance: String?, state: LockState?) {
        guard let instance, let state, !decided.contains(instance) else { return }
        decided.insert(instance)
        guard state == .locked else { return }
        refresh()
        guard isOffered, !isWorking else { return }
        log.event("touch id: asking once for this service instance")
        automaticPrompt = Task { [weak self] in
            guard let self else { return }
            if case .failed(let error) = await self.unlock() { self.message = error }
        }
    }

    /// Clears the automatic prompt's message (a form starts another unlock).
    public func clearMessage() {
        message = nil
    }

    // MARK: - Private

    private func use<Value: Sendable>(
        reason: String, unlocking: Bool,
        _ call: (HostlerClient, SecretText) async throws(HostlerCallError) -> Value
    ) async -> TouchIDResult<Value> {
        guard isOffered, !isWorking else { return .cancelled }
        guard !limit.isWaiting else { return .limited }
        isWorking = true
        defer { isWorking = false }
        message = nil
        let password: SecretText
        do throws(KeychainFailure) {
            password = try await keychain.read(home: home, reason: reason)
        } catch {
            switch error {
            case .cancelled:
                log.event("touch id: cancelled")
                return .cancelled
            case .notFound:
                hasItem = false
                log.event("touch id: no saved password")
                return .failed(.savedPasswordMissing)
            case .needsSignedApp:
                availability = .needsSignedApp
                log.event("touch id: needs the signed app")
                return .failed(.touchIDNeedsSignedApp)
            case .failed(let status):
                log.event("touch id: the keychain failed")
                return .failed(.keychainFailed(status))
            }
        }
        if unlocking, !isLocked() {
            log.event("touch id: unlocked meanwhile; nothing sent")
            return .skipped
        }
        do throws(HostlerCallError) {
            let value = try await call(client, password)
            log.event("touch id: done")
            return .done(value)
        } catch {
            log.failure("touch id: the service refused", code: PersonGate.code(error))
            if limit.record(error) { return .limited }
            if Self.isWrongKey(error) {
                forget()
                return .failed(.savedPasswordRemoved)
            }
            return .failed(HostlerAppError(call: error))
        }
    }

    /// A wrong master password or key file: `unlock_failed` with no `details.reason`. A reason
    /// (`key_file_unreadable`, `unsupported_format`, `corrupt`) keeps the item (P-8).
    static func isWrongKey(_ error: HostlerCallError) -> Bool {
        guard case .service(let service) = error, service.code == .unlockFailed else { return false }
        switch service.details["reason"] {
        case nil, .null?: return true
        default: return false
        }
    }
}
