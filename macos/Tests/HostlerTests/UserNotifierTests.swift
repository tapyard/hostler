import Foundation
import HostlerKit
import Testing
import UserNotifications
@testable import Hostler

/// Notifications (spec §9.4; P5-L5): authorization is asked on the first enabled kind; a
/// thrown `requestAuthorization`, a prompt left unanswered and a denial are normal states;
/// nothing is posted (or queued) unless allowed and the kind is on; a click opens its target.
@Suite(.timeLimit(.minutes(1))) @MainActor struct UserNotifierTests {
    static let note = AppNotification(kind: .request, id: "s-1", title: "API_KEY requested",
                                      body: "app", target: .popover)

    func eventually(_ what: String, _ condition: @MainActor () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(10)
        while !condition() {
            if Date() > deadline { Issue.record("timed out: \(what)"); return }
            try await Task.sleep(for: .milliseconds(2))
        }
    }

    @Test func itAsksAtStartWhenAKindIsOnAndPostsOnceAllowed() async throws {
        let center = FakeNotificationCenter(authorized: nil)
        let notifier = UserNotifier(center: center, store: MemoryNotificationSettings())
        notifier.post(Self.note)
        #expect(center.added.isEmpty)
        notifier.start()
        #expect(center.activated == 1)
        try await eventually("allowed") { notifier.permission == .allowed }
        #expect(center.asked == 1)
        notifier.post(Self.note)
        try await eventually("posted") { center.added == [Self.note] }
    }

    @Test func withEveryKindOffItDoesNotAskUntilOneIsTurnedOn() async throws {
        var off = NotificationSettings()
        off.newDevice = false
        off.request = false
        off.stuckTask = false
        off.seizure = false
        off.machineAlert = false
        off.updateAvailable = false
        off.databaseReplaced = false
        let center = FakeNotificationCenter(authorized: nil)
        let store = MemoryNotificationSettings(off)
        let notifier = UserNotifier(center: center, store: store)
        notifier.start()
        try await eventually("read") { notifier.permission == .notAsked }
        #expect(center.asked == 0)
        notifier.settings.request = true
        #expect(store.stored.request)
        try await eventually("allowed") { notifier.permission == .allowed }
        #expect(center.asked == 1)
    }

    @Test func aThrownAuthorizationIsShownAsRefusedAndNothingPosts() async throws {
        let center = FakeNotificationCenter(authorized: nil)
        center.answer = .failure(NSError(domain: "UNErrorDomain", code: 1))
        let notifier = UserNotifier(center: center, store: MemoryNotificationSettings())
        notifier.start()
        try await eventually("refused") { notifier.permission == .refused(domain: "UNErrorDomain", code: 1) }
        #expect(notifier.permission.settingsText == "macOS refused notifications for this build (UNErrorDomain 1).")
        notifier.post(Self.note)
        try await Task.sleep(for: .milliseconds(20))
        #expect(center.added.isEmpty)
        // A later read does not turn the refusal into "not asked" and ask again.
        notifier.refresh(askIfNeeded: true)
        try await Task.sleep(for: .milliseconds(20))
        #expect(center.asked == 1)
    }

    @Test func aPromptLeftUnansweredIsWaitingAndNothingIsQueuedOrRetried() async throws {
        let center = FakeNotificationCenter(authorized: nil)
        center.answer = nil
        let notifier = UserNotifier(center: center, store: MemoryNotificationSettings())
        notifier.start()
        try await eventually("waiting") { notifier.permission == .waiting }
        #expect(notifier.permission.settingsText == "Waiting for your answer in the macOS prompt.")
        notifier.post(Self.note)
        notifier.refresh(askIfNeeded: true)
        notifier.settings.seizure = false
        notifier.settings.seizure = true
        try await Task.sleep(for: .milliseconds(20))
        #expect(center.asked == 1)
        #expect(center.added.isEmpty)
    }

    @Test func deniedSaysWhereToAllowIt() async throws {
        let center = FakeNotificationCenter(authorized: false)
        let notifier = UserNotifier(center: center, store: MemoryNotificationSettings())
        notifier.start()
        try await eventually("denied") { notifier.permission == .denied }
        #expect(center.asked == 0)
        #expect(notifier.permission.settingsText?.contains("System Settings") == true)
    }

    @Test func aKindTurnedOffIsNotPosted() async throws {
        let center = FakeNotificationCenter(authorized: true)
        let notifier = UserNotifier(center: center, store: MemoryNotificationSettings())
        notifier.start()
        try await eventually("allowed") { notifier.permission == .allowed }
        notifier.settings.request = false
        notifier.post(Self.note)
        try await Task.sleep(for: .milliseconds(20))
        #expect(center.added.isEmpty)
    }

    @Test func aClickOpensItsTarget() {
        let center = FakeNotificationCenter()
        let notifier = UserNotifier(center: center, store: MemoryNotificationSettings())
        var opened: [NotificationTarget] = []
        notifier.onOpen = { opened.append($0) }
        center.onTap?(.queue)
        #expect(opened == [.queue])
    }

    @Test func theTargetSurvivesTheUserInfo() {
        for target in [NotificationTarget.popover, .queue, .device(ResourceId(rawValue: "android:R5")),
                       .machine("desktop"), .secrets, .about] {
            #expect(NotificationTargetCoding.decode(NotificationTargetCoding.encode(target)) == target)
        }
        #expect(NotificationTargetCoding.decode("nonsense") == nil)
    }

    /// P7d: the update and replaced-database kinds are on by default, persist, and gate posting.
    @Test func theUpdateAndReplacedKindsAreSettings() async throws {
        let center = FakeNotificationCenter(authorized: true)
        let store = MemoryNotificationSettings()
        let notifier = UserNotifier(center: center, store: store)
        #expect(notifier.settings.updateAvailable && notifier.settings.databaseReplaced)
        notifier.start()
        try await eventually("allowed") { notifier.permission == .allowed }
        notifier.settings.updateAvailable = false
        #expect(!store.stored.updateAvailable)
        let update = AppNotification(kind: .updateAvailable, id: "update:0.0.9", title: "t",
                                     body: "b", target: .about)
        let replaced = AppNotification(kind: .databaseReplaced, id: "replaced:x", title: "t",
                                       body: "b", target: .secrets)
        notifier.post(update)
        notifier.post(replaced)
        try await eventually("posted") { center.added == [replaced] }
        #expect(UserNotifier(center: FakeNotificationCenter(), store: store).settings.updateAvailable == false)
    }

    private func launch(_ defaults: UserDefaults, center: DelayedCenter) async throws -> (HostlerStore, UserNotifier) {
        let notifier = UserNotifier(center: center, store: MemoryNotificationSettings())
        let store = HostlerStore(client: HostlerClient(transport: UpdateService()), notifier: notifier,
                                 home: "/test/home")
        store.updateNotices = DefaultsUpdateNotices(defaults)
        notifier.onSettingsChange = { [weak store] in store?.notificationSettings = $0 }
        notifier.start()
        store.connected(instance: "A", connection: 1)
        try await eventually("permission pending with cached update") { center.read != nil && store.isLive }
        #expect(store.update?.latest == "0.0.9")
        return (store, notifier)
    }

    private func change(_ store: HostlerStore, to latest: String, error: String? = nil) {
        let revision = (store.update?.revision ?? 0) + 1
        let status = UpdateStatus(revision: revision, enabled: true, current: "0.0.8",
                                  latest: latest, available: true, error: error)
        store.receive(.serviceUpdateChanged(status), seq: revision, connection: 1)
    }

    private let suite = "hostler-notifier-tests-\(UUID().uuidString)"
    private let key = DefaultsUpdateNotices.key(home: "/test/home")

    @Test func quittingBeforePermissionReturnsLeavesTheVersionEligible() async throws {
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let first = DelayedCenter()
        do {
            let (store, notifier) = try await launch(defaults, center: first)
            notifier.post(Self.note)
            change(store, to: "0.0.9", error: "offline")
            #expect(defaults.string(forKey: key) == nil)
            store.dropped(connection: 1)
            store.shutdown()
        }
        first.resolve(true) // release the abandoned read
        let next = DelayedCenter()
        let (store, _) = try await launch(defaults, center: next)
        #expect(defaults.string(forKey: key) == nil)
        next.resolve(true)
        try await eventually("relaunch posted") { defaults.string(forKey: key) == "0.0.9" }
        store.tick()
        #expect(first.added.isEmpty)
        #expect(next.added.map(\.id) == ["update:0.0.9"])
    }

    @Test func aYankWhilePermissionIsPendingPostsOnlyTheCurrentVersion() async throws {
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("0.0.8", forKey: key)
        let center = DelayedCenter()
        let (store, notifier) = try await launch(defaults, center: center)
        notifier.post(Self.note) // other kinds are never queued
        #expect(defaults.string(forKey: key) == "0.0.8")
        change(store, to: "0.0.10")
        #expect(defaults.string(forKey: key) == "0.0.8")
        change(store, to: "0.0.9")
        #expect(defaults.string(forKey: key) == "0.0.8")
        #expect(center.added.isEmpty)
        center.resolve(true)
        try await eventually("current version posted") { defaults.string(forKey: key) == "0.0.9" }
        store.tick()
        change(store, to: "0.0.10")
        try await eventually("newer version posted") { defaults.string(forKey: key) == "0.0.10" }
        change(store, to: "0.0.9")
        #expect(defaults.string(forKey: key) == "0.0.10")
        #expect(center.added.map(\.id) == ["update:0.0.9", "update:0.0.10"])
    }

    @Test func aCheckFailureAtAuthorizationStillAllowsRecoveryOnce() async throws {
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let center = DelayedCenter()
        let (store, notifier) = try await launch(defaults, center: center)
        change(store, to: "0.0.9", error: "offline")
        center.resolve(true)
        try await eventually("allowed") { notifier.permission == .allowed }
        #expect(center.added.isEmpty)
        #expect(defaults.string(forKey: key) == nil)
        change(store, to: "0.0.9")
        try await eventually("recovery posted") { defaults.string(forKey: key) == "0.0.9" }
        store.tick()
        let next = DelayedCenter()
        let (again, restarted) = try await launch(defaults, center: next)
        next.resolve(true)
        try await eventually("allowed again") { restarted.permission == .allowed }
        again.tick()
        #expect(center.added.map(\.id) == ["update:0.0.9"])
        #expect(next.added.isEmpty)
    }

    @Test(arguments: [true, false, nil] as [Bool?])
    func disabledKindDenialOrPromptConsumesWithoutPosting(allowed: Bool?) async throws {
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let center = DelayedCenter()
        let (store, notifier) = try await launch(defaults, center: center)
        if allowed == true { notifier.settings.updateAvailable = false }
        store.tick()
        #expect(defaults.string(forKey: key) == nil)
        center.resolve(allowed)
        try await eventually("intentionally consumed") { defaults.string(forKey: key) == "0.0.9" }
        notifier.settings.updateAvailable = true
        store.tick()
        #expect(center.added.isEmpty)
    }

    @Test func settingsPersist() {
        let store = MemoryNotificationSettings()
        let notifier = UserNotifier(center: FakeNotificationCenter(), store: store)
        notifier.settings.stuckTask = false
        let again = UserNotifier(center: FakeNotificationCenter(), store: store)
        #expect(again.settings.stuckTask == false)
    }

    /// R1-1: what Notification Center receives is the notification's title and body, the
    /// target, and a digest of the id — never the id itself (a seizure's id holds paths).
    @Test func theSubmittedRequestCarriesOnlyTheTextsTheTargetAndADigest() {
        let marker = "MARKER-7f3a"
        let note = AppNotification(
            kind: .seizure, id: "seizure:claims|screen|/work/\(marker)|/work/other|1",
            title: "A claim was taken over",
            body: "Another workspace took it over. Open hostler to see which.", target: .popover)
        let request = SystemNotificationCenter.request(for: note)
        #expect(request.content.title == note.title)
        #expect(request.content.body == note.body)
        #expect(request.content.subtitle.isEmpty)
        #expect(request.content.userInfo.count == 1)
        #expect(request.content.userInfo[NotificationTargetCoding.key] as? String == "popover")
        #expect(!request.identifier.contains(marker))
        #expect(request.identifier == "seizure:" + SystemNotificationCenter.digest(note.id))
        #expect(SystemNotificationCenter.digest(note.id).count == 16)
        #expect(SystemNotificationCenter.request(for: note).identifier == request.identifier)
        let all = [request.content.title, request.content.body, request.content.subtitle,
                   request.identifier, "\(request.content.userInfo)"]
        #expect(all.allSatisfy { !$0.contains(marker) })
    }
}

