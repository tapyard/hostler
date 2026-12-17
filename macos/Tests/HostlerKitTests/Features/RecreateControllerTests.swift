import Foundation
import Testing
@testable import HostlerKit

/// "Replace the Database…" (R2.2b): nothing is sent without the checkbox and two matching
/// passwords; the request says "recreate" and carries the key file; a success deletes the saved
/// Touch ID password and names the kept file.
@Suite(.timeLimit(.minutes(1))) @MainActor struct RecreateControllerTests {
    @MainActor struct Fixture {
        let transfer = TransferFixture()
        let keychain = FakeKeychain()
        let touchID: TouchIDUnlock
        let recreate: RecreateController

        init() {
            keychain.items[TouchIDFixture.home] = SecretText("forgotten")
            touchID = TouchIDUnlock(keychain: keychain, home: TouchIDFixture.home,
                                    client: transfer.client, limit: transfer.limit,
                                    log: transfer.log, isLocked: { true })
            touchID.refresh()
            recreate = RecreateController(client: transfer.client, openPanel: transfer.panel,
                                          touchID: touchID, log: transfer.log)
        }

        func sent() async -> RecreateRequest? {
            for request in await transfer.transport.calls.reversed() {
                if case .secretsRecreate(let request) = request { return request }
            }
            return nil
        }
    }

    @Test func replaceIsDisabledUntilTheCheckboxAndBothFields() {
        let f = Fixture()
        #expect(!f.recreate.canReplace)
        f.recreate.password.text = "new"
        f.recreate.confirmation.text = "new"
        #expect(!f.recreate.canReplace)
        f.recreate.understood = true
        #expect(f.recreate.canReplace)
    }

    @Test func withoutTheCheckboxNothingIsSent() async {
        let f = Fixture()
        f.recreate.password.text = "new"
        f.recreate.confirmation.text = "new"
        #expect(await f.recreate.replace(replacedBefore: []) == false)
        #expect(f.recreate.error == .replaceNotConfirmed)
        #expect(f.recreate.password.isEmpty)
        #expect(await f.transfer.transport.calls.isEmpty)
    }

    @Test func differentPasswordsSendNothing() async {
        let f = Fixture()
        f.recreate.understood = true
        f.recreate.password.text = "new"
        f.recreate.confirmation.text = "n3w"
        #expect(await f.recreate.replace(replacedBefore: []) == false)
        #expect(f.recreate.error == .passwordsDiffer)
        #expect(f.recreate.confirmation.isEmpty)
        #expect(await f.transfer.transport.calls.isEmpty)
    }

    @Test func aReplaceSendsRecreateAndDeletesTheSavedPassword() async throws {
        let f = Fixture()
        await f.transfer.transport.set {
            $0.replacedFiles = ["~/.hostler/hostler.kdbx.replaced-20261201T100000Z",
                                "~/.hostler/hostler.kdbx.replaced-20261217T120000Z"]
        }
        f.transfer.panel.file = URL(fileURLWithPath: "/keys/new.keyx")
        await f.recreate.chooseKeyFile()
        f.recreate.understood = true
        f.recreate.password.text = "brand new"
        f.recreate.confirmation.text = "brand new"
        #expect(await f.recreate.replace(
            replacedBefore: ["~/.hostler/hostler.kdbx.replaced-20261201T100000Z"]))
        let sent = try #require(await f.sent())
        #expect(sent.confirm == "recreate")
        #expect(sent.password == SecretText("brand new"))
        #expect(sent.keyFile == "/keys/new.keyx")
        #expect(f.recreate.keptAs == "~/.hostler/hostler.kdbx.replaced-20261217T120000Z")
        #expect(f.keychain.deletes == [TouchIDFixture.home])
        #expect(!f.touchID.isOffered)
        #expect(f.recreate.password.isEmpty && f.recreate.confirmation.isEmpty)
        #expect(!f.recreate.understood)
    }

    @Test func aRefusalShowsTheServicesTextAndKeepsTheSavedPassword() async {
        let f = Fixture()
        await f.transfer.transport.queue(.service(HostlerError(
            code: .badRequest,
            message: "there is no secrets database to replace; create one (hostler unlock)",
            details: .object([:]), recovery: nil)), for: .secretsRecreate)
        f.recreate.understood = true
        f.recreate.password.text = "brand new"
        f.recreate.confirmation.text = "brand new"
        #expect(await f.recreate.replace(replacedBefore: []) == false)
        #expect(f.recreate.error?.errorDescription
            == "there is no secrets database to replace; create one (hostler unlock)")
        #expect(f.keychain.deletes.isEmpty)
    }

    @Test func theSheetNamesTheKeptFileAndItsFolder() {
        let kept = RecreateController.keptName(database: "/Users/someone/.hostler/hostler.kdbx")
        #expect(kept.name == "hostler.kdbx.replaced-<time>")
        #expect(kept.folder == "/Users/someone/.hostler")
    }

    @Test func nothingTypedReachesTheLog() async {
        let f = Fixture()
        f.recreate.understood = true
        f.recreate.password.text = "recreate-marker-2201"
        f.recreate.confirmation.text = "recreate-marker-2201"
        _ = await f.recreate.replace(replacedBefore: [])
        #expect(!f.transfer.log.lines.isEmpty)
        for line in f.transfer.log.lines { #expect(!line.contains("marker-2201")) }
    }
}
