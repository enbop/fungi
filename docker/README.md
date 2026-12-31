# Run a Fungi node with Docker Compose

Set `FUNGI_VERSION` in [`compose.yaml`](compose.yaml) to the stable
[release tag](https://github.com/enbop/fungi/releases) you want. Start the node
and check its device ID from this directory.

```sh
docker compose up -d --build
docker compose exec fungi fungi info id
```

If the node is still starting, retry the ID check in a few seconds.
Use `docker compose logs fungi` to check for startup errors.

The build checks the Linux amd64 or arm64 archive against the release's SHA-256
file. The node runs as a non-root user with a read-only root filesystem.
Compose publishes no ports. The management API stays on container loopback.
Devices outside Docker's bridge network may need a reachable relay if mDNS or
direct connections fail. The default release (v0.8.1) uses QUIC and TCP for
relays and lacks the WSS fallback available on master.

A fresh node trusts no devices and runs no services. Before granting a device
access, review `docker compose exec fungi fungi security show`. Trusted devices
can manage services and access allowed paths.

## Optional file access

The experimental WebDAV recipe provides on-demand file access. It does
not sync files automatically. Preview the recipe before enabling it.

```sh
docker compose exec fungi fungi service recipe show webdav
docker compose exec fungi fungi service apply files --recipe webdav --start --dry-run
```

WebDAV can read and write the entire Fungi workspace and has no application
authentication. Its WASI process inherits the container's network access,
including TCP and DNS. Keep the listener on container loopback. Only start
the service if you accept these permissions.

```sh
docker compose exec fungi fungi service apply files --recipe webdav --start
```

On a device this node already trusts, use `fungi service connect files@DEVICE`
with this node's saved device name. Fungi restarts WebDAV when the node starts
again. Stop it when finished with `docker compose exec fungi fungi service stop files`.

## Upgrade

The `data` volume at `/home/nonroot` holds the node's private key, configuration
and service data in `.fungi`, plus the files in `Fungi/workspace`. Stop the node
with `docker compose down` and back up the volume securely. **`down -v` deletes
the volume and identity.** Change `FUNGI_VERSION`, repeat the startup commands
with the same Compose project name and check that the device ID is unchanged.
