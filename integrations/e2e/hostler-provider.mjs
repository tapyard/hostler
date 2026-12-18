// hostler's DeviceProvider for e2e.com (`@e2e-dev/mobile`): one hostler device hold per worker
// slot. Node >= 22, no dependencies. See README.md beside this file.
//
// Each `acquire` runs `hostler hold device <device | auto:<platform>[:<kind>]> --distinct
// --while-parent --json` in the run's project root: the named device, or a device this workspace
// does not use yet, held while the e2e runner (this process) lives. Then the project's
// `afterAcquire` hook runs. `release` runs `hostler release <id>`.
import { spawn } from 'node:child_process';

/**
 * A provider's own release (after a failed or aborted acquire) ends within 10 s, kill included:
 * stopped after 7 s, killed outright 1.5 s later, settled at most `KILL_SETTLE_MS` after that.
 */
const SELF_RELEASE_MS = 7_000;
/** How long a stopped release may take to exit before it is killed outright. */
const RELEASE_KILL_GRACE_MS = 1_500;
/** How long a stopped hold may take to exit (withdrawing its request) before it is killed. */
const HOLD_KILL_GRACE_MS = 10_000;
/** After a kill: how long to wait for the process to exit, then to read what it wrote. */
const KILL_EXIT_MS = 1_000;
const KILL_DRAIN_MS = 300;
/** At most this long from a kill to settling. */
const KILL_SETTLE_MS = KILL_EXIT_MS + KILL_DRAIN_MS;

