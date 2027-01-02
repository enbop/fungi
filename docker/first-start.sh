#!/bin/sh
# Called by BusyBox sh. Only the initial daemon start installs services.
set -eu
umask 077
bb=/bin/busybox
home=/home/nonroot
pending=$home/.fungi-setup-pending
die() { echo "Fungi setup: $*" >&2; exit 1; }

# Docker copies the pending directory only into a new, empty home volume.
if [ "$#" != 1 ] || [ "$1" != daemon ]; then
    exec fungi "$@"
fi
exec 9<"$home"
/bin/flock -n 9 || die 'Home volume is already in use.'
[ ! -L "$pending" ] || die 'Unexpected setup marker link.'
[ ! -e "$pending" ] || [ -d "$pending" ] || die "Invalid setup marker."
[ -d "$pending" ] || exec fungi "$@"
case $(fungi info build --json) in
    *'"channel":"stable"'*) root=$home/Fungi ;;
    *'"channel":"nightly"'*) root=$home/FungiDev ;;
    *) die 'Unknown build channel.' ;;
esac
workspace=$root/workspace

pid=
step='component verification'
cleanup() {
    if [ -n "$pid" ]; then
        "$bb" kill -TERM "$pid" 2>/dev/null || :
        wait "$pid" || :
    fi
    echo "Fungi setup incomplete at $step. Fix the cause and restart with the same volume." >&2
}
trap cleanup EXIT
trap 'exit 1' INT TERM
(cd /opt/fungi/components && "$bb" sha256sum -c /opt/fungi/SHA256SUMS)

step='welcome page'
for path in "$root" "$workspace" "$workspace/public"; do
    [ ! -L "$path" ] || die 'Workspace and public must be real directories.'
done
"$bb" mkdir -p "$workspace"
(
    cd -P "$workspace"
    [ "$(pwd -P)" = "$workspace" ] || die 'Unsafe workspace path.'
    if [ -e public ]; then
        [ -d public ] || die 'Expected a public directory.'
        for file in index.html style.css; do
            [ ! -L "public/$file" ] || die "Refusing a symlinked $file."
            if [ -e "public/$file" ]; then
                [ -f "public/$file" ] || die "Invalid $file."
                [ -r "public/$file" ] || die "Unreadable $file."
                [ "$("$bb" stat -c %h "public/$file")" = 1 ] || die "Refusing a hard-linked $file."
            fi
        done
        for child in public/* public/.[!.]* public/..?*; do
            if [ -e "$child" ] || [ -L "$child" ]; then exit 0; fi
        done
    fi
    # Publish the pair in one rename on the workspace filesystem.
    # A concurrent writer that populated public makes rename fail.
    stage=$("$bb" mktemp -d .welcome.XXXXXXXX)
    trap '"$bb" rm -f "$stage/style.css" "$stage/index.html"; "$bb" rmdir "$stage"' EXIT
    set -C
    for file in index.html style.css; do
        "$bb" cat "/opt/fungi/welcome/$file" > "$stage/$file"
    done
    "$bb" mv -T "$stage" public
    trap - EXIT
)

step='local daemon'
fungi daemon &
pid=$!
until_ready() {
    tries=0
    until "$@" >/dev/null 2>&1; do
        "$bb" kill -0 "$pid" || die "Daemon exited at $step."
        [ "$tries" -lt 60 ] || die "Timeout at $step."
        "$bb" sleep 1
        tries=$((tries + 1))
    done
}
until_ready fungi info id
[ "$(fungi device trusted)" = 'No trusted devices' ] || die 'First start requires an unpaired node.'
for step in static-site webdav filebrowser-lite; do
    fungi service apply "$step" "/opt/fungi/defaults/$step.fungi.md" --start --yes
done
# Check all three loopback listeners in one pass. Linux lists ports in hex.
all_listening() {
    site_up=0 dav_up=0 browser_up=0
    while read -r _ local_addr _ state _; do
        [ "$state" = 0A ] || continue
        case "$local_addr" in
            0100007F:482A) site_up=1 ;;    # 18474
            0100007F:1F90) dav_up=1 ;;     # 8080
            0100007F:1F92) browser_up=1 ;; # 8082
        esac
    done </proc/net/tcp
    [ "$site_up$dav_up$browser_up" = 111 ]
}
step='loopback listeners on 18474, 8080 and 8082'
until_ready all_listening
"$bb" rmdir "$pending"
echo 'Fungi setup complete. Static Site, WebDAV and File Browser Lite are running on loopback.'
trap - EXIT
trap '"$bb" kill -TERM "$pid" 2>/dev/null || :; wait "$pid"; exit $?' INT TERM
wait "$pid"
