# Ranges: per-checkout values

A **range** is a value a checkout owns: Metro ports, or a block of phone numbers. hostler keeps
them machine-wide, so two checkouts, branches or agents never get the same port or block. There
are two kinds:

- **`ports`** is the reserved name of the machine's port pool. It is **monotonic**: a port ever
  issued or burned is never issued again, not after `workspace forget`, `ranges reassign` or a
  pool change. An installed Debug app may have the port baked in, so a retired port stays retired.
- **block** pools hand out aligned blocks of `size` decimal values. A block is reissued to a
  later workspace after its old workspace is forgotten; reserved runs are never issued.

A **pool** is machine-wide and named. A person defines or changes it, or the one-time import
defines it. A branch, a hook or a doctor fix never defines or changes one. There is **no default
ports pool**: until a person sets one (or the import does), a ports range cannot allocate.

A project's `hostler.toml` names its ranges, and only that:

```toml
# rn-looky's hostler.toml: no bounds, no policy
[ranges.metro]
pool = "ports"                  # the machine's port pool (reserved name)
slots = ["looky", "pulse"]      # consecutive values, bound by name

[ranges.stage-phones]
pool = "looky-stage-phones"     # a block pool a person (or the import) defined
slots = ["block"]               # one block per workspace
```

The CLI parses this checkout's own `hostler.toml` and sends its `[ranges]` with each request;
the service never stores declarations per project, so two branches cannot overwrite each other.
A workspace gets one allocation per declared range: one value per slot, bound by slot name.
Reordering slots in `hostler.toml` keeps each slot's value; changing a slot set, or moving a
range to another pool, is a `range_conflict` until `hostler ranges reassign <range>`.

## `hostler never writes your files`

hostler only stores the allocation in its own state. It writes **no project file** and exports
**no variable**. The project reads its values with `hostler ranges --json` (or `hostler ranges`
for people) and writes its own projections: `.env.local`, `ios/<App>/MetroPorts.local.h`,
`android/metro-ports.local.gradle`, or whatever the project uses. Each allocation carries a
`generation` number; a projection step records it and checks it before starting Metro or a build.

A sketch for a checkout that projects its Metro ports:

```sh
hostler ranges ensure --json   # allocate once (registers this checkout)
hostler ranges --json          # read allocations, generation and pools; allocates nothing
```

For example, with the `hostler.toml` above, `hostler ranges --json` answers

```json
{"ok":true,"data":{"workspace_id":"ws-1","allocations":[
  {"workspace_id":"ws-1","workspace_path":"/work/app","range":"metro","pool":"ports",
   "slots":[{"slot":"looky","value":"12100","last":null},
            {"slot":"pulse","value":"12101","last":null}],
   "generation":1,"allocated_at_ms":1797614611772,"import_id":null}],
 "missing":[],
 "pools":[{"definition":{"name":"ports","kind":"ports","from":"12100","to":"12999",
             "size":null,"reserved":[]},
           "high_water":"12102","defined_by":"person","import_id":null}]},
 "error":null}
```

A projection script reads `allocations`, finds the range it wants, and maps `slot` to `value`.
For a block slot, `value` is the first number and `last` the last number of the block.

## Commands

```sh
hostler ranges                  # this checkout's values, missing declared ranges, pools
hostler ranges --json
hostler ranges ensure           # allocate this checkout's whole declared set (registers it)
hostler ranges ensure --json
hostler ranges list             # every allocation on this machine, with workspace
hostler ranges list --json
hostler ranges reassign metro   # retire metro's values and allocate new ones
hostler ranges reassign metro --json
hostler ranges pool define looky-stage-phones --kind block --from <v> --to <v> --size 100 [--reserved A..B]...
hostler ranges pool set ports 12100-12999
hostler ranges pool set <name> <A-B> [--evict <workspace path>]...
hostler ranges import <manifest.json>
hostler ranges import --undo <import id>
```

