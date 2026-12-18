# hostler provider for e2e.com

`hostler-provider.mjs` is a `DeviceProvider` for e2e.com's mobile engine (`@e2e-dev/mobile`).
It lets hostler pick the phone, emulator or simulator each worker slot drives, so parallel e2e
runs and agents on this machine never drive the same device. It needs Node 22 or later and has
no dependencies. It is a repo file for now. Copy it into your project; it is not on npm yet.

```ts
// e2e.config.ts
import { mobile } from '@e2e-dev/mobile';
import { hostlerProvider } from './hostler-provider.mjs';

const iphone = mobile({
  platform: 'ios',
  device: hostlerProvider({ kind: 'simulator', boot: true }),
});

export default {
  targets: [{ name: 'iphone', engine: iphone, app: { bundleId: 'com.example.app' } }],
  workers: 2,
};
```

## Options

| Option | Default | Meaning |
|---|---|---|
| `platform` | the target's platform | `ios` or `android`. Leave it out: the engine's `platform` is what agent-device is told. A value that is not the target's is refused before anything runs. |
| `kind` | any | `physical`, `emulator` (Android) or `simulator` (iOS). Not with `device`. |
| `device` | none | One device by its alias or id (`hostler devices list`), instead of any free one. Never `auto` or `auto:…`. See [A named device](#a-named-device). |
| `boot` | `false` | Boot a shut-down emulator or simulator, headless. hostler shuts down only a device it booted itself, after 2 minutes with no claim and no agent-device session on it. Without `boot`, a shut-down emulator or simulator is not taken; physical devices are taken as they are. |
| `maxWait` | hostler's (5) | Minutes to wait for a free device; `0` waits until the run is interrupted. |
| `afterAcquire` | none | An async project hook `(lease, req) => void`, run once the device is held. See [Project setup: `afterAcquire`](#project-setup-afteracquire). |
| `hostler` | `hostler` | The hostler command, if it is not on `PATH`. |

Only devices registered with `hostler devices add` are leased. Any agent may add an AVD or a
simulator. A physical phone is added by a person.

## What it does

For every worker slot, `acquire` runs this command in the run's project root (`projectRoot`):

```
hostler hold device <device | auto:<platform>[:<kind>]> --distinct --while-parent --json [--boot] [--max-wait <min>]
```

- **`--distinct`** gives each slot a device this workspace does not use yet. A device that
  already carries one of this workspace's agent-device sessions is skipped too.
- **`--while-parent`** binds the hold to its parent process, the e2e runner. If the runner dies
  without releasing, hostler frees the device.
- **Inside `hostler run --device …`** the provider still takes other devices. It drops
  `HOSTLER_CLAIM_TOKENS` from the command's environment, and a distinct hold never joins the
  enclosing run's claim.

The lease is `{ id: <claim id>, deviceId: <agent-device id>, client: {}, hostler: {…} }`.
`deviceId` is the device's `agent_device_id`: a simulator's or iPhone's UDID, or an Android
device's adb serial (`emulator-5554` for a booted emulator, `ip:port` over Wi-Fi). `client: {}`
means the worker drives the device through the local agent-device daemon.

`lease.hostler` holds the device's facts, read from the hold:

| Field | Meaning |
|---|---|
| `claim` | The claim id (the same as `id`). |
| `alias` | The device's alias. |
| `hardware_id` | The stable hardware id: a phone's `ro.serialno` (Android) or UDID (iOS), an AVD's name, a simulator's UDID. It comes from the device: never use it as a path as it is. |
| `resource` | hostler's id of the device (`device:android:<serial>`, `device:ios:<udid>`, `device:android:avd:<name>`). |
| `platform` | `android` or `ios`. |
| `kind` | `physical`, `emulator` or `simulator`. |
| `transport_kind` | How it is reached now: `usb`, `wifi`, `emulator`, `simulator`, … |
| `transport` | The address on that transport: an adb serial or `ip:port`, an iOS UDID. |
| `manufacturer` | Android's `ro.product.manufacturer` (`samsung`, `Xiaomi`, …), `Apple` for iOS. |

A fact hostler does not know is `null`. The transport is the one at the grant: a phone can move
from USB to Wi-Fi later. Re-read it with `hostler devices show <alias> --json` right before a
device action that needs it.

**The agent-device rule:** the lease's `deviceId` alone picks the device. The lease has no
`device` (name) field, because e2e would select by name first and agent-device takes the first
name that matches. hostler exports nothing to the e2e workers: no `ANDROID_SERIAL` and no
`HOSTLER_DEVICE_*`. Only the lease reaches them. e2e passes the lease's `deviceId` to
agent-device as the device's UDID or serial. Inside `hostler run --device …`, the run's own
device variables are still in the environment that e2e inherits, but the lease's `deviceId` is
what picks the device.

`release` runs `hostler release <id>` in the same project root and environment as the acquire,
within e2e's cleanup budget. An already released claim counts as released. A lease this provider
did not acquire is refused, and nothing runs. If `acquire` fails or is interrupted after hostler
granted the claim, the provider releases the claim itself, because e2e releases only leases that
`acquire` returned.

hostler's waiting lines and warnings go to the run's progress log. One example is a warning that
an agent-device session is still open on a device at its release. The provider's own line names
the device by its alias and the claim, `holding device pixel as clm-…`.

**Device identifiers stay in the lease.** e2e shows the progress log and the error messages to
the person and the agents running the suite, so the provider never puts a device's serial, UDID,
address, hardware id or resource id there, nor the `device` option as you gave it. In hostler's
lines and errors each of them reads `<device>`. That covers every line the provider forwards,
before the grant and at the release: the values of `--serial`, `--udid`, `-s` and `--device` in a
suggested command (an `agent-device close …` hint, say), and any `emulator-N`, `ip:port`,
wireless-debugging name or UDID-shaped token, even of a transport the device moved to after the
grant. The known identifiers and the `device` option are then hidden where they stand as whole
words, so an alias such as `s` never breaks `--serial` apart; a word in the line equal to the
alias is hidden too. An error from a hostler command carries its code,
exit code and recovery; a command that fails without an answer is reported by its exit code
only (its output is in the progress log).

## A named device

`hostlerProvider({ device: 'pixel' })` holds that one device (by alias or id) for every slot.
The device's platform must be the target's; otherwise the provider releases the hold and throws.

`device` never takes `auto` or `auto:…`: hostler would read those as "any device". A device
aliased `auto` is named by its resource id (`hostler devices list`); for any free device, leave
`device` out. A name that only starts with `auto` (`autobahn`) is a name.

- **Another workspace's slot** (another checkout, another run) waits for the device, up to
  `maxWait`, and then fails with `queue_timeout`.
- **A second slot of the same workspace** is refused at once with `bad_request`: `--distinct`
  never gives one workspace the same device twice. With a named device, run one worker
  (`workers: 1`) per target, or name one device per target.

## Project setup: `afterAcquire`

A project often has its own setup for a leased device: a per-device agent-device state dir, its
preflight checks, a watcher for a vendor's install prompt. Put it in `afterAcquire`. It runs
inside `acquire` once the device is held, with a copy of the lease and e2e's request.

- **Only `client` is kept.** The hook may set `lease.client` (for example `client.stateDir`).
  `lease.hostler` is frozen. A hook that changes `id` or `deviceId`, or adds a `device`, is
  refused: the provider releases the claim and throws. A change to `req` changes nothing: the
  provider keeps its own project root, signal and a copy of the command environment from before
  the hold. A hook that changes `req.env` or `process.env`, even in place, does not move the
  release to another hostler.
- **Failure releases the device.** If the hook throws, or `req.signal` aborts while it runs (the
  run is interrupted, say), the provider releases the claim itself and `acquire` rethrows: the
  hook's own error, or an `AbortError` for an abort. No setup failure leaves a device held.
- **The provider cannot stop a running hook.** At an abort `acquire` rejects at once and the
  hook's later result is dropped, but the hook's own code goes on. Check `req.signal` after every
  `await` and before starting anything, so nothing starts once the device may be someone else's.
- **The hook's own error is shown.** e2e prints a rethrown error's message to the run's output.
  Never put typed text (a password, a code, a message) into it.

The wrapper pattern, in the project's `e2e.config.ts`:

```ts
import { createHash } from 'node:crypto';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { mobile } from '@e2e-dev/mobile';
import { hostlerProvider } from './hostler-provider.mjs';
import { currentTransport, preflight, watchInstallPrompt } from './e2e/device-setup';

/** Stops for what the hooks started; the project calls `stopAll()` at the end of the run. */
const stops = new Set<() => void>();
export function stopAll() {
  for (const stop of stops) stop();
  stops.clear();
}

const android = mobile({
  platform: 'android',
  device: hostlerProvider({
    kind: 'physical',
    async afterAcquire(lease, req) {
      // One agent-device daemon per device: a fixed-length name derived from hostler's id,
      // never a value the device reported.
      const key = createHash('sha256').update(lease.hostler.resource).digest('hex').slice(0, 32);
      lease.client.stateDir = join(homedir(), '.cache', 'my-app', 'agent-device', key);

      await preflight(lease.hostler.alias, { signal: req.signal });
      req.signal.throwIfAborted();

      if (lease.hostler.manufacturer === 'Xiaomi') {
        // The transport at the grant may be stale: read it now (hostler devices show --json).
        const transport = await currentTransport(lease.hostler.alias, { signal: req.signal });
        req.signal.throwIfAborted();
        const stop = watchInstallPrompt(transport); // returns an idempotent stop()
        stops.add(stop);
        req.signal.addEventListener('abort', stop, { once: true });
      }
    },
  }),
});
// targets and workers as in the first example
```

`req.signal` belongs to the acquire only. What the hook starts that outlives `acquire` (the
watcher above) is the project's to stop, at an abort and at the end of the run: e2e calls only
the provider's `release`, which runs `hostler release`.

## Errors

e2e prints only an error's message (as `ENGINE_FAILURE`, exit 3), so the provider puts hostler's
error code and its exit code into the message:

```
device provider "hostler" could not lease a device: hostler: queue_timeout (hostler exit 75): gave up after 15 s waiting for device pixel; the request was withdrawn
```

The thrown error also carries `code` (`queue_timeout`, `bad_request`, `not_in_project`, …),
`exitCode` and, when hostler gives one, `recovery`. A device's identifiers and the `device`
option read `<device>` in the message and the recovery.

## Scratch and CI runs

e2e 0.26 sends anonymous usage telemetry by default. Set `E2E_TELEMETRY_DISABLED=1` for scratch,
test and CI runs:

```
E2E_TELEMETRY_DISABLED=1 npx e2e run
```

Checked with e2e 0.26.0, `@e2e-dev/mobile` 0.13.0 and agent-device 0.21.46.

## Limits

- One failed slot fails the whole run (e2e's rule). With fewer free devices than slots, the
  slots wait up to `maxWait` and then fail.
- **A hold killed before it printed its claim keeps that claim until the runner exits.** If the
  hostler command dies after hostler granted the device but before it printed the claim, the
  provider never learns the claim id, so it cannot release it. The claim stays held, bound to the
  e2e runner, until the runner exits; then hostler frees it. That window is the whole of a
  `--boot` (up to a few minutes) when the command is killed: on Windows an interrupt kills it, and
  on Unix a command that does not stop within its grace is killed too. Until the runner exits,
  other workspaces wait for that device, `auto` slots of this workspace skip it, and a named
  device's next slot in this workspace is refused (`bad_request`). Ending the e2e run frees it.
- Interrupting a waiting `acquire` stops its hostler command. On Unix the command withdraws its
  request (SIGTERM). On Windows the command is killed, and the service drops the request at its
  next check. A claim the command printed before it stopped is released by the provider, and
  `acquire` throws. A claim granted before the command was killed but not yet printed stays held
  until the runner exits (above).
