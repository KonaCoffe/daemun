<p align="center">
  <img src="docs/brand/banner.png" alt="Daemun — an SSH/SFTP server for Windows Server with its own accounts and home folder jails" width="100%">
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="Rust 2024" src="https://img.shields.io/badge/rust-2024-orange.svg?logo=rust">
  <img alt="Platform: Windows | Linux | macOS" src="https://img.shields.io/badge/platform-windows%20%7C%20linux%20%7C%20macos-lightgrey.svg">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#features">Features</a> ·
  <a href="docs/DESIGN.en.md">Design document</a> ·
  <a href="CONTRIBUTING.en.md">Contributing</a>
</p>

<p align="center">
  <a href="README.md">한국어</a> | <b>English</b>
</p>

**Daemun** (대문, "main gate") is a lightweight, self-hosted SSH/SFTP server written in Rust. It was built for Windows Server, and it also runs on Linux, macOS and Docker.
It runs on top of [russh](https://github.com/Eugeny/russh) and [russh-sftp](https://github.com/AspectUnk/russh-sftp).
It uses its own accounts instead of Windows accounts, jails each account inside its home folder, and runs as a single `.exe` with no runtime to install.
The name reads like the English word *daemon*, and it also means the main gate in front of a storehouse.

> [!NOTE]
> Download a zip from [Releases](https://github.com/KonaCoffe/daemun/releases) or build from source.

## Why Daemun?

- **Accounts that are not Windows accounts.** You don't have to create Windows users to open SFTP to a partner.
  Daemun keeps its own accounts with passwords stored as Argon2id, and sets a home folder and permissions per account.
- **Home folders that are real walls.** Paths are checked before they reach the disk. `..`, backslashes, drive letters, `:` streams,
  device names like `CON`, and symbolic links and junctions pointing outside the home are all rejected. Integration tests try each of these escapes.
- **SFTP only unless you allow more.** Shell and `exec` are open only to accounts given the `shell` right. Administrators use it to
  restart or update the service over SSH. Other accounts only handle files inside their own folders and get no command line.
  Port forwarding is always refused.
- **Small.** A single executable, web console included, is 19 MB, and uses about 10 MB of memory when idle. It needs no GPU, no desktop and no database,
  so it runs on Server Core too.
- **MIT licensed**, self-hosted. No sign-up, no telemetry, no outbound calls.

## Features

| | |
|---|---|
| **SFTP** | Upload, download, list, rename, delete, create folder. Per-request read size limit; rename never overwrites an existing file |
| **Accounts** | Own account file, Argon2id hashes, enable/disable, per-account permissions `r` `w` `d` `m` |
| **Home jail** | Every path is resolved inside the account's folder. Escapes through `..`, `\`, `C:`, `:stream` and `CON` are rejected |
| **Login defense** | SSH public keys per account and key-only login, password rules, unknown accounts take as long as wrong passwords, delay after each failure, attempt limit per connection, temporary block for addresses that fail often, concurrent connection limit, login time limit, limit on concurrent hashing |
| **Host key** | Creates an Ed25519 key on first run; `daemun hostkey` prints its SHA256 fingerprint |
| **Audit records** | Logins and file changes are logged under the `audit` target |
| **Windows service** | `daemun service install`, starts at boot, locks down data folder permissions |
| **Live administration** | The CLI talks directly to the running server. A new account can log in right away; list and disconnect sessions |
| **Port change** | Change the SFTP port while running without dropping connections |
| **Firewall** | A Windows Firewall rule bound to the `daemun.exe` process, not to a port. Only the port it is listening on is open, whichever that is. New installations let in only the internal network (private IP ranges) |
| **Web console** | An admin UI built into the executable. Gate, port, accounts, shared folders, agents, connected, records, logs, settings |
| **Languages** | The web console speaks Korean (default) and English. Put a language pack JSON in `<data folder>/i18n/` to add a language or change wording without rebuilding. The CLI and logs are in English |
| **Shared folders** | Attach a local or UNC folder at any path in an account (`/공용`, `/teams/a`) with its own permissions. Changes apply immediately, even to connected sessions |
| **Links and shortcuts** | Symbolic links, junctions and `.lnk` shortcuts are followed only when they point inside the account's folders; otherwise they show as broken links |
| **Quotas** | Per home folder and per shared folder |
| **Relay** | Attach remote FTP, FTPS and SFTP servers as shared folders. Passwords are encrypted with DPAPI; SFTP host keys are verified by you |
| **Remote status** | Shows connected, failed (with the reason) or awaiting key confirmation for each remote shared folder. A dead server fails fast instead of holding clients, and reconnects on its own |
| **Audit records** | Who did what and when (logins, file writes, deletes and renames, shell commands, admin actions). Kept as daily files and searchable on the web console's **Audit** page |
| **Server log** | What the server is doing right now. Filter by shared folder or account on the web console's **Server log** page or with `daemun log tail -f`. Temporarily raise the level to see even the FTP conversation (passwords masked) |
| **Retention** | Both records are pruned hourly by age and size. The server log is split into files of a set size. Change the limits while running from **Settings › Log retention** on the web or with `daemun log retention`, and prune right away with `daemun log prune` |
| **Self-update** | From an SSH session, `daemun service update <exe>` installs a new build, checks that it responds, and rolls back to the previous version and settings if it doesn't |
| **Admin shell** | `ssh` commands and an interactive shell (ConPTY) for accounts given the `shell` right. Runs as the service account |
| **Web terminal** | Off by default. When on, a shell in the browser for web console admins given the `terminal` right. Removing the right closes open terminals within seconds |
| **Agent** | Put `daemun-agent.exe` on a server behind NAT and it connects out to Daemun. Attach that server's folders as shared folders, get a shell with `ssh -J`, and update the agent |

## Quick start

You need Rust 1.89 or later and Node.js on Windows. Build the web console first, because the release build embeds it in the executable.

```powershell
git clone https://github.com/KonaCoffe/daemun.git
cd daemun
cd web; npm ci; npm run build; cd ..
cargo build --release

.\target\release\daemun.exe user add alice --home D:\sftp\alice   # asks for the password twice (10+ characters)
.\target\release\daemun.exe run                                    # listens on 0.0.0.0:2222
```

Then connect with an SFTP client such as WinSCP, FileZilla or the built-in Windows `sftp`.

```powershell
sftp -P 2222 alice@127.0.0.1
```

On first connect, the client shows the server's host key. Before accepting it, check that it matches the output of `daemun hostkey`.

The home folder must already exist before that account can log in. Stop the server with Ctrl+C.

## Installing as a service

Copy `daemun.exe` into a folder that only administrators can change, and install the service from there. In an elevated PowerShell:

```powershell
New-Item -ItemType Directory "C:\Program Files\Daemun" -Force
Copy-Item .\target\release\daemun.exe "C:\Program Files\Daemun"
cd "C:\Program Files\Daemun"
.\daemun.exe service install      # LocalSystem, starts at boot. Locks down %ProgramData%\Daemun permissions
.\daemun.exe service start
.\daemun.exe status
```

`install` refuses an exe in a folder other users can change (such as a Downloads folder), because the service runs that file with full
privileges. Manage it with `daemun service stop`, `restart` and `status`; `daemun service uninstall` removes only the service and keeps
settings, accounts and logs.

To type `daemun` from any console, including SSH commands, add that folder to the system PATH. The service sees the changed PATH
after the next reboot.

```powershell
$machine = [Environment]::GetEnvironmentVariable("Path", "Machine")
[Environment]::SetEnvironmentVariable("Path", "$machine;C:\Program Files\Daemun", "Machine")
```

### Installers (setup.exe, MSI)

Running the release's `daemun-<version>-x86_64-windows-setup.exe` does the above on screen. In Korean or English, it asks for the
SFTP port, the web console (port, and a TLS certificate and key when other computers may connect) and the addresses that
may connect, then installs. Setup creates no administrator: enter the one-time setup code from its last screen in the web console, and
choose the name and password there. It installs to `C:\Program Files\Daemun`, adds that folder to PATH, and registers and starts the
service. Run again, it offers an update that keeps the settings, a change of settings, or removal. Removal keeps
`%ProgramData%\Daemun` (settings, accounts, host keys, logs).

To install without screens, use the `.msi` of the same release.

```powershell
msiexec /i daemun-<version>-x86_64-windows.msi /qn DAEMUN_PORT=2222 DAEMUN_WEB=127.0.0.1:8022
daemun admin setup-code           # in a new elevated terminal; enter the code in the web console to create the first administrator
```

`DAEMUN_WEB` also takes `off`, and an address other than loopback needs `DAEMUN_WEB_CERT` and `DAEMUN_WEB_KEY` (PEM paths).
`DAEMUN_REMOTE` is who may connect (private IP ranges by default, `any` for everyone).
An existing `config.toml` changes only with `DAEMUN_UPDATE=1`. The details are in [docs/DESIGN.en.md §14.3](docs/DESIGN.en.md).

### Linux packages (deb, rpm)

```bash
sudo apt install ./daemun_<version>-1_amd64.deb     # or sudo dnf install ./daemun-<version>-1.x86_64.rpm
sudo -u daemun daemun admin setup-code              # one-time code for the first web console login
systemctl status daemun
```

The package creates the `daemun` account and `/var/lib/daemun` (`0700`), and enables and starts the service (SFTP 2222, web
console `127.0.0.1:8022`). An upgrade restarts it; removal keeps the data folder. The `daemun-agent` service is installed but
not enabled.

### Release zip

`packaging/scripts/package.sh` (Git Bash) builds `daemun-<version>-x86_64-windows.zip`. It contains `daemun.exe`,
`daemun-agent.exe`, the standalone clients `daemun-ssh.exe` and `daemun-sftp.exe`, `LICENSE` and `THIRDPARTY.md` (licenses for everything in the exe). Next to it,
`daemun-<version>-x86_64-windows.sha256` holds the SHA-256 of the zip and of each exe. The exes are not code-signed, so SmartScreen may warn on first run.
Compare `Get-FileHash daemun.exe` against the `.sha256` file. Version numbers and the release process are in [docs/DESIGN.en.md §14.1](docs/DESIGN.en.md).

### Standalone clients

On a PC without OpenSSH, use `daemun-ssh.exe` and `daemun-sftp.exe` from the zip. There is nothing to install, just one file to
copy, and they connect to ordinary SSH servers as well as to Daemun.

```powershell
.\daemun-ssh.exe -p 2222 admin@server                  # a shell (for an account with the shell right)
.\daemun-ssh.exe -p 2222 admin@server daemun status    # runs one command and ends with its exit code
.\daemun-sftp.exe -p 2222 alice@server                 # ls, cd, get, put … at sftp> (help)
.\daemun-sftp.exe -p 2222 -b jobs.txt alice@server     # the commands in a file, one by one, until one fails
```

On first connect they show the server's fingerprint and ask. If it matches the output of `daemun hostkey`, type `yes`. If the key
is a different one later, they refuse to connect. Options and commands are in [docs/DESIGN.en.md §27](docs/DESIGN.en.md).

## Accounts

```powershell
daemun user add bob --home D:\sftp\partners\bob --perm r   # read-only
daemun user passwd bob
daemun user disable bob
daemun user list
daemun user del bob
```

| Letter | Allows |
|---|---|
| `r` | Read files, list folders |
| `w` | Upload, overwrite |
| `d` | Delete, rename |
| `m` | Create folders |

Passwords are never taken as command arguments, so they don't end up in shell history. In scripts, pass them with `--password-stdin`.
They need at least 10 characters, mixing two or more of upper case, lower case, digits and symbols.

SSH public keys work too. Once a key is registered, password login can be turned off.

```powershell
daemun user key add bob C:\keys\bob.pub
daemun user set bob --key-only true
```

If the server is running, the CLI sends the change to the server and it takes effect immediately. If it is stopped, the CLI edits the files and the server reads them on its next start.

## Shared folders

```powershell
daemun share add public --path \\nas\share\public --quota 200GB
daemun user mount add bob /공용 public --perm r
daemun user mount set bob /공용 --path /자료실 --perm rw
daemun user mount import mounts.csv --dry-run   # user,path,share,sub,perm. UTF-8 or CP949 (Excel)
daemun user mount export > mounts.csv
daemun user set bob --quota 10GB            # home folder quota; 0 removes it
daemun share test public                    # whether the service can reach, list and write to it
daemun share status --watch                 # connected / failed (reason) / next attempt, on every change
daemun share reconnect nas                  # reconnect a remote shared folder now
daemun log level ftp=trace --for 30m        # log FTP commands and replies for 30 minutes
daemun log tail -f --share nas
daemun log usage                            # space used by audit records and server logs, and retention limits
daemun log prune server --keep-days 7       # prune now, keeping only the last 7 days
daemun log retention --log-max-mb 4096      # up to 4 GB for all server logs combined (applies immediately while running)

daemun share add nas --ftp 10.0.0.5 --user backup --password-stdin --opt encoding=cp949 < pw.txt
daemun share add box --sftp files.example.com --user sync --key-file id_ed25519
daemun share test box                       # shows the server's host key
daemun share trust box SHA256:...           # from now on, connect only with that key
daemun share set nas --opt passive_host=reply --opt max_connections=2
```

An account sees its home folder as `/` and each attached folder at its path. A permission needs both the account permission and the mount permission, so if you give
the mount `--perm r`, even a read-write account can't change that folder. Files can't be moved between folders, so the client copies them.
The service reaches network shares as the computer account (`DOMAIN\HOST$`), so grant that account access on the share side.

FTP, FTPS and SFTP servers are attached the same way. Stored passwords and keys are never shown again, and Daemun won't connect to an SFTP server
until you trust the host key that `share test` showed. Remote files open for either reading or writing only,
and FTP uploads are written sequentially from the start.

## Admin shell

```powershell
daemun user set ops --shell true
ssh ops@server "daemun service status"
ssh ops@server                              # cmd.exe on the console
```

Commands run as the service account (LocalSystem), in that account's home folder. So the `shell` right is effectively administrator (LocalSystem)
rights on this server. Give it only to people who may manage the server. Anything started in a session ends with the session. To restart the service over SSH,
use `daemun service restart`. It hands the restart to a process outside the session and the session disconnects; the result is written to
`logs\restart.log` in the data folder. Removing `shell` disconnects that account's sessions immediately. `ssh server command` passes output through
exactly as the console writes it, which is CP949 on Korean Windows. Opening with `ssh -t` gives a console that speaks UTF-8.

## Self-update

After uploading a new `daemun.exe` over SFTP:

```powershell
ssh ops@server "daemun service update C:\sftp\ops\daemun.exe --sha256 <hash>"
daemun service update --status      # after reconnecting: the result and the tail of logs\update.log
daemun service update --rollback    # back to the version before the last update
```

The account needs the `shell` right. You must pass `--sha256` when installing a new exe, because the service runs that file
as LocalSystem. Daemun copies the file into the install folder and checks the copy: that it is a Windows program for this
CPU, that `--version` prints `daemun X.Y.Z` higher than the current version, and that the hash matches.
It then backs up the settings to `backup\<timestamp>\` and restarts the service, which disconnects the session. If the new version doesn't
answer SSH and report its version within 30 seconds, the previous exe and settings are restored. Install the same or a lower version with `--allow-downgrade`.
Take the hash from the release's `.sha256` file. If `daemun` is not on the service's PATH, use the full path
`"C:\Program Files\Daemun\daemun.exe"`.

## Configuration

Data lives in `%ProgramData%\Daemun`. To use a different folder, pass `--data-dir <folder>` or set `DAEMUN_DATA_DIR`.

Before writing anything to this folder, Daemun locks it so that only SYSTEM and Administrators can open it. This applies to `daemun run`, to the `user`, `share`
and `admin` commands when the server is off, and to the first run. When run without administrator rights, it also lets that account open
the folder. If it finds files placed there by an account that is not an administrator, it doesn't trust them and stops.

| File | Contents |
|---|---|
| `config.toml` | Server settings. Created with defaults on first run |
| `users.toml` | Accounts, password hashes, home folders, permissions, mounts, home quotas |
| `shares.toml` | Shared folders and quotas |
| `usage.toml` | Last known usage of folders with quotas, so a restart doesn't wait for a recount |
| `hostkeys\ssh_host_ed25519_key` | Server host key |

```toml
[server]
listen_addr = "0.0.0.0"
port = 2222                 # override for one run with `daemun run --port 2299`
idle_timeout_secs = 900
max_connections = 512       # concurrent connections, 0 means unlimited
max_connections_per_ip = 32 # concurrent connections from one address
login_timeout_secs = 60     # disconnect if not logged in within this time

[auth]
max_attempts_per_conn = 3
max_failures_per_ip = 20    # addresses failing this many times within 10 minutes are blocked for a while, 0 turns it off
failure_window_secs = 600
hash_concurrency = 0        # 0 = half the number of CPU cores

[firewall]
manage = true
remote = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7,fe80::/10"   # who may connect; "any" lets everyone in
```

Logging follows `DAEMUN_LOG` (default `info,russh=warn`). To see only audit records, set it to `audit=info,warn`.

## Web console

`daemun.exe` serves the admin console itself at `127.0.0.1:8022`, so there is nothing extra to install on the server.
With no admin yet, the first page creates one. It takes the one-time code from `daemun admin setup-code` on the server.

The web terminal is off by default. Turn it on in Settings or with `daemun web terminal on`; only admins with the `terminal` right can use it,
and new admins do not have it.

A web console admin with the `server` right effectively holds server administrator (LocalSystem) rights. They can manage other admins and the firewall,
give accounts the `shell` right or an agent, and place home folders and local shared folders at any path on the server.
The `terminal` right includes this.
Admins without this right can't make these changes, and they can't change the password of, or re-enable, an account that has `shell` or an agent.
However, taking over an account with a broad home folder grants rights over that folder, so only create admins you trust.

<p align="center">
  <img src="docs/images/web-console.png" alt="Daemun web console gate page: gate illustration, port plaque, connected sessions, rejected logins, server information" width="820">
</p>

## Linux, macOS, Docker

The same source builds and passes its tests on Linux and macOS. The platform differences are:

| | Windows | Linux / macOS |
|---|---|---|
| Data folder | `%ProgramData%\Daemun` (locked with ACLs) | `/var/lib/daemun` · `/Library/Application Support/Daemun` (`0700`, refused if owned by another user) |
| CLI ↔ server | Named pipe `\\.\pipe\daemun-ctl` | `control.sock` in the data folder (`0600`, root and the server account only) |
| Remote share passwords | DPAPI | AES-256-GCM with `secret.key` (`0600`) in the data folder |
| Shell, web terminal | `cmd.exe` + ConPTY, job objects | `$SHELL` (or `/bin/sh`) + pty, own session and process group |
| Link jail | Symbolic links, junctions, `.lnk` | Symbolic links (checked against the handle opened with `O_PATH`/`O_SYMLINK`) |
| Service | `daemun service install` | systemd [`packaging/linux/daemun.service`](packaging/linux/daemun.service), launchd [`packaging/macos/`](packaging/macos) |
| Firewall rule, self-update | Supported | None (manage the firewall yourself; update with a new binary or a new image) |

```bash
cd web && npm ci && npm run build && cd ..
cargo build --release
./target/release/daemun --data-dir ./data user add alice --home /srv/sftp/alice
./target/release/daemun --data-dir ./data run
```

The Docker image is built with [`Dockerfile`](Dockerfile) and [`compose.yaml`](compose.yaml). Details are in
[`packaging/docker/README.en.md`](packaging/docker/README.en.md).

```bash
docker compose up -d --build
docker compose exec daemun mkdir -p /srv/sftp/alice
docker compose exec daemun daemun user add alice --home /srv/sftp/alice
```

## Project layout

| Path | Contents |
|---|---|
| [`crates/daemun-core`](crates/daemun-core) | Settings, accounts, permissions, path jail. No network code |
| [`crates/daemun-server`](crates/daemun-server) | SSH and SFTP handlers on russh, shared folders, audit records and integration tests |
| [`crates/daemun-web`](crates/daemun-web) | Web console API. Embeds and serves the SPA from [`web/`](web) |
| [`crates/daemun`](crates/daemun) | The `daemun` executable and CLI |
| [`crates/daemun-agent`](crates/daemun-agent) | The `daemun-agent` executable that runs on other servers |
| [`docs/DESIGN.en.md`](docs/DESIGN.en.md) | Full design document |
| [`docs/PERFORMANCE.en.md`](docs/PERFORMANCE.en.md) | How far one gateway goes, and what to choose beyond that |
| [`design/`](design/README.en.md) | Web console design system: colors, fonts, icons, illustrations |

## Contributing

Please read [CONTRIBUTING.en.md](CONTRIBUTING.en.md) before opening a PR. Report security issues privately as described in
[SECURITY.md](SECURITY.md).

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## License

[MIT](LICENSE).

<p align="center">
  <img src="docs/brand/mark.png" alt="" width="96"><br>
  <sub>The main gate in front of the storehouse.</sub>
</p>
