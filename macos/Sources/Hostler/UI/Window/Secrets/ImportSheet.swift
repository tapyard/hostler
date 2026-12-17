import HostlerKit
import SwiftUI

/// "Import secrets" (plan R2.5a): the gate first when a database exists (inline), the archive
/// from an open panel, its password → Open → the tree with "Into project", tri-state
/// checkboxes and Skip / Overwrite for names that exist; with no database, the new master
/// password. Then the summary and "Move the archive to the Trash".
struct ImportSheet: View {
    let importer: ImportController
    let gate: PersonGate
    let projects: [ProjectView]
    let databaseMissing: Bool

    @Environment(\.dismiss) private var dismiss

    private var approved: [ProjectView] { projects.filter(\.info.approved) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(String(localized: "Import secrets", table: "Secrets"))
                .font(.headline)
            if gate.isAsking, gate.presenter == .sheet {
                PersonGateForm(gate: gate)
            } else {
                switch importer.step {
                case .starting:
                    if importer.error == nil {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel(String(localized: "Starting the import", table: "Secrets"))
                    }
                case .choosing: choosingStep
                case .password: passwordStep
                case .tree: treeStep
                case .done: doneStep
                }
            }
            if importer.step != .done { ValueErrorLines(importer.error) }
            if importer.step == .starting, importer.error != nil {
                HStack {
                    Spacer()
                    Button(String(localized: "Close", table: "Secrets")) { dismiss() }
                }
            }
        }
        .padding(16)
        .frame(width: 560)
        .accessibilityIdentifier("secrets.import.sheet")
        .task {
            let began = await importer.begin(projects, databaseMissing: databaseMissing)
            if !began, importer.error == nil { dismiss() }
        }
    }

    // MARK: The archive

    @ViewBuilder private var choosingStep: some View {
        Text(String(localized: "Choose the zip archive that hostler exported.", table: "Secrets"))
            .font(.callout)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
        HStack {
            Spacer()
            Button(String(localized: "Cancel", table: "Secrets")) { dismiss() }
                .keyboardShortcut(.cancelAction)
            // From the click only: an open panel started while the sheet is being presented
            // never shows (see ImportController.Step.choosing).
            Button(String(localized: "Choose the Archive…", table: "Secrets")) {
                Task { await importer.chooseArchive() }
            }
            .keyboardShortcut(.defaultAction)
            .accessibilityIdentifier("secrets.import.choose")
        }
    }

    // MARK: The archive's password

    @ViewBuilder private var passwordStep: some View {
        if let archive = importer.archive {
            Text(archive.lastPathComponent)
                .font(.system(.callout, design: .monospaced))
                .lineLimit(1)
                .truncationMode(.middle)
        }
        SecretEntryField(title: String(localized: "Archive password", table: "Secrets"),
                         entry: importer.archivePassword, onSubmit: open)
        HStack(spacing: 6) {
            Text(importer.archiveKeyFile.map {
                String(localized: "Key file: \(SecretsView.fileName($0))", table: "Secrets")
            } ?? String(localized: "The key file is in the archive, or none is needed.",
                        table: "Secrets"))
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 4)
            Button(String(localized: "Choose the key file…", table: "Secrets")) {
                Task { await importer.chooseArchiveKeyFile() }
            }
            .controlSize(.small)
            if importer.archiveKeyFile != nil {
                Button(String(localized: "Clear", table: "Secrets")) { importer.clearArchiveKeyFile() }
                    .controlSize(.small)
                    .accessibilityLabel(String(localized: "Clear the archive's key file", table: "Secrets"))
            }
        }
        HStack {
            if importer.isWorking {
                ProgressView().controlSize(.small)
                    .accessibilityLabel(String(localized: "Opening the archive", table: "Secrets"))
            }
            Spacer()
            Button(String(localized: "Cancel", table: "Secrets")) { dismiss() }
                .keyboardShortcut(.cancelAction)
            Button(String(localized: "Open", table: "Secrets"), action: open)
                .keyboardShortcut(.defaultAction)
                .disabled(importer.isWorking || importer.archivePassword.isEmpty)
                .accessibilityLabel(String(localized: "Open the archive", table: "Secrets"))
        }
    }

    private func open() {
        Task { _ = await importer.open() }
    }

    // MARK: The tree

    @ViewBuilder private var treeStep: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                ForEach(importer.choices) { choice in
                    projectRows(choice)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(minHeight: 140, maxHeight: 300)
        if importer.createsDatabase { newDatabase }
        HStack {
            if importer.isWorking {
                ProgressView().controlSize(.small)
                    .accessibilityLabel(String(localized: "Importing", table: "Secrets"))
            }
            Spacer()
            Button(String(localized: "Cancel", table: "Secrets")) { dismiss() }
                .keyboardShortcut(.cancelAction)
            Button(String(localized: "Import", table: "Secrets")) {
                Task { _ = await importer.importArchive() }
            }
            .keyboardShortcut(.defaultAction)
            .disabled(!importer.canImport)
            .accessibilityLabel(String(localized: "Import the checked secrets", table: "Secrets"))
        }
    }

    @ViewBuilder private func projectRows(_ choice: ImportProjectChoice) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                TriStateBox(title: choice.from, state: choice.state, disabled: choice.target == nil) {
                    importer.toggleProject(choice.from)
                }
                .font(.callout.weight(.medium))
                Spacer(minLength: 4)
                Picker(String(localized: "Into project", table: "Secrets"), selection: Binding(
                    get: { choice.target },
                    set: { target in Task { await importer.setTarget(target, for: choice.from) } })
                ) {
                    Text(String(localized: "None", table: "Secrets")).tag(String?.none)
                    ForEach(approved, id: \.info.id) { project in
                        Text(project.info.name).tag(String?.some(project.info.id))
                    }
                }
                .frame(maxWidth: 240)
            }
            if !choice.hasNamesake, choice.target == nil {
                Text(String(localized: "hostler does not know this project yet. Run `hostler project approve` in its checkout, then open the archive again.",
                            table: "Secrets"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.leading, 20)
            }
            if !choice.secrets.isEmpty {
                TriStateBox(title: String(localized: "Secrets", table: "Secrets"),
                            state: choice.secretsState, disabled: choice.target == nil) {
                    importer.toggleSecrets(choice.from)
                }
                .padding(.leading, 20)
                ForEach(choice.secrets, id: \.self) { name in
                    itemRow(name, account: false, in: choice)
                }
            }
            if !choice.accounts.isEmpty {
                TriStateBox(title: String(localized: "Accounts", table: "Secrets"),
                            state: choice.accountsState, disabled: choice.target == nil) {
                    importer.toggleAccounts(choice.from)
                }
                .padding(.leading, 20)
                ForEach(choice.accounts, id: \.self) { name in
                    itemRow(name, account: true, in: choice)
                }
            }
        }
        .accessibilityElement(children: .contain)
    }

    /// One secret or account of the archive: its checkbox, and Skip / Overwrite when the
    /// target already has the name.
    private func itemRow(_ name: String, account: Bool, in choice: ImportProjectChoice) -> some View {
        let from = choice.from
        let checked = account ? choice.checkedAccounts.contains(name)
                              : choice.checkedSecrets.contains(name)
        let exists = account ? importer.accountExists(name, in: choice)
                             : importer.secretExists(name, in: choice)
        let overwrite = account ? choice.overwriteAccounts.contains(name)
                                : choice.overwriteSecrets.contains(name)
        return HStack(spacing: 8) {
            TriStateBox(title: name, state: checked ? .on : .off, disabled: choice.target == nil) {
                if account { importer.toggleAccount(from, name) } else { importer.toggleSecret(from, name) }
            }
            if exists {
                Text(String(localized: "exists", table: "Secrets"))
                    .font(.caption2.weight(.medium))
                    .foregroundStyle(.secondary)
                Picker(String(localized: "When it exists", table: "Secrets"), selection: Binding(
                    get: { overwrite },
                    set: { value in
                        if account {
                            importer.setOverwrite(value, account: name, of: from)
                        } else {
                            importer.setOverwrite(value, secret: name, of: from)
                        }
                    })
                ) {
                    Text(String(localized: "Skip", table: "Secrets")).tag(false)
                    Text(String(localized: "Overwrite", table: "Secrets")).tag(true)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .disabled(!checked)
            }
        }
        .padding(.leading, 40)
    }

    @ViewBuilder private var newDatabase: some View {
        Divider()
        Text(String(localized: "Your new master password", table: "Secrets"))
            .font(.callout.weight(.medium))
        if let hint = importer.mustChangeHint {
            Text(hint)
                .font(.caption)
                .foregroundStyle(.orange)
                .fixedSize(horizontal: false, vertical: true)
        }
        SecretEntryField(title: String(localized: "New master password", table: "Secrets"),
                         entry: importer.newPassword)
        SecretEntryField(title: String(localized: "The same password again", table: "Secrets"),
                         entry: importer.newConfirmation)
        HStack(spacing: 6) {
            Text(importer.newKeyFile.map {
                String(localized: "Key file: \(SecretsView.fileName($0))", table: "Secrets")
            } ?? String(localized: "No key file", table: "Secrets"))
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer(minLength: 4)
            Button(String(localized: "Choose…", table: "Secrets")) {
                Task { await importer.chooseNewKeyFile() }
            }
            .controlSize(.small)
            .accessibilityLabel(String(localized: "Choose a key file for the new database",
                                       table: "Secrets"))
            if importer.newKeyFile != nil {
                Button(String(localized: "Clear", table: "Secrets")) { importer.clearNewKeyFile() }
                    .controlSize(.small)
            }
        }
    }

    // MARK: The summary

    @ViewBuilder private var doneStep: some View {
        @Bindable var importer = importer
        if let outcome = importer.outcome {
            Text(ImportController.summaryText(outcome))
            if !outcome.skipped.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(Array(outcome.skipped.enumerated()), id: \.offset) { _, item in
                        Text(String(localized: "\(item.name): \(ImportController.skipText(item.why))",
                                    table: "Secrets"))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
        Toggle(String(localized: "Move the archive to the Trash", table: "Secrets"),
               isOn: $importer.moveToTrash)
            .toggleStyle(.checkbox)
        HStack {
            Spacer()
            Button(String(localized: "Done", table: "Secrets")) {
                Task {
                    await importer.finish()
                    dismiss()
                }
            }
            .keyboardShortcut(.defaultAction)
        }
    }
}
