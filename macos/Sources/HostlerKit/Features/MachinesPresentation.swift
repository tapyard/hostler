import Foundation

// What the window and the popover show of the person's other computers (P7, `machines.toml`):
// the table's rows and sort keys, the state words, the detail's facts and disks, the history
// series, the popover's summary and the power confirmations. Pure values and pure functions,
// tested with swift-testing; the views only lay them out. The wording follows
// `hostler machines` (crates/hostler/src/cli/machines.rs).

// MARK: - Small texts

/// The numbers a machine's columns say: sizes in decimal units like the CLI, percentages,
/// durations and "ago".
public enum MachineText {
    /// "3.7 GB", "467 MB" (decimal units with the CLI's precision: one decimal from a gigabyte,
    /// none below), in the person's language and number format.
    public static func bytes(_ count: UInt64, locale: Locale = .current) -> String {
        let value = Double(count)
        let (unit, digits): (UnitInformationStorage, Int) = switch value {
        case 1e12...: (.terabytes, 1)
        case 1e9...: (.gigabytes, 1)
        case 1e6...: (.megabytes, 0)
        default: (.kilobytes, 0)
        }
        return Measurement(value: value, unit: UnitInformationStorage.bytes).converted(to: unit)
            .formatted(.measurement(width: .abbreviated, usage: .asProvided,
                                    numberFormatStyle: .number.precision(.fractionLength(0...digits)))
                .locale(locale))
    }

    /// "8 kB/s".
    public static func rate(_ bytesPerSecond: UInt64) -> String {
        String(localized: "\(bytes(bytesPerSecond))/s")
    }

    public static func percent(_ value: UInt8) -> String { "\(value)%" }

    /// An uptime: "40 s", "12 min", "5 h", "3 d" (the CLI's `short_duration`).
    public static func duration(seconds: UInt64) -> String {
        if seconds >= 86_400 { return String(localized: "\(Int64(seconds / 86_400)) d") }
        if seconds >= 3600 { return String(localized: "\(Int64(seconds / 3600)) h") }
        if seconds >= 60 { return String(localized: "\(Int64(seconds / 60)) min") }
        return String(localized: "\(Int64(seconds)) s")
    }

    /// "just now" or "3 min ago".
    public static func ago(_ atMs: Int64, nowMs: Int64) -> String {
        if nowMs - atMs < 60_000 { return String(localized: "just now") }
        return String(localized: "\(Span.since(atMs, nowMs: nowMs)) ago")
    }

    /// "seen 3 h ago" (an offline machine's last answer).
    public static func seen(_ atMs: Int64, nowMs: Int64) -> String {
        String(localized: "seen \(ago(atMs, nowMs: nowMs))")
    }
}

extension MachineOs {
    /// "Linux" / "macOS" / "Windows": names, the same in every language.
    public var title: String {
        switch self {
        case .linux: "Linux"
        case .macos: "macOS"
        case .windows: "Windows"
        }
    }
}

extension AlertKind {
    /// "disk" / "memory" / "CPU" / "not answering".
    public var title: String {
        switch self {
        case .disk: String(localized: "disk")
        case .memory: String(localized: "memory")
        case .cpu: String(localized: "CPU")
        case .unreachable: String(localized: "not answering")
        }
    }
}

extension PowerAction {
    /// The button's and the menu's title: "Wake", "Sleep", "Hibernate", "Shut Down", "Reboot".
    public var title: String {
        switch self {
        case .wake: String(localized: "Wake")
        case .sleep: String(localized: "Sleep")
        case .hibernate: String(localized: "Hibernate")
        case .shutdown: String(localized: "Shut Down")
        case .reboot: String(localized: "Reboot")
        }
    }

    /// The state while the service watches the action: "waking", "rebooting", ….
    public var pendingText: String {
        switch self {
        case .wake: String(localized: "waking")
        case .sleep: String(localized: "going to sleep")
        case .hibernate: String(localized: "hibernating")
        case .shutdown: String(localized: "shutting down")
        case .reboot: String(localized: "rebooting")
        }
    }

    /// Sleep, hibernate and shutdown leave the machine off; only a wake method brings it back
    /// (the service's `turns_off`).
    public var turnsOff: Bool {
        switch self {
        case .sleep, .hibernate, .shutdown: true
        case .wake, .reboot: false
        }
    }

