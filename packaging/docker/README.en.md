[한국어](README.md) | **English**

# Docker image

The root `Dockerfile` builds the web console into the executable and puts `daemun` and `daemun-agent`
into a Debian slim image. Inside the container it runs as the non-root `daemun` account (uid 10001).

```bash
docker build -t daemun .
docker run -d --name daemun -p 2222:2222 -p 8022:8022 \
  -v daemun-data:/var/lib/daemun -v daemun-sftp:/srv/sftp daemun
```

`docker compose up -d --build` does the same (`compose.yaml`).

## Creating accounts

```bash
docker exec daemun mkdir -p /srv/sftp/alice
docker exec -it daemun daemun user add alice --home /srv/sftp/alice
docker exec daemun daemun admin setup-code          # one-time code for the first web console login
docker exec daemun daemun hostkey                  # compare with the fingerprint your client shows
```

The CLI talks directly to the running server through `control.sock` in the data folder.

## What happens on first run

If there is no `config.toml`, the entrypoint (`packaging/docker/entrypoint.sh`) creates one.

| | |
|---|---|
| SFTP | `0.0.0.0:2222` |
| Web console | `0.0.0.0:8022`, HTTPS. If there is no certificate, a self-signed one is created in `/var/lib/daemun/tls/` |
| Firewall management | Off (a Windows-only feature) |

| Environment variable | Meaning |
|---|---|
| `DAEMUN_PORT` | SFTP port (default 2222) |
| `DAEMUN_WEB_PORT` | Web console port (default 8022) |
| `DAEMUN_WEB=0` | Turn off the web console |
| `DAEMUN_WEB_TLS_CERT`, `DAEMUN_WEB_TLS_KEY` | Paths to your own certificate (mount them as a volume) |
| `DAEMUN_WEB_HOSTNAME` | Name for the self-signed certificate |

An existing `config.toml` is left untouched. To change it, edit the file in the volume or use commands like `daemun port set`.

## Things to know

- The data folder must be owned by the container account (uid 10001). If you bind-mount a host folder,
  run `sudo chown -R 10001:10001 <folder>` first. If it belongs to another user, the server refuses to start.
- Remote shared folder passwords are encrypted with AES-256-GCM using `secret.key` (0600) in the data folder. If you
  lose this file, you have to enter the remote share passwords again. Back it up together with the volume.
- The shell for accounts with the `shell` right is `/bin/sh` inside the container and runs as the `daemun` account.
- Self-update (`daemun service update`) is for the Windows service only. Replace a container with a new image.
- PID 1 is the `tini` bundled in the image, so orphan processes left by shell sessions are reaped too. You don't need `--init`.