All read and ensure commands have `--json` = the contract's `Envelope<…>`.

- **`hostler ranges`** is a read. It looks the checkout up without registering it and allocates
  nothing; an unregistered, copied, moved or forgotten checkout has no values yet and says so.
  It shows declared ranges without an allocation, the pools, and each pool's next port.
- **`hostler ranges ensure`** registers the checkout (as its first heavy run, claim or hold does)
  and allocates the whole declared set in one store transaction, or nothing. An identical retry
  is a no-op and keeps the generation; a failure keeps the old set. The workspace's id, path and
  pool definitions are rechecked inside the transaction. An unlisted checkout with legacy values
  is never bound by `ensure`: only an import binds burned values.
- **`hostler ranges list`** shows every allocation on the machine, with each workspace's id and
  path.
- **`hostler ranges reassign <range>`** retires the range's old ports and gives new ones in one
  transaction (a block range frees its old block first and may get the same block under a new
  slot name). It prints the new values, the retired values, and that **installed Debug apps built
  with the old values must be rebuilt**. It is an agent's command only with the operator's
  explicit permission. A lost reply costs at most one more retired pair; read `hostler ranges` to
  learn the result.
- **`hostler ranges pool define <name> --kind block --from <v> --to <v> --size <n> [--reserved
  A..B]…`** defines a block pool, or changes one. `--reserved A..B` never issues that run and
  repeats for more. **`hostler ranges pool set <name> <A-B>`** sets new bounds for a pool;
  `hostler ranges pool set ports <A-B>` defines the `ports` pool when it does not exist.
- Pool commands are **person-only**: the CLI checks for a terminal, shows a preview, and asks
  the person to type the pool's name; without a terminal it exits 1 (`not_interactive` in JSON)
  and prints the exact command. A direct service call without the person's confirmation is
  refused with `permission_denied`. There is no master-password gate for these; the terminal
  check is the gate.

## Pools

**The ports pool (`ports`):**

- bounds inside 1024–65535, never containing 5037, 8081 or 8082;
- outside the OS ephemeral range, read when the pool is set:
  - macOS: `sysctl net.inet.ip.portrange.hifirst/hilast`;
  - Linux: `/proc/sys/net/ipv4/ip_local_port_range`;
  - Windows: `netsh int ipv4 show dynamicport tcp`;

  when the probe cannot be read or parsed, the pool is set **with a warning**: "the ephemeral
  range could not be read; not checked";
- ports are issued from the high-water mark; a value ever issued or burned is never issued again;
- growing the upper bound keeps everything; shrinking below an issued value, or below a live
  allocation, is refused;
- **exhaustion** names the pool, the mark and `hostler ranges pool set ports <wider>`. Pruning
  or forgetting checkouts never cures it, because ports are never reissued.

**Block pools:**

- values are decimal digit strings of one length with an optional leading `+` that is kept;
  they are compared as unsigned 64-bit integers. Overflow, mixed lengths, `size` 0, `from > to`
  and a misaligned or overlapping reserved run are refused;
- blocks are aligned to `from` + k·`size`. A workspace gets the lowest free block index whose
  whole interval overlaps no live allocation and no reserved run;
- a block is reissued after its workspace is forgotten.

**Changing a pool** (`pool define` again or `pool set`):

- validates every live allocation against the new definition and refuses while any would fall
  outside the bounds, inside a reserved run, or overlap another;
- or, with `--evict <workspace path>` (repeatable), confirmed by the person, frees the named
  workspace's blocks in that pool; the path must name exactly one registered workspace. Ports are
  never evicted, only retired by `ranges reassign`;
- a definition change cannot be undone to reissue a port below one ever issued.

## `hostler.toml` declarations

