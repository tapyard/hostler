#!/usr/bin/env bash
# The macOS app's headless commands (plan P5, Global Constraints "Headless commands").
# Every subcommand runs from the repository root, prints each command before it runs it, and
# stops at the first failure. Build output stays inside this checkout (AGENTS.md):
# tmp/target-swift for SwiftPM, tmp/target-xcode for xcodebuild.
#
#   scripts/macos.sh gen               generate macos/Hostler.xcodeproj from macos/project.yml
#   scripts/macos.sh test              swift test of the HostlerKit package
#   scripts/macos.sh build             gen, the Debug app build, the hosted app tests
#   scripts/macos.sh app [--sign]      gen, the Release build, copied to tmp/app/Hostler.app;
#                                      ad hoc, or with --sign the Developer ID signature
#   scripts/macos.sh install [--ad-hoc] app --sign, then copied to /Applications/Hostler.app
#                                      (not running); --ad-hoc installs the ad-hoc build
#   scripts/macos.sh contract [--write] check (or rewrite) the generated Swift contract (Task 3)
#   scripts/macos.sh icon              regenerate AppIcon.icns and the status item template
#
#   app and install also take --no-timestamp (sign offline, codesign --timestamp=none) and
#   --dry-run (check the profile, pick the identity, print every step, run nothing).
#
# Every xcodebuild build is ad-hoc signed (CODE_SIGN_IDENTITY=- with no team), never
# CODE_SIGNING_ALLOWED=NO: a linker-signed bundle does not bind its Info.plist and cannot post
# notifications (P5 Task 0 facts §3, lead ruling P5-L5). The Developer ID signature (P7d R2.7)
# is put on the Release app after the build: the profile is embedded, the app is signed with
# macos/AppBundle/Hostler.signed.entitlements by the SHA-1 of the profile's certificate that
# `security find-identity` lists (never by name: two certificates share it), and checked.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

project=macos/Hostler.xcodeproj
derived=tmp/target-xcode
signing=(CODE_SIGN_IDENTITY=- CODE_SIGN_STYLE=Manual DEVELOPMENT_TEAM=)

team_id=68QJJA7HK9
app_identifier="$team_id.io.github.tapyard.hostler.app"
signed_entitlements=macos/AppBundle/Hostler.signed.entitlements
profile_path="${HOSTLER_PROVISIONING_PROFILE:-$HOME/Library/Developer/hostler/Hostler_Developer_ID.provisionprofile}"
owner_steps="see the owner steps O2–O4 (docs/superpowers/plans/2026-12-17-hostler-p7d-feedback.md, R2.7)"
dry_run=0

run() {
    printf '+ %s\n' "$*" >&2
    ((dry_run)) && return 0
    "$@"
}

die() {
    printf 'scripts/macos.sh: %s\n' "$*" >&2
    exit 1
}

crate_version() {
    sed -n 's/^version = "\(.*\)"$/\1/p' crates/hostler/Cargo.toml | head -n 1
}

app_version() {
    sed -n 's/^ *MARKETING_VERSION: "\(.*\)"$/\1/p' macos/project.yml | head -n 1
}

check_version() {
    local crate app
    crate="$(crate_version)"
    app="$(app_version)"
    [[ -n "$crate" ]] || die "cannot read the version from crates/hostler/Cargo.toml"
    [[ "$crate" == "$app" ]] ||
        die "macos/project.yml MARKETING_VERSION is $app but the crate is $crate; make them agree"
}

cmd_gen() {
    check_version
    run xcodegen generate --spec macos/project.yml --project macos
}

cmd_test() {
    run swift test --package-path macos --scratch-path tmp/target-swift
}

xcodebuild_app() {
    local configuration=$1 destination=$2 action=$3
    run xcodebuild -project "$project" -scheme Hostler -configuration "$configuration" \
        -destination "$destination" -derivedDataPath "$derived" "${signing[@]}" "$action"
}

cmd_build() {
    cmd_gen
    xcodebuild_app Debug 'platform=macOS,arch=arm64' build
    xcodebuild_app Debug 'platform=macOS,arch=arm64' test
}

# Debug-only code must not reach a Release build (lead rulings P5-L5, P5-L6; review R1-2): the
# launch hooks' variable names and the Debug menu's marker (DebugCommands.marker) are in every
# Debug build and in no Release build. Byte-wise (LC_ALL=C, -a): under a UTF-8 locale BSD grep
# does not match inside a binary.
debug_only_markers=(
    HOSTLER_APP_TEST_OPEN_POPOVER
    HOSTLER_APP_TEST_KEEP_POPOVER
    io.github.tapyard.hostler.debug.reveal-popover
)

