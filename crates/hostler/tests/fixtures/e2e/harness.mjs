// Drives integrations/e2e/hostler-provider.mjs the way e2e's `LeasedDevices` does: every slot's
// `acquire` at once, then `release` once per returned lease (tests/e2e_provider.rs).
//
// argv: <provider.mjs> <config JSON>. Config: `options` (hostlerProvider's), `platform`, `slots`,
// `projectRoot`, `abortGate` / `releaseGate` (files the test creates to abort the acquires or
// start the releases), `releaseTimes` (each lease released this often), `onGrant` (`abort` or
// `throw` when the provider logs its grant line), `afterAcquire` (the project hook, below),
// `hookGate` (a file the test creates to let each hook go on, after it said `hook` with the lease
// it got), `releaseForeign` (also release a lease the provider never gave), `exitGate` (a file
// the test creates to let the harness exit; until then node, the holds' parent, still runs).
// stdout: one JSON event per line.
//
// Hooks: `stateDir` sets `client.stateDir` to `stateDir`; `throw` throws `hookError`; `abort`
// waits for the abort and throws its reason; `slow` never settles and ignores the abort; `late`
// is a preflight that resolves after the abort, then checks the signal before it would start a
// watcher (says `watcher`); `steal` (two slots) copies slot 0's id and deviceId over slot 1's
// lease; `device` adds a `device` field; `reroot` changes `req.projectRoot` and `req.env`, then
// throws; `env` and `envThrow` set `HOSTLER_HOME` to `elsewhere` in place in `req.env` and in
// `process.env`, then return or throw. Each acquire's `req.env` is its own copy of the
// environment, as e2e passes it.
import { existsSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const [providerPath, configText] = process.argv.slice(2);
const config = JSON.parse(configText);
const { hostlerProvider } = await import(pathToFileURL(providerPath).href);
const say = (event) => process.stdout.write(`${JSON.stringify(event)}\n`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const seen = [];
const hooks = {
  stateDir: async (lease) => {
    lease.client.stateDir = config.stateDir;
  },
  throw: async () => {
    throw new Error(config.hookError ?? 'preflight failed');
  },
  abort: (_, req) =>
    new Promise((_, reject) => {
      if (req.signal.aborted) reject(req.signal.reason);
      req.signal.addEventListener('abort', () => reject(req.signal.reason), { once: true });
    }),
  slow: () => new Promise(() => {}),
  late: async (_, req) => {
    await new Promise((resolve) => {
      const later = () => setTimeout(resolve, 200);
      // The abort may already have come while the hook waited at its gate.
      if (req.signal.aborted) later();
      else req.signal.addEventListener('abort', later, { once: true });
    });
    // The README's pattern: check the signal after each await, before starting work.
    say({ event: 'watcher', started: !req.signal.aborted });
    req.signal.throwIfAborted();
  },
  steal: async (lease, req) => {
    seen[req.slot] = { id: lease.id, deviceId: lease.deviceId };
    while (seen.filter(Boolean).length < 2) await sleep(20);
    if (req.slot === 1) Object.assign(lease, seen[0]);
  },
  device: async (lease) => {
    lease.device = 'iPhone 17 Pro';
  },
  env: async (_, req) => {
    req.env.HOSTLER_HOME = config.elsewhere;
    process.env.HOSTLER_HOME = config.elsewhere;
  },
  envThrow: async (_, req) => {
    req.env.HOSTLER_HOME = config.elsewhere;
    process.env.HOSTLER_HOME = config.elsewhere;
    throw new Error('preflight failed');
  },
  reroot: async (_, req) => {
    req.projectRoot = config.elsewhere;
    req.env = { ...req.env, HOSTLER_CLAIM_TOKENS: 'not-a-token' };
    throw new Error('preflight failed');
  },
};
const options = { ...(config.options ?? {}) };
if (config.afterAcquire !== undefined) {
  const hook = hooks[config.afterAcquire];
  options.afterAcquire = async (lease, req) => {
    say({ event: 'hook', slot: req.slot, lease: structuredClone(lease) });
    await gate(config.hookGate);
    return hook(lease, req);
  };
}
const provider = hostlerProvider(options);
const failure = (e) => ({
  name: e?.name,
  message: String(e?.message ?? e),
  code: e?.code,
  exitCode: e?.exitCode,
  recovery: e?.recovery,
});

// Resolves once `path` exists (at once without one); `stop` ends the wait unresolved.
const gate = (path, stop = new AbortController().signal) =>
  new Promise((resolve) => {
    if (path === undefined) return resolve();
    const timer = setInterval(() => {
      if (existsSync(path)) {
        clearInterval(timer);
        resolve();
      }
    }, 50);
    stop.addEventListener('abort', () => clearInterval(timer), { once: true });
  });

const controller = new AbortController();
// The abort gate is watched until every acquire has settled (it keeps node running while a
// project hook waits for the abort), then no longer.
const acquiring = new AbortController();
if (config.abortGate !== undefined) {
  gate(config.abortGate, acquiring.signal).then(() => controller.abort());
}

say({
  event: 'start',
  pid: process.pid,
  tokens: process.env.HOSTLER_CLAIM_TOKENS !== undefined,
  name: provider.name,
});

const slots = config.slots ?? 1;
const settled = await Promise.allSettled(
  Array.from({ length: slots }, (_, slot) =>
    provider.acquire({
      platform: config.platform,
      runId: 'run-1',
      targetName: 'app',
      slot,
      slots,
      agentDeviceVersion: '0.21.46',
      projectRoot: config.projectRoot,
      env: { ...process.env },
      signal: controller.signal,
      log: (line) => {
        say({ event: 'log', slot, line });
        if (line.startsWith('holding ')) {
          if (config.onGrant === 'abort') controller.abort();
          if (config.onGrant === 'throw') throw new Error('the log failed');
        }
      },
    }),
  ),
);
acquiring.abort();
const leases = settled.filter((s) => s.status === 'fulfilled').map((s) => s.value);
say({
  event: 'acquired',
  leases,
  errors: settled.filter((s) => s.status === 'rejected').map((s) => failure(s.reason)),
});

if (config.releaseForeign) {
  const foreign = await provider
    .release(
      { id: 'clm-not-from-this-provider', deviceId: 'x', client: {} },
      { env: process.env, signal: AbortSignal.timeout(30_000), log: () => {} },
    )
    .then(
      () => undefined,
      (e) => failure(e),
    );
  say({ event: 'foreign', error: foreign });
}

if (leases.length > 0) {
  await gate(config.releaseGate);
  const errors = [];
  for (let round = 0; round < (config.releaseTimes ?? 1); round += 1) {
    const done = await Promise.allSettled(
      leases.map((lease) =>
        provider.release(lease, {
          runId: 'run-1',
          targetName: 'app',
          env: process.env,
          signal: AbortSignal.timeout(30_000),
          log: (line) => say({ event: 'log', line }),
        }),
      ),
    );
    errors.push(...done.filter((s) => s.status === 'rejected').map((s) => failure(s.reason)));
  }
  say({ event: 'released', errors });
}

await gate(config.exitGate);