// `_holdKillGraceMs` is for the tests only (tests/e2e_provider.rs): clamped to 1 s .. the default.
export function hostlerProvider({
  platform,
  kind,
  device,
  boot = false,
  maxWait,
  hostler = 'hostler',
  afterAcquire,
  _holdKillGraceMs = HOLD_KILL_GRACE_MS,
} = {}) {
  if (device !== undefined && (typeof device !== 'string' || device.trim() === '')) {
    throw new TypeError('hostlerProvider: `device` is a device alias or id');
  }
  if (device === 'auto' || device?.startsWith('auto:')) {
    throw new TypeError(
      'hostlerProvider: `device` names one device, never auto: for a device aliased auto, name ' +
        'it by its resource id (hostler devices list); for any free device, leave `device` out',
    );
  }
  if (device !== undefined && kind !== undefined) {
    throw new TypeError('hostlerProvider: `device` names one device; leave out `kind`');
  }
  if (afterAcquire !== undefined && typeof afterAcquire !== 'function') {
    throw new TypeError('hostlerProvider: `afterAcquire` is a function (lease, req) => void');
  }
  /**
   * What each lease was acquired with, by claim id: the project root, the command environment
   * and the redaction of its device's identifiers. Every release of it uses these, a repeated
   * one too; a lease not in here is refused. Kept for the provider's life.
   */
  const bindings = new Map();

  async function acquire(req) {
    // Captured before any project code runs: a hook that changes `req` changes nothing here.
    const { projectRoot: root, signal, log } = req;
    // One copy of the command environment, taken now: the hold and every release of its claim use
    // it, whatever a hook later does to `req.env` or `process.env` (HR-4).
    const env = holdEnv(req.env);
    const target = req.platform;
    if (signal.aborted) throw aborted(signal);
    if (platform !== undefined && target !== undefined && platform !== target) {
      throw own(
        new Error(
          `hostler: the provider's platform ${platform} is not the target's ${target}; ` +
            'nothing was held',
        ),
      );
    }
    const wanted = target ?? platform;
    let selector = device;
    if (selector === undefined) {
      selector = `auto:${wanted}`;
      if (kind !== undefined) selector += `:${kind}`;
    }
    const args = ['hold', 'device', selector, '--distinct', '--while-parent', '--json'];
    if (boot) args.push('--boot');
    if (maxWait !== undefined) args.push('--max-wait', String(maxWait));
    const named = redactor([device]);
    const ran = await run(hostler, args, {
      cwd: root,
      env,
      signal,
      log: (line) => log(named(line)),
      killGraceMs: Math.min(Math.max(Number(_holdKillGraceMs) || 0, 1_000), HOLD_KILL_GRACE_MS),
    });
    const envelope = parseEnvelope(ran.stdout);
    const claim = envelope?.ok === true ? envelope.data : undefined;
    if (typeof claim?.id !== 'string') {
      if (signal.aborted) throw aborted(signal);
      throw failure('hostler hold', ran, envelope, named);
    }
    const id = claim.id;
    const info = facts(claim);
    const deviceId = claim.resource?.attributes?.agent_device_id;
    // Progress and errors name the device by its alias only, never by an id or an address.
    const hide = redactor(
      [device, deviceId, info.transport, info.hardware_id, info.resource].filter(
        (v) => v !== info.alias,
      ),
    );
    const binding = { root, env, hide };
    const label = info.alias === null ? 'the device' : `device ${info.alias}`;
    // The claim is ours from here on: e2e never releases what a throwing acquire got.
    try {
      if (typeof deviceId !== 'string' || deviceId === '') {
        throw own(
          new Error(
            `hostler: ${label} has no agent_device_id (is it connected?); the hold was released`,
          ),
        );
      }
      if (wanted !== undefined && info.platform !== wanted) {
        throw own(
          new Error(
            `hostler: ${label} is an ${info.platform ?? 'unknown'} device, not ${wanted}; ` +
              'the hold was released',
          ),
        );
      }
      log(`holding ${label} as ${id}`);
      if (signal.aborted) throw aborted(signal);
      let client = {};
      if (afterAcquire !== undefined) {
        // The hook gets a copy: of its changes only `client` is kept, and a changed identity is
        // refused. No `device`: e2e would select by that name first.
        const view = { id, deviceId, client, hostler: Object.freeze({ ...info }) };
        await untilAborted(new Promise((resolve) => resolve(afterAcquire(view, req))), signal);
        if (signal.aborted) throw aborted(signal);
        if (view.id !== id || view.deviceId !== deviceId || 'device' in view) {
          throw own(
            new Error(
              'hostler: afterAcquire changed the lease\'s id, deviceId or device; only ' +
                '`client` may change. The hold was released',
            ),
          );
        }
        client = view.client;
        if (typeof client !== 'object' || client === null || Array.isArray(client)) {
          throw own(
            new Error('hostler: afterAcquire left `client` not an object; the hold was released'),
          );
        }
      }
      bindings.set(id, binding);
      return { id, deviceId, client, hostler: info };
    } catch (cause) {
      await selfRelease(id, binding, log, cause);
      throw cause;
    }
  }

  async function selfRelease(id, binding, log, cause) {
    try {
      await releaseClaim(id, binding, AbortSignal.timeout(SELF_RELEASE_MS), log);
    } catch (cleanup) {
      // A project's error (a hook's, a reporter's) may carry its own text: it stays in `errors`.
      const first = OWN.has(cause)
        ? messageOf(cause)
        : 'hostler: the acquire failed after the grant';
      throw own(
        new AggregateError(
          [cause, cleanup],
          `${first}; releasing hold ${id} also failed: ${messageOf(cleanup)} ` +
            `(hostler release ${id})`,
        ),
      );
    }
  }

  async function release(lease, ctx) {
    const id = lease?.id;
    const binding = typeof id === 'string' ? bindings.get(id) : undefined;
    if (binding === undefined) {
      throw own(
        new Error('hostler: this provider did not acquire that lease; nothing was released'),
      );
    }
    await releaseClaim(id, binding, ctx.signal, ctx.log);
  }

  async function releaseClaim(id, { root, env, hide }, signal, log) {
    const ran = await run(hostler, ['release', id, '--json'], {
      cwd: root,
      env,
      signal,
      log: (line) => log(hide(line)),
      killGraceMs: RELEASE_KILL_GRACE_MS,
    });
    // A claim that already ended (released, expired, taken over) answers ok too.
    if (ran.code === 0) return;
    if (signal.aborted) throw aborted(signal, `hostler release ${id} did not finish in time`);
    throw failure(`hostler release ${id}`, ran, parseEnvelope(ran.stdout), hide);
  }

  return { name: 'hostler', acquire, release };
}

/**
 * `lease.hostler`: the held device as the hold's attributes describe it. `transport_kind` is how
 * it is reached now (`usb`, `wifi`, `emulator`, `simulator`, …); `transport` is the address on it
 * (an Android serial or `ip:port`, an iOS UDID). A fact hostler does not know is `null`.
 */
function facts(claim) {
  const resource = claim.resource ?? {};
  const a = resource.attributes ?? {};
  const known = (value) => (typeof value === 'string' && value !== '' ? value : null);
  return {
    claim: claim.id,
    alias: resource.display !== resource.id ? known(resource.display) : null,
    hardware_id: known(a.hardware_id),
    resource: known(resource.id),
    platform: known(a.platform),
    kind: known(a.kind),
    transport_kind: known(a.transport),
    transport: known(a.serial) ?? known(a.udid),
    manufacturer: known(a.manufacturer),
  };
}

