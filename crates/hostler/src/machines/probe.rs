//! The read of a machine (P7): one script per OS prints `key=value` lines, read here into
//! `MachineMetrics`. The scripts only read (`/proc`, `df`, `vm_stat`, CIM); each takes about a
//! second to sample CPU and disk load.

use std::collections::{BTreeMap, HashMap};

use crate::contract::machines::{DiskUsage, MachineMetrics, MachineOs};

pub const BEGIN: &str = "hostler-probe=1";
pub const END: &str = "hostler-probe-end=1";

pub const LINUX: &str = r#"export LC_ALL=C
echo "hostler-probe=1"
echo "hostname=$(hostname 2>/dev/null || cat /proc/sys/kernel/hostname)"
if [ -r /etc/os-release ]; then . /etc/os-release; echo "os_name=${PRETTY_NAME:-$NAME}"; fi
echo "cpus=$(getconf _NPROCESSORS_ONLN 2>/dev/null || nproc)"
echo "uptime=$(cut -d' ' -f1 /proc/uptime)"
echo "loadavg=$(cut -d' ' -f1-3 /proc/loadavg)"
grep -E '^(MemTotal|MemAvailable|SwapTotal|SwapFree):' /proc/meminfo | sed 's/^/meminfo=/'
echo "blocks=$(ls /sys/block 2>/dev/null | tr '\n' ' ')"
echo "cpu1=$(head -n1 /proc/stat)"
sed 's/^/disk1=/' /proc/diskstats
sleep 1
echo "cpu2=$(head -n1 /proc/stat)"
sed 's/^/disk2=/' /proc/diskstats
df -kPT 2>/dev/null | sed '1d; s/^/dfT=/'
echo "hostler-probe-end=1"
"#;

pub const MACOS: &str = r#"export LC_ALL=C
echo "hostler-probe=1"
echo "hostname=$(hostname -s 2>/dev/null || hostname)"
echo "os_name=$(sw_vers -productName 2>/dev/null) $(sw_vers -productVersion 2>/dev/null)"
echo "cpus=$(sysctl -n hw.logicalcpu)"
echo "boottime=$(sysctl -n kern.boottime)"
echo "now=$(date +%s)"
echo "loadavg=$(sysctl -n vm.loadavg)"
echo "memsize=$(sysctl -n hw.memsize)"
vm_stat | sed 's/^/vm=/'
echo "swap=$(sysctl -n vm.swapusage)"
top -l 2 -n 0 -s 1 | grep '^CPU usage' | tail -n 1 | sed 's/^/top=/'
iostat -d -K -c 2 -w 1 2>/dev/null | tail -n 1 | sed 's/^/iostat=/'
df -kP 2>/dev/null | sed '1d; s/^/df=/'
echo "hostler-probe-end=1"
"#;

/// PowerShell 5.1 and later; sent as `-EncodedCommand`, so no quoting reaches the remote shell.
/// The perf classes are read twice: the first formatted read of a session has no interval.
pub const WINDOWS: &str = r#"[Console]::OutputEncoding=[Text.Encoding]::UTF8
$ErrorActionPreference='SilentlyContinue'
$ProgressPreference='SilentlyContinue'
'hostler-probe=1'
$o=Get-CimInstance Win32_OperatingSystem
"hostname=$env:COMPUTERNAME"
"system_drive=$env:SystemDrive"
"os_name=$($o.Caption -replace '^\S+\s+(?=Windows)','') $($o.Version)"
"uptime=$([long]((Get-Date)-$o.LastBootUpTime).TotalSeconds)"
"mem_total_kb=$($o.TotalVisibleMemorySize)"
"mem_free_kb=$($o.FreePhysicalMemory)"
"swap_total_kb=$($o.SizeStoredInPagingFiles)"
"swap_free_kb=$($o.FreeSpaceInPagingFiles)"
"cpus=$((Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors)"
$null=Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'"
$null=Get-CimInstance Win32_PerfFormattedData_PerfDisk_PhysicalDisk
Start-Sleep -Seconds 1
$c=Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'"
"cpu_percent=$($c.PercentProcessorTime)"
Get-CimInstance Win32_PerfFormattedData_PerfDisk_PhysicalDisk | Where-Object { $_.Name -ne '_Total' } | ForEach-Object { "disk_io=$($_.PercentIdleTime)`t$($_.DiskReadBytesPersec)`t$($_.DiskWriteBytesPersec)`t$($_.Name)" }
Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3' | ForEach-Object { "fs=$($_.Size)`t$($_.FreeSpace)`t$($_.DeviceID)" }
'hostler-probe-end=1'
"#;

