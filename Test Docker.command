#!/bin/sh
# A single terminal selection. Restore the caller's terminal before starting Docker.
set -eu
cd "$(dirname "$0")"
saved=$(stty -g)
trap 'stty "$saved"' EXIT
trap 'exit 1' HUP INT TERM
stty -echo -icanon min 1 time 0
printf '\n  Nyx LLM   /   Docker checks\n\n'
printf '  Each run starts empty. Options 2 and 3 use your Codex provider\n'
printf '  and may incur charges. No research is submitted.\n\n'
choice=1
while :; do
    index=0
    for label in '1   Local NyxID only' '2   Codex reply' '3   Codex skill goal' 'q   Cancel'; do
        index=$((index + 1))
        if [ "$index" = "$choice" ]; then
            printf '  \033[1;36m> %s\033[0m\n' "$label"
        else
            printf '    %s\n' "$label"
        fi
    done
    printf '\n  Up / Down   Enter to run   q to quit\n'
    key=$(dd bs=1 count=1 2>/dev/null)
    case "$key" in
        1|2|3) choice=$key ;;
        q|Q) exit 0 ;;
        '') break ;;
        "$(printf '\033')")
            # Read the rest of a cursor key, with a short timeout for Esc alone.
            stty min 0 time 2
            arrow=$(dd bs=1 count=2 2>/dev/null)
            stty min 1 time 0
            case "$arrow" in
                '[A'|'OA') choice=$(((choice + 2) % 4 + 1)) ;;
                '[B'|'OB') choice=$((choice % 4 + 1)) ;;
                '') exit 0 ;;
            esac ;;
    esac
    printf '\033[6A'
done
stty "$saved"
trap - EXIT HUP INT TERM
case "$choice" in
    1) exec sh scripts/docker-nyxid.sh ;;
    2) exec sh scripts/docker-nyxid.sh --codex ;;
    3) exec sh scripts/docker-nyxid.sh --skill-goal ;;
    4) exit 0 ;;
esac
