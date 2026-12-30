[한국어](DESIGN.md) | **English**

# Daemun — Design Document

> **Daemun** (대문) — the front gate to your goatgan.
> Lightweight self-hosted SSH/SFTP server for Windows Server
> Rust · russh + russh-sftp · own accounts · CPU only · MIT

---

## 1. Name

| Item | Value |
|---|---|
| Product name | **Daemun** — '대문' (daemun, the front gate into a house and its storehouse), which also reads as *daemon* in English. It carries both meanings: an SSH server you enter only after authentication, and a background service |
| Storehouse | `goatgan` (곳간, storehouse) — the store where files pile up; Daemun is the front gate to that store |
| Executable | A single `daemun.exe` (server + CLI + service + embedded web UI). `daemun-agent.exe` placed on other servers (§18), standalone clients `daemun-ssh.exe` and `daemun-sftp.exe` (§27) |
| Web admin UI | `http://127.0.0.1:8022/` (SPA, embedded in the executable) |
| Windows service name | `Daemun` (display name: `Daemun SSH/SFTP Server`) |
| Service account | `LocalSystem` only (no choice, §3) |
| SFTP accounts | Daemun's own accounts (`users.toml`). Managed separately, independent of Windows accounts and AD |
| Data path | `%ProgramData%\Daemun\` |
| Control pipe | `\\.\pipe\daemun-ctl` |
| Firewall rule group | `Daemun` |

Naming rule: romanize a Korean word as it sounds, so that an English word reads through it (goatgan ⊃ *goat*, daemun ≈ *daemon*).

---

## 2. Goals / Non-goals

### Goals
1. Runs as a **single executable** on Windows Server 2016 / 2019 / 2022 / 2025 (x86_64) (runs without installation, MSVC static CRT)
2. An **SFTP-centric** SSH server (russh + russh-sftp)
3. **Own accounts/passwords** — Daemun manages them separately, independent of Windows accounts and AD (it creates no Windows accounts); a virtual root (chroot) per user
4. Ways to run: **standalone (foreground)** and **Windows service**. Management through the **SPA web UI + CLI** (no separate GUI program)
5. **No GPU required** — the server side does no rendering and encryption uses only the CPU. The web UI opens in a browser on any PC, so the server needs neither a GPU nor a desktop environment (Server Core included)
6. **Runtime port change** (no session drops) + automatic integration with a **process (program) based Windows Firewall rule**
7. Lightweight: idle memory of a few tens of MB or less, no external runtime or DB
8. **Virtual folders** — mount multiple local and remote storage locations into a user's tree, **relay to remote FTP/FTPS/SFTP servers**, follow symbolic links, junctions and shortcuts, quotas for home and shared folders (§16)

### Non-goals
- Running a shell as a per-account Windows user (a shell is available only when the account has the `shell` right, and runs as the service account, §17)
- Port forwarding, X11, agent forwarding (the only exception is `ssh -J` to an agent, §18.5)
- Public key authentication for regular accounts (public keys are used only for agent connections)
- Automatically blocking IPs after failed SSH logins (§15.2)
- Windows account/AD integration, LDAP
- Clustering
- File browsing/upload through the web UI (the web UI is for administration only)
- **Accepting connections** over FTP, FTPS or WebDAV (SFTP is the only client-facing protocol. FTP is used only when Daemun connects to a remote server, §16)
- Connecting to SMB with separate credentials (§16.5)
- S3 and Azure Blob backends (not provided: `opendal` because of MSRV and exe size, a custom implementation because of the burden of signing, listing and multipart)

---

## 3. Overall structure

```
┌───────────────────────────── daemun.exe ─────────────────────────────┐
│                                                                      │
│   Service host (windows-service)  /  Foreground `daemun run`         │
│                          │                                           │
│   ┌──────────────────────▼──── Core Runtime ──────────────────────┐  │
│   │  ListenerManager ──▶ russh session ──▶ SshHandler             │  │
│   │    (hot swap)                            ├─ auth ─▶ UserStore │  │
│   │                                          └─ sftp ─▶ Mounts    │  │
│   │                     Backend: local · ftp(s) · sftp · agent   │  │
│   │  AdminService  (status / port / users / sessions / firewall)  │  │
│   │  ConfigStore · AuditLog · Firewall (COM)                      │  │
│   └──────────▲─────────────────────────────────────▲──────────────┘  │
│              │                                     │                 │
│   WebServer (axum)                       ControlServer               │
│   /api/v1 + SSE + embedded SPA           \\.\pipe\daemun-ctl         │
└──────────────▲─────────────────────────────────────▲─────────────────┘
               │ HTTP(S), default 127.0.0.1:8022     │ local, Administrators only
        Browser (SPA)                         `daemun` CLI subcommands
```

**Core principles**
- There is **one executable**. The web UI's static files (HTML/JS/CSS) are put inside `daemun.exe` at build time. No installation or external runtime (Node, IIS) is needed.
- Management features are implemented **in one place only, `AdminService`**. The web API (`/api/v1`) and the CLI pipe are thin adapters that call this service. That is why the web and the CLI can do mostly the same things.
- There is **a single writer** of the configuration and account files (the running server). The CLI edits the files directly only when the server is off (offline mode).
- The service account is **LocalSystem only**; §6 says why, and which privileges it gives up. SFTP accounts are not Windows accounts, so Daemun itself does per-account access control (home jail, `rwdm` rights), and path defense depends on the Vfs checks (§8.3).

---

## 4. Workspace layout

```
daemun/                       # repository root
├─ Cargo.toml                 # [workspace], the version lives here only (§14.1)
├─ LICENSE                    # MIT
├─ deny.toml                  # cargo-deny: license allow list
├─ .cargo/config.toml         # crt-static for msvc targets
├─ .github/workflows/ci.yml
├─ crates/
│  ├─ daemun-core/           # shared: config, users, shares, agents, remote options, vfs, ipc, firewall, acl, lnk, mountcsv, update
│  ├─ daemun-server/         # russh / russh-sftp handlers, ListenerManager, AdminService, ControlServer, fs, remote, shell, terminal
│  ├─ daemun-web/            # axum web server: /api/v1, SSE, WebSocket terminal, admin login, serves the embedded SPA
│  ├─ daemun/                # bin: daemun.exe (CLI + run + service + update)
│  ├─ daemun-agent/          # bin: daemun-agent.exe (§18)
│  └─ daemun-client/         # bin: daemun-ssh.exe, daemun-sftp.exe (§27)
├─ web/                      # SPA source (Svelte + Vite) → daemun-web embeds web/dist
└─ packaging/
   ├─ about.toml, about.hbs  # cargo-about notice templates
   ├─ notes/<tag>.md         # release notes
   └─ scripts/{package.sh, thirdparty.sh}
```

### Main dependencies

| Purpose | crate | Notes |
|---|---|---|
| SSH | `russh` | Server and client, crypto backend `ring` (no CMake/NASM needed for Windows builds) |
| SFTP | `russh-sftp` | Implements `server::Handler`; the client is used for remote SFTP relay |
| Async | `tokio` (rt-multi-thread, net, fs, sync, signal) | Worker threads = `min(core count, 8)` |
| Passwords | `argon2` | Argon2id, CPU only |
| Configuration | `serde`, `toml` | |
| Logging | `tracing`, `tracing-subscriber` | File writing split by date and size is implemented in-house (`retention.rs`) |
| Service | `windows-service` | SCM registration/control |
| Win32 / COM | `windows`, `windows-sys` | Firewall (INetFwPolicy2), file ACLs, pipe security descriptors, DPAPI, ConPTY |
| CLI | `clap` (derive), `rpassword` | |
| Web server | `axum` (with `ws`), `tower-http` | REST API + SSE + WebSocket |
| Static file embedding | `rust-embed` | Includes `web/dist` in the exe; unknown paths go to `index.html` (SPA routing) |
| TLS | `tokio-rustls`, `rustls-native-certs` | Web console TLS (PEM certificate and key specified), FTPS |
| FTP | `suppaftp` (`tokio-rustls-ring`), `encoding_rs` | Remote FTP/FTPS relay, name encoding |
| Web sessions | `cookie`, `rand` | In-memory server sessions, HttpOnly cookie |
| SPA | Svelte 5 + Vite (TypeScript), xterm.js | Build output a few tens of KB gzipped; the terminal is a separate chunk |
| Cancellation/lifetime | `tokio-util` (`CancellationToken`) | |

> **License**: the project is MIT. The russh family is Apache-2.0 and can be used together with an MIT project. `cargo-deny` enforces the allow list (MIT, Apache-2.0, BSD-2/3, ISC, Zlib, Unicode-3.0), and packaging generates third-party notices (§14).

---

## 5. CPU-only considerations

| Area | Decision |
|---|---|
| Ciphers | Priority: `chacha20-poly1305@openssh.com`, `aes256-gcm@openssh.com`, `aes*-ctr`. MAC is HMAC-SHA2. All computed on the CPU |
| Key exchange | `curve25519-sha256` only |
| Offered lists | The server, the SFTP relay and the agent all use `daemun_server::ALGORITHMS`. russh's default lists are not used, because they follow the features that crates in the same build turn on (the standalone clients, §27.3). `daemun-client/tests/server_offers.rs` guards the lists |
| Host key | A single Ed25519 key |
| Password hash | Argon2id `m=19 MiB, t=2, p=1` (OWASP recommended baseline). **The number of concurrent hash operations is limited by a semaphore** (default `core count / 2`) — so that a login flood does not eat all the CPU |
| File I/O | `tokio::fs` (blocking pool internally). Up to 256 KiB read per request; the maximum SFTP packet size is the russh-sftp default |
| Admin UI | Being a web UI, the server only sends JSON and static files. The connecting browser does the rendering, so the server needs neither a GPU nor a desktop environment |
| Threads | `worker_threads = min(core count, 8)` |

> Even on Server Core (an installation without a desktop) the web UI can be opened from a browser on another PC. Where the web UI is turned off (`[web].enabled = false`), management is done with the CLI.

---

## 6. Run modes and CLI

```text
daemun [--data-dir <DIR>] ...                         # data folder (or DAEMUN_DATA_DIR)
daemun run                [--port <PORT>]             # standalone (console, Ctrl+C to stop). --port applies to this run only
daemun service install|uninstall|start|stop|restart|status   # install registers as LocalSystem
daemun service update <exe> --sha256 <hex> [--allow-downgrade] | --rollback | --status   # §22

daemun status                                         # port, session count, gate, version, last update
daemun port get
daemun port set <PORT>    [--no-firewall]             # runtime port change + firewall check
daemun firewall set [--remote <LIST|any|private>] [--manage true|false]   # §10
daemun firewall sync|remove                           # match the rule to the current config (idempotent) / remove it
daemun gate open|close                                # §15.1

daemun user add <NAME>    --home <DIR> [--perm rwdm] [--quota <SIZE>] [--shell] [--key <FILE>] [--key-only] [--password-stdin]
daemun user set <NAME>    [--home ..] [--perm ..] [--quota ..] [--shell true|false] [--agents a,b] [--key-only true|false]
daemun user passwd|del|enable|disable <NAME>
daemun user key list|add|del <NAME> ...               # SSH public keys (§8.2)
daemun user list
daemun user mount list|add|set|del|import|export ...  # §16.11, §23

daemun share add|set|del|list|test|trust|status|reconnect ...   # §16.11, §20
daemun quota rescan
daemun log tail [-f] ... | daemun log level ...       # §21

daemun session list
daemun session kick <ID>

daemun admin setup-code                               # one-time code that makes the first administrator (§12.4)
daemun admin add <NAME>   [--server] [--terminal] [--password-stdin]   # web UI administrator account
daemun admin set <NAME>   [--server true|false] [--terminal true|false]
daemun admin passwd|del <NAME>
daemun admin list
daemun admin url                                      # print the web UI address
daemun web terminal       [on|off]                    # web terminal (§24, off by default)

daemun hostkey                                        # print the SHA256 fingerprint
daemun agent add|list|del|rekey|update ...            # §18
```

- Every management command first sends its request over the pipe to the running server. If there is no pipe (server off), it is handled in **offline mode**, editing the configuration files directly, and the command says so.
- Passwords are never taken as arguments (to avoid exposure in command history and process lists). Interactive input (`rpassword`) or `--password-stdin`.
- Commands that need administrator rights (`service *`, `port set`, `firewall *`, ACL grant of `user add --home`) check whether they run elevated, and if not, fail with a clear error.
- The web console cannot do two things: `run` and `service *` (they install, stop or replace the very service that serves the console), and `admin setup-code` (it proves the right to administer the server, so it is made only there). Everything else is in both the CLI and the console.

**Why the service account is LocalSystem**: all of the following together need an administrator-level account.
- Creating and changing the Windows Firewall rule at runtime (§10).
- Stopping the service itself and replacing the exe in `Program Files` (self-update, §22).
- Using any folder an administrator chooses as a home or shared folder. A virtual account (`NT SERVICE\Daemun`) would need the ACL of every such folder changed, and homes on servers already installed would stop opening.
- Reaching SMB shares as the computer account in a domain (§16.5).

So the account stays and its token shrinks. At startup the service (the agent too) **removes** the privileges it does not use from its token (`daemun-core/src/privileges.rs`; `SE_PRIVILEGE_REMOVED`, so they cannot be turned back on). Only `SeChangeNotify`, `SeCreateGlobal`, `SeCreateSymbolicLink`, `SeImpersonate` and `SeShutdown` stay; `SeDebug`, `SeLoadDriver`, `SeTcb`, `SeBackup`, `SeRestore`, `SeTakeOwnership` and the rest are gone. Shells, web terminals and the update helper inherit this token. If the removal fails, a warning is logged and the service still starts. **What remains**: LocalSystem still belongs to `Administrators` and can register or change services, so this limits damage; it is not a boundary that makes the `shell` or web terminal rights safe (§13).

---

## 7. Configuration and data

### 7.1 Directory
```
%ProgramData%\Daemun\
├─ config.toml
├─ users.toml                # SFTP users
├─ admins.toml               # web UI administrators (separate from SFTP users)
├─ shares.toml               # shared folders (local and remote); remote passwords encrypted with DPAPI (§16.2)
├─ agents.toml               # registered agents (§18.3)
├─ usage.toml                # quota usage cache (§16.10)
├─ hostkeys\ssh_host_ed25519_key
├─ logs\daemun.YYYY-MM-DD.log, daemun.YYYY-MM-DD.N.log, restart.log, update.log
├─ audit\audit-YYYY-MM-DD.jsonl   # audit records, one JSON per line, UTC date
├─ backup\<time>\            # configuration backup before self-update (§22)
└─ update\state.json         # self-update progress state (§22)
```
ACL: `SYSTEM`, `Administrators` full control / no access for anyone else (`D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`). Retention of log files and audit record files follows "Retention" below.

**Retention** (`daemun-server/src/retention.rs`): audit records are `audit/audit-YYYY-MM-DD.jsonl`, one file per UTC day. The server log starts as `logs/daemun.YYYY-MM-DD.log`, and when a file is about to exceed `log_file_max_mb`, writing continues in the same day's `daemun.YYYY-MM-DD.1.log`, `.2.log` …. A line (one event) is never split. After a restart, writing continues in today's last file. Only files of this name pattern are handled; `restart.log` and `update.log` are not touched.
- Automatic: when the server starts, hourly after that, and when the retention settings change, cleanup follows `[retention]`. First, files of days older than `*_days` are deleted (today's file is kept); then, if the combined size exceeds `*_max_mb`, files are deleted oldest first. The size rule keeps only the newest file (the one being written), so even if a lot piles up in a single day at debug level, today's earlier files are deleted first and the total stays within `log_max_mb`. 0 means no limit. An audit record `log-prune` (peer `retention`) is written only when something was actually deleted.
- Change at runtime: CLI `daemun log retention [--audit-days N] [--audit-max-mb N] [--log-days N] [--log-max-mb N] [--log-file-max-mb N]`, web `GET/PUT /api/v1/logs/retention` and **Settings › Log retention**. Saved to `config.toml`; file size follows the new rule from the next line, and cleanup immediately. If the server is stopped, the CLI only edits the file. `log_file_max_mb` cannot be larger than `log_max_mb`. Reducing retention can delete audit records, so on the web only server administrators (§12.4) can change it, and an audit record `retention-set` is written.
- The `target` and `detail` of an audit record entry are truncated at 4KB, and `action` at 128 bytes.
- Manual: CLI `daemun log usage`, `daemun log prune {audit|server} --keep-days N` (if the server is stopped, it handles the files directly), web `GET /api/v1/logs/storage`, `POST /api/v1/logs/prune {kind, keep_days}`, and the "Retention" area of the audit record and server log screens. `keep_days` is 1 or more (keeps N days including today). Deleting audit records erases traces, so on the web only server administrators (§12.4) can do it, and an audit record `log-prune` is always written to today's file.
- Query: the audit record query (`AuditLog::query`) reads the date files backward 64KB at a time and returns entries newest first, stopping when `limit` (default 500, max 5,000) is filled or when it meets an entry earlier than `from`. Memory is used only for the entries returned, and lines longer than 64KB are skipped without being read.

- The folder is locked **before writing by every path that writes anything into it**, not only at service installation (`acl::secure_data_dir`): `daemun run`, `user`, `share`, `port`, `firewall`, `admin` (editing files directly when there is no server), `hostkey`, service start, and the agent's `enroll`, `run` and service start. The folder is created if missing. `ProgramData` passes read and create rights down to `Users`, so writing before locking would let other users read the host key and account files.
- When elevated (or SYSTEM), the owner is changed to `Administrators`. When run without elevation, the owner is left as is and the running account is also given full control; otherwise it could not read its own folder. In that case, if the folder owner is neither the running account nor an administrator, it is refused (the owner can unlock it at any time).
- After locking, if there are files owned by anyone other than `SYSTEM`, `Administrators`, `TrustedInstaller` (and the running account if run without elevation), they are not trusted and it is refused. They could be accounts or host keys planted in advance by a non-administrator user. The service does not start in that case.
- An already locked folder (correct owner and same ACL) is passed after reading only the owner and ACL. That is why it is cheap to call on every command.

### 7.2 `config.toml`
```toml
[server]
listen_addr       = "0.0.0.0"
port              = 2222        # 22 easily conflicts with Windows built-in OpenSSH
idle_timeout_secs = 900         # 0 turns it off
max_connections        = 512    # concurrent connections (including before login), 0 means no limit
max_connections_per_ip = 32     # concurrent connections from one address, 0 means no limit
login_timeout_secs     = 60     # disconnect if not logged in within this time

