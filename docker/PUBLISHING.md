# Publishing Docker images

The [image check](../.github/workflows/docker-check.yml) builds one OCI index
for Linux amd64 and arm64 from a published Fungi release. It checks the release
checksums, archive digests and OCI labels, then runs an isolated amd64 smoke
test. Pull requests have read-only access and cannot publish.

The image includes three [default services](README.md#default-services)
and the Static Site welcome page. When updating a component, verify its
release and checksums and review the bundled permissions. Test setup on an
empty named volume and confirm an existing node keeps its service choices.
Pin the release checksum lists in [assets.sh](assets.sh). The image keeps
component licenses, notice archives, provenance and the corresponding
Debian source packages for BusyBox and flock under `/opt/fungi/licenses`.
Keep the Debian source versions and binary checksums in sync. The amd64
and arm64 packages must come from the same signed Debian release.

## One-time setup

1. Confirm the Docker Hub repository `enbop/fungi` exists and is public.
2. In GitHub **Settings → Environments**, create `docker-publish`. Allow only
   the protected `master` branch to deploy. Configure the environment variable
   `DOCKERHUB_USERNAME` as `enbop` and the environment secret `DOCKERHUB_TOKEN`.
   Use a required reviewer if appropriate.
3. For an organization, prefer an [organization token](https://docs.docker.com/security/access-tokens/organization-access-tokens/)
   with **Image Push** for just this repository. It includes pull access.
   For a personal account, use a [personal token](https://docs.docker.com/security/access-tokens/personal-access-tokens/)
   with **Repo Read & Write**. Neither needs delete or admin access.
4. Confirm the repository can publish the `fungi` package on GHCR with
   `GITHUB_TOKEN`. After the first push check **Package settings → Visibility**
   and make the package public before announcing anonymous pulls.
   Test both registries without credentials.

## Publish a stable release

Wait for the [owner-authorized release](../.github/workflows/release-comment.yml)
to complete successfully. Docker reuses its published Linux binaries without
compiling Core. It matches both architectures to the same first-attempt run,
comment, release notes and staged manifests. Missing or expired artifacts
stop the build. Publication rechecks the release and source run.
The initial `v0.8.1` release predates that workflow. Only
that version uses a pinned commit and archive hashes instead.

In **Actions → Publish Docker image → Run workflow**,
select the protected `master` branch and the exact tag, for example `v0.8.1`.
The tag commit must be on the branch's history. The OCI revision identifies
that release commit. The packaging comes from the selected master commit.
Only the version tag is published. No nightly or `latest` alias is updated.

The [publisher](../.github/workflows/docker-publish.yml) requires both logins.
It checks for conflicts in both registries before writing and compares each
remote index digest to the tested archive. The two writes are sequential.
If a job fails, inspect the run summary and both tags. Re-run the failed job
while its checked archive is available and master and the release are unchanged.
A matching tag is skipped. A different digest stops publication. Investigate
before any manual change. Avoid concurrent writes outside the workflow.

```sh
docker buildx imagetools inspect ghcr.io/enbop/fungi:v0.8.1
docker buildx imagetools inspect enbop/fungi:v0.8.1
```

The top-level digests must match the summary. Share a permalink to
[compose.yaml](compose.yaml) at the reviewed packaging commit. Users can
set the image tag in a local copy and run `docker compose config --quiet`.
Leave the twelve verified Core release assets unchanged.

## Publish the existing Nightly to GHCR

Wait for the [Nightly workflow](../.github/workflows/nightly-comment.yml)
to finish. On protected `master`, manually run **Publish Docker image** with
the exact input `nightly`. This uses the existing public release. It never
requests a new build of Core. The Nightly job uses GHCR only and has no
Docker Hub credentials or Stable publishing environment.

The Nightly Git tag can point at an older commit. The build checks the
completed release notes, source commit, successful run, publication record
and both staged Linux manifests. It verifies asset hashes, architectures
and embedded build markers. Missing or expired Actions artifacts
stop the build. Publication rechecks the source run and rejects pending
or changed releases.

The publisher first creates or verifies `ghcr.io/enbop/fungi:nightly-<full-sha>`.
It then updates `ghcr.io/enbop/fungi:nightly` only for a newer source run.
The fixed tag is never replaced, even if a rebuild of that commit differs.
Retry a partial publication only after checking both tags, the summary and
the current Nightly release. Keep a single writer for the moving tag.
