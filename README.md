# hostler

The resource coordinator for parallel AI agents. Several agents work on one machine at once and
compete for things it has only one of — CPU during a native build, a test phone, the screen, a
test account. hostler hands those resources out in turn instead of letting the agents race.

**Pre-release.** The CLI, service and macOS app use contract 9. Upgrade them together.
hostler coordinates heavy jobs, secrets, the screen, test accounts and devices (Android
everywhere, iOS on macOS). It can also monitor and control your other computers.

## Install from source

```sh
cargo install --path crates/hostler
```

The binary is `hostler`; it needs no daemon setup — clients start the per-user service on demand.

## The macOS app

Use the native menu-bar app to see what is running and answer requests from agents.

- The **status item's popover** shows the connection, the secrets database with Unlock or Lock, the
  pending secret and account requests, the heavy queue and the devices in short, and the commands
  to open the window, Settings or About hostler, or quit.
- The **window** shows devices, machines, the heavy queue, the screen, accounts, secrets and
  registered projects, with their claims and health. About hostler shows versions, memory use
  and update commands.
- **Notifications** cover a new device, a pending request, a stuck heavy task, a takeover, a machine
  alert, a replaced secrets database or an available update. Choose which ones appear in Settings.

The app is a **client of the service**, over the same socket as the CLI. It never starts the
service by itself: with the service not running it says so and shows the command to type, and
only the popover's **Start** button runs the registered service's start — and only on the default
home, never for a custom `HOSTLER_HOME`. The master password gates actions such as revealing or
exporting secrets. Other programs running as your OS user can also reach the socket. See
`hostler guide secrets` for the security limits.

The app needs **macOS 14.2 or later**. By default `scripts/macos.sh install` signs with a
Developer ID Application identity and matching provisioning profile for the app. It looks for
`~/Library/Developer/hostler/Hostler_Developer_ID.provisionprofile` or the file named by
`HOSTLER_PROVISIONING_PROFILE`. Without that identity and profile, use `--ad-hoc`. Local
builds are not notarized.

```sh
scripts/macos.sh build     # the Debug app and its hosted tests
scripts/macos.sh app       # the Release app, copied to tmp/app/Hostler.app
scripts/macos.sh install   # Developer ID signed, copied to /Applications
scripts/macos.sh install --ad-hoc  # local install without Keychain support
```

`Open at login` needs the copy in `/Applications`; from anywhere else the toggle is disabled and
says so. Install the service once so the app finds it:

```sh
cargo install --path crates/hostler   # if it is not installed yet
hostler service install
open tmp/app/Hostler.app              # or /Applications/Hostler.app after install
```

Unlock or create the database in Secrets, Accounts or the menu bar panel; **Lock** is in the
Secrets header and the panel, and the sidebar shows the state beside Secrets. In the signed app,
**Save the password in the Keychain and unlock with Touch ID** saves the master password for
this hostler home only. It is off by default; while unlocked, **Touch ID: off · Turn On…** in
Secrets saves it after checking the password. Touch ID or the Mac login password then
authorizes unlock and protected actions. The app prompts once per locked service instance.
**Touch ID: on · Forget** removes it.

The interface is **English and Russian**, following the system language (System Settings ›
General › Language & Region › Applications to choose one for hostler alone). CLI output, method
names and the contract stay English. `macos/SMOKE_TEST.md` is the manual checklist for the
AppKit parts and the whole app.

## Set a project up

```sh
hostler init              # preview: toolchain, app ids, the proposed hostler.toml, the steps
hostler init --write      # write hostler.toml (only when absent) and the agent-docs block
hostler doctor            # every check with its fix; --fix applies the safe ones
```

`hostler init` never rewrites an existing `hostler.toml`, never writes a user-level agent config
and never commits; it prints the person-only steps (approve the project, unlock the database,
import an env file, set an account) instead of running them, and places one marked block
(`<!-- hostler:begin -->` … `<!-- hostler:end -->`) in the project's agent docs. `hostler doctor`
exits 0 when no problem remains, 1 when one does, and 78 when it cannot run. `hostler guide init`
and `hostler guide doctor` are the full detail.

## Heavy queue

Wrap commands that saturate the CPU; they run one at a time across every project and worktree on
the machine:

