import Foundation
import Observation

/// One project of the archive in the import tree: which project of this Mac it goes into,
/// which of its secrets and accounts are checked, and which of those overwrite an existing one.
public struct ImportProjectChoice: Identifiable, Equatable, Sendable {
    /// The archive project's name (`ImportProject.from`).
    public var from: String
    public var secrets: [String]
    public var accounts: [String]
    /// The approved project of this Mac it goes into; `nil` leaves it out.
    public var target: String?
    /// An approved project of this Mac has the archive project's name.
    public var hasNamesake: Bool
    public var checkedSecrets: Set<String> = []
    public var checkedAccounts: Set<String> = []
    /// Existing names set to Overwrite; the default is Skip.
    public var overwriteSecrets: Set<String> = []
    public var overwriteAccounts: Set<String> = []

    public var id: String { from }
    public var secretsState: TriState { .of(checked: checkedSecrets.count, total: secrets.count) }
    public var accountsState: TriState { .of(checked: checkedAccounts.count, total: accounts.count) }
    public var state: TriState {
        .of(checked: checkedSecrets.count + checkedAccounts.count,
            total: secrets.count + accounts.count)
    }
    public var checkedCount: Int { checkedSecrets.count + checkedAccounts.count }
}

/// What a target project already holds: the names an import would replace.
public struct ExistingNames: Equatable, Sendable {
    public var secrets: Set<String>
    public var accounts: Set<String>

    public init(secrets: Set<String> = [], accounts: Set<String> = []) {
        self.secrets = secrets
        self.accounts = accounts
    }
}

/// "Import…" (plan R2.5a): with a database, the person gate first; then the archive (an open
/// panel), its password (and key file) → Open (`secrets.import_preview`) → the tree: each
/// archive project with "Into project" (default the approved project of the same name), its
/// secrets and accounts with tri-state checkboxes, and Skip / Overwrite for a name that exists.
/// With no database, the new master password twice (R2.4). Import sends
/// `secrets.import_archive`; the summary follows, and the caller re-reads the lists (P-11).
@MainActor
@Observable
public final class ImportController {
    public enum Step: Equatable, Sendable {
        /// The gate.
        case starting
        /// "Choose the Archive…": the open panel runs only from the person's click. Started
        /// from the sheet's own `.task`, while the sheet was still being presented, `runModal`
        /// returned at once without a panel and the sheet closed itself (device run, step 15).
        case choosing
        /// The archive's password.
        case password
        /// The tree.
        case tree
        /// The summary.
        case done
    }

    public private(set) var step: Step = .starting
    public private(set) var archive: URL?
    public let archivePassword = SecretEntry()
    /// The archive's own key file, for an archive made with "beside the archive".
    public private(set) var archiveKeyFile: String?
    public private(set) var preview: ImportPreview?
    public private(set) var choices: [ImportProjectChoice] = []
    /// What each target already holds, by project id (read once a target is chosen).
    public private(set) var existing: [String: ExistingNames] = [:]
    /// The database is missing: the import creates it with `newPassword`.
    public private(set) var createsDatabase = false
    public let newPassword = SecretEntry()
    public let newConfirmation = SecretEntry()
    public private(set) var newKeyFile: String?
    public private(set) var isWorking = false
    public private(set) var error: HostlerAppError?
    public private(set) var outcome: ImportArchiveOutcome?
    /// "Move the archive to the Trash", offered with the summary.
    public var moveToTrash = false

    @ObservationIgnored private let client: HostlerClient
    @ObservationIgnored private let gate: PersonGate
    @ObservationIgnored private let openPanel: any OpenPanelPresenting
    @ObservationIgnored private let log: any ValuesLogging
    /// Re-reads the secrets and the accounts after a success (P-11).
    @ObservationIgnored public var onImported: @MainActor () -> Void
    /// The approved projects of this Mac, as the sheet opened.
    @ObservationIgnored public private(set) var targets: [ProjectView] = []
    /// The archive's password between Open and Import; dropped on every end.
    @ObservationIgnored private var openedWith: SecretText?

