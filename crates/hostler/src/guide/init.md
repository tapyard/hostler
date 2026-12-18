# Setting a project up: hostler init

`hostler init` is how a project starts using hostler. It reads the checkout, proposes
`hostler.toml`, places the hostler block in the project's agent docs, lists the steps that need a
person, and installs or starts the service. It previews by default; `--write` writes.

```sh
hostler init              # preview: nothing is written, started or stopped
hostler init --write      # writes hostler.toml (only when absent) and the docs block, and acts
hostler init --json       # Envelope<InitReport>
```

It runs for the git checkout around the current directory; outside one it answers
`not_in_project`. Preview and `--write` print the same report:

- the toolchains and app ids it found, and the env files with a count of their names — names
  only, never a value (see "Env files and templates");
- the state of `hostler.toml`: absent (with the proposed file), valid, or invalid with its
  problems by line;
- the docs changes, one per file;
- the service column (below);
- the steps, grouped `for you (agent)` and `for the person`.

Exit 0 means the run completed (or previewed) cleanly; exit 1 means it refused — an invalid
`hostler.toml`, broken hostler markers, `not_in_project`, or an internal error. A refused run
writes no project file (the service column is still reported, and `--write` may still install or
start the service).

## What `--write` writes

- **`hostler.toml`, only when the checkout has none.** An existing file is never rewritten, not
  even when it is invalid. The proposal carries the detected app ids under `[apps]`, one secret per
  distinct name of the value files and the templates (sorted; the purpose is the template's
  comment above the name, else a TODO; no `env`, the name is the variable), the toolchain's heavy
  commands under `[heavy]` (a React Native project includes `android/gradlew`), and the agent docs
  under `[agents] docs`. Init never proposes `[ranges]`: a project adds its own. Nothing commits.
- **The hostler block in the agent docs**, between its markers:
  `<!-- hostler:begin -->` … `<!-- hostler:end -->`. It goes into the files of `[agents] docs`, by
  default `AGENTS.md`, which is created when missing. The block is appended after one blank line,
  or replaced in place when it is already there; the file's line endings are kept, and a second
  `--write` changes nothing. A `CLAUDE.md` that is a symlink to `AGENTS.md`, or that imports it
  with `@AGENTS.md`, gets no second block (`covered by AGENTS.md`). A symlink is never written
  through, a read-only file is refused, and broken markers are a problem with their line.
- **The service**, in the column below.
- Nothing else: no user-level agent config, no file under `.claude/` or `.codex/`, no commit.

The block is short (at most 25 lines) and holds only placeholders:

- the heavy-build line, with this project's listed commands. With a Gradle wrapper (`./gradlew`
  or `gradlew.bat`) among them it reads `hostler run --heavy=gradle -- ./gradlew <task>`, else
  `hostler run --heavy -- <cmd>`;
- the device line: a named emulator or simulator alias, `hostler run --device <emulator-alias>
  -- <cmd>` with `adb install <apk>` as the example, and the hold `hostler hold device
  <emulator-alias>`. A physical phone is the operator's choice; an agent never uses `auto` or a
  physical alias.
  What builds with Gradle on a device queues as a heavy build too, so the line adds it as a whole
  command: in a React Native project
  `hostler run --heavy=gradle --device <alias> -- sh -c 'npx react-native run-android --device "$ANDROID_SERIAL" --no-packager'`
  (Metro started separately: `npx react-native start`), with a Gradle wrapper
  `hostler run --heavy=gradle --device <alias> -- ./gradlew installDebug`, and both when both
  apply. The React Native line names the device itself because the React Native CLI does not
  read `ANDROID_SERIAL` (see `hostler guide devices`);
- a ranges line when `hostler.toml` declares `[ranges]`: `hostler ranges` reads this checkout's
  values, `hostler ranges ensure` allocates them, and hostler never writes the project's files;
- the secret line and the screen line;
- the force rule, word for word: An agent uses --force only with the operator's explicit
  permission.
- the pointer to `hostler guide start`, `hostler doctor` and `hostler guide sandbox`;
- the device-handling rules line (below).

No secret name and no app id is written into it. Its text follows `hostler.toml` and whether the
checkout is React Native, so a change to either makes the block stale: `hostler init --write` and
`hostler doctor --fix` write the same new text.

## Env files and templates

Init reads env files for their **names** only: on every line it looks at the text up to the
first `=` (an optional `export `, the name, spaces) and never at what follows. A line it cannot
read that way marks the file `unparseable` (the report never says which line or what it holds),
and the other lines still count.

- **Value files** (`kind: values`): the checkout root's `.env`, `.env.local` and `.env.*.local`,
  and `.env.local` one folder down. Each one that holds declared names gets the person's
  `init.secrets.import.<file>` step.
