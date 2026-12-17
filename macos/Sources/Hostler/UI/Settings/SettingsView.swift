import HostlerKit
import SwiftUI

/// The Settings window (plan Task 9, P5-L6): the notification kinds (spec §9.4, kept in
/// `UserDefaults`) with macOS's permission state, and open at login.
struct SettingsView: View {
    let model: AppModel

    @State private var updateError: HostlerAppError?

    var body: some View {
        @Bindable var notifier = model.notifier
        Form {
            Section(String(localized: "Notifications")) {
                Toggle(String(localized: "A new device connected"), isOn: $notifier.settings.newDevice)
                    .accessibilityLabel(String(localized: "Notify when a new device connects"))
                Toggle(String(localized: "A secret or account requested"), isOn: $notifier.settings.request)
                    .accessibilityLabel(String(localized: "Notify when a secret or account is requested"))
                Toggle(String(localized: "A heavy task looks stuck"), isOn: $notifier.settings.stuckTask)
                    .accessibilityLabel(String(localized: "Notify when a heavy task looks stuck"))
                Toggle(String(localized: "A device was taken over"), isOn: $notifier.settings.seizure)
                    .accessibilityLabel(String(localized: "Notify when a device is taken over"))
                Toggle(String(localized: "A machine needs attention"), isOn: $notifier.settings.machineAlert)
                    .accessibilityLabel(String(localized: "Notify when one of your machines raises an alert"))
                Toggle(String(localized: "A hostler update is available", table: "About"),
                       isOn: $notifier.settings.updateAvailable)
                    .accessibilityLabel(String(localized: "Notify when a hostler update is available", table: "About"))
                Toggle(String(localized: "The secrets database was replaced", table: "About"),
                       isOn: $notifier.settings.databaseReplaced)
                    .accessibilityLabel(String(localized: "Notify when the secrets database is replaced", table: "About"))
                if let text = model.notifier.permission.settingsText {
                    Text(text)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            updates
            Section(String(localized: "Login")) {
                Toggle(String(localized: "Open at login"),
                       isOn: Binding(get: { model.loginItem.isOn }, set: { model.loginItem.set($0) }))
                    .disabled(!model.loginItem.isAvailable)
                    .accessibilityLabel(String(localized: "Open hostler at login"))
                if let hint = model.loginItem.hint {
                    Text(hint).font(.caption).foregroundStyle(.secondary)
                }
                if let error = model.loginItem.error {
                    Text(error).font(.caption).foregroundStyle(.red)
                }
            }
        }
        .formStyle(.grouped)
        .frame(width: 440)
        .onAppear {
            model.loginItem.refresh()
            model.notifier.refresh()
        }
    }

    /// P7d R4: the service's daily check (`service.update_check {enabled}`); off while not
    /// connected, since the setting lives in the service's store, and while the service runs
    /// with `HOSTLER_UPDATE_CHECK=0`, which no setting overrides (a change would only be stored
    /// for a later run, unseen).
    private var updates: some View {
        let store = model.store
        let forcedOff = AboutPresentation.isForcedOff(store?.update)
        return Section(String(localized: "Updates", table: "About")) {
            Toggle(String(localized: "Check for updates once a day", table: "About"),
                   isOn: Binding(get: { store?.update?.enabled ?? true },
                                 set: { enabled in
                                     guard let store else { return }
                                     Task { updateError = await store.setUpdateCheck(enabled: enabled) }
                                 }))
                .disabled(!(store?.isLive ?? false) || forcedOff)
                .accessibilityLabel(String(localized: "Check for updates once a day", table: "About"))
            if forcedOff {
                Text(String(localized: "The update check is off: the service runs with HOSTLER_UPDATE_CHECK=0.",
                            table: "About"))
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            } else if store?.update?.error == AboutPresentation.settingUnreadableError {
                Text(String(localized: "The service cannot read this setting. Checks pause until it can; the service tries again every minute.",
                            table: "About"))
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Text(String(localized: "hostler reads the list of hostler versions from index.crates.io. Nothing about you or this Mac is sent.",
                        table: "About"))
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            ValueErrorLines(updateError)
        }
    }
}