    public init(client: HostlerClient, gate: PersonGate, openPanel: any OpenPanelPresenting,
                log: any ValuesLogging, onImported: @escaping @MainActor () -> Void = {}) {
        self.client = client
        self.gate = gate
        self.openPanel = openPanel
        self.log = log
        self.onImported = onImported
    }

    // MARK: Starting

    /// The gate (with a database), then the archive is chosen (`chooseArchive()`). `false` when
    /// the gate was cancelled or failed.
    public func begin(_ available: [ProjectView], databaseMissing: Bool) async -> Bool {
        reset()
        targets = available.filter(\.info.approved)
        createsDatabase = databaseMissing
        if !databaseMissing {
            let proved = await gate.perform(String(localized: "Import secrets", table: "Secrets"),
                                            from: .sheet) {
                (_: HostlerClient) async throws(HostlerCallError) -> Bool in true
            }
            switch proved {
            case .done: break
            case .cancelled: return false
            case .failed(let failure):
                error = failure
                return false
            }
        }
        step = .choosing
        return true
    }

    /// The open panel for the archive. A cancel keeps the step (Cancel closes the sheet).
    @discardableResult
    public func chooseArchive() async -> Bool {
        guard step == .choosing else { return false }
        let prompt = String(localized: "Choose the archive to import", table: "Secrets")
        guard let url = await openPanel.chooseArchive(message: prompt) else { return false }
        archive = url
        error = nil
        step = .password
        return true
    }

    public func chooseArchiveKeyFile() async {
        let prompt = String(localized: "Choose the archive's key file", table: "Secrets")
        if let url = await openPanel.chooseFile(message: prompt) { archiveKeyFile = url.path }
    }

    public func clearArchiveKeyFile() {
        archiveKeyFile = nil
    }

    public func chooseNewKeyFile() async {
        let prompt = String(localized: "Choose the new database's key file", table: "Secrets")
        if let url = await openPanel.chooseFile(message: prompt) { newKeyFile = url.path }
    }

    public func clearNewKeyFile() {
        newKeyFile = nil
    }

    /// Open: `secrets.import_preview` with the typed password, then the tree.
    public func open() async -> Bool {
        guard !isWorking, let archive else { return false }
        error = nil
        guard let typed = archivePassword.take() else {
            error = .emptyValue(field: String(localized: "The archive password", table: "Secrets"))
            return false
        }
        isWorking = true
        defer { isWorking = false }
        do throws(HostlerCallError) {
            let preview = try await client.secretsImportPreview(
                ImportPreviewRequest(path: archive.path, password: typed, keyFile: archiveKeyFile))
            log.event("import: the archive opened")
            openedWith = typed
            self.preview = preview
            choices = preview.projects.map { project in
                let namesake = targets.first { $0.info.name == project.name }
                var choice = ImportProjectChoice(
                    from: project.name, secrets: project.secrets,
                    accounts: project.accounts.map(\.name), target: namesake?.info.id,
                    hasNamesake: namesake != nil)
                if namesake != nil {
                    choice.checkedSecrets = Set(choice.secrets)
                    choice.checkedAccounts = Set(choice.accounts)
                }
                return choice
            }
            step = .tree
            for target in Set(choices.compactMap(\.target)).sorted() {
                await readExisting(target)
            }
            return true
        } catch {
            log.failure("import: the archive did not open", code: PersonGate.code(error))
            self.error = Self.archiveError(error)
            return false
        }
    }

    /// The line shown with no database when the sender asked for it (R2.4).
    public var mustChangeHint: String? {
        guard createsDatabase, preview?.mustChangePassword == true else { return nil }
        return String(localized: "The sender asks you to choose your own password, different from the archive's.",
                      table: "Secrets")
    }

    // MARK: The tree

    /// "Into project": another target, or none (which unchecks the project).
    public func setTarget(_ target: String?, for from: String) async {
        update(from) { choice in
            choice.target = target
            if target == nil {
                choice.checkedSecrets = []
                choice.checkedAccounts = []
            }
            choice.overwriteSecrets = []
            choice.overwriteAccounts = []
        }
        if let target, existing[target] == nil { await readExisting(target) }
    }