check_release_has_no_debug_hooks() {
    local dir=$1 marker
    for marker in "${debug_only_markers[@]}"; do
        if LC_ALL=C grep -rqaF "$marker" "$dir"; then
            die "the Release app contains the Debug-only $marker"
        fi
    done
}

# MARK: Developer ID signing (P7d R2.7)

# The profile's plist (`security cms -D`); a function so the signing test can replace it.
decode_profile() {
    security cms -D -i "$1" -o "$2" 2>/dev/null
}

# The valid code-signing identities, as `security find-identity` lists them.
find_identities() {
    security find-identity -v -p codesigning
}

# The SHA-1 (upper-case hex) of every certificate the decoded profile names.
profile_certificates() {
    local plist=$1 i=0 data
    while data="$(plutil -extract "DeveloperCertificates.$i" raw -o - "$plist" 2>/dev/null)"; do
        printf '%s' "$data" | base64 -D | shasum -a 1 | awk '{ print toupper($1) }'
        i=$((i + 1))
    done | sort -u
}

# Whether a plist's keychain-access-groups hold the app's group: `profile` reads the profile's
# Entitlements and also accepts the team wildcard; `exact` reads a signature's entitlements.
has_access_group() {
    local plist=$1 kind=$2 key=:keychain-access-groups wild=$app_identifier groups
    if [[ "$kind" == profile ]]; then
        key=:Entitlements:keychain-access-groups
        wild="$team_id.*"
    fi
    groups="$(/usr/libexec/PlistBuddy -c "Print $key" "$plist" 2>/dev/null)" || return 1
    awk -v exact="$app_identifier" -v wild="$wild" \
        '{ gsub(/^[ \t]+|[ \t]+$/, "") } $0 == exact || $0 == wild { found = 1 } END { exit !found }' \
        <<<"$groups"
}

# Stops with what is wrong unless the decoded profile is the team's Developer ID profile of
# this app, lets it use the Keychain access group, and has not expired.
check_profile() {
    local plist=$1 value groups now
    value="$(plutil -extract TeamIdentifier.0 raw -o - "$plist" 2>/dev/null)" || value=""
    [[ "$value" == "$team_id" ]] ||
        die "the profile's TeamIdentifier is '$value', not $team_id; $owner_steps"
    value="$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.application-identifier' \
        "$plist" 2>/dev/null)" || value=""
    [[ "$value" == "$app_identifier" ]] ||
        die "the profile's application-identifier is '$value', not $app_identifier; $owner_steps"
    has_access_group "$plist" profile ||
        die "the profile's keychain-access-groups do not allow $app_identifier; $owner_steps"
    value="$(plutil -extract ExpirationDate raw -o - "$plist" 2>/dev/null)" || value=""
    now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    [[ -n "$value" && "$value" > "$now" ]] ||
        die "the profile expired ('$value'); make a new one (O3) and save it again (O4)"
}

# The 40-hex SHA-1 to sign with: HOSTLER_SIGN_IDENTITY, or the one certificate of the profile
# that is a valid identity in the keychains.
pick_identity() {
    local plist=$1 certs identities sha matches=()
    if [[ -n "${HOSTLER_SIGN_IDENTITY:-}" ]]; then
        [[ "$HOSTLER_SIGN_IDENTITY" =~ ^[0-9A-Fa-f]{40}$ ]] ||
            die "HOSTLER_SIGN_IDENTITY must be a 40-hex SHA-1, not '$HOSTLER_SIGN_IDENTITY'"
        printf '%s\n' "$HOSTLER_SIGN_IDENTITY" | tr '[:lower:]' '[:upper:]'
        return
    fi
    certs="$(profile_certificates "$plist")"
    [[ -n "$certs" ]] || die "the profile names no certificate; $owner_steps"
    identities="$(find_identities)" || identities=""
    for sha in $certs; do
        if grep -qE "^ *[0-9]+\) $sha " <<<"$identities"; then matches+=("$sha"); fi
    done
    case ${#matches[@]} in
        1) printf '%s\n' "${matches[0]}" ;;
        0) die "no valid signing identity in your keychains is a certificate of the profile.
the profile's certificates (SHA-1):
$certs
valid identities:
$identities" ;;
        *) die "more than one identity matches the profile; set HOSTLER_SIGN_IDENTITY to one of:
${matches[*]}" ;;
    esac
}

