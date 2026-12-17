import Foundation
import Observation

/// "Replace the Database…" (plan R2.2b): a new, empty secrets database for a person who forgot
/// the master password. The service keeps the current file as `hostler.kdbx.replaced-<time>`;
/// nothing is deleted. Sent as `secrets.recreate` with `confirm: "recreate"` only after the
/// "I understand" checkbox and two matching passwords; on success the saved Touch ID password
/// of this home goes (R2.6 (2)).
@MainActor
@Observable
public final class RecreateController {
    public let password = SecretEntry()
    public let confirmation = SecretEntry()
    /// "I understand that no value moves to the new database".
    public var understood = false
    /// The new database's key file; `nil` makes it without one (the old setting is forgotten).
    public private(set) var keyFile: String?
    public private(set) var isWorking = false
    public private(set) var error: HostlerAppError?
    /// After a success: the path of the file the old database is kept as.
    public private(set) var keptAs: String?

    @ObservationIgnored private let client: HostlerClient
    @ObservationIgnored private let openPanel: any OpenPanelPresenting
    @ObservationIgnored private let touchID: TouchIDUnlock?
    @ObservationIgnored private let log: any ValuesLogging

    public init(client: HostlerClient, openPanel: any OpenPanelPresenting,
                touchID: TouchIDUnlock?, log: any ValuesLogging) {
        self.client = client
        self.openPanel = openPanel
        self.touchID = touchID
        self.log = log
    }

    /// The word the service wants in `confirm`.
    public static let confirmWord = "recreate"

    /// Replace is enabled only with the checkbox and both fields set.
    public var canReplace: Bool {
        understood && !password.isEmpty && !confirmation.isEmpty && !isWorking
    }

    public func chooseKeyFile() async {
        let prompt = String(localized: "Choose the new database's key file", table: "Secrets")
        if let url = await openPanel.chooseFile(message: prompt) { keyFile = url.path }
    }

    public func clearKeyFile() {
        keyFile = nil
    }

    /// Sends `secrets.recreate`. `replacedBefore` is `secrets.status`'s list before the call, so the
    /// file this replace kept can be told apart. `true` on success.
    public func replace(replacedBefore: [String]) async -> Bool {
        guard !isWorking else { return false }
        error = nil
        guard understood else {
            clearFields()
            error = .replaceNotConfirmed
            return false
        }
        guard let typed = password.take() else {
            confirmation.clear()
            error = .emptyValue(field: String(localized: "The new master password", table: "Secrets"))
            return false
        }
        guard let again = confirmation.take(), again == typed else {
            clearFields()
            error = .passwordsDiffer
            return false
        }
        isWorking = true
        defer { isWorking = false }
        log.event("recreate: replacing the database")
        do throws(HostlerCallError) {
            let outcome = try await client.secretsRecreate(
                RecreateRequest(password: typed, keyFile: keyFile, confirm: Self.confirmWord))
            log.event("recreate: done")
            touchID?.databaseReplaced()
            let replaced = outcome.status.replacedFiles
            keptAs = replaced.first { !replacedBefore.contains($0) } ?? replaced.last
            understood = false
            keyFile = nil
            return true
        } catch {
            log.failure("recreate: failed", code: PersonGate.code(error))
            self.error = HostlerAppError(call: error)
            return false
        }
    }

    /// The sheet closed: nothing typed stays.
    public func reset() {
        clearFields()
        understood = false
        keyFile = nil
        error = nil
        keptAs = nil
    }

    /// The sheet's text: the file name the old database is kept under (its time is the
    /// service's) and its folder.
    public static func keptName(database: String) -> (name: String, folder: String) {
        let path = database as NSString
        return ("\(path.lastPathComponent).replaced-<time>", path.deletingLastPathComponent)
    }

    private func clearFields() {
        password.clear()
        confirmation.clear()
    }
}