    /// The SF Symbol of the action.
    public var symbol: String {
        switch self {
        case .wake: "sunrise"
        case .sleep: "moon.zzz"
        case .hibernate: "snowflake"
        case .shutdown: "power"
        case .reboot: "arrow.clockwise.circle"
        }
    }
}

extension PowerResult {
    /// "done" / "timed out" / "failed".
    public var text: String {
        switch self {
        case .done: String(localized: "done")
        case .timedOut: String(localized: "timed out")
        case .failed: String(localized: "failed")
        }
    }
}

// MARK: - State

/// A machine's state as the State column says it, like `hostler machines`: a power action
/// being watched first ("rebooting"), then "online", "offline" or "not read yet".
public struct MachineStatus: Equatable, Sendable {
    /// The phases in the column's sort order: answering first.
    public enum Phase: Int, CaseIterable, Comparable, Sendable {
        case online = 0
        /// A power action is being watched.
        case changing = 1
        case unknown = 2
        case offline = 3

        public static func < (a: Phase, b: Phase) -> Bool { a.rawValue < b.rawValue }
    }

    public var phase: Phase
    public var text: String
    /// An always-on machine that does not answer (a server down): drawn as a problem.
    public var isProblem: Bool

    public var sortRank: Int { phase.rawValue }

    public static func of(_ machine: MachineView) -> MachineStatus {
        if let pending = machine.pending {
            return MachineStatus(phase: .changing, text: pending.action.pendingText,
                                 isProblem: false)
        }
        switch machine.state {
        case .online:
            return MachineStatus(phase: .online, text: String(localized: "online"), isProblem: false)
        case .offline:
            return MachineStatus(phase: .offline, text: String(localized: "offline"),
                                 isProblem: machine.alwaysOn)
        case .unknown:
            return MachineStatus(phase: .unknown, text: String(localized: "not read yet"),
                                 isProblem: false)
        }
    }
}

// MARK: - Rows

extension MachineMetrics {
    /// The disk with the highest use (the CLI's `fullest_disk`); the first of equals.
    public var fullestDisk: DiskUsage? {
        disks.reduce(nil) { best, disk in
            guard let best else { return disk }
            return disk.usedPercent > best.usedPercent ? disk : best
        }
    }

    /// The disk the OS runs from, as the probe marked it.
    public var systemDisk: DiskUsage? { disks.first { $0.system } }
}

extension MachineView {
    /// The power actions the app offers: the service's `actions`, except that a machine with
    /// `host = "local"` (the service's own) is only woken, as the service refuses the rest.
    public var offeredActions: [PowerAction] {
        host == MachineView.localHost ? actions.filter { $0 == .wake } : actions
    }

    /// `host`'s value for the machine the service runs on.
    public static let localHost = "local"

    /// The metrics a person can trust now: only an online machine's (an offline one's are its
    /// last read, which the CLI does not show either).
    public var liveMetrics: MachineMetrics? { state == .online ? metrics : nil }

    /// The disk the list shows: the service's `main_disk` (the setting, else the system disk,
    /// else the fullest), looked up in `metrics`.
    public func mainDiskUsage(in metrics: MachineMetrics?) -> DiskUsage? {
        guard let metrics else { return nil }
        return metrics.disks.first { $0.mount == mainDisk } ?? metrics.fullestDisk
    }

    /// "Windows · desktop", with the title first when there is one.
    public var subtitle: String {
        let place = "\(os.title) · \(host)"
        guard let title, !title.isEmpty else { return place }
        return "\(title) · \(place)"
    }
}

/// One row of the Machines table.
public struct MachineRow: Identifiable, Equatable, Sendable {
    public var id: String { name }
    public var machine: MachineView
    public var name: String
    /// The title, the OS and the host ("Windows desktop · Windows · desktop").
    public var subtitle: String
    public var group: String?
    public var status: MachineStatus
    public var cpuPercent: Int?
    /// "3%", or `nil` without a live read.
    public var cpuText: String?
    public var memoryPercent: Int?
    /// "54% of 1 GB".
    public var memoryText: String?
    public var diskPercent: Int?
    /// The main disk: "63% · 3.7 GB free".
    public var diskText: String?
    /// The main disk's mount, for the tooltip.
    public var diskMount: String?
    /// How busy the disks are ("12%"), else their traffic ("8 kB/s").
    public var ioText: String?
    /// The sort value of I/O: the busy percentage, else the bytes per second.
    public var ioSortValue: Int64
    public var uptimeSeconds: UInt64?
    /// "5 d" while online; "seen 3 h ago" otherwise (`nil` if it never answered).
    public var uptimeText: String?
    public var alerts: [MachineAlert]

