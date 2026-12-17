import Foundation

/// What the About window shows (plan P7d R3, R4). Pure.
public enum AboutPresentation {
    /// How often the memory figures are read while the window is visible.
    public static let refreshInterval: Duration = .seconds(3)

    public static func appLine(version: String, build: String) -> String {
        String(localized: "hostler \(version) (build \(build))", table: "About")
    }

    /// The bundle's version and build ("?" when missing).
    public static func appLine(bundle: Bundle) -> String {
        let info = bundle.infoDictionary ?? [:]
        return appLine(version: info["CFBundleShortVersionString"] as? String ?? "?",
                       build: info["CFBundleVersion"] as? String ?? "?")
    }

    /// The service line and, on a contract mismatch, what to do about it (P-12): the store has
    /// no `ServiceStatus` then, so the versions come from the connection's state. `forHome`
    /// spells a `hostler …` command for the app's home (`commandForHome`).
    public static func service(state: ConnectionState, status: ServiceStatus?,
                               forHome: (String) -> String = { $0 }) -> (line: String, advice: String?) {
        if case .mismatch(let client, let service, let version, _) = state {
            let line = String(localized: "Service \(version) · contract \(Int(service))", table: "About")
            let advice: String? = if client < service {
                String(localized: "The app is older than the service: rebuild it (scripts/macos.sh install).",
                       table: "About")
            } else if client > service {
                String(localized: "The service is older than the app: \(forHome("hostler service start")) replaces it.",
                       table: "About")
            } else {
                nil
            }
            return (line, advice)
        }
        guard case .live = state, let status else {
            return (String(localized: "Service not connected", table: "About"), nil)
        }
        return (String(localized: "Service \(status.serviceVersion) · contract \(Int(status.contractVersion)) · pid \(String(status.pid))",
                       table: "About"), nil)
    }

    public struct MemoryRow: Equatable, Sendable, Identifiable {
        public var title: String
        /// `nil`: a row with no figure ("not shared").
        public var value: String?
        public var id: String { title }
    }

    /// "This app", "Service", the ssh masters and "Total", or nothing before the first read.
    public static func memoryRows(_ figures: MemoryFigures?) -> [MemoryRow] {
        guard let figures else { return [] }
        let ssh: MemoryRow = switch figures.ssh {
        case .notShared:
            MemoryRow(title: String(localized: "ssh connections: not shared for this home", table: "About"),
                      value: nil)
        case .masters(let count, let total):
            MemoryRow(title: String(localized: "ssh connections (\(count))", table: "About"),
                      value: bytes(total))
        }
        return [
            MemoryRow(title: String(localized: "This app", table: "About"), value: bytes(figures.app)),
            MemoryRow(title: String(localized: "Service", table: "About"), value: bytes(figures.service)),
            ssh,
            MemoryRow(title: String(localized: "Total", table: "About"), value: bytes(figures.total)),
        ]
    }

    /// As Activity Monitor shows memory; "—" for a process that could not be read.
    public static func bytes(_ value: UInt64?) -> String {
        guard let value else { return "—" }
        let formatter = ByteCountFormatter()
        formatter.countStyle = .memory
        formatter.allowsNonnumericFormatting = false // "0 bytes", not "Zero KB"
        return formatter.string(fromByteCount: Int64(clamping: value))
    }

    /// The update line of the popover and About; `nil` when there is no newer version.
    public static func available(_ update: UpdateStatus?) -> String? {
        guard let update, update.enabled, update.available, let latest = update.latest else { return nil }
        return String(localized: "hostler \(latest) is available", table: "About")
    }

    /// `service/updates.rs`'s `FORCED_OFF`: the service runs with `HOSTLER_UPDATE_CHECK=0`,
    /// which no setting can change (the contract has no field for it).
    public static let forcedOffError =
        "HOSTLER_UPDATE_CHECK=0 in the service's environment turns the update check off"

    /// `service/updates.rs`'s `SETTING_UNREADABLE`: checks pause while the setting cannot be
    /// read; the service reads it again every minute (and storing it again also ends it).
    public static let settingUnreadableError =
        "the update-check setting cannot be read; checks stay off until it can"

    public static func isForcedOff(_ update: UpdateStatus?) -> Bool {
        update?.error == forcedOffError
    }

    /// About's update line: a newer version, or the check's state.
    public static func updateState(_ update: UpdateStatus?) -> String {
        if let line = available(update) { return line }
        guard let update else {
            return String(localized: "The service has not checked for updates yet.", table: "About")
        }
        if isForcedOff(update) {
            return String(localized: "The update check is off: the service runs with HOSTLER_UPDATE_CHECK=0.",
                          table: "About")
        }
        if !update.enabled {
            return String(localized: "The update check is off.", table: "About")
        }
        if update.error != nil {
            return String(localized: "The last check failed.", table: "About")
        }
        if update.checkedAtMs == nil {
            return String(localized: "The service has not checked for updates yet.", table: "About")
        }
        return String(localized: "hostler \(update.current) is the latest version.", table: "About")
    }

    /// The service's error (its own English text) under the state line, also beside a version
    /// found earlier; `nil` when there is none or the state line already says it (forced off).
    public static func updateError(_ update: UpdateStatus?) -> String? {
        guard let error = update?.error, !isForcedOff(update) else { return nil }
        return error
    }

    /// The update offer: the commands for a newer version, only with the connected service
    /// run's own status (`status`: `HostlerStore.currentService` while live, else `nil`), whose
    /// executable gives cargo's root. Without it there is no offer rather than commands that
    /// would install into cargo's default root instead of the service's.
    public static func updateOffer(_ update: UpdateStatus?, status: ServiceStatus?, homeDirectory: String,
                                   forHome: (String) -> String = { $0 }) -> String? {
        guard let status, available(update) != nil else { return nil }
        return updateCommands(exe: status.exe, homeDirectory: homeDirectory, forHome: forHome)
    }

    /// The commands Show Update Commands shows and copies (R4). `exe`: the service's
    /// executable; its root is passed to cargo unless it is cargo's own `~/.cargo`. `forHome`
    /// spells `hostler service start` for the app's home.
    public static func updateCommands(exe: String?, homeDirectory: String,
                                      forHome: (String) -> String = { $0 }) -> String {
        var install = "cargo install hostler --locked"
        if let exe {
            let bin = (exe as NSString).deletingLastPathComponent
            let root = (bin as NSString).deletingLastPathComponent
            let cargoRoot = (homeDirectory as NSString).appendingPathComponent(".cargo")
            if (bin as NSString).lastPathComponent == "bin", !root.isEmpty, root != cargoRoot {
                install += " --root \(shellQuoted(root))"
            }
        }
        return """
            \(install)
            \(forHome("hostler service start"))
            # then, in your hostler checkout:
            git pull && scripts/macos.sh install
            """
    }

    /// `commandForHome` for the app's connection: `HOSTLER_HOME=<home> ` before a `hostler …`
    /// command when the app serves a custom home, as the Start offer spells it.
    public static func forHome(_ location: SocketLocation?, environment: [String: String],
                               euid: UInt32) -> (String) -> String {
        guard let location else { return { $0 } }
        let defaultHome = SocketLocator.defaultHome(
            homeDirectory: SocketLocator.userHomeDirectory(env: environment))
        return { commandForHome($0, home: location, defaultHome: defaultHome, euid: euid) }
    }
}