Each range declares `pool` and `slots` only (never bounds or policy). Range, pool and slot names
are 1–32 bytes of lowercase letters, digits, `-` and `_`, starting with a letter; at most 16
ranges per project and 16 slots per range. A block pool needs exactly one slot; a ports range
allocates consecutive values from the high-water mark, in declaration order. A declaration
dropped from `hostler.toml` keeps its allocation and is listed after the declared ones; an
allocation ends only with `workspace forget`, `ranges reassign` or a person's pool change that
names the workspace.

## React Native example

For a React Native checkout whose `hostler.toml` declares the `metro` range above:

```sh
# allocate once; the project's projection step writes its own files from the JSON
hostler ranges ensure --json
hostler ranges --json
```

A projection sketch (Node, run after every allocation change):

```js
const out = execFileSync('hostler', ['ranges', '--json'], { cwd });
const view = JSON.parse(out).data;
const metro = view.allocations.find((a) => a.range === 'metro');
const ports = Object.fromEntries(metro.slots.map((s) => [s.slot, Number(s.value)]));
// write ios/<App>/MetroPorts.local.h and android/metro-ports.local.gradle yourself,
// with metro.generation in each projection; read them again before starting Metro or a build.
```

hostler never writes those files. Metro itself is started separately (`npx react-native start`
with the projected `ports.looky`); device builds use `hostler run --device`, and the React
Native examples in `hostler guide devices` and `hostler guide heavy` apply.

## Forgetting a checkout

`workspace forget` ends a workspace's allocations: **ports are retired** (never issued again) and
**blocks are freed** (reissued lowest-first). History stays.

```sh
hostler workspace --lookup [--json]                 # identify without registering; null when unknown/copied/forgotten
hostler workspace list [--json]                     # every workspace with last-seen time and allocations
hostler workspace forget <path|id> --expect-id <id> [--drop-reservations]
hostler workspace prune [--project <path>] [--dry-run]
```

- **`workspace forget`** is one transaction. It refuses, naming every live item, while the
  workspace has a lease, a hold, a waiting request, a takeover in progress, a mapped agent-device
  session, or a device end still waiting for an agent-device read ("checking"). Reservations also
  refuse it unless `--drop-reservations` is given, and each dropped one is named. It retires
  ports, frees blocks, keeps history, and records the id so a checkout presenting it later gets a
  **new id** and a rewritten id file.
- **Who may run it:** an agent, by id, when the checkout path is known to be gone. A path that
  exists or cannot be read needs a **person** at a terminal, who types the checkout's folder
  name. A missing leaf counts as gone only under its existing parent on the recorded device;
  an unreadable path, an unmounted volume or a missing parent counts as present/unknown.
- **`workspace prune`** previews (`--dry-run` only lists) and forgets this project's workspaces
  whose path is known to be gone; an unreadable path counts as present and is skipped. Each
  forget follows the rules above and refusals are listed, never forced. It is bound to one
  project (`--project <path>` or the current checkout) and refuses if the project's directory
  identity changed since registration. **An agent runs `hostler workspace prune` only with the
  operator's explicit permission.** A prune answer has a size budget; a very large set stops
  at the budget with a trailer saying how many gone checkouts remain to prune again.

Pruning and `--force` need the operator's explicit permission. An agent uses --force only with
the operator's explicit permission.

- **Limits (shared with the old tooling):** a session with **no workspace path, or a
  non-canonical one** (`.`/`..`) maps to no workspace: a grant still blocks the device, but
  forget cannot attribute such a session, so it neither refuses for it nor names it. A device
  end with no recorded owner (`None`) also blocks forgetting until the next good agent-device
  read. Heavy queue entries are keyed by path, not workspace id, and are not checked.

## The one-time import and its undo

`hostler ranges import <manifest.json>` carries another tool's ledger across in **one store
transaction**, writing no file and making **no reservations**. The manifest lists:

- the **pools** to define (name, kind, bounds, size, reserved runs);
- the **burn set**: value runs never issued by `ensure` (ports; for example every port below a
  high-water mark, every retired pair, and every pair of any worktree entry, live or gone);