    // The table's sort keys (unknown values sort after every known one).
    public var nameSortKey: String { name.localizedLowercase }
    public var groupSortKey: String { (group ?? "\u{10FFFF}").localizedLowercase }
    public var stateSortRank: Int { status.sortRank }
    public var cpuSortKey: Int { cpuPercent ?? -1 }
    public var memorySortKey: Int { memoryPercent ?? -1 }
    public var diskSortKey: Int { diskPercent ?? -1 }
    public var ioSortKey: Int64 { ioSortValue }
    public var uptimeSortKey: Int64 { uptimeSeconds.map { Int64(clamping: $0) } ?? -1 }
}

/// The rows of the Machines table, in the snapshot's order (the file's).
public func machineRows(_ snapshot: MachinesSnapshot?, nowMs: Int64) -> [MachineRow] {
    (snapshot?.machines ?? []).map { machineRow($0, nowMs: nowMs) }
}

public func machineRow(_ machine: MachineView, nowMs: Int64) -> MachineRow {
    let metrics = machine.liveMetrics
    let disk = machine.mainDiskUsage(in: metrics)
    var uptimeText: String?
    if let uptime = metrics?.uptimeS {
        uptimeText = MachineText.duration(seconds: uptime)
    } else if machine.state != .online, let seen = machine.lastSeenMs {
        uptimeText = MachineText.seen(seen, nowMs: nowMs)
    }
    return MachineRow(
        machine: machine, name: machine.name, subtitle: machine.subtitle, group: machine.group,
        status: MachineStatus.of(machine),
        cpuPercent: metrics?.cpuPercent.map(Int.init),
        cpuText: metrics?.cpuPercent.map(MachineText.percent),
        memoryPercent: metrics?.memoryPercent.map(Int.init),
        memoryText: memoryText(metrics),
        diskPercent: disk.map { Int($0.usedPercent) },
        diskText: disk.map {
            String(localized: "\(MachineText.percent($0.usedPercent)) · \(MachineText.bytes($0.freeBytes)) free")
        },
        diskMount: disk?.mount,
        ioText: ioText(metrics),
        ioSortValue: ioSortValue(metrics),
        uptimeSeconds: metrics?.uptimeS,
        uptimeText: uptimeText,
        alerts: machine.alerts)
}

private func memoryText(_ metrics: MachineMetrics?) -> String? {
    guard let percent = metrics?.memoryPercent else { return nil }
    guard let total = metrics?.memoryTotalBytes else { return MachineText.percent(percent) }
    return String(localized: "\(MachineText.percent(percent)) of \(MachineText.bytes(total))")
}

private func ioText(_ metrics: MachineMetrics?) -> String? {
    guard let metrics else { return nil }
    if let busy = metrics.diskBusyPercent { return MachineText.percent(busy) }
    if let read = metrics.diskReadBps {
        return MachineText.rate(read + (metrics.diskWriteBps ?? 0))
    }
    return metrics.diskWriteBps.map(MachineText.rate)
}

private func ioSortValue(_ metrics: MachineMetrics?) -> Int64 {
    guard let metrics else { return -1 }
    if let busy = metrics.diskBusyPercent { return Int64(busy) }
    let bytes = (metrics.diskReadBps ?? 0) + (metrics.diskWriteBps ?? 0)
    // Traffic without a busy figure sorts after every busy one.
    return metrics.diskReadBps == nil && metrics.diskWriteBps == nil ? -1
        : 101 + Int64(clamping: bytes)
}

// MARK: - The page

/// What the Machines section shows over (or instead of) its table.
public enum MachinesPage: Equatable, Sendable {
    /// No snapshot yet: the store's reading state.
    case reading
    /// No `machines.toml`: where to create it.
    case notConfigured(configPath: String)
    /// The file lists no machine (or none survived a broken first read).
    case empty(configPath: String)
    case machines

    public init(_ snapshot: MachinesSnapshot?) {
        guard let snapshot else {
            self = .reading
            return
        }
        if !snapshot.configured {
            self = .notConfigured(configPath: snapshot.configPath)
        } else if snapshot.machines.isEmpty {
            self = .empty(configPath: snapshot.configPath)
        } else {
            self = .machines
        }
    }
}

