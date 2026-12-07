import HostlerKit
import SwiftUI

/// Machines (P7): the person's other computers from `machines.toml`, in a sortable table in the
/// style of All Devices — the state, CPU, memory, the fullest disk, disk I/O, uptime or when an
/// offline one was last seen, and its alerts — with the power actions in each row's menu and
/// the detail one click away. Without `machines.toml` it says where to create it.
struct MachinesView: View {
    let store: HostlerStore
    let actions: MachinesActions
    @Binding var selectedMachine: String?

    /// Empty until a person clicks a header: the table then keeps the file's order.
    @State private var sortOrder: [KeyPathComparator<MachineRow>] = []
    @State private var path: [String] = []
    @State private var power = PowerFlow()

    var body: some View {
        NavigationStack(path: $path) {
            TimelineView(.periodic(from: .now, by: 30)) { context in
                content(nowMs: Self.ms(context.date))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .navigationTitle("Machines")
            .navigationSubtitle(subtitle)
            .navigationDestination(for: String.self) { name in
                MachineDetailView(name: name, store: store, actions: actions)
            }
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button {
                        power.refresh(nil, actions: actions)
                    } label: {
                        WindowIcon.refresh.image
                    }
                    .help(String(localized:
                        "Read every machine now — \(refreshCommand(machine: nil))"))
                    .accessibilityLabel("Read every machine now")
                    .disabled(snapshot?.configured != true)
                }
            }
            .powerFlow(power, actions: actions)
        }
    }

    // MARK: The data

    private var snapshot: MachinesSnapshot? { store.model.machines }

    private var subtitle: String {
        guard let snapshot, snapshot.configured, !snapshot.machines.isEmpty else { return "" }
        return MachineCounts(snapshot.machines).text
    }

    private func rows(nowMs: Int64) -> [MachineRow] {
        machineRows(snapshot, nowMs: nowMs).sorted(using: sortOrder)
    }

    static func ms(_ date: Date) -> Int64 { Int64((date.timeIntervalSince1970 * 1000).rounded()) }

    // MARK: The content

    @ViewBuilder
    private func content(nowMs: Int64) -> some View {
        VStack(spacing: 0) {
            if let error = snapshot?.configError {
                ConfigErrorBar(error: error, path: snapshot?.configPath ?? "")
            }
            switch MachinesPage(snapshot) {
            case .reading:
                ReadingView(state: SnapshotState(hasSnapshot: false, syncState: store.syncState))
            case .notConfigured(let path):
                MachinesEmptyState(
                    title: String(localized: "No machines yet"),
                    text: String(localized:
                        "List your other computers in \(path). hostler then reads them over ssh and can wake, sleep and reboot them."),
                    command: machinesExampleCommand,
                    commandNote: String(localized: "prints a commented file to start from"))
            case .empty(let path):
                MachinesEmptyState(
                    title: String(localized: "No machines"),
                    text: String(localized: "\(path) lists no machine."),
                    command: machinesExampleCommand,
                    commandNote: String(localized: "prints a commented file to start from"))
            case .machines:
                table(rows(nowMs: nowMs))
            }
        }
    }

    private func table(_ rows: [MachineRow]) -> some View {
        Table(rows, selection: $selectedMachine, sortOrder: $sortOrder) {
            TableColumn("Machine", value: \.nameSortKey) { row in
                MachineNameCell(row: row)
            }
            .width(min: 130, ideal: 160, max: .infinity)

            TableColumn("Group", value: \.groupSortKey) { row in
                Text(row.group ?? "—")
                    .font(.callout)
                    .foregroundStyle(row.group == nil ? .tertiary : .primary)
                    .lineLimit(1)
            }
            .width(min: 40, ideal: 56)

            TableColumn("State", value: \.stateSortRank) { row in
                HStack(spacing: 6) {
                    MachineStateCell(status: row.status)
                    AlertBadge(alerts: row.alerts)
                }
            }
            .width(min: 90, ideal: 112)

            TableColumn("CPU", value: \.cpuSortKey) { row in
                MetricCell(text: row.cpuText, percent: row.cpuPercent)
            }
            .width(min: 36, ideal: 44)

            TableColumn("Memory", value: \.memorySortKey) { row in
                MetricCell(text: row.memoryText, percent: row.memoryPercent)
            }
            .width(min: 76, ideal: 108)

            TableColumn("Disk", value: \.diskSortKey) { row in
                MetricCell(text: row.diskText, percent: row.diskPercent)
                    .help(row.diskMount ?? "")
            }
            .width(min: 90, ideal: 138)

            TableColumn("Disk I/O", value: \.ioSortKey) { row in
                MetricCell(text: row.ioText, percent: nil)
            }
            .width(min: 44, ideal: 60)

            TableColumn("Uptime", value: \.uptimeSortKey) { row in
                Text(row.uptimeText ?? "—")
                    .font(.callout)
                    .monospacedDigit()
                    .foregroundStyle(row.uptimeText == nil || row.status.phase != .online
                                     ? .secondary : .primary)
                    .lineLimit(1)
            }
            .width(min: 50, ideal: 70)

            TableColumn("") { row in
                HStack(spacing: 2) {
                    Button {
                        open(row.name)
                    } label: {
                        WindowIcon.chevron.image
                            .font(.caption)
                    }
                    .buttonStyle(.plain)
                    .help("Open the machine")
                    .accessibilityLabel("Open \(row.name)")
                    .accessibilityIdentifier("machine.open.\(row.id)")
                    Menu {
                        MachineMenuItems(machine: row.machine, open: { open(row.name) },
                                         refresh: { power.refresh(row.name, actions: actions) },
                                         power: { power.ask($0, row.machine, actions: actions) })
                    } label: {
                        WindowIcon.ellipsis.image
                    }
                    .menuStyle(.borderlessButton)
                    .menuIndicator(.hidden)
                    .fixedSize()
                    .accessibilityLabel("Actions for \(row.name)")
                    .accessibilityIdentifier("machine.menu.\(row.id)")
                }
            }
            .width(50)
        }
        .tableStyle(.inset(alternatesRowBackgrounds: false))
        .contextMenu(forSelectionType: String.self) { names in
            if let name = names.first,
               let machine = snapshot?.machines.first(where: { $0.name == name }) {
                MachineMenuItems(machine: machine, open: { open(name) },
                                 refresh: { power.refresh(name, actions: actions) },
                                 power: { power.ask($0, machine, actions: actions) })
            }
        } primaryAction: { names in
            if let name = names.first { open(name) }
        }
        .accessibilityLabel("Machines")
    }

    private func open(_ name: String) {
        selectedMachine = name
        path.append(name)
    }
}

