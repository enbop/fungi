#!/usr/bin/env bash
set -euo pipefail
archive="oci-archive:$RUNNER_TEMP/fungi.tar"
skopeo inspect --raw "$archive" | jq -e '
    [.manifests[].platform | .os + "/" + .architecture] | sort == ["linux/amd64","linux/arm64"]'
for arch in amd64 arm64; do
    skopeo --override-arch "$arch" inspect --config "$archive" |
        jq -e --arg arch "$arch" --arg tag "$VERSION" --arg number "${NIGHTLY_NUMBER:-}" --arg revision "$REVISION" '
            .architecture == $arch and .config.User == "65532:65532" and
            (.config.Labels | .["org.opencontainers.image.version"] == $tag and
             ($tag != "nightly" or .["io.github.enbop.fungi.nightly"] == $number) and
             .["org.opencontainers.image.revision"] == $revision and
             .["org.opencontainers.image.source"] == "https://github.com/enbop/fungi")'
done

skopeo --override-arch amd64 copy "$archive" docker-daemon:fungi-smoke:local
volume=$(docker volume create)
cid=
cleanup() {
    if [[ -n $cid ]]; then docker rm -f "$cid" >/dev/null; fi
    docker volume rm "$volume" >/dev/null
}
trap cleanup EXIT
cid=$(docker run -d --pull never --network none --read-only --cap-drop ALL \
    --security-opt no-new-privileges -v "$volume:/home/nonroot" fungi-smoke:local)
node() { docker exec "$cid" fungi "$@"; }
ready() {
    for _ in {1..120}; do
        [[ $(docker inspect --format '{{.State.Status}}' "$cid") == running ]] || break
        if docker exec "$cid" /bin/busybox test ! -e /home/nonroot/.fungi-setup-pending &&
            node service inspect static-site 2>/dev/null | jq -e '.phase == "running"' >/dev/null; then
            return 0
        fi
        sleep 1
    done
    docker logs "$cid" >&2
    return 1
}
ready
channel=stable
if [[ $VERSION == nightly ]]; then channel=nightly; fi
node info build --json | jq -e --arg channel "$channel" --arg version "${NIGHTLY_VERSION:-${VERSION#v}}" --arg commit "${REVISION:0:12}" '
    .version == $version and .channel == $channel and .commit == $commit'
id=$(node info id)
[[ $id =~ ^16Uiu2H[1-9A-HJ-NP-Za-km-z]{46}$ ]]
[[ $(node device trusted) == 'No trusted devices' ]]
for service in filebrowser-lite webdav static-site; do
    node service inspect "$service" | jq -e '.phase == "running"'
done
node service stop webdav
node service remove filebrowser-lite --yes
docker restart "$cid" >/dev/null
ready
[[ $(node info id) == "$id" && $(node device trusted) == 'No trusted devices' ]]
node service inspect webdav | jq -e '.phase == "stopped"'
services=$(node service list)
[[ $services == *static-site* && $services != *filebrowser-lite* ]]
