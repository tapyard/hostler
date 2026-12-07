import HostlerKit
import SwiftUI

/// The sheet every power action but Wake asks first (P7). For sleep, hibernate or shutdown of
/// a machine hostler cannot wake, the person must also tick that they understand it; only then
/// is the action sent with `force` (the CLI's `--force`). The send runs in the background on
/// the service, so the sheet closes at once and the result arrives as the machine's state.
struct PowerConfirmationSheet: View {
    var confirmation: PowerConfirmation
    var actions: MachinesActions

    @Environment(\.dismiss) private var dismiss
    @State private var acknowledged = false
    @State private var failure: ActionFailure?
    @State private var running = false

    private var ready: Bool { confirmation.acknowledgement == nil || acknowledged }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: confirmation.force ? WindowIcon.warning.rawValue
                                                     : confirmation.action.symbol)
                    .foregroundStyle(confirmation.force ? AnyShapeStyle(.orange)
                                                        : AnyShapeStyle(.secondary))
                    .accessibilityHidden(true)
                Text(confirmation.title)
                    .font(.headline)
            }
            Text(confirmation.message)
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if let acknowledgement = confirmation.acknowledgement {
                Toggle(acknowledgement, isOn: $acknowledged)
                    .toggleStyle(.checkbox)
                    .accessibilityIdentifier("power.acknowledge")
            }
            Text(confirmation.command)
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
                .lineLimit(2)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(confirmation.actionTitle, role: .destructive) { submit() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!ready || running)
                    .accessibilityLabel(confirmation.actionTitle)
                    .accessibilityIdentifier("power.confirm")
            }
        }
        .padding(16)
        .frame(width: 440)
        .actionFailureAlert($failure)
    }

    private func submit() {
        guard ready else { return }
        running = true
        Task {
            if let failure = await actions.perform(confirmation) {
                self.failure = failure
                running = false
            } else {
                dismiss()
            }
        }
    }
}
