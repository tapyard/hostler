//! Power actions (P7). Sleep, hibernate, shutdown and reboot run the machine's command over ssh
//! after a marker line: a connection that dies once the marker arrived is the action working,
//! not a failure. Wake sends a magic packet from here or runs a command on a relay host.

use std::time::Duration;

use super::config::{Host, MachineSpec, Wake, format_mac};
use super::run::{Control, RunOutput, run_here, run_remote, run_script};
use crate::contract::machines::{MachineOs, PowerAction};

pub const MARKER: &str = "hostler-power=sent";
/// How long a power command may take to be sent.
pub const POWER_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a wake command may take on its relay.
pub const WAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// The script that runs an action's command after the marker.
pub fn power_script(os: MachineOs, command: &str) -> String {
    match os {
        MachineOs::Windows => format!(
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8\n\
             '{MARKER}'\n\
             $ErrorActionPreference='Stop'\n\
             try {{\n{command}\n}} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}\n\
             if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\n"
        ),
        MachineOs::Linux | MachineOs::Macos => format!("echo {MARKER}\n{command}\n"),
    }
}

/// What a power command's run means. `Ok`: sent. `Err`: why it was not.
pub fn judge(action: PowerAction, out: &RunOutput) -> Result<String, String> {
    let sent = out
        .stdout
        .lines()
        .any(|l| l.trim_end_matches('\r') == MARKER);
    if !sent {
        let why = match (out.timed_out, out.stderr_tail()) {
            (true, _) => "it did not answer in time".to_owned(),
            (false, tail) if tail.is_empty() => format!("exit code {:?}", out.code),
            (false, tail) => tail,
        };
        return Err(format!("could not reach the machine: {why}"));
    }
    match out.code {
        Some(0) => Ok(format!("{} sent", action.as_str())),
        // ssh's own failure, or the connection cut once the machine went down.
        Some(255) | None => Ok(format!(
            "{} sent; the connection closed as the machine went down",
            action.as_str()
        )),
        Some(code) => {
            let tail = out.stderr_tail();
            Err(if tail.is_empty() {
                format!(
                    "the {} command failed with exit code {code}",
                    action.as_str()
                )
            } else {
                format!("the {} command failed: {tail}", action.as_str())
            })
        }
    }
}

/// Sends an action other than wake.
pub async fn send(
    spec: &MachineSpec,
    action: PowerAction,
    control: &Control,
) -> Result<String, String> {
    let Some(command) = spec.command(action) else {
        return Err(format!(
            "{} is not configured for {}",
            action.as_str(),
            spec.name
        ));
    };
    if let Host::Local = spec.host {
        return Err(format!(
            "{} is this machine; hostler does not power it off from its own service",
            spec.name
        ));
    }
    let script = power_script(spec.os, command);
    let out = run_script(&spec.host, spec.os, &script, POWER_TIMEOUT, control)
        .await
        .map_err(|e| format!("cannot start ssh: {e}"))?;
    judge(action, &out)
}

/// Sends the wake.
pub async fn wake(spec: &MachineSpec, control: &Control) -> Result<String, String> {
    let Some(wake) = &spec.wake else {
        return Err(format!(
            "{} has no wake method; add `wake` to its entry in machines.toml",
            spec.name
        ));
    };
    match wake {
        Wake::Packet { mac, broadcast } => {
            send_magic_packet(mac, broadcast)
                .map_err(|e| format!("cannot send the packet: {e}"))?;
            Ok(format!(
                "magic packet for {} sent to {broadcast}",
                format_mac(mac)
            ))
        }
        Wake::Command { via, command } => {
            let out = match via {
                Some(via) => run_remote(via, command, WAKE_TIMEOUT, control).await,
                None => run_here(command, WAKE_TIMEOUT).await,
            }
            .map_err(|e| format!("cannot start the wake command: {e}"))?;
            let place = via.as_deref().unwrap_or("this machine");
            match (out.code, out.timed_out) {
                (Some(0), _) => Ok(format!("wake sent through {place}")),
                (_, true) => Err(format!(
                    "the wake command on {place} did not finish in time"
                )),
                (code, false) => {
                    let tail = out.stderr_tail();
                    Err(format!(
                        "the wake command on {place} failed ({}){}",
                        code.map_or("killed".into(), |c| format!("exit code {c}")),
                        if tail.is_empty() {
                            String::new()
                        } else {
                            format!(": {tail}")
                        }
                    ))
                }
            }
        }
    }
}

/// Six 0xff bytes, then the MAC sixteen times, to UDP port 9.
pub fn magic_packet(mac: &[u8; 6]) -> Vec<u8> {
    let mut packet = vec![0xff; 6];
    for _ in 0..16 {
        packet.extend_from_slice(mac);
    }
    packet
}

fn send_magic_packet(mac: &[u8; 6], broadcast: &str) -> std::io::Result<()> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    socket.set_broadcast(true)?;
    let packet = magic_packet(mac);
    // Twice: a single datagram is easily lost on Wi-Fi.
    for _ in 0..2 {
        socket.send_to(&packet, (broadcast, 9))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(code: Option<i32>, stdout: &str, stderr: &str, timed_out: bool) -> RunOutput {
        RunOutput {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
            timed_out,
        }
    }

    #[test]
    fn judging_power_runs() {
        let a = PowerAction::Reboot;
        assert!(judge(a, &out(Some(0), "hostler-power=sent\n", "", false)).is_ok());
        assert!(
            judge(
                a,
                &out(Some(255), "hostler-power=sent\r\n", "closed", false)
            )
            .is_ok()
        );
        assert!(judge(a, &out(None, "hostler-power=sent\n", "", true)).is_ok());
        let e = judge(
            a,
            &out(
                Some(1),
                "hostler-power=sent\n",
                "sudo: a password is required\n",
                false,
            ),
        )
        .unwrap_err();
        assert!(e.contains("sudo: a password is required"), "{e}");
        let e = judge(
            a,
            &out(
                Some(255),
                "",
                "ssh: connect to host x port 22: Operation timed out",
                false,
            ),
        )
        .unwrap_err();
        assert!(e.starts_with("could not reach"), "{e}");
    }

    #[test]
    fn magic_packet_shape() {
        let p = magic_packet(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(p.len(), 102);
        assert_eq!(&p[..6], &[0xff; 6]);
        assert_eq!(&p[96..], &[1, 2, 3, 4, 5, 6]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_local_wake_command_runs_here() {
        let spec = MachineSpec {
            name: "a".into(),
            title: None,
            group: None,
            host: Host::Ssh("a".into()),
            os: MachineOs::Linux,
            always_on: false,
            wake: Some(Wake::Command {
                via: None,
                command: "true".into(),
            }),
            power: Vec::new(),
            thresholds: Default::default(),
        };
        assert_eq!(
            wake(&spec, &Control::default()).await.unwrap(),
            "wake sent through this machine"
        );
        let spec = MachineSpec {
            wake: Some(Wake::Command {
                via: None,
                command: "echo nope >&2; exit 4".into(),
            }),
            ..spec
        };
        let e = wake(&spec, &Control::default()).await.unwrap_err();
        assert!(e.contains("exit code 4") && e.contains("nope"), "{e}");
    }
}
