import Foundation
import Testing
@testable import HostlerKit

/// "Export…" (R2.3a): the gate first; a tree of the approved projects' own set secrets and
/// their accounts with tri-state checkboxes; the request built exactly from what is checked;
/// nothing checked disables Export; the two passwords must match.
@Suite(.timeLimit(.minutes(1))) @MainActor struct ExportControllerTests {
    @MainActor struct Fixture {
        let f = TransferFixture()
        let export: ExportController

        init() {
            export = ExportController(client: f.client, gate: f.gate, openPanel: f.panel,
                                      clock: f.clock, log: f.log)
        }

        /// Two approved projects and an unapproved one.
        var projects: [ProjectView] {
            var hidden = Mk.project("hidden")
            hidden.info.approved = false
            return [Mk.project("app"), Mk.project("web"), hidden]
        }

        func stock() async {
            await f.transport.set {
                $0.secrets = [
                    "app": [TransferFixture.secret("API_KEY"), TransferFixture.secret("DB_URL"),
                            TransferFixture.secret("EMPTY", set: false),
                            TransferFixture.secret("SHARED", sharedFrom: "web")],
                    "web": [TransferFixture.secret("TOKEN")],
                ]
                $0.accounts = ["app": ["login"], "web": []]
            }
        }

        /// Begins with the gate answered by the master password.
        func begin(keyFile: Bool = false) async throws -> Bool {
            async let began = export.begin(projects, databaseHasKeyFile: keyFile)
            try await f.answer("correct horse")
            return await began
        }

        func sent() async -> ExportRequest? {
            for request in await f.transport.calls.reversed() {
                if case .secretsExport(let request) = request { return request }
            }
            return nil
        }
    }

    @Test func theGateComesFirstAndItsCancelOpensNothing() async throws {
        let x = Fixture()
        await x.stock()
        async let began = x.export.begin(x.projects, databaseHasKeyFile: false)
        try await storeSoon("the gate asks") { x.f.gate.phase == .asking }
        #expect(x.f.gate.presenter == .sheet)
        x.f.gate.cancel()
        #expect(await began == false)
        #expect(x.export.projects.isEmpty)
        #expect(await x.f.transport.calls.isEmpty)
    }

    @Test func theTreeListsOwnSetSecretsAndAccountsOfApprovedProjects() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin())
        #expect(x.export.projects.map(\.name) == ["app", "web"])
        let app = try #require(x.export.projects.first)
        #expect(app.secrets == ["API_KEY", "DB_URL"])
        #expect(app.accounts == ["login"])
        #expect(app.state == .off)
        #expect(x.export.mustChangePassword)
        #expect(!x.export.protectWithKeyFile)
    }

    @Test func keyFileDefaultsFollowTheDatabase() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin(keyFile: true))
        #expect(x.export.protectWithKeyFile)
        #expect(x.export.keyFileInArchive)
        #expect(x.export.keyFileChoice == .archive)
        x.export.keyFileInArchive = false
        #expect(x.export.keyFileChoice == .separate)
        x.export.protectWithKeyFile = false
        #expect(x.export.keyFileChoice == .none)
    }

    @Test func theCheckboxesAreTriState() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin())
        x.export.toggleSecret("app", "API_KEY")
        var app = try #require(x.export.projects.first)
        #expect(app.secretsState == .mixed)
        #expect(app.state == .mixed)
        x.export.toggleSecrets("app")
        app = try #require(x.export.projects.first)
        #expect(app.secretsState == .on)
        #expect(app.accountsState == .off)
        #expect(app.state == .mixed)
        x.export.toggleAccounts("app")
        #expect(x.export.projects.first?.state == .on)
        x.export.toggleProject("app")
        #expect(x.export.projects.first?.state == .off)
        x.export.toggleProject("app")
        #expect(x.export.projects.first?.state == .on)
        #expect(x.export.checkedCount == 3)
    }

    @Test func nothingCheckedDisablesExportAndSendsNothing() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin())
        x.export.password.text = "archive pw"
        x.export.confirmation.text = "archive pw"
        #expect(!x.export.canExport)
        #expect(await x.export.export() == false)
        #expect(x.export.error == .nothingSelected)
        #expect(x.f.panel.savesAsked.isEmpty)
        #expect(await x.sent() == nil)
    }

    @Test func theRequestIsBuiltExactly() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin(keyFile: true))
        x.export.toggleSecret("app", "DB_URL")
        x.export.toggleAccounts("app")
        x.export.toggleProject("web")
        x.export.mustChangePassword = false
        x.export.keyFileInArchive = false
        x.f.panel.saveLocation = URL(fileURLWithPath: "/tmp/hostler-export-test/share.zip")
        x.export.password.text = "archive pw"
        x.export.confirmation.text = "archive pw"
        #expect(x.export.canExport)
        #expect(await x.export.export())
        #expect(x.f.panel.savesAsked == ["hostler-secrets-2027-01-15.zip"])
        let sent = try #require(await x.sent())
        #expect(sent.path == "/tmp/hostler-export-test/share.zip")
        #expect(sent.overwrite == false)
        #expect(sent.password == SecretText("archive pw"))
        #expect(sent.keyFile == .separate)
        #expect(sent.mustChangePassword == false)
        #expect(sent.projects == [
            ExportProject(projectId: "app", secrets: ["DB_URL"], accounts: ["login"]),
            ExportProject(projectId: "web", secrets: ["TOKEN"], accounts: []),
        ])
        let result = try #require(x.export.result)
        #expect(ExportController.resultText(result) == "Exported 2 secrets and 1 accounts to share.zip.")
        #expect(x.export.password.isEmpty && x.export.confirmation.isEmpty)
    }

    @Test func differentPasswordsSendNothing() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin())
        x.export.toggleProject("web")
        x.f.panel.saveLocation = URL(fileURLWithPath: "/tmp/hostler-export-test/share.zip")
        x.export.password.text = "archive pw"
        x.export.confirmation.text = "archive pv"
        #expect(await x.export.export() == false)
        #expect(x.export.error == .passwordsDiffer)
        #expect(x.export.password.isEmpty && x.export.confirmation.isEmpty)
        // Checked before the save panel (T4-R1-8).
        #expect(x.f.panel.savesAsked.isEmpty)
        #expect(await x.sent() == nil)
    }

    @Test func aCancelledSavePanelKeepsTheFields() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin())
        x.export.toggleProject("web")
        x.export.password.text = "archive pw"
        x.export.confirmation.text = "archive pw"
        #expect(await x.export.export() == false)
        #expect(x.export.error == nil)
        #expect(!x.export.password.isEmpty)
        x.export.reset()
        #expect(x.export.password.isEmpty && x.export.confirmation.isEmpty)
    }

    @Test func theExportItselfIsGated() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin())
        // The grant from the gate expired while the person filled the sheet.
        x.f.clock.advance(by: 600)
        x.export.toggleProject("web")
        x.f.panel.saveLocation = URL(fileURLWithPath: "/tmp/hostler-export-test/share.zip")
        x.export.password.text = "archive pw"
        x.export.confirmation.text = "archive pw"
        async let exported = x.export.export()
        try await x.f.answer("correct horse")
        #expect(await exported)
        #expect(await x.f.values.count(.secretsProve) == 2)
    }

    @Test func nothingTypedReachesTheLog() async throws {
        let x = Fixture()
        await x.stock()
        #expect(try await x.begin())
        x.export.toggleProject("web")
        x.f.panel.saveLocation = URL(fileURLWithPath: "/tmp/hostler-export-test/share.zip")
        x.export.password.text = "export-marker-9123"
        x.export.confirmation.text = "export-marker-9123"
        _ = await x.export.export()
        for line in x.f.log.lines { #expect(!line.contains("marker-9123")) }
    }
}
