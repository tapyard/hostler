//! The OS ephemeral port range, read when the ports pool is set (plan "Design / Ranges"):
//! macOS `sysctl net.inet.ip.portrange.hifirst/hilast`, Linux
//! `/proc/sys/net/ipv4/ip_local_port_range`, Windows `netsh int ipv4 show dynamicport tcp`.
//! A probe that cannot be read or parsed is a warning, never a refusal (L2: projectTooling skips
//! the check the same way).

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Reads the ephemeral range as `(first, last)`, inclusive; `Err` says why it could not.
pub trait EphemeralPorts: Send + Sync {
    fn read(&self) -> Result<(u16, u16), String>;
}

/// This machine's reader.
pub struct SystemEphemeral;

impl EphemeralPorts for SystemEphemeral {
    fn read(&self) -> Result<(u16, u16), String> {
        read_system()
    }
}

/// A fixed answer, for tests and for callers that already know the range.
pub struct FixedEphemeral(pub Result<(u16, u16), String>);

impl EphemeralPorts for FixedEphemeral {
    fn read(&self) -> Result<(u16, u16), String> {
        self.0.clone()
    }
}

/// How long a probe command may run.
const PROBE_BOUND: Duration = Duration::from_secs(5);

#[cfg(target_os = "macos")]
fn read_system() -> Result<(u16, u16), String> {
    let out = run(
        "/usr/sbin/sysctl",
        &[
            "-n",
            "net.inet.ip.portrange.hifirst",
            "net.inet.ip.portrange.hilast",
        ],
    )?;
    parse_two_numbers(&out)
}

#[cfg(target_os = "linux")]
fn read_system() -> Result<(u16, u16), String> {
    let text = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .map_err(|e| format!("cannot read ip_local_port_range: {e}"))?;
    parse_two_numbers(&text)
}

#[cfg(windows)]
fn read_system() -> Result<(u16, u16), String> {
    let out = run("netsh", &["int", "ipv4", "show", "dynamicport", "tcp"])?;
    parse_netsh(&out)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn read_system() -> Result<(u16, u16), String> {
    Err("no ephemeral range reader on this platform".into())
}

/// Runs a probe command with a bound; stdout as text.
#[allow(dead_code)]
fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < PROBE_BOUND => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} did not answer in time"));
            }
            Err(e) => return Err(format!("cannot wait for {program}: {e}")),
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("cannot read {program}'s output: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program} failed ({})", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `sysctl -n` (two lines) and procfs (`first<TAB>last`): exactly two numbers, first ≤ last.
pub fn parse_two_numbers(text: &str) -> Result<(u16, u16), String> {
    let numbers: Vec<&str> = text.split_whitespace().collect();
    let [first, last] = numbers.as_slice() else {
        return Err("expected two numbers".into());
    };
    range(first, last)
}

/// `netsh int ipv4 show dynamicport tcp`: the start port and the number of ports, read as the
/// numbers after the `:` of the output's lines, in order. The labels are localized, so they are
/// never read.
pub fn parse_netsh(text: &str) -> Result<(u16, u16), String> {
    let numbers: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    let [start, count] = numbers.as_slice() else {
        return Err("expected a start port and a number of ports".into());
    };
    let start: u32 = start.parse().map_err(|_| "a malformed start port")?;
    let count: u32 = count.parse().map_err(|_| "a malformed number of ports")?;
    if count == 0 {
        return Err("the number of ports is 0".into());
    }
    // Checked: a malformed count must reach the warning, never overflow (R1 H1b-7).
    let last = start
        .checked_add(count - 1)
        .ok_or("a malformed number of ports")?;
    range(&start.to_string(), &last.to_string())
}

fn range(first: &str, last: &str) -> Result<(u16, u16), String> {
    let first: u16 = first.parse().map_err(|_| "a malformed first port")?;
    let last: u16 = last.parse().map_err(|_| "a malformed last port")?;
    if first == 0 || first > last {
        return Err("a malformed range".into());
    }
    Ok((first, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysctl_and_procfs_outputs() {
        assert_eq!(parse_two_numbers("49152\n65535\n"), Ok((49152, 65535)));
        assert_eq!(parse_two_numbers("32768\t60999\n"), Ok((32768, 60999)));
        for bad in [
            "",
            "49152\n",
            "a b",
            "65535 49152",
            "1 2 3",
            "0 10",
            "70000 70001",
        ] {
            assert!(parse_two_numbers(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn netsh_output_in_any_language() {
        let english = "\r\nProtocol tcp Dynamic Port Range\r\n---------------------------------\r\n\
                       Start Port      : 49152\r\nNumber of Ports : 16384\r\n\r\n";
        assert_eq!(parse_netsh(english), Ok((49152, 65535)));
        let german = "\nProtokoll tcp Dynamischer Portbereich\n------\nStartport        : 1025\n\
                      Anzahl der Ports : 3976\n";
        assert_eq!(parse_netsh(german), Ok((1025, 5000)));
        for bad in [
            "",
            "Start Port : 49152\n",
            "Start Port : 65535\nNumber of Ports : 2\n",
            "Start Port : 1\nNumber of Ports : 0\n",
            "Start Port : 49152\nNumber of Ports : 4294967295\n",
            "Start Port : 4294967295\nNumber of Ports : 4294967295\n",
        ] {
            assert!(parse_netsh(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_system_reader_answers_or_says_why() {
        // Either a well-formed range or a reason; never a panic or a hang.
        match SystemEphemeral.read() {
            Ok((first, last)) => assert!(first <= last),
            Err(reason) => assert!(!reason.is_empty()),
        }
    }
}
