import HostlerKit
import SwiftUI

/// The sheet behind an alert's "Change Threshold…" (`hostler machines threshold`): the percent
/// at which the alert fires and, for a disk, the free space under which it does. Saving writes
/// machines.toml through the service (its comments kept); an alert that no longer holds goes at
/// once. A disk with thresholds of its own can go back to the machine's.
struct ThresholdSheet: View {
    static let percentSign = "%"

    var edit: ThresholdEdit
    var actions: MachinesActions

    @Environment(\.dismiss) private var dismiss
    @State private var percent: Int
    @State private var freeGB: Double
    @State private var failure: ActionFailure?
    @State private var running = false

    init(edit: ThresholdEdit, actions: MachinesActions) {
        self.edit = edit
        self.actions = actions
        _percent = State(initialValue: edit.percent)
        _freeGB = State(initialValue: edit.freeGB ?? 0)
    }

    private var free: Double? { edit.kind == .disk ? freeGB : nil }
    private var request: ThresholdsRequest? { edit.request(percent: percent, freeGB: free) }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                WindowIcon.warning.image
                    .foregroundStyle(.orange)
                    .accessibilityHidden(true)
                Text(edit.title)
                    .font(.headline)
                    .lineLimit(2)
            }
            Text(edit.explanation)
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            Form {
                LabeledContent(edit.kind == .disk ? String(localized: "At least this full")
                                                  : String(localized: "Alert at")) {
                    HStack(spacing: 6) {
                        TextField(String(localized: "Percent"), value: $percent, format: .number)
                            .frame(width: 56)
                            .multilineTextAlignment(.trailing)
                            .accessibilityIdentifier("threshold.percent")
                        Stepper("", value: $percent, in: ThresholdEdit.percentRange)
                            .labelsHidden()
                        // A plain string: as a localized key "%%" would show both signs.
                        Text(Self.percentSign)
                    }
                }
                if edit.kind == .disk {
                    LabeledContent(String(localized: "And less free than")) {
                        HStack(spacing: 6) {
                            TextField(String(localized: "GB"), value: $freeGB,
                                      format: .number.precision(.fractionLength(0...3)))
                                .frame(width: 96)
                                .multilineTextAlignment(.trailing)
                                .accessibilityIdentifier("threshold.free")
                            Text("GB")
                        }
                    }
                }
            }
            .formStyle(.columns)
            verdict
            Text(request.map { _ in edit.command(percent: percent, freeGB: free) } ?? "")
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
                .lineLimit(2)
            HStack {
                if edit.diskHasOwn {
                    Button(String(localized: "Use the Machine’s Thresholds")) {
                        submit(edit.resetRequest)
                    }
                    .disabled(running)
                    .help(String(localized: "Remove this disk’s own thresholds from machines.toml"))
                }
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(String(localized: "Save")) {
                    if let request { submit(request) }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(request == nil || running)
                .accessibilityIdentifier("threshold.save")
            }
        }
        .padding(16)
        .frame(width: 460)
        .actionFailureAlert($failure)
    }

    /// Whether the last read would still alert, and what clears it.
    @ViewBuilder private var verdict: some View {
        if request == nil {
            Text(String(localized: "The percent is 1–100 and the free space 0–100000 GB."))
                .font(.caption)
                .foregroundStyle(.red)
        } else if edit.wouldAlert(percent: percent, freeGB: free) {
            let hint = edit.percentToClear.map {
                let clear = "\($0)%"
                return String(localized: "With these values the last read still alerts; at \(clear) it would not.")
            } ?? String(localized: "With these values the last read still alerts.")
            Label(hint, systemImage: WindowIcon.warning.rawValue)
                .font(.caption)
                .foregroundStyle(.orange)
        } else {
            Label(String(localized: "With these values the alert goes away."),
                  systemImage: "checkmark.circle")
                .font(.caption)
                .foregroundStyle(.green)
        }
    }

    private func submit(_ request: ThresholdsRequest) {
        running = true
        Task {
            if let failure = await actions.setThresholds(request) {
                self.failure = failure
                running = false
            } else {
                dismiss()
            }
        }
    }
}
