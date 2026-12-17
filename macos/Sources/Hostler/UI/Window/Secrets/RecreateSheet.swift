import HostlerKit
import SwiftUI

/// "Replace the secrets database" (plan R2.2b): what happens, the confirmation checkbox, the
/// new password twice and an optional key file; Replace stays disabled until all are set.
/// After it, the kept file with Show in Finder.
struct RecreateSheet: View {
    let recreate: RecreateController
    /// `secrets.status.database`: the file that is kept.
    let database: String
    /// `secrets.status.replaced_files` before the replace.
    let replacedBefore: [String]

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        @Bindable var recreate = recreate
        VStack(alignment: .leading, spacing: 10) {
            Text(String(localized: "Replace the secrets database", table: "Secrets"))
                .font(.headline)
            if let kept = recreate.keptAs {
                Text(String(localized: "Replaced. The old database is kept as \(SecretsView.fileName(kept)).",
                            table: "Secrets"))
                    .fixedSize(horizontal: false, vertical: true)
                HStack {
                    ShowInFinderButton(path: kept)
                    Spacer()
                    Button(String(localized: "Done", table: "Secrets")) { dismiss() }
                        .keyboardShortcut(.defaultAction)
                }
            } else {
                form
            }
        }
        .padding(16)
        .frame(width: 440)
        .accessibilityIdentifier("secrets.recreate.sheet")
    }

    @ViewBuilder private var form: some View {
        @Bindable var recreate = recreate
        let kept = RecreateController.keptName(database: database)
        Text(String(localized: "hostler makes a new, empty secrets database. The current one is kept as \(kept.name) in \(kept.folder); nothing is deleted. Projects, approvals and shares stay; every secret and account value must be entered again.",
                    table: "Secrets"))
            .font(.callout)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
        Toggle(String(localized: "I understand that no value moves to the new database",
                      table: "Secrets"), isOn: $recreate.understood)
            .toggleStyle(.checkbox)
        SecretEntryField(title: String(localized: "New master password", table: "Secrets"),
                         entry: recreate.password)
        SecretEntryField(title: String(localized: "The same password again", table: "Secrets"),
                         entry: recreate.confirmation)
        HStack(spacing: 6) {
            Text(recreate.keyFile.map {
                String(localized: "Key file: \(SecretsView.fileName($0))", table: "Secrets")
            } ?? String(localized: "No key file", table: "Secrets"))
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 4)
            Button(String(localized: "Choose…", table: "Secrets")) {
                Task { await recreate.chooseKeyFile() }
            }
            .controlSize(.small)
            .accessibilityLabel(String(localized: "Choose a key file for the new database",
                                       table: "Secrets"))
            if recreate.keyFile != nil {
                Button(String(localized: "Clear", table: "Secrets")) { recreate.clearKeyFile() }
                    .controlSize(.small)
            }
        }
        ValueErrorLines(recreate.error)
        HStack {
            if recreate.isWorking {
                ProgressView().controlSize(.small)
                    .accessibilityLabel(String(localized: "Replacing the database", table: "Secrets"))
            }
            Spacer()
            Button(String(localized: "Cancel", table: "Secrets")) { dismiss() }
                .keyboardShortcut(.cancelAction)
            Button(String(localized: "Replace", table: "Secrets"), role: .destructive) {
                Task { _ = await recreate.replace(replacedBefore: replacedBefore) }
            }
            .disabled(!recreate.canReplace)
            .accessibilityLabel(String(localized: "Replace the database", table: "Secrets"))
        }
    }
}