/// The counts in the section's subtitle and the popover's line.
public struct MachineCounts: Equatable, Sendable {
    public var online: Int
    public var offline: Int
    public var unknown: Int
    public var alerts: Int

    public init(_ machines: [MachineView]) {
        online = machines.filter { $0.state == .online }.count
        offline = machines.filter { $0.state == .offline }.count
        unknown = machines.filter { $0.state == .unknown }.count
        alerts = machines.reduce(0) { $0 + $1.alerts.count }
    }

    /// "3 online · 1 offline · 2 not read yet" (the zero counts after "online" left out).
    public var stateText: String {
        var parts = [String(localized: "\(online) online")]
        if offline > 0 { parts.append(String(localized: "\(offline) offline")) }
        if unknown > 0 { parts.append(String(localized: "\(unknown) not read yet")) }
        return parts.joined(separator: " · ")
    }

    /// "1 alert" / "3 alerts", or `nil` without one.
    public var alertsText: String? {
        switch alerts {
        case 0: nil
        case 1: String(localized: "1 alert")
        default: String(localized: "\(alerts) alerts")
        }
    }

    /// The state counts and the alerts in one line.
    public var text: String {
        [stateText, alertsText].compactMap { $0 }.joined(separator: " · ")
    }
}

/// One alert with the machine it belongs to (the popover, the table's alert lines).
public struct MachineAlertLine: Identifiable, Equatable, Sendable {
    public var id: String { "\(machine)|\(kind.rawValue)|\(message)" }
    public var machine: String
    public var kind: AlertKind
    public var message: String
}

/// Every alert of the snapshot, machine by machine in the file's order.
public func machineAlertLines(_ snapshot: MachinesSnapshot?) -> [MachineAlertLine] {
    (snapshot?.machines ?? []).flatMap { machine in
        machine.alerts.map { MachineAlertLine(machine: machine.name, kind: $0.kind, message: $0.message) }
    }
}

/// The popover's machines section: shown only when `machines.toml` exists.
public struct MachinesSummary: Equatable, Sendable {
    /// "Machines: 3 online · 1 offline".
    public var title: String
    /// `machines.toml` could not be read: its error.
    public var configError: String?
    /// The first alerts (`limit`); `more` counts the rest.
    public var alerts: [MachineAlertLine]
    public var more: Int

    public static let limit = 3

    /// `nil` while there is no snapshot or no `machines.toml`.
    public init?(_ snapshot: MachinesSnapshot?) {
        guard let snapshot, snapshot.configured else { return nil }
        let counts = MachineCounts(snapshot.machines)
        title = String(localized: "Machines: \(counts.stateText)")
        configError = snapshot.configError
        let lines = machineAlertLines(snapshot)
        alerts = Array(lines.prefix(Self.limit))
        more = lines.count - alerts.count
    }
}

// MARK: - The detail

/// One disk of the detail: its mount, its marks, a bar and the text beside it, and its alert
/// switch.
public struct DiskRow: Identifiable, Equatable, Sendable {
    public var id: String { mount }
    public var mount: String
    public var usedPercent: Int
    /// 0…1, for the bar.
    public var fraction: Double
    /// "63% used · 3.7 GB free of 10.5 GB".
    public var text: String
    /// The OS disk ("System" badge).
    public var system: Bool = false
    /// The disk the list shows ("Main" badge).
    public var main: Bool = false
    /// Whether it raises alerts (the switch's state).
    public var alerts: Bool = false

    /// The badges' words, in order: "System", "Main".
    public var marks: [String] {
        (system ? [String(localized: "disk.badge.system", defaultValue: "System")] : []) + (main ? [String(localized: "Main")] : [])
    }

    /// "/: System, Main, 63% used · …": what VoiceOver reads for the row (its switch is its own
    /// element).
    public var accessibilityText: String {
        ([mount] + marks).joined(separator: ", ") + ": " + text
    }

    /// The switch turned to `on`: the default ("alert" removed) when that is what the default
    /// gives this disk, else an explicit on or off (`hostler machines alerts`).
    public func alertRequest(machine: String, on: Bool) -> ThresholdsRequest {
        ThresholdsRequest(machine: machine, alert: on == system ? .default : (on ? .on : .off),
                          mount: mount)
    }

