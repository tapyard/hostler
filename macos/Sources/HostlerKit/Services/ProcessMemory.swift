import CryptoKit
import Darwin
import Foundation

/// What the About window needs to know about a process, behind a protocol so the master scan is
/// tested with a fake table (plan P7d R3, P-1).
public protocol ProcessTable: Sendable {
    /// Physical footprint in bytes (Activity Monitor's "Memory"); `nil` when it cannot be read.
    func footprint(of pid: Int32) -> UInt64?
    /// Every process id.
    func pids() -> [Int32]
    /// The executable's path.
    func path(of pid: Int32) -> String?
    func parent(of pid: Int32) -> Int32?
    /// The first argv string, as the process left it (a `setproctitle`d title for ssh masters).
    func firstArgument(of pid: Int32) -> String?
}

/// The figures the About window shows, in bytes; `nil` where a process could not be read.
public struct MemoryFigures: Equatable, Sendable {
    public enum Ssh: Equatable, Sendable {
        /// The home's control folder is too long even under `/tmp`: no masters exist.
        case notShared
        case masters(count: Int, bytes: UInt64)
    }

    public var app: UInt64?
    public var service: UInt64?
    public var ssh: Ssh

    public init(app: UInt64?, service: UInt64?, ssh: Ssh) {
        self.app = app
        self.service = service
        self.ssh = ssh
    }

    /// The sum of every figure read.
    public var total: UInt64 {
        var sum = (app ?? 0) + (service ?? 0)
        if case .masters(_, let bytes) = ssh { sum += bytes }
        return sum
    }
}

/// Reads the app's, the service's and this home's ssh masters' footprints by pid.
public struct ProcessMemory: Sendable {
    /// `paths.rs`'s `MAX_SSH_CONTROL_DIR_LEN` (103 - 1 - 40 - 17).
    public static let maxSshControlDirLength = 45

    let table: any ProcessTable
    let ownPid: Int32
    /// `<dir>/` of this home's masters, `nil` without connection sharing.
    let controlPrefix: String?

    public init(table: any ProcessTable = LiveProcessTable(), home: String,
                uid: UInt32 = geteuid(), ownPid: Int32 = getpid()) {
        self.init(table: table, controlDir: Self.sshControlDir(home: home, uid: uid), ownPid: ownPid)
    }

    init(table: any ProcessTable, controlDir: String?, ownPid: Int32) {
        self.table = table
        self.ownPid = ownPid
        controlPrefix = controlDir.map { $0 + "/" }
    }

    /// The folder this home's masters live in, or `nil` when the service shares no connection:
    /// `paths.rs`'s `ssh_control_dir` — `<home>/ssh` when it is at most 45 bytes, else
    /// `/tmp/hostler-<uid>-<first 8 bytes of SHA-256(home) as hex>/ssh` when that is, else none
    /// (unreachable with a 32-bit uid at 45 bytes; kept as `paths.rs` has it) — then
    /// `machines/run.rs`'s `Control::new`, which shares nothing for a folder holding a control
    /// character, `"`, `\`, `%` or `$` (ssh would expand or split it).
    public static func sshControlDir(home: String, uid: UInt32,
                                     limit: Int = maxSshControlDirLength) -> String? {
        let beside = (home.hasSuffix("/") ? home : home + "/") + "ssh"
        let hash = SHA256.hash(data: Data(home.utf8)).prefix(8).map { String(format: "%02x", $0) }
            .joined()
        let fallback = "/tmp/hostler-\(uid)-\(hash)/ssh"
        guard let dir = [beside, fallback].first(where: { $0.utf8.count <= limit }) else { return nil }
        let plain = dir.unicodeScalars.allSatisfy {
            // Rust's `char::is_control`: general category Cc only (not Cf).
            $0.properties.generalCategory != .control && !"\"\\%$".unicodeScalars.contains($0)
        }
        return plain ? dir : nil
    }

