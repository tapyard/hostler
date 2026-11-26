#!/usr/bin/env bash
# Exercises scripts/secret-probe.py (P6 Task 3b) in a throwaway folder, with generated markers
# (`hostler-p6-marker-<16 random hex>`) and never a real value:
# - planted hits and misses for every artifact kind (daemon logs, the configuration cache,
#   build/test-results, build/reports, console files, fake Gradle daemons' environments) and for
#   every covered encoding (raw, JSON, XML/HTML entities, percent), each also across a chunk
#   boundary;
# - the marker in no argv (sampled while the probe is held at its checkpoints), no output, no log
#   and no commit;
# - fail-closed paths: a wipe that fails or is skipped, SIGINT and SIGTERM inside the critical
#   section, an unreadable process (a hook), refused and unset names, diagnostics that collide
#   with a value, and an empty environment for every `ps` child (a recorder stands in for ps);
# - fix round 2: --out refused when it could overwrite an input and created only after the scan,
#   hooks inert without SECRET_PROBE_TEST=1, reserved names refused, malformed or partial `ps`
#   output and unreadable directory entries inconclusive, --gradle-home required, and gzipped
#   build-cache entries searched gunzipped;
# - fix round 2b: a file budget per artifact (--max-files), and the launch environment of every
#   Java process that names the Gradle home (Gradle daemon, Kotlin daemon, any other JVM);
# - fix round 3: a truncated read of one process is 'unreadable', every catchable signal waits
#   for the wipe, and test hooks fail closed on a value in their paths and need a scratch home.
# Runs on macOS and Linux without network and without Gradle. It never reads the owner's
# ~/.gradle, hostler or any .env file: every run names a scratch --gradle-home (it is required),
# and only the main run and the R3 runs search daemons, which the probe filters to that home.
# The fake daemons are processes it starts and stops by pid.
#
# The markers live only in unexported shell variables, in the planted files under the throwaway
# folder, in the environments of the probe and the fake daemons, and in a 0600 needle file that
# `grep -F -f` reads (so they are never a grep argument). Never run this with `set -x`.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
probe=$here/secret-probe.py
repo=$(git -C "$here" rev-parse --show-toplevel)
[[ -f $probe ]] || { echo "cannot find scripts/secret-probe.py next to this script" >&2; exit 1; }
py=${SECRET_PROBE_PYTHON:-$(command -v python3)} || { echo "python3 is required" >&2; exit 1; }
os=$(uname -s)

tmp=$(mktemp -d "${TMPDIR:-/tmp}/secret-probe-test.XXXXXX")
tmp=$(cd "$tmp" && pwd -P)
[[ -n $tmp && -d $tmp && $tmp == */secret-probe-test.* ]] || { echo "bad temp dir" >&2; exit 1; }
chmod 700 "$tmp"
sec=$tmp/secret # the needle file, the test's own log and run outputs; never searched
w=$tmp/w        # everything the probe searches
mkdir -p "$sec" "$w"
log=$sec/test.log
: > "$log"

pids=()
cleanup() {
    local pid
    for pid in "${pids[@]+"${pids[@]}"}"; do
        kill -TERM "$pid" 2>/dev/null || true
    done
    for pid in "${pids[@]+"${pids[@]}"}"; do
        wait "$pid" 2>/dev/null || true
    done
    chmod -R u+rwx "$tmp" 2>/dev/null || true
    rm -rf "$tmp"
}
trap cleanup EXIT

say() { printf '%s\n' "$*" | tee -a "$log"; }
fail() {
    say "FAIL: $*"
    exit 1
}
checks=0
ok() {
    checks=$((checks + 1))
    say "ok $checks - $*"
}

# How many lines of `file` hold a marker (0 when none); the markers come from the needle file.
hits() { grep -cF -f "$sec/needle" -- "$1" 2>/dev/null || true; }
hits_in() { grep -cF -f "$sec/needle" 2>/dev/null || true; }
# The environment a process was started with, as the kernel shows it to the same user.
env_of() {
    if [[ $os == Linux ]]; then
        tr '\0' '\n' < "/proc/$1/environ" 2>/dev/null || true
    else
        ps -E -ww -o command= -p "$1" 2>/dev/null || true
    fi
}
# Fails unless none of the given files holds a marker.
no_marker() {
    local f
    for f in "$@"; do
        [[ $(hits "$f") == 0 ]] || fail "$(basename "$f") holds a marker"
    done
}

# --- The markers ---------------------------------------------------------------------------------

new_marker() {
    local hex
    hex=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
    [[ $hex =~ ^[0-9a-f]{16}$ ]] || fail "cannot generate a marker"
    printf 'hostler-p6-marker-%s' "$hex"
}
m=$(new_marker)
m2=$(new_marker) # a second value: in a file's name while the first is in its body
(umask 077 && printf '%s\n%s\n' "$m" "$m2" > "$sec/needle")
amp=$m'&<"x'"'"'>'                 # XML/HTML specials: found through named entities
long=$m-longer                     # a value that holds another value
uni=$m$'\xc3\xa9\xf0\x9f\x98\x80' # é and an emoji: \u escapes, surrogate pairs, entities, %XX
jsv=$m'"\/'$'\t''z'                # JSON's short escapes
say "secret-probe-test: temp $tmp ($os)"