pub fn script(os: MachineOs) -> &'static str {
    match os {
        MachineOs::Linux => LINUX,
        MachineOs::Macos => MACOS,
        MachineOs::Windows => WINDOWS,
    }
}

/// File systems that hold data (Linux `df -T` types); pseudo and image file systems are left out.
const REAL_FS: &[&str] = &[
    "ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "vfat", "exfat", "ntfs", "ntfs3",
    "fuseblk", "jfs", "reiserfs", "bcachefs", "apfs", "hfs", "hfsplus",
];

/// Disks smaller than this are not listed (boot partitions, mounted images).
const MIN_DISK_BYTES: u64 = 1 << 30;

/// Reads a script's output. `Err` when the output is not a complete probe answer.
pub fn parse(os: MachineOs, output: &str) -> Result<MachineMetrics, String> {
    let lines: Vec<&str> = output.lines().map(|l| l.trim_end_matches('\r')).collect();
    let begin = lines.iter().position(|l| *l == BEGIN);
    let end = lines.iter().rposition(|l| *l == END);
    let (Some(begin), Some(end)) = (begin, end) else {
        return Err("the machine's answer was cut short or is not a hostler probe".into());
    };
    if end <= begin {
        return Err("the machine's answer is out of order".into());
    }
    let body = &lines[begin + 1..end];
    let mut metrics = match os {
        MachineOs::Linux => linux(body),
        MachineOs::Macos => macos(body),
        MachineOs::Windows => windows(body),
    };
    metrics.memory_percent = match (metrics.memory_total_bytes, metrics.memory_available_bytes) {
        (Some(total), Some(avail)) if total > 0 => {
            Some(percent(total.saturating_sub(avail), total))
        }
        _ => None,
    };
    metrics.disks.sort_by(|a, b| a.mount.cmp(&b.mount));
    Ok(metrics)
}

/// Marks the disk the OS runs from (R1.1); none when it was filtered out.
fn mark_system(disks: &mut [DiskUsage], is_system: impl Fn(&str) -> bool) {
    if let Some(d) = disks.iter_mut().find(|d| is_system(&d.mount)) {
        d.system = true;
    }
}

