#!/usr/bin/env bash
# Samples a process's physical footprint (Activity Monitor's "Memory") once a minute into a CSV
# (plan P7d T6 step 1, the app's memory investigation). Read-only: it never signals the process.
#
#   scripts/app-footprint.sh <pid> <minutes> <csv>
#
# CSV columns: time (UTC, ISO 8601), minute, footprint_bytes, peak_bytes, rss_bytes. The footprint
# comes from `footprint -p <pid>`; where that tool fails, from `top -l 1 -pid <pid> -stats mem`
# (no peak then).
set -euo pipefail

die() {
    printf 'scripts/app-footprint.sh: %s\n' "$*" >&2
    exit 1
}

[[ $# -eq 3 ]] || die "usage: scripts/app-footprint.sh <pid> <minutes> <csv>"
pid=$1 minutes=$2 csv=$3
[[ "$pid" =~ ^[0-9]+$ ]] || die "pid must be a number"
[[ "$minutes" =~ ^[0-9]+$ ]] || die "minutes must be a number"
ps -p "$pid" >/dev/null || die "no process $pid"

# `top`'s MEM column: "138M", "1024K", "1.2G" (with a trailing +/- on some versions).
top_bytes() {
    top -l 1 -pid "$pid" -stats mem | tail -n 1 | tr -d '+-' | awk '
        /K$/ { printf "%.0f\n", $1 * 1024; next }
        /M$/ { printf "%.0f\n", $1 * 1048576; next }
        /G$/ { printf "%.0f\n", $1 * 1073741824; next }
        /^[0-9]+$/ { print $1 }'
}

# `footprint -f bytes` prints "phys_footprint: <n> B" (and the peak, kept as a column).
footprint_line() {
    footprint -f bytes --noCategories -p "$pid" 2>/dev/null |
        awk '/phys_footprint:/ { f = $2 } /phys_footprint_peak:/ { p = $2 } END { if (f) print f "," p }'
}

printf 'time,minute,footprint_bytes,peak_bytes,rss_bytes\n' >"$csv"
for ((minute = 0; minute <= minutes; minute++)); do
    ps -p "$pid" >/dev/null || die "process $pid ended at minute $minute"
    bytes=$(footprint_line || true)
    [[ -n "$bytes" ]] || bytes="$(top_bytes),"
    rss=$(( $(ps -o rss= -p "$pid" | tr -d ' ') * 1024 ))
    printf '%s,%d,%s,%d\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$minute" "$bytes" "$rss" >>"$csv"
    if ((minute < minutes)); then sleep 60; fi
done
