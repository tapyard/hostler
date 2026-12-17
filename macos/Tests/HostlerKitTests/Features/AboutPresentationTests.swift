import Foundation
import Testing
@testable import HostlerKit

@Suite struct AboutPresentationTests {
    static let status = ServiceStatus(serviceVersion: "0.0.9", contractVersion: 8, pid: 4242,
                                      runningHeavy: 0, waitingHeavy: 0,
                                      exe: "/Users/u/.local/bin/hostler")

    @Test func versionLines() {
        #expect(AboutPresentation.appLine(version: "0.0.9", build: "6") == "hostler 0.0.9 (build 6)")
        let live = AboutPresentation.service(state: .live(serviceVersion: "0.0.9"), status: Self.status)
        #expect(live.line == "Service 0.0.9 · contract 8 · pid 4242")
        #expect(live.advice == nil)
        // Not live, or live before the status is read: not connected.
        for state in [ConnectionState.connecting, .notRunning(offer: .typeCommand("hostler service start")),
                      .protocolError("x")] {
            #expect(AboutPresentation.service(state: state, status: Self.status).line == "Service not connected")
        }
        #expect(AboutPresentation.service(state: .live(serviceVersion: "0.0.9"), status: nil).line
                == "Service not connected")
    }

    /// P-12: on a mismatch the store has no status; the versions come from the state.
    @Test func aMismatchBothWays() {
        let older = AboutPresentation.service(
            state: .mismatch(client: 8, service: 9, serviceVersion: "0.1.0", recovery: nil), status: nil)
        #expect(older.line == "Service 0.1.0 · contract 9")
        #expect(older.advice == "The app is older than the service: rebuild it (scripts/macos.sh install).")
        let newer = AboutPresentation.service(
            state: .mismatch(client: 8, service: 7, serviceVersion: "0.0.8", recovery: "x"), status: Self.status)
        #expect(newer.line == "Service 0.0.8 · contract 7")
        #expect(newer.advice == "The service is older than the app: hostler service start replaces it.")
    }

    @Test func memoryRowsTotalsAndFormatting() {
        #expect(AboutPresentation.memoryRows(nil).isEmpty)
        let mib: UInt64 = 1024 * 1024
        let rows = AboutPresentation.memoryRows(
            MemoryFigures(app: 134 * mib, service: nil, ssh: .masters(count: 8, bytes: 24 * mib)))
        #expect(rows.map(\.title) == ["This app", "Service", "ssh connections (8)", "Total"])
        #expect(rows.map(\.value) == [AboutPresentation.bytes(134 * mib), "—",
                                      AboutPresentation.bytes(24 * mib), AboutPresentation.bytes(158 * mib)])
        #expect(AboutPresentation.bytes(134 * mib)
                == ByteCountFormatter.string(fromByteCount: Int64(134 * mib), countStyle: .memory))
        #expect(AboutPresentation.bytes(nil) == "—")
        #expect(AboutPresentation.bytes(0).hasPrefix("0"))
    }

    @Test func notSharedHasNoFigure() {
        let rows = AboutPresentation.memoryRows(MemoryFigures(app: 1, service: 2, ssh: .notShared))
        #expect(rows[2] == .init(title: "ssh connections: not shared for this home", value: nil))
        #expect(rows[3].value == AboutPresentation.bytes(3))
    }

    @Test func updateLines() {
        var update = UpdateStatus(revision: 1, enabled: true, current: "0.0.8", latest: "0.0.9",
                                  available: true, checkedAtMs: 1)
        #expect(AboutPresentation.available(update) == "hostler 0.0.9 is available")
        #expect(AboutPresentation.updateState(update) == "hostler 0.0.9 is available")
        update.available = false
        update.latest = "0.0.8"
        #expect(AboutPresentation.available(update) == nil)
        #expect(AboutPresentation.updateState(update) == "hostler 0.0.8 is the latest version.")
        #expect(AboutPresentation.updateError(update) == nil)
        update.error = "index.crates.io did not answer: timeout"
        #expect(AboutPresentation.updateState(update) == "The last check failed.")
        #expect(AboutPresentation.updateError(update) == "index.crates.io did not answer: timeout")
        // A version found earlier stays, and the error shows beside it.
        update.available = true
        update.latest = "0.0.9"
        #expect(AboutPresentation.updateState(update) == "hostler 0.0.9 is available")
        #expect(AboutPresentation.updateError(update) == "index.crates.io did not answer: timeout")
        update.enabled = false
        update.available = false
        update.error = nil
        #expect(AboutPresentation.updateState(update) == "The update check is off.")
        // Forced off by the service's environment (T5 sets enabled false and this error).
        update.error = AboutPresentation.forcedOffError
        #expect(AboutPresentation.isForcedOff(update))
        #expect(AboutPresentation.updateState(update)
                == "The update check is off: the service runs with HOSTLER_UPDATE_CHECK=0.")
        #expect(AboutPresentation.updateError(update) == nil)
        // An unreadable setting: off, with the service's reason.
        update.error = AboutPresentation.settingUnreadableError
        #expect(!AboutPresentation.isForcedOff(update))
        #expect(AboutPresentation.updateState(update) == "The update check is off.")
        #expect(AboutPresentation.updateError(update) == AboutPresentation.settingUnreadableError)
        #expect(AboutPresentation.updateState(nil) == "The service has not checked for updates yet.")
        // Off: no line in the popover even with a known newer version.
        #expect(AboutPresentation.available(UpdateStatus(revision: 1, enabled: false, current: "0.0.8",
                                                         latest: "0.0.9", available: true)) == nil)
    }

    @Test func updateCommandsPassTheServicesRootUnlessItIsCargos() {
        let tail = """
            hostler service start
            # then, in your hostler checkout:
            git pull && scripts/macos.sh install
            """
        #expect(AboutPresentation.updateCommands(exe: "/Users/u/.local/bin/hostler", homeDirectory: "/Users/u")
                == "cargo install hostler --locked --root /Users/u/.local\n" + tail)
        #expect(AboutPresentation.updateCommands(exe: "/Users/u/.cargo/bin/hostler", homeDirectory: "/Users/u")
                == "cargo install hostler --locked\n" + tail)
        #expect(AboutPresentation.updateCommands(exe: nil, homeDirectory: "/Users/u")
                == "cargo install hostler --locked\n" + tail)
        #expect(AboutPresentation.updateCommands(exe: "/Users/u/My Tools/bin/hostler", homeDirectory: "/Users/u")
                .hasPrefix("cargo install hostler --locked --root '/Users/u/My Tools'\n"))
        // A custom home: `hostler service start` names it, quoted as the Start offer does.
        let home = SocketLocator.location(home: "/Users/u/my home's", euid: 501)
        let forHome = AboutPresentation.forHome(home, environment: ["HOME": "/Users/u"], euid: 501)
        let custom = AboutPresentation.updateCommands(exe: "/Users/u/My Tools/bin/hostler",
                                                      homeDirectory: "/Users/u", forHome: forHome)
        #expect(custom.contains("\nHOSTLER_HOME='/Users/u/my home'\\''s' hostler service start\n"))
        #expect(custom.hasPrefix("cargo install hostler --locked --root '/Users/u/My Tools'\n"))
        // The default home: unchanged.
        let defaultHome = AboutPresentation.forHome(SocketLocator.location(home: "/Users/u/.hostler", euid: 501),
                                                    environment: ["HOME": "/Users/u"], euid: 501)
        #expect(AboutPresentation.updateCommands(exe: nil, homeDirectory: "/Users/u", forHome: defaultHome)
                == "cargo install hostler --locked\n" + tail)
        let advice = AboutPresentation.service(
            state: .mismatch(client: 8, service: 7, serviceVersion: "0.0.8", recovery: nil), status: nil,
            forHome: forHome).advice
        #expect(advice == "The service is older than the app: HOSTLER_HOME='/Users/u/my home'\\''s' hostler service start replaces it.")
        // Review T6-4: no connected status (dropped before the next hello), no offer — not
        // commands that lose the service's `--root`; with it, its root.
        let found = UpdateStatus(revision: 1, enabled: true, current: "0.0.8", latest: "0.0.9", available: true)
        #expect(AboutPresentation.updateOffer(found, status: nil, homeDirectory: "/Users/u") == nil)
        #expect(AboutPresentation.updateOffer(found, status: Self.status, homeDirectory: "/Users/u")?
                    .hasPrefix("cargo install hostler --locked --root /Users/u/.local\n") == true)
        // The next run with checks off: nothing available, no offer.
        let off = UpdateStatus(revision: 0, enabled: false, current: "0.0.8", latest: "0.0.9", available: false)
        #expect(AboutPresentation.updateOffer(off, status: Self.status, homeDirectory: "/Users/u") == nil)
        // Not in a `bin` folder (a checkout's target/debug): no root.
        #expect(AboutPresentation.updateCommands(exe: "/src/hostler/target/debug/hostler", homeDirectory: "/Users/u")
                .hasPrefix("cargo install hostler --locked\n"))
    }
}