- **The main checkout** (`main_checkout: true`): from a linked worktree, the same value files in
  the project's main checkout, where a project's own env helper often keeps them. Its step
  is `init.secrets.import.main-checkout.<file>`, with the file's absolute path:
  `hostler secret import <path> --delete`. Nothing outside the checkout is read unless the main
  checkout is proven from both sides: this checkout's `.git` is a gitfile that points to
  `<common>/worktrees/<name>`, that folder's `gitdir` file points back to this checkout's `.git`,
  its `commondir` resolves to `<common>`, and `<common>` is `<main>/.git`, a real folder, in a
  repository that is not bare. A root `.git` gitfile, a `--separate-git-dir` or a `commondir`
  that leads elsewhere has no main checkout. Before anything is resolved, `<name>`, `worktrees`,
  `<main>/.git` and `<main>` must each be a real folder as the gitfile names them: a symlink (or,
  on Windows, a junction or another reparse point) there is refused. After the proof, init reads
  the main checkout's value files and then checks that the main checkout and its `.git` are still
  the folders it proved (same device and inode, or file id on Windows); if not, everything read
  from it is dropped. Neither walk ever enters a symlinked folder. `detected.main_checkout` in
  `--json` says which: `not_a_worktree` (this is a main checkout or a plain clone; its files are
  reported once), `found` with its `root`, or `refused` with the `reason`
  (`not_a_worktree_gitdir`, `back_pointer_mismatch`, `commondir_elsewhere`,
  `not_a_main_git_dir`, `bare`, `symlink`, `changed`). A residual remains: another process of
  your own user can swap a folder and swap it back between two of these checks; it could read
  those files anyway, and init only ever shows names and paths.
- **Templates** (`kind: template`): a file whose name ends with `.example`, `.sample`,
  `.template` or `.dist` and whose remaining stem is `.env` or `env`, starts with `.env.`, or ends
  with `.env`, `-env` or `_env` — `.env.example`, `.env.local.example`, `local-env.example`,
  `app.env.sample`. A template is a source of names and purposes, never of values, and never
  gets an import step. The comment line directly above a run of `NAME=` lines (no blank line
  between) is the proposed purpose of each of them (`#` and spaces trimmed, at most 120
  characters); a header comment separated by a blank line belongs to no name, and a commented-out
  assignment (`# NAME=…`) is never a purpose. Nor is a comment that holds a credential-shaped
  token — a run of 20 or more characters from `[A-Za-z0-9+/=_-]`, or a word that starts with
  `sk-`, `ghp_`, `gho_`, `xox`, `AKIA` or `glpat-`: that name's purpose is the TODO instead.
  Purposes come only from templates, never from a value file.
- **Depth:** an entry's depth is the number of path components below the root: `x` is 1, `a/x`
  is 2, `a/b/x` is 3 (for example `scripts/agent/local-env.example`). Templates at depth 1–3 are
  read; depth 4 and deeper are not. The walk skips `node_modules`, `build`, `.gradle`, `Pods`,
  `target` and the other build folders, every dot-folder but `.github`, and never follows a
  symlinked file or folder. At most 20 templates are read, the first ones in the walk's order;
  the report says `more_templates` when there are more.
- A file is read up to 1 MiB; a longer one is `unparseable`, and only the whole lines before the
  cut count.

## A fresh clone: the share step

A project is its git common dir, so **a fresh clone is a new project**: it is unapproved and has
none of the other clone's values. When another project on this machine is a clone of the same
repository and holds values for declared names this one misses, init lists the person's
`init.secrets.share.<NAME>` step: in that clone's main checkout, `hostler secret share --to <this
checkout> <NAME>`. The target must be approved first (`init.approve`).

- **The same repository** means the same `origin`: init reads `[remote "origin"] url` from each
  project's git config (no `include` and no `insteadOf` is followed, and a symlinked, FIFO or
  directory `config` is not read) and compares only scheme, host and path. Any user and password
  in the URL are dropped at once and never shown or logged; the host is compared without case, a
  trailing `/` and `.git` do not count. `git@host:a/b.git`, `ssh://git@host/a/b` and
  `ssh://host/a/b/` are one repository; `https://host/a/b` is another.
- **Which clones:** at most 32 other projects' configs are read and at most 8 matching clones are
  inspected, newest workspace first. Each is asked once with `secret.list` (names and set state,
  never a value). `share_candidates` in the report lists each inspected clone with its outcome:
  `listed` (the names it holds itself), `locked`, `not_approved` or `failed` (with the code).
- **The first listed clone** in that order that holds a name gives its step. A name that is
  shared into a clone cannot be shared on, so only names a clone holds itself count.
