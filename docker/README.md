# Run a Fungi node

The example uses the planned `v0.8.1` image. Check that the tag is public
before pulling it. For a tag without an image, use the local build below.
For controller access, ID export or a host workspace, start with the
[Compose helper](#optional-first-start-on-linux). A first-time controller
grant requires a new volume.

```sh
docker run -d --name fungi --restart unless-stopped --user 65532:65532 --read-only --cap-drop ALL --security-opt no-new-privileges -v fungi_data:/home/nonroot -e FUNGI_LOG_STDIO=1 -e FUNGI_LOG_LEVEL=warn,fungi::commands::fungi_daemon=info ghcr.io/enbop/fungi:v0.8.1
```

Run `docker logs fungi` to see the public `Local Peer ID` on every start.
For Docker Hub, substitute `enbop/fungi:v0.8.1`. Choose one registry
and one startup method. A fresh node trusts no devices and runs no services.
There are no published ports. The management API stays on container loopback.

## Compose

Save [compose.yaml](compose.yaml) alone or copy it below. No clone, Dockerfile
or startup script is required. Use the optional first-start instructions
**before** creating the node if you want to grant a controller access.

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

The short commands assume no Compose file or project overrides. The helpers
use `-p fungi -f compose.yaml`. Keep the same project and volume. Never run
two nodes on the same volume.
If RPC is still starting, retry the ID check. The default v0.8.1 binary
uses TCP and QUIC for relays and lacks the WSS fallback on master. Devices
outside Docker's bridge may need a reachable relay if mDNS or direct
connections fail.

## Nightly on GHCR

For a development node, use [nightly.yaml](nightly.yaml) once the tag
is public. Keep Stable on its own volume. The Nightly service uses
`fungi-nightly_nightly-data`, `.fungi-nightly` and `FungiDev/workspace`.
The Stable helpers below use different paths and do not manage Nightly.

```sh
docker compose -f nightly.yaml pull
docker compose -f nightly.yaml up -d
docker compose -f nightly.yaml logs nightly
```

Repeat pull and up to follow the moving `ghcr.io/enbop/fungi:nightly` tag.
To pin a build, replace `:nightly` with `:nightly-<full-release-commit>`.
Nightly is available only on GHCR. There is no Docker Hub Nightly tag.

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

Save [Dockerfile](Dockerfile) and [.dockerignore](.dockerignore) beside
`compose.yaml`. Select a stable [release](https://github.com/enbop/fungi/releases)
and build for Linux amd64 or arm64. The build checks the archive against
its release SHA-256 file.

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

The helper accepts one default Fungi Secp256k1 ID. It shows both IDs and
the allowed paths. Type `yes` in the terminal only if this controller should
manage services and access those paths on this node until revoked. Trust is
one-way. Use one administrator during setup. The checks and grant are separate
operations. A declined prompt leaves an initialized node without the grant.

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

To share files, save [workspace.yaml](workspace.yaml) beside the Compose file
and create a dedicated directory with `mkdir -p Fungi/workspace`.
Grant the host mapping of container UID 65532 access to this directory and
new files. With user namespaces, check the mapping or configure a dedicated
shared group in [workspace.yaml](workspace.yaml). Keep the private `.fungi`
directory and `ID.txt` outside the mount.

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
persist.

## Optional file services

The image includes the [v0.9.1 recipes](https://github.com/enbop/fungi-service-recipes/releases/tag/v0.9.1)
for [File Browser Lite](https://github.com/enbop/filebrowser-lite/releases/tag/lite-v0.4.0)
and [WebDAV](https://github.com/enbop/webdav-wasi/releases/tag/v0.2.0), adapted
for local files. Neither WASM component ships in the image. Preview either offline.

```sh
docker compose -p fungi -f compose.yaml exec fungi fungi service apply browser /opt/fungi/recipes/filebrowser-lite.fungi.md --start --dry-run
docker compose -p fungi -f compose.yaml exec fungi fungi service apply dav /opt/fungi/recipes/webdav.fungi.md --start --dry-run
```

Both experimental services can read and write the entire workspace without
application authentication. They inherit container network access including
TCP, DNS and outbound HTTP/HTTPS. Keep the listeners on container loopback.

Save [file-service.sh](file-service.sh) next to `compose.yaml` on the Linux
host. Use the same project, install `curl` and choose **one** service.
The helper previews the permissions and
asks before downloading from GitHub. Type `yes` only if you accept the download,
permissions and any replacement of the named service.

```sh
bash file-service.sh fungi browser
# Or, for WebDAV
bash file-service.sh fungi dav
```

The helper checks the pinned SHA-256, copies the component into the private
data volume, checks the copy and runs `fungi service apply --start`. If the
download or checksum fails, no service is applied. Check the connection or
release and retry. If you decline a second prompt to replace an existing
service, the download stays cached. Check the result with
`docker compose -p fungi -f compose.yaml exec fungi fungi service list`.
Repeating the helper downloads again. Ordinary restarts reuse the volume
offline. This provides file access without automatic synchronization.

On a trusted controller, save this node with `fungi device add DEVICE NODE_PEER_ID`
if needed. Saving a device grants no reciprocal trust. Use
`fungi service connect browser@DEVICE` or `fungi service connect dav@DEVICE`.
Running services resume on restart. To stop one, use
`docker compose -p fungi -f compose.yaml exec fungi fungi service stop browser` or substitute `dav`.

## Upgrade

The `data` volume at `/home/nonroot` holds the private key, configuration and
service data in `.fungi`, plus downloaded components and the default workspace.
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
