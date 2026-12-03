#!/bin/sh
set -eu
# Simulate a populated production home before the very first install.
mkdir -p "$HOME/.local/bin" "$HOME/.nyxid" "$HOME/.codex" "$HOME/.claude" "$HOME/.gemini/antigravity-cli"
for name in .nyxid/access_token .codex/config.toml .codex/auth.json .claude/settings.json .gemini/antigravity-cli/settings.json .bashrc .zshrc; do
    case "$name" in
        *.json) printf '{}\n' > "$HOME/$name" ;;
        .nyxid/access_token) printf 'fixture-access-token\n' > "$HOME/$name" ;;
        *) printf '# Existing %s\n' "$name" > "$HOME/$name" ;;
    esac
    sha256sum "$HOME/$name" >> /tmp/production-files.sha256
done
for tool in nyxid codex claude agy; do
    # A broken/non-executable entry can belong to another installer.
    blocker="$HOME/.local/bin/$tool"
    printf 'existing file for %s\n' "$tool" > "$blocker"
    if nyx-llm install "$tool"; then echo "overwrote $blocker" >&2; exit 1; fi
    test "$(cat "$blocker")" = "existing file for $tool"
    rm "$blocker"
    install_log=/tmp/nyx-tool-install.log
    if ! (
        if [ "$tool" = codex ]; then
            cd "$HOME"
            export CODEX_HOME=./.codex
        fi
        nyx-llm install "$tool"
    ) > "$install_log" 2>&1; then
        cat "$install_log" >&2
        exit 1
    fi
    cat "$install_log"
    if grep -F '.nyx-install-' "$install_log"; then
        echo "Installation displayed a temporary directory" >&2
        exit 1
    fi
    test -x "$HOME/.local/bin/$tool"
    timeout 15 nyx-llm install "$tool"
    nyx-llm update "$tool" --yes
    case "$tool" in
        nyxid) continue ;;
        codex)
            profile=/tmp/nyx-profile.toml
            printf '%s\n' '[mcp_servers.nyx-profile-readback]' 'command = "nyx-profile-marker"' > "$profile"
            set -- mcp get nyx-profile-readback --json
            marker=nyx-profile-marker
            ;;
        claude)
            profile=/tmp/nyx-profile.json
            printf '%s\n' '{"apiKeyHelper":"printf nyx-profile-fixture"}' > "$profile"
            set -- auth status
            marker=api_key_helper
            ;;
        agy)
            profile=/tmp/nyx-profile.json
            printf '%s\n' '{"modelProvider":"gemini","customModelsConfig":{"customModels":{"nyx-profile-readback":{"label":"Nyx Profile Readback","modelName":"gemini-api://models/profile-readback"}}}}' > "$profile"
            set -- models
            marker='Nyx Profile Readback'
            ;;
    esac
    nyx-llm profile import "$tool" smoke "$profile"
    session_log=/tmp/nyx-profile-stderr
    if ! version=$(timeout 20 nyx-llm profile run "$tool" smoke --version 2>"$session_log"); then
        cat "$session_log" >&2
        exit 1
    fi
    cat "$session_log" >&2
    if [ "$tool" = codex ] && grep -F 'could not create PATH aliases' "$session_log"; then
        exit 1
    fi
    printf '%s\n' "$version" | grep -Eq '[0-9]+\.[0-9]+\.[0-9]+'
    printf '%s profile launched: %s\n' "$tool" "$version"
    # Query the client's own interpretation of the settings. The global
    # sentinel files above contain none of these client-specific values.
    readback=/tmp/nyx-profile-readback
    if ! GEMINI_API_KEY=docker-fixture GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:1 \
        timeout 20 nyx-llm profile run "$tool" smoke "$@" > "$readback"; then
        cat "$readback" >&2
        exit 1
    fi
    if ! grep -F "$marker" "$readback"; then
        echo "$tool did not report the setting from the selected profile" >&2
        exit 1
    fi
    NYX_VENDOR_TOOL="$tool" timeout 100 /opt/checks/vendor_journey --ignored --exact official_client_request --nocapture
done
NYX_ACCEPTANCE_BIN=/usr/local/bin/nyx-llm timeout 150 /opt/checks/identity_journey --ignored --nocapture
sha256sum --check /tmp/production-files.sha256

# Existing PATH installations can come from NyxID's prefilled approval flow.
previous=$(mktemp -d)
archive="nyxid-cli-$(uname -m)-unknown-linux-gnu.tar.gz"
origin=https://github.com/ChronoAIProject/NyxID/releases/download/v0.71.0
(
    cd "$previous"
    curl -fsSLO "$origin/$archive"
    curl -fsSLO "$origin/$archive.sha256"
    sha256sum --check "$archive.sha256"
    tar xzf "$archive" --strip-components=1 --wildcards '*/nyxid'
)
NYX_ACCEPTANCE_NYXID_BIN="$previous/nyxid" NYX_ACCEPTANCE_BIN=/usr/local/bin/nyx-llm \
    timeout 150 /opt/checks/identity_journey --ignored --nocapture
