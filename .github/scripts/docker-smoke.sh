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
cid=$(docker run -d --pull never --network none --read-only --cap-drop ALL \
    --security-opt no-new-privileges --tmpfs /home/nonroot:uid=65532,gid=65532,mode=0700 fungi-smoke:local)
trap 'docker rm -f "$cid" >/dev/null' EXIT
node() { docker exec "$cid" fungi "$@"; }
channel=stable
if [[ $VERSION == nightly ]]; then channel=nightly; fi
node info build --json | jq -e --arg channel "$channel" --arg version "${NIGHTLY_VERSION:-${VERSION#v}}" --arg commit "${REVISION:0:12}" '
    .version == $version and .channel == $channel and .commit == $commit'
for _ in {1..30}; do
    if id=$(node info id 2>/dev/null); then break; fi
    sleep 1
done
[[ $id =~ ^16Uiu2H[1-9A-HJ-NP-Za-km-z]{46}$ ]]
[[ $(node device trusted) == 'No trusted devices' ]]
[[ $(node service list) == 'No services found' ]]
