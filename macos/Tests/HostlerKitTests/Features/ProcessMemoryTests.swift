import Foundation
import Testing
@testable import HostlerKit

/// A process table from a list (plan P7d T6: the master scan with a fake table).
struct FakeProcessTable: ProcessTable {
    struct Row {
        var path: String
        var parent: Int32
        var argument: String
        var footprint: UInt64?
    }

    var rows: [Int32: Row]

    func footprint(of pid: Int32) -> UInt64? { rows[pid]?.footprint }
    func pids() -> [Int32] { rows.keys.sorted() }
    func path(of pid: Int32) -> String? { rows[pid]?.path }
    func parent(of pid: Int32) -> Int32? { rows[pid]?.parent }
    func firstArgument(of pid: Int32) -> String? { rows[pid]?.argument }
}

@Suite struct ProcessMemoryTests {
    static let hash = String(repeating: "0123456789", count: 4)
    /// As `ps` shows a master: the title padded with spaces.
    static func title(_ dir: String) -> String { "ssh: \(dir)/\(hash) [mux]" + String(repeating: " ", count: 20) }

    static let table = FakeProcessTable(rows: [
        10: .init(path: "/Applications/Hostler.app/Contents/MacOS/Hostler", parent: 1, argument: "Hostler",
                  footprint: 140_000_000),
        20: .init(path: "/Users/u/.local/bin/hostler", parent: 1, argument: "hostler", footprint: 13_000_000),
        // This home's two masters.
        30: .init(path: "/usr/bin/ssh", parent: 1, argument: title("/tmp/h/ssh"), footprint: 3_000_000),
        31: .init(path: "/opt/homebrew/bin/ssh", parent: 1, argument: title("/tmp/h/ssh"), footprint: 2_000_000),
        // A foreground probe: ppid is the service, ControlPath in its argv.
        40: .init(path: "/usr/bin/ssh", parent: 20,
                  argument: "ssh -o ControlPath=/tmp/h/ssh/%C -o ControlMaster=auto box",
                  footprint: 1_000_000),
        // Another home's master, one whose dir only starts like ours, and a non-ssh with the title.
        50: .init(path: "/usr/bin/ssh", parent: 1, argument: title("/tmp/other/ssh"), footprint: 9_000_000),
        51: .init(path: "/usr/bin/ssh", parent: 1, argument: title("/tmp/h/ssh2"), footprint: 9_000_000),
        52: .init(path: "/usr/bin/sshd", parent: 1, argument: title("/tmp/h/ssh"), footprint: 9_000_000),
        // A valid master title whose parent is not launchd (only the parent changed).
        41: .init(path: "/usr/bin/ssh", parent: 20, argument: title("/tmp/h/ssh"), footprint: 9_000_000),
        // The master of a home nested inside this one's folder: `/tmp/h/ssh/other` as a home.
        53: .init(path: "/usr/bin/ssh", parent: 1, argument: title("/tmp/h/ssh/other/ssh"), footprint: 9_000_000),
        // Not a 40-hex %C: too short, upper case.
        54: .init(path: "/usr/bin/ssh", parent: 1, argument: "ssh: /tmp/h/ssh/0123abcd [mux]", footprint: 9_000_000),
        55: .init(path: "/usr/bin/ssh", parent: 1, argument: "ssh: /tmp/h/ssh/\(String(repeating: "A", count: 40)) [mux]",
                  footprint: 9_000_000),
        // A master whose footprint cannot be read: counted, adds nothing.
        60: .init(path: "/usr/bin/ssh", parent: 1, argument: title("/tmp/h/ssh"), footprint: nil),
    ])

    @Test func aMasterIsCountedOnlyWithThisHomesDirParentOneAnSshPathAndTheMuxTitle() {
        let memory = ProcessMemory(table: Self.table, home: "/tmp/h", uid: 501, ownPid: 10)
        #expect(memory.sshMasters() == [30, 31, 60])
        let figures = memory.read(servicePid: 20)
        #expect(figures == MemoryFigures(app: 140_000_000, service: 13_000_000,
                                         ssh: .masters(count: 3, bytes: 5_000_000)))
        #expect(figures.total == 158_000_000)
    }

    @Test func anUnreadablePidIsNil() {
        let memory = ProcessMemory(table: Self.table, home: "/tmp/h", uid: 501, ownPid: 99)
        let figures = memory.read(servicePid: 98)
        #expect(figures.app == nil)
        #expect(figures.service == nil)
        #expect(memory.read(servicePid: nil).service == nil)
    }

    /// `paths.rs`'s `ssh_control_dir`: `<home>/ssh` up to 45 bytes, else the `/tmp` folder of the
    /// socket fallback, else none.
    @Test func theControlDirFollowsThe45ByteRule() {
        #expect(ProcessMemory.sshControlDir(home: "/Users/someone/.hostler", uid: 501) == "/Users/someone/.hostler/ssh")
        let fits = "/" + String(repeating: "a", count: 40) // + "/ssh" = 45 bytes
        #expect(ProcessMemory.sshControlDir(home: fits, uid: 501) == fits + "/ssh")
        let long = "/" + String(repeating: "a", count: 41)
        // SHA-256 of the home's bytes, first 8 bytes as hex, as paths.rs's `home_hash`.
        #expect(ProcessMemory.sshControlDir(home: long, uid: 501)
                == "/tmp/hostler-501-6a91f1f6db0abbc9/ssh")
        // Past the limit both ways: no sharing.
        #expect(ProcessMemory.sshControlDir(home: long, uid: 501, limit: 36) == nil)
        // A folder ssh would expand or split on (machines/run.rs `Control::new`): no sharing.
        for bad in ["/tmp/a%b", "/tmp/a$HOME", "/tmp/a\"b", "/tmp/a\\b", "/tmp/a\nb"] {
            #expect(ProcessMemory.sshControlDir(home: bad, uid: 501) == nil, "\(bad)")
        }
        #expect(ProcessMemory.sshControlDir(home: "/Users/a b", uid: 501) == "/Users/a b/ssh")
        // A format character (Cf, here U+200D) is not a control character for Rust: it shares.
        #expect(ProcessMemory.sshControlDir(home: "/tmp/a\u{200D}b", uid: 501) == "/tmp/a\u{200D}b/ssh")
        #expect(ProcessMemory.sshControlDir(home: "/tmp/a\u{7F}b", uid: 501) == nil)
        // The check applies to the fallback too; its name is hex, so a long odd home still shares.
        let longOdd = "/" + String(repeating: "%", count: 41)
        #expect(ProcessMemory.sshControlDir(home: longOdd, uid: 501)?.hasPrefix("/tmp/hostler-501-") == true)
    }

    @Test func withoutSharingTheSshRowSaysSo() {
        let memory = ProcessMemory(table: Self.table, controlDir: nil, ownPid: 10)
        #expect(memory.sshMasters().isEmpty)
        #expect(memory.read(servicePid: 20).ssh == .notShared)
        #expect(ProcessMemory(table: Self.table, home: "/tmp/a%b", uid: 501, ownPid: 10)
                    .read(servicePid: 20).ssh == .notShared)
    }

    /// The live table reads this very process.
    @Test func theLiveTableReadsThisProcess() throws {
        let table = LiveProcessTable()
        let pid = getpid()
        #expect(try #require(table.footprint(of: pid)) > 0)
        #expect(table.pids().contains(pid))
        #expect(table.path(of: pid) != nil)
        #expect(table.parent(of: pid) == getppid())
        #expect(table.firstArgument(of: pid) != nil)
        #expect(table.footprint(of: -1) == nil)
    }
}
