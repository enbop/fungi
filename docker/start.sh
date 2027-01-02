#!/usr/bin/env bash
# Optional host helper. Pull or build the configured image first.
set -euo pipefail
export LC_ALL=C
umask 077
cd "$(dirname "$0")"

die() { printf '%s\n' "$*" >&2; exit 1; }
usage() { die 'Usage: bash start.sh PROJECT [--workspace] [--export-id] [--trust-controller PEER_ID]'; }
valid_id() { [[ $1 =~ ^16Uiu2H[1-9A-HJ-NP-Za-km-z]{46}$ ]]; }

[[ $# -gt 0 && $1 =~ ^[a-z0-9][a-z0-9_-]*$ ]] || usage
project=$1
shift
compose=(docker compose -p "$project" -f compose.yaml)
peer=
workspace=false
export_id=false
while (( $# )); do
    case "$1" in
        --workspace) workspace=true ;;
        --export-id) export_id=true ;;
        --trust-controller)
            [[ $# -gt 1 && -z $peer ]] && valid_id "$2" || usage
            peer=$2
            shift ;;
        *) usage ;;
    esac
    shift
done

if $workspace || $export_id; then
    [[ ! -L Fungi ]] || die 'Refusing a symlinked Fungi directory.'
    mkdir -p Fungi
    mode=$(stat -c %a Fungi)
    [[ -O Fungi ]] && (( (8#$mode & 022) == 0 )) ||
        die 'Fungi must be owned by you and writable only by you.'
fi
check_id_file() {
    local links mode
    [[ -f Fungi/ID.txt && ! -L Fungi/ID.txt && -O Fungi/ID.txt ]] || die 'Unsafe ID.txt.'
    links=$(stat -c %h Fungi/ID.txt)
    mode=$(stat -c %a Fungi/ID.txt)
    [[ $links == 1 ]] && (( (8#$mode & 022) == 0 )) && cmp -s Fungi/ID.txt <(printf '%s\n' "$1") ||
        die 'Unsafe or different ID.txt. Check the project and volume.'
}

if $workspace; then
    [[ -d Fungi/workspace && ! -L Fungi/workspace ]] || die 'Prepare a dedicated Fungi/workspace directory first.'
    # Do not expose the workspace before checking an existing identity hint.
    if [[ -e Fungi/ID.txt || -L Fungi/ID.txt ]]; then
        current=$("${compose[@]}" ps -q fungi)
        [[ $current =~ ^[0-9a-f]{64}$ ]] || die 'Existing ID.txt. Verify the running node before attaching files.'
        expected=$(docker exec "$current" fungi info id)
        valid_id "$expected" || die 'Invalid local ID.'
        check_id_file "$expected"
    fi
    compose+=(-f workspace.yaml)
fi

if [[ -n $peer ]]; then
    [[ -t 0 && -t 1 ]] || die 'Incoming control requires an interactive terminal.'
    existing=$("${compose[@]}" ps -a -q fungi)
    volume=$(docker volume ls --filter "name=^${project}_data$" --format '{{.Name}}')
    [[ -z $existing && -z $volume ]] || die 'Existing node or volume. Omit --trust-controller.'
    # Require a newly written identity, never a line from previous daemon logs.
    result=$("${compose[@]}" run --name "${project}-first-init" --rm -T --no-deps --pull never fungi init)
    grep -Fxq 'Key pair saved at /home/nonroot/.fungi/.keys/keypair' <<<"$result" ||
        die 'No new identity. Refusing first-start trust.'
fi

"${compose[@]}" up -d --no-build --pull never fungi
cid=$("${compose[@]}" ps -q fungi)
[[ $cid =~ ^[0-9a-f]{64}$ ]] || die 'Expected exactly one running node.'
node() { docker exec "$cid" fungi "$@"; }
for ((attempt=0; attempt<120; attempt++)); do
    if local_id=$(node info id 2>/dev/null) &&
        docker exec "$cid" /bin/busybox test ! -e /home/nonroot/.fungi-setup-pending; then break; fi
    sleep 1
done
[[ $attempt -lt 120 ]] && valid_id "$local_id" || die 'Setup or ID check failed. Inspect the container logs.'
printf 'Local Peer ID: %s\n' "$local_id"

if $export_id; then
    # Keep the public ID outside the writable workspace. Never replace a file.
    if [[ -e Fungi/ID.txt || -L Fungi/ID.txt ]]; then
        check_id_file "$local_id"
    else
        tmp=$(mktemp Fungi/.peer.XXXXXXXX)
        trap 'rm -f -- "$tmp"' EXIT
        printf '%s\n' "$local_id" > "$tmp"
        ln -T "$tmp" Fungi/ID.txt
        rm -f -- "$tmp"
        trap - EXIT
    fi
fi

[[ -n $peer ]] || exit 0
[[ $peer != "$local_id" ]] || die 'Refusing self-trust.'
snapshot() {
    local current devices trusted policy
    current=$(node info id) || return 1
    devices=$(node device list) || return 1
    trusted=$(node device trusted) || return 1
    policy=$(node security show) || return 1
    [[ $current == "$local_id" && $devices == 'No devices saved' &&
       $trusted == 'No trusted devices' && $policy == *allowed_host_paths:* ]] || return 1
    printf '%s\n' "$policy"
}
before=$(snapshot) || die 'Expected a fresh node with readable security settings.'
printf 'Incoming controller %s\n%s\n' "$peer" "$before"
printf 'Revoke new access with docker compose -p %s -f compose.yaml exec fungi fungi device untrust %s\n' "$project" "$peer"
printf 'Restart the node after revocation to close existing connections.\n'
printf 'This controller can manage services and access allowed paths. Type yes to grant access [no]: '
IFS= read -r answer && [[ $answer == yes ]] || die 'No grant requested. The node remains initialized.'
after=$(snapshot) || die 'Node state changed or could not be checked.'
[[ $before == "$after" ]] || die 'Security settings changed.'
node device add controller "$peer"
record=$(node device get "$peer")
[[ ${record%%$'\n'*} == "Device ID: $peer" ]] || die 'Saved ID mismatch.'
# Forward only the explicit answer just read. Never rely on the v0.8.1 prompt default.
status=0
docker exec -i "$cid" fungi device trust "$peer" <<<"$answer" || status=$?
trusted=$(node device trusted) || die 'Grant status unknown. Check device trusted before taking further action.'
if [[ $status != 0 && $trusted == "$peer - controller" ]]; then
    die 'The command failed, but the controller IS authorized. Revoke if unintended. Do not retry.'
fi
[[ $status == 0 && $trusted == "$peer - controller" ]] ||
    die 'Grant failed or could not be verified. Inspect device trusted and revoke if needed. Do not retry.'
printf 'Verified incoming controller %s on %s\n' "$peer" "$local_id"
