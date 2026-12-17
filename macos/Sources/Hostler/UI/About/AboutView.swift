import AppKit
import HostlerKit
import SwiftUI

/// The About window (plan P7d R3): versions, the memory the app, the service and this home's
/// ssh connections use (as Activity Monitor shows it), and the update check (R4). The figures
/// are read every 3 s while the window is visible; nothing runs while it is closed.
struct AboutView: View {
    let model: AppModel

    @State private var figures: MemoryFigures?
    @State private var checking = false
    @State private var checkError: HostlerAppError?
    /// The commands of the offer when Show Update Commands was pressed: an open sheet keeps
    /// them even if the connection drops meanwhile.
    @State private var shownCommands: String?

    private var store: HostlerStore? { model.store }
    private var state: ConnectionState { model.connection?.state ?? .connecting }
    private var isLive: Bool { store?.isLive ?? false }
    /// The current service run's status only (`HostlerStore.currentService`).
    private var status: ServiceStatus? {
        if case .live = state { return store?.currentService }
        return nil
    }

    /// `hostler …` commands spelled for the app's home.
    private var forHome: (String) -> String {
        AboutPresentation.forHome(model.connection?.location,
                                  environment: ProcessInfo.processInfo.environment, euid: geteuid())
    }

    var body: some View {
        let service = AboutPresentation.service(state: state, status: status, forHome: forHome)
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                Text(AboutPresentation.appLine(bundle: .main)).font(.headline)
                Text(service.line).foregroundStyle(.secondary).textSelection(.enabled)
                if let advice = service.advice {
                    Text(advice)
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            memory

            update

            Link(String(localized: "github.com/tapyard/hostler", table: "About"),
                 destination: URL(string: "https://github.com/tapyard/hostler")!)
        }
        .padding(20)
        .frame(width: 380, alignment: .leading)
        .sheet(isPresented: Binding(get: { shownCommands != nil },
                                    set: { if !$0 { shownCommands = nil } })) {
            UpdateCommandsSheet(commands: shownCommands ?? "")
        }
        .task(id: status?.pid) { await refreshMemory() }
    }

    // MARK: - Memory

    private var memory: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(String(localized: "Memory (as Activity Monitor shows it)", table: "About"))
                .font(.subheadline.weight(.semibold))
            Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 3) {
                ForEach(AboutPresentation.memoryRows(figures)) { row in
                    GridRow {
                        Text(row.title)
                        Text(row.value ?? "")
                            .monospacedDigit()
                            .gridColumnAlignment(.trailing)
                    }
                    .accessibilityElement(children: .combine)
                }
            }
            .font(.callout)
        }
    }

    /// Until the window closes (`.task` is cancelled with it), or the service's pid changes.
    private func refreshMemory() async {
        let memory = ProcessMemory(home: store?.home ?? "")
        let pid = status.map { Int32(clamping: $0.pid) }
        while !Task.isCancelled {
            let read = await Task.detached(priority: .utility) { memory.read(servicePid: pid) }.value
            // A read that outlived its window or its pid must not overwrite the next one.
            guard !Task.isCancelled else { return }
            figures = read
            do { try await Task.sleep(for: AboutPresentation.refreshInterval) } catch { return }
        }
    }

    // MARK: - Update (R4)

    /// The update state of the connected service run only: after a drop the model still holds
    /// the old run's, whose offer and executable may no longer be true.
    private var currentUpdate: UpdateStatus? { status == nil ? nil : store?.update }

    private var update: some View {
        VStack(alignment: .leading, spacing: 6) {
            // Not connected: the state is unknown, so no line rather than "not checked yet".
            if status != nil {
                Text(AboutPresentation.updateState(currentUpdate))
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let error = AboutPresentation.updateError(currentUpdate) {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ValueErrorLines(checkError)
            HStack {
                Button(String(localized: "Check Now", table: "About")) { checkNow() }
                    // Off (in Settings or forced): the service would skip the check.
                    .disabled(!isLive || checking || currentUpdate?.enabled != true)
                    .accessibilityLabel(String(localized: "Check for updates now", table: "About"))
                if let offer = AboutPresentation.updateOffer(currentUpdate, status: status,
                                                             homeDirectory: NSHomeDirectory(),
                                                             forHome: forHome) {
                    Button(String(localized: "Show Update Commands", table: "About")) {
                        shownCommands = offer
                    }
                }
                if checking {
                    ProgressView().controlSize(.small)
                        .accessibilityLabel(String(localized: "Checking for updates", table: "About"))
                }
            }
        }
    }

    private func checkNow() {
        guard let store else { return }
        checking = true
        checkError = nil
        Task {
            checkError = await store.checkForUpdatesNow()
            checking = false
        }
    }
}

/// The app menu's "About hostler" (`CommandGroup(replacing: .appInfo)`).
struct AboutCommands: Commands {
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(replacing: .appInfo) {
            Button(String(localized: "About hostler", table: "About")) {
                openWindow(id: WindowID.about)
            }
        }
    }
}
