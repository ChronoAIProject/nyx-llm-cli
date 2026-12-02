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
        *) fail "此系统或处理器暂无原生发行版。" ;;
    esac
}

fetch() {
    curl -q --fail --silent --show-error --location --proto '=https' \
        --proto-redir '=https' --connect-timeout 4 "$@"
}

check_sum() {
    expected=$(awk -v name="$1" '$2 == name { print $1 }' "$stage/SHA256SUMS")
    [ "${#expected}" -eq 64 ] || fail "$1 缺少唯一的 SHA-256 记录"
    if command -v sha256sum >/dev/null 2>&1; then
        digest=$(sha256sum < "$stage/$1")
    else
        digest=$(shasum -a 256 < "$stage/$1")
    fi
    [ "${digest%% *}" = "$expected" ] || fail "$1 的 SHA-256 校验失败"
}

update() {
    umask 077
    asset=$(asset_name)
    mkdir -p "$root"
    exec 9>>"$root/update.lock"
    if ! lock write; then
        [ "$1" = auto ] && exit 0
        fail "安装或客户端正在运行，请在退出后重试。"
    fi

    date +%s > "$root/last-check"
    latest=$(fetch --max-time 8 -I -o /dev/null -w '%{url_effective}' "$releases/latest")
    tag=${latest#"$releases/tag/"}
    [ "$latest" = "$releases/tag/$tag" ] && printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail "无法识别最新稳定版本"
    expected_version="nyx-llm ${tag#v}"
    if [ -x "$binary" ] && [ -x "$launcher" ] && [ "$("$binary" --version)" = "$expected_version" ]; then
        return
    fi

    stage=$root/download
    mkdir -p "$stage"
    trap 'rm -f "$stage/SHA256SUMS" "$stage/$asset" "$stage/install.sh"; rmdir "$stage" 2>/dev/null || :' EXIT
    trap 'exit 1' HUP INT TERM
    for file in SHA256SUMS "$asset" install.sh; do
        fetch --max-time 60 -o "$stage/$file" "$releases/download/$tag/$file"
    done
    check_sum "$asset"
    check_sum install.sh
    chmod 700 "$stage/$asset" "$stage/install.sh"
    [ "$("$stage/$asset" --version)" = "$expected_version" ] || fail "下载的程序版本与 $tag 不匹配"
    sh -n "$stage/install.sh"
    mv -f "$stage/$asset" "$binary"
    mv -f "$stage/install.sh" "$launcher"
    printf 'nyx-llm 已安装 %s\n' "$tag" >&2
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
        if [ "${1:-}" = self-update ]; then
            [ "$#" -eq 1 ] || fail "用法: nyx-llm self-update"
            exec sh "$launcher" --update
        fi
        if update_due; then
            sh "$launcher" --auto || printf '自动升级暂不可用，继续使用已安装版本。\n' >&2
        fi
        exec 9<"$root/update.lock"
        lock read
        exec "$binary" "$@"
    fi
    if [ "$0" = "$launcher" ]; then
        case ${1:-} in --auto) update auto ;; --update) update manual ;; *) fail "未知升级操作" ;; esac
        return
    fi
    [ "$#" -eq 0 ] || fail "用法: sh install.sh"
    if [ -e "$entry" ] || [ -L "$entry" ]; then
        [ -L "$entry" ] && [ "$(readlink "$entry")" = "$launcher" ] || fail "$entry 已有其他程序"
    fi
    update install
    mkdir -p "$HOME/.local/bin"
    if ! ln -s "$launcher" "$entry" 2>/dev/null; then
        [ -L "$entry" ] && [ "$(readlink "$entry")" = "$launcher" ] || fail "$entry 已被占用"
    fi
    case :${PATH:-}: in
        *:"$HOME/.local/bin":*) printf '运行 nyx-llm 打开终端界面。\n' ;;
        *) printf '运行 "%s" 打开终端界面。使用短命令可以执行 export PATH="$HOME/.local/bin:$PATH"。\n' "$entry" ;;
    esac
}

main "$@"
