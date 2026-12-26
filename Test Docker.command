#!/bin/sh
# Restore the caller's terminal before starting Docker.
set -eu
cd "$(dirname "$0")"
saved=$(stty -g)
trap 'stty "$saved"' EXIT
trap 'exit 1' HUP INT TERM
stty -echo -icanon min 1 time 0

choose() {
    choice=1
    while :; do
        index=0
        for label do
            index=$((index + 1))
            if [ "$index" = "$choice" ]; then
                printf '  \033[1;36m> %s\033[0m\n' "$label"
            else
                printf '    %s\n' "$label"
            fi
        done
        printf '\n  Up / Down   Enter to select   q to quit\n'
        key=$(dd bs=1 count=1 2>/dev/null)
        case "$key" in
            1|2|3) if [ "$key" -le "$#" ]; then choice=$key; fi ;;
            q|Q) exit 0 ;;
            '') return 0 ;;
            "$(printf '\033')")
                # Read the rest of a cursor key, with a short timeout for Esc alone.
                stty min 0 time 2
                arrow=$(dd bs=1 count=2 2>/dev/null)
                stty min 1 time 0
                case "$arrow" in
                    '[A'|'OA') choice=$(((choice + $# - 2) % $# + 1)) ;;
                    '[B'|'OB') choice=$((choice % $# + 1)) ;;
                    '') exit 0 ;;
                esac ;;
        esac
        printf '\033[%sA' "$(($# + 2))"
    done
}

printf '\n  Nyx LLM   /   Docker checks\n\n'
printf '  Each run starts empty. Options 2 and 3 use your Codex provider\n'
printf '  and may incur charges. No research is submitted.\n\n'
choose '1   Local NyxID only' '2   Codex reply' '3   Codex skill goal' 'q   Cancel'
case "$choice" in
    1) set -- ;;
    2) set -- --codex ;;
    3) set -- --skill-goal ;;
    4) exit 0 ;;
esac

# Only offer the system daemon when it is already the user's selected endpoint.
if [ "$(uname -s)" = Linux ] && [ -S /var/run/docker.sock ] && [ ! -w /var/run/docker.sock ] &&
    [ -x /usr/bin/docker ] && [ -x /usr/bin/sudo ] &&
    [ -z "${DOCKER_CONTEXT-}" ] && [ -z "${DOCKER_HOST-}" ] &&
    [ "$(docker context inspect --format '{{.Endpoints.docker.Host}}')" = unix:///var/run/docker.sock ]; then
    printf '\n  Docker needs access to /var/run/docker.sock.\n'
    printf '  Use only with a trusted checkout. This runs Compose as root.\n'
    printf '  Your current user reads the settings. No password prompts.\n\n'
    choose 'Cancel' 'Use passwordless sudo for Docker'
    [ "$choice" = 2 ] || exit 0
    set -- --sudo-docker "$@"
fi

stty "$saved"
trap - EXIT HUP INT TERM
exec sh scripts/docker-nyxid.sh "$@"
