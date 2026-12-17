import Foundation
@testable import HostlerKit

/// P7d's secrets methods in front of `FakeValuesTransport` (which keeps the master password,
/// the grant and the limit): `secrets.recreate`, `secrets.export` (gated), the two import
/// methods, and the `secret.list` / `account.list` reads the export and import trees make.
/// Everything else goes to the values fake. Every request is recorded in order.
actor FakeTransferTransport: HostlerTransport {
    let base: FakeValuesTransport
    /// Each project's stored secrets and accounts, by project name.
    var secrets: [String: [SecretInfo]] = [:]
    var accounts: [String: [String]] = [:]
    /// What `secrets.import_preview` answers.
    var preview = ImportPreview(mustChangePassword: true, keyFile: .inArchive, projects: [])
    /// What `secrets.import_archive` answers.
    var imported = ImportArchiveOutcome(createdVault: false, stored: [], overwritten: [],
                                        skipped: [], answeredRequests: [])
    /// The replaced files `secrets.recreate`'s status lists.
    var replacedFiles: [String] = []
    /// Errors the next calls of a method throw, in order (consumed).
    var queuedErrors: [HostlerMethod: [HostlerCallError]] = [:]
    private(set) var calls: [Request] = []
    /// While true, `secrets.prove` waits until `releaseProve()` (then goes to the values fake).
    var holdProve = false
    private var proveWaiters: [CheckedContinuation<Void, Never>] = []
    var proveWaiting: Int { proveWaiters.count }

    func releaseProve() {
        holdProve = false
        let waiting = proveWaiters
        proveWaiters = []
        waiting.forEach { $0.resume() }
    }

    init(base: FakeValuesTransport) {
        self.base = base
    }

    func set(_ change: @Sendable (isolated FakeTransferTransport) -> Void) { change(self) }

    func queue(_ error: HostlerCallError, for method: HostlerMethod) {
        queuedErrors[method, default: []].append(error)
    }

    var methods: [HostlerMethod] { calls.map(\.method) }

    func call(_ request: Request, timeout: Duration) async throws(HostlerCallError) -> Data {
        calls.append(request)
        if var errors = queuedErrors[request.method], !errors.isEmpty {
            let error = errors.removeFirst()
            queuedErrors[request.method] = errors
            throw error
        }
        switch request {
        case .secretsRecreate:
            return encode(UnlockOutcome(
                status: SecretsStatus(state: .unlocked, database: "/db/hostler.kdbx",
                                      pendingRequests: 0, preservedFiles: [],
                                      replacedFiles: replacedFiles, asOfSeq: 9),
                grant: ProofGrant(expiresAtMs: Int64.max)))
        case .secretsExport(let export):
            try admit()
            let secrets = export.projects.reduce(0) { $0 + $1.secrets.count }
            let accounts = export.projects.reduce(0) { $0 + $1.accounts.count }
            return encode(ExportOutcome(path: export.path, projects: UInt32(export.projects.count),
                                        secrets: UInt32(secrets), accounts: UInt32(accounts)))
        case .secretsImportPreview:
            return encode(preview)
        case .secretsImportArchive(let request):
            if request.newVault == nil { try admit() }
            return encode(imported)
        case .secretList(let project, _):
            return encode(SecretList(
                project: ProjectInfo(id: project.name, name: project.name,
                                     commonDir: project.commonDir, approved: true, createdAtMs: 0),
                secrets: secrets[project.name] ?? []))
        case .accountList(let project):
            return encode((accounts[project.name] ?? []).map { AccountInfo(name: $0, fields: ["user"]) })
        default:
            calls.removeLast()
            if case .secretsProve = request, holdProve {
                await withCheckedContinuation { proveWaiters.append($0) }
            }
            return try await base.call(request, timeout: timeout)
        }
    }

    func callSensitive(_ request: Request, timeout: Duration) async throws(HostlerCallError)
        -> SensitiveData
    {
        try await base.callSensitive(request, timeout: timeout)
    }

    /// The service's gate, as the values fake keeps it.
    private func admit() throws(HostlerCallError) {
        let nowMs = Int64((base.clock.now().timeIntervalSince1970 * 1000).rounded())
        guard let grant = base.grants.grant, nowMs < grant.expiresAtMs else {
            throw .service(Errors.proofRequired)
        }
    }

    private func encode<T: Encodable>(_ value: T) -> Data {
        // swiftlint:disable:next force_try
        try! JSONEncoder().encode(value)
    }
}

/// A gate and the transfer controllers wired to `FakeTransferTransport`.
@MainActor
struct TransferFixture {
    let clock = FakeClock(Date(timeIntervalSince1970: 1_800_000_000))
    let grants = GrantBox()
    let values: FakeValuesTransport
    let transport: FakeTransferTransport
    let client: HostlerClient
    let log = FakeValuesLog()
    let limit: ProofLimit
    let gate: PersonGate
    let panel = ScriptedPanel()

    init() {
        values = FakeValuesTransport(clock: clock, grants: grants)
        transport = FakeTransferTransport(base: values)
        client = HostlerClient(transport: transport)
        limit = ProofLimit(clock: clock)
        let grants = grants
        gate = PersonGate(client: client, clock: clock, limit: limit,
                          grant: { grants.grant }, log: log)
    }

    /// Waits until the gate asks, then types `password` and submits it.
    func answer(_ password: String) async throws {
        try await storeSoon("the gate asks") { gate.phase == .asking }
        gate.password.text = password
        gate.submit()
    }

    nonisolated static func secret(_ name: String, set: Bool = true,
                       sharedFrom: String? = nil) -> SecretInfo {
        SecretInfo(name: name, declared: false, state: set ? .set : .missing,
                   source: sharedFrom.map { .sharedFrom(projectId: $0, project: $0) } ?? .own)
    }
}