    /// `ssh: <dir>/<%C: 40 lowercase hex> [mux]`, trailing padding removed: exactly one
    /// component under the folder, so a master of a home nested inside it does not count.
    func isMasterTitle(_ argument: String, prefix: String) -> Bool {
        var title = Substring(argument)
        while title.last == " " { title.removeLast() }
        let head = "ssh: " + prefix
        let tail = " [mux]"
        guard title.hasPrefix(head), title.hasSuffix(tail),
              title.count >= head.count + tail.count else { return false }
        let hash = title.dropFirst(head.count).dropLast(tail.count)
        return hash.count == 40 && hash.allSatisfy { $0.isASCII && ($0.isNumber || ("a"..."f").contains($0)) }
    }

    /// This home's `ControlPersist` masters: an ssh executable, reparented to launchd, whose
    /// title reads `ssh: <dir>/<40 hex> [mux]`.
    public func sshMasters() -> [Int32] {
        guard let prefix = controlPrefix else { return [] }
        return table.pids().filter { pid in
            guard table.path(of: pid)?.hasSuffix("/ssh") == true, table.parent(of: pid) == 1,
                  let argument = table.firstArgument(of: pid) else { return false }
            return isMasterTitle(argument, prefix: prefix)
        }
    }

    public func read(servicePid: Int32?) -> MemoryFigures {
        let ssh: MemoryFigures.Ssh
        if controlPrefix == nil {
            ssh = .notShared
        } else {
            let masters = sshMasters()
            ssh = .masters(count: masters.count,
                           bytes: masters.compactMap(table.footprint(of:)).reduce(0, +))
        }
        return MemoryFigures(app: table.footprint(of: ownPid),
                             service: servicePid.flatMap(table.footprint(of:)), ssh: ssh)
    }
}

/// The live table: libproc and `sysctl(KERN_PROCARGS2)`.
public struct LiveProcessTable: ProcessTable {
    public init() {}

    public func footprint(of pid: Int32) -> UInt64? {
        var info = rusage_info_v2()
        let result = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) {
                proc_pid_rusage(pid, RUSAGE_INFO_V2, $0)
            }
        }
        return result == 0 ? info.ri_phys_footprint : nil
    }

    public func pids() -> [Int32] {
        let count = proc_listallpids(nil, 0)
        guard count > 0 else { return [] }
        // Room for processes started between the two calls.
        var pids = [Int32](repeating: 0, count: Int(count) + 64)
        let filled = pids.withUnsafeMutableBytes {
            proc_listallpids($0.baseAddress, Int32($0.count))
        }
        return filled > 0 ? Array(pids.prefix(Int(filled))) : []
    }

    public func path(of pid: Int32) -> String? {
        var buffer = [UInt8](repeating: 0, count: Int(MAXPATHLEN) * 4)
        let length = proc_pidpath(pid, &buffer, UInt32(buffer.count))
        guard length > 0 else { return nil }
        return String(decoding: buffer.prefix(Int(length)), as: UTF8.self)
    }

    public func parent(of pid: Int32) -> Int32? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size else { return nil }
        return Int32(info.pbi_ppid)
    }

    /// `KERN_PROCARGS2`: argc, the executable's path, NUL padding, then argv.
    public func firstArgument(of pid: Int32) -> String? {
        var mib: [Int32] = [CTL_KERN, KERN_PROCARGS2, pid]
        var size = 0
        guard sysctl(&mib, 3, nil, &size, nil, 0) == 0, size > MemoryLayout<Int32>.size else {
            return nil
        }
        var buffer = [UInt8](repeating: 0, count: size)
        guard sysctl(&mib, 3, &buffer, &size, nil, 0) == 0 else { return nil }
        let bytes = buffer.prefix(size).dropFirst(MemoryLayout<Int32>.size)
        guard let pathEnd = bytes.firstIndex(of: 0),
              let start = bytes[pathEnd...].firstIndex(where: { $0 != 0 }) else { return nil }
        let end = bytes[start...].firstIndex(of: 0) ?? bytes.endIndex
        return String(decoding: bytes[start..<end], as: UTF8.self)
    }
}