    /// The CLI line of `alertRequest`.
    public func alertCommand(machine: String, on: Bool) -> String {
        let word = on == system ? "default" : (on ? "on" : "off")
        return "hostler machines alerts \(machine) \(shellQuoted(mount)) \(word)"
    }
}

/// The disks of a machine's last read, with the service's marks (`main_disk`: the list's).
public func diskRows(_ metrics: MachineMetrics?, mainDisk: String? = nil) -> [DiskRow] {
    (metrics?.disks ?? []).map { disk in
        DiskRow(mount: disk.mount, usedPercent: Int(disk.usedPercent),
                fraction: min(1, Double(disk.usedPercent) / 100),
                text: String(localized:
                    "\(MachineText.percent(disk.usedPercent)) used · \(MachineText.bytes(disk.freeBytes)) free of \(MachineText.bytes(disk.totalBytes))"),
                system: disk.system, main: disk.mount == mainDisk, alerts: disk.alerts)
    }
}

/// One choice of the Main disk picker; `mount == nil` is the default (the system disk).
public struct MainDiskOption: Identifiable, Equatable, Sendable {
    public var id: String { mount ?? "" }
    public var mount: String?
    public var title: String
}

/// The picker's choices: "System disk (/)" (the default), then every mount of the last read,
/// and the configured mount when the read does not have it (so the picker can show it).
public func mainDiskOptions(_ machine: MachineView) -> [MainDiskOption] {
    let mounts = machine.metrics?.disks.map(\.mount) ?? []
    let system = machine.metrics?.systemDisk?.mount
    let systemTitle = system.map { String(localized: "System disk (\($0))") }
        ?? String(localized: "System disk")
    var options = [MainDiskOption(mount: nil, title: systemTitle)]
    options += mounts.map { MainDiskOption(mount: $0, title: $0) }
    if let setting = machine.mainDiskSetting, !mounts.contains(setting) {
        options.append(MainDiskOption(mount: setting, title: setting))
    }
    return options
}

/// `hostler machines main-disk <name>`: the picker's tooltip.
public func mainDiskCommand(machine: String) -> String {
    "hostler machines main-disk \(machine)"
}

/// The picker's caption.
public var mainDiskCaption: String { String(localized:
    "The machines list shows this disk. Only the system disk alerts unless you switch others on.") }

/// The detail's label/value lines of a machine's last read (`hostler machines show`).
public struct MachineFacts: Equatable, Sendable {
    /// "Ubuntu 22.04.5 LTS · vps1".
    public var system: String?
    public var uptime: String?
    /// "3% · 4 CPUs".
    public var cpu: String?
    /// "0.39 0.17 0.06".
    public var load: String?
    /// "54% used of 1 GB · 467 MB available".
    public var memory: String?
    /// "93 MB used of 1.1 GB" (only with swap).
    public var swap: String?
    /// "1% busy · 8 kB/s read · 0 B/s written".
    public var diskIO: String?
    /// When the service last read it: "just now", "3 min ago".
    public var read: String?

    public static func of(_ machine: MachineView, nowMs: Int64) -> MachineFacts {
        var facts = MachineFacts()
        facts.read = machine.lastProbeMs.map { MachineText.ago($0, nowMs: nowMs) }
        guard let metrics = machine.metrics else { return facts }
        let system = [metrics.osName, metrics.hostname].compactMap { $0 }.filter { !$0.isEmpty }
        facts.system = system.isEmpty ? nil : system.joined(separator: " · ")
        facts.uptime = metrics.uptimeS.map { MachineText.duration(seconds: $0) }
        if let cpu = metrics.cpuPercent {
            facts.cpu = metrics.cpus.map {
                String(localized: "\(MachineText.percent(cpu)) · \(Int64($0)) CPUs")
            } ?? MachineText.percent(cpu)
        }
        facts.load = metrics.loadX100.map { values in
            values.map { String(format: "%.2f", Double($0) / 100) }.joined(separator: " ")
        }
        if let total = metrics.memoryTotalBytes {
            let used = metrics.memoryPercent.map(MachineText.percent) ?? "—"
            var text = String(localized: "\(used) used of \(MachineText.bytes(total))")
            if let available = metrics.memoryAvailableBytes {
                text += " · " + String(localized: "\(MachineText.bytes(available)) available")
            }
            facts.memory = text
        }
        if let total = metrics.swapTotalBytes, total > 0, let used = metrics.swapUsedBytes {
            facts.swap = String(localized: "\(MachineText.bytes(used)) used of \(MachineText.bytes(total))")
        }
        var io: [String] = []
        if let busy = metrics.diskBusyPercent {
            io.append(String(localized: "\(MachineText.percent(busy)) busy"))
        }
        if let read = metrics.diskReadBps {
            io.append(String(localized: "\(MachineText.rate(read)) read"))
        }
        if let write = metrics.diskWriteBps {
            io.append(String(localized: "\(MachineText.rate(write)) written"))
        }
        facts.diskIO = io.isEmpty ? nil : io.joined(separator: " · ")
        return facts
    }
}

