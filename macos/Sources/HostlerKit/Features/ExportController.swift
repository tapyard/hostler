import Foundation
import Observation

/// A checkbox over several items: none, some or all of them checked.
public enum TriState: Equatable, Sendable {
    case off
    case mixed
    case on

    public static func of(checked: Int, total: Int) -> TriState {
        if checked == 0 { return .off }
        return checked >= total ? .on : .mixed
    }
}

/// One approved project in the export tree: its own set secrets and its accounts, and which of
/// them are checked. Shared-in and missing secrets are not listed (R2.3a).
public struct ExportProjectChoice: Identifiable, Equatable, Sendable {
    public var projectId: String
    public var name: String
    public var secrets: [String]
    public var accounts: [String]
    public var checkedSecrets: Set<String> = []
    public var checkedAccounts: Set<String> = []
    /// The project's lists could not be read.
    public var failure: HostlerAppError?

    public var id: String { projectId }
    public var secretsState: TriState { .of(checked: checkedSecrets.count, total: secrets.count) }
    public var accountsState: TriState { .of(checked: checkedAccounts.count, total: accounts.count) }
    public var state: TriState {
        .of(checked: checkedSecrets.count + checkedAccounts.count,
            total: secrets.count + accounts.count)
    }
    public var checkedCount: Int { checkedSecrets.count + checkedAccounts.count }
}

/// "Export…" (plan R2.3a): the person gate first, then a tree of the approved projects → their
/// own set secrets and their accounts with tri-state checkboxes, the archive's password twice,
/// the key-file options and "The recipient must set a new password" (on by default). Export
/// asks where to save and sends `secrets.export` behind the gate.
@MainActor
@Observable
public final class ExportController {
    public private(set) var projects: [ExportProjectChoice] = []
    public private(set) var isLoading = false
    public let password = SecretEntry()
    public let confirmation = SecretEntry()
    /// "Protect with a key file": on by default when this database has a key file.
    public var protectWithKeyFile = false
    /// "Put the key file into the archive"; off saves it beside the archive.
    public var keyFileInArchive = true
    /// "The recipient must set a new password" (R2.4).
    public var mustChangePassword = true
    public private(set) var isWorking = false
    public private(set) var error: HostlerAppError?
    public private(set) var result: ExportOutcome?

    @ObservationIgnored private let client: HostlerClient
    @ObservationIgnored private let gate: PersonGate
    @ObservationIgnored private let openPanel: any OpenPanelPresenting
    @ObservationIgnored private let clock: any WallClock
    @ObservationIgnored private let log: any ValuesLogging

    public init(client: HostlerClient, gate: PersonGate, openPanel: any OpenPanelPresenting,
                clock: any WallClock, log: any ValuesLogging) {
        self.client = client
        self.gate = gate
        self.openPanel = openPanel
        self.clock = clock
        self.log = log
    }

    // MARK: Starting

