import Foundation
import HostlerKit
import Testing
@testable import Hostler

/// The Secrets header's Lock (the owner: «кнопки по типу "заблокировать" … в окне»): the action
/// the button runs sends `secrets.lock`, as the popover's does, and a failure is shown.
@Suite(.timeLimit(.minutes(1))) @MainActor struct WindowLockTests {
    /// A service that records each request and answers `secrets.lock` (or fails it).
    actor RecordingTransport: HostlerTransport {
        private(set) var methods: [HostlerMethod] = []
        var fails = false

        func failing() { fails = true }

        func call(_ request: Request, timeout: Duration) async throws(HostlerCallError) -> Data {
            methods.append(request.method)
            guard case .secretsLock = request, !fails else { throw .notConnected }
            let status = SecretsStatus(state: .locked, database: "/db/hostler.kdbx",
                                       pendingRequests: 0, preservedFiles: [], asOfSeq: 2)
            // swiftlint:disable:next force_try
            return try! JSONEncoder().encode(status)
        }

        func callSensitive(_ request: Request, timeout: Duration) async throws(HostlerCallError)
            -> SensitiveData { throw .notConnected }
    }

    func unlockController(_ transport: RecordingTransport) -> UnlockController {
        UnlockController(client: HostlerClient(transport: transport),
                         limit: ProofLimit(clock: SystemClock()), openPanel: NoOpenPanel(),
                         log: OSValuesLog())
    }

    @Test func lockSendsSecretsLock() async {
        let transport = RecordingTransport()
        let failure = await SecretsView.lock(unlockController(transport))
        #expect(failure == nil)
        #expect(await transport.methods == [.secretsLock])
    }

    @Test func aFailedLockIsShownAndNotLeftForTheForm() async {
        let transport = RecordingTransport()
        await transport.failing()
        let unlock = unlockController(transport)
        let failure = await SecretsView.lock(unlock)
        #expect(failure == .app(.service(message: "hostler's service is not running", recovery: nil)))
        #expect(unlock.error == nil)
        #expect(await transport.methods == [.secretsLock])
    }

    @Test func theWindowsLockUsesTheWindowsController() {
        let model = AppModel(env: .fake())
        #expect(WindowSecrets(model).unlock === model.windowUnlock)
    }
}
