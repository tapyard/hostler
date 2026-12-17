import Foundation
import HostlerKit
import Observation

/// Owns the services and the feature controllers, and routes the app's events to them
/// (the reference app's `App/AppModel.swift`, trimmed to what hostler has so far). `@Observable`
/// instead of `ObservableObject` (plan deviation 4).
@MainActor
@Observable
final class AppModel: PanelLifecycle {
    @ObservationIgnored let env: AppEnvironment
    @ObservationIgnored let dockIcon: DockIconCoordinator
    /// The connection to the service (Task 7); `nil` when the environment builds none.
    @ObservationIgnored let connection: ConnectionController?
    /// The store the connection feeds (Task 8), built with the connection; Task 9 wires the
    /// views and the status item to it.
    @ObservationIgnored let store: HostlerStore?

    /// The status item's image. `.offline` until the store (Task 8) derives it with
    /// `StatusItemAppearance.decide`; `start()` keeps it following the store (Task 9).
    var statusItemAppearance: StatusItemAppearance = .offline

    // Task 9: the values features and the app's settings.
    @ObservationIgnored let notifier: UserNotifier
    @ObservationIgnored let limit: ProofLimit
    @ObservationIgnored let gate: PersonGate
    @ObservationIgnored let unlock: UnlockController
    /// P7d (R2.1): the Secrets and Accounts sections' own unlock form, so nothing typed is
    /// shared with the popover's; `mainWindowClosed()` clears it.
    @ObservationIgnored let windowUnlock: UnlockController
    /// P7d (R2.6): the saved master password, shared by both unlock forms and the gate.
    @ObservationIgnored let touchID: TouchIDUnlock
    /// P7d: the Secrets section's sheets (R2.2b, R2.3a, R2.5a).
    @ObservationIgnored let recreate: RecreateController
    @ObservationIgnored let export: ExportController
    @ObservationIgnored let importer: ImportController
    /// Counts finished imports; the Accounts section re-reads when it moves (P-11).
    var importCount = 0
    @ObservationIgnored let requests: RequestsController
    @ObservationIgnored let reveal: RevealController
    @ObservationIgnored let loginItem: LoginItemSetting
    @ObservationIgnored let clipboard: ConcealedClipboard
    /// The section a notification click asked the window for (Task 10 navigates to it).
    var requestedSection: NotificationTarget?
    /// Opens the main window; set by the popover when it shows (a SwiftUI `openWindow` action
    /// is only reachable from a view).
    @ObservationIgnored var openMainWindow: (@MainActor () -> Void)?
    @ObservationIgnored var openAboutWindow: (@MainActor () -> Void)?
    var aboutRequested = false
    @ObservationIgnored private var tick: Task<Void, Never>?

    /// The app's status item and popover; `nil` in tests and before `start()`.
    @ObservationIgnored private(set) var statusItem: (any StatusItemHosting)?
    @ObservationIgnored private(set) var hasStarted = false
    @ObservationIgnored private(set) var hasShutDown = false