@MainActor
private final class DelayedCenter: UserNotificationCentering {
    var onTap: (@MainActor (NotificationTarget) -> Void)?
    var read: CheckedContinuation<Bool?, Never>?
    var added: [AppNotification] = []

    func activate() {}
    func isAuthorized() async -> Bool? { await withCheckedContinuation { read = $0 } }
    func resolve(_ allowed: Bool?) {
        read?.resume(returning: allowed)
        read = nil
    }
    func requestAuthorization() async throws -> Bool { false }
    func add(_ notification: AppNotification) async throws { added.append(notification) }
}

/// The hosted target has no HostlerKitTests fixtures. Start a real resync with one cached update.
private struct UpdateService: HostlerTransport {
    func call(_ request: Request, timeout: Duration) async throws(HostlerCallError) -> Data {
        let encoder = JSONEncoder()
        do {
            switch request {
            case .serviceStatus:
                let update = UpdateStatus(revision: 1, enabled: true, current: "0.0.8", latest: "0.0.9", available: true)
                return try encoder.encode(ServiceStatus(serviceVersion: "0.0.8", contractVersion: 8, pid: 1,
                                                        runningHeavy: 0, waitingHeavy: 0, instance: "A", update: update))
            case .statusOverview:
                let queue = QueueSnapshot(capacity: 1, running: [], waiting: [], foreignRunning: [], asOfSeq: 0)
                let secrets = SecretsStatus(state: .locked, database: "", pendingRequests: 0, preservedFiles: [], asOfSeq: 0)
                return try encoder.encode(Overview(serviceVersion: "0.0.8", heavy: queue,
                                                   claims: ClaimsSnapshot(resources: [], asOfSeq: 0), secrets: secrets))
            case .devicesList:
                let tools = ToolStatus(adbState: .ours, xcrun: true, agentDeviceInUse: false, sessionsKnown: true, problems: [], virtualOnly: false)
                return try encoder.encode(DevicesSnapshot(devices: [], unidentified: [], unmappedSessions: [],
                                                          tools: tools, atMs: 0, asOfSeq: 0))
            case .projectsSnapshot:
                return try encoder.encode(ProjectsSnapshot(projects: [], atMs: 0, asOfSeq: 0))
            case .machinesSnapshot:
                return try encoder.encode(MachinesSnapshot(configPath: "", configured: false, intervalS: 60,
                                                           machines: [], atMs: 0, asOfSeq: 0))
            case .requestsSnapshot:
                return try encoder.encode(RequestsSnapshot(secrets: [], accounts: [], asOfSeq: 0))
            case .queueHistory, .claimsHistory, .devicesInstalls:
                return Data("[]".utf8)
            default:
                throw HostlerCallError.notConnected
            }
        } catch { throw .transport(String(describing: error)) }
    }

    func callSensitive(_ request: Request, timeout: Duration) async throws(HostlerCallError) -> SensitiveData {
        throw .notConnected
    }
}