/**
 * `promise`, or an `AbortError` as soon as `signal` aborts, whatever the promise still does: a
 * project hook that ignores the signal cannot keep a claim past the abort. A late rejection of
 * the abandoned promise is dropped.
 */
function untilAborted(promise, signal) {
  if (signal.aborted) {
    promise.catch(() => {});
    return Promise.reject(aborted(signal));
  }
  let onAbort;
  const stopped = new Promise((_, reject) => {
    onAbort = () => {
      promise.catch(() => {});
      reject(aborted(signal));
    };
    signal.addEventListener('abort', onAbort, { once: true });
  });
  return Promise.race([promise, stopped]).finally(() =>
    signal.removeEventListener('abort', onAbort),
  );
}

/**
 * The run's environment for a hostler command, without `HOSTLER_CLAIM_TOKENS`: the provider
 * never joins a claim of an enclosing `hostler run` (P2-6).
 */
function holdEnv(env) {
  const merged = { ...process.env, ...env };
  for (const name of Object.keys(merged)) {
    // Windows names are case-insensitive.
    if (name.toUpperCase() === 'HOSTLER_CLAIM_TOKENS') delete merged[name];
  }
  return merged;
}

/**
 * Runs one hostler command to its end. Its stderr lines (waiting lines, warnings) go to `log`.
 * On `signal` the command is stopped (on Unix SIGTERM, so a waiting hold withdraws its request),
 * and still awaited: a claim it printed before it stopped must not be lost. `killGraceMs` after
 * the stop it is killed outright; what it wrote until then is still read, and the run settles
 * (`code: null`) within `KILL_SETTLE_MS`, whatever still holds its output open.
 */