    init(env: AppEnvironment) {
        self.env = env
        dockIcon = DockIconCoordinator(policy: env.activationPolicy)
        let connection = env.connection.map { ConnectionController(environment: $0) }
        self.connection = connection
        let notifier = UserNotifier(center: env.notificationCenter, store: env.notificationSettings)
        self.notifier = notifier
        let store = connection.map {
            HostlerStore(client: $0.client, clock: env.clock, notifier: notifier,
                         settings: notifier.settings, home: $0.location?.home ?? "")
        }
        self.store = store
        connection?.sink = store
        notifier.onSettingsChange = { [weak store] in store?.notificationSettings = $0 }

        // Task 9: one client for the values features, the connection's (nothing connected
        // without one).
        let client = connection?.client ?? HostlerClient(transport: NoServiceTransport())
        let log = OSValuesLog()
        limit = ProofLimit(clock: env.clock)
        let touchID = TouchIDUnlock(keychain: env.keychain, home: store?.home ?? "",
                                    client: client, limit: limit, log: log,
                                    isLocked: { [weak store] in
                                        store?.isLive == true && store?.model.secrets?.state == .locked
                                    })
        self.touchID = touchID
        gate = PersonGate(client: client, clock: env.clock, limit: limit,
                          grant: { [weak connection] in connection?.grant }, log: log,
                          touchID: touchID)
        unlock = UnlockController(client: client, limit: limit, openPanel: env.openPanel, log: log,
                                  touchID: touchID)
        windowUnlock = UnlockController(client: client, limit: limit, openPanel: env.openPanel,
                                        log: log, touchID: touchID)
        recreate = RecreateController(client: client, openPanel: env.openPanel, touchID: touchID,
                                      log: log)
        export = ExportController(client: client, gate: gate, openPanel: env.openPanel,
                                  clock: env.clock, log: log)
        requests = RequestsController(client: client, gate: gate, log: log)
        clipboard = ConcealedClipboard(pasteboard: env.pasteboard, sleeper: env.sleeper)
        reveal = RevealController(gate: gate, clipboard: clipboard, sleeper: env.sleeper, log: log)
        loginItem = LoginItemSetting(item: env.loginItem, appURL: env.appURL)
        importer = ImportController(client: client, gate: gate, openPanel: env.openPanel, log: log)
        importer.onImported = { [weak self, weak store] in
            store?.refreshSecrets()
            self?.importCount += 1
        }
        notifier.onOpen = { [weak self] target in self?.open(target) }
    }

    /// What the banner's Start button runs (`ConnectionController.startService(with:)`); it
    /// is never called by a state change.
    var serviceStarter: any ServiceStarting {
        CLIServiceStarter(runner: env.commandRunner, workingDirectory: NSHomeDirectory())
    }

    /// Called once at launch (never while hosting tests: `AppDelegate`).
    func start() {
        hasStarted = true
        // The app's own status item: the scene graph deliberately shows none (the hidden
        // `MenuBarExtra` anchor only keeps launch window-free), so the panel is built here.
        if statusItem == nil, let makeStatusItem = env.makeStatusItem {
            statusItem = makeStatusItem(self)
        }
        connection?.start()
        touchID.refresh()
        // Task 9: notifications, the store's view of the world, the minute tick (P5-L9).
        notifier.start()
        followStore()
        if let store, tick == nil {
            let sleeper = env.sleeper
            tick = Task { [weak store] in
                while !Task.isCancelled {
                    do { try await sleeper.sleep(for: AppModel.tickInterval) } catch { return }
                    store?.tick()
                }
            }
        }
    }

    /// How often the store re-evaluates its time-based rules (a stuck task).
    static let tickInterval: Duration = .seconds(60)

    /// Before the app quits: the connection closes (the store hears its `dropped`), then the
    /// store's own work stops.
    func shutdown() async {
        // Synchronously, before the first suspension: nothing typed or shown outlives the
        // decision to quit (review t9-r1 R1-3).
        tick?.cancel()
        tick = nil
        unlock.reset()
        mainWindowClosed()
        requests.clearAll()
        gate.cancel()
        reveal.hide()
        clipboard.clearIfStillOurs()
        await connection?.stop()
        store?.shutdown()
        hasShutDown = true
    }

    // MARK: - The store (Task 9)

    /// Keeps the status item's image, the reveal and the request cards' fields following the
    /// store: re-armed on every change it reads (Observation).
    private func followStore() {
        guard let store else { return }
        let (appearance, lockState, pending, live, replaced) = withObservationTracking {
            (store.statusItemAppearance, store.model.secrets?.state,
             Set(RequestsController.cards(store.model).map(\.id)), store.isLive,
             store.model.secrets?.replacedFiles)
        } onChange: { [weak self] in
            Task { @MainActor in self?.followStore() }
        }
        if statusItemAppearance != appearance { statusItemAppearance = appearance }
        reveal.lockStateChanged(lockState)
        requests.prune(keeping: pending)
        lockStateSeen(lockState)
        // Only a live store: during a resync it names the new instance with the old state
        // (review T4-R1-1).
        if live {
            replacedSeen(replaced)
            touchID.follow(store)
        }
    }

    /// The lock state the store showed last.
    @ObservationIgnored private var knownLockState: LockState?