# enc <form>: the first marker encoded char by char (json-lower|json-upper|html-dec|html-hex|
# pct-lower|pct-upper); printf is a builtin, so the marker reaches no argv.
enc() {
    local form=$1 i c out=
    for ((i = 0; i < ${#m}; i++)); do
        printf -v c '%d' "'${m:i:1}"
        case $form in
            json-lower) printf -v c '\\u%04x' "$c" ;;
            json-upper) printf -v c '\\u%04X' "$c" ;;
            html-dec) printf -v c '&#%d;' "$c" ;;
            html-hex) if ((i % 2)); then printf -v c '&#X%X;' "$c"; else printf -v c '&#x%x;' "$c"; fi ;;
            pct-lower) printf -v c '%%%02x' "$c" ;;
            pct-upper) printf -v c '%%%02X' "$c" ;;
        esac
        out+=$c
    done
    printf '%s' "$out"
}
# straddle <file>: a 2 MiB sparse file with stdin's bytes across the 1 MiB chunk boundary.
straddle() {
    local data len
    data=$(cat)
    len=${#data}
    dd if=/dev/zero of="$1" bs=1048576 count=0 seek=2 2>/dev/null
    printf '%s' "$data" | dd of="$1" bs=1 seek=$((1048576 - len / 2)) conv=notrunc 2>/dev/null
}

# --- The planted artifacts ---------------------------------------------------------------------

out_hit=$w/outside/hit.txt # the target of every symlink: a hit if it were ever followed
mkdir -p "$w/outside/dir"
printf 'outside %s\n' "$m" > "$out_hit"
printf 'outside %s\n' "$m" > "$w/outside/dir/hit.xml"

# A Gradle user home.
gh=$w/gh
mkdir -p "$gh/daemon/8.14" "$gh/caches"
printf 'daemon started\nprinted %s\nbuild done\n' "$m" > "$gh/daemon/8.14/daemon-1001.out.log"
printf 'daemon started\nbuild done\n' > "$gh/daemon/8.14/daemon-1002.out.log"
ln -s "$out_hit" "$gh/daemon/8.14/daemon-1003.out.log"
printf 'registry %s\n' "$m" > "$gh/daemon/8.14/registry.bin" # not a daemon log: never searched
ln -s "$w/outside/dir" "$gh/daemon/9.0"
printf 'cache %s\n' "$m" > "$gh/caches/entry.txt" # not an artifact of the probe
# The build cache (P6-L5): gzip entries are searched gunzipped.
bc=$gh/caches/build-cache-1
mkdir -p "$bc" "$sec/tarsrc"
printf 'printed %s\n' "$m" > "$sec/tarsrc/output.txt"
tar -czf "$bc/0a1b2c3d4e5f60718293a4b5c6d7e8f9" -C "$sec/tarsrc" .      # tar.gz with the marker
printf 'clean output\n' | gzip -c > "$bc/1b2c3d4e5f60718293a4b5c6d7e8f90a" # gzip, clean
printf 'gc.retention=7\n' > "$bc/gc.properties"                         # plain, clean
dd if=/dev/zero of="$sec/straddle-src" bs=1048576 count=2 2>/dev/null
printf '%s' "$m" | dd of="$sec/straddle-src" bs=1 seek=1048571 conv=notrunc 2>/dev/null
gzip -c < "$sec/straddle-src" > "$bc/2c3d4e5f60718293a4b5c6d7e8f90a1b" # across a chunk, gunzipped
{
    dd if=/dev/zero bs=1048576 count=270 2>/dev/null
    printf '%s' "$m"
    dd if=/dev/zero bs=1048576 count=30 2>/dev/null
} | gzip -1 -c > "$bc/3d4e5f60718293a4b5c6d7e8f90a1b2c" # 300 MiB gunzipped: past the cap
printf '\x1f\x8bnot really gzip' > "$bc/4e5f60718293a4b5c6d7e8f90a1b2c3d" # corrupt: error
printf 'raw %s\n' "$m" > "$bc/5f60718293a4b5c6d7e8f90a1b2c3d4e"          # not gzip: raw
[[ $(hits "$bc/0a1b2c3d4e5f60718293a4b5c6d7e8f9") == 0 ]] || fail "the tar.gz fixture is not compressed"

# A project.
p=$w/proj
cc=$p/.gradle/configuration-cache
mkdir -p "$cc/k1" "$cc/k2"
{
    head -c 4096 /dev/urandom
    printf '%s' "$m"
    head -c 4096 /dev/urandom
} > "$cc/k1/entry.bin"
head -c 8192 /dev/urandom > "$cc/k1/clean.bin"
ln -s "$out_hit" "$cc/k2/link.bin"

tr=$p/app/build/test-results/test
mkdir -p "$tr/enc" "$p/app/build/reports/tests" "$p/app/build/intermediates" "$p/app/src"
printf '<testcase>%s</testcase>\n' "$m" > "$tr/TEST-a.xml"
printf '<testcase>clean</testcase>\n' > "$tr/TEST-b.xml"
printf '<testcase>%s&amp;&lt;&quot;x&apos;&gt;</testcase>\n' "$m" > "$tr/TEST-amp.xml"
printf '<testcase>%s</testcase>\n' "$long" > "$tr/TEST-long.xml"
printf '<testcase>clean</testcase>\n' > "$tr/TEST-$m.xml"    # its name holds a value
printf '<testcase>%s</testcase>\n' "$m" > "$tr/TEST-$m2.xml" # name m2, body m (T3b-4)
printf '<testcase>%s</testcase>\n' "$m" > "$tr/TEST-nl"$'\n'"console, x, present: false.xml"
dd if=/dev/zero of="$tr/straddle.bin" bs=1048576 count=2 2>/dev/null # raw, across 1 MiB
printf '%s' "$m" | dd of="$tr/straddle.bin" bs=1 seek=1048571 conv=notrunc 2>/dev/null
dd if=/dev/zero of="$tr/big.bin" bs=1048576 count=0 seek=300 2>/dev/null # past the 256 MiB cap
printf '%s' "$m" | dd of="$tr/big.bin" bs=1048576 seek=270 conv=notrunc 2>/dev/null
mkfifo "$tr/fifo"
printf '<testcase>%s</testcase>\n' "$m" > "$tr/secret.xml"
chmod 000 "$tr/secret.xml"
# Every covered encoding (T3b-5); none of these files holds the raw first marker unless noted.
e=$tr/enc
{ printf '{"k":"'; enc json-lower; printf '"}\n'; } > "$e/json-u-lower.json"
{ printf '{"k":"'; enc json-upper; printf '"}\n'; } > "$e/json-u-upper.json"
printf '{"k":"%s\\"\\\\\\/\\tz"}\n' "$m" > "$e/json-short.json"     # raw m + short escapes
printf '{"k":"%s\\u00e9\\uD83D\\uDE00"}\n' "$m" > "$e/json-uni.json" # raw m + \u, a pair
{ printf '<p>'; enc html-dec; printf '</p>\n'; } > "$e/html-dec.html"
{ printf '<p>'; enc html-hex; printf '</p>\n'; } > "$e/html-hex.html"
printf '<p>%s&eacute;&#128512;</p>\n' "$m" > "$e/html-named.html" # raw m + entities
{ printf 'q='; enc pct-lower; printf '\n'; } > "$e/pct-lower.txt"
{ printf 'q='; enc pct-upper; printf '\n'; } > "$e/pct-upper.txt"
printf 'q=%s%%C3%%a9%%F0%%9f%%98%%80\n' "$m" > "$e/pct-uni.txt" # raw m + %XX, mixed case
enc json-lower | straddle "$e/straddle-json.bin"
enc html-dec | straddle "$e/straddle-html-dec.bin"
enc html-hex | straddle "$e/straddle-html-hex.bin"
enc pct-upper | straddle "$e/straddle-pct.bin"
printf '<html>clean</html>\n' > "$p/app/build/reports/tests/index.html"
printf 'intermediate %s\n' "$m" > "$p/app/build/intermediates/x.txt" # not an artifact
printf 'val k = "%s"\n' "$m" > "$p/app/src/main.kt"                   # not an artifact
mkdir -p "$p/lib/build/reports"
ln -s "$w/outside/dir" "$p/lib/build/test-results"
printf '<html>%s</html>\n' "$m" > "$p/lib/build/reports/r.html"
mkdir -p "$p/sub/deep/build/test-results/t"
printf '<testcase>clean</testcase>\n' > "$p/sub/deep/build/test-results/t/c.xml"
mkdir -p "$p/.git"
printf '%s\n' "$m" > "$p/.git/x" # .git is never walked

# Console files.
printf 'BUILD SUCCESSFUL %s\n' "$m" > "$w/console-hit.log"
printf 'BUILD SUCCESSFUL ***\n' > "$w/console-clean.log"
ln -s "$out_hit" "$w/console-link.log"

# A clean world for the exit-code runs.
ghc=$w/gh-clean
pc=$w/proj-clean
mkdir -p "$ghc/daemon/8.14" "$pc/app/build/test-results/test" "$pc/app/build/reports"
printf 'daemon started\n' > "$ghc/daemon/8.14/daemon-1.out.log"
printf '<testcase>clean</testcase>\n' > "$pc/app/build/test-results/test/TEST-c.xml"
printf '<html>clean</html>\n' > "$pc/app/build/reports/index.html"
mkdir -p "$ghc/caches/build-cache-1" "$pc/statfail-dir"
printf 'clean output\n' | gzip -c > "$ghc/caches/build-cache-1/6071829a3b4c5d6e7f8091a2b3c4d5e6" # a miss
printf '<testcase>clean</testcase>\n' > "$pc/app/build/test-results/test/statfail.xml"

# --- Fake Gradle daemons and other Java processes -----------------------------------------------
# A Python sleeper whose command line looks like the JVM's: a class path under the Gradle home
# and a main class (a real daemon is a Java process, whose environment macOS shows). A Gradle
# daemon's argv is padded past a pipe's buffer, so the probe's `ps` children block on their
# output while the probe is held at a checkpoint and their argv can be sampled.
pad=$(head -c 262144 /dev/zero | tr '\0' x)
daemon_class=org.gradle.launcher.daemon.bootstrap.GradleDaemon
# fake_daemon <gradle home> <0|1: the marker in its environment> [kind]; sets `fake_pid`. kind:
# (none) a Gradle daemon; `platform` a Gradle daemon run by /bin/sleep (macOS shows no
# environment of an Apple platform binary); `kotlin` a Kotlin compile daemon; `worker` a Gradle
# worker (another JVM); `plain` not a Java process, though its command line names the home.
fake_daemon() {
    local home=$1 secret=$2 kind=${3:-}
    (
        if [[ $secret == 1 ]]; then
            export P_DAEMON_KEY="$m"
        fi
        sleeper=(-I -c 'import time; time.sleep(600)')
        case $kind in
            platform)
                exec -a "java -cp $home/wrapper/dists/gradle-8.14/lib/gradle-launcher-8.14.jar $daemon_class" sleep 600 ;;
            kotlin)
                exec "$py" "${sleeper[@]}" -Xmx3g -cp \
                    "$home/caches/modules-2/files-2.1/org.jetbrains.kotlin/kotlin-compiler-embeddable/2.1.0/kotlin-compiler-embeddable-2.1.0.jar" \
                    org.jetbrains.kotlin.daemon.KotlinCompileDaemon --daemon-runFilesPath "$sec/kotlin-run" ;;
            worker)
                exec "$py" "${sleeper[@]}" -cp "$home/caches/8.14/workerMain/gradle-worker.jar" \
                    worker.org.gradle.process.internal.worker.GradleWorkerMain "Gradle Worker Daemon 1" ;;
            plain)
                exec "$py" "${sleeper[@]}" "$home/daemon/8.14/daemon-1001.out.log" ;;
        esac
        exec "$py" "${sleeper[@]}" -cp \
            "$home/wrapper/dists/gradle-8.14/lib/gradle-launcher-8.14.jar" "$daemon_class" 8.14 "$pad"
    ) &
    fake_pid=$!
    pids+=("$fake_pid")
}
fake_daemon "$gh" 1
d_hit=$fake_pid
fake_daemon "$gh" 0
d_clean=$fake_pid
fake_daemon "$gh" 1
d_gone=$fake_pid
fake_daemon "$w/gh-other" 1
d_other=$fake_pid
fake_daemon "$gh" 1
d_deny=$fake_pid
fake_daemon "$gh" 1 platform
d_plat=$fake_pid
fake_daemon "$ghc" 0
d_cl=$fake_pid
fake_daemon "$gh" 1 kotlin
d_kt=$fake_pid
fake_daemon "$gh" 0 worker
d_wk=$fake_pid
fake_daemon "$gh" 1 plain
d_plain=$fake_pid
ght=$w/gh-trunc # S1: a padded daemon whose environment (the marker) comes after a small cap
mkdir -p "$ght"
fake_daemon "$ght" 1
d_tr=$fake_pid
for pid in "$d_hit" "$d_clean" "$d_gone" "$d_other" "$d_deny" "$d_plat" "$d_cl" "$d_kt" "$d_wk" "$d_plain" "$d_tr"; do
    for _ in $(seq 1 100); do
        cmd=$(ps -ww -o command= -p "$pid" 2>/dev/null || true)
        [[ $cmd == *"time.sleep(600)"* || $cmd == *"$daemon_class"* ]] && break
        sleep 0.05
    done
    [[ $cmd == *"time.sleep(600)"* || $cmd == *"$daemon_class"* ]] || fail "fake process $pid did not start"
