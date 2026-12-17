import Foundation
import Testing
@testable import HostlerKit

/// "Import…" (R2.5a): the default mapping by name, conflicts default Skip, the new-password
/// section only without a database, the sender's must-change line, the summary, and the
/// refresh after a success.
@Suite(.timeLimit(.minutes(1))) @MainActor struct ImportControllerTests {
    @MainActor final class Fixture {
        let f = TransferFixture()
        var refreshed = 0
        var importer: ImportController!

        init() {
            importer = ImportController(client: f.client, gate: f.gate, openPanel: f.panel,
                                        log: f.log, onImported: { [unowned self] in self.refreshed += 1 })
            f.panel.archive = URL(fileURLWithPath: "/tmp/hostler-import-test/share.zip")
        }

        var projects: [ProjectView] { [Mk.project("app"), Mk.project("web")] }

        func stock(mustChange: Bool = true) async {
            await f.transport.set {
                $0.preview = ImportPreview(
                    createdAt: "2026-12-17T12:00:00Z", hostler: "0.0.9",
                    mustChangePassword: mustChange, keyFile: .inArchive,
                    projects: [
                        ArchiveProject(name: "app", secrets: ["API_KEY", "NEW_ONE"],
                                       accounts: [ArchiveAccount(name: "login", fields: ["user"])]),
                        ArchiveProject(name: "elsewhere", secrets: ["TOKEN"], accounts: []),
                    ])
                $0.secrets = ["app": [TransferFixture.secret("API_KEY")]]
                $0.accounts = ["app": ["login"]]
            }
        }

        /// Into an existing database: the gate, the archive, its password, Open.
        func openWithVault() async throws {
            async let began = importer.begin(projects, databaseMissing: false)
            try await f.answer("correct horse")
            #expect(await began)
            #expect(await importer.chooseArchive())
            importer.archivePassword.text = "archive pw"
            #expect(await importer.open())
        }

        func sent() async -> ImportArchiveRequest? {
            for request in await f.transport.calls.reversed() {
                if case .secretsImportArchive(let request) = request { return request }
            }
            return nil
        }
    }

    @Test func withADatabaseTheGateComesFirst() async throws {
        let x = Fixture()
        await x.stock()
        async let began = x.importer.begin(x.projects, databaseMissing: false)
        try await storeSoon("the gate asks") { x.f.gate.phase == .asking }
        #expect(x.f.gate.presenter == .sheet)
        x.f.gate.cancel()
        #expect(await began == false)
        #expect(x.importer.archive == nil)
    }

    /// Device run step 15: with no database the sheet opened the panel from its own `.task`
    /// and closed itself. Now `begin` asks no panel; only `chooseArchive()` (a click) does, and
    /// a cancel there keeps the sheet on its step.
    @Test func withoutADatabaseBeginOpensNoPanelAndACancelKeepsTheStep() async throws {
        let x = Fixture()
        x.f.panel.archive = nil
        #expect(await x.importer.begin(x.projects, databaseMissing: true))
        #expect(x.importer.step == .choosing)
        #expect(x.f.panel.archivesAsked == 0)
        #expect(await x.importer.chooseArchive() == false)
        #expect(x.f.panel.archivesAsked == 1)
        #expect(x.importer.step == .choosing)
        #expect(x.importer.error == nil)
        x.f.panel.archive = URL(fileURLWithPath: "/tmp/hostler-import-test/share.zip")
        #expect(await x.importer.chooseArchive())
        #expect(x.importer.step == .password)
    }

    @Test func theDefaultMappingIsByName() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        #expect(x.importer.step == .tree)
        let app = try #require(x.importer.choices.first)
        #expect(app.target == "app")
        #expect(app.hasNamesake)
        #expect(app.state == .on)
        let elsewhere = try #require(x.importer.choices.last)
        #expect(elsewhere.target == nil)
        #expect(!elsewhere.hasNamesake)
        #expect(elsewhere.state == .off)
        // Unmapped, it cannot be checked.
        x.importer.toggleProject("elsewhere")
        #expect(x.importer.choices.last?.state == .off)
        let preview = try #require(await x.f.transport.calls.first { $0.method == .secretsImportPreview })
        guard case .secretsImportPreview(let request) = preview else { return }
        #expect(request.path == "/tmp/hostler-import-test/share.zip")
        #expect(request.password == SecretText("archive pw"))
        #expect(x.importer.archivePassword.isEmpty)
    }

    @Test func conflictsDefaultToSkip() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        let app = try #require(x.importer.choices.first)
        #expect(x.importer.secretExists("API_KEY", in: app))
        #expect(!x.importer.secretExists("NEW_ONE", in: app))
        #expect(x.importer.accountExists("login", in: app))
        #expect(x.importer.canImport)
        #expect(await x.importer.importArchive())
        let sent = try #require(await x.sent())
        #expect(sent.newVault == nil)
        #expect(sent.password == SecretText("archive pw"))
        #expect(sent.projects == [ImportProject(
            from: "app", toProjectId: "app",
            secrets: [ImportItem(name: "API_KEY", overwrite: false),
                      ImportItem(name: "NEW_ONE", overwrite: false)],
            accounts: [ImportItem(name: "login", overwrite: false)])])
    }

    @Test func overwriteAndAnotherTargetAreSent() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        x.importer.setOverwrite(true, secret: "API_KEY", of: "app")
        await x.importer.setTarget("web", for: "elsewhere")
        x.importer.toggleProject("elsewhere")
        x.importer.toggleAccounts("app")
        #expect(await x.importer.importArchive())
        let sent = try #require(await x.sent())
        #expect(sent.projects == [
            ImportProject(from: "app", toProjectId: "app",
                          secrets: [ImportItem(name: "API_KEY", overwrite: true),
                                    ImportItem(name: "NEW_ONE", overwrite: false)],
                          accounts: []),
            ImportProject(from: "elsewhere", toProjectId: "web",
                          secrets: [ImportItem(name: "TOKEN", overwrite: false)], accounts: []),
        ])
    }

    @Test func noneUnchecksAProject() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        await x.importer.setTarget(nil, for: "app")
        #expect(x.importer.checkedCount == 0)
        #expect(!x.importer.canImport)
        #expect(await x.importer.importArchive() == false)
        #expect(x.importer.error == .nothingSelected)
        #expect(await x.sent() == nil)
    }

    @Test func theNewPasswordSectionOnlyWithoutADatabase() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        #expect(!x.importer.createsDatabase)
        #expect(x.importer.mustChangeHint == nil)

        let y = Fixture()
        await y.stock()
        #expect(await y.importer.begin(y.projects, databaseMissing: true))
        #expect(await y.importer.chooseArchive())
        #expect(y.importer.createsDatabase)
        #expect(y.f.gate.phase == .idle)
        y.importer.archivePassword.text = "archive pw"
        #expect(await y.importer.open())
        // Nothing to read in a missing database: nothing "exists".
        #expect(await y.f.transport.calls.filter { $0.method == .secretList }.isEmpty)
        #expect(y.importer.mustChangeHint
            == "The sender asks you to choose your own password, different from the archive's.")
        #expect(!y.importer.canImport)
        y.importer.newPassword.text = "my own"
        y.importer.newConfirmation.text = "my own"
        #expect(y.importer.canImport)
        #expect(await y.importer.importArchive())
        let sent = try #require(await y.sent())
        #expect(sent.newVault == NewVault(password: SecretText("my own")))
        #expect(await y.f.values.count(.secretsProve) == 0)
    }

    @Test func noHintWhenTheSenderDidNotAskForIt() async throws {
        let x = Fixture()
        await x.stock(mustChange: false)
        #expect(await x.importer.begin(x.projects, databaseMissing: true))
        #expect(await x.importer.chooseArchive())
        x.importer.archivePassword.text = "archive pw"
        #expect(await x.importer.open())
        #expect(x.importer.mustChangeHint == nil)
    }

    @Test func theServicesMustDifferRefusalIsShown() async throws {
        let x = Fixture()
        await x.stock()
        await x.f.transport.queue(.service(HostlerError(
            code: .badRequest, message: "the new master password must differ from the archive's password",
            details: .object([:]), recovery: nil)), for: .secretsImportArchive)
        #expect(await x.importer.begin(x.projects, databaseMissing: true))
        #expect(await x.importer.chooseArchive())
        x.importer.archivePassword.text = "archive pw"
        #expect(await x.importer.open())
        x.importer.newPassword.text = "archive pw"
        x.importer.newConfirmation.text = "archive pw"
        #expect(await x.importer.importArchive() == false)
        #expect(x.importer.error?.errorDescription
            == "the new master password must differ from the archive's password")
        #expect(x.importer.step == .tree)
        #expect(x.refreshed == 0)
        #expect(x.importer.newPassword.isEmpty)
    }

    @Test func theSummaryAndTheRefresh() async throws {
        let x = Fixture()
        await x.stock()
        await x.f.transport.set {
            $0.imported = ImportArchiveOutcome(
                createdVault: false,
                stored: [ImportedItem(projectId: "app", kind: .secret, name: "NEW_ONE")],
                overwritten: [ImportedItem(projectId: "app", kind: .secret, name: "API_KEY")],
                skipped: [SkippedItem(projectId: "app", kind: .account, name: "login", why: .exists)],
                answeredRequests: [])
        }
        try await x.openWithVault()
        #expect(await x.importer.importArchive())
        #expect(x.importer.step == .done)
        #expect(x.refreshed == 1)
        let outcome = try #require(x.importer.outcome)
        #expect(ImportController.summaryText(outcome) == "Imported 1, replaced 1, skipped 1.")
        #expect(ImportController.skipText(.exists) == "exists")
        x.importer.moveToTrash = true
        await x.importer.finish()
        #expect(x.f.panel.trashed == [URL(fileURLWithPath: "/tmp/hostler-import-test/share.zip")])
        #expect(x.importer.step == .starting)
    }

    @Test func theArchiveStaysWithoutTheCheckbox() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        #expect(await x.importer.importArchive())
        await x.importer.finish()
        #expect(x.f.panel.trashed.isEmpty)
    }

    @Test func nothingTypedReachesTheLog() async throws {
        let x = Fixture()
        await x.stock()
        #expect(await x.importer.begin(x.projects, databaseMissing: true))
        #expect(await x.importer.chooseArchive())
        x.importer.archivePassword.text = "import-marker-6610"
        _ = await x.importer.open()
        x.importer.newPassword.text = "import-marker-6611"
        x.importer.newConfirmation.text = "import-marker-6611"
        _ = await x.importer.importArchive()
        #expect(!x.f.log.lines.isEmpty)
        for line in x.f.log.lines { #expect(!line.contains("import-marker")) }
    }

    // MARK: - Review T4-R1-4, T4-R1-6

    static let wrongArchive = HostlerError(
        code: .unlockFailed, message: "the archive's password or key file is wrong",
        details: .object([:]), recovery: "check the archive's password and key file")

    @Test func aWrongArchivePasswordKeepsTheServicesWords() async throws {
        let x = Fixture()
        await x.stock()
        await x.f.transport.queue(.service(Self.wrongArchive), for: .secretsImportPreview)
        #expect(await x.importer.begin(x.projects, databaseMissing: true))
        #expect(await x.importer.chooseArchive())
        x.importer.archivePassword.text = "wrong"
        #expect(await x.importer.open() == false)
        #expect(x.importer.error == .service(message: "the archive's password or key file is wrong",
                                             recovery: "check the archive's password and key file"))
    }

    @Test func aWrongArchiveOnImportKeepsTheServicesWordsBehindTheGateToo() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        await x.f.transport.queue(.service(Self.wrongArchive), for: .secretsImportArchive)
        #expect(await x.importer.importArchive() == false)
        #expect(x.importer.error?.errorDescription == "the archive's password or key file is wrong")
        #expect(x.refreshed == 0)

        let y = Fixture()
        await y.stock()
        await y.f.transport.queue(.service(Self.wrongArchive), for: .secretsImportArchive)
        #expect(await y.importer.begin(y.projects, databaseMissing: true))
        #expect(await y.importer.chooseArchive())
        y.importer.archivePassword.text = "archive pw"
        #expect(await y.importer.open())
        y.importer.newPassword.text = "my own"
        y.importer.newConfirmation.text = "my own"
        #expect(await y.importer.importArchive() == false)
        #expect(y.importer.error?.errorDescription == "the archive's password or key file is wrong")
    }

    @Test func proofRequiredBehindTheGateStillAsksAgain() async throws {
        let x = Fixture()
        await x.stock()
        try await x.openWithVault()
        await x.f.transport.queue(.service(Errors.proofRequired), for: .secretsImportArchive)
        async let imported = x.importer.importArchive()
        try await x.f.answer("correct horse")
        #expect(await imported)
    }

    @Test func aChosenArchiveKeyFileCanBeCleared() async throws {
        let x = Fixture()
        #expect(await x.importer.begin(x.projects, databaseMissing: true))
        #expect(await x.importer.chooseArchive())
        x.f.panel.file = URL(fileURLWithPath: "/keys/share.keyx")
        await x.importer.chooseArchiveKeyFile()
        #expect(x.importer.archiveKeyFile == "/keys/share.keyx")
        x.importer.clearArchiveKeyFile()
        #expect(x.importer.archiveKeyFile == nil)
    }
}

