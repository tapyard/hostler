import Charts
import HostlerKit
import SwiftUI

/// A machine's detail (P7, `hostler machines show`): a header with its state and the power
/// actions it offers, then collapsible grouped sections for its system, disks, alerts, power
/// and the history of its last reads.
struct MachineDetailView: View {
    let name: String
    let store: HostlerStore
    let actions: MachinesActions

    @State private var expanded: Set<String> = ["system", "disks", "alerts", "power", "history"]
    @State private var power = PowerFlow()
    @State private var threshold: ThresholdEdit?
    /// A switch or the picker the service refused.
    @State private var diskFailure: ActionFailure?
    /// A disk change being sent: the switches and the picker wait for its answer.
    @State private var diskBusy = false

    private var machine: MachineView? {
        store.model.machines?.machines.first { $0.name == name }
    }

    var body: some View {
        TimelineView(.periodic(from: .now, by: 30)) { context in
            let nowMs = MachinesView.ms(context.date)
            ScrollView {
                if let machine {
                    VStack(alignment: .leading, spacing: 18) {
                        header(machine, nowMs: nowMs)
                        system(machine, nowMs: nowMs)
                        disks(machine)
                        alerts(machine)
                        powerSection(machine, nowMs: nowMs)
                        history(machine)
                    }
                    .padding(16)
                    .frame(maxWidth: .infinity, alignment: .leading)
                } else if store.model.machines == nil {
                    ReadingView(state: SnapshotState(hasSnapshot: false, syncState: store.syncState))
                } else {
                    EmptyLine(text: String(localized: "This machine is no longer in machines.toml."))
                        .padding(16)
                }
            }
        }
        .navigationTitle(name)
        .navigationSubtitle(machine?.subtitle ?? "")
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Button {
                    power.refresh(name, actions: actions)
                } label: {
                    WindowIcon.refresh.image
                }
                .help(String(localized: "Read this machine now — \(refreshCommand(machine: name))"))
                .accessibilityLabel("Read this machine now")
                .disabled(machine == nil)
            }
        }
        .powerFlow(power, actions: actions)
        .sheet(item: $threshold) { edit in
            ThresholdSheet(edit: edit, actions: actions)
        }
        .actionFailureAlert($diskFailure)
    }

    // MARK: The header

    private func header(_ machine: MachineView, nowMs: Int64) -> some View {
        HStack(alignment: .top, spacing: 12) {
            WindowIcon.machine(machine.os).image
                .font(.system(size: 30, weight: .regular))
                .foregroundStyle(machine.state == .online ? AnyShapeStyle(.primary)
                                                          : AnyShapeStyle(.secondary))
                .frame(width: 34)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Text(machine.name)
                        .font(.title2.weight(.semibold))
                        .textSelection(.enabled)
                    if let title = machine.title {
                        Text(title)
                            .font(.title3)
                            .foregroundStyle(.secondary)
                    }
                }
                Text(machine.os.title + " · " + machine.host)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                HStack(spacing: 10) {
                    MachineStateCell(status: MachineStatus.of(machine))
                    if let group = machine.group {
                        Text(group).secondaryCaption()
                    }
                    if machine.alwaysOn {
                        Text("always on").secondaryCaption()
                    }
                    if machine.state != .online, let seen = machine.lastSeenMs {
                        Text(MachineText.seen(seen, nowMs: nowMs)).secondaryCaption()
                    }
                }
            }
            Spacer(minLength: 8)
            headerActions(machine)
        }
    }

    @ViewBuilder
    private func headerActions(_ machine: MachineView) -> some View {
        let offered = machine.offeredActions
        HStack(spacing: 8) {
            if offered.contains(.wake), machine.state != .online {
                Button {
                    power.ask(.wake, machine, actions: actions)
                } label: {
                    Label { Text(PowerAction.wake.title) } icon: {
                        Image(systemName: PowerAction.wake.symbol)
                    }
                }
                .help(powerCommand(.wake, machine: machine.name))
                .accessibilityIdentifier("machine.wake")
            }
            if !offered.isEmpty {
                Menu {
                    ForEach(offered, id: \.self) { action in
                        Button(action == .wake ? action.title
                               : String(localized: "\(action.title)…")) {
                            power.ask(action, machine, actions: actions)
                        }
                        .help(powerCommand(action, machine: machine.name))
                    }
                } label: {
                    Label { Text("Power") } icon: { Image(systemName: "power") }
                }
                .fixedSize()
                .accessibilityLabel("Power actions for \(machine.name)")
                .accessibilityIdentifier("machine.power.menu")
            }
        }
    }

    // MARK: System

    private func system(_ machine: MachineView, nowMs: Int64) -> some View {
        let facts = MachineFacts.of(machine, nowMs: nowMs)
        let stale = machine.state != .online && machine.metrics != nil
        return GroupedSection(
            title: String(localized: "System"), isExpanded: expandedBinding("system"),
            trailing: stale ? AnyView(Text("last read before it went offline").secondaryCaption())
                            : nil) {
            VStack(alignment: .leading, spacing: 6) {
                if let error = machine.probeError {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        WindowIcon.error.image
                            .foregroundStyle(.red)
                            .accessibilityHidden(true)
                        Text(error)
                            .font(.callout)
                            .textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .accessibilityElement(children: .combine)
                }
                FactRow(label: String(localized: "Host"), value: machine.host)
                if let system = facts.system {
                    FactRow(label: String(localized: "System"), value: system)
                }
                if let uptime = facts.uptime {
                    FactRow(label: String(localized: "Uptime"), value: uptime, symbol: .clock)
                }
                if let cpu = facts.cpu {
                    FactRow(label: String(localized: "CPU"), value: cpu)
                }
                if let load = facts.load {
                    FactRow(label: String(localized: "Load"), value: load)
                }
                if let memory = facts.memory {
                    FactRow(label: String(localized: "Memory"), value: memory)
                }
                if let swap = facts.swap {
                    FactRow(label: String(localized: "Swap"), value: swap)
                }
                if let io = facts.diskIO {
                    FactRow(label: String(localized: "Disk I/O"), value: io)
                }
                FactRow(label: String(localized: "Read"),
                        value: facts.read ?? String(localized: "not read yet"))
            }
        }
    }

    // MARK: Disks

    private func disks(_ machine: MachineView) -> some View {
        let rows = diskRows(machine.metrics, mainDisk: machine.mainDisk)
        return GroupedSection(title: String(localized: "Disks"), count: rows.count,
                              isExpanded: expandedBinding("disks")) {
            VStack(alignment: .leading, spacing: 10) {
                mainDiskPicker(machine)
                if rows.isEmpty {
                    EmptyLine(text: String(localized: "No disk read yet."))
                } else {
                    ForEach(rows) { disk in
                        diskRow(disk, machine: machine)
                    }
                }
            }
        }
    }

    private func mainDiskPicker(_ machine: MachineView) -> some View {
        let selection = Binding<String>(
            get: { machine.mainDiskSetting ?? "" },
            set: { id in
                let mount = id.isEmpty ? nil : id
                guard mount != machine.mainDiskSetting else { return }
                sendDiskChange { await actions.setMainDisk(machine: machine.name, mount: mount) }
            })
        return VStack(alignment: .leading, spacing: 3) {
            Picker(String(localized: "Main disk"), selection: selection) {
                ForEach(mainDiskOptions(machine)) { option in
                    Text(option.title).tag(option.id)
                }
            }
            .fixedSize()
            .disabled(diskBusy)
            .help(mainDiskCommand(machine: machine.name))
            .accessibilityIdentifier("machine.mainDisk")
            Text(mainDiskCaption)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func diskRow(_ disk: DiskRow, machine: MachineView) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                HStack(spacing: 6) {
                    Text(disk.mount)
                        .font(.system(.callout, design: .monospaced))
                        .lineLimit(1)
                        .truncationMode(.middle)
                    ForEach(disk.marks, id: \.self) { mark in
                        Text(mark)
                            .font(.caption2.weight(.medium))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(.quaternary, in: Capsule())
                    }
                    Spacer(minLength: 8)
                    Text(disk.text)
                        .secondaryCaption()
                        .monospacedDigit()
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(disk.accessibilityText)
                Toggle(String(localized: "Alerts"), isOn: Binding(
                    get: { disk.alerts },
                    set: { on in
                        sendDiskChange {
                            await actions.setThresholds(disk.alertRequest(machine: machine.name, on: on))
                        }
                    }))
                    .toggleStyle(.switch)
                    .controlSize(.mini)
                    .disabled(diskBusy)
                    .help(disk.alertCommand(machine: machine.name, on: !disk.alerts))
                    .accessibilityLabel("Alerts for \(disk.mount)")
                    .accessibilityIdentifier("disk.alerts.\(disk.mount)")
            }
            ProgressView(value: disk.fraction)
                .progressViewStyle(.linear)
                .tint(disk.usedPercent >= 90 ? .red : .accentColor)
                .accessibilityHidden(true)
        }
        // `.contain`, not `.ignore`: the Alerts switch stays reachable (P-20).
        .accessibilityElement(children: .contain)
    }

    /// Sends a switch's or the picker's change; a refusal shows as an alert. The new state
    /// arrives with the answer's `machines.changed`.
    private func sendDiskChange(_ send: @escaping @MainActor () async -> ActionFailure?) {
        diskBusy = true
        Task { @MainActor in
            diskFailure = await send()
            diskBusy = false
        }
    }

    // MARK: Alerts

    private func alerts(_ machine: MachineView) -> some View {
        GroupedSection(title: String(localized: "Alerts"), count: machine.alerts.count,
                       isExpanded: expandedBinding("alerts")) {
            if machine.alerts.isEmpty {
                EmptyLine(text: String(localized: "No alerts."))
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(machine.alerts.enumerated()), id: \.offset) { _, alert in
                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            WindowIcon.warning.image
                                .foregroundStyle(.orange)
                                .accessibilityHidden(true)
                            Text(alert.kind.title)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .frame(width: 90, alignment: .leading)
                            Text(alert.message)
                                .font(.callout)
                                .textSelection(.enabled)
                            Spacer(minLength: 0)
                            if let edit = ThresholdEdit(alert: alert, machine: machine) {
                                Button(String(localized: "Change Threshold…")) {
                                    threshold = edit
                                }
                                .controlSize(.small)
                                .help(String(localized: "When this alert fires — hostler machines threshold \(machine.name)"))
                                .accessibilityIdentifier("alert.threshold")
                            }
                        }
                        .accessibilityElement(children: .contain)
                    }
                }
            }
        }
    }

    // MARK: Power

    private func powerSection(_ machine: MachineView, nowMs: Int64) -> some View {
        GroupedSection(title: String(localized: "Power"), isExpanded: expandedBinding("power")) {
            VStack(alignment: .leading, spacing: 6) {
                FactRow(label: String(localized: "Actions"),
                        value: machine.offeredActions.isEmpty ? String(localized: "none")
                            : machine.offeredActions.map(\.title).joined(separator: ", "))
                if !machine.actions.contains(.wake), machine.offeredActions.contains(where: \.turnsOff) {
                    Text("No wake method: hostler cannot bring this machine back once it is off.")
                        .secondaryCaption()
                        .lineLimit(2)
                }
                if let pending = machine.pending {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text(pendingText(pending, nowMs: nowMs))
                            .font(.callout)
                    }
                    .accessibilityElement(children: .combine)
                }
                if let record = machine.lastPower {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Image(systemName: record.result == .done ? WindowIcon.checkmark.rawValue
                              : WindowIcon.warning.rawValue)
                            .foregroundStyle(record.result == .done ? .green : .orange)
                            .accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(powerRecordText(record, nowMs: nowMs))
                                .font(.callout)
                            Text(record.message)
                                .secondaryCaption()
                                .lineLimit(3)
                                .textSelection(.enabled)
                        }
                    }
                    .accessibilityElement(children: .combine)
                } else if machine.pending == nil {
                    EmptyLine(text: String(localized: "No power action since the service started."))
                }
            }
        }
    }

    // MARK: History

    private func history(_ machine: MachineView) -> some View {
        GroupedSection(title: String(localized: "History"), count: machine.history.count,
                       isExpanded: expandedBinding("history")) {
            if machine.history.isEmpty {
                EmptyLine(text: String(localized: "No reads yet."))
            } else if !machine.history.contains(where: \.online) {
                EmptyLine(text: String(localized: "It did not answer in these reads."))
            } else {
                HStack(alignment: .top, spacing: 14) {
                    ForEach(HistorySeries.allCases) { series in
                        HistoryChart(series: series, points: series.points(machine.history))
                    }
                }
            }
        }
    }

    private func expandedBinding(_ key: String) -> Binding<Bool> {
        Binding(get: { expanded.contains(key) },
                set: { isOn in
                    if isOn { expanded.insert(key) } else { expanded.remove(key) }
                })
    }
}