    public func toggleProject(_ from: String) {
        update(from) { choice in
            guard choice.target != nil else { return }
            let on = choice.state != .on
            choice.checkedSecrets = on ? Set(choice.secrets) : []
            choice.checkedAccounts = on ? Set(choice.accounts) : []
        }
    }

    public func toggleSecrets(_ from: String) {
        update(from) { choice in
            guard choice.target != nil else { return }
            choice.checkedSecrets = choice.secretsState == .on ? [] : Set(choice.secrets)
        }
    }

    public func toggleAccounts(_ from: String) {
        update(from) { choice in
            guard choice.target != nil else { return }
            choice.checkedAccounts = choice.accountsState == .on ? [] : Set(choice.accounts)
        }
    }

    public func toggleSecret(_ from: String, _ name: String) {
        update(from) { choice in
            guard choice.target != nil else { return }
            choice.checkedSecrets.formSymmetricDifference([name])
        }
    }

    public func toggleAccount(_ from: String, _ name: String) {
        update(from) { choice in
            guard choice.target != nil else { return }
            choice.checkedAccounts.formSymmetricDifference([name])
        }
    }

    public func setOverwrite(_ overwrite: Bool, secret name: String, of from: String) {
        update(from) { choice in
            if overwrite { choice.overwriteSecrets.insert(name) } else { choice.overwriteSecrets.remove(name) }
        }
    }

    public func setOverwrite(_ overwrite: Bool, account name: String, of from: String) {
        update(from) { choice in
            if overwrite { choice.overwriteAccounts.insert(name) } else { choice.overwriteAccounts.remove(name) }
        }
    }

    public func secretExists(_ name: String, in choice: ImportProjectChoice) -> Bool {
        choice.target.flatMap { existing[$0] }?.secrets.contains(name) == true
    }

    public func accountExists(_ name: String, in choice: ImportProjectChoice) -> Bool {
        choice.target.flatMap { existing[$0] }?.accounts.contains(name) == true
    }

    private func update(_ from: String, _ change: (inout ImportProjectChoice) -> Void) {
        guard let index = choices.firstIndex(where: { $0.from == from }) else { return }
        change(&choices[index])
    }

    /// Reads what `projectId` holds (nothing to read while the database is missing).
    private func readExisting(_ projectId: String) async {
        guard !createsDatabase, let project = targets.first(where: { $0.info.id == projectId })
        else { return }
        var names = ExistingNames()
        do throws(HostlerCallError) {
            let list = try await client.secretList(project: ProjectRef(project), declared: [])
            names.secrets = Set(list.secrets.filter(ExportController.isOwnAndSet).map(\.name))
            names.accounts = Set(try await client.accountList(project: ProjectRef(project))
                .map(\.name))
        } catch {
            log.failure("import: a target could not be read", code: PersonGate.code(error))
        }
        existing[projectId] = names
    }

    public var checkedCount: Int { choices.reduce(0) { $0 + $1.checkedCount } }

    public var canImport: Bool {
        guard checkedCount > 0, !isWorking, openedWith != nil else { return false }
        return !createsDatabase || (!newPassword.isEmpty && !newConfirmation.isEmpty)
    }

    /// The request for the checked items, in the archive's order.
    public func request(password: SecretText, newVault: NewVault?) -> ImportArchiveRequest {
        let projects = choices.compactMap { choice -> ImportProject? in
            guard let target = choice.target, choice.checkedCount > 0 else { return nil }
            return ImportProject(
                from: choice.from, toProjectId: target,
                secrets: choice.secrets.filter(choice.checkedSecrets.contains).map {
                    ImportItem(name: $0, overwrite: choice.overwriteSecrets.contains($0))
                },
                accounts: choice.accounts.filter(choice.checkedAccounts.contains).map {
                    ImportItem(name: $0, overwrite: choice.overwriteAccounts.contains($0))
                })
        }
        return ImportArchiveRequest(path: archive?.path ?? "", password: password,
                                    keyFile: archiveKeyFile, newVault: newVault,
                                    projects: projects)
    }

    // MARK: Importing