```sh
hostler run --heavy -- ./gradlew assembleRelease
hostler run --heavy=deps --max-wait 90 -- yarn install
hostler run --heavy=ios-build --no-wait -- pod install
```

`--max-wait` is minutes (default 60, `0` = no limit). `--no-wait` exits **75** instead of waiting.
Exit **75** also means the request timed out or was withdrawn before it started. While waiting,
hostler prints your position on stderr every 30 seconds. If the service is unavailable, the command
runs unqueued after one warning — a broken hostler never blocks work.

Inspect and operate the queue:

```sh
hostler queue                         # capacity, running and waiting tasks
hostler queue history --since 1d      # finished tasks, newest first
hostler queue withdraw --id <id>      # withdraw a request that has not started
hostler queue capacity set 2          # 1–16, default 1
hostler guide heavy                   # the full agent guide
```

`hostler queue release --id <id> --force` frees a slot while its command may still run. An agent
uses --force only with the operator's explicit permission.

## Secrets

Each project's secrets live in one KeePass database in hostler's state directory, `~/.hostler`. Values are
injected by name and never pass through a command line or hostler's output.

```sh
hostler unlock                        # a person types the master password once per service start
hostler project approve               # a person approves this checkout, once
hostler secret set API_KEY            # a person types the value (or pipes it on stdin)
hostler secret import .env.local      # all-or-nothing; up to 1 MiB; prints names only
hostler run --secret API_KEY -- ./deploy
hostler run --secret-file TLS_CERT -- env
```

`secret set` reads at most 64 KiB from stdin (one trailing newline is stripped); `secret import`
reads one `.env`-style file up to 1 MiB and stores nothing on any problem. An unreadable import file
or one over the limit is refused with a fixed message that does not repeat the path.

`--secret NAME[=VAR]` puts the value in an environment variable; `--secret-file` writes it to a
private file named `secret-NAME` in a per-run directory, puts the file's full path in the
variable, and removes the file after the command (prefer it for tools that log their environment).
Both are repeatable and compose with `--heavy`. The command's stdout and stderr are masked
(`***`). A secrets problem refuses before the command starts: exit **78**.

Agents ask for a secret instead of for a value, and wait for a person:

```sh
hostler secret request API_KEY --reason "needs the payments API for the integration test"
hostler secret requests               # pending requests machine-wide
hostler secret decline <id|NAME>      # answer a pending request
hostler secret list                   # declared and stored names, state and purpose
```

A request waits 10 minutes by default (`--max-wait 0` is no limit) and exits **75** on timeout,
**130** on Ctrl+C, and **1** when a person declines. While waiting it prints the exact command a
person should run, every 30 seconds and on every change.

`unlock`, `project approve`, `secret share`/`unshare` and import's delete prompt are person-only:
"A person runs this; an agent asks the operator." `hostler service restart` locks the database
again. Unlock in the app or run `hostler unlock` afterwards. See `hostler guide secrets` for the
full agent guide.

### Moving secrets and replacing a database

Only a person performs these actions. Agents always ask the operator. The terminal commands
prompt for passwords.

**Export** in Secrets or run `hostler secret export share.zip` for this checkout's approved
project. Select other projects with `--project NAME` or use `--all`. Only owned, stored secrets
and accounts travel. Choose a strong archive password and send it separately. The optional key
file is fresh for each export. Use `--key-file separate` to send it apart from the ZIP. A key
inside the ZIP leaves the password as the archive's only protection.

**Import** in Secrets or run `hostler secret import-archive share.zip`. Preview the names and
map projects to approved local projects (`--map FROM=TO`). Entries are copied to your database.
Existing entries are skipped unless you choose overwrite, which replaces an entire account.
With no database, choose a new master password. By default the sender requires it to differ
from the archive password. An existing database keeps its password.

**Forgot the master password?** Choose **Replace the Database…** in Secrets or run
`hostler unlock --recreate` and type `recreate` to confirm. This creates an empty database
and keeps the original as `hostler.kdbx.replaced-<time>` beside it. Projects, approvals and
shares stay. You must enter every secret and account value again.