done
[[ $(env_of "$d_hit" | hits_in) -ge 1 ]] || fail "this system does not show a process's environment"
ok "fake daemons started; the environment check can see a planted marker (control)"

# The ps recorder (T3b-7): the probe runs it instead of /bin/ps (SECRET_PROBE_TEST_PS). It
# appends `<number of inherited variables> <how many hold a marker> <their names>` (names only)
# and execs /bin/ps. bash itself exports PWD and SHLVL; those are not counted.
recorder=$sec/ps-recorder
children_log=$sec/children.log
: > "$children_log"
cat > "$recorder" <<EOF
#!/bin/bash
needles=()
while IFS= read -r line; do needles+=("\$line"); done < '$sec/needle'
n=0 hit=0 names=
while IFS= read -r v; do
    case \$v in PWD | SHLVL | _ | OLDPWD) continue ;; esac
    n=\$((n + 1))
    names="\$names \$v"
    for x in "\${needles[@]}"; do
        [[ \${!v} == *"\$x"* ]] && hit=\$((hit + 1))
    done
done < <(compgen -e)
printf '%s %s%s\n' "\$n" "\$hit" "\$names" >> '$children_log'
exec /bin/ps "\$@"
EOF
chmod 700 "$recorder"
# The ps mangler (R3): the probe runs it instead of /bin/ps. Its mode file says how to break ps:
# `malformed` adds a line that names no process to the process list; `drop-env` answers
# `ps -E ...` with nothing (exit 0), as a partial result would.
mangler=$sec/ps-mangler
cat > "$mangler" <<MANGLER
#!/bin/bash
mode=\$(< '$sec/mangle-mode')
if [[ \$mode == drop-env && \$1 == -E ]]; then exit 0; fi
if [[ \$mode == malformed && \$1 == -A ]]; then /bin/ps "\$@"; s=\$?; printf 'garbage line\\n'; exit \$s; fi
exec /bin/ps "\$@"
MANGLER
chmod 700 "$mangler"

# --- Running the probe held at its checkpoints ------------------------------------------------
# held_run <tag> <launcher> [<on-checkpoint>]: `<launcher> <pause file>` exports the run's
# variables and execs the probe (in a subshell, so nothing of it reaches this shell's
# environment). At each checkpoint every process's argv is sampled (no marker may be in any);
# at `start` the probe's own environment is checked; at `child` the child is counted when it is
# still alive. Sets: rc, kinds (the checkpoints in order), samples, children, run_pid.
held_run() {
    local tag=$1 launcher=$2 hook=${3:-} pause seq kind info last=0 deadline
    pause=$sec/pause-$tag
    printf '0\n' > "$pause"
    rm -f "$pause.at"
    { ("$launcher" "$pause") > "$sec/$tag.out" 2> "$sec/$tag.err" & } 2>/dev/null
    run_pid=$!
    pids+=("$run_pid")
    kinds= samples=0 children=0
    deadline=$((SECONDS + 300))
    while kill -0 "$run_pid" 2>/dev/null; do
        ((SECONDS < deadline)) || fail "$tag: the probe did not finish in 300 s"
        seq=0 kind= info=
        if [[ -f $pause.at ]]; then
            read -r seq kind info < "$pause.at" || true
        fi
        if [[ $seq =~ ^[0-9]+$ ]] && ((seq > last)); then
            ps -A -ww -o ppid= -o pid= -o command= > "$sec/sample" 2>/dev/null || true
            [[ $(hits "$sec/sample") == 0 ]] || fail "$tag: an argv holds a marker at checkpoint $kind"
            awk -v pid="$run_pid" '$2 == pid { f = 1 } END { exit !f }' "$sec/sample" ||
                fail "$tag: the probe is not in the sample at checkpoint $kind"
            samples=$((samples + 1))
            kinds="$kinds $kind"
            case $kind in
                start)
                    [[ $(env_of "$run_pid" | hits_in) == 0 ]] ||
                        fail "$tag: the probe's environment still shows a marker after the wipe"
                    ;;
                child)
                    if awk -v pp="$run_pid" -v c="$info" '$1 == pp && $2 == c { f = 1 } END { exit !f }' "$sec/sample"; then
                        children=$((children + 1))
                    fi
                    ;;
            esac
            if [[ -n $hook ]]; then
                "$hook" "$kind" "$info"
            fi
            last=$seq
            printf '%s\n' "$seq" > "$pause.tmp"
            mv "$pause.tmp" "$pause"
        fi
        sleep 0.02
    done
    rc=0
    wait "$run_pid" 2>/dev/null || rc=$?
    kinds=${kinds# }
    no_marker "$sec/$tag.out" "$sec/$tag.err"
}