fn percent(part: u64, whole: u64) -> u8 {
    if whole == 0 {
        return 0;
    }
    ((part as f64 / whole as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

fn pct_f(v: f64) -> u8 {
    v.round().clamp(0.0, 100.0) as u8
}

fn kv(line: &str) -> Option<(&str, &str)> {
    line.split_once('=')
}

fn clean(value: &str) -> Option<String> {
    let v: String = value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    (!v.is_empty()).then_some(v)
}

/// `used` when the file system reports it: the share is then `used / (used + free)`, as `df`
/// shows it (reserved blocks are neither).
fn disk(mount: &str, total: u64, free: u64, used: Option<u64>) -> DiskUsage {
    let used_percent = match used {
        Some(used) => percent(used, used.saturating_add(free)),
        None => percent(total.saturating_sub(free), total),
    };
    DiskUsage {
        mount: mount
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect(),
        total_bytes: total,
        free_bytes: free,
        used_percent,
        system: false,
        alerts: false,
    }
}

fn loads(text: &str) -> Option<Vec<u32>> {
    let values: Vec<u32> = text
        .trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace())
        .split_whitespace()
        .filter_map(|v| v.parse::<f64>().ok())
        .map(|v| (v * 100.0).round().max(0.0) as u32)
        .collect();
    (values.len() == 3).then_some(values)
}

fn linux(body: &[&str]) -> MachineMetrics {
    let mut m = MachineMetrics::default();
    let mut meminfo: HashMap<&str, u64> = HashMap::new();
    let (mut cpu1, mut cpu2) = (None, None);
    let mut blocks: Vec<String> = Vec::new();
    let (mut disk1, mut disk2): (HashMap<String, DiskStat>, HashMap<String, DiskStat>) =
        Default::default();
    let mut by_device: BTreeMap<String, DiskUsage> = BTreeMap::new();
    for line in body {
        let Some((key, value)) = kv(line) else {
            continue;
        };
        match key {
            "hostname" => m.hostname = clean(value),
            "os_name" => m.os_name = clean(value),
            "cpus" => m.cpus = value.trim().parse().ok(),
            "uptime" => m.uptime_s = value.trim().parse::<f64>().ok().map(|v| v as u64),
            "loadavg" => m.load_x100 = loads(value),
            "meminfo" => {
                if let Some((name, rest)) = value.split_once(':')
                    && let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse().ok())
                {
                    meminfo.insert(name.trim(), kb);
                }
            }
            "blocks" => blocks = value.split_whitespace().map(str::to_owned).collect(),
            "cpu1" => cpu1 = cpu_times(value),
            "cpu2" => cpu2 = cpu_times(value),
            "disk1" => {
                if let Some((name, s)) = disk_stat(value) {
                    disk1.insert(name, s);
                }
            }
            "disk2" => {
                if let Some((name, s)) = disk_stat(value) {
                    disk2.insert(name, s);
                }
            }
            "dfT" => {
                let f: Vec<&str> = value.split_whitespace().collect();
                if f.len() >= 7 && REAL_FS.contains(&f[1]) {
                    let (Ok(total), Ok(used), Ok(avail)) = (
                        f[2].parse::<u64>(),
                        f[3].parse::<u64>(),
                        f[4].parse::<u64>(),
                    ) else {
                        continue;
                    };
                    let mount = f[6..].join(" ");
                    let kib = |v: u64| v.saturating_mul(1024);
                    let d = disk(&mount, kib(total), kib(avail), Some(kib(used)));
                    if d.total_bytes < MIN_DISK_BYTES {
                        continue;
                    }
                    // One device mounted many times (btrfs subvolumes, bind mounts): the
                    // shortest mount point names it.
                    let keep = by_device
                        .get(f[0])
                        .is_none_or(|old| d.mount.len() < old.mount.len());
                    if keep {
                        by_device.insert(f[0].to_owned(), d);
                    }
                }
            }
            _ => {}
        }
    }
    let kb = |name: &str| meminfo.get(name).map(|v| v.saturating_mul(1024));
    m.memory_total_bytes = kb("MemTotal");
    m.memory_available_bytes = kb("MemAvailable");
    m.swap_total_bytes = kb("SwapTotal");
    m.swap_used_bytes = match (kb("SwapTotal"), kb("SwapFree")) {
        (Some(t), Some(f)) => Some(t.saturating_sub(f)),
        _ => None,
    };
    if let (Some(a), Some(b)) = (cpu1, cpu2) {
        let total = b.0.saturating_sub(a.0);
        let idle = b.1.saturating_sub(a.1);
        if total > 0 {
            m.cpu_percent = Some(percent(total.saturating_sub(idle), total));
        }
    }
    let whole = |name: &str| {
        blocks.iter().any(|b| b == name)
            && !["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"]
                .iter()
                .any(|p| name.starts_with(p))
    };
    let (mut busy, mut read, mut write, mut any) = (0u64, 0u64, 0u64, false);
    for (name, b) in &disk2 {
        if !whole(name) {
            continue;
        }
        let Some(a) = disk1.get(name) else { continue };
        any = true;
        busy = busy.max(b.io_ms.saturating_sub(a.io_ms));
        let bytes = |b: u64, a: u64| b.saturating_sub(a).saturating_mul(512);
        read = read.saturating_add(bytes(b.read_sectors, a.read_sectors));
        write = write.saturating_add(bytes(b.write_sectors, a.write_sectors));
    }
    if any {
        // About one second apart: io_ticks in ms over ~1000 ms.
        m.disk_busy_percent = Some(pct_f(busy as f64 / 10.0));
        m.disk_read_bps = Some(read);
        m.disk_write_bps = Some(write);
    }
    m.disks = by_device.into_values().collect();
    mark_system(&mut m.disks, |mount| mount == "/");
    m
}

/// `cpu  user nice system idle iowait irq softirq steal …` → (total, idle + iowait).
fn cpu_times(line: &str) -> Option<(u64, u64)> {
    let mut fields = line.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let v: Vec<u64> = fields.filter_map(|f| f.parse().ok()).collect();
    if v.len() < 4 {
        return None;
    }
    // guest and guest_nice (9th, 10th) are already in user and nice.
    let total = v.iter().take(8).fold(0u64, |t, x| t.saturating_add(*x));
    let idle = v[3].saturating_add(v.get(4).copied().unwrap_or(0));
    Some((total, idle))
}

#[derive(Clone, Copy)]
struct DiskStat {
    read_sectors: u64,
    write_sectors: u64,
    io_ms: u64,
}

/// A `/proc/diskstats` line: major minor name reads … (fields 6, 10 and 13 are sectors read,
/// sectors written and ms spent doing I/O).
fn disk_stat(line: &str) -> Option<(String, DiskStat)> {
    let f: Vec<&str> = line.split_whitespace().collect();
    if f.len() < 13 {
        return None;
    }
    let n = |i: usize| f[i].parse::<u64>().ok();
    Some((
        f[2].to_owned(),
        DiskStat {
            read_sectors: n(5)?,
            write_sectors: n(9)?,
            io_ms: n(12)?,
        },
    ))
}

fn macos(body: &[&str]) -> MachineMetrics {
    let mut m = MachineMetrics::default();
    let (mut boot, mut now, mut pagesize) = (None, None, 4096u64);
    let mut pages: HashMap<String, u64> = HashMap::new();
    let mut disks: Vec<DiskUsage> = Vec::new();
    for line in body {
        let Some((key, value)) = kv(line) else {
            continue;
        };
        match key {
            "hostname" => m.hostname = clean(value),
            "os_name" => m.os_name = clean(value),
            "cpus" => m.cpus = value.trim().parse().ok(),
            "boottime" => {
                // `{ sec = 1796476122, usec = 913517 } Sat Dec  5 16:08:42 2026`
                boot = value
                    .split("sec =")
                    .nth(1)
                    .and_then(|v| v.split(',').next())
                    .and_then(|v| v.trim().parse::<u64>().ok());
            }
            "now" => now = value.trim().parse::<u64>().ok(),
            "loadavg" => m.load_x100 = loads(value),
            "memsize" => m.memory_total_bytes = value.trim().parse().ok(),
            "vm" => {
                if let Some(size) = value
                    .split("page size of ")
                    .nth(1)
                    .and_then(|v| v.split_whitespace().next())
                    .and_then(|v| v.parse().ok())
                {
                    pagesize = size;
                } else if let Some((name, count)) = value.split_once(':')
                    && let Ok(count) = count.trim().trim_end_matches('.').parse::<u64>()
                {
                    pages.insert(name.trim().to_owned(), count);
                }
            }
            "swap" => {
                // `total = 19456.00M  used = 18004.00M  free = 1452.00M  (encrypted)`
                let field = |name: &str| {
                    value
                        .split(&format!("{name} = "))
                        .nth(1)
                        .and_then(|v| v.split_whitespace().next())
                        .and_then(size_with_unit)
                };
                m.swap_total_bytes = field("total");
                m.swap_used_bytes = field("used");
            }
            "top" => {
                // `CPU usage: 64.97% user, 15.71% sys, 19.31% idle`
                if let Some(idle) = value
                    .split(',')
                    .find(|p| p.contains("idle"))
                    .and_then(|p| p.split('%').next())
                    .and_then(|v| v.trim().parse::<f64>().ok())
                {
                    m.cpu_percent = Some(pct_f(100.0 - idle));
                }
            }
            "iostat" => {
                // The second sample: `KB/t tps MB/s` per disk; MB/s summed.
                let v: Vec<f64> = value
                    .split_whitespace()
                    .filter_map(|x| x.parse().ok())
                    .collect();
                if !v.is_empty() && v.len().is_multiple_of(3) {
                    let mbps: f64 = v.chunks(3).map(|c| c[2]).sum();
                    // iostat does not split reads from writes; all of it is reported as read.
                    m.disk_read_bps = Some((mbps * 1_048_576.0) as u64);
                }
            }
            "df" => {
                let f: Vec<&str> = value.split_whitespace().collect();
                if f.len() >= 6 && f[0].starts_with("/dev/") {
                    let (Ok(total), Ok(used), Ok(avail)) = (
                        f[1].parse::<u64>(),
                        f[2].parse::<u64>(),
                        f[3].parse::<u64>(),
                    ) else {
                        continue;
                    };
                    let mount = f[5..].join(" ");
                    let wanted = mount == "/"
                        || mount == "/System/Volumes/Data"
                        || mount.starts_with("/Volumes/");
                    let kib = |v: u64| v.saturating_mul(1024);
                    let d = disk(&mount, kib(total), kib(avail), Some(kib(used)));
                    if wanted && d.total_bytes >= MIN_DISK_BYTES {
                        disks.push(d);
                    }
                }
            }
            _ => {}
        }
    }
    // The sealed system volume and the data volume share one container: the data volume is
    // the one that fills.
    let system = if disks.iter().any(|d| d.mount == "/System/Volumes/Data") {
        disks.retain(|d| d.mount != "/");
        "/System/Volumes/Data"
    } else {
        "/"
    };
    mark_system(&mut disks, |mount| mount == system);
    m.disks = disks;
    if let (Some(boot), Some(now)) = (boot, now) {
        m.uptime_s = Some(now.saturating_sub(boot));
    }
    let page = |name: &str| pages.get(name).copied();
    if let (Some(free), Some(inactive)) = (page("Pages free"), page("Pages inactive")) {
        let speculative = page("Pages speculative").unwrap_or(0);
        m.memory_available_bytes = Some(
            free.saturating_add(inactive)
                .saturating_add(speculative)
                .saturating_mul(pagesize),
        );
    }
    m
}

/// `18004.00M` → bytes.
fn size_with_unit(v: &str) -> Option<u64> {
    let (number, unit) = v.split_at(v.find(|c: char| c.is_ascii_alphabetic())?);
    let n: f64 = number.parse().ok()?;
    let mult = match unit {
        "K" => 1024.0,
        "M" => 1_048_576.0,
        "G" => 1_073_741_824.0,
        "T" => 1_099_511_627_776.0,
        _ => return None,
    };
    Some((n * mult) as u64)
}

fn windows(body: &[&str]) -> MachineMetrics {
    let mut m = MachineMetrics::default();
    let (mut free_kb, mut swap_free, mut system_drive) = (None, None, None);
    let (mut busy, mut read, mut write, mut any) = (0u8, 0u64, 0u64, false);
    for line in body {
        let Some((key, value)) = kv(line) else {
            continue;
        };
        let num = || value.trim().parse::<u64>().ok();
        match key {
            "hostname" => m.hostname = clean(value),
            "os_name" => m.os_name = clean(value),
            "uptime" => m.uptime_s = num(),
            "cpus" => m.cpus = value.trim().parse().ok(),
            "cpu_percent" => m.cpu_percent = num().map(|v| v.min(100) as u8),
            "mem_total_kb" => m.memory_total_bytes = num().map(|v| v.saturating_mul(1024)),
            "mem_free_kb" => free_kb = num(),
            "swap_total_kb" => m.swap_total_bytes = num().map(|v| v.saturating_mul(1024)),
            "swap_free_kb" => swap_free = num(),
            "system_drive" => system_drive = Some(value.trim()),
            "disk_io" => {
                let f: Vec<&str> = value.split('\t').collect();
                if f.len() >= 3
                    && let (Ok(idle), Ok(r), Ok(w)) = (
                        f[0].trim().parse::<u64>(),
                        f[1].trim().parse::<u64>(),
                        f[2].trim().parse::<u64>(),
                    )
                {
                    any = true;
                    busy = busy.max(100u64.saturating_sub(idle.min(100)) as u8);
                    read = read.saturating_add(r);
                    write = write.saturating_add(w);
                }
            }
            "fs" => {
                let f: Vec<&str> = value.split('\t').collect();
                if f.len() >= 3
                    && let (Ok(total), Ok(free)) =
                        (f[0].trim().parse::<u64>(), f[1].trim().parse::<u64>())
                {
                    let d = disk(f[2].trim(), total, free, None);
                    if d.total_bytes >= MIN_DISK_BYTES {
                        m.disks.push(d);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(drive) = system_drive.filter(|d| !d.is_empty()) {
        mark_system(&mut m.disks, |mount| mount.eq_ignore_ascii_case(drive));
    }
    // Windows "free" physical memory already counts the standby list as available.
    m.memory_available_bytes = free_kb.map(|v| v.saturating_mul(1024));
    m.swap_used_bytes = match (m.swap_total_bytes, swap_free) {
        (Some(t), Some(f)) => Some(t.saturating_sub(f.saturating_mul(1024))),
        _ => None,
    };
    if any {
        m.disk_busy_percent = Some(busy);
        m.disk_read_bps = Some(read);
        m.disk_write_bps = Some(write);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    const VPS: &str = include_str!("fixtures/linux-vps.out");
    const DECK: &str = include_str!("fixtures/linux-handheld.out");
    const MAC: &str = include_str!("fixtures/macos.out");
    const WIN: &str = include_str!("fixtures/windows.out");

    #[test]
    fn linux_vps() {
        let m = parse(MachineOs::Linux, VPS).unwrap();
        assert_eq!(m.hostname.as_deref(), Some("vps1.example.net"));
        assert_eq!(m.os_name.as_deref(), Some("Ubuntu 22.04.5 LTS"));
        assert_eq!(m.cpus, Some(1));
        assert_eq!(m.uptime_s, Some(7_718_212));
        assert_eq!(m.load_x100, Some(vec![0, 8, 5]));
        assert_eq!(m.memory_total_bytes, Some(980_304 * 1024));
        assert_eq!(m.memory_available_bytes, Some(452_624 * 1024));
        assert_eq!(m.memory_percent, Some(54));
        assert_eq!(m.swap_used_bytes, Some((1_048_572 - 957_924) * 1024));
        // 1 user + 4 steal of 103 jiffies; 98 idle.
        assert_eq!(m.cpu_percent, Some(5));
        assert_eq!(m.disks.len(), 1, "{:?}", m.disks);
        assert_eq!(m.disks[0].mount, "/");
        assert!(m.disks[0].system);
        // As df shows it: used / (used + available).
        assert_eq!(m.disks[0].used_percent, 63);
        assert_eq!(m.disks[0].free_bytes, 3_613_240 * 1024);
        // Only the whole disk vda counts: not its partition, not the loop devices.
        assert_eq!(m.disk_busy_percent, Some(0));
        assert_eq!(m.disk_read_bps, Some(0));
        assert_eq!(m.disk_write_bps, Some(0));
    }

    #[test]
    fn linux_btrfs_and_small_partitions() {
        let m = parse(MachineOs::Linux, DECK).unwrap();
        // /var (230 MB), /esp and /efi are under 1 GiB; tmpfs, overlay and efivarfs are not
        // data file systems.
        let mounts: Vec<&str> = m.disks.iter().map(|d| d.mount.as_str()).collect();
        assert_eq!(mounts, vec!["/", "/home", "/run/media/deck/sdcard"]);
        let system: Vec<bool> = m.disks.iter().map(|d| d.system).collect();
        assert_eq!(system, vec![true, false, false]);
        assert_eq!(m.disks[0].used_percent, 81);
        // 8 user + 2 nice + 9 system + 3 irq + 4 softirq of 806 jiffies.
        assert_eq!(m.cpu_percent, Some(3));
        assert_eq!(m.memory_percent, Some(35));
        assert_eq!(m.disk_busy_percent, Some(1));
        assert_eq!(m.disk_write_bps, Some(315_392));
    }

    #[test]
    fn macos_reads() {
        let m = parse(MachineOs::Macos, MAC).unwrap();
        assert_eq!(m.cpus, Some(16));
        assert_eq!(m.uptime_s, Some(1_796_587_644 - 1_796_476_122));
        assert_eq!(m.load_x100, Some(vec![19264, 15959, 13732]));
        // 100 − 51.20 idle.
        assert_eq!(m.cpu_percent, Some(49));
        assert_eq!(m.memory_total_bytes, Some(51_539_607_552));
        assert_eq!(m.memory_percent, Some(59));
        assert_eq!(m.swap_total_bytes, Some(19456 * 1_048_576));
        assert_eq!(m.swap_used_bytes, Some(17812 * 1_048_576));
        // The data volume, not the sealed system one; no simulator image, no small image.
        let mounts: Vec<&str> = m.disks.iter().map(|d| d.mount.as_str()).collect();
        assert_eq!(mounts, vec!["/System/Volumes/Data", "/Volumes/External"]);
        let system: Vec<bool> = m.disks.iter().map(|d| d.system).collect();
        assert_eq!(system, vec![true, false]);
        assert_eq!(m.disks[0].used_percent, 90);
        assert_eq!(m.disk_read_bps, Some((85.47 * 1_048_576.0) as u64));
        assert_eq!(m.disk_busy_percent, None);
    }

    #[test]
    fn windows_reads() {
        let m = parse(MachineOs::Windows, WIN).unwrap();
        assert_eq!(m.hostname.as_deref(), Some("DESKTOP"));
        assert_eq!(m.os_name.as_deref(), Some("Windows 11 Pro 10.0.26200"));
        assert_eq!(m.cpus, Some(20));
        assert_eq!(m.cpu_percent, Some(11));
        assert_eq!(m.memory_total_bytes, Some(33_231_280 * 1024));
        assert_eq!(m.memory_percent, Some(35));
        let mounts: Vec<&str> = m.disks.iter().map(|d| d.mount.as_str()).collect();
        assert_eq!(mounts, vec!["C:", "D:", "F:", "S:"]);
        let system: Vec<bool> = m.disks.iter().map(|d| d.system).collect();
        assert_eq!(system, vec![true, false, false, false]);
        assert_eq!(m.disks[0].used_percent, 85);
        assert_eq!(m.disk_busy_percent, Some(1));
        assert_eq!(m.disk_write_bps, Some(130_865));
    }

    #[test]
    fn the_system_disk_per_os() {
        let gib = 1u64 << 30;
        // Windows: the drive letter is compared case-insensitively; no line, no system disk.
        let win = |system: &str| {
            format!(
                "{BEGIN}\n{system}fs={gib}\t1\tC:\nfs={gib}\t1\tD:\n{END}\n",
                gib = 4 * gib
            )
        };
        let marked = |os, text: &str| -> Vec<String> {
            parse(os, text)
                .unwrap()
                .disks
                .into_iter()
                .filter(|d| d.system)
                .map(|d| d.mount)
                .collect()
        };
        assert_eq!(
            marked(MachineOs::Windows, &win("system_drive=d:\n")),
            ["D:"]
        );
        assert!(marked(MachineOs::Windows, &win("")).is_empty());
        assert!(marked(MachineOs::Windows, &win("system_drive=\n")).is_empty());
        // Linux whose `/` is under 1 GiB: nothing else is guessed.
        let linux = format!(
            "{BEGIN}\ndfT=/dev/sda1 ext4 1000 10 990 1% /\n\
             dfT=/dev/sdb1 ext4 8000000 10 7999990 1% /data\n{END}\n"
        );
        let m = parse(MachineOs::Linux, &linux).unwrap();
        assert_eq!(m.disks.len(), 1);
        assert!(!m.disks[0].system);
        // macOS without the data volume: `/`.
        let mac = format!(
            "{BEGIN}\ndf=/dev/disk1s1 8000000 10 7999990 1% /\n\
             df=/dev/disk2s1 8000000 10 7999990 1% /Volumes/X\n{END}\n"
        );
        assert_eq!(marked(MachineOs::Macos, &mac), ["/"]);
    }

    #[test]
    fn cut_short_is_an_error() {
        assert!(parse(MachineOs::Linux, "hostler-probe=1\ncpus=1\n").is_err());
        assert!(parse(MachineOs::Linux, "").is_err());
        assert!(
            parse(
                MachineOs::Linux,
                "hostler-probe=1\r\nhostler-probe-end=1\r\n"
            )
            .is_ok()
        );
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        let max = u64::MAX;
        let linux = format!(
            "{BEGIN}\nmeminfo=MemTotal: {max} kB\nmeminfo=MemAvailable: {max} kB\n\
             cpu1=cpu 0 0 0 0 0\ncpu2=cpu {max} {max} {max} {max} {max} {max} {max} {max}\n\
             blocks=sda\ndisk1=8 0 sda 0 0 0 0 0 0 0 0 0 0 0\n\
             disk2=8 0 sda 0 0 {max} 0 0 0 {max} 0 0 {max} 0\n\
             dfT=/dev/sda1 ext4 {max} {max} {max} 100% /\n{END}\n"
        );
        let m = parse(MachineOs::Linux, &linux).unwrap();
        assert_eq!(m.memory_total_bytes, Some(max));
        assert_eq!(m.disk_read_bps, Some(max));
        let mac = format!(
            "{BEGIN}\nvm=Pages free: {max}.\nvm=Pages inactive: {max}.\n\
             df=/dev/disk3s1 {max} {max} {max} 100% /\n{END}\n"
        );
        assert_eq!(
            parse(MachineOs::Macos, &mac)
                .unwrap()
                .memory_available_bytes,
            Some(max)
        );
        let win = format!(
            "{BEGIN}\nmem_total_kb={max}\nmem_free_kb={max}\nswap_total_kb={max}\n\
             swap_free_kb={max}\ndisk_io=0\t{max}\t{max}\ndisk_io=0\t{max}\t{max}\n{END}\n"
        );
        assert_eq!(
            parse(MachineOs::Windows, &win).unwrap().disk_read_bps,
            Some(max)
        );
    }
}
