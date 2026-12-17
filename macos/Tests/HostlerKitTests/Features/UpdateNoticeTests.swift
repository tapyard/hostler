import Foundation
import Testing
@testable import HostlerKit

/// The update notice (plan P7d R4): once per new version per home, only while the check is on
/// and its last run did not fail.
@Suite struct UpdateNoticeTests {
    static func status(_ latest: String?, available: Bool = true, enabled: Bool = true,
                       error: String? = nil, revision: UInt64 = 1) -> UpdateStatus {
        UpdateStatus(revision: revision, enabled: enabled, current: "0.0.8", latest: latest,
                     available: available, checkedAtMs: 1, error: error)
    }

    @Test func onceAVersion() {
        let (note, version) = NotificationRules.updateNotice(
            Self.status("0.0.9"), lastNotified: nil, settings: NotificationSettings())
        #expect(version == "0.0.9")
        #expect(note?.kind == .updateAvailable)
        #expect(note?.target == .about)
        #expect(note?.title == "hostler 0.0.9 is available")
        #expect(note?.body == "You have 0.0.8. Open About hostler for the update commands.")
        let (again, none) = NotificationRules.updateNotice(
            Self.status("0.0.9"), lastNotified: "0.0.9", settings: NotificationSettings())
        #expect(again == nil && none == nil)
        let (newer, next) = NotificationRules.updateNotice(
            Self.status("0.0.10"), lastNotified: "0.0.9", settings: NotificationSettings())
        #expect(newer?.title == "hostler 0.0.10 is available")
        #expect(next == "0.0.10")
    }

    /// Review T6-5: the remembered version is a high-water mark. A newer release yanked (the
    /// service then reports the older one) and unyanked notifies neither again; 0.0.9 → 0.0.10
    /// compares as numbers.
    @Test func aYankedReleaseDoesNotNotifyAgain() {
        var mark: String?
        var posted: [String] = []
        for latest in ["0.0.9", "0.0.10", "0.0.9", "0.0.10", "0.0.11", "0.1.0", "0.0.12", "1.0.0"] {
            let (note, version) = NotificationRules.updateNotice(
                Self.status(latest), lastNotified: mark, settings: NotificationSettings())
            if let version { mark = version }
            if let note { posted.append(note.id) }
        }
        #expect(posted == ["update:0.0.9", "update:0.0.10", "update:0.0.11", "update:0.1.0", "update:1.0.0"])
        #expect(mark == "1.0.0")
        // A version that is not MAJOR.MINOR.PATCH never notifies.
        #expect(NotificationRules.updateNotice(Self.status("0.0.9-beta"), lastNotified: nil,
                                               settings: NotificationSettings()).1 == nil)
    }

    @Test func notWhenOffNotOnErrorNotWithoutANewerVersion() {
        let settings = NotificationSettings()
        for update in [nil, Self.status("0.0.9", enabled: false), Self.status("0.0.9", error: "offline"),
                       Self.status("0.0.8", available: false), Self.status(nil, available: false)] {
            let (note, version) = NotificationRules.updateNotice(update, lastNotified: nil, settings: settings)
            #expect(note == nil && version == nil)
        }
    }

    /// The kind turned off in Settings: remembered, not posted (as every other kind).
    @Test func aDisabledKindIsRememberedButNotPosted() {
        var settings = NotificationSettings()
        settings.updateAvailable = false
        let (note, version) = NotificationRules.updateNotice(
            Self.status("0.0.9"), lastNotified: nil, settings: settings)
        #expect(note == nil)
        #expect(version == "0.0.9")
    }

    @Test @MainActor func theMemoryIsPerHome() {
        let suite = "hostler-update-notice-tests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let notices = DefaultsUpdateNotices(defaults)
        notices.remember("0.0.9", home: "/tmp/a")
        #expect(notices.notifiedVersion(home: "/tmp/a") == "0.0.9")
        #expect(notices.notifiedVersion(home: "/tmp/b") == nil)
        #expect(defaults.string(forKey: "hostler.update.notified./tmp/a") == "0.0.9")
        #expect(DefaultsUpdateNotices.key(home: "/tmp/a") == "hostler.update.notified./tmp/a")
    }
}

/// `service.update_check` answered from a status the test sets; everything else from the
/// store's fake service.
actor UpdateCheckTransport: HostlerTransport {
    let inner: FakeServiceTransport
    var answer: UpdateStatus?
    private(set) var checks: [UpdateCheckRequest] = []

    init(_ inner: FakeServiceTransport) { self.inner = inner }

    func setAnswer(_ status: UpdateStatus?) { answer = status }

    func call(_ request: Request, timeout: Duration) async throws(HostlerCallError) -> Data {
        guard case .serviceUpdateCheck(let check) = request else {
            return try await inner.call(request, timeout: timeout)
        }
        checks.append(check)
        guard let answer else { throw .notConnected }
        // swiftlint:disable:next force_try
        return try! JSONEncoder().encode(answer)
    }

    func callSensitive(_ request: Request, timeout: Duration) async throws(HostlerCallError) -> SensitiveData {
        try await inner.callSensitive(request, timeout: timeout)
    }
}