/// The action being watched: "rebooting · sent 3 min ago".
public func pendingText(_ pending: PendingPower, nowMs: Int64) -> String {
    String(localized: "\(pending.action.pendingText) · sent \(MachineText.ago(pending.sinceMs, nowMs: nowMs))")
}

/// The last power action's end: "Reboot: done · 3 min ago".
public func powerRecordText(_ record: PowerRecord, nowMs: Int64) -> String {
    String(localized: "\(record.action.title): \(record.result.text) · \(MachineText.ago(record.atMs, nowMs: nowMs))")
}

/// One point of a history chart.
public struct HistoryPoint: Identifiable, Equatable, Sendable {
    public var id: Int64 { atMs }
    public var atMs: Int64
    public var percent: Int
    public var date: Date { Date(timeIntervalSince1970: Double(atMs) / 1000) }
}

/// The history charts' series (CPU, memory, the main disk), oldest first.
public enum HistorySeries: String, CaseIterable, Identifiable, Sendable {
    case cpu
    case memory
    case disk

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .cpu: String(localized: "CPU")
        case .memory: String(localized: "Memory")
        case .disk: String(localized: "Disk")
        }
    }

    /// The reads that have this value, oldest first (an offline read has none).
    public func points(_ history: [MachineSample]) -> [HistoryPoint] {
        history.sorted { $0.atMs < $1.atMs }.compactMap { sample in
            let value: UInt8? = switch self {
            case .cpu: sample.cpuPercent
            case .memory: sample.memoryPercent
            case .disk: sample.diskPercent
            }
            return value.map { HistoryPoint(atMs: sample.atMs, percent: Int($0)) }
        }
    }
}

// MARK: - Power

/// What the app asks before it sends a power action, and what it sends then. Wake needs no
/// confirmation. Sleep, hibernate and shutdown of a machine without a wake method need the
/// person's explicit acknowledgement that hostler cannot bring it back; only then is the
/// request sent with `force` (the CLI's `--force`, which an agent uses only with the
/// operator's permission).
public struct PowerConfirmation: Identifiable, Equatable, Sendable {
    public var id: String { "\(machine)|\(action.rawValue)" }
    public var machine: String
    public var action: PowerAction
    /// Sent as `force`: only for an action that turns off a machine hostler cannot wake.
    public var force: Bool
    public var title: String
    public var message: String
    /// The check box the person must tick before the button works (`force` only).
    public var acknowledgement: String?
    public var actionTitle: String
    /// The equivalent command line.
    public var command: String

    /// `nil`: the action is sent without asking (wake).
    public static func of(_ action: PowerAction, machine: MachineView) -> PowerConfirmation? {
        guard action != .wake else { return nil }
        let name = machine.name
        let canWake = machine.actions.contains(.wake)
        let force = action.turnsOff && !canWake
        let title: String = switch action {
        case .wake: String(localized: "Wake \(name)?")
        case .sleep: String(localized: "Put \(name) to sleep?")
        case .hibernate: String(localized: "Hibernate \(name)?")
        case .shutdown: String(localized: "Shut down \(name)?")
        case .reboot: String(localized: "Reboot \(name)?")
        }
        let message: String
        if force {
            message = String(localized:
                "\(name) has no wake method in machines.toml: after this, hostler cannot bring it back. Someone has to turn it on by hand. Anyone using it now is cut off.")
        } else if action == .reboot {
            message = String(localized:
                "hostler restarts \(name) over ssh and watches until it is back. Anyone using it now is cut off.")
        } else {
            message = String(localized:
                "hostler sends the command over ssh and watches until \(name) stops answering. Wake brings it back. Anyone using it now is cut off.")
        }
        return PowerConfirmation(
            machine: name, action: action, force: force, title: title, message: message,
            acknowledgement: force
                ? String(localized: "I understand that hostler cannot wake \(name) again") : nil,
            actionTitle: action.title,
            command: powerCommand(action, machine: name, force: force))
    }
}