/// One small chart of a history series: a 2 pt line on a fixed 0–100 % scale (so the three
/// charts compare), the latest value in the title, and the value under the pointer.
struct HistoryChart: View {
    var series: HistorySeries
    var points: [HistoryPoint]

    @State private var hovered: HistoryPoint?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Text(series.title)
                    .font(.caption.weight(.medium))
                Spacer(minLength: 4)
                Text(caption)
                    .font(.caption)
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
            }
            if points.isEmpty {
                Text("—")
                    .foregroundStyle(.tertiary)
                    .frame(maxWidth: .infinity, minHeight: 64)
            } else {
                Chart {
                    ForEach(points) { point in
                        LineMark(x: .value("Time", point.date),
                                 y: .value(series.title, point.percent))
                            .lineStyle(StrokeStyle(lineWidth: 2, lineCap: .round))
                            .foregroundStyle(Color.accentColor)
                    }
                    if let hovered {
                        RuleMark(x: .value("Time", hovered.date))
                            .foregroundStyle(Color.secondary.opacity(0.4))
                        PointMark(x: .value("Time", hovered.date),
                                  y: .value(series.title, hovered.percent))
                            .symbolSize(40)
                            .foregroundStyle(Color.accentColor)
                    }
                }
                .chartYScale(domain: 0...100)
                .chartYAxis {
                    AxisMarks(position: .leading, values: [0, 50, 100]) { value in
                        AxisGridLine().foregroundStyle(Color.secondary.opacity(0.2))
                        AxisValueLabel {
                            if let percent = value.as(Int.self) {
                                Text(String(percent) + "%").font(.caption2)
                            }
                        }
                    }
                }
                .chartXAxis {
                    AxisMarks(values: .automatic(desiredCount: 3)) { _ in
                        AxisValueLabel(format: .dateTime.hour().minute())
                            .font(.caption2)
                    }
                }
                .chartOverlay { proxy in
                    GeometryReader { geometry in
                        Rectangle().fill(.clear).contentShape(Rectangle())
                            .onContinuousHover { phase in
                                switch phase {
                                case .active(let location):
                                    hovered = nearest(to: location, proxy: proxy, geometry: geometry)
                                case .ended:
                                    hovered = nil
                                }
                            }
                    }
                }
                .frame(height: 64)
                .padding(.top, 6)
            }
        }
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(series.title): \(caption)")
    }

    /// The latest value, or the one under the pointer with its time.
    private var caption: String {
        if let hovered {
            return "\(hovered.percent)% · \(hovered.date.formatted(date: .omitted, time: .shortened))"
        }
        return points.last.map { "\($0.percent)%" } ?? "—"
    }

    private func nearest(to location: CGPoint, proxy: ChartProxy,
                         geometry: GeometryProxy) -> HistoryPoint? {
        guard let anchor = proxy.plotFrame else { return nil }
        let x = location.x - geometry[anchor].origin.x
        guard let date: Date = proxy.value(atX: x) else { return nil }
        return points.min { abs($0.date.timeIntervalSince(date)) < abs($1.date.timeIntervalSince(date)) }
    }
}
