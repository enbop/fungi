# Run a Fungi node

The planned `v0.8.1` image starts File Browser Lite, WebDAV and Static Site
on a new volume. It publishes no ports and trusts no devices. Check that the
tag is public before pulling it or [build locally](#optional-local-build).
To pair a controller during setup, start with the
[Compose helper](#optional-first-start-on-linux).

```sh
docker run -d --name fungi --restart unless-stopped --user 65532:65532 --read-only --cap-drop ALL --security-opt no-new-privileges -v fungi_data:/home/nonroot -e FUNGI_LOG_STDIO=1 -e FUNGI_LOG_LEVEL=warn,fungi::commands::fungi_daemon=info ghcr.io/enbop/fungi:v0.8.1
```

Run `docker logs fungi` to see the public `Local Peer ID` on every start.
On a new volume, wait for `Fungi setup complete` before pairing or changing
services. For Docker Hub, substitute `enbop/fungi:v0.8.1`. Choose one registry
and one startup method. Both examples use the same `fungi_data` volume.

## Default services

The BusyBox entrypoint verifies the bundled WASI components and runs the
Fungi CLI to install and start them without downloading anything.

| Service | Container loopback port | Workspace access |
| --- | --- | --- |
| `filebrowser-lite` [lite-v0.4.1](https://github.com/enbop/filebrowser-lite/releases/tag/lite-v0.4.1) | 8082 | Read and write all files |
| `webdav` [v0.2.1](https://github.com/enbop/webdav-wasi/releases/tag/v0.2.1) | 8080 | Read and write all files |
| `static-site` [v0.1.0](https://github.com/enbop/static-site-wasi/releases/tag/v0.1.0) | 18474 | Serve `public/` via GET and HEAD |

**All three apps lack authentication.** Fungi requires a trusted controller
for remote access. Docker administrators and processes sharing the container's
network namespace can reach the listeners directly. Keep the management API
and apps on container loopback. The WASI runtime allows outbound networking.

Both file apps can change the site. Use only trusted writers. Setup adds
`index.html` and `style.css` from the release's `welcome.zip` only if
`workspace/public` is absent or empty. It preserves existing content, even
hidden files. It rejects symlinks along the site path and hard-linked target
files. An empty directory is replaced with one private to UID 65532.

Docker copies a pending marker into an empty named volume at `/home/nonroot`.
Keep volume copying enabled. A home bind mount, tmpfs or `volume-nocopy`
bypasses this step. Setup clears the marker after all three listeners start.
Existing volumes without the marker keep their files and service choices,
including services you stopped or removed.

If setup fails, check the logs. Partial changes persist. Stop the container
to pause automatic retries, fix the cause and restart with the same volume.
While the marker remains, setup reapplies all three services.

## Compose

Save [compose.yaml](compose.yaml) alone or copy it below. No clone, Dockerfile
or host script is required. The image runs as UID 65532.

```yaml
name: fungi
services:
  fungi:
    image: ghcr.io/enbop/fungi:v0.8.1
    restart: unless-stopped
    environment:
      FUNGI_LOG_STDIO: "1"
      FUNGI_LOG_LEVEL: "warn,fungi::commands::fungi_daemon=info"
    read_only: true
    cap_drop: [ALL]
    security_opt:
      - no-new-privileges:true
    volumes:
      - data:/home/nonroot

volumes:
  data:
```

```sh
docker compose up -d
docker compose logs fungi
docker compose exec fungi fungi info id
```

The examples assume the default project and file (`-p fungi -f compose.yaml`).
Never run two nodes on one volume. If RPC is still starting, retry the ID
check. The v0.8.1 binary uses TCP and QUIC for relays and lacks the WSS
fallback on master. Devices outside Docker's bridge may need a reachable
relay if mDNS or direct connections fail.

## Access and manage services

To pair after setup, verify the controller's full Peer ID independently
and save it on the node. For Compose, replace `docker exec -it fungi`
with `docker compose exec fungi`.

```sh
docker exec -it fungi fungi device add controller FULL_PEER_ID
docker exec -it fungi fungi device get FULL_PEER_ID
docker exec -it fungi fungi security show
```

To let this controller manage services and access the allowed paths,
run `docker exec -it fungi fungi device trust FULL_PEER_ID`. Check the ID
and answer explicitly in an interactive terminal. Type `yes` only for that
ID. Use `no` or Ctrl+C to cancel. Do not leave the answer blank or pipe input.
Verify the grant with `docker exec -it fungi fungi device trusted`.
Revoke with `docker exec -it fungi fungi device untrust FULL_PEER_ID`.
Restart the node to close existing connections.

On the trusted controller, save the node and open the site at the printed
local address. Substitute `filebrowser-lite` or `webdav` for the other apps.
Use a WebDAV client for WebDAV. Saving the node grants no reciprocal trust.

```sh
fungi device add server NODE_PEER_ID
fungi service connect static-site@server
```

To review running services, use `docker exec -it fungi fungi service list`.
To stop WebDAV, run `docker exec -it fungi fungi service stop webdav`.

## Nightly on GHCR

For a development node, use [nightly.yaml](nightly.yaml) once the tag
is public. Keep Stable on its own volume. The Nightly service uses
`fungi-nightly_nightly-data`, `.fungi-nightly` and `FungiDev/workspace`.
The Stable helper uses `.fungi` and `Fungi/workspace` and cannot manage Nightly.

```sh
docker compose -f nightly.yaml pull
docker compose -f nightly.yaml up -d
docker compose -f nightly.yaml logs nightly
```

Repeat pull and up to follow the moving `ghcr.io/enbop/fungi:nightly` tag.
To pin a build, replace `:nightly` with `:nightly-<full-release-commit>`.
The publisher targets GHCR only for Nightly.

To export just the public ID once, use Bash in a private directory.
This example refuses to replace an existing `FungiDev` directory.

```bash
(
  set -e
  umask 077
  id=$(docker compose -f nightly.yaml exec -T nightly fungi info id)
  [[ $id =~ ^16Uiu2H[1-9A-HJ-NP-Za-km-z]{46}$ ]]
  mkdir FungiDev
  printf '%s\n' "$id" > FungiDev/ID.txt
)
```

For optional host files, prepare a dedicated `FungiDev/workspace` with
the UID mapping described below. Keep `ID.txt` outside the mount. Use
`docker compose -f nightly.yaml -f nightly-workspace.yaml up -d` with
[the Nightly override](nightly-workspace.yaml) on every start, including
updates. The mount hides existing files until removed. Back up both
locations and review current grants and services before switching.

## Optional local build

From this repository's `docker/` directory, choose a stable
[release](https://github.com/enbop/fungi/releases) and build for Linux
amd64 or arm64. The build checks the archive against its release SHA-256 file.

```sh
docker build --build-arg FUNGI_VERSION=v0.8.1 -t fungi-local:v0.8.1 .
```

Change the Compose `image` to `fungi-local:v0.8.1` and use
`docker compose up -d --pull never`. For a first-start grant, skip that
command and the pull below. Run the helper with the local image instead.

## Optional first start on Linux

Save [start.sh](start.sh) next to `compose.yaml`. Use a local Docker daemon,
Bash, GNU coreutils, `grep` and `cmp`. The helper uses the v0.8.1 CLI. Replace
`FULL_PEER_ID` with the complete ID shown on the controlling device.
Verify it independently.

```sh
docker compose -p fungi -f compose.yaml pull fungi
bash start.sh fungi --export-id --trust-controller FULL_PEER_ID
```

The helper accepts one default Fungi Secp256k1 ID. It waits for setup,
then shows both IDs and the allowed paths. Type `yes` only to grant that
controller incoming access. Use one administrator during setup. The checks
and grant are separate operations. Declining leaves the node initialized.

The helper refuses `--trust-controller` for an existing container or data
volume. Omit it on subsequent starts. If setup fails, check the actual list.
Revocation blocks new access and persists with the volume. Review and stop
unwanted services, then restart the node to close existing connections.

```sh
docker compose -p fungi -f compose.yaml exec fungi fungi device trusted
docker compose -p fungi -f compose.yaml exec fungi fungi device untrust FULL_PEER_ID
docker compose -p fungi -f compose.yaml restart fungi
```

## Optional host files

`bash start.sh fungi --export-id` writes only the public ID to `Fungi/ID.txt`.
Export runs after startup. A different ID stops the export without replacing
the file or stopping the node. Verify the project and volume.
Keep the parent directory owned by you and writable only by you.

To share only `/home/nonroot/Fungi/workspace`, save [workspace.yaml](workspace.yaml)
beside the Compose file and create a dedicated directory with `mkdir -p Fungi/workspace`.
Grant the host mapping of container UID 65532 access to this directory and
new files. Limit writes to trusted users. With user namespaces, check the
mapping or configure a dedicated shared group in [workspace.yaml](workspace.yaml).
Keep the private `.fungi` directory and `ID.txt` outside the mount.

```sh
bash start.sh fungi --workspace --export-id
```

You can combine these flags with first-time controller setup. When `ID.txt`
exists, the helper checks it against the running node before mounting. For
a stopped container, resume its prior mounts with
`docker compose -p fungi -f compose.yaml start fungi`.
For a reviewed existing volume after `down`, restore the same mounts with
`docker compose -p fungi -f compose.yaml -f workspace.yaml up -d`. Verify the identity
and grants first. Repeat `--workspace` on each helper run to keep the mount.

Switching mounts hides the previous files without moving them. Removing the
mount reveals the original files. Stop active services, check trusted devices
and back up both locations before switching. Existing grants and service state
persist. Changing the workspace does not reinstall the welcome page.

## Upgrade

The `data` volume at `/home/nonroot` holds the private key, configuration and
service data in `.fungi`, plus the default workspace.
Stop the node and back up the volume securely. **`docker compose down -v`
deletes the identity.** Keep the same volume and mount selection.

- With Compose, change the pinned image tag first. Run `docker compose pull`
  and `docker compose up -d`. Include the workspace override if used.
- With `docker run`, stop and remove the container without deleting the
  volume, then repeat the command with the new tag and the same volume.
- For a local build, rebuild and select the matching new local tag.

Pulling an existing fixed tag does not select a new release. This project
publishes no moving `latest` tag in the stable image workflow. Verify the
ID is unchanged. Installed services are not automatically upgraded.

See [Publishing Docker images](PUBLISHING.md) for maintainer instructions.