# --- The main run ------------------------------------------------------------------------------

out=$w/rows.txt
launch_main() {
    export P_TEST="$m" P_AMP="$amp" P_LONG="$long" P_TWO="$m2" P_UNI="$uni" P_JSV="$jsv"
    export P_EMPTY= P_SHORT=abc1234 SECRET_PROBE_TEST=1 SECRET_PROBE_TEST_PAUSE="$1"
    export SECRET_PROBE_TEST_DENY="env:$d_deny"
    if [[ $os == Darwin ]]; then
        export SECRET_PROBE_TEST_PS="$recorder"
    fi
    exec "$py" -I "$probe" --names P_TEST,P_AMP,P_LONG,P_TWO,P_UNI,P_JSV \
        --names P_EMPTY,P_UNSET,P_SHORT --gradle-home "$gh" --project "$p" \
        --console "$w/console-hit.log" "$w/console-clean.log" "$w/console-missing.log" \
        "$w/console-link.log" --out "$out"
}
on_main() {
    [[ ! -e $out ]] || fail "--out exists at checkpoint $1, before the scan ended (R1)"
    if [[ $1 == listed ]]; then
        kill -TERM "$d_gone"
        wait "$d_gone" 2>/dev/null || true
    fi
}
held_run main launch_main on_main
[[ $rc == 1 ]] || fail "the main run exited $rc, not 1 (found)"
ok "the main run exits 1 (found), held at $samples checkpoints"
[[ $kinds == "critical start"* && $kinds == *listed* && $kinds == *scanned ]] || fail "unexpected checkpoints: $kinds"
ok "--out was created only after the scan (absent at every checkpoint up to 'scanned') (R1)"
ok "the probe's own environment does not show a marker after the wipe (start checkpoint)"
ok "no process's argv held a marker at any of $samples samples (the probe's own included)"
if [[ $os == Darwin ]]; then
    ((children >= 3)) || fail "only $children ps children were sampled alive (want 3 or more)"
    ok "$children of the probe's ps children were sampled alive; none had a marker in argv"
    n=$(wc -l < "$children_log" | tr -d ' ')
    ((n >= 3)) || fail "the ps recorder ran $n times"
    if grep -qv '^0 0$' "$children_log"; then
        fail "a ps child inherited variables:$(grep -v '^0 0$' "$children_log" | head -1 | cut -d' ' -f3-)"
    fi
    ok "all $n ps children started with an empty environment (the recorder counted 0 variables)"
fi
no_marker "$out"
ok "stdout, stderr and the --out file hold no marker"
[[ ! -s $sec/main.err ]] || fail "stderr is not empty"
cmp -s "$sec/main.out" "$out" || fail "stdout and the --out file differ"
ok "stderr is empty; stdout is the --out file"
mode=$(stat -c %a "$out" 2>/dev/null || stat -f %Lp "$out")
[[ $mode == 600 ]] || fail "the --out file has mode $mode, not 600"
ok "the --out file is 0600"

withheld='<path withheld: it holds the value>'
if [[ $os == Linux ]]; then plat_row="present: true [P_TEST]"; else plat_row=unreadable; fi
all='P_TEST,P_AMP,P_LONG,P_TWO,P_UNI,P_JSV'
expected=$(
    cat <<EOF
P_EMPTY, -, unset
P_UNSET, -, unset
P_SHORT, -, refused: shorter than 8 bytes
argv, processes of this user, present: false (N processes)
gradle-daemon, $d_hit, present: true [P_TEST]
gradle-daemon, $d_clean, present: false
gradle-daemon, $d_gone, gone
gradle-daemon, $d_deny, unreadable
gradle-daemon, $d_plat, $plat_row
kotlin-daemon, $d_kt, present: true [P_TEST]
java-process, $d_wk, present: false
daemon-log, $gh/daemon/8.14/daemon-1001.out.log, present: true [P_TEST]
daemon-log, $gh/daemon/8.14/daemon-1002.out.log, present: false
daemon-log, $gh/daemon/8.14/daemon-1003.out.log, skipped: symlink
daemon-log, $gh/daemon/9.0, skipped: symlink
build-cache, $bc, present: true [P_TEST] (7 files)
build-cache, $bc/0a1b2c3d4e5f60718293a4b5c6d7e8f9, present: true [P_TEST]
build-cache, $bc/2c3d4e5f60718293a4b5c6d7e8f90a1b, present: true [P_TEST]
build-cache, $bc/3d4e5f60718293a4b5c6d7e8f90a1b2c, present: false, searched the first 256 MiB
build-cache, $bc/4e5f60718293a4b5c6d7e8f90a1b2c3d, error
build-cache, $bc/5f60718293a4b5c6d7e8f90a1b2c3d4e, present: true [P_TEST]
config-cache, $cc, present: true [P_TEST] (2 files)
config-cache, $cc/k1/entry.bin, present: true [P_TEST]
config-cache, $cc/k2/link.bin, skipped: symlink
test-results, $p/app/build/test-results, present: true [$all] (24 files)
test-results, $tr/TEST-a.xml, present: true [P_TEST]
test-results, $tr/TEST-amp.xml, present: true [P_TEST,P_AMP]
test-results, $tr/TEST-long.xml, present: true [P_TEST,P_LONG]
test-results, $withheld, present: true [P_TEST]
test-results, $withheld, present: true [P_TEST,P_TWO]
test-results, $tr/TEST-nl\x0aconsole, x, present: false.xml, present: true [P_TEST]
test-results, $tr/big.bin, present: false, searched the first 256 MiB
test-results, $tr/fifo, skipped: not a regular file
test-results, $tr/secret.xml, unreadable
test-results, $tr/straddle.bin, present: true [P_TEST]
test-results, $e/json-u-lower.json, present: true [P_TEST]
test-results, $e/json-u-upper.json, present: true [P_TEST]
test-results, $e/json-short.json, present: true [P_TEST,P_JSV]
test-results, $e/json-uni.json, present: true [P_TEST,P_UNI]
test-results, $e/html-dec.html, present: true [P_TEST]
test-results, $e/html-hex.html, present: true [P_TEST]
test-results, $e/html-named.html, present: true [P_TEST,P_UNI]
test-results, $e/pct-lower.txt, present: true [P_TEST]
test-results, $e/pct-upper.txt, present: true [P_TEST]
test-results, $e/pct-uni.txt, present: true [P_TEST,P_UNI]
test-results, $e/straddle-json.bin, present: true [P_TEST]
test-results, $e/straddle-html-dec.bin, present: true [P_TEST]
test-results, $e/straddle-html-hex.bin, present: true [P_TEST]
test-results, $e/straddle-pct.bin, present: true [P_TEST]
test-results, $p/lib/build/test-results, skipped: symlink
test-results, $p/sub/deep/build/test-results, present: false (1 file)
reports, $p/app/build/reports, present: false (1 file)
reports, $p/lib/build/reports, present: true [P_TEST] (1 file)
reports, $p/lib/build/reports/r.html, present: true [P_TEST]
console, $w/console-hit.log, present: true [P_TEST]
console, $w/console-clean.log, present: false
console, $w/console-missing.log, missing
console, $w/console-link.log, skipped: symlink
EOF
)
if [[ $(id -u) == 0 ]]; then # root reads a 000 file
    expected=${expected/"$tr/secret.xml, unreadable"/"$tr/secret.xml, present: true [P_TEST]"}