// MARK: - Cells

/// The Machine column: the OS's icon, the name, and "title · OS · host" under it.
struct MachineNameCell: View {
    var row: MachineRow

    var body: some View {
        HStack(spacing: 8) {
            WindowIcon.machine(row.machine.os).image
                .font(.title3)
                .foregroundStyle(row.status.phase == .online ? AnyShapeStyle(.primary)
                                                             : AnyShapeStyle(.secondary))
                .frame(width: 22)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                Text(row.name)
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text(row.subtitle)
                    .secondaryCaption()
            }
            Spacer(minLength: 0)
        }
        .contentShape(Rectangle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(row.name), \(row.subtitle), \(row.status.text)")
        .accessibilityHint("Opens the machine")
        .accessibilityIdentifier("machine.\(row.id)")
    }
}

/// The State column: a dot and "online" / "offline" / "rebooting" / "not read yet".
struct MachineStateCell: View {
    var status: MachineStatus

    var body: some View {
        HStack(spacing: 6) {
            StatusDot(color: status.color)
            Text(status.text)
                .font(.callout)
                .lineLimit(1)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(status.text)
    }
}

extension MachineStatus {
    var color: Color {
        switch phase {
        case .online: .green
        case .changing: .yellow
        case .unknown: .secondary
        case .offline: isProblem ? .red : .gray
        }
    }
}

/// A percentage or a size, orange from 90 % (the service's default thresholds) and "—" without
/// a live read.
struct MetricCell: View {
    var text: String?
    var percent: Int?

    var body: some View {
        Text(text ?? "—")
            .font(.callout)
            .monospacedDigit()
            .foregroundStyle(style)
            .lineLimit(1)
    }

