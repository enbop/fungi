#!/usr/bin/env bash
set -euo pipefail
die() { echo "::error::$*" >&2; exit 1; }
[[ $(gh api repos/enbop/fungi/git/ref/heads/master --jq .object.sha) == "$GITHUB_SHA" ]]
ghcr=ghcr.io/enbop/fungi
check_source() { python3 -I .github/scripts/docker-source.py "$RELEASE" "$REVISION"; }
check_source
if [[ $TAG == nightly ]]; then
    [[ $REVISION =~ ^[a-f0-9]{40}$ ]]
    targets=("$ghcr:nightly-$REVISION")
else
    [[ $TAG =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
    [[ $DOCKERHUB_USERNAME == enbop && -n $DOCKERHUB_TOKEN ]] ||
        die 'Set DOCKERHUB_USERNAME to enbop and supply DOCKERHUB_TOKEN. Neither image was pushed.'
    targets=("$ghcr:$TAG" "docker.io/enbop/fungi:$TAG")
fi

archive="oci-archive:$RUNNER_TEMP/checked/fungi.tar"
expected=$(skopeo inspect --raw "$archive" | sha256sum | cut -d' ' -f1)
echo "Expected $TAG index sha256:$expected" >> "$GITHUB_STEP_SUMMARY"
export REGISTRY_AUTH_FILE="$RUNNER_TEMP/registry-auth.json"
trap 'rm -f -- "$REGISTRY_AUTH_FILE"' EXIT
printf '%s' "$GH_TOKEN" | skopeo login ghcr.io -u "$GITHUB_ACTOR" --password-stdin
if [[ $TAG != nightly ]]; then
    printf '%s' "$DOCKERHUB_TOKEN" | skopeo login docker.io -u "$DOCKERHUB_USERNAME" --password-stdin
    unset DOCKERHUB_TOKEN
fi
unset GH_TOKEN

# Preflight every immutable destination before creating any missing tags.
remote_digest() {
    local error="$RUNNER_TEMP/inspect-error"
    if skopeo inspect --raw "docker://$1" > "$RUNNER_TEMP/manifest" 2>"$error"; then
        sha256sum "$RUNNER_TEMP/manifest" | cut -d' ' -f1
    elif grep -Eiq '(manifest|name)[_ ]unknown' "$error"; then
        echo missing
    else
        die "Cannot inspect $1. Check registry access before retrying."
    fi
}
for target in "${targets[@]}"; do
    found=$(remote_digest "$target")
    [[ $found == missing || $found == "$expected" ]] || die "Refusing to replace $target."
done
for target in "${targets[@]}"; do
    found=$(remote_digest "$target")
    if [[ $found == missing ]]; then
        check_source
        echo "Publishing $target. Verify tags before retrying a failed job." >> "$GITHUB_STEP_SUMMARY"
        skopeo copy --all --preserve-digests "$archive" "docker://$target"
    fi
    [[ $(remote_digest "$target") == "$expected" ]] || die "Digest mismatch for $target."
    echo "Verified $target at sha256:$expected" >> "$GITHUB_STEP_SUMMARY"
done

if [[ $TAG != nightly ]]; then check_source; exit 0; fi
# Only this alias moves. Serialize dispatches and refuse an older source run.
target="$ghcr:nightly"
previous=$(remote_digest "$target")
if [[ $previous != "$expected" ]]; then
    run_number() {
        skopeo --override-arch amd64 inspect --config "$1" | jq -er '
            .config.Labels | select(.["org.opencontainers.image.version"] == "nightly") |
            .["io.github.enbop.fungi.nightly"] | select(test("^[1-9][0-9]{0,17}$"))'
    }
    if [[ $previous != missing ]]; then
        old=$(run_number "docker://$ghcr@sha256:$previous")
        new=$(run_number "$archive")
        (( new > old )) || die 'Refusing to roll back Nightly.'
    fi
    check_source
    [[ $(remote_digest "$target") == "$previous" ]] || die 'Nightly tag changed.'
    skopeo copy --all --preserve-digests "$archive" "docker://$target"
fi
[[ $(remote_digest "$target") == "$expected" ]] || die 'Nightly digest mismatch.'
check_source
echo "Verified $target at sha256:$expected" >> "$GITHUB_STEP_SUMMARY"