@MainActor
@Suite(.timeLimit(.minutes(1))) struct HostlerStoreUpdateTests {
    let fake = FakeServiceTransport()
    let notifier = FakeNotifier()
    let notices = MemoryUpdateNotices()

    func liveStore(_ transport: UpdateCheckTransport, home: String = "/tmp/h",
                   pending: PendingNotifier? = nil) async throws -> HostlerStore {
        let store = HostlerStore(client: HostlerClient(transport: transport),
                                 clock: FakeClock(Date(timeIntervalSince1970: TimeInterval(Mk.now) / 1000)),
                                 notifier: pending ?? notifier, gitHead: FakeGitHead(branches: [:]), home: home)
        store.updateNotices = notices
        store.connected(instance: "A", connection: 1)
        try await storeSoon("live") { store.isLive }
        await store.settle()
        return store
    }

    func push(_ store: HostlerStore, _ make: @Sendable (UInt64) -> Event) async {
        let (event, seq) = await fake.publish(make)
        store.receive(event, seq: seq, connection: 1)
    }

    @Test func theEventNotifiesOncePerVersionPerHome() async throws {
        let store = try await liveStore(UpdateCheckTransport(fake))
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 1)) }
        #expect(store.update?.latest == "0.0.9")
        #expect(notifier.posted.map(\.id) == ["update:0.0.9"])
        // The same version again (a new revision), and the minute tick: nothing more.
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 2)) }
        store.tick()
        #expect(notifier.posted.count == 1)
        #expect(notices.versions == ["/tmp/h": "0.0.9"])

        // A second app run on the same home remembers it; another home does not.
        let again = try await liveStore(UpdateCheckTransport(fake))
        await push(again) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 3)) }
        #expect(notifier.posted.count == 1)
        let other = try await liveStore(UpdateCheckTransport(fake), home: "/tmp/other")
        await push(other) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 4)) }
        #expect(notifier.posted.count == 2)
    }

    /// Review T6-5 across a relaunch: the mark is kept per home, so an older version after a
    /// yank does not notify in the next run either.
    @Test func theHighWaterMarkSurvivesARelaunch() async throws {
        let store = try await liveStore(UpdateCheckTransport(fake))
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.10", revision: 1)) }
        let again = try await liveStore(UpdateCheckTransport(fake))
        await push(again) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 2)) }
        #expect(notifier.posted.map(\.id) == ["update:0.0.10"])
        #expect(notices.versions == ["/tmp/h": "0.0.10"])
    }

    /// Review T6-4: between a new service run's hello and its cutover the store's model still
    /// holds the old run's status and update; neither is offered as current.
    @Test func aNewServiceRunHidesTheOldRunsStatusUntilItsCutover() async throws {
        let transport = UpdateCheckTransport(fake)
        let store = try await liveStore(transport)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 7)) }
        #expect(store.currentService?.instance == "A")
        #expect(store.update?.revision == 7)

        // Run B says hello; its reads are held.
        await fake.holdReads()
        await fake.set { $0.instance = "B" }
        store.dropped(connection: 1)
        store.connected(instance: "B", connection: 2)
        try await storeSoon("reads held") { await fake.heldCount > 0 }
        #expect(store.model.service?.instance == "A")
        #expect(store.currentService == nil)
        #expect(store.update == nil)

        // B's cutover; its revisions start again at 0.
        await fake.release()
        try await storeSoon("live on B") { store.isLive && store.model.instance == "B" }
        await store.settle()
        #expect(store.currentService?.instance == "B")
        let (event, seq) = await fake.publish { _ in
            .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", enabled: false, revision: 0))
        }
        store.receive(event, seq: seq, connection: 2)
        #expect(store.update?.revision == 0)
        #expect(store.update?.enabled == false)
    }

    @MainActor final class PendingNotifier: UpdateNotifying {
        var evaluate: (@MainActor () -> Void)?
        var posted: [AppNotification] = []
        var complete: (@MainActor (Bool) -> Void)?

        func whenPermissionKnown(_ evaluate: @escaping @MainActor () -> Void) {
            self.evaluate = evaluate
        }

        func post(_ notification: AppNotification) { posted.append(notification) }

        func postUpdate(_ notice: AppNotification, consumed: @escaping @MainActor (Bool) -> Void) {
            post(notice)
            complete = consumed
        }
    }

    @Test func aPendingReadEvaluatesOnlyTheCurrentEligibleVersion() async throws {
        let pending = PendingNotifier()
        let store = try await liveStore(UpdateCheckTransport(fake), pending: pending)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 1)) }
        let evaluate = try #require(pending.evaluate)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", enabled: false, revision: 2)) }
        evaluate()
        #expect(pending.posted.isEmpty)
        #expect(notices.versions.isEmpty)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.10", revision: 3)) }
        evaluate()
        #expect(pending.posted.map(\.id) == ["update:0.0.10"])
        #expect(notices.versions.isEmpty)
        pending.complete?(true)
        #expect(notices.versions["/tmp/h"] == "0.0.10")
    }

    @Test func submissionsWaitForSuccessAndDoNotOverlap() async throws {
        let pending = PendingNotifier()
        let store = try await liveStore(UpdateCheckTransport(fake), pending: pending)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 1)) }
        let evaluate = try #require(pending.evaluate)
        evaluate()
        evaluate()
        #expect(pending.posted.count == 1)
        pending.complete?(false)
        #expect(notices.versions.isEmpty)
        evaluate()
        #expect(pending.posted.count == 2)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.10", revision: 2)) }
        evaluate()
        #expect(pending.posted.count == 2)
        pending.complete?(true)
        #expect(notices.versions["/tmp/h"] == "0.0.9")
        #expect(pending.posted.map(\.id) == ["update:0.0.9", "update:0.0.9", "update:0.0.10"])
        pending.complete?(true)
        #expect(notices.versions["/tmp/h"] == "0.0.10")
    }

    @Test func aLateSubmissionCannotLowerAnAdvancedMark() async throws {
        let pending = PendingNotifier()
        let store = try await liveStore(UpdateCheckTransport(fake), pending: pending)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 1)) }
        pending.evaluate?()
        let finish = try #require(pending.complete)
        notices.remember("0.0.10", home: "/tmp/h")
        finish(true)
        #expect(notices.versions["/tmp/h"] == "0.0.10")
    }

    /// Between a new run's hello and its cutover there is no current status.
    @Test func aHeldNoticeResolvedBeforeTheNextCutoverIsNotConsumed() async throws {
        let pending = PendingNotifier()
        let store = try await liveStore(UpdateCheckTransport(fake), pending: pending)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 1)) }
        let evaluate = try #require(pending.evaluate)
        await fake.holdReads()
        await fake.set { $0.instance = "B" }
        store.dropped(connection: 1)
        store.connected(instance: "B", connection: 2)
        try await storeSoon("reads held") { await fake.heldCount > 0 }
        evaluate()
        #expect(pending.posted.isEmpty)
        #expect(notices.versions["/tmp/h"] == nil)
        await fake.release()
        try await storeSoon("live on B") { store.isLive && store.model.instance == "B" }
        await store.settle()
        let (event, seq) = await fake.publish { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.9", revision: 0)) }
        store.receive(event, seq: seq, connection: 2)
        pending.evaluate?()
        #expect(pending.posted.map(\.id) == ["update:0.0.9"])
        pending.complete?(true)
        #expect(notices.versions["/tmp/h"] == "0.0.9")
    }

    /// Two direct answers in reverse order: the higher revision stays.
    @Test func aLateLowerAnswerDoesNotWin() async throws {
        let transport = UpdateCheckTransport(fake)
        let store = try await liveStore(transport)
        await transport.setAnswer(UpdateNoticeTests.status("0.0.9", revision: 9))
        _ = await store.checkForUpdatesNow()
        await transport.setAnswer(UpdateNoticeTests.status(nil, available: false, revision: 8))
        _ = await store.setUpdateCheck(enabled: true)
        #expect(store.update?.revision == 9)
    }

    /// Settings' toggle sends `service.update_check {enabled}`; its answer shows at once.
    @Test func theSettingsToggleSendsUpdateCheckEnabled() async throws {
        let transport = UpdateCheckTransport(fake)
        let store = try await liveStore(transport)
        await transport.setAnswer(UpdateNoticeTests.status("0.0.8", available: false, enabled: false, revision: 5))
        #expect(await store.setUpdateCheck(enabled: false) == nil)
        #expect(await transport.checks == [UpdateCheckRequest(enabled: false, now: false)])
        #expect(store.update?.enabled == false)

        // A failure comes back to show; nothing changes.
        await transport.setAnswer(nil)
        #expect(await store.setUpdateCheck(enabled: true) != nil)
        #expect(store.update?.enabled == false)
    }

    /// Check Now: its answer is kept even without an event, and notifies a new version; an
    /// older event (lower revision) does not undo it.
    @Test func checkNowAnswersAndKeepsTheNewerRevision() async throws {
        let transport = UpdateCheckTransport(fake)
        let store = try await liveStore(transport)
        await transport.setAnswer(UpdateNoticeTests.status("0.0.9", revision: 7))
        #expect(await store.checkForUpdatesNow() == nil)
        #expect(await transport.checks == [UpdateCheckRequest(enabled: nil, now: true)])
        #expect(store.update?.revision == 7)
        #expect(notifier.posted.map(\.id) == ["update:0.0.9"])
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status(nil, available: false, revision: 6)) }
        #expect(store.update?.revision == 7)
        await push(store) { _ in .serviceUpdateChanged(UpdateNoticeTests.status("0.0.10", revision: 8)) }
        #expect(store.update?.revision == 8)
        #expect(notifier.posted.map(\.id) == ["update:0.0.9", "update:0.0.10"])
    }
}