The database is KeePassXC-compatible KDBX 4.1 (`hostler.kdbx`; `hostler secret status` prints the
path). Open it in KeePassXC to inspect or edit it — hostler re-reads outside changes and never
replaces a file it has not checked.

> hostler protects against accidental exposure and against agents that follow this guide: values never appear in any hostler output, log, error, event, history row, Debug print or panic message, and no command prints a value. It does not protect against a malicious process of your own OS user: such a process can talk to the socket, run `hostler run --secret X -- sh -c 'echo $X | base64'`, or read hostler's memory.

## Claims: the screen, test accounts and devices

The screen (this machine's desktop session), each project's test accounts and the registered
devices are exclusive, one workspace at a time. A claim is either a **lease** — `hostler run
--screen` / `--account` / `--device` holds the resource for one command and releases it when the
command ends — or a **hold**:

```sh
hostler hold screen                     # TTL 30 minutes: --ttl MIN, --while-parent, --while-pid PID
hostler hold account qa-user
hostler hold device pixel-9-emu         # --boot for a shut-down AVD or simulator (headless)
hostler hold renew <id>
hostler release <id>
hostler run --screen -- ./drive-the-gui
hostler run --heavy --account qa-user -- ./integration
hostler run --heavy=gradle --device pixel-9-emu -- ./gradlew connectedAndroidTest
hostler account set qa-user --field session   # a person; the value at a hidden prompt or on stdin
```

Further runs and holds of the same workspace join its claim (accounts, devices, and the screen
under a hold); another workspace waits, with a line naming the holder, its command and your
position. `--max-wait` bounds the whole run, claims and the heavy slot alike (default 5 minutes when only
claims are asked for; with `--heavy` the heavy default, `$HOSTLER_HEAVY_MAX_WAIT` or 60 minutes);
claims are taken first, so a device stays yours while the run waits for the slot;
`--no-wait` exits **75**; both need `--heavy` or a claim flag (otherwise exit **2**); Ctrl+C
withdraws. A run that took a resource ends with one summary line per resource.
Seizing a live holder is `--force --confirmation <screen|name|device-alias>`, which stops every
process using the resource first. An agent uses --force only with the operator's explicit permission.

Account fields arrive as `HOSTLER_ACCOUNT_NAME` and `HOSTLER_ACCOUNT_<FIELD>` and are masked like
secrets. A person sets accounts up; an agent that needs one asks with `hostler account request
<name> --field <field> --reason "<why>"` and waits for the person. Claims belong to a workspace
(one checkout) and survive restarts and `git worktree move`. `hostler status` shows the heavy
queue, every resource and the secrets database; `hostler guide holds`, `hostler guide screen`,
`hostler guide accounts` and `hostler guide devices` are the full agent guides.

## Devices

Phones, emulators and simulators are resources too. A person registers a physical phone; agents may
add, rename and remove AVDs and simulators:

```sh
hostler devices tools --detect        # once, from the person's own shell
hostler devices list                  # registered and new physical devices; --all for more
hostler devices add Pixel_9 --alias pixel-9-emu   # an AVD or simulator: an agent may
hostler run --heavy=gradle --device pixel-9-emu -- ./gradlew connectedAndroidTest
hostler run --device pixel-9-emu -- adb shell getprop ro.product.model
hostler hold device pixel-9-emu       # keep it across commands
hostler hold device iphone-air-sim --boot
hostler devices forget-sessions pixel-9-emu   # a person, while agent-device cannot be read
```

A person registers a physical phone with `hostler devices add <serial>` and types its model.
Agents act on named emulators and simulators (`pixel-9-emu`, `iphone-air-sim`); physical phones
and `auto` selection are the operator's choice. `--device` takes an alias or id, or `auto`,
`auto:<platform>`, `auto:<platform>:<kind>`; `auto` takes this workspace's live claim or
reservation, then the first free compatible device. A named
device that is not connected is waited for, never substituted. `--boot` boots an existing AVD or
simulator headless; hostler shuts it down 2 minutes after its last claim and session unless a hold
keeps it. The command gets `HOSTLER_DEVICE_ID`, `HOSTLER_DEVICE_ALIAS`, `HOSTLER_DEVICE_PLATFORM`,
`HOSTLER_LEASE_ID`, `ANDROID_SERIAL` (Android) or `HOSTLER_DEVICE_UDID` (iOS), and
`HOSTLER_AGENT_DEVICE_ID`.

An agent-device session counts as your workspace's use and never blocks it; it blocks every other
workspace until `agent-device close`. Inside a run, pass `--serial "$ANDROID_SERIAL"` or `--udid
"$HOSTLER_DEVICE_UDID"`. A run that ends with its session open prints the exact close command. A
hostler takeover closes the holder's sessions; the device alias is the `--confirmation` token, and
`--force` with `auto` exits 2. An agent uses --force only with the operator's explicit permission.

`hostler guide devices` covers onboarding, telemetry, installs, the two agent-device shapes, the
freshness gate after a claim ends, and the person-only `devices forget-sessions` escape when
agent-device cannot be read. `hostler status` shows the registered devices and a count of new ones.

## Machines

hostler also watches the person's other computers — servers, desktops, the other Macs — over
`ssh`, and powers them. They are listed in `~/.hostler/machines.toml`:

```sh
mkdir -p ~/.hostler && hostler machines config --example > ~/.hostler/machines.toml
hostler machines                      # state, CPU, memory, the main disk, disk load, alerts
hostler machines show desktop         # every disk, swap, load, the last power action, history
hostler machines wake desktop --wait  # a magic packet, or etherwake on a router over ssh
hostler machines sleep desktop
hostler machines reboot vps1 --wait
hostler machines shutdown desktop
hostler machines alerts desktop D: on # enable alerts for this disk
hostler machines main-disk desktop D: # select the disk for the list and history
hostler machines threshold desktop --disk D: --disk-percent 97
```

By default only the system disk raises alerts, including on machines with existing per-disk
thresholds. Set `alert = true` in another disk's entry to opt in. The list and history show
`main_disk` when available, falling back to the system disk and then the fullest disk.

The service reads each machine on an interval (Linux, macOS and Windows; the key must work in
`BatchMode`), keeps an hour of history and raises alerts on full disks, memory and CPU, and on an
always-on server that stops answering; `hostler machines threshold` (or Change Threshold… in the
app) raises the threshold an alert crossed, for the machine or one disk. A machine hostler cannot wake again needs `--force` to
sleep or shut down. An agent uses --force only with the operator's explicit permission. The app
has a Machines section. `hostler guide machines` has the file's format and the power commands.

## Service

```sh
hostler service status                # running, pid, versions, socket
hostler service start | stop | restart
hostler service install | uninstall   # register with launchd / systemd / Task Scheduler
```

`stop`, `restart`, `install` and `uninstall` refuse while heavy tasks or claim runs run, or a
takeover is in progress, unless `--force`. An agent uses --force only with the operator's explicit
permission. A service hostler starts itself gets a clean environment (never a run's injected
values), and `HOSTLER_HOME` must be an absolute path (a relative one is refused).

After upgrading the binary, `hostler service start` replaces an older service that has no live
work and a locked secrets database; an older client never stops a newer service, and a stop or a
restart locks the database (a person runs `hostler unlock` after it). `hostler doctor` names the
side that is old.

### Update checks

By default the release service uses curl once a day to read the public version list at
`https://index.crates.io/ho/st/hostler`. The CDN sees your IP address and the user agent
`hostler`. The request contains no installed version, machine or user ID, cookies or project
data. Offline, the service keeps the last known version and retries after six hours. It only
reports updates. You choose when to install them.

Use `hostler service updates` for status, `--check-now` for a manual check and
`hostler service updates --off` to disable checks for this home. You can also switch them off
in Settings or set `HOSTLER_UPDATE_CHECK=0` in the service environment.

## Agent sandboxes

The service runs outside any agent's sandbox; a sandboxed agent needs the socket. In Claude Code,
add `sandbox.network.allowUnixSockets: ["<socket path>"]` to the settings; in Codex, install the
rule file `hostler guide sandbox` prints — Codex's `.rules` exec policy runs a matched
`hostler …` command outside the sandbox. A denial is `sandbox_denied`, never "not running", and
hostler starts nothing; a sandboxed `hostler run --heavy` then runs unqueued after one warning.

All read commands accept `--json` and print the contract's `Envelope`.

## Licence

MIT.
