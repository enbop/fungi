#!/usr/bin/env bash
set -euo pipefail
docker compose -f docker/compose.yaml -f docker/workspace.yaml config --quiet
docker compose -f docker/nightly.yaml -f docker/nightly-workspace.yaml config --quiet
bash -n docker/start.sh
sh -n docker/first-start.sh
sh -n docker/assets.sh
plan="$RUNNER_TEMP/source.json"
if [[ $GITHUB_EVENT_NAME == pull_request ]]; then
    image=$(docker compose -f docker/compose.yaml config --images)
    TAG=${image#ghcr.io/enbop/fungi:}
    [[ $image == "ghcr.io/enbop/fungi:$TAG" ]]
    TAG="$TAG" python3 -I .github/scripts/docker-source.py > "$plan"
fi
revision=$(jq -er .revision "$plan")
fingerprint=$(jq -er .fingerprint "$plan")
amd64=$(jq -er .amd64 "$plan")
arm64=$(jq -er .arm64 "$plan")
nightly_args=()
if [[ $TAG == nightly ]]; then
    number=$(jq -er .number "$plan")
    version=$(jq -er .version "$plan")
    nightly_args=(--build-arg "FUNGI_REVISION=$revision" --label "io.github.enbop.fungi.nightly=$number")
    printf 'NIGHTLY_VERSION=%s\nNIGHTLY_NUMBER=%s\n' "$version" "$number" >> "$GITHUB_ENV"
else
    [[ $(git rev-parse --verify "refs/tags/$TAG^{commit}") == "$revision" ]]
fi
git merge-base --is-ancestor "$revision" "$GITHUB_SHA"
epoch=$(git log -1 --format=%ct "$revision")

docker buildx create --driver docker-container --use \
    --driver-opt image=moby/buildkit@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c
docker buildx build --platform linux/amd64,linux/arm64 --provenance=false --sbom=false \
    "${nightly_args[@]}" --build-arg BUILDKIT_MULTI_PLATFORM=1 \
    --build-arg "SOURCE_DATE_EPOCH=$epoch" \
    --build-arg "FUNGI_VERSION=$TAG" --build-arg "AMD64_SHA256=$amd64" --build-arg "ARM64_SHA256=$arm64" \
    --label org.opencontainers.image.source=https://github.com/enbop/fungi \
    --label "org.opencontainers.image.version=$TAG" --label "org.opencontainers.image.revision=$revision" \
    --output "type=oci,rewrite-timestamp=true,dest=$RUNNER_TEMP/fungi.tar" docker
TAG="$TAG" python3 -I .github/scripts/docker-source.py "$fingerprint" "$revision"
printf 'revision=%s\nrelease=%s\n' "$revision" "$fingerprint" >> "$GITHUB_OUTPUT"
printf 'VERSION=%s\nREVISION=%s\n' "$TAG" "$revision" >> "$GITHUB_ENV"
