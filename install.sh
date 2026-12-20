#!/bin/sh
# The release installer doubles as the launcher for user-managed native installs.
set -eu

releases=https://github.com/ChronoAIProject/nyx-llm-cli/releases
# The release job pins this only in the installer shipped with a preview.
preview=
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

begin_write() {
    umask 077
    mkdir -p "$root"
    exec 9>>"$root/update.lock"
    if ! lock write; then
        [ "$1" = auto ] && exit 0
        fail "An installation or client is running. Try again after it exits."
    fi
}

update() {
    asset=$(asset_name)
    begin_write "$1"
    date +%s > "$root/last-check"
    if [ -n "$preview" ] && [ "$1" = install ]; then
        tag=$preview
    else
        latest=$(fetch --max-time 8 -I -o /dev/null -w '%{url_effective}' "$releases/latest")
        tag=${latest#"$releases/tag/"}
        [ "$latest" = "$releases/tag/$tag" ] && printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail "Could not identify the latest stable release"
    fi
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
    [ -z "$preview" ] || return 1
    [ "${NYX_LLM_NO_UPDATE:-0}" != 1 ] || return 1
    previous=0
    if [ -r "$root/last-check" ]; then read -r previous < "$root/last-check" || previous=0; fi
    case $previous in ''|*[!0-9]*) previous=0 ;; esac
    now=$(date +%s)
    [ "$previous" -gt "$now" ] || [ "$previous" -le "$((now - 86400))" ]
}

confirm() {
    printf '%s [y/N] ' "$1" >/dev/tty
    IFS= read -r answer </dev/tty || return 1
    case $answer in y|Y|[Yy][Ee][Ss]) return 0 ;; *) return 1 ;; esac
}

check_entry() {
    if [ -e "$entry" ] || [ -L "$entry" ]; then
        [ -L "$entry" ] && [ "$(readlink "$entry")" = "$launcher" ] || fail "Another program already exists at $entry"
    fi
}

# Include both newlines in the owned text so removal restores even an
# unterminated last line. The guard also handles login shells sourcing .bashrc.
path_block='
# nyx-llm PATH
case ":${PATH:-}:" in
    *:"$HOME/.local/bin":*) ;;
    *) export PATH="${PATH:+$PATH:}$HOME/.local/bin" ;;
esac
'

profile() (
    rc=$HOME/$2
    record=$root/path$2
    [ ! -L "$rc" ] && [ ! -L "$record" ] || fail "Refusing to follow a link for $rc"
    original=
    kind=created
    if [ -e "$rc" ]; then
        # Also respect an explicitly read-only file when running as root.
        [ -f "$rc" ] && [ -w "$rc" ] && [ -n "$(find "$rc" -prune -perm -0200 -print)" ] ||
            fail "Cannot edit $rc"
        # Keep trailing newlines through command substitution.
        original=$(cat "$rc" && printf .)
        original=${original%.}
        kind=existing
    fi

    if [ -e "$record" ]; then
        [ -f "$record" ] || fail "Invalid PATH record for $rc"
        kind=$(cat "$record")
        case $kind in existing|created) ;; *) fail "Invalid PATH record for $rc" ;; esac
        case $original in
            *"$path_block"*) replacement=${original%%"$path_block"*}${original#*"$path_block"} ;;
            *) fail "The nyx-llm PATH block changed in $rc. Leaving it untouched." ;;
        esac
        case $replacement in *'# nyx-llm PATH'*) fail "Ambiguous PATH blocks in $rc" ;; esac
        [ "$1" = remove ] || exit 0
    else
        [ "$1" != remove ] || fail "Missing PATH record for $rc"
        case $original in *'# nyx-llm PATH'*) fail "Unowned PATH block in $rc" ;; esac
        [ "$1" != check ] || exit 0
        replacement=$original$path_block
    fi

    tmp=$(mktemp "$rc.nyx-llm.XXXXXXXX")
    trap 'rm -f "$tmp"' EXIT
    if [ -e "$rc" ]; then cp -p "$rc" "$tmp"; fi
    printf '%s' "$replacement" >"$tmp"
    if [ "$1" = add ]; then
        # Record ownership before publishing. Never restore a saved dotfile
        # over unrelated changes the user may have made since installation.
        (set -C; : >"$record")
        trap 'rm -f "$tmp" "$record"' EXIT
        printf '%s\n' "$kind" >"$record"
    fi
    if [ "$1" = add ] && [ "$kind" = created ]; then
        ln "$tmp" "$rc"
    else
        [ ! -L "$rc" ] && [ -f "$rc" ] && printf '%s' "$original" | cmp -s - "$rc" ||
            fail "$rc changed while configuring PATH"
        if [ "$kind" = created ] && [ -z "$replacement" ]; then
            rm "$rc"
        else
            mv -f "$tmp" "$rc"
        fi
    fi
    trap 'rm -f "$tmp"' EXIT
    if [ "$1" = remove ]; then rm "$record"; fi
)