# Checks the profile and picks the identity before anything is built; sets `sign_sha`.
prepare_signing() {
    [[ -f "$profile_path" ]] || die "no provisioning profile at $profile_path; $owner_steps"
    mkdir -p tmp/signing
    local plist=tmp/signing/profile.plist
    decode_profile "$profile_path" "$plist" ||
        die "$profile_path is not a provisioning profile (security cms -D failed); $owner_steps"
    check_profile "$plist"
    sign_sha="$(pick_identity "$plist")"
    printf 'signing identity: %s (a certificate of %s)\n' "$sign_sha" "$profile_path" >&2
}

# Embeds the profile, signs with the Developer ID identity and the signed entitlements, and
# checks the result.
sign_app() {
    local app=$1 timestamp=$2
    run cp "$profile_path" "$app/Contents/embedded.provisionprofile"
    run codesign --force --options runtime "$timestamp" --entitlements "$signed_entitlements" \
        --sign "$sign_sha" "$app"
    run codesign --verify --strict --verbose=2 "$app"
    printf '+ codesign -d --entitlements - --xml %s: keychain-access-groups has %s\n' \
        "$app" "$app_identifier" >&2
    if ((!dry_run)); then
        codesign -d --entitlements - --xml "$app" >tmp/signing/entitlements.plist 2>/dev/null ||
            die "codesign cannot show the signed app's entitlements"
        has_access_group tmp/signing/entitlements.plist exact ||
            die "the signed app's keychain-access-groups lack $app_identifier"
    fi
}

# MARK: app and install

# Reads app's and install's flags into `sign`, `timestamp` and `dry_run`.
parse_app_flags() {
    local command=$1
    shift
    timestamp=--timestamp
    while (($#)); do
        case "$1" in
            --sign) sign=1 ;;
            --ad-hoc) sign=0 ;;
            --no-timestamp) timestamp=--timestamp=none ;;
            --dry-run) dry_run=1 ;;
            *) die "usage: scripts/macos.sh $command [--sign|--ad-hoc] [--no-timestamp] [--dry-run]" ;;
        esac
        shift
    done
}

cmd_app() {
    sign=0
    parse_app_flags app "$@"
    ((sign)) && prepare_signing
    build_app
}

build_app() {
    cmd_gen
    xcodebuild_app Release 'generic/platform=macOS' build
    ((dry_run)) ||
        check_release_has_no_debug_hooks "$derived/Build/Products/Release/Hostler.app/Contents/MacOS"
    run rm -rf tmp/app/Hostler.app
    run mkdir -p tmp/app
    run ditto "$derived/Build/Products/Release/Hostler.app" tmp/app/Hostler.app
    if ((sign)); then
        sign_app tmp/app/Hostler.app "$timestamp"
        printf 'built tmp/app/Hostler.app, signed by %s\n' "$sign_sha"
    else
        printf 'built tmp/app/Hostler.app (ad hoc)\n'
    fi
}

cmd_install() {
    sign=1
    parse_app_flags install "$@"
    if ((!dry_run)) && pgrep -f '/Applications/Hostler.app/Contents/MacOS/Hostler' >/dev/null; then
        die "Hostler is running from /Applications; quit it (popover > Quit) and run this again"
    fi
    ((sign)) && prepare_signing
    build_app
    run rm -rf /Applications/Hostler.app
    run ditto tmp/app/Hostler.app /Applications/Hostler.app
    printf 'installed /Applications/Hostler.app\n'
}

cmd_contract() {
    local write=0
    case "${1:-}" in
        "") ;;
        --write) write=1 ;;
        *) die "usage: scripts/macos.sh contract [--write]" ;;
    esac
    [[ -d crates/hostler/src/contract/swift ]] ||
        die "the Swift contract emitter does not exist yet (plan P5, Task 3)"
    if ((write)); then
        run env HOSTLER_WRITE_SWIFT=1 cargo test -p hostler --lib contract::swift
    else
        run cargo test -p hostler --lib contract::swift
    fi
}

cmd_icon() {
    local work=tmp/macos-icon
    run rm -rf "$work"
    run mkdir -p "$work"
    run swift scripts/macos-icon.swift "$work/AppIcon.iconset" \
        macos/Sources/Hostler/Resources/StatusItem/hostler-template.pdf
    run iconutil -c icns "$work/AppIcon.iconset" -o macos/AppBundle/AppIcon.icns
}

main() {
    case "${1:-}" in
        gen) cmd_gen ;;
        test) cmd_test ;;
        build) cmd_build ;;
        app) shift; cmd_app "$@" ;;
        install) shift; cmd_install "$@" ;;
        contract) shift; cmd_contract "$@" ;;
        icon) cmd_icon ;;
        *) die "usage: scripts/macos.sh gen|test|build|app [--sign]|install [--ad-hoc]|contract [--write]|icon" ;;
    esac
}

# Sourced by the signing test, which replaces decode_profile and find_identities.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
