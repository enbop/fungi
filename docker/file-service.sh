#!/usr/bin/env bash
# Download and apply one pinned component on a local Docker host.
set -euo pipefail
umask 077
cd "$(dirname "$0")"
die() { printf '%s\n' "$*" >&2; exit 1; }
usage() { die 'Usage: bash file-service.sh PROJECT browser|dav'; }
[[ $# == 2 && $1 =~ ^[a-z0-9][a-z0-9_-]*$ ]] || usage
[[ -t 0 && -t 1 ]] || die 'Use an interactive terminal.'
case "$2" in
    browser)
        recipe=filebrowser-lite repo=filebrowser-lite tag=lite-v0.4.0
        sha=2aa4f692f1e76fee1aba6f6dc028dce59c54b6bd64304d1729fb8d8c6f586ec5 ;;
    dav)
        recipe=webdav repo=webdav-wasi tag=v0.2.0
        sha=0a0c3487b3a9972012aaf47cd8c5ac6062297801cba7815e5bb01a572604004b ;;
    *) usage ;;
esac
url="https://github.com/enbop/$repo/releases/download/$tag/$recipe-wasi.wasm"
file=".$tag-$recipe-wasi.wasm"
manifest="/opt/fungi/recipes/$recipe.fungi.md"
cid=$(docker compose -p "$1" -f compose.yaml ps -q fungi)
[[ $cid =~ ^[0-9a-f]{64}$ ]] || die 'Expected one running node.'
tmp=$(mktemp -d /tmp/fungi-service.XXXXXXXX)
trap 'rm -rf -- "$tmp"' EXIT
docker cp "$cid:$manifest" "$tmp/recipe"
[[ -f $tmp/recipe && ! -L $tmp/recipe ]] &&
    grep -Fxq "    file: /home/nonroot/$file" "$tmp/recipe" || die 'Image and helper versions differ.'
apply=(fungi service apply "$2" "$manifest" --start)
local_id=$(docker exec "$cid" fungi info id)
[[ -n $local_id ]] || die 'Missing node ID.'
printf 'Local Peer ID: %s\n' "$local_id"
docker exec "$cid" "${apply[@]}" --dry-run
printf 'No application authentication. Full workspace read/write access.\n%s\n' "$url"
printf 'Type yes to download, install or replace, and start %s [no]: ' "$2"
IFS= read -r answer && [[ $answer == yes ]] || die 'Cancelled.'
curl -q --proto '=https' --proto-redir '=https' -fsSL --max-time 180 "$url" -o "$tmp/$file"
(cd "$tmp" && printf '%s  %s\n' "$sha" "$file" | sha256sum -c -)
chmod 0444 "$tmp/$file"
docker cp "$tmp/$file" "$cid:/home/nonroot/"
docker cp "$cid:/home/nonroot/$file" "$tmp/check"
[[ -f $tmp/check && ! -L $tmp/check ]] && cmp -s "$tmp/$file" "$tmp/check" || die 'Copy verification failed.'
docker exec -it "$cid" "${apply[@]}"