    private var style: AnyShapeStyle {
        guard text != nil else { return AnyShapeStyle(.tertiary) }
        if let percent, percent >= 90 { return AnyShapeStyle(.orange) }
        return AnyShapeStyle(.primary)
    }
}

/// A machine's alerts beside its state: a warning sign with the count; the messages in the
/// tooltip.
struct AlertBadge: View {
    var alerts: [MachineAlert]

    var body: some View {
        if !alerts.isEmpty {
            HStack(spacing: 3) {
                WindowIcon.warning.image
                    .foregroundStyle(.orange)
                    .accessibilityHidden(true)
                Text("\(alerts.count)")
                    .font(.callout)
                    .monospacedDigit()
            }
            .help(alerts.map(\.message).joined(separator: "\n"))
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(alerts.map(\.message).joined(separator: ", "))
        }
    }
}

/// The bar over the table when `machines.toml` cannot be read: the machines of its last good
/// read stay listed.
struct ConfigErrorBar: View {
    var error: String
    var path: String

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            WindowIcon.warning.image
                .foregroundStyle(.orange)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text("machines.toml cannot be read; the machines of its last good read stay.")
                    .font(.callout.weight(.medium))
                Text(error)
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 8)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .background(.thinMaterial)
        .overlay(alignment: .bottom) { Divider() }
        .help(path)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("machines.configError")
    }
}

/// No machines: what to do, and the command that prints a start.
struct MachinesEmptyState: View {
    var title: String
    var text: String
    var command: String
    var commandNote: String

    var body: some View {
        VStack(spacing: 8) {
            WindowIcon.machines.image
                .font(.system(size: 36, weight: .light))
                .foregroundStyle(.tertiary)
            Text(title)
                .font(.headline)
            Text(text)
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .textSelection(.enabled)
                .frame(maxWidth: 420)
            HStack(spacing: 6) {
                Text(command)
                    .font(.system(.callout, design: .monospaced))
                    .textSelection(.enabled)
                Text(commandNote)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            .padding(.top, 4)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("machines.empty")
    }
}

// MARK: - The actions

/// A machine's menu items: open, read now, and the power actions it offers (only those).
struct MachineMenuItems: View {
    var machine: MachineView
    var open: (() -> Void)?
    var refresh: () -> Void
    var power: (PowerAction) -> Void

    var body: some View {
        if let open {
            Button("Open Machine", action: open)
                .accessibilityLabel("Open \(machine.name)")
        }
        Button("Read Now", action: refresh)
            .help(refreshCommand(machine: machine.name))
        let offered = machine.offeredActions
        if !offered.isEmpty {
            Divider()
            ForEach(offered, id: \.self) { action in
                Button {
                    power(action)
                } label: {
                    Label {
                        Text(action == .wake ? action.title : String(localized: "\(action.title)…"))
                    } icon: {
                        Image(systemName: action.symbol)
                    }
                }
                .help(powerCommand(action, machine: machine.name))
                .accessibilityIdentifier("machine.power.\(action.rawValue).\(machine.name)")
            }
        }
    }
}

/// A view's power actions: the confirmation it shows and the last failure. Wake and Read Now
/// are sent at once; every other action waits for `PowerConfirmationSheet`.
@MainActor
@Observable
final class PowerFlow {
    var confirmation: PowerConfirmation?
    var failure: ActionFailure?

    func ask(_ action: PowerAction, _ machine: MachineView, actions: MachinesActions) {
        if let confirmation = PowerConfirmation.of(action, machine: machine) {
            self.confirmation = confirmation
        } else {
            send { await actions.power(action, machine: machine.name) }
        }
    }

    func refresh(_ machine: String?, actions: MachinesActions) {
        send { await actions.refresh(machine: machine) }
    }

    private func send(_ body: @escaping @MainActor () async -> ActionFailure?) {
        Task { @MainActor [weak self] in
            if let failure = await body() { self?.failure = failure }
        }
    }
}

extension View {
    /// The confirmation sheet and the failure alert of a `PowerFlow`.
    func powerFlow(_ flow: PowerFlow, actions: MachinesActions) -> some View {
        @Bindable var flow = flow
        return sheet(item: $flow.confirmation) { confirmation in
            PowerConfirmationSheet(confirmation: confirmation, actions: actions)
        }
        .actionFailureAlert($flow.failure)
    }
}