// MARK: - Alert thresholds

/// What the "Change threshold" sheet of an alert edits (`machines.thresholds`): for a disk alert
/// that one disk's thresholds (how full, how little free space), for memory and CPU the
/// machine's percent. Built only for alerts that carry the threshold they crossed.
public struct ThresholdEdit: Identifiable, Equatable, Sendable {
    public var machine: String
    public var kind: AlertKind
    /// The disk of a disk alert.
    public var mount: String?
    /// The threshold now.
    public var percent: Int
    /// A disk's free-space limit now, in GB.
    public var freeGB: Double?
    /// What the last read saw: the disk's or memory's used share, or the CPU's load.
    public var currentPercent: Int?
    /// A disk's free space at the last read.
    public var currentFreeBytes: UInt64?
    /// The disk has thresholds of its own in machines.toml (so "use the machine's" applies).
    public var diskHasOwn: Bool

    public var id: String { "\(machine)|\(kind.rawValue)|\(mount ?? "")" }

    public init?(alert: MachineAlert, machine: MachineView) {
        guard let limit = alert.limit, alert.kind != .unreachable else { return nil }
        self.machine = machine.name
        kind = alert.kind
        mount = alert.mount
        percent = Int(limit.percent)
        freeGB = limit.freeBytes.map { Double($0) / 1e9 }
        let metrics = machine.metrics
        switch alert.kind {
        case .disk:
            guard let mount = alert.mount else { return nil }
            let disk = metrics?.disks.first { $0.mount == mount }
            currentPercent = disk.map { Int($0.usedPercent) }
            currentFreeBytes = disk?.freeBytes
            diskHasOwn = machine.thresholds.disks.contains { $0.mount == mount && $0.ownThresholds }
        case .memory:
            currentPercent = metrics?.memoryPercent.map(Int.init)
            currentFreeBytes = nil
            diskHasOwn = false
        case .cpu, .unreachable:
            currentPercent = metrics?.cpuPercent.map(Int.init)
            currentFreeBytes = nil
            diskHasOwn = false
        }
    }

    /// "Disk alert on mbp: /Volumes/Backup".
    public var title: String {
        switch kind {
        case .disk: String(localized: "Disk alert on \(machine): \(mount ?? "")")
        case .memory: String(localized: "Memory alert on \(machine)")
        case .cpu, .unreachable: String(localized: "CPU alert on \(machine)")
        }
    }

    /// How the alert works and what the last read saw.
    public var explanation: String {
        let now = currentPercent.map { "\($0)%" } ?? "?"
        switch kind {
        case .disk:
            let free = currentFreeBytes.map { MachineText.bytes($0) } ?? "?"
            return String(localized:
                "The disk alerts when it is at least this full and has less free space than this. Now it is \(now) full with \(free) free. The change applies to this disk only and is written to machines.toml.")
        case .memory:
            return String(localized:
                "Memory alerts when this share of it is used. Now \(now) is used. The change applies to \(machine) and is written to machines.toml.")
        case .cpu, .unreachable:
            return String(localized:
                "The CPU alerts when it is this busy for three reads in a row. Now it is \(now) busy. The change applies to \(machine) and is written to machines.toml.")
        }
    }

    /// Whether the last read would still alert with these values.
    public func wouldAlert(percent: Int, freeGB: Double?) -> Bool {
        guard let current = currentPercent else { return true }
        let full = current >= percent
        guard kind == .disk else { return full }
        guard let free = currentFreeBytes, let limit = freeGB ?? self.freeGB else { return full }
        return full && Double(free) < (limit * 1e9).rounded()
    }

    /// The smallest percent at which the last read no longer alerts (nil past 100).
    public var percentToClear: Int? {
        guard let current = currentPercent, current < 100 else { return nil }
        return current + 1
    }

    public static let percentRange = 1...100
    public static let freeGBRange = 0.0...100_000.0