[auth]
max_attempts_per_conn = 3       # wrong passwords one connection may send (§15.2)
max_failures_per_ip   = 20      # an address with this many failures within the window is refused until the window passes, 0 turns it off
failure_window_secs   = 600
hash_concurrency      = 0       # 0 = core count / 2

[firewall]
manage    = true
rule_name = "Daemun SSH"
remote    = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7,fe80::/10"   # private IP ranges by default; "any" lets everyone in (§10)

[web]
enabled  = true
listen   = "127.0.0.1:8022"     # local only by default. opening it externally needs tls_cert and tls_key, or allow_http
# tls_cert = 'C:\certs\web.pem'
# tls_key  = 'C:\certs\web.key'
allow_http = false              # true allows opening it externally over HTTP without a certificate (§12.4)
session_ttl_secs = 28800
terminal = false                # web terminal (§24)

[retention]                     # §7.1 retention. 0 means no limit
audit_days     = 365
audit_max_mb   = 4096           # all audit records
log_days       = 30
log_max_mb     = 2048           # all server logs
log_file_max_mb = 100           # one server log file. When exceeded, the same day's next file
```
Created with defaults on first run. The log level is set not in the configuration file but by the environment variable `DAEMUN_LOG` (default `info,russh=warn`) and by runtime change (§21).

### 7.3 `users.toml`
```toml
[[user]]
name      = "alice"
hash      = "$argon2id$v=19$m=19456,t=2,p=1$..."
home      = 'D:\sftp\alice'
perm      = "rwdm"        # r=read w=write d=delete/rename m=create directory
enabled   = true
shell     = true          # optional, §17
quota     = "10GB"        # optional, §16.10
agents    = ["srv01"]     # optional, §18.5
keys      = ["ssh-ed25519 AAAA... alice@pc"]   # optional, SSH public keys (§8.2)
key_only  = true          # optional, refuses the password

[[user.mount]]            # optional, §16.2
path  = "/공용"
share = "pub"
perm  = "r"
```
Writes are **atomic replacement: write to a temporary file, then rename**. The server holds it in memory as `RwLock<Arc<UserDb>>` and swaps it whole on change.

**Password rules** (SFTP accounts and web administrators, `users::validate_password`): at least 10 characters, at least two of upper case, lower case, digits and other characters, at least 5 different characters, and not containing the account name (when it has 3 or more characters). Checked only when a password is set; passwords already stored keep working. Regular changes are not forced.

---

## 8. SSH / SFTP layer

### 8.1 Connection flow
```
TCP accept ─▶ gate check (§15.1) ─▶ russh::server::run_stream
   ─▶ auth_password ─▶ (semaphore) Argon2id verification, or auth_publickey
   ─▶ channel_open_session ─▶ subsystem_request("sftp")
   ─▶ russh_sftp::server::run(channel.into_stream(), SftpHandler{ fs })
```

### 8.2 SSH handler
- `auth_password`: acquires the hash semaphore, then verifies with `spawn_blocking`. Nonexistent users are also verified against a dummy hash so that response times are equal (to avoid revealing whether an account exists). russh waits 1 second on every rejection (`auth_rejection_time`).
- `auth_publickey`: accepts the public keys registered on an account (`keys` in `users.toml`) and those of `agent:<name>` accounts (agent tunnel, §18). Only Ed25519, ECDSA (P-256/384/521) and RSA of 2048 bits or more can be registered, up to 64 per account. `authorized_keys` options (`command=` and so on) are not supported, so a line with options is refused. With `key_only` a password is refused exactly like a wrong one; it cannot be turned on without a key. Removing a key or turning `key_only` on ends the account's sessions.
- `subsystem_request("sftp")`: starts the SFTP handler with the authenticated account's mount table (`fs::UserFs`).
- Up to 4 MiB of requests on an SFTP channel are read ahead (`read_ahead.rs`). russh reads a connection in one loop, so if the request queue fills up while a reply waits for the client's window, the message that opens the window is never read and the transfer stalls. When the client sends EOF, the channel gets `exit-status` 0 and closes; without it OpenSSH's `scp` ends as failed.
- `shell_request` / `exec_request`: only accounts with the `shell` right (§17).
- No SSH keepalive is sent. If russh sent one even before authentication, an OpenSSH client waiting for a password would drop the connection. Dead connections are found with TCP keepalive (60 seconds).

### 8.3 Virtual file system (Vfs) — path jail
The only channel that turns an SFTP path (`/a/b.txt`) into a real path under the user's home. **The key is blocking every Windows-specific bypass path.**

| Check | Reason |
|---|---|
| Reject paths containing `\`; only `/` counts as a separator | A client mixing in Windows separators to bypass |
| Normalize `.`/`..` at the string level; cannot go above the root | Directory escape |
| Reject `:` in names | NTFS alternate data streams (`file:stream`), drive letters |
| Reject `CON, PRN, AUX, NUL, COM1-9, LPT1-9` (with extension too) | Device names |
| Reject a trailing `.` or space in names | Win32 silently strips them so they point to another file |
| Reject `\\?\`, `\\.\`, UNC, absolute drive paths | Path injection |
| Follow links, junctions and shortcuts, but **allow only when the final path is inside the user's mounts**; rights follow the target mount (§16.8) | Attacks that use a junction created in the home to point outside it |
| Re-check the final path with `GetFinalPathNameByHandleW` against the home prefix | Last line of defense for TOCTOU mitigation |
| Case-insensitive comparison | NTFS default behavior |

The server runs as LocalSystem and SFTP accounts are not Windows accounts, so OS ACLs on file access cannot tell accounts apart. **These checks are the only thing that keeps users from getting out of the local mount roots.** Path handling is split into two layers (§16.3–16.5): normalization and mount selection are common to all backends, and the Windows-specific checks in the table above (device names, `:`, reparse points, final path prefix) are applied by the local backend per mount root. The boundary of a remote backend is the remote account's rights (§16.6). Path escapes (`..`, `\`, drives, `:` streams, device names, links and junctions) are pinned down by integration tests.

### 8.4 Shell/exec only for accounts given the right
Own accounts are not Windows accounts. When a shell is opened, commands run **with the service account's rights**, which makes account separation meaningless. So shells and `exec` are refused by default and allowed only when an administrator gives the account the `shell` right. It is meant for server administration such as restarting services and checking status. Details in §17.

### 8.5 SFTP operation mapping
| SFTP | Implementation | Required right |
|---|---|---|
| open(read) / read / opendir / readdir / stat / lstat / fstat / realpath | Per-mount backend (§16.4) | r |
| open(write/create/trunc/append) / write / setstat(size, times) | `OpenOptions` for local, the backend for remote | w |
| remove / rmdir / rename | `remove_file`, `remove_dir`, `rename` (no overwrite) | d |
| mkdir | `create_dir` | m |
| readlink / lstat | Link target as a virtual path (§16.8) | r |
| symlink | Refused by default; a shared folder option allows it within the same mount only (§16.8) | w |

- Handle table: a limit of 256 per session.
- Permission bits (`permissions`): Windows has none, so files are shown as `0o644`/`0o444` based on the read-only attribute, directories as `0o755`, and links as `0o777`.
- Every write/delete/rename is recorded in the audit log (`user, ip, op, path, bytes, result`).

---

## 9. Runtime port change

### 9.1 ListenerManager
Instead of russh's `run_on_address`, Daemun runs **its own accept loop on a `TcpListener`** and hands the accepted stream to `russh::server::run_stream`. That way only the listener is replaced and existing sessions are kept. Each listener has its own accept loop, and handed-over connections run separately, so stopping a listener does not affect sessions.

```rust
impl ListenerManager {
    /// Step 1: bind the new port (if it fails, it ends here and nothing changes)
    pub async fn prepare(&self, port: u16) -> io::Result<SocketAddr>;
    /// Stop only accept on the old listener. Existing sessions are kept
    pub async fn commit(&self) -> Result<SocketAddr>;
    /// On failure: close the new listener and restore
    pub async fn abort(&self);
}
```

### 9.2 Two-phase switch order (`daemun port set 2022`)
```
Web UI / CLI ── PUT /api/v1/port {2022} or pipe SetPort ──▶ AdminService

AdminService (runs in order inside the server process)
1. bind 0.0.0.0:2022                 → if it fails (AddrInUse etc.), it ends here
   (listening on both 2222 and 2022)
2. Check that the firewall rule exists and matches (the rule is process-based, so the new port is already open)
3. Self-check the new port (connect to 127.0.0.1:2022 → receive the SSH banner. If the gate is closed, only check that the connection is accepted)
4. Save config.toml, stop accept on 2222
5. Check the firewall rule again (failures are only reported, not rolled back)

Progress is sent to the web UI at each step via SSE (`port_step` on `/api/v1/events`).
```
- If any of steps 2–4 fails, the new listener is closed and everything is restored. Saving comes first, so the old listener is still alive even if saving fails.
- **Already connected sessions are not dropped** (only accept on the old port stops).
- Sending the same request twice gives the same result (nothing happens if it equals the current port).
- With `--no-firewall` or `[firewall].manage = false`, steps 2 and 5 are skipped.
- If the bind fails with `WSAEACCES`, the user is told it may be a port range reserved by Hyper-V/WinNAT.

---

## 10. Windows Firewall integration (process-based)

### 10.1 Rule shape
Only one inbound allow rule is managed, specified by **program path + protocol** (plus the service SID in service mode). **No port is specified.** Other processes do not get opened even if they hold the same port; only the ports `daemun.exe` listens on are open. So changing the port needs no change to the rule, and the old port is effectively closed the moment listening stops. If the web admin screen is opened on a non-loopback address, that port is also allowed by this rule.

| Property | Value |
|---|---|
| Name | `Daemun SSH` (configurable) |
| Grouping | `Daemun` |
| ApplicationName | Full path of `daemun.exe` (`std::env::current_exe` → normalized) |
| ServiceName | `Daemun` in service mode (allowed only for this service SID) |
| Protocol | TCP (6) |
| LocalPorts | `*` (all ports: only ports the process listens on matter). Old rules that specify a port are widened to `*` on the next sync |
| RemoteAddresses | `[firewall].remote` (private IP ranges by default) |
| Direction / Action | Inbound / Allow |
| Profiles | All profiles |

### 10.2 Implementation
- COM API of the `windows` crate: `INetFwPolicy2` → `Rules()` → `INetFwRules::Item(name)`.
- **Idempotent sync**: if the rule exists, only its properties are adjusted; if not, it is created. If there are several rules with the same name, all are deleted and one is created anew.
- Ownership is decided by **`Grouping = Daemun`**, not by the rule name (a same-named rule created by the user is neither read nor changed).
- The rule is adjusted automatically at service start (including when the exe path has changed).
- Running standalone (`daemun run`) without administrator rights means no firewall rights. In that case the firewall steps are skipped and the web UI shows "`daemun firewall sync` must be run from an administrator PowerShell".
- In environments where Group Policy (GPO) ignores local rules, this is detected with `INetFwPolicy2::LocalPolicyModifyState` and a warning is shown.

- **Allowed addresses**: a new installation lets in only `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `fc00::/7` and `fe80::/10`. The rule is bound to the process, so it covers SFTP and the web console alike. Clients and agents (§18) outside these ranges cannot connect until their address is added. A `config.toml` from before 0.2.0 says `any`; it is kept so nobody is cut off, with a warning at startup and on the Port page.
- **Changing it**: `daemun firewall set`, `PUT /api/v1/firewall {remote?, manage?}`, the web **Port** page (server administrators only). It is saved and applied to the rule at once. The web refuses a value that would shut out the address the request came from (`firewall_shuts_you_out`). Setting `manage = false` deletes the rule Daemun made. Audit record `firewall-set`.
- On Linux, macOS and Docker Daemun does not manage a firewall, so this value has no effect there. Narrow the addresses with that environment's firewall.

```rust
pub trait Firewall {
    fn sync(&self, rule: &FirewallRule) -> Result<SyncOutcome>;   // Created | Updated | Unchanged
    fn remove(&self, name: &str) -> Result<()>;
    fn state(&self, rule: &FirewallRule) -> FirewallState;        // not managed / ok / mismatch / ignored by GPO / no rights
}
```

---

## 11. Control channel (IPC)

- `tokio::net::windows::named_pipe`, name `\\.\pipe\daemun-ctl`.
- **Security descriptor**: only `SYSTEM`, `Administrators` and the owner can connect (`D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)`). Remote connections are refused (`PIPE_REJECT_REMOTE_CLIENTS`).
- **Squatting prevention**: the server does not start if it cannot create the first instance (`FILE_FLAG_FIRST_PIPE_INSTANCE`). It is created before the SSH port. That happens when another Daemun is already running or another program has taken the name first.
- After connecting, the CLI finds the process that opened the pipe with `GetNamedPipeServerProcessId`, and sends a request only if that process's token is SYSTEM, a token with `Administrators` enabled (elevated), or the same account as the CLI. Otherwise it sends nothing and fails. This keeps a non-administrator user from taking the name first and receiving requests that carry passwords.
- Protocol: JSON, one response per request (`serde_json`).
- Requests (`daemun_core::ipc::Request`): `Status`, `UserList`, `UserAdd`, `UserUpdate`, `UserDel`, `SessionList`, `SessionKick`, `SetPort`, `FirewallSync`, `FirewallSet`, `WebTerminal`, `AdminList`, `AdminAdd`, `AdminUpdate`, `AdminDel`, `SetGate`, `ConfigReload`, `Audit`, `ShareList`, `ShareAdd`, `ShareUpdate`, `ShareDel`, `ShareTest`, `ShareTrust`, `ShareReconnect`, `UserMounts`, `QuotaRescan`, `MountImport`, `MountExport`, `LogSince`, `LogLevel`, agent management (§18) and update reports (§22).

Passwords travel in plaintext only inside the pipe (local only, administrators only), and the server hashes them as soon as it receives them.

---

## 12. Web admin UI (SPA)

### 12.1 Composition
- `daemun-web` crate: the axum router runs together inside the server process.
- `web/` (Svelte 5 + Vite + TypeScript) is built with `npm run build` → `web/dist`. `rust-embed` puts it into the exe at build time. No Node is needed at runtime.
- During development, the Vite dev server (5173) proxies `/api` and `/i18n` to `127.0.0.1:8022` (WebSocket included).
- Screen text is translated with the Korean source as the key. Language packs and error reason codes: §26.
- Routing is client-side (not hash, History API). The server returns `index.html` for unknown paths that are not `/api/*`.

