import AppKit
import HostlerKit
import SwiftUI

/// The commands that update hostler (plan P7d R4: notify only; a real Update button is P6b),
/// shown and copied.
struct UpdateCommandsSheet: View {
    let commands: String

    @Environment(\.dismiss) private var dismiss
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(String(localized: "Update hostler", table: "About")).font(.headline)
            Text(String(localized: "Run these in a terminal:", table: "About"))
                .foregroundStyle(.secondary)
            ScrollView(.horizontal) {
                Text(commands)
                    .font(.system(.callout, design: .monospaced))
                    .textSelection(.enabled)
                    .padding(8)
            }
            .background(RoundedRectangle(cornerRadius: 6)
                .fill(Color(nsColor: .textBackgroundColor)))
            HStack {
                if copied {
                    Text(String(localized: "Copied", table: "About"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button(String(localized: "Copy", table: "About")) {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(commands, forType: .string)
                    copied = true
                }
                .accessibilityLabel(String(localized: "Copy the update commands", table: "About"))
                Button(String(localized: "Done", table: "About")) { dismiss() }
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 520)
    }
}
