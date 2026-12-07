# Machines

hostler watches and powers the person's other computers: servers, desktops, the other Macs. They
are listed in `~/.hostler/machines.toml`, in hostler's home (`hostler machines config` prints
the path). The service reads every machine over `ssh` on an interval — CPU, memory, swap, every
disk's space, how busy the disks are — keeps an hour of history, and raises alerts when a
threshold is crossed.

```sh
hostler machines                     # every machine: state, CPU, memory, fullest disk, disk load
hostler machines show desktop        # one machine: every disk, load, last power action, history
hostler machines refresh [name]      # read now instead of waiting for the interval
hostler machines wake desktop --wait
hostler machines sleep desktop
hostler machines reboot vps1 --wait
hostler machines shutdown mini
hostler machines config              # where the file is and whether it is valid
hostler machines config --example    # a commented example to start from
```

Every command takes `--json` and prints the contract's `Envelope`.

## The file

```toml
interval = 60              # seconds between two reads (15–3600)
history = 60               # reads kept per machine (1–360)

[thresholds]               # alerts for every machine; a machine may set its own
disk_percent = 90          # a disk alerts when it is this full
disk_free_gb = 20          # and has less than this free (a 4 TB disk at 91% is fine)
memory_percent = 95
cpu_percent = 95           # three reads in a row

[[machine]]
name = "desktop"           # lowercase letters, digits, '.', '_' or '-'
title = "Windows desktop"  # optional
group = "home"             # optional; free text
host = "desktop"           # an ssh destination: aliases from ~/.ssh/config work; "local" is this machine
os = "windows"             # linux (default), macos or windows
always_on = false          # true: not answering is an alert (servers)
wake = { via = "router", mac = "02:00:00:00:00:01", interface = "br-lan" }
power = { hibernate = "" } # "" removes an action; other text replaces its command
thresholds = { disk_percent = 95 }
```

The service re-reads the file when it changes. A broken file is reported (`hostler machines`
shows the error) and the machines of the last good read stay.

**ssh.** The service runs `ssh -T -o BatchMode=yes -o ConnectTimeout=10 -- <host> …`: the key
must work without a prompt or a password, and the host key must already be known. A Linux or
macOS machine runs a `sh` script on stdin; a Windows machine runs PowerShell through
`-EncodedCommand` (OpenSSH Server's default shell may be `cmd` or PowerShell). The reads only
read: `/proc`, `df`, `vm_stat`, `top`, `iostat`, CIM classes.

On macOS and Linux the service also reuses one ssh connection per machine (`ControlMaster=auto`,
`ControlPersist`), so a machine read every minute logs in once, not 1 440 times a day. The
sockets are in `~/.hostler/ssh` (a private folder under `/tmp` when the home is too long for a
socket path). The connection stays up for `interval` plus a minute (at least two) after its last
use, and goes by itself once the service stops or the machine leaves the file; after a power
action or a dropped network the next read opens a new one. `ssh` on Windows cannot share a
connection, so a Windows host running hostler logs in for every read. The machine you read can be
any system.

## Power

| Action | Linux default | macOS default | Windows default |
|---|---|---|---|
| sleep | `systemctl suspend` | `pmset sleepnow` | `SetSuspendState('Suspend')` |
| hibernate | `systemctl hibernate` | — | `shutdown.exe /h` |
| shutdown | `systemctl poweroff` | `sudo -n shutdown -h now` | `shutdown.exe /s /t 5` |
| reboot | `systemctl reboot` | `sudo -n shutdown -r now` | `shutdown.exe /r /t 5` |

On Linux a command that polkit refuses over ssh is retried with `sudo -n`. A command that needs a
password fails with its own message (`power_failed`); configure a passwordless rule or your own
command under `power`.

**Wake** is configured per machine:
- `wake = { mac = "…", broadcast = "192.168.1.255" }` sends a magic packet from this machine
  (UDP port 9; it must be in the machine's network);
- `wake = { via = "router", mac = "…", interface = "br-lan" }` runs `etherwake -i <interface>
  <mac>` on the relay host over ssh (an OpenWrt router, a home server);
- `wake = { command = "…", via = "…" }` runs any command there (`{mac}` is replaced), or here
  without `via`.

`interface` goes only with `via`, `broadcast` only without it, and neither with `command`.

A machine without `wake` cannot be brought back by hostler: `sleep`, `hibernate` and `shutdown`
then need `--force`. An agent uses --force only with the operator's explicit permission. `reboot`
never needs it. A machine with `host = "local"` is only read; hostler
does not power off the machine its own service runs on.

Once an action is sent, the service watches the machine (a read every 10 s): wake is done when it
answers, reboot when it answers with a new boot, the others when it stops answering. The result
is the machine's `last_power` (`done`, `timed_out` after 5 minutes — 10 for a reboot — or
`failed`). `--wait` waits for it and exits 1 unless it is `done`.

Power actions change real machines that other people and agents may be using. An agent runs one
only when the operator asked for it.