    /// Unlocked by any route (a form, Touch ID, the CLI, a replace, an import): nothing typed
    /// into an unlock form stays (review T4-R1-2).
    func lockStateSeen(_ state: LockState?) {
        if state == .unlocked, knownLockState != .unlocked {
            unlock.reset()
            windowUnlock.reset()
        }
        knownLockState = state
    }

    /// The replaced files the store listed last; `nil` before its first secrets status.
    @ObservationIgnored private var knownReplaced: Set<String>?

    /// The saved Touch ID password goes when `replaced_files` gains a path while the app runs
    /// (a replace by the CLI or another app opens a database it does not open; R2.6 (2)).
    func replacedSeen(_ replaced: [String]?) {
        guard let replaced else { return }
        let now = Set(replaced)
        if let known = knownReplaced, !now.isSubset(of: known) { touchID.databaseReplaced() }
        knownReplaced = now
    }

    /// The popover opened: a connection that is not live retries at once (P5-L12).
    func popoverOpened() {
        guard let connection else { return }
        if case .live = connection.state { return }
        connection.retryNow()
    }

    /// The popover closed (`StatusItemController`'s close path, Task 13 F-1): nothing typed in
    /// it stays (spec §9.6), its unlock form closes (unless the key-file chooser closed the
    /// popover on purpose), a gate it shows is cancelled, and a reveal it shows hides.
    func popoverClosed() {
        unlock.reset()
        if !choosingKeyFile { unlock.isFormOpen = false }
        requests.clearAll()
        gate.dismissed(.popover)
        reveal.dismissed(presenter: .popover)
    }

    /// Notification clicks can arrive before any view has supplied its window actions.
    func open(_ target: NotificationTarget) {
        switch target {
        case .popover:
            statusItem?.revealPanel()
        case .about:
            if let openAboutWindow {
                openAboutWindow()
            } else {
                aboutRequested = true
                statusItem?.revealPanel()
            }
        case .device, .queue, .machine, .secrets:
            requestedSection = target
            if windowRaiser.hasMainWindow {
                windowRaiser.raiseAll()
            } else if let openMainWindow {
                openMainWindow()
            } else {
                statusItem?.revealPanel()
            }
        }
    }

    // MARK: - Windows

    /// The main window closed: nothing typed in its forms and sheets stays (R2.1), and a gate
    /// it shows is cancelled.
    func mainWindowClosed() {
        windowUnlock.reset()
        touchID.cancelTurnOn()
        gate.dismissed(.window)
        gate.dismissed(.sheet)
        recreate.reset()
        export.reset()
        importer.reset()
    }

    /// The raiser the app was built with (tests: a fake).
    var windowRaiser: any WindowRaising { env.windowRaiser }

    /// The key-file chooser closes the popover (a click in the panel would anyway), then
    /// brings it back with the form still open (the reference app's `transcribeFile` pattern).
    func chooseKeyFile() async {
        choosingKeyFile = true
        closeMenuPanel()
        await unlock.chooseKeyFile()
        choosingKeyFile = false
        statusItem?.revealPanel()
    }

    /// The key-file chooser is up: the popover's close keeps the unlock form open.
    @ObservationIgnored private var choosingKeyFile = false

    /// Closes the popover, called by the panel's commands before they route to a window;
    /// a no-op when nothing is shown.
    func closeMenuPanel() {
        statusItem?.closePanel()
    }

    /// Opening the running app again (Finder, Spotlight, Launchpad, `open`): windows that were
    /// not in front come forward first; with none, or with them already in front, the popover
    /// opens — the way back to it when the status item is hidden (the reference app's
    /// `AppModel.reopen(wasActive:)`, R1-9).
    func reopen(wasActive: Bool) {
        if !wasActive, windowRaiser.hasEligibleWindows {
            windowRaiser.raiseAll()
        } else {
            statusItem?.revealPanel()
        }
    }
}

/// The values features' transport when the environment builds no connection (tests): every
/// call fails as not connected.
struct NoServiceTransport: HostlerTransport {
    func call(_ request: Request, timeout: Duration) async throws(HostlerCallError) -> Data {
        throw .notConnected
    }

    func callSensitive(_ request: Request, timeout: Duration) async throws(HostlerCallError)
        -> SensitiveData
    {
        throw .notConnected
    }
}