    /// The person gate, then the tree of `available`'s approved projects. `false` when the
    /// gate was cancelled or failed (the sheet closes).
    public func begin(_ available: [ProjectView], databaseHasKeyFile: Bool) async -> Bool {
        error = nil
        result = nil
        protectWithKeyFile = databaseHasKeyFile
        keyFileInArchive = true
        mustChangePassword = true
        let proved = await gate.perform(String(localized: "Export secrets", table: "Secrets"),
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
        await load(available.filter(\.info.approved))
        return true
    }

    /// Reads each project's own set secrets (`secret.list`) and accounts (`account.list`).
    func load(_ approved: [ProjectView]) async {
        isLoading = true
        defer { isLoading = false }
        var loaded: [ExportProjectChoice] = []
        for project in approved {
            var choice = ExportProjectChoice(projectId: project.info.id, name: project.info.name,
                                             secrets: [], accounts: [])
            do throws(HostlerCallError) {
                let list = try await client.secretList(project: ProjectRef(project), declared: [])
                choice.secrets = list.secrets.filter(Self.isOwnAndSet).map(\.name)
                choice.accounts = try await client.accountList(project: ProjectRef(project))
                    .map(\.name)
            } catch {
                choice.failure = HostlerAppError(call: error)
            }
            loaded.append(choice)
        }
        projects = loaded
    }

    static func isOwnAndSet(_ secret: SecretInfo) -> Bool {
        guard secret.state == .set else { return false }
        if case .sharedFrom? = secret.source { return false }
        return true
    }

    // MARK: The tree

    public func toggleProject(_ id: String) {
        update(id) { choice in
            let on = choice.state != .on
            choice.checkedSecrets = on ? Set(choice.secrets) : []
            choice.checkedAccounts = on ? Set(choice.accounts) : []
        }
    }

    public func toggleSecrets(_ id: String) {
        update(id) { $0.checkedSecrets = $0.secretsState == .on ? [] : Set($0.secrets) }
    }

    public func toggleAccounts(_ id: String) {
        update(id) { $0.checkedAccounts = $0.accountsState == .on ? [] : Set($0.accounts) }
    }

    public func toggleSecret(_ id: String, _ name: String) {
        update(id) { $0.checkedSecrets.formSymmetricDifference([name]) }
    }

    public func toggleAccount(_ id: String, _ name: String) {
        update(id) { $0.checkedAccounts.formSymmetricDifference([name]) }
    }

    private func update(_ id: String, _ change: (inout ExportProjectChoice) -> Void) {
        guard let index = projects.firstIndex(where: { $0.projectId == id }) else { return }
        change(&projects[index])
    }

    public var checkedCount: Int { projects.reduce(0) { $0 + $1.checkedCount } }

    /// Export… is disabled with nothing checked or a password field empty.
    public var canExport: Bool {
        checkedCount > 0 && !password.isEmpty && !confirmation.isEmpty && !isWorking
    }

    public var keyFileChoice: ExportKeyFile {
        guard protectWithKeyFile else { return .none }
        return keyFileInArchive ? .archive : .separate
    }

    /// The request `secrets.export` carries for the checked items, in the tree's order.
    public func request(path: String, overwrite: Bool, password: SecretText) -> ExportRequest {
        let chosen = projects.filter { $0.checkedCount > 0 }.map { choice in
            ExportProject(projectId: choice.projectId,
                          secrets: choice.secrets.filter(choice.checkedSecrets.contains),
                          accounts: choice.accounts.filter(choice.checkedAccounts.contains))
        }
        return ExportRequest(path: path, overwrite: overwrite, password: password,
                             keyFile: keyFileChoice, mustChangePassword: mustChangePassword,
                             projects: chosen)
    }

    /// `hostler-secrets-<yyyy-MM-dd>.zip`.
    public func defaultName() -> String {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyy-MM-dd"
        return "hostler-secrets-\(format.string(from: clock.now())).zip"
    }

    // MARK: Exporting

    /// Asks where to save, then sends `secrets.export` behind the gate. `true` on success.
    public func export() async -> Bool {
        guard !isWorking else { return false }
        error = nil
        guard checkedCount > 0 else {
            clearFields()
            error = .nothingSelected
            return false
        }
        guard !password.isEmpty else {
            clearFields()
            error = .emptyValue(field: String(localized: "The archive password", table: "Secrets"))
            return false
        }
        // Checked before the save panel, so a typo does not cost the person the panel.
        guard password.text == confirmation.text else {
            clearFields()
            error = .passwordsDiffer
            return false
        }
        let prompt = String(localized: "Save the archive", table: "Secrets")
        guard let url = await openPanel.chooseSaveLocation(message: prompt,
                                                           defaultName: defaultName())
        else { return false }
        guard let typed = password.take(), let again = confirmation.take(), again == typed else {
            clearFields()
            error = .passwordsDiffer
            return false
        }
        // The save panel asked before replacing an existing archive.
        let request = request(path: url.path,
                              overwrite: FileManager.default.fileExists(atPath: url.path),
                              password: typed)
        isWorking = true
        defer { isWorking = false }
        log.event("export: writing the archive")
        let outcome = await gate.perform(String(localized: "Export secrets", table: "Secrets"),
                                         from: .sheet) {
            (client: HostlerClient) async throws(HostlerCallError) -> ExportOutcome in
            try await client.secretsExport(request)
        }
        switch outcome {
        case .done(let exported):
            log.event("export: done")
            result = exported
            return true
        case .cancelled:
            return false
        case .failed(let failure):
            error = failure
            return false
        }
    }

    /// The result line: "Exported %lld secrets and %lld accounts to %@."
    public static func resultText(_ outcome: ExportOutcome) -> String {
        let name = (outcome.path as NSString).lastPathComponent
        return String(localized: "Exported \(Int(outcome.secrets)) secrets and \(Int(outcome.accounts)) accounts to \(name).",
                      table: "Secrets")
    }

    /// The sheet closed: nothing typed stays.
    public func reset() {
        clearFields()
        error = nil
        result = nil
        projects = []
    }

    private func clearFields() {
        password.clear()
        confirmation.clear()
    }
}