- **bindings**: a registered checkout path, with an optional port pair and/or block.

It refuses the whole import, changing nothing and naming every problem, when:

- a listed path is not a **registered** workspace (register each checkout first with
  `hostler workspace --json`; an id file alone is inert to old tooling);
- a pool it would define already exists, with any definition (it never merges or retags);
- a listed workspace already has an allocation for that range;
- a binding's values are not consecutive, not inside the burn set, not an aligned free block, or
  are bound to another workspace;
- a port that was **issued before** is bound again by anything but an **exact replay** of an
  earlier import's binding: the same workspace, the same range and the same slot;
- the manifest's hash equals an import that stands: it answers "already imported as <id>" and
  changes nothing.

**Never split an import manifest.** Each pool's burns and bindings import together: splitting
would leave a port unburned (so `ensure` could issue it) or a binding without its pool. If an
import is too big **stop the cut-over and ask the operator**. The limits, checked before any
checkout is read: 16 pools, 4096 burn runs, burn runs that expand to at most 65536 values in all,
1024 bindings, 16 ranges per binding, 1024 allocations, 64 reserved runs per pool, a path of at
most 4096 bytes, and a 4 MiB record. An import that is too big means stopping the cut-over; do not
split it. A listed device reservation is not part of the import: recreate reservations afterwards
with the ordinary `hostler devices reserve <emulator-alias>` from each checkout; to roll one back,
run `hostler devices unreserve <emulator-alias>` from the **reserving** checkout. Physical-phone
reservations stay the person's.

**The import is person-only:** the CLI asks for a terminal first, before reading the file, shows
the plan and asks the person to type the manifest's file name. The file must be a regular file
of at most 8 MiB. **Two kinds of refusal:** a file the CLI cannot read as a manifest is
`bad_request`, naming a line and column, never a value; a manifest the service refuses (a limit,
a checkout that cannot be identified, a conflict with what the store holds) is `range_conflict`,
with its problems in `details.problems`. That list is bounded: past its budget the rest are
counted in one last line, `N more problems omitted`.

`hostler ranges import --undo <id>` is person-only too (the person types the import id). It
compares the live rows with the record of exactly what the import created and **refuses, naming
every differing row**, when a created allocation is missing (its workspace was forgotten), its
generation changed (a reassign; a no-op `ensure` does not change it), its slots or pool differ,
a created pool's definition changed, or a created pool holds an allocation the import did not
create. Otherwise it deletes exactly the allocations and pools it created and **keeps every
burned value**: a port that may sit in an installed app is never released. Claims and
reservations do not block undo, because the import made none. The same manifest can be imported
again after an undo (its values are already burned, and only an import may bind them).

## Errors

| Code | When | What resolves it |
|---|---|---|
| `range_pool_missing` | A declared range names a pool this machine has not defined. No value is issued before a person defines it. | a person runs the command in the recovery: `hostler ranges pool set ports <A-B>`, or `hostler ranges pool define <name> --kind block …`; an agent asks the operator |
| `range_exhausted` | No value is left in the pool: ports past the upper bound (pruning never cures it), or no free aligned block. | ports: a person widens the pool with `hostler ranges pool set ports <wider A-B>`; blocks: preview with `hostler workspace prune --dry-run`, then `hostler workspace prune` only with the operator's explicit permission, or a person widens the pool |
| `range_conflict` | A ranges change was refused, naming each item in `details.problems`: a pool change that would leave a live allocation outside or in a reserved run, changed slots in `hostler.toml`, an import or an undo that found something changed. Nothing was written. | the command in the recovery: `hostler ranges reassign <range>` for changed slots (an agent runs it only with the operator's explicit permission); otherwise a person resolves each named item |

A malformed declaration is `config_invalid` (the line is named, never its value); a malformed
pool definition is `bad_request` with its problems listed; a refused import is `range_conflict`
(above). `hostler
guide recovery` lists every code.