configure_path() {
    case ${SHELL:-} in
        */zsh|zsh)
            [ "${ZDOTDIR:-$HOME}" = "$HOME" ] || fail "Custom ZDOTDIR. Use $launcher start."
            profile add .zshrc ;;
        */bash|bash|'')
            login=.profile
            for name in .bash_profile .bash_login; do
                if [ -e "$HOME/$name" ] || [ -L "$HOME/$name" ]; then login=$name; break; fi
            done
            profile check "$login"
            profile check .bashrc
            profile add "$login"
            profile add .bashrc ;;
        */sh|sh) profile add .profile ;;
        *) fail "Unsupported shell for PATH configuration. Use $launcher start." ;;
    esac
}

uninstall() {
    [ -d "$root" ] || return 0
    begin_write uninstall
    check_entry
    for name in .zshrc .bashrc .bash_profile .bash_login .profile; do
        if [ -e "$root/path$name" ] || [ -L "$root/path$name" ]; then
            profile remove "$name"
        fi
    done
    check_entry
    if [ -L "$entry" ]; then rm "$entry"; fi
    printf 'Removed the user command and managed PATH changes. Private launcher and application data kept.\n'
}

# The writer and its download cleanup must finish before start takes a read
# lock. Keep the installer's umask, traps and descriptor 9 in this subshell.
install_command() (
    update install
    [ "$1" = public ] || exit 0
    check_entry
    if [ "$interactive" = yes ] && [ "$in_path" = no ]; then configure_path; fi
    mkdir -p "$HOME/.local/bin"
    if [ ! -L "$entry" ]; then ln -s "$launcher" "$entry"; fi
)

main() {
    if [ "${1:-}" = uninstall ]; then
        [ "$#" -eq 1 ] || fail "Usage: nyx-llm uninstall"
        uninstall
        return
    fi
    if [ "$0" = "$launcher" ]; then
        case ${1:-} in --auto) update auto; return ;; --update) update manual; return ;; esac
    fi
    if [ "${0##*/}" = nyx-llm ] || [ "$0" = "$launcher" ]; then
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
    [ "$#" -eq 0 ] || fail "Usage: sh install.sh [uninstall]"
    interactive=no
    mode=public
    if [ -t 2 ] && ( : <>/dev/tty ) 2>/dev/null; then
        interactive=yes
        if ! confirm 'Install nyx-llm as a user command and add ~/.local/bin to PATH if needed?'; then
            mode=private
        fi
    fi
    if [ "$mode" = public ]; then check_entry; fi
    case :${PATH:-}: in
        *:"$HOME/.local/bin":*) in_path=yes ;;
        *) in_path=no ;;
    esac
    install_command "$mode"
    if [ "$mode" = private ]; then
        printf 'Run ~/.local/share/nyx-llm-cli/native/launcher start to open later.\n'
    else
        if [ "$in_path" = yes ]; then
            printf 'Run nyx-llm start to open later.\n'
        else
            printf 'Run ~/.local/bin/nyx-llm start in this terminal.\n'
            if [ "$interactive" = yes ]; then printf 'In a new terminal run nyx-llm start.\n'; fi
        fi
        printf 'Undo the user command and PATH changes with ~/.local/bin/nyx-llm uninstall.\n'
    fi
    if [ "$interactive" = yes ] && confirm 'Open nyx-llm now?'; then
        exec "$launcher" start </dev/tty >/dev/tty 2>&1
    fi
}

main "$@"