    /// Import: `secrets.import_archive`, behind the gate into a database, or creating one with
    /// the new master password. `true` on success.
    public func importArchive() async -> Bool {
        guard !isWorking, let password = openedWith else { return false }
        error = nil
        guard checkedCount > 0 else {
            clearNewFields()
            error = .nothingSelected
            return false
        }
        var newVault: NewVault?
        if createsDatabase {
            guard let typed = newPassword.take() else {
                newConfirmation.clear()
                error = .emptyValue(field: String(localized: "The new master password",
                                                  table: "Secrets"))
                return false
            }
            guard let again = newConfirmation.take(), again == typed else {
                clearNewFields()
                error = .passwordsDiffer
                return false
            }
            newVault = NewVault(password: typed, keyFile: newKeyFile)
        }
        let request = request(password: password, newVault: newVault)
        isWorking = true
        defer { isWorking = false }
        log.event("import: importing")
        let result: GateResult<ImportArchiveOutcome>
        if createsDatabase {
            do throws(HostlerCallError) {
                result = .done(try await client.secretsImportArchive(request))
            } catch {
                result = .failed(Self.archiveError(error))
            }
        } else {
            // The gate turns a failure into the app's words; an archive's `unlock_failed` must
            // keep the service's own (it is the archive's password, not the master password).
            let answer = await gate.perform(String(localized: "Import secrets", table: "Secrets"),
                                            from: .sheet) {
                (client: HostlerClient) async throws(HostlerCallError) -> ArchiveAnswer in
                do throws(HostlerCallError) {
                    return .imported(try await client.secretsImportArchive(request))
                } catch {
                    guard case .service(let service) = error, service.code == .unlockFailed
                    else { throw error }
                    return .refused(Self.archiveError(error))
                }
            }
            switch answer {
            case .done(.imported(let outcome)): result = .done(outcome)
            case .done(.refused(let refusal)): result = .failed(refusal)
            case .cancelled: result = .cancelled
            case .failed(let failure): result = .failed(failure)
            }
        }
        switch result {
        case .done(let imported):
            log.event("import: done")
            outcome = imported
            openedWith = nil
            step = .done
            onImported()
            return true
        case .cancelled:
            return false
        case .failed(let failure):
            log.event("import: failed")
            error = failure
            return false
        }
    }

    private enum ArchiveAnswer: Sendable {
        case imported(ImportArchiveOutcome)
        case refused(HostlerAppError)
    }

    /// A failure to open the archive in the service's own words: its `unlock_failed` names the
    /// archive's password or key file, never the master password (review T4-R1-4).
    nonisolated static func archiveError(_ error: HostlerCallError) -> HostlerAppError {
        if case .service(let service) = error, service.code == .unlockFailed {
            return .service(message: service.message, recovery: service.recovery)
        }
        return HostlerAppError(call: error)
    }

    /// The summary line: "Imported %lld, replaced %lld, skipped %lld."
    public static func summaryText(_ outcome: ImportArchiveOutcome) -> String {
        String(localized: "Imported \(outcome.stored.count), replaced \(outcome.overwritten.count), skipped \(outcome.skipped.count).",
               table: "Secrets")
    }

    /// Why an item was skipped, in the summary.
    public static func skipText(_ why: SkipReason) -> String {
        switch why {
        case .exists: String(localized: "exists", table: "Secrets")
        case .invalidName: String(localized: "not a valid name", table: "Secrets")
        case .invalidValue: String(localized: "not a valid value", table: "Secrets")
        case .notInArchive: String(localized: "not in the archive", table: "Secrets")
        }
    }

    /// Done: the archive goes to the Trash when the person asked for it.
    public func finish() async {
        if step == .done, moveToTrash, let archive {
            if await openPanel.moveToTrash(archive) {
                log.event("import: the archive was moved to the Trash")
            } else {
                log.event("import: the archive could not be moved to the Trash")
            }
        }
        reset()
    }

    /// The sheet closed: nothing typed stays, and the archive's password is dropped.
    public func reset() {
        archivePassword.clear()
        clearNewFields()
        openedWith = nil
        step = .starting
        archive = nil
        archiveKeyFile = nil
        preview = nil
        choices = []
        existing = [:]
        newKeyFile = nil
        error = nil
        outcome = nil
        moveToTrash = false
    }

    private func clearNewFields() {
        newPassword.clear()
        newConfirmation.clear()
    }
}
