#!/bin/sh
# The release installer doubles as the launcher for user-managed native installs.
set -eu

releases=https://github.com/ChronoAIProject/nyx-llm-cli/releases
root=${HOME:?}/.local/share/nyx-llm-cli/native
entry=$HOME/.local/bin/nyx-llm
launcher=$root/launcher
binary=$root/nyx-llm

fail() { printf 'nyx-llm: %s\n' "$*" >&2; exit 1; }

# File descriptor 9 stays open in the owner, including across exec of the CLI.
# Shared locks allow concurrent clients. A running client must be able to start
# its relay from its own executable until it exits.
lock() {
    if command -v flock >/dev/null 2>&1; then
        case $1 in
            read) flock -s 9 ;;
            write) flock -xn 9 ;;
        esac
    else
        # macOS provides flock(2) through the system Perl.
        perl -MFcntl=:flock -e '
            flock(STDIN, $ARGV[0] eq "read" ? LOCK_SH : LOCK_EX | LOCK_NB) or exit 1
        ' "$1" <&9
    fi
}

asset_name() {
    case "$(uname -s)/$(uname -m)" in
        Linux/x86_64) printf '%s\n' nyx-llm-linux-x86_64 ;;
        Linux/aarch64|Linux/arm64) printf '%s\n' nyx-llm-linux-arm64 ;;
        Darwin/arm64) printf '%s\n' nyx-llm-macos-arm64 ;;
        *) fail "No native build is available for this operating system and architecture." ;;
    esac
}

fetch() {
    curl -q --fail --silent --show-error --location --proto '=https' \
        --proto-redir '=https' --connect-timeout 4 "$@"
}

matches_sum() {
    expected=$(awk -v name="$1" '$2 == name { print $1 }' "$stage/SHA256SUMS")
    [ "${#expected}" -eq 64 ] || fail "Expected one SHA-256 checksum for $1"
    if command -v sha256sum >/dev/null 2>&1; then
        digest=$(sha256sum < "$2")
    else
        digest=$(shasum -a 256 < "$2")
    fi
    [ "${digest%% *}" = "$expected" ]
}

# Both public paths stay valid for launchers from older releases. Passing the
# parent directory to mv replaces the link named "current" in that directory.
activate() {
    ln -sf "$1" "$stage/current"
    mv -f "$stage/current" "$root/"
}

other_slot() {
    case $(readlink "$root/current" || :) in
        a) printf '%s\n' b ;;
        *) printf '%s\n' a ;;
    esac
}

update() {
    umask 077
    asset=$(asset_name)
    mkdir -p "$root"
    exec 9>>"$root/update.lock"
    if ! lock write; then
        [ "$1" = auto ] && exit 0
        fail "An installation or client is running. Try again after it exits."
    fi

    date +%s > "$root/last-check"
    latest=$(fetch --max-time 8 -I -o /dev/null -w '%{url_effective}' "$releases/latest")
    tag=${latest#"$releases/tag/"}
    [ "$latest" = "$releases/tag/$tag" ] && printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail "Could not identify the latest stable release"
    expected_version="nyx-llm ${tag#v}"
    stage=$root/download
    mkdir -p "$stage"
    trap 'rm -f "$stage/SHA256SUMS" "$stage/$asset" "$stage/install.sh" "$stage/current" "$stage/launcher" "$stage/nyx-llm"; rmdir "$stage" 2>/dev/null || :' EXIT
    trap 'exit 1' HUP INT TERM
    fetch --max-time 60 -o "$stage/SHA256SUMS" "$releases/download/$tag/SHA256SUMS"
    if [ -x "$binary" ] && [ -x "$launcher" ] &&
        matches_sum "$asset" "$binary" && matches_sum install.sh "$launcher"; then
        return
    fi

    for file in "$asset" install.sh; do
        fetch --max-time 60 -o "$stage/$file" "$releases/download/$tag/$file"
        matches_sum "$file" "$stage/$file" || fail "SHA-256 verification failed for $file"
    done
    chmod 700 "$stage/$asset" "$stage/install.sh"
    [ "$("$stage/$asset" --version)" = "$expected_version" ] || fail "The downloaded binary version does not match $tag"
    sh -n "$stage/install.sh"
    if [ "$(readlink "$binary" || :)" != current/nyx-llm ] ||
        [ "$(readlink "$launcher" || :)" != current/install.sh ]; then
        # Migrate a working flat installation (or retry an interrupted migration).
        # Both paths keep resolving to their original bytes while the links change.
        if [ -f "$binary" ] && [ -f "$launcher" ]; then
            previous=$(other_slot)
            mkdir -p "$root/$previous"
            cp -p "$binary" "$root/$previous/nyx-llm"
            cp -p "$launcher" "$root/$previous/install.sh"
            activate "$previous"
        fi
        ln -sf current/nyx-llm "$stage/nyx-llm"
        mv -f "$stage/nyx-llm" "$binary"
        ln -sf current/install.sh "$stage/launcher"
        mv -f "$stage/launcher" "$launcher"
    fi
    next=$(other_slot)
    mkdir -p "$root/$next"
    mv -f "$stage/$asset" "$root/$next/nyx-llm"
    mv -f "$stage/install.sh" "$root/$next/install.sh"
    activate "$next"
    printf 'Installed nyx-llm %s\n' "$tag" >&2
}

update_due() {
    [ "${NYX_LLM_NO_UPDATE:-0}" != 1 ] || return 1
    previous=0
    if [ -r "$root/last-check" ]; then read -r previous < "$root/last-check" || previous=0; fi
    case $previous in ''|*[!0-9]*) previous=0 ;; esac
    now=$(date +%s)
    [ "$previous" -gt "$now" ] || [ "$previous" -le "$((now - 86400))" ]
}

main() {
    if [ "${0##*/}" = nyx-llm ]; then
        if [ "$#" -eq 1 ] && [ "$1" = update ]; then
            exec sh "$launcher" --update
        fi
        if [ "${1:-}" = self-update ]; then
            [ "$#" -eq 1 ] || fail "Usage: nyx-llm self-update"
            exec sh "$launcher" --update
        fi
        if update_due; then
            sh "$launcher" --auto || printf 'Automatic update unavailable. Continuing with the installed version.\n' >&2
        fi
        exec 9<"$root/update.lock"
        lock read
        exec "$binary" "$@"
    fi
    if [ "$0" = "$launcher" ]; then
        case ${1:-} in --auto) update auto ;; --update) update manual ;; *) fail "Unknown update operation" ;; esac
        return
    fi
    [ "$#" -eq 0 ] || fail "Usage: sh install.sh"
    if [ -e "$entry" ] || [ -L "$entry" ]; then
        [ -L "$entry" ] && [ "$(readlink "$entry")" = "$launcher" ] || fail "Another program already exists at $entry"
    fi
    update install
    mkdir -p "$HOME/.local/bin"
    if ! ln -s "$launcher" "$entry" 2>/dev/null; then
        [ -L "$entry" ] && [ "$(readlink "$entry")" = "$launcher" ] || fail "The path $entry is already in use"
    fi
    case :${PATH:-}: in
        *:"$HOME/.local/bin":*) printf 'Run nyx-llm to open the terminal interface.\n' ;;
        *) printf 'Run "%s" to open the terminal interface. To use the short command, run export PATH="$HOME/.local/bin:$PATH".\n' "$entry" ;;
    esac
}

main "$@"