fi
sed -E 's/^(argv, processes of this user, present: false) \([0-9]+ processes\)$/\1 (N processes)/' "$out" > "$sec/got"
if ! diff <(LC_ALL=C sort <<<"$expected") <(LC_ALL=C sort "$sec/got") > "$sec/diff"; then
    tee -a "$log" < "$sec/diff"
    fail "the rows differ from the planted artifacts (< expected, > got)"
fi
ok "the rows are exactly the planted hits and misses, every encoding and its chunk-boundary case included"
ok "gzipped build-cache entries are searched gunzipped: a tar.gz hit, a hit across a chunk, a capped entry, a corrupt one (error), a raw one"
ok "a value in a file's name and another in its body are both reported on the file's row (T3b-4)"
grep -q "^[a-z-]*, $d_other," "$out" && fail "a daemon of another Gradle home was searched"
ok "a daemon of another Gradle home is not searched (--gradle-home filters by command line)"
grep -q "^[a-z-]*, $d_plain," "$out" && fail "a process that is not a Java process was searched as one"
ok "every Java process naming the Gradle home is searched by kind (gradle-daemon, kotlin-daemon, java-process); a non-Java process is not"
ok "an unreadable daemon environment (the hook; on macOS also a platform binary) is 'unreadable'"

# --- Exit codes: clean, inconclusive -------------------------------------------------------------

# run_probe <tag> <args...>: "$py" <args> with `env_vars` (NAME=value items, exported in a
# subshell); stdout/stderr in $sec/<tag>.out/.err; sets rc; both are checked for markers.
env_vars=()
run_probe() {
    local tag=$1 kv
    shift
    rc=0
    (
        for kv in "${env_vars[@]+"${env_vars[@]}"}"; do
            export "${kv?}"
        done
        exec "$py" "$@"
    ) > "$sec/$tag.out" 2> "$sec/$tag.err" || rc=$?
    no_marker "$sec/$tag.out" "$sec/$tag.err"
}
clean_args=(-I "$probe" --no-daemons --gradle-home "$ghc" --project "$pc" --console "$w/console-clean.log")

env_vars=("P_TEST=$m")
run_probe clean "${clean_args[@]}" --names P_TEST --out "$w/clean.txt"
[[ $rc == 0 ]] || fail "a clean run exited $rc, not 0:$(grep -v 'present: false' "$w/clean.txt" | head -3 | tr '\n' ';')"
grep -q 'present: true' "$w/clean.txt" && fail "a clean run found something"
ok "a clean run exits 0"

env_vars=("P_TEST=$m" "P_SHORT=abc1234")
run_probe short "${clean_args[@]}" --names P_TEST,P_SHORT --out "$w/short.txt"
[[ $rc == 2 ]] || fail "a run with a refused name exited $rc, not 2"
grep -qxF "P_SHORT, -, refused: shorter than 8 bytes" "$w/short.txt" || fail "no refused row"
ok "a refused short value makes an otherwise clean run inconclusive (exit 2) (T3b-3)"

env_vars=("P_TEST=$m")
run_probe unset "${clean_args[@]}" --names P_TEST,P_NOT_SET --out "$w/unset.txt"
[[ $rc == 2 ]] || fail "a run with an unset name exited $rc, not 2"
ok "an unset name makes an otherwise clean run inconclusive (exit 2)"

