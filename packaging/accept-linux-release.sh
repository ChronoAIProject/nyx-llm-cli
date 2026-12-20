#!/bin/sh
# Run inside a non-root, offline Linux container with the two release trees mounted.
set -eu
previous=${1:?previous release tag}
candidate=${2:?candidate release tag}
export FIXTURES=${3:?absolute path to release trees}
test "$(id -u)" != 0
case "$(uname -m)" in
    x86_64) asset=nyx-llm-linux-x86_64 ;;
    aarch64) asset=nyx-llm-linux-arm64 ;;
    *) exit 2 ;;
esac
for tag in "$previous" "$candidate"; do
    (cd "$FIXTURES/$tag" && sha256sum --check --ignore-missing SHA256SUMS && test -s "$asset" && test -s install.sh)
done
trial=$(mktemp -d)
trap 'rm -rf "$trial"' EXIT
mkdir "$trial/bin" "$trial/new user" "$trial/upgrading user"
# Route the production installer's HTTPS requests to the already assembled release bytes.
install -m 755 "$(dirname "$0")/../tests/test_install.py" "$trial/bin/curl"
export REQUESTS="$trial/requests"
cat > "$trial/bin/codex" <<'SH'
#!/bin/sh
set -eu
test "$1" = 'argument with spaces'
cmp "$CODEX_HOME/config.toml" "$EXPECTED_PROFILE"
printf 'session settings\n' > "$CODEX_HOME/config.toml"
SH
chmod 755 "$trial/bin/codex"
export PATH="$trial/bin:$PATH"
export EXPECTED_PROFILE="$trial/work.toml"
printf '# saved settings\n' > "$EXPECTED_PROFILE"
for first in "$candidate" "$previous"; do
    if [ "$first" = "$candidate" ]; then account="$trial/new user"; else account="$trial/upgrading user"; fi
    # The container's real HOME belongs to neither disposable installation.
    run() { env HOME="$account" LATEST="$latest" "$@"; }
    latest=$first
    run sh "$FIXTURES/$first/install.sh"
    entry="$account/.local/bin/nyx-llm"
    test "$(run "$entry" --version)" = "nyx-llm ${first#v}"
    mkdir -p "$account/.codex"
    printf '# original\n' > "$trial/original"
    cp "$trial/original" "$account/.codex/config.toml"
    run "$entry" profile backup codex personal
    latest=$candidate
    if [ "$first" = "$previous" ]; then
        case "$candidate" in
            *-rc.*) run sh "$FIXTURES/$candidate/install.sh" ;;
            *) run "$entry" update ;;
        esac
    fi
    test "$(run "$entry" --version)" = "nyx-llm ${candidate#v}"
    run "$entry" status | grep -F "$trial/bin/codex"
    run "$entry" profile import codex work "$EXPECTED_PROFILE"
    run "$entry" profile run codex work 'argument with spaces'
    cmp "$trial/original" "$account/.codex/config.toml"
    run "$entry" profile apply codex work --yes
    cmp "$EXPECTED_PROFILE" "$account/.codex/config.toml"
    run "$entry" profile restore codex personal --yes
    cmp "$trial/original" "$account/.codex/config.toml"
    case "$candidate" in
        *-rc.*)
            latest=$previous
            printf '1\n' > "$account/.local/share/nyx-llm-cli/native/last-check"
            test "$(run "$entry" --version)" = "nyx-llm ${candidate#v}"
            run "$entry" update
            test "$(run "$entry" --version)" = "nyx-llm ${previous#v}"
            ;;
    esac
done
printf '%s passed packaged fresh install and upgrade from %s on %s\n' "$candidate" "$previous" "$(uname -m)"