function run(command, args, { cwd, env, signal, log, killGraceMs }) {
  return new Promise((resolve, reject) => {
    let child;
    try {
      child = spawn(command, args, { cwd, env, stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
    } catch (e) {
      reject(notStarted(command, e));
      return;
    }
    let stdout = '';
    let stderr = '';
    let partial = '';
    child.stdout.setEncoding('utf8').on('data', (text) => {
      stdout += text;
    });
    child.stderr.setEncoding('utf8').on('data', (text) => {
      stderr += text;
      const lines = (partial + text).split(/\r?\n|\r/);
      partial = lines.pop();
      for (const line of lines) say(log, line);
    });
    let killer;
    let settled = false;
    const settle = (code) => {
      if (settled) return;
      settled = true;
      signal.removeEventListener('abort', stop);
      clearTimeout(killer);
      say(log, partial);
      resolve({ code, stdout, stderr });
    };
    const stop = () => {
      child.kill();
      killer = setTimeout(async () => {
        child.kill('SIGKILL');
        // A claim the hold printed just before it died may still sit in the pipe: read it.
        const exited = child.exitCode !== null || child.signalCode !== null;
        if (!exited) await within(new Promise((r) => child.once('exit', r)), KILL_EXIT_MS);
        if (!child.stdout.readableEnded) {
          await within(new Promise((r) => child.stdout.once('end', r)), KILL_DRAIN_MS);
        }
        if (settled) return;
        // A grandchild may keep the pipes open: the bound holds without them.
        child.stdout.destroy();
        child.stderr.destroy();
        settle(null);
      }, killGraceMs);
    };
    if (signal.aborted) stop();
    else signal.addEventListener('abort', stop, { once: true });
    child.on('error', (e) => {
      if (settled) return;
      settled = true;
      signal.removeEventListener('abort', stop);
      clearTimeout(killer);
      reject(notStarted(command, e));
    });
    child.on('close', settle);
  });
}

/** `promise`, or nothing once `ms` have passed. */
function within(promise, ms) {
  let timer;
  return Promise.race([promise, new Promise((r) => (timer = setTimeout(r, ms)))]).finally(() =>
    clearTimeout(timer),
  );
}

/** A progress line for the run's reporter; a reporter that fails never stops a hostler command. */
function say(log, line) {
  const text = line.trim();
  if (text === '') return;
  try {
    log(text);
  } catch {
    // Progress only.
  }
}

/** stdout as a hostler `--json` envelope (the whole of it, else its last line), or `undefined`. */
function parseEnvelope(stdout) {
  const text = stdout.trim();
  for (const candidate of [text, text.split('\n').pop() ?? '']) {
    try {
      const value = JSON.parse(candidate);
      if (typeof value === 'object' && value !== null && typeof value.ok === 'boolean') return value;
    } catch {
      // Not this one.
    }
  }
  return undefined;
}

/**
 * A failed hostler command: its error envelope's code, exit code, message and recovery, with the
 * device's identifiers hidden (`hide`). e2e shows only an error's message, so the code is in the
 * message too (`hostler: queue_timeout (hostler exit 75): gave up after …`) as well as in `code`.
 * Without an envelope the message says only how it ended: its stderr went to the progress log.
 */
function failure(what, ran, envelope, hide) {
  const error = envelope?.ok === false ? envelope.error : undefined;
  const exit = ran.code === null ? 'killed' : `exit ${ran.code}`;
  let text;
  let recovery;
  if (typeof error?.message === 'string') {
    const code = typeof error.code === 'string' ? error.code : 'error';
    const tag = ran.code === null ? code : `${code} (hostler exit ${ran.code})`;
    text = `hostler: ${tag}: ${hide(error.message)}`;
    if (typeof error.recovery === 'string' && error.recovery !== '') {
      recovery = hide(error.recovery);
      text += `. To fix: ${recovery}`;
    }
  } else {
    text = `hostler: ${what} failed (${exit}) without an answer; its output is in the progress log`;
  }
  const e = own(new Error(text));
  e.code = error?.code;
  e.recovery = recovery;
  e.exitCode = ran.code;
  return e;
}

/** Errors the provider wrote itself (their messages hold no project text). */
const OWN = new WeakSet();

function own(e) {
  OWN.add(e);
  return e;
}

/**
 * `text` with device identifiers hidden. First `scrub` (on the text as hostler wrote it, so no
 * replacement can break a flag apart, HR2-3); then each of `values` (non-empty strings, longest
 * first) replaced by `<device>` where it stands as a whole token: a device's serial, UDID,
 * address, hardware id or resource id, and the `device` option as given. An alias never matches
 * inside a word, a flag or `<device>` itself.
 */
function redactor(values) {
  const hidden = [...new Set(values.filter((v) => typeof v === 'string' && v !== ''))].sort(
    (a, b) => b.length - a.length,
  );
  const tokens = hidden.map(
    (value) =>
      new RegExp(
        `(?<=^|[^${TOKEN}])${value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}` +
          `(?=$|[^${TOKEN}]|[.:](?:$|\\s))`,
        'g',
      ),
  );
  return (text) =>
    tokens.reduce((out, token) => out.replace(token, '<device>'), scrub(String(text)));
}

/**
 * The characters of a token: a literal is replaced only between other characters (or before a
 * `.` or `:` that ends a sentence or a label). `-`, `.`, `:`, `/` and `'` join words, flags,
 * addresses and paths.
 */
const TOKEN = "A-Za-z0-9_.:/<>'\\-";

/** A flag that takes a device, and its value (up to a sentence's closing punctuation). */
const DEVICE_FLAG = /(^|\s)(--serial|--udid|-s|--device)(=|\s+)(?!<device>)\S+?(?=[.,;)]?(?:\s|$))/g;

/**
 * Device identifiers in a line hostler wrote (HR-5), each replaced by `<device>`: the values of
 * `--serial`, `--udid`, `-s` and `--device` (in a suggested command), and any `emulator-N`,
 * `ip:port`, wireless-debugging mDNS name or UDID-shaped token. A UDID is uppercase hex
 * (simulators, CoreDevice, `00008101-…`) or 40 lowercase hex digits (an older iPhone); hostler's
 * own claim and workspace ids are lowercase UUIDs and stay.
 */
function scrub(text) {
  return text
    .replace(DEVICE_FLAG, '$1$2$3<device>')
    .replace(/\bemulator-\d+\b/g, '<device>')
    .replace(/\badb-\S+?\._adb-tls-(?:connect|pairing)\._tcp\.?/g, '<device>')
    .replace(/\[?\b\d{1,3}(?:\.\d{1,3}){3}\]?:\d{1,5}\b/g, '<device>')
    .replace(/\b[0-9A-F]{8}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{12}\b/g, '<device>')
    .replace(/\b[0-9A-F]{8}-[0-9A-F]{16}\b/g, '<device>')
    .replace(/\b[0-9a-f]{40}\b/g, '<device>');
}

function notStarted(command, cause) {
  const hint =
    cause?.code === 'ENOENT'
      ? `: ${command} was not found (install hostler, or pass hostlerProvider({ hostler: '<path>' }))`
      : `: ${messageOf(cause)}`;
  return own(new Error(`hostler could not start${hint}`, { cause }));
}

function aborted(signal, text = 'the device request was withdrawn (aborted)') {
  const e = new DOMException(`hostler: ${text}`, 'AbortError');
  if (signal.reason !== undefined) Object.defineProperty(e, 'cause', { value: signal.reason });
  return own(e);
}

function messageOf(e) {
  return e instanceof Error ? e.message : String(e);
}