    /// The values as `machines.thresholds` takes them; nil when one is out of range.
    public func request(percent: Int, freeGB: Double?) -> ThresholdsRequest? {
        guard Self.percentRange.contains(percent) else { return nil }
        let p = UInt8(percent)
        switch kind {
        case .disk:
            if let gb = freeGB, !Self.freeGBRange.contains(gb) { return nil }
            return ThresholdsRequest(machine: machine,
                                     diskFreeBytes: freeGB.map { UInt64(($0 * 1e9).rounded()) },
                                     diskPercent: p, mount: mount)
        case .memory:
            return ThresholdsRequest(machine: machine, memoryPercent: p)
        case .cpu, .unreachable:
            return ThresholdsRequest(machine: machine, cpuPercent: p)
        }
    }

    /// Back to the machine's thresholds for this disk.
    public var resetRequest: ThresholdsRequest {
        ThresholdsRequest(machine: machine, reset: true, mount: mount)
    }

    /// The CLI line that does the same.
    public func command(percent: Int, freeGB: Double?) -> String {
        var line = "hostler machines threshold \(machine)"
        switch kind {
        case .disk:
            line += " --disk \(shellQuoted(mount ?? ""))"
            line += " --disk-percent \(percent)"
            if let gb = freeGB, gb != self.freeGB {
                line += " --disk-free-gb \(Self.gbText(gb))"
            }
        case .memory: line += " --memory-percent \(percent)"
        case .cpu, .unreachable: line += " --cpu-percent \(percent)"
        }
        return line
    }

    /// "20", "2.5": GB as the CLI takes them.
    public static func gbText(_ gb: Double) -> String {
        gb.formatted(.number.precision(.fractionLength(0...3)).grouping(.never)
            .locale(Locale(identifier: "en_US_POSIX")))
    }
}

/// `hostler machines <action> <name>`, with `--force` when it is sent forced.
public func powerCommand(_ action: PowerAction, machine: String, force: Bool = false) -> String {
    "hostler machines \(action.rawValue) \(machine)" + (force ? " --force" : "")
}

/// `hostler machines refresh <name>`.
public func refreshCommand(machine: String?) -> String {
    machine.map { "hostler machines refresh \($0)" } ?? "hostler machines refresh"
}

/// The command that prints a commented `machines.toml` to start from.
public let machinesExampleCommand = "hostler machines config --example"

// MARK: - The actions

/// The Machines section's actions: a power action and a read now. A power action is sent with
/// `background: true`: the service answers once it has started the send, so a slow ssh never
/// holds the app's one connection; a failure then arrives as the machine's `last_power`
/// (`failed`) in the next `machines.changed`.
public struct MachinesActions: Sendable {
    public var client: HostlerClient

    public init(client: HostlerClient) {
        self.client = client
    }

    /// `machines.power`. `force` only after the person acknowledged `PowerConfirmation`'s
    /// warning.
    public func power(_ action: PowerAction, machine: String, force: Bool = false) async
        -> ActionFailure?
    {
        do throws(HostlerCallError) {
            _ = try await client.machinesPower(PowerRequest(machine: machine, action: action,
                                                            force: force, background: true))
            return nil
        } catch {
            return .app(HostlerAppError(call: error))
        }
    }

    /// The confirmed action as `PowerConfirmation` describes it.
    public func perform(_ confirmation: PowerConfirmation) async -> ActionFailure? {
        await power(confirmation.action, machine: confirmation.machine, force: confirmation.force)
    }

    /// `machines.thresholds`: writes the new thresholds to machines.toml; the alerts that no
    /// longer hold go at once (the change also arrives as `machines.changed`).
    public func setThresholds(_ request: ThresholdsRequest) async -> ActionFailure? {
        do throws(HostlerCallError) {
            _ = try await client.machinesThresholds(request)
            return nil
        } catch {
            return .app(HostlerAppError(call: error))
        }
    }

    /// `machines.main_disk`: the disk the list shows; `mount == nil`: the system disk again.
    public func setMainDisk(machine: String, mount: String?) async -> ActionFailure? {
        do throws(HostlerCallError) {
            _ = try await client.machinesMainDisk(MainDiskRequest(machine: machine, mount: mount))
            return nil
        } catch {
            return .app(HostlerAppError(call: error))
        }
    }

    /// `machines.refresh` without waiting: the new reads arrive as `machines.changed`.
    public func refresh(machine: String? = nil) async -> ActionFailure? {
        do throws(HostlerCallError) {
            _ = try await client.machinesRefresh(machine: machine, wait: false)
            return nil
        } catch {
            return .app(HostlerAppError(call: error))
        }
    }
}
