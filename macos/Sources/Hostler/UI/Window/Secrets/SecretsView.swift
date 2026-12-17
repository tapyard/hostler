import AppKit
import HostlerKit
import SwiftUI

/// One project's secrets (spec §9.3, §9.6): the declared and stored ones with their purpose,
/// set or missing, and where a shared one comes from. Set or edit, reveal, delete, share with
/// another project, unshare; this project's pending requests; and the preserved
/// `hostler.kdbx.prev-*` files, which only the person gate deletes.
///
/// P7d: unlock and create here (R2.1), above the project gate; Replace the Database…,
/// Export… and Import… (R2.2b, R2.3a, R2.5a); the kept `replaced-*` files; Touch ID: on ·
/// Forget (R2.6).
struct SecretsView: View {
    let store: HostlerStore
    let actions: SecretsActions
    let requests: RequestsController
    let reveal: RevealController
    let secrets: WindowSecrets

    @State private var sheet: SecretsSheet?
    @State private var turningOnTouchID = false
    @State private var projectID: String?
    @State private var setTarget: SecretSetTarget?
    @State private var removeTarget: SecretRow?
    @State private var preservedTarget: String?
    @State private var failure: ActionFailure?

    /// The projects snapshot this section reads (fix r1-1): "no project is registered" only
    /// means a loaded, empty answer.
    private var snapshotState: SnapshotState {
        SnapshotState(hasSnapshot: store.model.projects != nil, syncState: store.syncState)
    }

    /// Whether the selected project's `secret.list` answered with a list (the only state its
    /// rows and their count show in).
    private var secretsAreLoaded: Bool {
        guard let project else { return false }
        return store.projectSecrets[project.info.id] != nil
    }

    /// Whether the selected project's `secret.list` has answered at all (a list or a failure):
    /// the marker Task 8's store keeps per project, so a first read is never "no secrets".
    private var secretsAreRead: Bool {
        guard let project else { return false }
        return secretsAreLoaded || store.projectSecretErrors[project.info.id] != nil
    }

    /// `secrets.status` is the source of the preserved files: nothing until it is read.
    private var statusState: SnapshotState {
        SnapshotState(hasSnapshot: store.model.secrets != nil, syncState: store.syncState)
    }

    private var projects: [ProjectView] { store.model.projects?.projects ?? [] }

    private var project: ProjectView? {
        projects.first { $0.info.id == projectID } ?? projects.first
    }

    private var rows: [SecretRow] {
        guard let project else { return [] }
        return secretRows(store.projectSecrets[project.info.id])
    }

    private var loadFailure: HostlerAppError? {
        project.flatMap { store.projectSecretErrors[$0.info.id] }
    }

    private var cards: [RequestCard] {
        guard let project else { return [] }
        return RequestsController.cards(store.model)
            .filter { $0.kind == .secret && $0.projectId == project.info.id }
    }

    private var preserved: [String] { store.model.secrets?.preservedFiles ?? [] }

    private var otherProjects: [ProjectView] {
        guard let project else { return [] }
        return projects.filter { $0.info.id != project.info.id }
    }

