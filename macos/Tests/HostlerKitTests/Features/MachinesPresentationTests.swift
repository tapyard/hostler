import Foundation
import Testing
@testable import HostlerKit

/// The Machines section (P7): the table's rows and states, the page's empty states, the detail's
/// facts and disks, the history series, the popover's summary, and the power confirmations and
/// requests (background sends; `force` only for a machine hostler cannot wake).
@Suite(.timeLimit(.minutes(1))) @MainActor struct MachinesPresentationTests {
    static let minute: Int64 = 60_000

    static func metrics(cpu: UInt8? = 3, memory: UInt8? = 54, disks: [DiskUsage]? = nil,
                        busy: UInt8? = 1, read: UInt64? = 8000, write: UInt64? = 0,
                        uptime: UInt64? = 7_717_950) -> MachineMetrics {
        MachineMetrics(
            hostname: "vps1", osName: "Ubuntu 22.04.5 LTS", uptimeS: uptime, cpus: 4, cpuPercent: cpu,
            loadX100: [39, 17, 6], memoryTotalBytes: 1_000_000_000,
            memoryAvailableBytes: 467_000_000, memoryPercent: memory,
            swapTotalBytes: 1_100_000_000, swapUsedBytes: 93_000_000,
            disks: disks ?? [
                DiskUsage(mount: "/", totalBytes: 10_500_000_000, freeBytes: 3_700_000_000,
                          usedPercent: 63),
                DiskUsage(mount: "/data", totalBytes: 2_000_000_000_000,
                          freeBytes: 100_000_000_000, usedPercent: 95),
            ],
            diskBusyPercent: busy, diskReadBps: read, diskWriteBps: write)
    }

    // MARK: Thresholds

    @Test func aDiskAlertEditsThatDisksThresholdsAndSaysWhetherTheAlertGoes() throws {
        let alert = MachineAlert(kind: .disk, message: "/data is 95% full (100 GB free)",
                                 limit: AlertLimit(percent: 90, freeBytes: 200_000_000_000),
                                 mount: "/data")
        let machine = Mk.machine("mbp", alerts: [alert], metrics: Self.metrics())
        let edit = try #require(ThresholdEdit(alert: alert, machine: machine))
        #expect(edit.title == "Disk alert on mbp: /data")
        #expect((edit.percent, edit.freeGB, edit.currentPercent) == (90, 200, 95))
        #expect(!edit.diskHasOwn)
        #expect(edit.percentToClear == 96)
        #expect(edit.wouldAlert(percent: 95, freeGB: 200))
        #expect(!edit.wouldAlert(percent: 96, freeGB: 200))
        // Either limit clears it: 100 GB free is not under 100 GB.
        #expect(!edit.wouldAlert(percent: 90, freeGB: 100))
        #expect(edit.request(percent: 97, freeGB: 200)
            == ThresholdsRequest(machine: "mbp", diskFreeBytes: 200_000_000_000, diskPercent: 97,
                                 mount: "/data"))
        #expect(edit.request(percent: 0, freeGB: 200) == nil)
        #expect(edit.request(percent: 97, freeGB: -1) == nil)
        #expect(edit.command(percent: 97, freeGB: 200)
            == "hostler machines threshold mbp --disk /data --disk-percent 97")
        #expect(edit.command(percent: 97, freeGB: 2.5)
            == "hostler machines threshold mbp --disk /data --disk-percent 97 --disk-free-gb 2.5")
        #expect(edit.resetRequest == ThresholdsRequest(machine: "mbp", reset: true, mount: "/data"))

        // A mount that needs quoting; a disk with thresholds of its own.
        var spaced = alert
        spaced.mount = "/Volumes/My Disk"
        var metrics = Self.metrics()
        metrics.disks[1].mount = "/Volumes/My Disk"
        let own = Mk.machine("mbp", metrics: metrics, thresholds: Mk.thresholds(disks: [
            DiskThresholds(mount: "/Volumes/My Disk", ownThresholds: true, diskPercent: 90,
                           diskFreeBytes: 200_000_000_000),
        ]))
        let edit2 = try #require(ThresholdEdit(alert: spaced, machine: own))
        #expect(edit2.diskHasOwn)
        // An entry with only the alert switch has nothing to go back from (P-16).
        let switchOnly = Mk.machine("mbp", metrics: metrics, thresholds: Mk.thresholds(disks: [
            DiskThresholds(mount: "/Volumes/My Disk", diskPercent: 90,
                           diskFreeBytes: 200_000_000_000, alert: true),
        ]))
        #expect(try #require(ThresholdEdit(alert: spaced, machine: switchOnly)).diskHasOwn == false)
        #expect(edit2.command(percent: 97, freeGB: 200)
            == "hostler machines threshold mbp --disk '/Volumes/My Disk' --disk-percent 97")
    }

    @Test func memoryAndCpuAlertsEditTheMachinesPercentAndUnreachableHasNone() throws {
        let memory = MachineAlert(kind: .memory, message: "memory is 96% used",
                                  limit: AlertLimit(percent: 95))
        let machine = Mk.machine("m1", metrics: Self.metrics(cpu: 97, memory: 96))
        let edit = try #require(ThresholdEdit(alert: memory, machine: machine))
        #expect(edit.freeGB == nil)
        #expect(edit.wouldAlert(percent: 96, freeGB: nil))
        #expect(!edit.wouldAlert(percent: 97, freeGB: nil))
        #expect(edit.request(percent: 98, freeGB: nil) == ThresholdsRequest(machine: "m1", memoryPercent: 98))
        #expect(edit.command(percent: 98, freeGB: nil) == "hostler machines threshold m1 --memory-percent 98")

        let cpu = MachineAlert(kind: .cpu, message: "CPU is 97% busy", limit: AlertLimit(percent: 95))
        let cpuEdit = try #require(ThresholdEdit(alert: cpu, machine: machine))
        #expect(cpuEdit.request(percent: 99, freeGB: nil) == ThresholdsRequest(machine: "m1", cpuPercent: 99))
        #expect(cpuEdit.percentToClear == 98)

        #expect(ThresholdEdit(alert: MachineAlert(kind: .unreachable, message: "gone"), machine: machine) == nil)
        // An alert from an older service, without its limit: nothing to edit.
        #expect(ThresholdEdit(alert: MachineAlert(kind: .disk, message: "/ is full"), machine: machine) == nil)
    }

    // MARK: State

    @Test func theStateSaysAPendingActionFirstThenTheReadState() {
        #expect(MachineStatus.of(Mk.machine("a")).text == "online")
        #expect(MachineStatus.of(Mk.machine("a", state: .offline)).text == "offline")
        #expect(MachineStatus.of(Mk.machine("a", state: .unknown)).text == "not read yet")
        let texts = PowerAction.allCases.map {
            MachineStatus.of(Mk.machine("a", pending: PendingPower(action: $0, sinceMs: Mk.now))).text
        }
        #expect(texts == ["waking", "going to sleep", "hibernating", "shutting down", "rebooting"])
        #expect(MachineStatus.of(Mk.machine("a", pending: PendingPower(action: .wake, sinceMs: 1)))
            .phase == .changing)

        var server = Mk.machine("vps", state: .offline)
        server.alwaysOn = true
        #expect(MachineStatus.of(server).isProblem)
        #expect(!MachineStatus.of(Mk.machine("desk", state: .offline)).isProblem)
    }

    // MARK: Rows

    @Test func anOnlineRowShowsTheLiveReadAndTheFullestDisk() {
        var machine = Mk.machine("vps1", metrics: Self.metrics(), title: "VPS in Amsterdam", group: "vps",
                                 host: "vps1.example.net")
        machine.alerts = [MachineAlert(kind: .disk, message: "/data is 95% full")]
        let row = machineRow(machine, nowMs: Mk.now)
        #expect(row.name == "vps1")
        #expect(row.subtitle == "VPS in Amsterdam · Linux · vps1.example.net")
        #expect(row.group == "vps")
        #expect(row.status.text == "online")
        #expect(row.cpuText == "3%")
        #expect(row.memoryText == "54% of \(MachineText.bytes(1_000_000_000))")
        #expect(row.diskPercent == 95)
        #expect(row.diskMount == "/data")
        #expect(row.diskText == "95% · \(MachineText.bytes(100_000_000_000)) free")
        #expect(row.ioText == "1%")
        #expect(row.uptimeText == "89 d")
        #expect(row.alerts.count == 1)
    }

    @Test func theRowShowsTheMainDiskWithItsMountInTheTooltip() {
        var machine = Mk.machine("vps1", metrics: Self.metrics())
        machine.mainDisk = "/"
        let row = machineRow(machine, nowMs: Mk.now)
        #expect(row.diskPercent == 63)
        #expect(row.diskMount == "/")
        #expect(row.diskText == "63% · \(MachineText.bytes(3_700_000_000)) free")
        // A main disk the read does not have (the service never says so; the fullest then).
        machine.mainDisk = "/gone"
        #expect(machineRow(machine, nowMs: Mk.now).diskMount == "/data")
    }

    @Test func withoutABusyFigureDiskIOIsTheTraffic() {
        let row = machineRow(Mk.machine("mac", metrics: Self.metrics(busy: nil, read: 6000, write: 2000)),
                             nowMs: Mk.now)
        #expect(row.ioText == "\(MachineText.bytes(8000))/s")
        let none = machineRow(Mk.machine("w", metrics: Self.metrics(busy: nil, read: nil, write: nil)),
                              nowMs: Mk.now)
        #expect(none.ioText == nil)
        #expect(none.ioSortKey == -1)
        // Any busy figure sorts before traffic-only figures, which sort among themselves.
        #expect(machineRow(Mk.machine("b", metrics: Self.metrics(busy: 100)), nowMs: Mk.now).ioSortKey
            < row.ioSortKey)
    }

    @Test func anOfflineRowShowsNoStaleReadAndWhenItWasSeen() {
        let machine = Mk.machine("desk", state: .offline, metrics: Self.metrics(),
                                 lastSeenMs: Mk.now - 3 * 3_600_000)
        let row = machineRow(machine, nowMs: Mk.now)
        #expect(row.cpuText == nil)
        #expect(row.memoryText == nil)
        #expect(row.diskText == nil)
        #expect(row.ioText == nil)
        #expect(row.uptimeText == "seen 3 h ago")
        #expect(machineRow(Mk.machine("n", state: .unknown, lastSeenMs: nil), nowMs: Mk.now)
            .uptimeText == nil)
        #expect(machineRow(Mk.machine("j", state: .offline, lastSeenMs: Mk.now - 5000), nowMs: Mk.now)
            .uptimeText == "seen just now")
    }

    @Test func sortKeysPutUnknownValuesLast() {
        let rows = machineRows(Mk.machines(seq: 1, [
            Mk.machine("b", state: .offline, group: "z"),
            Mk.machine("a", metrics: Self.metrics(cpu: 50), group: nil),
            Mk.machine("c", pending: PendingPower(action: .reboot, sinceMs: Mk.now)),
        ]), nowMs: Mk.now)
        #expect(rows.map(\.name) == ["b", "a", "c"])
        #expect(rows.sorted { $0.stateSortRank < $1.stateSortRank }.map(\.name) == ["a", "c", "b"])
        #expect(rows.sorted { $0.cpuSortKey > $1.cpuSortKey }.first?.name == "a")
        #expect(rows.sorted { $0.groupSortKey < $1.groupSortKey }.map(\.name).first == "b")
        #expect(machineRows(nil, nowMs: Mk.now).isEmpty)
    }

    @Test func sizesReadLikeTheCLI() {
        let en = Locale(identifier: "en_US")
        #expect(MachineText.bytes(106_100_000_000, locale: en) == "106.1 GB")
        #expect(MachineText.bytes(3_000_000_000, locale: en) == "3 GB")
        #expect(MachineText.bytes(2_000_000_000_000, locale: en) == "2 TB")
        #expect(MachineText.bytes(466_685_952, locale: en) == "467 MB")
        #expect(MachineText.bytes(8192, locale: en) == "8 kB")
    }

    @Test func uptimeReadsLikeTheCLI() {
        #expect(MachineText.duration(seconds: 40) == "40 s")
        #expect(MachineText.duration(seconds: 12 * 60) == "12 min")
        #expect(MachineText.duration(seconds: 5 * 3600) == "5 h")
        #expect(MachineText.duration(seconds: 3 * 86_400 + 5) == "3 d")
    }

    // MARK: The page and the counts

    @Test func thePageSaysReadingNotConfiguredEmptyOrMachines() {
        #expect(MachinesPage(nil) == .reading)
        #expect(MachinesPage(Mk.machines(seq: 1, configured: false))
            == .notConfigured(configPath: "/home/u/hostler/machines.toml"))
        #expect(MachinesPage(Mk.machines(seq: 1)) == .empty(configPath: "/home/u/hostler/machines.toml"))
        #expect(MachinesPage(Mk.machines(seq: 1, [Mk.machine("a")])) == .machines)
        #expect(machinesExampleCommand == "hostler machines config --example")
    }

    @Test func theCountsLeaveOutZerosAndCountAlerts() {
        let alert = MachineAlert(kind: .cpu, message: "busy")
        let counts = MachineCounts([
            Mk.machine("a", alerts: [alert, alert]), Mk.machine("b"),
            Mk.machine("c", state: .offline), Mk.machine("d", state: .unknown),
        ])
        #expect(counts.text == "2 online · 1 offline · 1 not read yet · 2 alerts")
        #expect(MachineCounts([Mk.machine("a")]).text == "1 online")
        #expect(MachineCounts([Mk.machine("a", alerts: [alert])]).text == "1 online · 1 alert")
    }

    @Test func thePopoverSummaryIsOnlyForAConfiguredFileAndKeepsAFewAlerts() {
        #expect(MachinesSummary(nil) == nil)
        #expect(MachinesSummary(Mk.machines(seq: 1, configured: false)) == nil)
        let alerts = (1...5).map { MachineAlert(kind: .disk, message: "disk \($0)") }
        let summary = MachinesSummary(Mk.machines(seq: 1, [
            Mk.machine("a", alerts: alerts), Mk.machine("b", state: .offline),
        ], configError: "line 3: unknown key"))
        #expect(summary?.title == "Machines: 1 online · 1 offline")
        #expect(summary?.alerts.map(\.message) == ["disk 1", "disk 2", "disk 3"])
        #expect(summary?.alerts.first?.machine == "a")
        #expect(summary?.more == 2)
        #expect(summary?.configError == "line 3: unknown key")
    }

    // MARK: The detail

    @Test func theDetailFactsFollowHostlerMachinesShow() {
        let machine = Mk.machine("vps1", metrics: Self.metrics())
        let facts = MachineFacts.of(machine, nowMs: Mk.now + 3 * Self.minute)
        #expect(facts.system == "Ubuntu 22.04.5 LTS · vps1")
        #expect(facts.uptime == "89 d")
        #expect(facts.cpu == "3% · 4 CPUs")
        #expect(facts.load == "0.39 0.17 0.06")
        #expect(facts.memory == "54% used of \(MachineText.bytes(1_000_000_000)) · \(MachineText.bytes(467_000_000)) available")
        #expect(facts.swap == "\(MachineText.bytes(93_000_000)) used of \(MachineText.bytes(1_100_000_000))")
        #expect(facts.diskIO == "1% busy · \(MachineText.bytes(8000))/s read · \(MachineText.bytes(0))/s written")
        #expect(facts.read == "3 min ago")
        #expect(MachineFacts.of(Mk.machine("x"), nowMs: Mk.now) == MachineFacts(read: "just now"))
    }

    @Test func everyDiskHasABarAndItsText() {
        let rows = diskRows(Self.metrics())
        #expect(rows.map(\.mount) == ["/", "/data"])
        #expect(rows.map(\.fraction) == [0.63, 0.95])
        #expect(rows[0].text == "63% used · \(MachineText.bytes(3_700_000_000)) free of \(MachineText.bytes(10_500_000_000))")
        #expect(diskRows(nil).isEmpty)
        #expect(rows.allSatisfy { !$0.system && !$0.main && !$0.alerts && $0.marks.isEmpty })
    }

    @Test func diskRowsCarryTheirMarksAndTheSwitchSendsTheDefaultWhereItMatches() {
        var metrics = Self.metrics()
        metrics.disks[0].system = true
        metrics.disks[0].alerts = true
        let rows = diskRows(metrics, mainDisk: "/data")
        #expect(rows.map(\.marks) == [["System"], ["Main"]])
        #expect(rows.map(\.alerts) == [true, false])
        #expect(rows[0].accessibilityText.hasPrefix("/, System: 63% used"))
        // The system disk: off is explicit, on is the default again; another disk the opposite.
        #expect(rows[0].alertRequest(machine: "m", on: false)
            == ThresholdsRequest(machine: "m", alert: .off, mount: "/"))
        #expect(rows[0].alertRequest(machine: "m", on: true)
            == ThresholdsRequest(machine: "m", alert: .default, mount: "/"))
        #expect(rows[1].alertRequest(machine: "m", on: true)
            == ThresholdsRequest(machine: "m", alert: .on, mount: "/data"))
        #expect(rows[1].alertRequest(machine: "m", on: false)
            == ThresholdsRequest(machine: "m", alert: .default, mount: "/data"))
        #expect(rows[1].alertCommand(machine: "m", on: true) == "hostler machines alerts m /data on")
        #expect(diskRows(metrics, mainDisk: "/").map(\.marks) == [["System", "Main"], []])
    }

    @Test func theMainDiskPickerOffersTheSystemDiskThenEveryMount() {
        var metrics = Self.metrics()
        metrics.disks[0].system = true
        var machine = Mk.machine("m", metrics: metrics)
        #expect(mainDiskOptions(machine).map(\.mount) == [nil, "/", "/data"])
        #expect(mainDiskOptions(machine).map(\.title) == ["System disk (/)", "/", "/data"])
        #expect(mainDiskOptions(machine).map(\.id) == ["", "/", "/data"])
        // A configured disk that is unplugged stays choosable; no system disk read: no mount.
        machine.mainDiskSetting = "/Volumes/Backup"
        machine.metrics?.disks[0].system = false
        #expect(mainDiskOptions(machine).map(\.title)
            == ["System disk", "/", "/data", "/Volumes/Backup"])
        #expect(mainDiskOptions(Mk.machine("x")).map(\.title) == ["System disk"])
    }

    @Test func thePickerSendsTheMainDiskAndShowsTheServicesRefusal() async {
        let f = WindowFixture()
        let error = HostlerError(code: .badRequest, message: "mount \"\": a mount point is 1–255 characters",
                                 details: .object([:]), recovery: nil)
        await f.transport.fail(.machinesMainDisk, with: .service(error))
        #expect(await f.machines.setMainDisk(machine: "m", mount: "/data")
            == .app(.service(message: error.message, recovery: nil)))
        #expect(await f.transport.calls
            == [.machinesMainDisk(MainDiskRequest(machine: "m", mount: "/data"))])
    }

    @Test func pendingAndLastPowerTexts() {
        #expect(pendingText(PendingPower(action: .reboot, sinceMs: Mk.now - 2 * Self.minute), nowMs: Mk.now)
            == "rebooting · sent 2 min ago")
        let record = PowerRecord(action: .sleep, atMs: Mk.now - 10_000, result: .timedOut,
                                 message: "still answering after 5 min")
        #expect(powerRecordText(record, nowMs: Mk.now) == "Sleep: timed out · just now")
    }

    @Test func historySeriesSkipOfflineReadsAndGoOldestFirst() {
        let history = [
            MachineSample(atMs: 3000, online: true, cpuPercent: 30, memoryPercent: 60, diskPercent: 70),
            MachineSample(atMs: 1000, online: true, cpuPercent: 10, memoryPercent: 50, diskPercent: 70),
            MachineSample(atMs: 2000, online: false),
        ]
        #expect(HistorySeries.cpu.points(history).map(\.percent) == [10, 30])
        #expect(HistorySeries.memory.points(history).map(\.atMs) == [1000, 3000])
        #expect(HistorySeries.disk.points(history).map(\.percent) == [70, 70])
    }

    // MARK: Power

    @Test func wakeIsNotConfirmedAndEveryOtherActionIs() {
        let machine = Mk.machine("desk")
        #expect(PowerConfirmation.of(.wake, machine: machine) == nil)
        for action in [PowerAction.sleep, .hibernate, .shutdown, .reboot] {
            let confirmation = PowerConfirmation.of(action, machine: machine)
            #expect(confirmation != nil)
            #expect(confirmation?.force == false)
            #expect(confirmation?.acknowledgement == nil)
        }
        let reboot = PowerConfirmation.of(.reboot, machine: machine)
        #expect(reboot?.title == "Reboot desk?")
        #expect(reboot?.command == "hostler machines reboot desk")
        #expect(PowerConfirmation.of(.sleep, machine: machine)?.title == "Put desk to sleep?")
    }

    @Test func turningOffAMachineWithoutWakeNeedsTheAcknowledgementAndSendsForce() {
        let machine = Mk.machine("vps", actions: [.sleep, .hibernate, .shutdown, .reboot])
        for action in [PowerAction.sleep, .hibernate, .shutdown] {
            let confirmation = PowerConfirmation.of(action, machine: machine)
            #expect(confirmation?.force == true)
            #expect(confirmation?.acknowledgement == "I understand that hostler cannot wake vps again")
            #expect(confirmation?.message.contains("cannot bring it back") == true)
            #expect(confirmation?.command == "hostler machines \(action.rawValue) vps --force")
        }
        // A reboot comes back by itself: never forced.
        #expect(PowerConfirmation.of(.reboot, machine: machine)?.force == false)
    }

    @Test func theServicesOwnMachineIsOnlyWoken() {
        let local = Mk.machine("this-mac", actions: [.sleep, .shutdown, .reboot], host: "local")
        #expect(local.offeredActions.isEmpty)
        let other = Mk.machine("desk")
        #expect(other.offeredActions == [.wake, .sleep, .shutdown, .reboot])
    }

    @Test func aPowerActionIsSentInTheBackgroundWithForceOnlyWhenConfirmed() async throws {
        let f = WindowFixture()
        let vps = Mk.machine("vps", actions: [.shutdown, .reboot])
        let confirmation = try #require(PowerConfirmation.of(.shutdown, machine: vps))
        #expect(await f.machines.perform(confirmation) == nil)
        #expect(await f.machines.power(.wake, machine: "desk") == nil)
        let calls = await f.transport.calls
        #expect(calls == [
            .machinesPower(PowerRequest(machine: "vps", action: .shutdown, force: true, background: true)),
            .machinesPower(PowerRequest(machine: "desk", action: .wake, force: false, background: true)),
        ])
    }

    @Test func aRefusedPowerActionIsTheServicesError() async {
        let f = WindowFixture()
        let error = HostlerError(code: .forceRequired, message: "vps has no wake method",
                                 details: .object([:]), recovery: "hostler machines shutdown vps --force")
        await f.transport.fail(.machinesPower, with: .service(error))
        #expect(await f.machines.power(.shutdown, machine: "vps")
            == .app(.service(message: "vps has no wake method",
                             recovery: "hostler machines shutdown vps --force")))
    }

    @Test func refreshAsksForOneMachineWithoutWaiting() async {
        let f = WindowFixture()
        #expect(await f.machines.refresh(machine: "desk") == nil)
        #expect(await f.transport.calls == [.machinesRefresh(machine: "desk", wait: false)])
        #expect(refreshCommand(machine: "desk") == "hostler machines refresh desk")
    }
}