env_vars=("P_TEST=$m" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_DENY=cmd:$d_clean")
run_probe deny "${clean_args[@]}" --names P_TEST --out "$w/deny.txt"
[[ $rc == 2 ]] || fail "a run with an unreadable process exited $rc, not 2"
grep -qxF "argv, $d_clean, unreadable" "$w/deny.txt" || fail "no unreadable argv row"
ok "a process whose command line cannot be read is 'unreadable' and the run inconclusive (T3b-2)"

printf 'x\n' > "$w/console-000.log"
chmod 000 "$w/console-000.log"
if [[ $(id -u) != 0 ]]; then
    env_vars=("P_TEST=$m")
    run_probe unreadable "${clean_args[@]}" "$w/console-000.log" --names P_TEST --out "$w/unr.txt"
    [[ $rc == 2 ]] || fail "a run with an unreadable file exited $rc, not 2"
    grep -qxF "console, $w/console-000.log, unreadable" "$w/unr.txt" || fail "no unreadable row"
    ok "an unreadable file is 'unreadable' and the run inconclusive (exit 2)"
fi

# --- The critical section: wipe failures and signals (T3b-1, T3b-7) -----------------------------

# launch_crit <pause>: the probe with the marker, the clean world and the hooks in `crit_env`.
crit_env=()
launch_crit() {
    local kv
    export P_TEST="$m" SECRET_PROBE_TEST=1 SECRET_PROBE_TEST_PAUSE="$1"
    if [[ $os == Darwin ]]; then
        export SECRET_PROBE_TEST_PS="$recorder"
    fi
    for kv in "${crit_env[@]+"${crit_env[@]}"}"; do
        export "${kv?}"
    done
    exec "$py" "${clean_args[@]}" --names P_TEST --out "$w/crit.txt"
}
# The same through a launcher that gives SIGINT its default action back (a background job of a
# script starts with SIGINT ignored) and execs the probe.
launch_crit_int() {
    export P_TEST="$m" SECRET_PROBE_TEST=1 SECRET_PROBE_TEST_PAUSE="$1"
    if [[ $os == Darwin ]]; then
        export SECRET_PROBE_TEST_PS="$recorder"
    fi
    exec "$py" -I -c 'import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_DFL)
os.execv(sys.argv[1], sys.argv[1:])' "$py" "${clean_args[@]}" --names P_TEST --out "$w/crit.txt"
}
recorded_before=0
crit_checks() { # crit_checks <tag> <expected rc>
    [[ $rc == "$2" ]] || fail "$1: exited $rc, not $2"
    [[ $kinds == critical ]] || fail "$1: went past the critical section ($kinds)"
    [[ ! -e $w/crit.txt && ! -s $sec/$1.out ]] || fail "$1: wrote rows"
    [[ $(wc -l < "$children_log" | tr -d ' ') == "$recorded_before" ]] || fail "$1: started a ps child"
}

for mode in skip raise; do
    rm -f "$w/crit.txt"
    recorded_before=$(wc -l < "$children_log" | tr -d ' ')
    crit_env=("SECRET_PROBE_TEST_WIPE=$mode")
    held_run "wipe-$mode" launch_crit
    crit_checks "wipe-$mode" 71
    [[ $(cat "$sec/wipe-$mode.err") == "secret-probe: the environment could not be shown to be cleared; nothing searched" ]] ||
        fail "wipe-$mode: unexpected diagnostic"
done
ok "a skipped wipe (caught only by the kernel-view check) and a failed wipe exit 71: no ps child, no rows"

sent=
on_signal() {
    if [[ $1 == critical ]]; then
        kill "-$sent" "$run_pid"
        sleep 0.5
        st=$(ps -o stat= -p "$run_pid" 2>/dev/null | tr -d ' ' || true)
        [[ -n $st && $st != Z* ]] || fail "SIG$sent ended the probe inside the critical section"
    fi
}
rm -f "$w/crit.txt"
recorded_before=$(wc -l < "$children_log" | tr -d ' ')
sent=INT
held_run sigint launch_crit_int on_signal
crit_checks sigint 130
[[ $(cat "$sec/sigint.err") == "secret-probe: interrupted" ]] || fail "sigint: unexpected diagnostic"
crit_env=()
sent=TERM
held_run sigterm launch_crit on_signal
crit_checks sigterm 143
ok "SIGINT and SIGTERM inside the critical section wait for the wipe, then end the run (130, 143): no ps child, no rows"
# S2: any other catchable signal waits for the wipe too (SIGUSR1 ends a process by default).
rm -f "$w/crit.txt"
recorded_before=$(wc -l < "$children_log" | tr -d ' ')
sent=USR1
held_run sigusr1 launch_crit on_signal
crit_checks sigusr1 $((128 + $(kill -l USR1)))
ok "SIGUSR1 inside the critical section waits for the wipe and its verification, then ends the run: no ps child, no rows (S2)"

# --- Diagnostics and rows that collide with a value (T3b-6) ------------------------------------

env_vars=("P_TEST=internal error" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_RAISE=1")
run_probe coll-internal -I "$probe" --no-daemons --gradle-home "$ghc" --names P_TEST --out "$w/never.txt"
[[ $rc == 70 && ! -s $sec/coll-internal.err && ! -s $sec/coll-internal.out ]] ||
    fail "an internal error whose text holds the value printed it (rc $rc)"
printf 'untouched\n' > "$w/out-target"
ln -s "$w/out-target" "$w/out-link"
mkdir -p "$w/ro"
chmod 500 "$w/ro"
if [[ $(id -u) != 0 ]]; then # root writes into a 0500 folder
    env_vars=("P_TEST=cannot write the --out file")
    run_probe coll-out -I "$probe" --no-daemons --gradle-home "$ghc" --names P_TEST --out "$w/ro/rows.txt"
    [[ $rc == 73 && ! -s $sec/coll-out.err ]] || fail "an --out error whose text holds the value printed it (rc $rc)"
fi
env_vars=("P_TEST=could not be shown to be cleared" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_WIPE=skip")
run_probe coll-wipe -I "$probe" --no-daemons --gradle-home "$ghc" --names P_TEST --out "$w/never.txt"
[[ $rc == 71 && ! -s $sec/coll-wipe.err ]] || fail "a wipe error whose text holds the value printed it (rc $rc)"
env_vars=("P_TEST=present: false")
run_probe coll-rows "${clean_args[@]}" --names P_TEST --out "$w/coll-rows.txt"
[[ $rc == 2 ]] || fail "a run whose rows hold the value exited $rc, not 2"
grep -qF 'present: false' "$sec/coll-rows.out" "$w/coll-rows.txt" && fail "a row holding the value was written"
grep -qxF -- '-, <row withheld: it holds the value>, inconclusive' "$w/coll-rows.txt" || fail "no withheld row"
ok "a value that occurs in a diagnostic or a row is never written: stderr stays empty, rows are withheld (exit 2)"

# --- Fix round 2: R1 --out, R2 hooks, R3 ps, R4 entries, R5 names, the build cache -------------

# R1: an --out that could overwrite an input is refused before anything is read.
cp "$w/console-hit.log" "$sec/console-hit.copy"
ln "$w/console-hit.log" "$w/console-hardlink.log"
for target in "$w/console-hit.log" "$w/console-hardlink.log" "$w/console-missing.log" \
    "$pc/rows.txt" "$ghc/rows.txt" "$w/out-link"; do
    env_vars=("P_TEST=$m")
    run_probe out-refused "${clean_args[@]}" "$w/console-hit.log" "$w/console-missing.log" \
        --names P_TEST --out "$target"
    [[ $rc == 64 ]] || fail "--out $(basename "$target") was not refused (rc $rc)"
done
cmp -s "$w/console-hit.log" "$sec/console-hit.copy" || fail "a refused --out changed an input"
[[ ! -e $pc/rows.txt && ! -e $ghc/rows.txt && ! -e $w/console-missing.log ]] || fail "a refused --out was created"
[[ $(cat "$w/out-target") == untouched ]] || fail "--out through a symlink wrote its target"
rm -f "$w/console-hardlink.log"
ok "--out is refused (64) as a --console file, a hard link to one, a missing --console path, inside a project or the Gradle home, or a symlink; the input is unchanged (R1)"

# R2: hooks are inert without SECRET_PROBE_TEST=1; the namespace cannot be probed.
env_vars=("P_TEST=$m" "SECRET_PROBE_TEST_RAISE=1" "SECRET_PROBE_TEST_DENY=cmd:$d_clean"
    "SECRET_PROBE_TEST_STATFAIL=statfail.xml" "SECRET_PROBE_TEST_WIPE=skip")
run_probe hooks-off "${clean_args[@]}" --names P_TEST --out "$w/hooks-off.txt"
[[ $rc == 0 ]] || fail "hooks set without SECRET_PROBE_TEST=1 changed the run (rc $rc)"
ok "test hooks without SECRET_PROBE_TEST=1 are inert: a clean run exits 0 (R2)"
for name in SECRET_PROBE_TEST SECRET_PROBE_TEST_PAUSE SECRET_PROBE_TEST_PS HOME PATH TMPDIR \
    GRADLE_USER_HOME PYTHONPATH PYTHONSTARTUP; do
    env_vars=("P_TEST=$m")
    run_probe reserved "${clean_args[@]}" --names "P_TEST,$name" --out "$w/never.txt"
    [[ $rc == 64 && ! -e $w/never.txt ]] || fail "--names $name was not refused (rc $rc)"
done
ok "--names refuses SECRET_PROBE_TEST*, HOME, PATH, TMPDIR, GRADLE_USER_HOME and PYTHON* (64) (R2, R5)"

# R5: --gradle-home is required; there is no default.
env_vars=("P_TEST=$m" "GRADLE_USER_HOME=$gh" "HOME=$w/home")
run_probe no-home -I "$probe" --no-daemons --names P_TEST --out "$w/never.txt"
[[ $rc == 64 && ! -e $w/never.txt ]] || fail "a run without --gradle-home exited $rc, not 64"
ok "a run without --gradle-home is refused (64), whatever GRADLE_USER_HOME and HOME say (R5)"

# R3: malformed or partial ps output is inconclusive, never clean (macOS; Linux reads /proc).
clean_daemon_args=(-I "$probe" --gradle-home "$ghc" --project "$pc" --console "$w/console-clean.log")
env_vars=("P_TEST=$m")
run_probe daemons-clean "${clean_daemon_args[@]}" --names P_TEST --out "$w/dc.txt"
[[ $rc == 0 ]] && grep -qxF "gradle-daemon, $d_cl, present: false" "$w/dc.txt" ||
    fail "the clean daemon run exited $rc"
ok "a clean run with the daemon pass (a clean fake daemon in the scratch home) exits 0"
if [[ $os == Darwin ]]; then
    printf 'drop-env\n' > "$sec/mangle-mode"
    env_vars=("P_TEST=$m" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_PS=$mangler")
    run_probe drop-env "${clean_daemon_args[@]}" --names P_TEST --out "$w/de.txt"
    [[ $rc == 2 ]] && grep -qxF "gradle-daemon, $d_cl, unreadable" "$w/de.txt" ||
        fail "a live daemon missing from ps -E was not unreadable (rc $rc)"
    printf 'malformed\n' > "$sec/mangle-mode"
    run_probe malformed "${clean_daemon_args[@]}" --names P_TEST --out "$w/ml.txt"
    [[ $rc == 2 ]] && grep -qxF "argv, ps output, unreadable" "$w/ml.txt" ||
        fail "a malformed ps line was not unreadable (rc $rc)"
    ok "a live daemon whose command ps -E leaves out, and a malformed ps line, are 'unreadable' (exit 2) (R3)"
fi

# R4: an entry whose metadata cannot be read is 'unreadable' and the run inconclusive.
env_vars=("P_TEST=$m" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_STATFAIL=statfail.xml,statfail-dir")
run_probe statfail "${clean_args[@]}" --names P_TEST --out "$w/sf.txt"
[[ $rc == 2 ]] || fail "unreadable directory entries left the run at $rc, not 2"
grep -qxF "test-results, $pc/app/build/test-results/test/statfail.xml, unreadable" "$w/sf.txt" &&
    grep -qxF "test-results, $pc/statfail-dir, unreadable" "$w/sf.txt" || fail "no unreadable entry rows"
ok "a file and a directory whose metadata cannot be read are 'unreadable' (exit 2), never skipped (R4)"

# The build cache: a gunzipped miss in the clean home.
grep -qxF "build-cache, $ghc/caches/build-cache-1, present: false (1 file)" "$w/clean.txt" ||
    fail "the clean build cache was not searched"
ok "a clean gzipped build-cache entry is searched and is a miss (in the clean run, exit 0)"

# --- Fix round 2b: a file budget per artifact ---------------------------------------------------

# A world where the first artifact searched (the daemon logs) overflows a budget of 2 files and a
# later tree (the configuration cache) overflows too; every other artifact holds one hit, which
# a shared budget would never reach.
ghx=$w/gh-cap
px=$w/proj-cap
mkdir -p "$ghx/daemon/8.14" "$ghx/caches/build-cache-1" "$px/.gradle/configuration-cache/k1" \
    "$px/app/build/test-results/t" "$px/app/build/reports"
for n in 1 2 3; do
    printf 'daemon started\n' > "$ghx/daemon/8.14/daemon-$n.out.log"
    printf 'clean %s\n' "$n" > "$px/.gradle/configuration-cache/k1/e$n.bin"
done
printf 'printed %s\n' "$m" | gzip -c > "$ghx/caches/build-cache-1/7a8b9c0d1e2f30415263748596a7b8c9"
printf '<testcase>%s</testcase>\n' "$m" > "$px/app/build/test-results/t/a.xml"
printf '<html>%s</html>\n' "$m" > "$px/app/build/reports/r.html"
env_vars=("P_TEST=$m")
run_probe cap -I "$probe" --no-daemons --gradle-home "$ghx" --project "$px" --console "$w/console-hit.log" \
    --max-files 2 --names P_TEST --out "$w/cap.txt"
[[ $rc == 1 ]] || fail "the per-artifact cap run exited $rc, not 1"
expected_cap=$(
    cat <<EOF
argv, processes of this user, present: false (N processes)
java-process, -, skipped
daemon-log, $ghx/daemon/8.14/daemon-1.out.log, present: false
daemon-log, $ghx/daemon/8.14/daemon-2.out.log, present: false
daemon-log, $ghx/daemon/8.14/daemon-3.out.log, skipped: the file limit was reached
build-cache, $ghx/caches/build-cache-1, present: true [P_TEST] (1 file)
build-cache, $ghx/caches/build-cache-1/7a8b9c0d1e2f30415263748596a7b8c9, present: true [P_TEST]
config-cache, $px/.gradle/configuration-cache, present: false (2 files)
config-cache, $px/.gradle/configuration-cache/k1, limit: 2 files, the rest not searched
test-results, $px/app/build/test-results, present: true [P_TEST] (1 file)
test-results, $px/app/build/test-results/t/a.xml, present: true [P_TEST]
reports, $px/app/build/reports, present: true [P_TEST] (1 file)
reports, $px/app/build/reports/r.html, present: true [P_TEST]
console, $w/console-hit.log, present: true [P_TEST]
EOF
)
sed -E 's/^(argv, processes of this user, present: false) \([0-9]+ processes\)$/\1 (N processes)/' "$w/cap.txt" > "$sec/cap-got"
if ! diff <(LC_ALL=C sort <<<"$expected_cap") <(LC_ALL=C sort "$sec/cap-got") > "$sec/cap-diff"; then
    tee -a "$log" < "$sec/cap-diff"
    fail "the per-artifact cap rows differ (< expected, > got)"
fi
ok "with --max-files 2 the daemon logs and the configuration cache overflow, yet every other artifact is searched and its hit found"

env_vars=("P_TEST=$m")
run_probe cap-clean "${clean_args[@]}" --max-files 1 --names P_TEST --out "$w/cap-clean.txt"
[[ $rc == 2 ]] && grep -q 'limit: 1 files, the rest not searched' "$w/cap-clean.txt" ||
    fail "an overflowing artifact in a clean run exited $rc, not 2"
ok "an artifact over its budget makes an otherwise clean run inconclusive (exit 2)"

for bad in 0 -5 012 1e3 10000000000 "abc$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"; do
    env_vars=("P_TEST=$m")
    run_probe max-files "${clean_args[@]}" --max-files "$bad" --names P_TEST --out "$w/never.txt"
    [[ $rc == 64 && ! -e $w/never.txt ]] || fail "--max-files $bad was not refused (rc $rc)"
    if [[ $bad == abc* ]] && grep -qF -- "$bad" "$sec/max-files.err"; then
        fail "--max-files echoed its argument"
    fi
done
ok "--max-files takes only a positive whole number: 0, -5, 012, 1e3, 11 digits and text are refused (64), not echoed"

# --- Fix round 3: S1 truncated reads, S3 hook collisions and the scratch-home rule ----------------

# S1: the daemon in the Gradle home $ght is padded to 256 KiB of argv and has the marker in its
# environment, after the argv in `ps -E` (macOS). A read cap of 128 KiB (the hook) truncates
# that process's data: macOS reads its ps -E output, Linux its 256 KiB cmdline.
trunc_args=(-I "$probe" --gradle-home "$ght" --console "$w/console-clean.log")
env_vars=("P_TEST=$m")
run_probe trunc-control "${trunc_args[@]}" --names P_TEST --out "$w/trunc-control.txt"
[[ $rc == 1 ]] && grep -qxF "gradle-daemon, $d_tr, present: true [P_TEST]" "$w/trunc-control.txt" ||
    fail "the truncation control run exited $rc"
env_vars=("P_TEST=$m" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_READ_CAP=131072")
run_probe trunc "${trunc_args[@]}" --names P_TEST --out "$w/trunc.txt"
if [[ $os == Linux ]]; then trunc_row="argv, $d_tr, unreadable"; else trunc_row="gradle-daemon, $d_tr, unreadable"; fi
[[ $rc == 2 ]] && grep -qxF "$trunc_row" "$w/trunc.txt" || fail "a truncated process read was not unreadable (rc $rc)"
grep -q 'present: true' "$w/trunc.txt" && fail "a truncated read was reported as found"
ok "a process read that reaches the cap (marker after it) is 'unreadable' and the run inconclusive (exit 2); without the cap it is found (S1)"

# S3: a hook path that holds a value fails closed (71) before the hook touches anything.
before=$(ls -a "$sec" | wc -l | tr -d ' ')
env_vars=("P_TEST=$m" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_PAUSE=$sec/pause-$m")
run_probe hook-pause "${clean_args[@]}" --names P_TEST --out "$w/never.txt"
[[ $rc == 71 && ! -e $w/never.txt && ! -s $sec/hook-pause.out ]] || fail "a pause path holding the value was used (rc $rc)"
[[ $(ls -a "$sec" | hits_in) == 0 ]] || fail "a file named with the value was created"
[[ $(ls -a "$sec" | wc -l | tr -d ' ') == $((before + 2)) ]] || fail "the pause hook created a file" # .out, .err
recorded_before=$(wc -l < "$children_log" | tr -d ' ')
# A short value (refused, so never searched for in the environment) inside the ps hook's path.
env_vars=("P_TEST=$m" "P_SHORT=recorde" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_PS=$recorder")
run_probe hook-ps "${clean_args[@]}" --names P_TEST,P_SHORT --out "$w/never.txt"
[[ $rc == 71 && ! -e $w/never.txt ]] || fail "a ps hook path holding a value was used (rc $rc)"
[[ $(wc -l < "$children_log" | tr -d ' ') == "$recorded_before" ]] || fail "the ps hook ran"
ok "a pause path or a ps hook holding a captured value (raw, or a short one) ends the run with 71 before any file or child (S3)"

# S3: hooks need a scratch Gradle home, so they can never be active in a real run.
not_scratch=/nonexistent-gradle-home-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')
env_vars=("P_TEST=$m" "SECRET_PROBE_TEST=1")
run_probe hook-home -I "$probe" --no-daemons --gradle-home "$not_scratch" --names P_TEST --out "$w/never.txt"
[[ $rc == 64 && ! -e $w/never.txt ]] || fail "SECRET_PROBE_TEST=1 with a real Gradle home exited $rc, not 64"
env_vars=("P_TEST=$m")
run_probe hook-home-off -I "$probe" --no-daemons --gradle-home "$not_scratch" --names P_TEST --out "$w/hho.txt"
[[ $rc == 2 ]] && grep -qxF "daemon-log, $not_scratch, missing" "$w/hho.txt" || fail "the control run exited $rc"
ok "SECRET_PROBE_TEST=1 with a --gradle-home outside \$TMPDIR and /tmp is refused (64); without it the same run proceeds (S3)"

# --- Refusals ----------------------------------------------------------------------------------

env_vars=("P_TEST=$m")
probe_hex=$(od -An -N6 -tx1 /dev/urandom | tr -d ' \n')
value_like=abc123$probe_hex
run_probe value-name -I "$probe" --names "$value_like" --out "$w/never.txt"
[[ $rc == 64 ]] || fail "--names <value-like> exited $rc, not 64"
grep -qF -- "$value_like" "$sec/value-name.err" "$sec/value-name.out" && fail "the argument was echoed"
[[ ! -e $w/never.txt ]] || fail "a refused run wrote --out"
ok "--names abc123… is refused with exit 64 and the argument is not echoed"

run_probe lower-name -I "$probe" --names "P_TEST,p_$probe_hex" --out "$w/never.txt"
[[ $rc == 64 ]] && ! grep -qF -- "$probe_hex" "$sec/lower-name.err" || fail "a lowercase name was not refused quietly"
run_probe unknown -I "$probe" --names P_TEST --out "$w/never.txt" "--value=$probe_hex"
[[ $rc == 64 ]] && ! grep -qF -- "$probe_hex" "$sec/unknown.err" || fail "an unknown option was not refused quietly"
run_probe stray -I "$probe" --names P_TEST "stray$probe_hex" --out "$w/never.txt"
[[ $rc == 64 ]] && ! grep -qF -- "$probe_hex" "$sec/stray.err" || fail "a stray argument was not refused quietly"
run_probe no-out -I "$probe" --names P_TEST
[[ $rc == 64 ]] || fail "a run without --out exited $rc"
run_probe no-names -I "$probe" --out "$w/never.txt"
[[ $rc == 64 ]] || fail "a run without --names exited $rc"
[[ ! -e $w/never.txt ]] || fail "a refused run wrote --out"
ok "a lowercase name, an unknown option, a stray argument, no --out and no --names exit 64, not echoed"

run_probe not-isolated "$probe" --names P_TEST --out "$w/never.txt"
[[ $rc == 64 && ! -e $w/never.txt ]] || fail "a run without python3 -I exited $rc"
ok "a run without python3 -I is refused with exit 64"

run_probe help -I "$probe" --help
[[ $rc == 0 ]] && grep -q '^usage:' "$sec/help.out" && grep -q 'base64' "$sec/help.out" ||
    fail "--help did not print the usage and the uncovered forms"
ok "--help prints the usage, the exit codes and what is not covered"

env_vars=("P_TEST=$m" "SECRET_PROBE_TEST=1" "SECRET_PROBE_TEST_RAISE=1")
run_probe raise -I "$probe" --no-daemons --gradle-home "$ghc" --names P_TEST --out "$w/never.txt"
[[ $rc == 70 ]] || fail "an internal error exited $rc, not 70"
[[ $(cat "$sec/raise.err") == "secret-probe: internal error (details withheld)" ]] ||
    fail "an internal error printed more than the fixed text"
[[ ! -s $sec/raise.out ]] || fail "an internal error printed to stdout"
ok "an exception whose message is the value prints only the fixed text (exit 70)"

env_vars=("P_TEST=$m")
run_probe out-link -I "$probe" --names P_TEST --no-daemons --gradle-home "$ghc" --out "$w/out-link"
[[ $rc == 64 && $(cat "$w/out-target") == untouched ]] || fail "--out through a symlink was not refused"
ok "--out through a symlink is refused (exit 64) and its target is left as it was"

# --- No marker outside the throwaway folder ----------------------------------------------------

if git -C "$repo" grep -q --untracked -F -f "$sec/needle" 2>/dev/null; then
    fail "the repository's tree holds a marker"
fi
ok "git grep over the repository's tree (tracked and untracked) finds no marker"
count=$(git -C "$repo" log -p --all 2>/dev/null | grep -cF -f "$sec/needle" || true)
[[ $count == 0 ]] || fail "the repository's history holds a marker ($count lines)"
ok "git log -p --all | grep -cF counts 0"
[[ $(hits "$log") == 0 ]] || fail "the test's own log holds a marker"
ok "the test's own log holds no marker"

say "PASS: $checks checks"