    var body: some View {
        Group {
            if snapshotState.isLoaded {
                ScrollView {
                    VStack(alignment: .leading, spacing: 16) {
                        header
                        SecretsLockSection(store: store, secrets: secrets, sheet: $sheet)
                        if let project {
                            if !cards.isEmpty { requestsSection() }
                            secretsSection(project)
                            preservedSection
                        } else {
                            SectionBox {
                                HStack(spacing: 8) {
                                    WindowIcon.warning.image
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                        .accessibilityHidden(true)
                                    Text("No project is registered yet. `hostler init` in a checkout registers one.")
                                        .font(.callout)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        if !replaced.isEmpty { replacedSection }
                    }
                    .padding(16)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            } else {
                ReadingView(state: snapshotState)
            }
        }
        .secretsSheets($sheet, store: store, secrets: secrets)
        // On the stable outer view: the header's Touch ID line changes branch as the sheet
        // succeeds or the database locks (review T4-R4-2).
        .sheet(isPresented: $turningOnTouchID, onDismiss: { secrets.touchID.cancelTurnOn() }) {
            TouchIDTurnOnSheet(touchID: secrets.touchID)
        }
        .onChange(of: lockState) {
            if lockState != .unlocked, turningOnTouchID {
                turningOnTouchID = false
                secrets.touchID.cancelTurnOn()
            }
        }
        .navigationTitle("Secrets")
        .navigationSubtitle(snapshotState.isLoaded ? (project?.info.name ?? "") : "")
        .accessibilityIdentifier("secrets.view")
        .task(id: project?.info.id) { loadSecrets() }
        .sheet(item: $setTarget) { target in
            SetValueSheet(
                title: String(localized: "Set \(target.name)"),
                subtitle: String(localized: "Project \(target.projectName)"),
                fields: nil,
                command: CommandHelp.text(.setSecret, name: target.name),
                perform: { _, entry in
                    await actions.setSecret(target.project, name: target.name, entry: entry)
                })
            .onDisappear {
                if let project = project { store.loadSecrets(of: project) }
            }
        }
        .alert(removeTitle, isPresented: removePresented, presenting: removeTarget) { target in
            Button("Delete", role: .destructive) { remove(target) }
            Button("Cancel", role: .cancel) {}
        } message: { target in
            Text(String(localized:
                "hostler deletes \(target.name) from \(project?.info.name ?? String(localized: "the project")). The KeePass entry's own content stays."))
        }
        .alert(preservedTitle, isPresented: preservedPresented, presenting: preservedTarget) {
            path in
            Button("Delete", role: .destructive) { removePreserved(path) }
            Button("Cancel", role: .cancel) {}
        } message: { path in
            Text(String(localized:
                "hostler deletes \(Self.fileName(path)) after the master password. It is one of its kept previous database files."))
        }
        .actionFailureAlert($failure)
    }

    // MARK: The header

    private var header: some View {
        HStack(spacing: 10) {
            WindowIcon.secrets.image
                .font(.system(size: 26, weight: .regular))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 8) {
                    Text("Secrets")
                        .font(.title2.weight(.semibold))
                    if let lockState { SecretsLockBadge(state: lockState) }
                }
                Text("This project's secrets, declared or stored; values stay hidden until you reveal one.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 8)
            touchIDLine
            if lockState == .unlocked { lockButton }
            databaseMenu
            if projects.count > 1 {
                Picker(String(localized: "Project"), selection: projectBinding) {
                    ForEach(projects, id: \.info.id) { entry in
                        Text(entry.info.name).tag(entry.info.id)
                    }
                }
                .frame(maxWidth: 220)
                .accessibilityLabel("Project")
                .accessibilityIdentifier("secrets.project")
            } else if let project {
                Text(project.info.name)
                    .font(.callout.weight(.medium))
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var projectBinding: Binding<String> {
        Binding(get: { project?.info.id ?? "" }, set: { projectID = $0 })
    }

    /// "Touch ID: on · Forget" while a password is saved for this home (R2.6 (3)); "Touch ID:
    /// off · Turn On…" when it can be saved but is not (the owner, after Forget).
    @ViewBuilder private var touchIDLine: some View {
        if secrets.touchID.isOffered {
            HStack(spacing: 4) {
                Text(String(localized: "Touch ID: on", table: "Secrets"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Button(String(localized: "Forget", table: "Secrets")) { secrets.touchID.forget() }
                    .buttonStyle(.link)
                    .font(.caption)
                    .help(String(localized: "Forget the Saved Password", table: "Secrets"))
                    .accessibilityLabel(String(localized: "Forget the Saved Password", table: "Secrets"))
            }
            .accessibilityElement(children: .contain)
        } else if secrets.touchID.canRemember, lockState == .unlocked {
            HStack(spacing: 4) {
                Text(String(localized: "Touch ID: off", table: "Secrets"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Button(String(localized: "Turn On…", table: "Secrets")) { turningOnTouchID = true }
                    .buttonStyle(.link)
                    .font(.caption)
                    .accessibilityLabel(String(localized: "Turn on Touch ID", table: "Secrets"))
                    .accessibilityIdentifier("secrets.touchid.turnon")
            }
            .accessibilityElement(children: .contain)
        }
    }

    /// Lock, as the popover's (`secrets.lock`); a failure shows in the window's alert.
    private var lockButton: some View {
        Button(String(localized: "Lock", table: "Secrets")) {
            Task {
                if let failure = await Self.lock(secrets.unlock) { self.failure = failure }
            }
        }
        .accessibilityLabel(String(localized: "Lock the secrets database", table: "Secrets"))
        .accessibilityIdentifier("secrets.lock")
    }

    /// The Lock button's action: `secrets.lock` through the window's unlock controller.
    static func lock(_ unlock: UnlockController) async -> ActionFailure? {
        if await unlock.lock() { return nil }
        // Shown in the window's alert, not left for the unlock form to show later (T4-R4-6).
        let error = unlock.error
        unlock.reset()
        return error.map(ActionFailure.app)
    }

    private var lockState: LockState? { store.model.secrets?.state }

    /// Replace the Database… (always), Export… (unlocked), Import… (unlocked or missing).
    private var databaseMenu: some View {
        Menu {
            Button(String(localized: "Export…", table: "Secrets")) { sheet = .export }
                .disabled(lockState != .unlocked)
            Button(String(localized: "Import…", table: "Secrets")) { sheet = .importing }
                .disabled(lockState != .unlocked && lockState != .missing)
            Divider()
            Button(String(localized: "Replace the Database…", table: "Secrets")) { sheet = .recreate }
                .disabled(lockState == nil || lockState == .missing)
        } label: {
            Text(String(localized: "Database", table: "Secrets"))
        }
        .fixedSize()
        .accessibilityLabel(String(localized: "Database actions", table: "Secrets"))
        .accessibilityIdentifier("secrets.database")
    }

    // MARK: The replaced databases

    private var replaced: [String] { store.model.secrets?.replacedFiles ?? [] }

    /// The `hostler.kdbx.replaced-*` files a replace kept (R2.2): nothing deletes them; Show in
    /// Finder points at each.
    private var replacedSection: some View {
        GroupedSection(title: String(localized: "Replaced databases", table: "Secrets"),
                       count: replaced.count, isExpanded: .constant(true)) {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(replaced, id: \.self) { path in
                    HStack(spacing: 8) {
                        Text(path)
                            .font(.system(.callout, design: .monospaced))
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                        Spacer(minLength: 4)
                        ShowInFinderButton(path: path)
                    }
                    .accessibilityElement(children: .contain)
                }
            }
        }
    }

    // MARK: The secrets

    @ViewBuilder private func secretsSection(_ project: ProjectView) -> some View {
        GroupedSection(title: String(localized: "Secrets"),
                       count: secretsAreLoaded ? rows.count : nil,
                       isExpanded: .constant(true)) {
            if !secretsAreRead {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                        .accessibilityLabel("Reading the secrets")
                    Text("Reading the secrets…").secondaryCaption()
                }
                .accessibilityIdentifier("secrets.reading")
            } else if let loadFailure {
                HStack(spacing: 6) {
                    WindowIcon.warning.image
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .accessibilityHidden(true)
                    // While the lock banner above says why, the read's own failure would repeat
                    // it (Task 13 F-5): say what follows instead.
                    Text(store.model.secrets.map { $0.state != .unlocked } == true
                         ? String(localized: "The secrets are listed once the database is unlocked.")
                         : loadFailure.errorDescription ?? String(localized: "Could not be read"))
                        .font(.callout)
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 4)
                    Button("Try Again") { store.loadSecrets(of: project) }
                        .controlSize(.small)
                        .accessibilityLabel("Try reading the secrets again")
                }
            } else if rows.isEmpty {
                EmptyLine(text: String(localized:
                    "No secret is declared or stored for this project."))
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(rows) { row in
                        secretRow(row, project: project)
                        if row.id != rows.last?.id { Divider() }
                    }
                }
            }
        }
    }

    private func secretRow(_ row: SecretRow, project: ProjectView) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(row.name)
                    .font(.callout.weight(.medium))
                    .textSelection(.enabled)
                Text(row.isSet ? String(localized: "set") : String(localized: "missing"))
                    .font(.caption2.weight(.medium))
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(Capsule().fill(row.isSet ? Color.green.opacity(0.16)
                                                         : Color.orange.opacity(0.16)))
                    .foregroundStyle(row.isSet ? AnyShapeStyle(.primary) : AnyShapeStyle(.secondary))
                if !row.declared {
                    Text("stored").secondaryCaption()
                }
                if let purpose = row.purpose {
                    Text(purpose).secondaryCaption()
                }
                if let sharedFrom = row.sharedFrom {
                    Text("shared from \(sharedFrom)").secondaryCaption()
                }
                Spacer(minLength: 4)
                rowMenu(row, project: project)
            }
            HStack(spacing: 6) {
                Button("Set…") {
                    setTarget = SecretSetTarget(project: project, name: row.name)
                }
                .controlSize(.small)
                .help(CommandHelp.text(.setSecret, name: row.name))
                .accessibilityLabel("Set \(row.name)")
                .accessibilityIdentifier("secret.set.\(row.name)")
                // A missing secret has no value to reveal: only Set… (owner, 2026-12-17).
                if row.isSet {
                    RevealView(reveal: reveal,
                               subject: .secret(project: ProjectRef(project), name: row.name))
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(row.name), \(row.stateText)")
    }

    private func rowMenu(_ row: SecretRow, project: ProjectView) -> some View {
        Menu {
            if let sourceId = row.sharedFromProjectId,
               let source = projects.first(where: { $0.info.id == sourceId }) {
                let projectId = project.info.id
                Button("Unshare…") {
                    Task {
                        if let failure = await actions.unshare(from: source, name: row.name,
                                                               toProjectId: projectId) {
                            self.failure = failure
                        } else {
                            store.loadSecrets(of: project)
                        }
                    }
                }
            } else {
                Menu("Share with…") {
                    if otherProjects.isEmpty {
                        Text("No other project is registered.")
                    }
                    ForEach(otherProjects, id: \.info.id) { target in
                        Button(target.info.name) {
                            Task {
                                if let failure = await actions.share(project, name: row.name,
                                                                     toProjectId: target.info.id) {
                                    self.failure = failure
                                }
                            }
                        }
                    }
                }
                Button("Delete…") { removeTarget = row }
            }
        } label: {
            WindowIcon.ellipsis.image
        }
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        .help(CommandHelp.text(.removeSecret, name: row.name))
        .accessibilityLabel("Actions for \(row.name)")
        .accessibilityIdentifier("secret.menu.\(row.name)")
    }

    // MARK: The preserved files

    @ViewBuilder private var preservedSection: some View {
        GroupedSection(title: String(localized: "Preserved files"),
                       count: statusState.isLoaded ? preserved.count : nil,
                       isExpanded: .constant(true)) {
            if !statusState.isLoaded {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                        .accessibilityLabel("Reading the preserved files")
                    Text("Reading the preserved files…").secondaryCaption()
                }
                .accessibilityIdentifier("secrets.preserved.reading")
            } else if preserved.isEmpty {
                EmptyLine(text: String(localized: "No previous database file is kept."))
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(preserved, id: \.self) { path in
                        HStack(spacing: 8) {
                            Text(Self.fileName(path))
                                .font(.system(.callout, design: .monospaced))
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .textSelection(.enabled)
                            Spacer(minLength: 4)
                            Button("Delete…") { preservedTarget = path }
                                .controlSize(.small)
                                .accessibilityLabel("Delete \(Self.fileName(path))")
                                .accessibilityIdentifier("secrets.preserved.delete")
                        }
                        .accessibilityElement(children: .contain)
                        .accessibilityLabel(path)
                    }
                }
            }
        }
    }

    // MARK: Requests

    @ViewBuilder private func requestsSection() -> some View {
        GroupedSection(title: String(localized: "Requests"), count: cards.count,
                       isExpanded: .constant(true)) {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(cards) { card in
                    RequestCardView(card: card, requests: requests, projects: store.model.projects,
                                    presenter: .window)
                }
            }
        }
    }

    // MARK: Actions

    private func loadSecrets() {
        if let project { store.loadSecrets(of: project) }
    }

    private func remove(_ row: SecretRow) {
        guard let project else { return }
        Task {
            if let failure = await actions.removeSecret(project, name: row.name) {
                self.failure = failure
            } else {
                store.loadSecrets(of: project)
            }
        }
    }

    private func removePreserved(_ path: String) {
        let actions = SecretsActions(client: actions.client, gate: actions.gate,
                                     preservedFiles: preserved)
        Task {
            switch await actions.removePreserved(path) {
            case .done:
                // The answer's list is fresh, but the store only takes secrets statuses from
                // `secrets.lock_changed` events, and a delete changes no lock: re-read.
                store.refresh()
            case .cancelled:
                break
            case .failed(let failure):
                self.failure = failure
            }
        }
    }

    private var removeTitle: String {
        guard let removeTarget else { return String(localized: "Delete") }
        return String(localized: "Delete \(removeTarget.name)?")
    }

    private var removePresented: Binding<Bool> {
        Binding(get: { removeTarget != nil }, set: { if !$0 { removeTarget = nil } })
    }

    private var preservedTitle: String {
        guard let preservedTarget else { return String(localized: "Delete") }
        return String(localized: "Delete \(Self.fileName(preservedTarget))?")
    }

    private var preservedPresented: Binding<Bool> {
        Binding(get: { preservedTarget != nil }, set: { if !$0 { preservedTarget = nil } })
    }

    static func fileName(_ path: String) -> String {
        (path as NSString).lastPathComponent
    }
}

/// The secret a `SetValueSheet` sets.
struct SecretSetTarget: Identifiable {
    var project: ProjectView
    var name: String

    var id: String { "\(project.info.id)|\(name)" }
    var projectName: String { project.info.name }
}

// MARK: - P7d: the window's unlock, its sheets, and the tri-state checkbox

/// What the window's Secrets and Accounts sections need of the app for R2.1–R2.6.
@MainActor
struct WindowSecrets {
    let unlock: UnlockController
    let touchID: TouchIDUnlock
    let gate: PersonGate
    let recreate: RecreateController
    let export: ExportController
    let importer: ImportController
    /// Moves after each import; the Accounts section re-reads then (P-11).
    let importCount: Int

    init(_ model: AppModel) {
        unlock = model.windowUnlock
        touchID = model.touchID
        gate = model.gate
        recreate = model.recreate
        export = model.export
        importer = model.importer
        importCount = model.importCount
    }
}

/// The Secrets section's sheets.
enum SecretsSheet: String, Identifiable {
    case recreate
    case export
    case importing

    var id: String { rawValue }
}

/// The unlock or create form while the database is locked or missing, with "Forgot the master
/// password? Replace the database…" (locked) or "Import from an archive…" (missing). Shown
/// above the project gates, so a person with no project still sees it (P-11).
struct SecretsLockSection: View {
    let store: HostlerStore
    let secrets: WindowSecrets
    @Binding var sheet: SecretsSheet?

    var body: some View {
        if let state = store.model.secrets?.state, state != .unlocked {
            VStack(alignment: .leading, spacing: 6) {
                UnlockView(unlock: secrets.unlock, creates: state == .missing, inWindow: true) {
                    // The window stays open under the panel: no popover dance (R2.1).
                    Task { await secrets.unlock.chooseKeyFile() }
                }
                .frame(maxWidth: 460, alignment: .leading)
                // Another section, or unlocked by any route: nothing typed stays (T4-R1-2).
                .onDisappear { secrets.unlock.reset() }
                HStack(spacing: 4) {
                    if state == .missing {
                        Button(String(localized: "Import from an archive…", table: "Secrets")) {
                            sheet = .importing
                        }
                        .accessibilityIdentifier("secrets.import.missing")
                    } else {
                        Text(String(localized: "Forgot the master password?", table: "Secrets"))
                            .foregroundStyle(.secondary)
                        Button(String(localized: "Replace the database…", table: "Secrets")) {
                            sheet = .recreate
                        }
                        .accessibilityIdentifier("secrets.replace.locked")
                    }
                }
                .buttonStyle(.link)
                .font(.caption)
            }
            .accessibilityIdentifier("secrets.unlock")
        }
    }
}

extension View {
    /// The Secrets section's three sheets (Replace, Export, Import), each cleared on close.
    func secretsSheets(_ sheet: Binding<SecretsSheet?>, store: HostlerStore,
                       secrets: WindowSecrets) -> some View {
        self.sheet(item: sheet, onDismiss: {
            secrets.gate.dismissed(.sheet)
            secrets.recreate.reset()
            secrets.export.reset()
            secrets.importer.reset()
        }) { shown in
            let projects = store.model.projects?.projects ?? []
            switch shown {
            case .recreate:
                RecreateSheet(recreate: secrets.recreate,
                              database: store.model.secrets?.database ?? "hostler.kdbx",
                              replacedBefore: store.model.secrets?.replacedFiles ?? [])
            case .export:
                ExportSheet(export: secrets.export, gate: secrets.gate, projects: projects,
                            databaseHasKeyFile: store.model.secrets?.keyFile != nil)
            case .importing:
                ImportSheet(importer: secrets.importer, gate: secrets.gate, projects: projects,
                            databaseMissing: store.model.secrets?.state == .missing)
            }
        }
    }
}

/// Show in Finder for one path.
struct ShowInFinderButton: View {
    let path: String

    var body: some View {
        Button(String(localized: "Show in Finder", table: "Secrets")) {
            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
        }
        .controlSize(.small)
        .accessibilityLabel(String(localized: "Show \(SecretsView.fileName(path)) in Finder",
                                   table: "Secrets"))
    }
}

/// A checkbox over several items: off, mixed or on; a click checks all, or none when all were.
struct TriStateBox: View {
    let title: String
    let state: TriState
    var disabled = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: symbol)
                    .foregroundStyle(state == .off ? AnyShapeStyle(.secondary) : AnyShapeStyle(.tint))
                    .accessibilityHidden(true)
                Text(title)
            }
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .accessibilityLabel(title)
        .accessibilityValue(value)
        .accessibilityAddTraits(.isToggle)
    }

    private var symbol: String {
        switch state {
        case .off: "square"
        case .mixed: "minus.square.fill"
        case .on: "checkmark.square.fill"
        }
    }

    private var value: String {
        switch state {
        case .off: String(localized: "not checked", table: "Secrets")
        case .mixed: String(localized: "partly checked", table: "Secrets")
        case .on: String(localized: "checked", table: "Secrets")
        }
    }
}

/// "Turn On…" (Touch ID while unlocked): the master password, proved with the service before it
/// is saved in the Keychain; the field is cleared on every exit.
struct TouchIDTurnOnSheet: View {
    let touchID: TouchIDUnlock

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(String(localized: "Turn on Touch ID", table: "Secrets"))
                .font(.headline)
            Text(String(localized: "Type the master password. hostler checks it, then saves it in the Keychain; Touch ID unlocks with it after that.",
                        table: "Secrets"))
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            SecretEntryField(title: String(localized: "Master password", table: "Secrets"),
                             entry: touchID.turnOnPassword, onSubmit: turnOn)
                .disabled(touchID.isTurningOn)
            ValueErrorLines(touchID.turnOnError)
            ProofWaitLine(limit: touchID.limit)
            HStack {
                if touchID.isTurningOn {
                    ProgressView().controlSize(.small)
                        .accessibilityLabel(String(localized: "Checking the password", table: "Secrets"))
                }
                Spacer()
                Button(String(localized: "Cancel", table: "Secrets")) {
                    touchID.cancelTurnOn()
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)
                // The limit's end is not observable: re-checked each second.
                TimelineView(.periodic(from: .now, by: 1)) { _ in
                    Button(String(localized: "Turn On", table: "Secrets"), action: turnOn)
                        .keyboardShortcut(.defaultAction)
                        .disabled(touchID.isTurningOn || touchID.turnOnPassword.isEmpty
                                  || touchID.limit.isWaiting)
                        .accessibilityLabel(String(localized: "Turn on Touch ID", table: "Secrets"))
                }
            }
        }
        .padding(16)
        .frame(width: 380)
        .onDisappear { touchID.cancelTurnOn() }
    }

    private func turnOn() {
        Task { if await touchID.turnOn() { dismiss() } }
    }
}