### 12.2 API (`/api/v1`, JSON)
| Method | Path | Description |
|---|---|---|
| GET | `/auth/session` | Whether logged in, administrator name, `server` right, `terminal` (has the right and the web terminal is on) |
| POST | `/auth/login`, `/auth/logout` | Administrator login (Argon2id, failure count limit) |
| GET | `/status` | Port, session count, uptime, gate, host key fingerprint, firewall state, version |
| PUT | `/port` | Runtime port change (§9.2), progress via SSE |
| POST | `/auth/setup` | Create the first administrator with the setup code `{code, name, password}` (§12.4) |
| POST | `/auth/password` | Change one's own password `{current, password}` |
| GET/POST, PATCH/DELETE | `/admins`, `/admins/{name}` | Administrators (server administrators only, one's own password as `confirm` in the body) |
| POST | `/firewall/sync` | Re-match the firewall rule |
| PUT | `/firewall` | Allowed addresses and whether the rule is managed `{remote?, manage?}` (§10) |
| PUT | `/gate` | Open/close the gate `{open: bool}` (§15.1) |
| GET/POST | `/users` | SFTP user list / add |
| PATCH/DELETE | `/users/{name}` | Change password, keys, home, rights, enabled, shell, agents, quota / delete |
| PUT | `/users/{name}/mounts` | Replace all of an account's mounts (§16.11) |
| POST / GET | `/mounts/import`, `/mounts/export` | CSV import and export (§23) |
| GET/POST, PATCH/DELETE | `/shares`, `/shares/{name}` | Shared folders (§16.11) |
| POST | `/shares/{name}/test`, `/trust`, `/reconnect` | Connection check, trust host key or FTPS certificate (the fingerprint goes in `host_key` for both), reconnect |
| POST | `/quota/rescan` | Recount quota usage |
| GET/POST, DELETE, POST | `/agents`, `/agents/{name}`, `/agents/{name}/rekey` | Agents (§18) |
| POST | `/agent-update` | Agent update `{names, exe, sha256, allow_downgrade}`. `exe` is a path on this server (§18.7) |
| GET | `/sessions` | Connected sessions |
| DELETE | `/sessions/{id}` | Disconnect a session |
| GET | `/events` | SSE: session connect/close, login failure, port switch steps, gate, account and shared folder changes, remote and agent state |
| GET | `/audit` | Audit log query |
| GET | `/logs/stream` | Live log SSE (§21) |
| GET/PUT | `/logs/level` | Runtime log level |
| GET | `/terminal`, `/terminal/targets` | Web terminal WebSocket and target list (§24) |
| GET/PUT | `/web/terminal` | Turn the web terminal on or off `{on, confirm}` (§24) |

### 12.3 Screens
| Screen | Contents |
|---|---|
| Dashboard | Server state, open/close the gate, current port, session count, refused logins, firewall rule state (ok/mismatch/ignored by GPO) |
| Port | Port input + [Apply] → 5-step progress display / [Re-match firewall], allowed addresses, firewall management on or off |
| Users | List (name, home, rights, shell, keys, quota), add/edit/delete, SSH keys, reachable agents, mounts, CSV import |
| Shared folders | Add and edit local, FTP, SFTP and agent shared folders (basic/advanced), connection check, trust host key, state, reconnect |
| Agents | List and state, add and new token (shows the enroll command), delete, update (§18) |
| Sessions | Live list (SSE), [Disconnect] |
| Audit log | Period, user and action filters |
| Logs | Live log (§21) |
| Terminal | Web terminal (§24, only while it is on and with the `terminal` right) |
| Settings | SFTP address, gate, changing web console access (§12.4), the web terminal (§24) and log retention (§7.1), one's own password, administrators (§12.4), host key fingerprint (the rest is read-only. To change it, edit `config.toml` and restart) |

### 12.4 Web security
- The default listen address is **`127.0.0.1:8022`** (log in to the server over RDP and open it in a browser, or reach it through an SSH tunnel). If opened on a non-loopback address, **TLS is mandatory** (`tls_cert`, `tls_key` PEM files), and a configuration without TLS refuses to start.
- The only exception is `[web].allow_http = true` (default `false`), which opens a non-loopback address over HTTP without a certificate. The administrator password, session cookie and web terminal contents are then readable on the network, so use it only on a trusted internal network or behind a proxy that terminates TLS, and narrow the allowed addresses with `[firewall].remote`. A warning is logged at startup. With both a certificate and key the console uses HTTPS regardless of this value; with only one, or an unreadable one, it refuses to start rather than falling back to HTTP. setup.exe does not offer this choice.
- **Changing it at runtime**: the web settings page or `GET/PUT /api/v1/web` (`{listen, tls_cert, tls_key, allow_http}`) changes the address, port, certificate and HTTP permission. Only server administrators can do it, and it writes an audit record `web-set`. The new address is opened, saved to `config.toml`, and then the old one is closed. When the port stays the same, the old listener closes first. If any step fails, the console goes back to the old address and nothing is saved. The request is answered over the old connection. Live feeds and web terminals are disconnected. Logins are kept, but a switch between HTTP and HTTPS ends every session. The SFTP port cannot be used. Before opening over HTTP to the network, the page states the risk and asks for confirmation. The code is `Console` in `daemun-web/src/lib.rs`.
- Administrator accounts (`admins.toml`) are separate from SFTP users. There are three levels: **regular**, **server** (`server`: handing out the broad rights of §13, administrators, firewall and web access settings, agent updates, pruning audit records) and **terminal** (`terminal`: the web terminal, includes server). Before 0.2.0 there was only `terminal`, so whoever had it then is still a server administrator too.
- **First administrator**: setup does not create one; the first person in the console chooses the name and password. So that not just anyone who connects first becomes the administrator, it takes a one-time code that only an administrator of the server can make (`daemun admin setup-code`, 80 bits, 1 hour). setup.exe shows this code on its last screen. The data folder holds only the code's SHA-256 (`admin-setup.toml`). Once there is any administrator the code is useless, and wrong codes count as failed logins. An administrator made this way is a server administrator without the `terminal` right. For unattended installation use `daemun admin add --password-stdin`.
- **Confirming again**: adding, changing and deleting administrators and switching the web terminal take the requesting administrator's password once more, so an open browser or a stolen session alone cannot change administrators or turn on the web terminal. Nothing else asks again. In particular, a server administrator's session can still create an account with `shell` or update agents, so treat a stolen server administrator session as a compromised server. Nobody can delete themselves or take away their own `server` right, so the console always keeps a server administrator.
- Session cookie: random 256 bits, `HttpOnly`, `SameSite=Strict`, `Secure` under TLS. It is named `daemun_session` over HTTP and `daemun_session_tls` over HTTPS (an HTTP page cannot replace a `Secure` cookie left in the browser, so with one name nobody could log in after a switch from HTTPS to HTTP). Kept in server memory; expires after `session_ttl_secs`.
- A session remembers the administrator's password hash at login. If the administrator is deleted or the password changes, the session ends (the reason to change a password after a leak). The event and log streams (SSE) also recheck the session periodically, like an open terminal, and close if the session has ended.
- When listening on loopback, only requests whose `Host` is `localhost`, `127.0.0.1` or `[::1]` are accepted (421). This keeps a DNS rebinding page, which points an attacker's domain at 127.0.0.1, from talking to the console as if it were the same origin.
- CSRF: in addition to `SameSite=Strict`, requests that change state require the `X-Daemun-CSRF` header (the token received in the login response).
- Login failures: after 5 failures per IP, logins are not accepted for 10 minutes. Attempts are counted before the password check, so even guesses sent concurrently cannot exceed the limit.
- Response headers: a strict `Content-Security-Policy` (`default-src 'self'`, `frame-ancestors 'none'`, no `'unsafe-inline'`), `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`.
- Passwords are hashed as soon as the API receives them, and are never written to logs or audit records.

---

## 13. Security summary

| Threat | Countermeasure |
|---|---|
| Brute force | 3 wrong passwords per connection, 1 second delay per rejection, password rules (§7.3), key-only login (§8.2), addresses allowed by the firewall (§10), limit on concurrent hashing. Web login locks for 10 minutes after 5 failures per IP (§15.2) |
| Hijacking the first administrator | One-time setup code that can be made only on the server (§12.4) |
| Excess rights of the service account | Unused privileges removed from the token (§6) |
| Revealing whether an account exists | Nonexistent users are also verified against a dummy hash |
| Path escape | The Vfs checks (§8.3) are the only line of defense — escape attempts pinned down by integration tests |
| Privilege escalation through a shell | Shell/exec only for accounts with the `shell` right (off by default, audited, disconnected immediately when revoked), forwarding refused (§17) |
| Access through an agent | `direct-tcpip` only to registered agent names, per-account allow list. The agent's settings (exports, `--shell`) have the final say on the scope of the target server (§18.4–18.5) |
| Abuse of the management channel | Pipe ACL for administrators only, remote refused, first instance required, CLI checks the server process (§11) / web is loopback by default, TLS mandatory when exposed (except when `allow_http` says otherwise, §12.4), separate administrator accounts |
| Web attacks (CSRF, XSS, clickjacking) | SameSite=Strict + CSRF header, strict CSP, `X-Frame-Options: DENY`, `Origin` check for WebSocket |
| Theft of configuration files | Data folder ACL locked before writing in every run mode (§7.1), only hashes stored, remote secrets with DPAPI (§16.9) |
| Swapped update file | `service update` requires the release's SHA-256 (`--sha256`) and checks the copy in the install folder (§22) |
| Weak algorithms | No SHA-1 key exchange, CBC, or SHA-1 MAC (fixed list, §5) |
| Forged host key | Generated on first run; the fingerprint can be checked in the CLI/web UI |

**Same rights as an administrator**: all of the following are effectively server administrator (LocalSystem) rights. Give them only to people who may administer the server.
- SSH accounts with the `shell` right. Commands run as the service account (LocalSystem) (§17).
- Web console administrators with the `server` right (§12.4; `terminal` includes it and also opens a service account shell while the web terminal is on). Handing out rights as broad as the service's on the web requires this right: creating accounts (because they choose the home folder), changing home folders, turning on `shell`, granting agents (`ssh -J`), creating local shared folders and changing their paths, changing the password or keys of, or re-enabling, accounts that have `shell` or agents, administrators, firewall and web access settings, and agent updates. Without the right the answer is 403.
- Web console administrators without the `server` right cannot do the above, but they can change the password of an account with a broad home folder and gain rights as broad as that folder. Create administrators only for people you trust.

**What the audit records hold** (§7.1): logins and failures (password or key, with the key's fingerprint), file writes, deletes and renames, the `exec` command line and the start and end of shells and terminals (`shell-end` has the duration and exit code), console logins, failures and failed password confirmations, and every admin operation. For admin operations `detail` starts with `by <administrator>`, or `by command line` when done with the CLI. Account changes say what changed, never a password's value. **Commands typed inside an interactive shell are not recorded**: keystrokes contain passwords, and running a script inside the shell escapes such a record anyway. Where commands must be recorded, have people use `exec` instead of a shell, or turn on Windows' process creation auditing (4688).

---

## 14. Build / distribution

- Target: `x86_64-pc-windows-msvc`, `rustflags = ["-C", "target-feature=+crt-static"]` in `.cargo/config.toml` (the same for arm64 msvc) → no VC++ redistributable needed. The gnu cross build (`x86_64-pc-windows-gnu`) is for testing and imports only UCRT `api-ms-win-crt-*` and system DLLs.
- Release profile: `lto = "thin"`, `codegen-units = 1`, `strip = true`. `panic` is the default (`unwind`), so a panic in one session does not kill the whole server.
- Build order: `npm ci && npm run build` (web/) → `cargo build --release`. If `web/dist` is missing, `daemun-web`'s `build.rs` fails with an explanatory message.
- Distribution format: zip (portable: `daemun.exe`, `daemun-agent.exe`, `daemun-ssh.exe`, `daemun-sftp.exe`, LICENSE, THIRDPARTY.md) and a hash file, a Windows MSI and a setup.exe that carries it, Linux deb and rpm (§14.3).
- CI: a single GitHub Actions `ci.yml` (`windows-latest`). External actions are pinned by commit SHA with the tag written in a comment. `github.*` values such as tag names are not put directly into `run:` scripts but passed through `env:`. The checks (`cargo fmt --check`, `clippy -D warnings`, `cargo test`, `cargo deny check`, `svelte-check` and the npm license check) run only on PRs, and as little as they can. A PR into `develop` is checked on Ubuntu only; a PR into `release` on Windows, Ubuntu and macOS, plus the Docker image build. A PR into `main` and a back-merge from `main` were already checked on `release` and do not run again, and branch pushes run nothing. A PR that changes only docs (`*.md`, `docs/`, `design/`, `LICENSE`) runs nothing either, and a new push to the same PR cancels the older run. A `v*` tag only packages, with no checks, and creates a GitHub release **draft**. A manual run (`workflow_dispatch`) runs every check.
- Integration tests: the tests start the server on a random port and verify upload/download and path escape attempts (`..`, `\`, `:`, `CON`, junctions) with a russh client + russh-sftp client.

**License checks and notices**
- The graph in `deny.toml` considers only Windows targets (msvc and gnu x64, arm64). The only exception is `option-ext` (MPL-2.0): used only when rust-embed's proc-macro compiles, it does not end up in the exe. It still appears in the notices.
- All workspace crates are `publish = false`. Path dependencies have no version and so trip cargo-deny's `wildcards = "deny"`, but crates that are not published are exempt. New crates also need this for `cargo deny check` to pass.
- Rust-side notices are generated by cargo-about (`packaging/about.toml`, `about.hbs`). For dual-licensed crates, one license is picked from the allow list and only its text is included (MIT in most cases). Names in the template must be written with `{{{ }}}` so that `&quot;` does not appear.
- On the npm side, a Vite plugin (`web/scripts/bundled-packages.mjs`) records at build time the packages of the modules that actually went into the bundle in `web/build-info/npm-packages.json`, and `web/scripts/third-party.mjs` (`npm run licenses`) generates the notices and checks the allow list. So only **what is distributed** is checked; build tools are not. Files next to `src/**/LICENSE-<name>.txt` (subset fonts) are also included in the notices. OFL-1.1 was added only to the npm-side allow list, because of the fonts. Vite's LICENSE.md appends the licenses of tools Vite itself bundles, so that part is cut off.
- `THIRDPARTY.md`, which combines the two, is not committed to the repository; it is generated during packaging and put in the zip. It can also be generated separately with `packaging/scripts/thirdparty.sh [output]` (default `target/THIRDPARTY.md`).

**Packaging script** (`packaging/scripts/package.sh`, bash)
- The same script is used in CI (Git Bash on `windows-latest`) and for macOS cross builds. Order: version check → `npm ci && npm run build` → `cargo build --release --target <target>` → signing hook → notice generation → zip + hash file.
- The exes included are all workspace bin targets from `cargo metadata`, except `daemun-setup`, which carries the MSI (§14.3).
- For compression, whichever exists is used, in the order `zip` → `7z` → PowerShell `Compress-Archive`.
- The hash file is `daemun-<version>-<arch>-windows.sha256` so that targets do not collide, and holds the SHA-256 of the zip and each exe (the values to use with `service update --sha256`).

### 14.1 Version numbers and release procedure

Self-update (§22) only accepts versions higher than the current one. So versions must not repeat across builds.

- The version lives in one place, `[workspace.package] version` in the root `Cargo.toml`. All crates and bins (including `daemun-agent`) use the same number. The version in `web/package.json` is not used.
- Release versions are `X.Y.Z` (no pre-release). Before 1.0, bump `Y` when features go in, and `Z` for fixes only. A release that changes the configuration file format bumps `Y` and says so in the release notes.
- The commit right after a release bumps to the next patch's `-dev` (`0.1.0` release → `0.1.1-dev`). In semver order `0.1.0 < 0.1.1-dev < 0.1.1 < 0.2.0`, so a development build can be updated over the last release, and the next release can be updated over a development build. If the next release bumps `Y`, the number is also fixed when `-dev` is dropped.
- Two development builds with the same `-dev` number have no order between them. Updating between them uses `--allow-downgrade`.
- Branches: `develop` is development (the default branch), `release` prepares a release, and `main` is what was released. A feature gets a `feature/<name>` branch from `develop` and a PR back into `develop`. A release comes in with a `develop` → `release` PR; the version, notes and fixes are finished on `release`, then a `release` → `main` PR is merged and the commit on `main` is tagged. Fixes made on `release` go back with a `release` → `develop` PR. `main` and `release` change only through PRs, and all three branches refuse deletion and force-push.
- Procedure (on `release`): ① change the `Cargo.toml` version to `X.Y.Z` and run `cargo update -w` (Cargo.lock), commit `Release vX.Y.Z` ② merge the `release` → `main` PR and tag the commit on `main` `vX.Y.Z` ③ CI checks, packages and creates a GitHub release **draft** (body from `packaging/notes/vX.Y.Z.md`; if missing, GitHub builds it from the commits. Commit the notes before tagging) ④ a person reviews and publishes ⑤ the next commit on `develop` sets `X.Y.(Z+1)-dev`.
- `package.sh --tag` checks that the tag equals `v<version>`, that the version has no pre-release, and that the working tree is clean. Run without `--tag`, it is a trial build.

### 14.2 Code signing

- There is no code signing certificate, so releases go out unsigned, and Windows SmartScreen may warn on first run.
- `package.sh` has a signing hook: if `DAEMUN_SIGN_CMD` is given a command that signs one file (the last argument is the exe path), files are signed before the hashes are computed. For example: `signtool sign /fd SHA256 /tr <timestamp URL> /td SHA256 /f cert.pfx /p ...`, or Azure Trusted Signing. If empty, nothing is signed and the script says so. If the signing command fails, the script stops.
- Self-update does not check Authenticode signatures.
- Release builds of `daemun.exe`, `daemun-agent.exe` and setup.exe carry version information (product name, description, version, copyright) and an icon. The values are in `[package.metadata.winresource]` of each crate's `Cargo.toml`, the icon is `docs/brand/daemun.ico`, and `build.rs` embeds them with `winresource`. This needs a resource compiler (`rc.exe` from MSVC, `windres` for gnu cross-builds), so debug builds go without. It does not replace signing.

### 14.3 Installers and packages

| Target | Format | Tool | What it does |
|---|---|---|---|
| Windows | `setup.exe` | `crates/daemun-setup` (egui, drawn on the CPU) | Asks for the settings in Korean (default) or English, runs the MSI it carries quietly, then shows the code for the first web console login |
| Windows | `.msi` | `cargo-wix` (WiX v3), `crates/daemun/wix/main.wxs` | Installs to Program Files, registers and starts the service. Uninstall removes the service and Daemun's firewall rules and keeps the data folder |
| Debian/Ubuntu | `.deb` | `cargo-deb` | `daemun` and `daemun-agent` accounts and data folders; enables and starts `daemun` on install, restarts it on upgrade |
| RHEL/Rocky/Fedora | `.rpm` | `cargo-generate-rpm` | The same |
| All | zip | `package.sh` | Portable as before. Register with `daemun service install` yourself. The standalone clients (§27) are only here |

```
crates/daemun/wix/main.wxs          the MSI
crates/daemun/src/installer.rs      hidden command `daemun install-config`: the MSI calls it to write config.toml
crates/daemun/src/packaging_tests.rs tests that the package files match the code
crates/daemun-setup/                setup.exe (Windows-only code; elsewhere a main that only explains)
packaging/linux/package/*.service   units for the packages (made from packaging/linux/*.service)
packaging/debian/{postinst,postrm}  accounts, data folders. cargo-deb puts the systemd handling at #DEBHELPER#
packaging/rpm/*.sh                  %post (accounts, folders, enable and start on install), %preun (stop, disable), %postun (restart on upgrade)
packaging/scripts/installer.sh      builds the msi and setup.exe after package.sh
```

**Build**

```bash
# Windows (Git Bash). Needs cargo-wix and WiX Toolset v3 (the 3.14.1 binaries zip; WIX is the folder whose bin\ holds candle.exe).
cargo install cargo-wix --version 0.3.9 --locked
packaging/scripts/package.sh            # zip, signing hook (§14.2)
packaging/scripts/installer.sh          # dist/daemun-<version>-<arch>-windows.msi, ...-setup.exe, adds hashes

# By hand: the msi only, or a setup.exe carrying an MSI
cargo wix -p daemun --no-build --target x86_64-pc-windows-msvc
DAEMUN_MSI=<path to the msi> cargo build --release -p daemun-setup --target x86_64-pc-windows-msvc

# deb / rpm: on Linux, on the oldest distribution (glibc) to support.
cargo install cargo-deb cargo-generate-rpm
(cd web && npm ci && npm run build)
cargo build --release --locked -p daemun -p daemun-agent
cargo deb -p daemun --no-build              # target/debian/daemun_<version>-1_<arch>.deb
cargo generate-rpm -p crates/daemun         # target/generate-rpm/daemun-<version>-1.<arch>.rpm
```

- A setup.exe built without `DAEMUN_MSI` shows its screens but installs nothing. Only a build that carries an MSI asks for administrator rights in its manifest. A debug build opens or captures one screen with `DAEMUN_SETUP_PAGE` (`server`, `console`, `review`, `choose`, `done`, ...), `DAEMUN_SETUP_LANG` (`ko`, `en`) and `DAEMUN_SETUP_SHOT` (a PNG path).
- `package.sh` leaves `daemun-setup` out of the zip. `installer.sh` puts the exes of the zip (signed, if they were) into the MSI, and signs the msi and setup.exe with the same hook.
- Release CI (§14): the `release` job builds the msi and setup.exe after the zip and attaches them to the draft; the `linux-packages` job builds the deb and rpm on ubuntu-latest and adds them to the same draft.

**MSI** (`main.wxs`)
- `C:\Program Files\Daemun\daemun.exe` and `daemun-agent.exe` (not run; used by `daemun agent update`). The folder is added to the system PATH.
- The service is the one `daemun service install` registers: name `Daemun`, display name, description, automatic start, LocalSystem, restart after 5 s, 5 s, then 60 s on failure (count reset after a day, also when it exits with an error code). Its only arguments are `service run`, so it uses the default data folder `%ProgramData%\Daemun`, which the CLI also finds without flags. The install folder cannot be changed.
- After `InstallFiles` and before the service starts, `daemun install-config "port=…" "web=…" "cert=…|" "key=…|" "remote=…" "update=…"` runs as SYSTEM. It first locks the data folder with `acl::secure_data_dir` (a folder in which a standard user placed files beforehand is refused, which fails the install), then writes config.toml only if there is none. An existing one changes only with `DAEMUN_UPDATE=1`, and then only in the values given. So repairs and upgrades keep what the administrator changed. An empty value changes nothing. The trailing `|` keeps a path's last `\` from eating the closing quote; the command drops it.
- Public properties: `DAEMUN_PORT` (SFTP port), `DAEMUN_WEB` (`address:port` or `off`), `DAEMUN_WEB_CERT` and `DAEMUN_WEB_KEY` (PEM paths), `DAEMUN_REMOTE` (who may connect, §10), `DAEMUN_UPDATE`. The values are checked in one place, `daemun-core`'s `config::{check_port, check_web_listen, check_remote, Config::apply_install}`, which setup.exe uses too: ports 1-65535, SFTP and the web console on different ports, and a web console beyond loopback needs both a certificate and a key (§12).
- A service that does not start (a port in use, say) does not fail the install. setup.exe watches the service for 10 seconds and says so.
- Uninstall: stops and deletes the service, and removes only the rules the server made (the group of §10) with PowerShell `Remove-NetFirewallRule -Group Daemun`. An upgrade (`MajorUpgrade`) keeps the rules. The MSI does not create the data folder, so it does not delete it either.

**setup.exe** (`crates/daemun-setup`)
- egui drawn on the CPU (softbuffer) in a winit window, so it opens without a graphics adapter (remote desktops, VMs). The text uses Windows' Segoe UI, Malgun Gothic and Consolas; egui's default fonts are not included (license allow list, §4).
- The language is Korean when the Windows display language is Korean, English otherwise, and can be switched at the top right of the window.
- Screens: welcome → SFTP port (checked for being in use) and the addresses that may connect → web console (on or off, port, and with "allow other computers" the PEM certificate and key files) → review → install → done (the setup code for the first login).
- When Daemun is installed, or the data folder holds a config.toml, the choices are "keep the settings and reinstall/update", "change the settings and install" (only the changed values are passed, with `DAEMUN_UPDATE=1`) and "remove" (data kept). A newer installed version stops setup. A service registered with `daemun service install` leads to a note to run `daemun service uninstall` first.
- The MSI is written to the temporary folder, held open for shared reading only and read back for comparison, then installed with `MsiInstallProductW` (no windows; progress through the external UI callback; log `%TEMP%\daemun-setup.log`).
- It creates no administrator and asks for no password. With the web console on and no administrator yet, it gets a code from the installed `daemun.exe admin setup-code` and shows it on the last screen (§12.4). The code is not written to the log.
- `daemun.exe` started with pipes (stdin not a terminal) does not wait for Enter at the end, so installers do not hang.

**Linux packages**

| When | deb | rpm |
|---|---|---|
| Install | `daemun` and `daemun-agent` system accounts (shell `/bin/sh`: SSH shell sessions run with this account's `$SHELL`) and `/var/lib/daemun`, `/var/lib/daemun-agent` (`0700`, owned by the account) → enable and start `daemun` | The same. Without a running systemd (image build, chroot), enable only |
| Upgrade | Restart (cargo-deb's `restart-after-upgrade`) | `%postun` runs `try-restart` if running; `%post` starts it if stopped but enabled |
| Remove | Stop and disable | The same |
| Purge | Data folders and accounts are kept, with a note | Not applicable |

- Binaries in `/usr/bin/daemun` and `/usr/bin/daemun-agent`, units in `/usr/lib/systemd/system/`. The package has no config.toml: the server writes the defaults (SFTP 2222, web console `127.0.0.1:8022`) on its first start.
- The `daemun-agent` unit is installed but not enabled. After `sudo -u daemun-agent daemun-agent enroll ...` (§18), `systemctl enable --now daemun-agent`.
- First administrator: enter the code from `sudo -u daemun daemun admin setup-code` in the console (§12.4). Running as the server's account keeps the file owner right and reaches the control socket (§11).
- With a package installed (`/usr/lib/systemd/system/daemun.service` exists), `daemun service ...` points to `systemctl` and the package manager. To change the unit, use `systemctl edit daemun` (drop-in).
- The firewall (firewalld, ufw) is not touched.

**Keeping code and package files in step**: the package files are committed, and `crates/daemun/src/packaging_tests.rs` compares them.
- It checks as strings that `main.wxs` has the service name, display name, description, account, start type and recovery (`sc.exe failure` string) of the `SERVICE_*` constants in `service.rs`, that uninstall removes the rules of the `firewall::GROUP` group, and that the keys passed to `install-config` and the properties setup.exe passes are declared in the MSI.
- `packaging/linux/package/*.service` are the hand-install units `packaging/linux/*.service` with the leading install notes replaced and `/usr/local/bin/` changed to `/usr/bin/`. After a change to a hand-install unit the test fails and gives this command:

```bash
DAEMUN_BLESS=1 cargo test -p daemun packaging
```

- WiX, msiexec and running setup.exe can be checked only on Windows. On macOS the `x86_64-pc-windows-gnu` cross clippy and build check that it compiles.

---

## 15. Closing the gate and limiting login failures

### 15.1 Opening/closing the gate

Only new connections are refused; sessions already connected are left alone. Used to block new connections before maintenance and wait for transfers in progress to finish.
OpenSSH has no equivalent switch (it can only be imitated by stopping the parent sshd).

- **Behavior**: a flag that every accept loop looks at. While closed, the socket is **kept open, not closed**, so that no other process can take the port, and incoming connections are dropped right after acceptance, before the SSH banner (the client sees "connection closed").
- **What is kept**: sessions in progress, the firewall rule, the port setting. A port change (§9.2) can be made while closed, and the new port also opens closed.
- **Persistence**: memory only. When the server restarts, it starts open.
- **Interfaces**: `daemun gate open|close`, `PUT /api/v1/gate {open}`, the gate picture on the web dashboard, the `GateChanged` event, one log line when the state changes. `daemun status` and `/status` show the gate state.

### 15.2 Login failure limits

- **SSH**: one connection may send `max_attempts_per_conn` wrong passwords (default 3, 0 for no limit), with a 1 second wait on every rejection. Clients offer each key they have in turn, so an unknown key does not count as a wrong password, but only 10 more offers are taken per connection. The limit on concurrent hashing (§5) keeps a login flood from using up the CPU. Failures are recorded as the audit record `login-failed` and the event `LoginFailed`, and appear under "Refused logins" on the web dashboard. A per-connection limit alone cannot stop a client that opens many connections, so failures within `failure_window_secs` are counted per address, and when they reach `max_failures_per_ip`, that address's logins are refused without computing a hash until the window passes. Concurrent connections are accepted up to `max_connections` overall and `max_connections_per_ip` per address; connections beyond that are closed as soon as they are accepted. Connections that do not log in within `login_timeout_secs` (including connections that do not even send a version line) are also dropped. Firewall blocking is not supported.
- **Web administrator login**: after 5 failures per IP, that IP's logins are not accepted for 10 minutes (§12.4). A success clears that IP's counter. Audit records `web-login`, `web-login-failed`.

---

## 16. Virtual folders and storage backends

### 16.1 Concepts

- **Shared folder (share)**: a storage location the administrator defines once in `shares.toml`. It has a name, backend kind (`local`, `ftp`, `sftp`, `agent`), location, connection details, quota, and character encoding. Connection details live here only.
- **Mount**: a `virtual path → shared folder (+ subpath) + rights` attached to a user. Several users can mount the same shared folder with different rights.
- **Remote server relay is not a separate feature.** It is mounting a shared folder with the `ftp` (FTP, FTPS) or `sftp` backend. Clients always connect **over SFTP only**, and Daemun connects to the FTP/FTPS/SFTP server behind it on their behalf.
- Administrators **can change** users' mounts and shared folder settings **at any time while running** (web, CLI). Changes take effect immediately even for connected sessions (§16.11).

```
SFTP client ──SSH──▶ Daemun ──▶ alice's mount table
                                     /        → local  D:\sftp\alice         rwdm
                                     /공용    → local  D:\pub                r
                                     /장비A   → ftps   10.0.5.20 /out/alice  rw   ──FTPS──▶ legacy equipment
                                     /백업    → sftp   backup.corp:22 /data  rw   ──SSH───▶ another SFTP server
```

### 16.2 Configuration

`shares.toml` (in the data folder, §7.1 ACL applied):
```toml
[[share]]
name  = "pub"
kind  = "local"
path  = 'D:\pub'
quota = "200GB"               # optional: limit for the whole shared folder

[[share]]
name     = "equip-a"
kind     = "ftp"
host     = "10.0.5.20"
port     = 21
tls      = "explicit"         # explicit(AUTH TLS, default) | implicit(990) | none(plaintext)
# ca         = 'C:\certs\equip-ca.pem'   # self-signed equipment: a CA file, or
# pin_sha256 = "AB:CD:..."               # pin the certificate fingerprint
# pin_renew  = true                      # trust a changed certificate automatically
user     = "relay"
password = "dpapi:AQAAANCMnd8B..."       # encrypted when saved (§16.9). Never returned by the API or CLI
root     = "/out"
encoding = "cp949"            # utf-8(default) | cp949 | euc-kr | ...
max_connections = 4
idle_timeout    = "60s"
# other detailed options (time limits, passive, list format, time zone, etc.) in the §16.6 table

[[share]]
name     = "backup"
kind     = "sftp"
host     = "backup.corp"
host_key = "SHA256:3f9k..."     # no connection until confirmed with share trust (§16.7)
auth     = "key"
user     = "relay"
key      = "dpapi:AQAAANCMnd8B..."
root     = "/data"
```

`users.toml`:
```toml
[[user]]
name  = "alice"
home  = 'D:\sftp\alice'       # interpreted as one local mount at "/"
perm  = "rwdm"
quota = "10GB"                # optional: limit for the home mount

[[user.mount]]
path  = "/공용"
share = "pub"
perm  = "r"

[[user.mount]]
path  = "/장비A"
share = "equip-a"
sub   = "/alice"              # optional: narrow to a subpath inside the shared folder
perm  = "rw"
```
- `home` is required. The home is the local mount at `/`.
- Shared folder names are 1–32 characters of ASCII letters, digits, `_`, `-` and `.`. They are used as-is in quota keys (`share:<name>`), audit records, API paths and CLI arguments. The name users see is set by the mount path (`/공용`).
- A shared folder can have `allow_symlink_create = true` (optional, refused by default) (§16.8).
- An old-format `users.toml` without mounts is still read as is (no migration).

### 16.3 Path resolution

1. **Common normalization**: split on `/` and handle `.` and `..` at the string level. Going above the root is not possible. Empty names, NUL, control characters and `\` are refused on every backend.
2. **Mount selection**: picks the mount with the **longest prefix** match, component by component. `/공용x` does not match `/공용`. Case-insensitive.
3. **Name checks per backend**: refusing device names (`CON`, `AUX`…), a trailing `.` or space, and `:` (alternate data streams) are Windows rules, so they apply only to `local`. Normal names such as `aux.c` or `a:b` on a remote Unix FTP server must be reachable.
4. **Synthetic directories**:
   - Mount points and their ancestors (`/a` when `/a/b` is mounted) are synthetic directories.
   - Listings show the real contents merged with the mount names; when names collide, the mount wins.
   - **SFTP clients** cannot delete, rename or overwrite a mount point directory. Changing the mount itself (path, shared folder, subpath, rights) is the administrator's job (§16.11).
   - Synthetic directories without a mount are read-only.
5. **Renames across mounts are refused** (`SSH_FX_FAILURE`, "cannot move between folders"). The client is left to handle it as copy then delete. The backend's rename is used only within the same mount.
6. **Effective rights** = user `perm` ∩ mount `perm`.
7. Mount path validation: absolute path, normalized form, no duplicates within a user.

### 16.4 File system layer

- `sftp.rs` does not touch the disk directly; it calls `fs::UserFs`, one per session (mount table resolution, following links, rights and quota checks).
- Backends use **enum dispatch**, not a `dyn` trait. local is handled by `UserFs` directly, and remote splits into `remote::Pool` (FTP | SFTP). `agent` uses the SFTP pool with only the means of connection changed (§19). The set of backend kinds is closed at build time, which avoids the `async-trait` dependency and boxing.
- `FsError`: `NotFound`, `Denied`, `Exists`, `InvalidName`, `QuotaExceeded`, `Failure`, `Io`. Conversion to SFTP status codes happens in one place.
- The handle table holds local file handles, remote file handles, and directory listing cursors.
- Audit log entries have a `share` field.

### 16.5 local backend

- This backend applies the Windows path checks of §8.3. Links, junctions and shortcuts are not refused but followed, and allowed only when the final path is inside one of the user's mount roots (§16.8).
- For a **UNC root** (`\\nas\in`), the final path comes out as `\\?\UNC\nas\in\...`. The root is normalized to the same form before the prefix comparison.
- **SMB account caveat**: the service (LocalSystem) connects to SMB shares as the **computer account (`DOMAIN\HOST$`)**. NAS devices outside the domain, or shares that allow only specific accounts, refuse it. `share test` checks access and, if it fails, explains this reason. There is no feature to connect to SMB with separate credentials.
- Network drive letters (`Z:`) are not visible in the service session. Users are told to use UNC paths.

### 16.6 ftp backend (remote FTP/FTPS relay)

Library: `suppaftp` (MIT OR Apache-2.0) with the `tokio` + `tokio-rustls-ring` features. It shares the rustls/ring already in use. `encoding_rs` is used for name conversion.

**Connections**
- Each shared folder has a pool of control connections (`max_connections`). The pool is shared by all sessions.
- An SFTP session borrows a connection per operation and returns it. An FTP file being transferred occupies one connection (FTP allows one transfer per connection). Once the file has been read to the end, the connection is returned even if the file stays open (so that someone holding a handle for a long time, like `tail -f`, does not block the pool).
- When requests asking the same thing overlap while waiting for a connection, the request is sent only once and the answer is shared. This applies to stat (keyed by path) and to reads within the last 256KB of a file (keyed by path and offset). The point is that when several accounts follow the same equipment log at the same time, the requests the equipment receives do not grow with the number of people. A request joins only requests not yet sent, so the answer it receives is no older than if it had asked alone. When connections are free, no request is waiting, so nothing is grouped.
- If the pool is empty, the request waits, and fails after the timeout.
- On borrowing, liveness is checked with `NOOP`; if the connection was dropped, it logs in again. Idle connections are closed after `idle_timeout`.

**Mode**
- Only passive is supported. `EPSV` is tried first, then `PASV` if that fails (500 to 504, or a 425 to the next command after `EPSV` was answered). `mode = "active"` is refused when saved.
- If the IP in the `PASV` reply differs from the control connection address, the control connection address is used by default. This is a common problem with equipment behind NAT, and it also blocks FTP bounce.

**TLS**
- The default is explicit (`AUTH TLS`) with certificate verification, and `PROT P` for the data channel. With implicit TLS `PBSZ 0` and `PROT P` are sent after login too, and a server that refuses them as unknown still gets TLS. `data_protection = "clear"` is refused (if the control connection is protected, the data connection is always protected too).
- `explicit_if_available` is not the default, because someone in between who blocks `AUTH TLS` gets the password in the clear. It goes without TLS only when the server refuses `AUTH TLS`, with a warning. A certificate or `PROT P` problem is a failure, and a share with `ca` or `pin_sha256` (a server reached over TLS before) never goes without TLS.
- Self-signed equipment certificates are allowed with a `ca` file or a `pin_sha256` fingerprint pin (only one of the two). There is no option to turn verification off entirely.
- When a certificate is refused, `share test` fails at the `certificate` step and shows the cause and the SHA-256 fingerprint of the server's certificate. It disconnects before logging in, so no password is sent. After comparing it with the equipment's own fingerprint, the administrator confirms it with `daemun share trust <name> <AB:CD:...>` or "Trust this certificate" on the web, which saves it as `pin_sha256` and removes `ca`. If the certificate changes, it must be confirmed again. The state is `failed`, not `needs_trust` (the share reconnects by itself once the server renews its certificate). The console runs the same test by itself right after a remote share is saved (added, or its options or secrets changed) and shows this only when it fails. It never trusts without the fingerprint being confirmed (the exception is `pin_renew`, below).
- **Trusting a changed certificate automatically** (`pin_renew = true`, default `false`): when the server's certificate changes, Daemun connects and logs in with the new fingerprint. If that works, it saves the new fingerprint to `pin_sha256` and writes the old and new fingerprints to the audit log as `share-pin-renew`. It does not look at the expiry date. An administrator confirms the first fingerprint. Another computer posing as the server could get the password, so turn this on only on an internal network. It does not apply to SFTP host keys. The code is `daemun-server/src/admin/pins.rs`.
- `tls = "none"` (plaintext FTP) is also allowed as is.
- The TLS session cache is kept per connection. A data connection must resume the session of its own control connection (required by, for example, vsftpd's `require_ssl_reuse` default), and a cache shared by the pool could hand out another connection's session.

**Listings and stat**
- Listings use `MLSD`/`MLST` (RFC 3659) first, and parse `LIST` if they are not in `FEAT`. Unix `ls -l` format and DOS/IIS format are supported; lines that cannot be parsed are skipped with a warning log.
- When a listing is answered with 450 or 550, `CWD` tells whether the folder exists. If not, it is "not found". If it does, it counts as empty only when the reply says there are no files (`No files found` and the like); otherwise it fails with the server's reply, so that a folder that could not be read never looks empty. The reply goes to the server log.
- stat uses `MLST`; without it, `SIZE`+`MDTM` (in binary transfer mode); if those are also missing or the entry is not a file, it looks the entry up in the parent listing. Listings are cached, so when `SIZE` is available but the listing is used, a growing log shows up late by up to `list_cache`.
- Listings are cached briefly within a session (5 seconds by default), because SFTP clients call stat again for every entry after receiving a listing.

**Character encoding**
- Names are converted according to `encoding`. CP949/EUC-KR is common on legacy domestic (Korean) equipment. With `utf-8`, `OPTS UTF8 ON` is sent on connect.
- Attempts to create or rename to a name that cannot be represented in that encoding are refused (`InvalidName`).
- Names in a listing that cannot be converted are hidden with a warning log. This prevents accidents where a garbled name leads to deleting the wrong file.

**Reads**
- A file is opened for either reading or writing only.
- Sequential streaming with `REST <offset>` + `RETR`. When the client reads consecutive offsets, the same transfer keeps being used.
- Jumping to another offset does `ABOR` and restarts with a new `REST`. The cost is one data connection.
- OpenSSH `sftp` and WinSCP send several read requests ahead, but in offset order, so restarts are rare.
- Reading again with a handle that has reached the end asks for the size again, and if the file has grown in the meantime, reading continues. Clients that keep a file open and follow it also get new lines.
- When reading within the last 256KB of a file, everything up to the end is fetched at once (up to 4MB) and shared with requests reading the same spot (see **Connections** above).
- Servers that do not support `REST` are read only from 0. Jumping forward reads and discards; going back downloads again from the start.

**Writes** (only `upload = "stream"` is supported; `spool` is refused)
- Opens `STOR` and sends writes that arrive in offset order immediately. Writes slightly out of order are lined up in a small reorder buffer (8 MiB); if it overflows, the write fails. No temporary file is written to disk.
- Writes at arbitrary offsets and size changes are not possible. Appending is done only at the end with `APPE`.
- If the remote's final reply (`226`) is not a success, SFTP `close` returns a failure. That is how the client learns the upload failed.
- Uploads abandoned before closing are cut off with `ABOR`.

**Detailed options** — all per shared folder. The web screen shows them split into **Basic** (connection, login, TLS, root, encoding) and **Advanced** (the rest). The CLI uses `daemun share set <name> --opt key=value` (repeatable), and the API uses JSON with the same keys. Unknown keys or invalid values are refused when saved.

| Category | Option | Default | Description |
|---|---|---|---|
| Connection | `host`, `port` | —, 21 (990 for implicit) | |
| | `connect_timeout` / `command_timeout` / `data_timeout` | 15s / 30s / 60s | |
| | `retries`, `retry_delay` | 2, 2s | Retry on connection or login failure (delay doubles each time) |
| | `reconnect`, `retry_max`, `health_interval` | `auto`, 5m, 60s | State and reconnection (§20) |
| | `max_connections` | 4 | Control connection pool size |
| | `idle_timeout`, `keepalive` | 60s, 30s | Close idle connections, `NOOP` interval |
| Login | `user`, `password` | anonymous, — | Password stored with DPAPI (§16.9) |
| | `account` | none | Servers that require the `ACCT` command |
| | `init_commands` | `[]` | Commands sent in order right after login (e.g. `SITE UMASK 002`). Connection fails if a reply is not 2xx or 3xx |
| TLS | `tls` | `explicit` | `explicit`(AUTH TLS) \| `explicit_if_available`(plain if the server refuses `AUTH TLS` with 5xx) \| `implicit` \| `none` |
| | `tls_min` | `1.2` | `1.2` \| `1.3` |
| | `ca`, `pin_sha256` | System trust store | Self-signed equipment: a CA file or a certificate fingerprint pin |
| | `pin_renew` | `false` | Trusts a changed certificate automatically |
| | `server_name` | `host` | Name used for certificate name verification (when connecting by IP) |
| | `data_protection` | `private` | `private`(PROT P) only |
| Data connection | `mode` | `passive` | `passive` only |
| | `passive_cmd` | `auto` | `auto`(EPSV then PASV) \| `epsv` \| `pasv` |
| | `passive_host` | `control` | `control`(the control connection address instead of the IP in the PASV reply, for NAT and bounce) \| `reply` |
| | `transfer_type` | `binary` | `binary` \| `ascii`(line ending conversion, sizes change) |
| Listings | `list_cmd` | `auto` | `auto`(MLSD then LIST) \| `mlsd` \| `list` \| `list -a` |
| | `list_format` | `auto` | `auto` \| `unix` \| `dos` |
| | `show_hidden` | `false` | Include hidden files (`LIST -a`) |
| | `server_timezone` | `UTC` | Time zone of `LIST` times, `UTC` or a fixed offset (e.g. `+09:00`). No effect on MLSD and MDTM, which are UTC |
| | `list_cache` | `5s` | Listing cache within the same session, `0` turns it off |
| Encoding | `encoding` | `utf-8` | `utf-8` \| `cp949` \| `euc-kr` \| some other WHATWG names (shift_jis, gb18030, big5, etc.) |
| | `utf8_opts` | `auto` | Whether to send `OPTS UTF8 ON` on connect: `auto` \| `on` \| `off` |
| Transfer | `upload` | `stream` | `stream` only |
| | `resume` | `true` | Resume downloads (`REST`) and uploads (`APPE`) |
| | `preserve_mtime` | `true` | Set the modification time with `MFMT` (or `SITE UTIME` if missing). Silently skipped if unsupported |
| Path | `root` | `/` | Root on the remote side |

Unsupported options (`source_addr`, `active_addr`, `active_ports`, `tls_session_reuse`, `ccc`, `client_cert`, `client_key`, `temp_upload`, `temp_suffix`, `rate_limit`) are refused with "not supported yet" when saved.

`share test` checks in the order connect → TLS → login → `init_commands` → listing → data connection → write. On failure, it says at which step it failed and which option to try changing (for example, `passive_host = reply` for a `425` data connection failure).

**Other operations**
- `rename` uses `RNFR`/`RNTO`, `mkdir` uses `MKD`, `rmdir` uses `RMD`, and `remove` uses `DELE`.
- Size changes (setstat size) are not supported.
- Times are set only when `MFMT` is available; otherwise it is silently skipped. WinSCP sets the time after uploading, and if that fails, a warning dialog pops up.

**Security boundary**
- The remote `root` is only a convenience, not a security boundary. It can be escaped through symbolic links and the like on the remote server. The real boundary is **the rights of the remote FTP account**. The docs and screens advise using, for each shared folder, an FTP account that has only the rights it needs.
- Only administrators set remote addresses. SFTP users have no way to make Daemun connect to an arbitrary address (no SSRF).
- These are outgoing connections, so no Windows Firewall inbound rule is needed. In environments that block outbound traffic, `share test` reports it as the reason for the connection failure.

**Tests**: `tests/remote.rs` checks FTP relay and FTPS certificate trust with an FTP server started inside the test (`libunftp`, Apache-2.0, dev-dependency only). `LIST` parsing has real output samples (Unix, IIS, CP949 names) as fixed tests.

### 16.7 sftp backend (remote SFTP relay)

Library: russh client + russh-sftp client. These crates are already in use, so no dependencies are added.

**Host key verification (mandatory)**
- The fingerprint is pinned with `host_key = "SHA256:..."`.
- At first registration, `share test` shows the remote fingerprint. Until an administrator confirms it with `daemun share trust <name> <SHA256:...>` or "Trust this key" on the web, this shared folder is not connected (state `needs_trust`).
- If the key changes, the connection is refused and an audit record `share-host-key-changed` is written. There is no option to turn verification off.

**Detailed options** (same scheme as FTP: Basic/Advanced, `--opt key=value`)

| Category | Option | Default | Description |
|---|---|---|---|
| Connection | `host`, `port` | —, 22 | |
| | `connect_timeout`, `retries`, `retry_delay` | Same as FTP | |
| | `reconnect`, `retry_max`, `health_interval` | Same as FTP | §20 |
| | `keepalive` | 30s | `keepalive@openssh.com` |
| | `max_connections` | 1 | SSH connections per shared folder |
| Authentication | `auth` | `password` | `password` \| `key` \| `key+password` |
| | `user`, `password` | —, — | |
| | `key`, `key_passphrase` | none | Private key in OpenSSH format. Stored wrapped with DPAPI. CLI: `--key-file <file>` |
| Encoding | `encoding` | `utf-8` | `utf-8` only |
| Transfer | `preserve_mtime` | `true` | |
| | `rename` | `auto` | `auto`(uses `posix-rename@openssh.com` if available) \| `posix` \| `plain` |
| Path | `root` | `/` | |

Unsupported options (`source_addr`, `kex`, `ciphers`, `macs`, `host_key_algorithms`, `legacy_algorithms`, `max_channels`, `temp_upload`, `rate_limit`) are refused when saved.

**Operations**
- Between SFTP endpoints, arbitrary-offset reads and writes and size and time settings are passed through as is. A file is still opened for either reading or writing only.
- Channels: a Daemun session occupies one channel while it has a remote file handle open, and returns it to the pool on close.

**Loop prevention**
- If the remote host key is the same as this server's key, trust and connection are refused ("a share cannot relay to itself").

**Security boundary**
- Same as FTP. The boundary is the remote account's rights, and remote links are followed by the remote server (§16.8).

**Tests**: `tests/remote.rs` starts Daemun itself as the remote SFTP server (loop prevention bypassed by a test setting) and checks relay after host key confirmation, and that an open download survives the addition of another shared folder.

### 16.8 Symbolic links, junctions and shortcuts

**Goal**: when a user opens a link or shortcut (`.lnk`), the target opens. But only when the target is somewhere that user can access.

**Principle: follow links, and decide rights again by the final location.** Check 3 handles path escape prevention.
1. Get the **final real path**, after following links to the end, from the handle (`GetFinalPathNameByHandleW`).
2. Find which of **this user's local mount roots** contains that path (the longest root).
3. If found, handle it with **the target mount's rights and quota**, not the rights of the mount where the link sits.
   - If several mount roots contain the final path, the **deepest root** is the target. A shared folder placed inside the home follows the shared folder's rights and quota even when entered through the home path.
   - If the same folder is mounted more than once (e.g. `/공용` as `r`, `/a/b` as `rw`), the mount through which the path was entered is used. If it was entered through a link and which one cannot be determined, the mount with the narrowest rights is used.
   For example, inside a `rwdm` home, writing through a link that points to a read-only shared folder is refused.
4. If not found, it appears as a **broken link**. Outside the mounts, other users' homes, and system folders fall here. It is listed as a link, but open and stat return `PERMISSION_DENIED`.

| Kind | Handling |
|---|---|
| File and directory symbolic links (`mklink`, `mklink /D`) | The principle above. Both relative and absolute targets |
| Junctions (`mklink /J`), volume mount points | Same as directory links |
| Shortcuts `.lnk` | See below |
| Cloud placeholders (OneDrive etc.), deduplicated (dedup) files | Treated as regular files, not links (reading triggers download or restore) |
| Other unknown reparse points | Refused |
| Remote SFTP | The remote server follows them. `readlink` shows the target converted to a virtual path if it is inside the shared folder's `root`, and hides the target if it is outside |
| Remote FTP | FTP has no concept of links. MLSD's `type=OS.unix=slink` or `l` entries in `LIST` are followed by the server, so Daemun tries `CWD` to tell whether it is a file or a directory and shows it accordingly |

**`.lnk` shortcuts**
- The target path is extracted from the MS-SHLLINK format. The order is LinkInfo's local path, UNC path, then relative path. After extraction, the principle above applies as is.
- The parser is implemented in-house (`daemun-core/src/lnk.rs`). The input is untrusted, so there is a file size limit (64 KiB).
- In listings, the name stays as is (`보고서.lnk`) and only the kind is shown as a link.
- Targets containing environment variables (`%USERPROFILE%\...`) would point somewhere wrong if expanded for the service account. So they are not expanded and are handled as broken links.
- When a shortcut points to another shortcut, the follow depth is up to 8.

**SFTP operations**
- `stat` follows links, and `lstat` returns the link itself (kind = link). That is how WinSCP and FileZilla show a link icon and can navigate to the target.
- `readlink` returns the target as a **virtual path**. The real path (`D:\...`) is never exposed. It fails if the target is outside the mounts.
- `realpath` returns the virtual path after following links.
- Deleting or renaming a link changes **only the link itself**; the target stays. The right required is `d` on the mount where the link sits.
- `rmdir` on a junction deletes only the junction, and the target's contents remain. Recursive deletion does not enter links either.
- Creating links (`symlink`) is refused by default. With the shared folder option `allow_symlink_create = true`, a relative link is created, limited to targets within the same mount. Without the Windows privilege (SeCreateSymbolicLinkPrivilege or Developer Mode), `SSH_FX_FAILURE` is returned.

**Race conditions (TOCTOU)**
- How attacks that swap a link between check and use are prevented:
  - The file is **opened as a handle first** (`CreateFileW`, following links).
  - The mount is decided by that handle's final path.
  - Reads and writes use **the same handle**.
- Deletion and rename are handle-based too (`FILE_DISPOSITION_INFO`, `FILE_RENAME_INFO`). When the link itself is the target, it is opened with `FILE_FLAG_OPEN_REPARSE_POINT`.
- Cyclic links are cut off by Windows with `ERROR_CANT_RESOLVE_FILENAME`.
- Resolving the target for every entry in a listing is slow. So listings only show the kind as a link, and the target is resolved at stat or open.

**Tests**: `tests/mounts.rs` (mounts, links, shortcuts, quotas), `tests/sftp.rs`, `tests/control.rs` (shared folder management and mount changes while running). They cover links pointing inside and outside the mounts and to other users' homes, writing through a link to a read-only shared folder, `rmdir` on a junction, local, UNC, relative and environment variable targets of `.lnk`, the prefix boundary (`/공용x`), refusal to delete or rename mount points, refusal of cross-mount renames, rights intersection, UNC root prefixes, and loading an old `users.toml`. The shortcut tests create `.lnk` files with the real shell (`WScript.Shell`).

### 16.9 Secrets

- Remote passwords and keys are encrypted in `shares.toml` with **DPAPI machine scope** (`CryptProtectData` + `CRYPTPROTECT_LOCAL_MACHINE`) and Daemun-specific entropy, and stored with the `dpapi:v2:` prefix.
  - 0.1.0 stored them as `dpapi:<base64>` without entropy. In that form, any program on this PC can open them with a single call. These values are still read as is, and are rewrapped as v2 the next time `shares.toml` is saved (values brought from another PC that cannot be opened are left as is). A rewrapped share's fingerprint changes once, so its open remote handles are cleaned up once.
  - The entropy is inside `daemun.exe`, so local users who can read the exe can still open them. It only raises the bar.
  - The primary protection is the file ACL (§7.1). DPAPI protects against the file being copied to another PC.
  - Administrators of this PC can decrypt them. Hiding from administrators is not a goal.
- Passwords and keys travel only through the `secrets` field and are not accepted as `--opt` options. Plaintext written directly into `shares.toml` is wrapped with DPAPI and rewritten when read.
- The web API, IPC and CLI listings never return passwords (only `has_password: true`). It is a write-only field. They are not written to the general log or the audit log either.
- The offline CLI uses the same DPAPI. Accessing the data folder requires administrator rights anyway.

### 16.10 Quotas

**Units**
- User `quota`: the limit for that user's **home mount**.
- Shared folder `quota`: the limit for **the whole shared folder**. All users who mount it share it.
- A write checks only the one limit on the target mount. There is no per-user total limit, because it is ambiguous whom shared folder usage should be charged to.

**local usage tracking**
- Only folders with a limit are tracked. They are scanned in the background at startup. Until the scan finishes, the last saved value (`usage.toml`) is used.
- After that, usage is updated incrementally on every write, size change, remove and rename.
- Once a day, a rescan corrects changes made outside Daemun. Manually, use `daemun quota rescan`.
- On every write, if `usage + bytes added > limit`, `SSH_FX_FAILURE` "quota exceeded" is returned (SFTP v3 has no dedicated code). The partial file written so far is left, and the client decides whether to delete it.

**Remote backends**
- Remote shared folders do not support quotas. Setting one is refused. The only way to know remote usage is to walk the whole listing, and amounts written through other paths cannot be known.

**Display**
- The web account and shared folder screens show usage bars.
- `daemun user list` and `daemun share list` show usage and limits.

### 16.11 Management interface

| Function | CLI | Web / API |
|---|---|---|
| Shared folder list | `daemun share list` | **Shared folders** menu / `GET /shares` |
| Add (local) | `daemun share add <name> --path <dir> [--quota 200GB] [--allow-symlink-create]` | `POST /shares` |
| Add (FTP/FTPS) | `daemun share add <name> --ftp <host[:port]> --user <u> --password-stdin [--opt tls=implicit\|none] [--opt root=/out] [--opt encoding=cp949]`, and `daemun share trust <name> <AB:CD:...>` for a self-signed certificate | `POST /shares`, `POST /shares/{name}/trust` |
| Add (SFTP) | `daemun share add <name> --sftp <host[:port]> --user <u> (--password \| --password-stdin \| --key-file <file> [--key-passphrase])`, `daemun share trust <name> <SHA256:...>` | Same screen / `POST /shares/{name}/trust` |
| Add (agent) | `daemun share add <name> --agent <agent> --export <export> [--opt root=/sub]` | `POST /shares` (no screen) |
| Change / delete | `daemun share set <name> [--path ..] [--quota ..] [--opt key=value …]` / `daemun share del <name> [--force]` | **Advanced** in shared folder edit / `PATCH`, `DELETE /shares/{name}` |
| Connection check | `daemun share test <name>` (connect, login, listing, whether writable) | `POST /shares/{name}/test` |
| State and reconnect | `daemun share status [name] [--watch]`, `daemun share reconnect <name>` | `POST /shares/{name}/reconnect` (§20) |
| User mounts | `daemun user mount add <user> <path> <share> [--sub ..] [--perm r]`, `daemun user mount set <user> <path> [--path <new path>] [--share ..] [--sub ..] [--perm ..]`, `daemun user mount del <user> <path>`, `daemun user mount list <user>` | Account edit screen / `PUT /users/{name}/mounts` (replace all) |
| Home quota | `daemun user add|set <name> --quota 10GB` (`0` removes it) | Account edit screen / `quota` of `PATCH /users/{name}` |
| Recount usage | `daemun quota rescan` | Button on the shared folder screen / `POST /quota/rescan` |

- The implementation lives only in `AdminService` (the §3 principle). IPC requests are in §11.
- The event is `SharesChanged`; audit log actions are `share-add`, `share-update`, `share-del`, `share-trust`, `share-reconnect`, `user-mount`.
- **Applying changes** — mounts and shared folders can be changed at any time while running, and changes take effect immediately even for connected sessions:
  - When an account or shared folder changes, `State.fs_generation` goes up, and each session sees this on its next request and rebuilds its mount table. The new table is used from the next operation.
  - Adding a mount, changing a path, changing rights: applied immediately. If rights are reduced, write handles already open are refused from the next write.
  - Removing a mount, changing a shared folder's target or connection details: only handles opened on that mount are closed (the request gets `SSH_FX_FAILURE`). The whole session is not dropped.
  - When a remote shared folder's connection details change, its connection pool is emptied and it reconnects with the new settings.
  - A shared folder that users have mounted cannot be deleted without `--force`. With `--force`, the mounts are removed too.

## 17. SSH shell and command execution

**Purpose**: lets server administrators do work such as restarting services and checking status over SSH. It is not opened for SFTP-only accounts.

**Rights**
- Account setting `shell` (default `false`). CLI `daemun user add <name> --shell`, `daemun user set <name> --shell true|false`, "Allow SSH shell and command execution" in the web account edit screen, API field `shell`.
- The right is checked against the current account information **every time a channel is opened**, not at login. Accounts with it off get `channel_failure` and the audit record `shell-denied`.
- Only **when the right is turned from on to off** are all of that account's sessions dropped (open shells included). Saves that change other fields only drop no one.
- Commands run **as the service account (LocalSystem)**. This right is effectively server administrator rights, and the screens and CLI help say so. The same goes for web console administrators who can grant this right (the `server` right) (§13).

**Execution**
- `exec`: `%ComSpec% /d /s /c "<command>"`. The command is passed as received (wrapping it in quotes again would break pipes and redirection). stdout is data, stderr is extended data (1), and the exit code is `exit-status`.
- `shell`: `%ComSpec% /d`.
- With `pty-req`, it runs under ConPTY and resizes on `window-change`. A size of 0×0 (`ssh -tt` without a terminal) is treated as 80×24. Without it, it runs with pipes.
- The working folder is the account's home, and the environment is the service environment plus `DAEMUN_SSH_USER=<account>`.
- The client's EOF is only the end of input. When running with pipes, the child's stdin is closed, and the channel closes in the order `exit-status` → EOF → close after the process ends and all output has gone out.

**Process cleanup**
- The child is created suspended, put into a **job object**, and then started (`KILL_ON_JOB_CLOSE`). Processes the child launches go into the same job.
- When the main process ends, the client disconnects, an administrator drops the session, or the service stops, the whole job is terminated. The job is given `BREAKAWAY_OK`, so only processes that deliberately break out with `CREATE_BREAKAWAY_FROM_JOB` remain (not blocked, since the shell right is already administrator rights).
- Inherited handles are limited to the three standard I/O handles (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`).

**Service restart**
- Stopping the service ends the sessions and all processes in them, so using `Restart-Service` from a shell means the service does not start again.
- If `DAEMUN_SSH_USER` is set (= inside a Daemun session), `daemun service restart` relaunches itself as a detached process outside the job (`CREATE_BREAKAWAY_FROM_JOB`), hands the restart to it, and exits right away. The session drops; just reconnect.
- The detached process's output goes to `logs\restart.log` in the data folder. Reconnect and check the result.
- Before launching, the restart process makes its own standard I/O handles non-inheritable. If they were inherited, the session's output pipe would stay open, and the service would wait for that pipe to close while the restart waits for the service to stop. For the same reason, the channel waits at most 3 seconds for output after the process ends, and server runtime shutdown is also limited to 5 seconds.

**What it does not do**
- Port forwarding, X11 and agent forwarding are refused (the only exception is `ssh -J` to an agent, §18.5).
- It does not run as a per-account Windows user.
- Output of pipe execution (`ssh host <command>`) goes out in the console code page as is. On Korean Windows, the Korean text of commands like `sc query` and `dir` arrives as CP949. The server does not convert it, so as not to break binary output. If Korean text is needed, use `ssh -t` (ConPTY, UTF-8). `chcp 65001` did not have a consistent effect.

**Tests**: `tests/shell.rs` (exit code and home folder, EOF after input, stderr separation, ConPTY shell, refusal without the right and after revocation), `tests/control.rs` (dropped only on revocation), `tests/sftp.rs` (refusal for accounts without the right).

## 18. daemun-agent: a door to other servers

**Purpose**: when an administrator places just a small agent on another Windows server, Daemun users can mount that server's folders (SFTP) and log in to that server over SSH. The target server needs no SSH server, inbound port, or firewall rule.

### 18.1 Connection direction and transport
- The agent establishes and keeps one SSH connection **going out to Daemun**. It uses Daemun's SSH port as is. Servers behind NAT work too.
- After login, the agent requests `tcpip-forward` (address `daemun-agent`, port 0). Whenever Daemun needs a connection to that server, it opens a `forwarded-tcpip` channel over the same connection.
- Each channel is used like a TCP connection. Over it, **the agent is the SSH server** and the other side (Daemun, or a client coming through `-J`) is the SSH client. The inner SSH handles end-to-end encryption and authentication; the outer connection is just a tunnel.
- Exception: **channels Daemun opens to read and write shared folders carry SFTP directly, without inner SSH.** Here Daemun is the end of both the outer and inner connections, so it would mean encrypting twice between the same two points, and the outer connection has already verified both sides (the agent with the identity key pinned at enrollment, Daemun with the host key pinned at enrollment). The per-request cost of encryption and framing is cut in half.
  - The channel kind is distinguished by the connected port of `forwarded-tcpip`: `0` = inner SSH (the only kind since earlier versions), `1` = direct SFTP. The agent accepts `1` only from the identity `@daemun`, and refuses other identities or unknown numbers. `ssh -J` and the web terminal remain end-to-end SSH.
  - Direct SFTP also goes through the same account (`@daemun`), the same rights calculation (§18.4), and the same file layer (§8). Only the transport changes.
  - The agent announces support by putting `direct_sftp = true` in `hello`. Daemun records it in `agents.toml`; if it is missing or `false` (older agents), it connects with inner SSH.
  - A direct channel is used only while the outer connection that opened it is alive. When the agent reconnects (the connection number changes), it is discarded and a new one is opened.
- The agent opens no TCP port. The agent's SSH server works only on tunnel channels.

### 18.2 Composition
- crate `crates/daemun-agent` (executable `daemun-agent.exe`). It reuses `daemun-server`'s `ssh.rs`, `sftp.rs`, `shell.rs` and `fs` (local backend and path checks) as is. The mount table is built from the **export list** in the agent's configuration.
- The inner server uses `daemun-server`'s `SshHandler` as is, in a "`none` authentication for this name only" mode per tunnel channel. Accounts are created inside the agent, one per identity: the home is an empty `root\` in the data folder (read-only, `User.home_perm` which is not saved), and the exports are mounts under it (`/data`, `/logs`).
- The inner server has only one authentication method, `none`, so once a `none` attempt with a wrong name is refused, russh drops the connection. To retry, open a new channel.
- There is no web screen. It is installed as a service (`daemun-agent service install`, LocalSystem) or started with `daemun-agent run`. `daemun-agent status` shows the configuration and whether the tunnel is connected.

### 18.3 Enrollment
1. Daemun administrator: `daemun agent add srv01 [--address <address>]` (API `POST /api/v1/agents`). Daemun creates a **one-time token** (24 hours) and shows the command to run.
   - Token = `dmn1_` + base64url(JSON `{n, h, p, k, s}`: name, address, port, **Daemun host key fingerprint**, secret). So the agent does not trust a key on first sight, but only the key written in the token. The address defaults to this computer's name.
2. Target server administrator: `daemun-agent enroll <token> --export data=D:\data:rw [--export logs=E:\logs:r] [--shell] [--server <host:port>]` → `daemun-agent service install`.
   - Export rights are a combination of `r`, `w`, `d`, `m`; the default is `r`. `--server` is used when the address in front of NAT differs from the token.
   - The agent creates an Ed25519 identity key and an inner host key, puts them in the data folder (ACL locked, same as §7.1), and logs in once using the token's secret value as the password of `agent:<name>`. That connection can only do `exec enroll <JSON>` (identity public key, inner host public key, report contents). The token becomes invalid immediately. Daemun stores only the SHA-256 of the secret value and the expiry time.
3. Subsequent connections use the user name `agent:srv01` + the identity key (publickey). Daemun keeps in `agents.toml` the name, the pinned identity key, the agent host key (for inner SSH), the export list (as reported by the agent), and the last connection time and version.
- `daemun agent del srv01` deletes the enrollment and drops the connection. The deleted key can no longer connect. `daemun agent rekey srv01` issues a new token (when replacing the server).
- Agent accounts have a different namespace from regular accounts (the `agent:` prefix). Agent connections are not allowed SFTP, shell or regular forwarding requests; they accept only `tcpip-forward` (their own name), keepalive, and `exec hello <JSON>` (version, exports, `--shell`) on one session channel. Daemun does not execute hello; it records it in `agents.toml`.
- Audit records: `agent-enroll`, `agent-online`, `agent-offline`, `agent-denied`, `agent-del`.

### 18.4 Boundary on the target server side
- **The agent's configuration is the final boundary.** Whatever Daemun requests, the agent does not look outside the exported folders (path checks as in §8.3), and refuses shells and commands unless allowed with `--shell`. Even if Daemun is compromised, what can be done on the target server is limited to the scope that server's administrator set.
- The side opening a channel puts the identity name in the originator address of `forwarded-tcpip`, and rights bits in the originator port (`r`=1, `w`=2, `d`=4, `m`=8, `shell`=16, Daemun service=256). For `ssh -J`, the identity is the Daemun account name and the bits are that account's rights and `shell`. Channels Daemun opens by itself, such as for mounts and updates, use the identity `@daemun` (it does not fit the account name rules, so it never collides with an account) and the bits `rwdm`+service (Daemun applies mount rights).
- Rights on the agent side = the bits passed ∩ the export rights. A shell requires the passed `shell` bit **and** the agent's `--shell`.
- Shells run as LocalSystem on the target server (same model as §17).

### 18.5 SSH access (`ssh -J`)
- Usage example: `ssh -J ops@daemun:2222 ops@srv01`. The first hop is the Daemun login, and the second hop is the tunnel Daemun connects to the `srv01` agent.
- Daemun accepts `direct-tcpip` channels **only to registered agent names** (port 22 or 0). Other hosts and ports are refused. This is the key rule that keeps it from becoming an open proxy.
- An account can go only to agents that match its setting `agents = ["srv01", "web-*"]` (names or `*` patterns, CLI `daemun user set <name> --agents srv01,web-*`). Audit records `agent-connect` / `agent-connect-denied`.
- **Inner authentication is Daemun account forwarding.** When Daemun opens the channel, it states in the originator field that "account ops opened this channel" (§18.4). The agent trusts this claim coming from its own tunnel (Daemun, authenticated by the identity key), and accepts an inner login under the same name with `none` authentication. The password is asked only once.
  - If the inner user name differs from the forwarded account, it is refused. The agent does not accept this claim from channels that did not come through the tunnel (the agent opens no TCP port, so there is no other path).
- The agent host key is pinned at enrollment, so the client's `known_hosts` keeps a stable key per agent name.
- Inside, shell, `exec` and SFTP all work. Shell and `exec` require both the Daemun account's `shell` right **and** the agent's `--shell`.

### 18.6 Keeping the connection
- When disconnected, the agent reconnects with exponential backoff (from 1 second up to 60 seconds, with random jitter). It sends keepalive every 30 seconds, and after 3 unanswered, drops and reconnects.
- For each agent, Daemun shows whether it is enrolled, whether it is connected, the connecting address, connection time, last report time, version, exports and inner host key (`daemun agent list`, `GET /api/v1/agents`, events `AgentHealth` and `AgentRemoved`).
- If the same agent connects twice, the new connection wins and the old one is closed (cleaning up half-dead connections after a server restart).

### 18.7 Agent update
- `daemun agent update <name|--all> <file> [--sha256 <hex>] [--allow-downgrade]`. `--all` means every agent that has finished enrollment. If names are given and any of them does not exist, nothing is sent anywhere. The web **Agents** page does it too (server administrators only; the file is given as a path on the Daemun server).
- Daemun, as the identity `@daemun`, uploads to the reserved inner SFTP path `/.daemun-update/daemun-agent.new.exe` (`update\upload\` in the agent's data folder) and sends `exec update <sha256> [--allow-downgrade]`. This path is mounted only for the `@daemun` account, and export names cannot start with `.`, so they do not collide.
- `exec` from `@daemun` does not go to a shell. It is received by a hook (`with_service_exec`) that the agent puts into the tunnel-mode `SshHandler`, and it knows only `update`. If an account types the same command, it just runs as an ordinary command.
- Checks: Daemun looks only at the hash (compared if `--sha256` is given) and the `MZ` header. The PE machine type, `--version` and version order are checked by the agent, with the same engine as self-update (§22) (`daemun-core::update`), on the `daemun-agent.new.exe` copy in its own install folder. The agent accepts only when the exe registered as the service is itself and is named `daemun-agent.exe`.
- The agent helper (`daemun-agent service update-apply`) waits 2 seconds so the response reaches Daemun, then stops the service and replaces it. Confirmation: the version in `tunnel.json` is the new version and its time is after this start, for up to 60 seconds. On failure it rolls back.
- Daemun waits, for up to 90 seconds per agent concurrently, until a **different connection** than at request time (judged by connection number; a time in seconds cannot tell apart a reconnect within the same second) reports the new version, and shows the result. Audit `agent-update`, `agent-update-failed`, `agent-update-refused`.
- The agent side has no `update.lock`. If an unfinished `state.json` is from within the last 10 minutes, a new update is refused. `agent.toml` is copied to `backup\<id>\`, but not restored automatically on rollback (it is a file updates do not change). There are no agent-side `--rollback` or `--status` commands (`logs\update.log`, `update\state.json`).

**Tests**: Daemun and the agent are started in the same process (the agent has no listening port). Enrollment → tunnel → inner SFTP, upload and download on an `agent` shared folder and immediate failure after the enrollment is deleted, refusal outside exports and for read-only, refusal in `ssh -J` of disallowed hosts, ports and agents and of name mismatches, combinations of the shell bit and `--shell`. Updates substitute the replacement with an `Updater` trait, and "restart" is checked by dropping the tunnel so that it reconnects. Actual replacement and rollback are covered by the update engine's unit tests. Running a shell itself works only on Windows, so tests on other OSes check that "the shell request reaches the agent and it tries to start" (exit code 127) and refusals.

## 19. Agent folders as mounts

- Shared folder kind `agent`: `daemun share add srv01-data --agent srv01 --export data [--opt root=/sub]`. The web screen's add shared folder does not offer this kind (CLI and API only).
- The backend uses the pool in `remote/sftp.rs` as is; only the connect step is split into `Connector` (TCP address | agent channel). The pool, handles, error handling, state and reconnection are the same.
- There is no host key confirmation step (pinned at enrollment). There is no password or key either (the tunnel is an authenticated Daemun connection, and the inner side uses `none` authentication as the Daemun service identity `@daemun`).
- Daemun's SFTP does not provide `posix-rename`, so `rename = auto` is left as is. Retries (`retries`) is 1 (waiting is pointless if there is no tunnel; disconnects are handled by state and reconnection).
- Options: `root`, `connect_timeout`, `retries`, `retry_delay`, `reconnect`, `retry_max`, `health_interval`, `max_connections` (1), `preserve_mtime`.
- If the agent is offline, its mounts follow the "failed" state rules of §20.

## 20. Mount state and reconnection

### 20.1 State
Each remote shared folder (ftp, sftp, agent) has a state. Agents show their connection status separately (§18.6).

| State | Meaning |
|---|---|
| `idle` | Not used yet since server start or a configuration change (the pool connects when needed) |
| `connected` | The last operation or check succeeded |
| `connecting` | Connecting or retrying |
| `failed` | Connection failed. `since`, `error` (last cause, e.g. "TLS: certificate not trusted", "530 login incorrect"), `next_try` |
| `needs_trust` | Before the SFTP host key is confirmed, or the key changed |
| `disabled` | Failed under `reconnect = manual` and waiting for an administrator's "Reconnect" |

- Every state change sends `Event::ShareHealth { name, health }` (`state`, `error`, `since`, `next_try`, `checked`). The web receives it over the existing SSE and immediately updates the display on the shared folder and account mount screens. The name in the event is spelled as written in the mount, so the web matches it case-insensitively.
- `ShareInfo.health` shows the current state even when a screen is first opened.
- CLI: `daemun share status [name] [--watch]`, `daemun agent list`.

### 20.2 Health checks
- Checks are made **only over idle connections that are already open**: FTP `NOOP`, SFTP `stat .`. No new connection is opened for a check (so it does not compete with `max_connections` and does not burden weak equipment).
- If there is no idle connection, no check is made and the last state is kept. However, in `failed`, one connection attempt is made at `next_try` (reconnection). FTP idle connections are closed after `idle_timeout` (60 seconds by default), so an unused FTP shared folder usually has no connection to check and keeps its last state. For SFTP, if the connection has already closed, it tries to reconnect.
- Option `health_interval` (60 seconds by default, `0` turns it off).
- The check task runs every second and runs separately per shared folder (so that a slow server does not block other checks, and checks of the same folder do not overlap).

### 20.3 Reconnection
- Options `reconnect = "auto" | "manual"` (default `auto`), `retry_max = "5m"`. The first wait is `retry_delay` (2 seconds by default), doubling on every failure.
- If disconnected while connected, it retries `retries` times and then becomes `failed` (absorbing momentary disconnects). If the server refuses the login or Daemun refuses the FTPS certificate, it becomes `failed` at once without retrying. In `failed`, when the next attempt time arrives, **only one** operation tries to connect once, and the rest fail immediately in the meantime.
- The state changes only from connection, login and check results. One file being missing or refused has nothing to do with the server's state.
- Changing these options counts as a change to the shared folder settings, so the pool and state start anew (`idle`).
- With `manual`, it becomes `disabled` after a failure, and does not try until an administrator does "Reconnect".
- "Reconnect": CLI `daemun share reconnect <name>`, API `POST /shares/{name}/reconnect`, web button. It empties the pool and tries once right away. Audit record `share-reconnect`.
- The state is held per pool by `Health` in `remote/health.rs`. There are only two check points, both where a connection is obtained: FTP `lease()` (**before** waiting on the connection count limit) and SFTP `conn()` (**before** the slot lock). If they were after the lock, every other operation would queue behind a connection attempt to a dead server, and they would not fail fast.
- Each whole connection attempt has a deadline. FTP: `connect_timeout×2 + command_timeout×2`; SFTP: `connect_timeout×2 + 60 seconds`. The FTP library waits for the welcome line, `FEAT` and `TYPE` without a time limit, so this keeps retries from staying in `connecting` against a server that accepts the connection but says nothing (for example, when another program holds the port).
- An operation that came in while the server was alive and was waiting for a free connection fails immediately, without trying to connect, if another operation recorded a disconnect in the meantime (`Ticket::recheck`). Otherwise every queued operation would wait on the dead server `retries` times.
- When an operation that was retrying is cancelled (the client disconnects), the mark is cleared so the next operation can try right away.

### 20.4 What SFTP users see while disconnected
- In the `failed`/`disabled`/`needs_trust` states, operations fail **immediately** with `SSH_FX_FAILURE` "remote share unavailable: <cause summary>". This keeps the client from appearing frozen while it waits `connect_timeout × retries` on a dead mount. SFTP v3 has a `NO_CONNECTION` response, but clients treat it as the whole session being dropped, so it is not used.
- The mount point itself still appears in listings (synthetic directory, §16.3). Entering it gives the error above. If it disappeared and reappeared, client bookmarks and sync tools would be confused.
- Once the `next_try` time has passed, the next operation doubles as the reconnect (only that one operation waits).

## 21. Live log

- A single tracing layer keeps recent logs in a fixed-size ring buffer (5,000 lines) and broadcasts them. The file log (§7.1) is unchanged.
- Web: the **Server log** screen (audit records are on the **Audit log** screen). For each line, messages are truncated at 8KB and field values at 2KB so the ring buffer does not exceed a few tens of MB (the file gets them as is). It is displayed live via SSE `GET /api/v1/logs/stream?level=..&share=..&user=..`, which first sends the buffer contents. Pause, level and target filters, search, download. Only administrators can view it. The stream subscribes first and then sends the buffer, so no lines in between are missed. If the reader falls behind, it is not dropped; a `skipped` event reports the number of lines skipped.
- CLI: `daemun log tail [-f] [-n 50] [--level warn] [--share nas] [--user alice] [--grep 530]`. The control pipe keeps its one-response-per-request format, and `-f` asks for "lines after this number" (`log_since`) every 0.5 seconds.
- Remote operations and checks run inside a `remote{share=...}` span. That is what allows filtering by shared folder. If the console and the file shared the span field formatting, color codes would get into the file, so the file side uses a field formatter of a different type.
- Detailed logging at runtime: `daemun log level remote=debug [--for 30m]` (the same choice on the web, `GET/PUT /api/v1/logs/level`), back with `default`. After the specified time it returns to the original level. When chasing connection problems, FTP commands and reply codes, TLS steps, and SSH authentication methods become visible. Changing the level writes an audit record `log-level`.
  - Short names: `remote`, `ftp` (including the FTP library), `sftp`, `ssh` (including russh), `web`. Other values are taken as `EnvFilter` directives as is. They are appended after the startup level (`DAEMUN_LOG`, or `info,russh=warn` if unset), so they can only ever make it "more detailed". The audit log is filtered separately, so changing the level does not turn it off.
  - If the startup level has a specific directive such as `russh=warn`, appending just `trace` does not make that target more detailed. To see russh, name it, as in `ssh=debug` or `russh=trace`.
  - A level change changes the filters of all three outputs, console, file and live log, together (`reload`). The FTP library logs through the `log` crate, so `LogTracer` is left open up to TRACE and filtering is left to the filter. That way a level raised at runtime also reaches the library's logs.
- Secrets do not reach this layer: passwords, keys and tokens are never logged in the first place (§16.9). The FTP library (suppaftp) logs every command it sends at trace level (`CC OUT: PASS <password>`), so the same function masks the message and fields for the live log, and the line just before writing for the console and file (`PASS`, `ACCT` → `***`). Tests check that the password is in neither the live log nor the file. Even at trace level, russh logs only the user name and authentication method, not the password.
- The library logs FTP replies as byte lists (`CC IN: [50, 50, 48, ...]`), so the live log shows them converted to text (`CC IN: 220 ...`). The file keeps them as is.

## 22. Self-update over SSH/SFTP

**Prerequisites**
- Only an installed service is updated. It is refused under `daemun run` (foreground) or when not installed.
- The administrator's account needs the `shell` right (§17). An administrator with the shell right can already run any program as the service account (LocalSystem), so running the uploaded exe's `--version` as the service account grants no new rights. Still, the run is limited to 10 seconds, with no standard input, and only up to 4 KiB of output is read.
- The update file path is a real Windows path, because shell commands run as the service on real paths (§17). There is no update upload through the web console.
- There is no automatic update that downloads new versions from the internet, and no Authenticode signature check.

**Flow**
1. Upload the new `daemun.exe` to your home over SFTP.
2. `ssh ops@server "daemun service update C:\sftp\ops\daemun.exe --sha256 <value> [--allow-downgrade]"`. `--sha256` is required for a new exe. Without it, the command fails and asks for the value from the release's `.sha256` file. The new exe runs as LocalSystem, so this keeps a file changed during upload from being accepted.
3. The installed exe path and `--data-dir` are taken not from the CLI itself but from the command line registered with the service (SCM `query_config`), split by `CommandLineToArgvW` rules. The installed version is read by running the installed exe's `--version`. The service exe name must be `daemun.exe` (otherwise refused). The same checks as `install` (`refuse_if_changeable`) are run again on the install folder and exe. If the folder permissions have changed, it is refused.
4. The candidate is **first** copied to the install folder as `daemun.new.exe`, and every check is made on that copy. The file uploaded to the home could change even after being checked, so this makes the checked file and the file to run the same. Not swapping in the home's file in place also avoids bypassing the folder protection that `install` requires. If a check fails, the copy is deleted.
   - Whether the file starts with `MZ` and the PE machine type is this build's CPU (x64 `0x8664`, arm64 `0xAA64`).
   - Whether the output `daemun X.Y.Z` of `<new exe> --version`, read as semver, is higher than the current version (with `--allow-downgrade`, lower or equal is fine).
   - The SHA-256 is computed and compared with `--sha256`.
5. `config.toml`, `users.toml`, `shares.toml` and `agents.toml` are copied to `backup\<time>\`, so that it can be rolled back even if the new version changes the format and rewrites them.
6. A detached helper process (the hidden subcommand `daemun service update-apply <id>`) takes over. It is launched with the same `spawn_detached` as the restart in §17 (`DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB`, no inherited handles), and the result goes to `logs\update.log`. The helper runs from the installed `daemun.exe` before the swap. A running exe can still be renamed, so it keeps running even after moving itself to `daemun.old.exe`. The point is that the rollback code does not depend on the new version's code.
   1. Stop the service
   2. Rename the running `daemun.exe` to `daemun.old.exe`, and `daemun.new.exe` to `daemun.exe`
   3. Start the service
   4. Probe: within 30 seconds, Running; `listen_addr` from `config.toml` (`0.0.0.0`→`127.0.0.1`, `::`→`::1`) and the port answer with an `SSH-2.0-` banner; and the version from the control pipe `status` is the new version. Retried every 0.5 seconds.
   5. On failure, roll back: stop the service, restore the exe and the configuration backup, and start. The configuration backup is restored only when the failure happened after the exe was swapped. If stopping the service fails, nothing is changed and it tries to start the previous version again.
- The path stays the same, so the process-based firewall rule (§10) also stays valid.

**Engine** (`daemun-core::update`, shared with agent updates)
- Service operations are wrapped in `trait ServiceControl { stop, start, probe }`. `start` waits until it becomes Running within 30 seconds.
- At each step, how far it got (`prepared → stopped → swapped → started → verified | rolled-back | failed`) is written to `update\state.json`. Even if the helper dies midway, the next run knows where it stopped.
- If the rollback also fails, the step is `failed`, and `update.log` gets the manual recovery steps (`sc stop`, put the working exe back as `daemun.exe`, copy the configuration from the backup folder, `sc start`).
- A build that failed to start is left as `daemun.failed.exe`. Leftover `daemun.new.exe` and `daemun.failed.exe` are deleted at the next update. `daemun.old.exe` is not deleted in advance; the rename in the swap step overwrites it. So `--rollback` remains available even if preparation fails.
- To keep two updates from overlapping, `update.lock` is created in the data folder. The lock contains a PID: first the CLI's PID, then handed over to the helper's PID once the helper is launched. If that process does not exist, the lock is considered stale and taken over.

**Rollback and status**
- `daemun service update --rollback`: puts `daemun.old.exe` through the same checks (no hash, lower versions allowed), renames it to `daemun.new.exe`, and feeds it to the same engine. So the version from before the rollback becomes `daemun.old.exe` again. Configuration from an earlier backup is not restored automatically (the current configuration is backed up, like any update). If preparation fails, `daemun.new.exe` is renamed back to `daemun.old.exe`.
- `daemun service update --status` shows a summary of `state.json` and the end of `logs\update.log`. `daemun status` has a `last update` line, and the `Status` JSON has `last_update`.
- Audit: the start is `update-start` (`update-rollback-start` for `--rollback`), with target `from -> to` and `sha256`, and the user from `DAEMUN_SSH_USER`. The result is `update-done` / `update-rollback` / `update-failed`. The helper does not write the audit file directly; when done, it hands the record to the service through the control pipe `Request::UpdateReport`. If it cannot connect, the service records the unrecorded completion state at its next start. "Recorded" is not a step but the `reported` field of `state.json`.
- **Agent updates**: `daemun agent update` (§18.7). Swap, verification and rollback use the same engine, and verification is "did it reconnect the tunnel with the new version".

**Tests**: unit tests of the candidate checks (bad header, exe without a version string, lower version, hash mismatch) and of the engine with a fake `ServiceControl` (normal swap, start failure → rollback, probe failure → rollback, start failure during rollback). Parts that need a real service are not in the automated tests.

## 23. Bulk upload of mount lists from CSV

**Format**
```csv
user,path,share,sub,perm
alice,/공용,pub,,r
alice,/장비A,dev-a,/out/alice,rw
bob,/공용,pub,,r
```
- Columns: `user,path,share,sub,perm` (header required; the order follows the header). `sub` may be empty.
- Encoding: if there is a BOM, it is followed (including UTF-16, Excel's "Unicode Text" save); otherwise it is read as strict UTF-8, and if that fails, as CP949. Excel on Korean Windows saves as CP949 unless "CSV UTF-8" is chosen, and names like `/공용` are the whole point.

**Applying**
- Modes:
  - `merge` (default): for each row, adds or changes that account's `(user, path)` mount. Other mounts stay as they are.
  - `replace`: for each account that appears in the CSV, replaces its mounts wholesale with the CSV contents. Accounts not in the CSV are not touched.
- **All rows are checked first** (nonexistent accounts or shared folders, invalid paths or rights, duplicate account and path, mount path conflicts), and errors are shown with row numbers. If there is even one error, nothing is changed.
- Applying first plans outside the lock (preview and error report), then plans again inside the account lock and applies at once (all or nothing). If an account or shared folder changed in the meantime and the replanned result has errors, it is refused with `conflict`.
- Audit record `mount-import`. `target` has the form `merge rows=2 users=alice bob`.
- Preview: shows, per account, what will be added, changed and deleted.

**Interfaces**
- CLI: `daemun user mount import <file.csv> [--replace] [--dry-run]`, `daemun user mount export [--user ..] > mounts.csv`.
- API: `POST /api/v1/mounts/import?mode=merge|replace&dry_run=true` (body `text/csv`), `GET /api/v1/mounts/export`.
- Web: "Import from CSV" on the accounts screen → choose file → preview table (error rows highlighted) → apply. The web uploads the file as is and the server decides the encoding, because the browser's `FileReader` cannot detect CP949 by itself.
- Exports carry a UTF-8 BOM so they open directly in Excel, and cells starting with `= + - @` get a leading `'` so they are not interpreted as formulas.
- Parsing, checking, planning and exporting are all in `daemun-core/src/mountcsv.rs`. The CLI's serverless path uses the same functions.

## 24. Web console terminal

- Opens a shell on the Daemun server itself and on agent servers from the web admin screen. The frontend is xterm.js (`@xterm/xterm` + `@xterm/addon-fit`, MIT), and the server is an axum WebSocket.
- **Off by default**: `[web].terminal` (default `false`) must be on. Change it with `daemun web terminal on|off` or on the web settings page (server administrators, password asked again); it writes an audit record `web-terminal-set`. Turning it off closes open terminals within seconds. An upgrade to 0.2.0 finds no such value, so the terminal ends up off. While off, the answer is 403 (`web_terminal_off`) even with the right.
- **Rights**: web administrators are not SSH accounts. Each web administrator account has a `terminal` right (off by default). `daemun admin add <name> --terminal`, `daemun admin set <name> --terminal true|false`, shown in `admin list`. `terminal = true` is written to `admins.toml` only when it is on. The administrator list on the web settings page changes it too (§12.4). `/auth/session` reports `terminal` so the SPA decides whether to show the menu.
- The server's own shell follows the same model as §17: `%ComSpec% /d`, ConPTY, job object, limited inherited handles, service account (LocalSystem). So the `terminal` right, like the `shell` right, is effectively server administrator rights (the screens and CLI help say so). It is opened with `shell::spawn_terminal`, which uses the same `sys::Child` as the SSH shell path (`shell::run`).
- The working folder is the data folder, and `DAEMUN_SSH_USER=web:<administrator>` is added to the environment. This lets `daemun service restart` and `update` inside the shell know they run inside a session (§17, §22), and the audit records who did it.

**Targets**
- The server-side abstraction is `daemun-server/src/terminal.rs` (`enum Target { Server, Agent(name) }`, `trait Terminals { targets(), open(target, size, by) }`, real implementation `LocalTerminals`). The web knows only this trait. `open` is async (boxed future), so it can wait while an agent target opens a tunnel channel. Terminal I/O is `TermIo` (a sender for input `Data` and `Resize`, a receiver for output `Data` and `Exit`), and dropping the input sender ends the whole job.
- `GET /api/v1/terminal/targets` (403 without the right): the first entry is always `{"id":"server","kind":"server"}`, followed by agents whose tunnel is connected and that allow shells (`--shell`), in name order, like `{"id":"agent:srv01","kind":"agent","name":"srv01"}`. An agent could be named `server`, hence the prefix.
- Agent targets: `LocalTerminals` holds the `Hub` received from `AdminService::agents()`, opens a PTY shell channel inside the tunnel with `Hub::open_shell(name, <web administrator name>, Grant { shell: true, nothing else }, cols, rows)`, and connects it to `TermIo` (channel output and stderr → `Data`, `exit-status` → `Exit`; dropping the input sender closes the channel and ends the shell on the agent side).
  - Checks before opening: 404 if there is no registered agent, 409 if the tunnel is down, 403 if the agent was enrolled without `--shell`. The agent also rechecks `--shell` and the grant on its side (§18.4).
  - The agent audits the shell under the web administrator's name (identity). The Daemun-side audit remains `web-terminal` and `web-terminal-end`, with `path` being `agent:<name>`.
  - The agent keeps only one grant per name, shared by all sessions of that name. So an administrator who has an SFTP account with the same name (case-insensitive) is not allowed to open an agent shell (403). This keeps that account from coming into the same agent with `ssh -J` and inheriting the shell grant.
  - If the tunnel drops or the agent's enrollment is revoked, the channel closes and the terminal ends (1000, no exit code).

**WebSocket** (`daemun-web/src/terminal.rs`)
- `GET /api/v1/terminal?target=<id>&cols=&rows=` (upgrade). Check order: session cookie (401) → `Origin` (403, audit `web-terminal-denied` "foreign origin") → `terminal` right (403, audit `web-terminal-denied`) → target (404 if missing) → upgrade. A WebSocket upgrade cannot carry the CSRF header, so it is protected by the `Origin` check + the session cookie (SameSite=Strict). `Origin` must equal `<http|https>://<Host header>` case-insensitively, and the scheme is decided by whether the console uses TLS.
- Frames: browser→server binary is keystrokes, text is JSON control (`{"type":"resize","cols","rows"}`). Server→browser binary is output, and at the end the close code gives the reason (1000 shell exited, 1001 server stopping, 4001 idle, 4003 right revoked or logged out, 4011 failed to start).
- Start failures are reported after the upgrade: the error text is written to the terminal and it closes with 4011, because a browser WebSocket cannot read an HTTP error body.
- Idle: closes after 15 minutes without browser input (keys or resize). Output alone continuing (`ping -t`) also counts as idle.
- While open, every 5 seconds it rechecks that the session is alive and that the administrator still exists and has the `terminal` right. If not, it closes (the same principle as "revoking disconnects" in §17). Logout (session deletion) is also caught here.
- Audit: `web-terminal` (target, start) and `web-terminal-end` (target, duration, reason). The user field is the web administrator's name.

**Screen** (`web/src/pages/Terminal.svelte`)
- Choose a target ("This server", "Agent <name>"), connect and disconnect, show the reason for closing. Every time the terminal closes, the list is reread, and if the chosen target has gone, it returns to "This server".
- xterm.js is loaded with a dynamic `import()` when the terminal is opened: `xterm-*.js` 330 KB (83 KB gzipped), `xterm-*.css` 4 KB, the fit add-on 1 KB. The first-screen bundle is 134 KB.
- **CSP**: xterm.js 6 writes theme and font size into `<style>` elements, which a CSP without `'unsafe-inline'` blocks. The CSP is kept as is, and the contents of those elements are moved into constructed style sheets (`document.adoptedStyleSheets`) and applied (`web/src/lib/cspStyles.ts`, updated with a MutationObserver). The screen is fine, but CSP refusal messages remain in the browser console. The 24-bit colors that the DOM renderer puts per cell as `style` attributes are blocked too, so truecolor output shows in default colors (`cmd.exe`'s 16 colors are classes, so they are unaffected).
- **Size**: the web terminal made `daemun.exe` (`x86_64-pc-windows-gnu` release) about 614 KiB larger. `web/dist` went from 1,048 → 1,384 KiB (the xterm chunk); the rest is the axum `ws` feature (tokio-tungstenite, sha1).

**Tests**: `daemun-web/src/tests.rs` starts the server over real TCP and, with a fake echo terminal and a WebSocket client, checks 403 for a different Origin and for no Origin, 401 without a cookie, 403 without the right, I/O and resize, exit code, idle 4001, right revoked and logout 4003, and that an `agent:srv01` target makes it into the list and through to `open`. `daemun-agent/tests/terminal.rs` uses an in-process agent to check the list (agents without `--shell` are left out), opening a shell, 403 without `--shell`, 404 for a nonexistent agent, removal from the list and 409 after the tunnel drops, and that the agent opens the next terminal even after input is closed.

## 25. Linux, macOS, Docker

The same crates also build on Linux and macOS. Code that differs per platform lives in `#[cfg(windows)]`/`#[cfg(unix)]` module pairs, and the names and signatures of the functions they export are kept the same.

| Topic | Windows | Unix (Linux, macOS) | File |
|---|---|---|---|
| Default data folder | `%ProgramData%\Daemun` | Linux `/var/lib/daemun`, macOS `/Library/Application Support/Daemun` (the agent uses `daemun-agent`/`DaemunAgent`) | `daemun-core/src/config.rs`, `daemun-agent/src/config.rs` |
| Data folder lock (§7.1) | ACL | `0700`. Refuses to start if owned by a user that is neither this account nor root | `daemun-core/src/acl.rs` |
| Control channel (§11) | Named pipe | `<data folder>/control.sock` (`0600`). The server accepts only root and its own uid via `peer_cred`, and the CLI sends only when the socket file's owner is root or its own uid. A stale socket that does not respond is deleted and recreated | `daemun-server/src/control.rs`, `daemun-core/src/ipc.rs` |
| Secrets (§16.9) | DPAPI | `<data folder>/secret.key` (32 bytes, `0600`) AES-256-GCM, associated data is the v2 entropy. The file format (`dpapi:v2:`) is the same. The key location is decided by `acl::secure_data_dir` | `daemun-core/src/secret.rs` |
| Handle-based file operations (§16.8) | `FILE_FLAG_OPEN_REPARSE_POINT`, `GetFinalPathNameByHandleW` | Opening the link itself: Linux `O_PATH\|O_NOFOLLOW`, macOS `O_EVTONLY\|O_SYMLINK`. Final path: `/proc/self/fd/N`, `F_GETPATH`. Deletion: `unlinkat` after checking on the parent folder fd that the device and inode match what was checked. Rename: `renameat2(RENAME_NOREPLACE)`, `renamex_np(RENAME_EXCL)` | `daemun-server/src/fs/win.rs` |
| Path comparison key | Lowercase, `\` | Case as is, `/`. Users cannot get out into a sibling folder that differs only in case | Same file |
| Shell (§17), web terminal (§24) | `cmd.exe`, ConPTY, job object | `$SHELL` (`/bin/sh` if unset). pty with `openpty` + `setsid` + `TIOCSCTTY`; without a pty, its own process group. `killpg(SIGKILL)` on termination | `daemun-server/src/shell.rs` |
| Shutdown signal | Ctrl+C, service control | Ctrl+C and SIGTERM (`daemun_server::shutdown_signal`) | `daemun-server/src/lib.rs` |
| Service | `daemun service` | systemd and launchd files (`packaging/linux`, `packaging/macos`). `daemun service` only prints guidance | |
| Firewall (§10), self-update (§22) | Supported | None | |
| Web console guidance text | Windows-based | `platform` (`windows`, `linux`, `macos`, `unix`), `container` (`/.dockerenv`, `/run/.containerenv`) and `data_dir` from `GET /api/v1/status` switch the example paths, shell account, port 22, restart method and firewall guidance. Older servers without these fields are treated as Windows | `daemun-core/src/api.rs`, `web/src/lib/platform.ts` |

**Docker**: the `Dockerfile` builds `web/dist` with Node, builds `daemun` and `daemun-agent` with Rust, and puts them in `debian:bookworm-slim`. A uid 10001 `daemun` account, `tini` as PID 1, volumes `/var/lib/daemun` and `/srv/sftp`, ports 2222 and 8022. `packaging/docker/entrypoint.sh` writes a configuration only when there is no `config.toml`: SFTP on `0.0.0.0:2222`, web console on `0.0.0.0:8022` (not loopback, so TLS is mandatory and it creates a self-signed certificate), and firewall management off. The CI `docker` job builds the image and checks it with `daemun status`.

**Tests**: CI runs the same checks on Windows, Ubuntu and macOS. The junction and `.lnk` tests are Windows-only; on Unix, `symlinks_lead_to_the_users_folders_only` in `tests/mounts.rs` tests link escapes, and `tests/shell.rs` and `terminal.rs` test the shell with `sh` syntax.

## 26. Languages

The admin console can switch between Korean (the default) and English, and language packs add more languages. The CLI, the server log and the API's `message` stay in English.

### 26.1 Source keys and language packs

- The console is written in Korean and looks up other languages by that Korean text (gettext style). Korean needs no pack.
  - `t("계정")`, `t("{name} 계정을 지웠습니다", { name })`. Counts use the `n` parameter and plural forms (`{"one": "...", "other": "..."}`, `Intl.PluralRules` categories).
  - When the same Korean needs different English in different places, use `tx("context", "계정")`. The pack key is `"context|계정"`; without it, the `t("계정")` message is used (gettext's msgctxt). The menu's "계정" is Accounts, `field|계정` in table headers and filters is Account, and audit log action names are `event|…` (what happened, such as Signed in or Folder created).
  - When a `<code>` or link sits inside a sentence, `parts("… {cmd} …")` splits it so the element goes in that slot. `{@html}` is not used.
  - The runtime is `web/src/i18n/index.svelte.ts`. Every `t()` reads the current language state, so changing the language redraws in place without reloading.
- A language pack is one JSON file per language.

  ```json
  { "lang": "ja", "name": "日本語",
    "messages": { "계정": "アカウント", "파일 {n}개": { "other": "{n} 件" } } }
  ```

- The built-in packs are `ko.json` (for the list, no messages) and, per group of screens, `en.common.json`, `en.accounts.json` and `en.server.json` in `crates/daemun-web/i18n/`. Files of one language merge in name order.
- **Add-on packs**: `<data folder>/i18n/*.json` is read at startup in name order. A new `lang` adds a language; an existing one overrides its messages. No rebuild is needed; edited packs show after a restart. A malformed pack (language tag, plural form names, value types, unknown fields) is logged as a warning and skipped, so one translation file never keeps the service from starting.
- A message missing from a pack shows in English, and failing that in the Korean source.

### 26.2 Server and choosing a language

| Path | Content |
|---|---|
| `GET /i18n/langs.json` | Language list `[{ lang, name }]` |
| `GET /i18n/<lang>.json` | That language's messages (merged) |

- The login page uses them, so they are open without a session, with `Cache-Control: no-cache`. They go through the same security headers and loopback `Host` check (§12.4) as every other response. The code is `daemun-web/src/i18n.rs`.
- The language picker is on the login page and at the bottom of the left menu. The choice is kept in `localStorage` (`daemun.lang`); without one, the console is in Korean. The chosen pack is loaded before the first draw, so Korean never flashes.
- During development Vite also proxies `/i18n` to `127.0.0.1:8022`.

### 26.3 Reason codes for server errors

API errors are `{code, message, reason?, params?}`. `code` is the kind (`not_found`, `conflict`, `invalid`, `forbidden`, `not_implemented`, `internal`) and sets the HTTP status. `message` is an English sentence that the CLI and logs use as is. `reason` is a stable code per error and `params` holds its values.

```json
{ "code": "not_found", "message": "no such user 'bob'", "reason": "user_not_found", "params": { "name": "bob" } }
```

- The reason codes are `Reason` in `daemun-core/src/reason.rs`, which defines the English sentence (`Display`) and the kind (`Reason::kind`) together. Core functions return `anyhow::Result` and carry a reason with `Err(Reason::X.into())`; `AdminError::from(anyhow::Error)` and `AdminError::invalid` find it again with `downcast_ref`.
- The console picks its text from `Record<Reason, Korean source>` in `web/src/lib/errors.ts` and fills the placeholders from `params`. An unknown reason (a newer server) or an error without one shows the kind's message followed by the server's English sentence in parentheses.
- Codes and value names are API: adding new ones is fine, but never rename one or reuse it with another meaning. Older clients without reasons only need `code` and `message` (including the CLI over the control channel). An unknown `reason` is dropped and the rest is read.
- `needs_terminal_right` was retired in 0.2.0 and is not reused. The right needed is a different one now, so a new code, `needs_server_right`, was added. Its `what` is a `Privilege` value (`home_folder`, `shell`, `agents`, `wide_account`, `share_folder`, `audit_prune`, `retention`, `web_access`, `web_terminal`, `administrators`, `firewall`, `agent_update`), which the console translates separately.
- Errors without a reason yet: internal errors, errors mostly seen from the CLI such as remote share options, agent tokens and update verification, per-line CSV import errors, and port change step messages. These show their English sentence as is.

### 26.4 Completeness checks

- `npm run check` runs `web/scripts/check-i18n.mjs`. Korean in `web/src` must be a double-quoted literal (a key); Korean in markup text, attribute values (`placeholder="…"`), template literals or single quotes fails. Each key needs an English message with the same `{placeholders}`, and the English pack must have no unused messages. A line containing `i18n-ignore` is skipped (a language's own name).
- `the_console_knows_every_reason` in `daemun-web` checks that every `Reason` code is in the `Reason` type of `web/src/api.ts`. The `Record<Reason, …>` in `errors.ts` makes a missing message a type error.
- The `i18n.rs` tests cover merging and overriding add-on packs and refusing malformed ones; `tests.rs` checks that packs are served without a session and that error responses carry `reason` and `params`.

### 26.5 Documents

User documents are written in Korean, with an English version next to each under the same name plus `.en.md` (`README`, `CONTRIBUTING`, `docs/DESIGN`, `docs/LOADTEST`, `docs/PERFORMANCE`, `packaging/docker/README`, `design/README`). Each starts with a language switch line. A change to the Korean version updates the English one in the same commit. Section numbers (§N) are the same in both.

## 27. Standalone clients

`daemun-ssh` and `daemun-sftp` are an SSH and an SFTP client that run from one file each, with nothing to install. Many Windows PCs still have no OpenSSH client, so the release zip carries both as `.exe` files. They connect to ordinary SSH servers as well as to Daemun. The server needs nothing new, since `daemun.exe` is one file already.

The code is `crates/daemun-client`. Both programs connect, check the host key and log in through one library call, `connect(&Options) -> Session`, and then open a program (`Session::run`) or SFTP (`Session::sftp`) on it. The crate does not depend on `daemun-server` or `daemun-web`. The programs are only in the zip, not in the MSI, the deb and rpm, or the Docker image. On Linux and macOS they can be built from source.

### 27.1 Commands

```
daemun-ssh  [options] [user@]host [command...]
daemun-sftp [options] [user@]host[:folder]
```

| Option | Meaning |
|---|---|
| `-p`, `--port` (also `-P`) | The port. The default is 22, so Daemun usually needs `-p 2222` |
| `-i`, `--identity <file>` | Private key to log in with. May be repeated. Without it, whichever of `~/.ssh/id_ed25519` and `id_rsa` exist |
| `--password-stdin` | Reads the password from the first line of stdin. The lines after it are input for the remote command or the batch |
| `--host-key ask\|accept-new\|strict` | What to do with an unknown server (§27.2). Default `ask` |
| `daemun-ssh -t`, `-T` | Always / never give the remote program a terminal. By default it gets one only when there is no command and this side is a terminal |
| `daemun-sftp -b <file>` | Reads commands from a file, one a line. `-` is stdin |

- **`daemun-ssh`**: runs the command if there is one, otherwise opens a shell. It connects stdin, stdout and stderr as they are and ends with the remote exit code. For a shell it puts the terminal in raw mode (and back at the end) and passes on window size changes. On Windows the console modes and the UTF-8 output code page are changed and restored in the same way.
- **`daemun-sftp`**: `ls`, `cd`, `pwd`, `get [-r]`, `put [-r]`, `mkdir`, `rmdir`, `rm`, `rename`, `lls`, `lcd`, `lpwd`, `help`, `exit`. Names with spaces go in quotes. `\` is an ordinary character, because Windows paths use it. There are no wildcards such as `*`.
- With `-b`, or when stdin is not a terminal, it is a batch. It stops at the first line that fails, says the line number and the reason, and ends with 1. Lines that begin with `#` are skipped. The file must be UTF-8.
- Exit code 255 means that the program could not start its work, because connecting, the host key or the login failed, or that the connection was lost.
- `get` and `put` overwrite existing files, and an interrupted transfer leaves what it had copied. Times and permissions are not carried over.

### 27.2 Host keys and login

- Server keys are kept in `~/.ssh/known_hosts`, in OpenSSH's format. Hashed lines are read too. Wildcard hosts and `@revoked` and `@cert-authority` lines are not interpreted.
- An unknown server: `ask` shows the SHA-256 fingerprint and records the key only after `yes`. It refuses when stdin is not a terminal. `accept-new` records it without asking, and `strict` refuses.
- **A key other than the recorded one is refused under every policy.** A key of another type counts as another key. There is no option that turns the check off. If the server's key was really replaced, delete its line from `known_hosts` by hand.
- Login tries public keys, then the password, then the questions the server asks (keyboard-interactive). The passphrase of a locked key in OpenSSH's format is asked for only after the server has said that it takes that key.
- Passwords are never taken as command arguments, only at the prompt or with `--password-stdin`.
- Names and messages from the server are shown with control characters replaced by `?`. The output of a remote shell or command is passed through as it is.
- **`get -r` does not trust the names the server gives.** Names with `/`, `\`, `..` or control characters are refused, and on Windows also drive letters, `:` streams and device names such as `CON`. Links to folders and anything that is not a regular file are left out as well. The rest is still downloaded, but if anything was left out, the reason is shown and the command fails at the end.

### 27.3 Algorithms

To reach older Linux systems and devices, the clients offer more than the Daemun server does, but nothing with SHA-1 or CBC. A server that takes only those cannot be reached.

| | Offered |
|---|---|
| Key exchange | `curve25519-sha256`, `ecdh-sha2-nistp256/384/521`, `diffie-hellman-group-exchange-sha256` (2048 bits and up), `group16` and `group18-sha512`, `group14-sha256` |
| Host keys, login keys | Ed25519, ECDSA (nistp256/384/521), RSA (SHA-2 signatures only) |
| Ciphers, MACs | `chacha20-poly1305`, `aes256` and `aes128-gcm`, `aes256/192/128-ctr`, HMAC-SHA2 |

For this the crate turns on russh's features `kex-dh`, `key-ecdsa`, `key-encryption` and `hash-sha1` (used only to read hashed `known_hosts` lines). Cargo merges the features of crates that are built together, so a server built with `cargo build --workspace` has them too. What the server offers is a fixed list (§5) and does not change.

### 27.4 Left out

Port forwarding, the SSH agent and agent forwarding, `~/.ssh/config`, connection sharing, wildcards and resuming transfers. Use OpenSSH or WinSCP for those. These programs only cover connecting and moving files on a PC that has neither.
