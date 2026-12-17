import HostlerKit
import SwiftUI

/// "Export secrets" (plan R2.3a): the person gate first (inline: a second sheet would not
/// show), then the tree of the approved projects with tri-state checkboxes, the archive's
/// password twice, the key-file options and "The recipient must set a new password".
struct ExportSheet: View {
    let export: ExportController
    let gate: PersonGate
    let projects: [ProjectView]
    let databaseHasKeyFile: Bool

    @Environment(\.dismiss) private var dismiss
    @State private var began = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(String(localized: "Export secrets", table: "Secrets"))
                .font(.headline)
            if gate.isAsking, gate.presenter == .sheet {
                PersonGateForm(gate: gate)
            } else if let result = export.result {
                done(result)
            } else if export.isLoading {
                // `began` turns true only after the lists are read.
                ProgressView().controlSize(.small)
                    .accessibilityLabel(String(localized: "Reading the secrets", table: "Secrets"))
            } else if began {
                tree
                options
            }
            if !began || export.result == nil {
                ValueErrorLines(export.error)
            }
            if !began, export.error != nil {
                HStack {
                    Spacer()
                    Button(String(localized: "Close", table: "Secrets")) { dismiss() }
                }
            }
        }
        .padding(16)
        .frame(width: 520)
        .accessibilityIdentifier("secrets.export.sheet")
        .task {
            began = await export.begin(projects, databaseHasKeyFile: databaseHasKeyFile)
            if !began, export.error == nil { dismiss() }
        }
    }

    // MARK: The tree

    private var tree: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                if export.projects.isEmpty {
                    Text(String(localized: "No project is approved for secrets.", table: "Secrets"))
                        .foregroundStyle(.secondary)
                }
                ForEach(export.projects) { choice in
                    projectRows(choice)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(minHeight: 120, maxHeight: 260)
    }

    @ViewBuilder private func projectRows(_ choice: ExportProjectChoice) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            TriStateBox(title: choice.name, state: choice.state,
                        disabled: choice.secrets.isEmpty && choice.accounts.isEmpty) {
                export.toggleProject(choice.id)
            }
            .font(.callout.weight(.medium))
            if let failure = choice.failure {
                ValueErrorLines(failure).padding(.leading, 20)
            }
            if !choice.secrets.isEmpty {
                TriStateBox(title: String(localized: "Secrets", table: "Secrets"),
                            state: choice.secretsState) { export.toggleSecrets(choice.id) }
                    .padding(.leading, 20)
                ForEach(choice.secrets, id: \.self) { name in
                    TriStateBox(title: name, state: choice.checkedSecrets.contains(name) ? .on : .off) {
                        export.toggleSecret(choice.id, name)
                    }
                    .padding(.leading, 40)
                }
            }
            if !choice.accounts.isEmpty {
                TriStateBox(title: String(localized: "Accounts", table: "Secrets"),
                            state: choice.accountsState) { export.toggleAccounts(choice.id) }
                    .padding(.leading, 20)
                ForEach(choice.accounts, id: \.self) { name in
                    TriStateBox(title: name, state: choice.checkedAccounts.contains(name) ? .on : .off) {
                        export.toggleAccount(choice.id, name)
                    }
                    .padding(.leading, 40)
                }
            }
        }
        .accessibilityElement(children: .contain)
    }

    // MARK: The archive's options

    @ViewBuilder private var options: some View {
        @Bindable var export = export
        Divider()
        SecretEntryField(title: String(localized: "Archive password", table: "Secrets"),
                         entry: export.password)
        SecretEntryField(title: String(localized: "The same password again", table: "Secrets"),
                         entry: export.confirmation)
        Text(String(localized: "The archive is as safe as this password. Send the password another way than the file.",
                    table: "Secrets"))
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
        Toggle(String(localized: "Protect with a key file", table: "Secrets"),
               isOn: $export.protectWithKeyFile)
            .toggleStyle(.checkbox)
        Toggle(String(localized: "Put the key file into the archive", table: "Secrets"),
               isOn: $export.keyFileInArchive)
            .toggleStyle(.checkbox)
            .disabled(!export.protectWithKeyFile)
            .padding(.leading, 20)
        Toggle(String(localized: "The recipient must set a new password", table: "Secrets"),
               isOn: $export.mustChangePassword)
            .toggleStyle(.switch)
            .accessibilityLabel(String(localized: "The recipient must set a new password",
                                       table: "Secrets"))
        HStack {
            if export.isWorking {
                ProgressView().controlSize(.small)
                    .accessibilityLabel(String(localized: "Writing the archive", table: "Secrets"))
            }
            Spacer()
            Button(String(localized: "Cancel", table: "Secrets")) { dismiss() }
                .keyboardShortcut(.cancelAction)
            Button(String(localized: "Export…", table: "Secrets")) {
                Task { _ = await export.export() }
            }
            .keyboardShortcut(.defaultAction)
            .disabled(!export.canExport)
            .accessibilityLabel(String(localized: "Export the checked secrets", table: "Secrets"))
        }
    }

    @ViewBuilder private func done(_ result: ExportOutcome) -> some View {
        Text(ExportController.resultText(result))
            .fixedSize(horizontal: false, vertical: true)
        if let keyFile = result.keyFilePath {
            Text(String(localized: "The key file is beside it: \(SecretsView.fileName(keyFile)).",
                        table: "Secrets"))
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        HStack {
            ShowInFinderButton(path: result.path)
            Spacer()
            Button(String(localized: "Done", table: "Secrets")) { dismiss() }
                .keyboardShortcut(.defaultAction)
        }
    }
}
