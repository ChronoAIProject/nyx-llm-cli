#!/bin/sh
set -eu
# Simulate a populated production home before the very first install.
mkdir -p "$HOME/.local/bin" "$HOME/.nyxid" "$HOME/.codex" "$HOME/.claude" "$HOME/.gemini/antigravity-cli"
for name in .local/bin/nyxid .local/bin/codex .local/bin/claude .local/bin/agy .nyxid/access_token .codex/config.toml .codex/auth.json .claude/settings.json .gemini/antigravity-cli/settings.json .bashrc .zshrc; do
    printf 'production sentinel for %s\n' "$name" > "$HOME/$name"
    sha256sum "$HOME/$name" >> /tmp/production-files.sha256
done
for tool in nyxid codex claude agy; do
    timeout 240 nyx-llm install "$tool"
    timeout 15 nyx-llm install "$tool"
    timeout 240 nyx-llm update "$tool"
    case "$tool" in nyxid) ;; *) NYX_VENDOR_TOOL="$tool" timeout 100 /opt/checks/vendor_journey --ignored --exact official_client_request --nocapture ;; esac
done
NYX_ACCEPTANCE_BIN=/usr/local/bin/nyx-llm timeout 150 /opt/checks/identity_journey --ignored --nocapture
sha256sum --check /tmp/production-files.sha256