- **Could not inspect is not "nothing to share":** when a missing name has no listed source and a
  clone was `locked` or `failed`, init lists `init.secrets.share.unknown` (unlock the database
  with `hostler unlock` and run `hostler init` again). When the other clones could not be looked
  up at all (the call failed or timed out, the connection was lost, the answer did not read),
  `share_inspection` is `failed` with its code and the same step says so; `done` means the
  lookup answered and every other project was looked at, `not_run` that it was not needed. An
  unapproved clone gives no step.
- **Not every clone looked at is not "nothing to share" either:** when a cap is hit with projects
  left over (32 configs read, or 8 clones inspected), or a project's git config cannot be read or
  its `origin` does not parse, `share_inspection` is `incomplete` (`config_limit`,
  `candidate_limit`, `unreadable_configs`), and init lists `init.secrets.share.unknown` for every
  missing name, beside any share step a listed clone gives.
- The step is the person's: init never shares anything, and the value appears only after the
  person runs the command.

## The device-handling prompt

`init.device_rules` is an agent step: propose device-handling instructions for this project from
its own context — which apps may be installed or uninstalled on which devices, what must never be
done to a device, when to ask the developer — show them to the developer, and only after they
agree write them into the project's agent docs under a heading. Then set
`[agents] device_rules = "<file>#<heading>"` in `hostler.toml` and run `hostler init --write`
again. Until it is set, the block's last line points at `hostler init` and `hostler doctor` warns.

## The steps

Every step has a stable id, its text, and, when a command exists, the exact command with its
`argv`. A step that needs a person is printed for the person and never run.

- **Agent steps:**
  - `init.service`: the service column's action, as a command — install this hostler, install
    when the running service's work has finished, or run init again with the newer binary.
  - `init.config.apps`: detected app ids that an existing `hostler.toml` does not declare.
  - `init.secrets.<NAME>`: `hostler secret request <NAME> --reason "<purpose>"` for each declared
    secret that has no value.
  - `init.device_rules`, and `init.commit` (review and commit the two files). `init.commit` is
    listed only while there is something to commit: init writes or would write `hostler.toml`
    or a docs file, or git has one of them untracked, ignored or changed. A clone whose
    committed files init leaves as they are gets no `init.commit`. The check uses git's plumbing
    only, so no hook, filter, diff driver or fsmonitor of the checkout runs. When git cannot
    answer, or takes over 5 seconds, it is listed.
- **Person steps:**
  - `init.approve` (`hostler project approve`) and `init.unlock` (`hostler unlock`);
  - `init.secrets.import.<env file>` (`hostler secret import <file>`, names only afterwards) and
    `init.secrets.import.main-checkout.<env file>` (`hostler secret import <path> --delete`);
  - `init.secrets.share.<NAME>` and `init.secrets.share.unknown` (the share step above);
  - `init.accounts.<NAME>` (`hostler account set`, one `--field` at a time);
  - `init.ranges.ports` (`hostler ranges pool set ports <A-B>`): a project that declares
    `[ranges]` on a machine with no `ports` pool; pools are a person's and there is no default
    ports pool;
  - `init.devices` (a person registers this project's physical phones);
  - `init.sandbox` (both agent clients' sandbox settings, printed, and written by neither).

The project-dependent steps — `init.approve`, and the missing secret, account and device steps —
appear only when the service could read the project: an unapproved project shows `init.approve`
first. `init.unlock` is not one of them: it appears whenever the final service probe finds the
service stopped, or the secrets database locked or missing, even when the project could not be
read.

## The service column

One row, decided from the OS registration and the running service:

| State | What it means |
|---|---|
| `running` | The service answers with this hostler's contract. |
| `would install`, `installed and started` | There is no registration, or it is outdated: the preview, then `--write` through the OS manager. |
| `would start`, `started` | The registration is current and the service was down. |
| `would replace the older running service`, `replaced the older running service` | A current registration and an older, idle service with a locked database: the preview, then `--write` stops it atomically and starts this hostler. |
| `… was kept` | Nothing was stopped: live work (a heavy task, a claim run, a takeover), an unlocked or silent database, a service that is not older, or a version that cannot be compared. The message says which. |
| `not installed: …` | The install was refused: live work, an unlocked database, a newer service, or a custom `HOSTLER_HOME`. |
| `unreachable (sandbox_denied)` | Nothing was attempted; `hostler guide sandbox` has the settings. |

An automatic install never takes a development build (a binary under a checkout's `target/`): the
column says so, and `init.service` gives the command for whoever means it. A `HOSTLER_HOME` other
than the real home is never registered, because the OS registration belongs to the real home; the
service of a custom home is started by its clients instead.
