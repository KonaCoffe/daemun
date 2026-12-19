[한국어](LOADTEST.md) | **English**

# Load test: live viewing of equipment logs

This simulates collecting the logs of dozens of pieces of equipment through a single Daemun, read live by many people, to find how far it holds up without problems.
The test tools are in the repository (`scripts/loadtest.sh`, `scripts/loadtest-ladder.sh`, `crates/daemun-server/examples/equipment_bench.rs`) and can be rerun at any time.

## 1. Scenario

| Item | Value |
|---|---|
| Equipment | 40 units (baseline), one FTPS server each. Implicit TLS (port 990 style: TLS from the first byte of the connection) |
| Equipment log | `equip.log`, appended with 3 lines every 300ms. When it reaches its size it moves to `equip.log.1` and starts over (log rotation) |
| Gateway | Daemun. One FTPS remote shared folder per unit (`tls=implicit`, certificate fingerprint pinned), served over SFTP |
| Users | 15 (baseline). One SSH connection per account; all equipment mounted **read-only** (`r`) |
| How it reads | Like `tail -F`: checks the size every 300ms and reads only what was added. On rotation it finishes reading the old file, then moves to the new one |
| Overlapping reads | Each user watches 10 units, and ranges overlap with neighboring users. Several people read the same log at the same time |
| Resource caps | 700MB of memory for all test processes, 1GB of disk for the test folder. Exceeding either stops the test immediately |

### 1.1 What is measured

- **Latency (p50/p95/p99/max)**: from when the equipment wrote a line (`t=` in the line) to when the user received it. Since it checks every 300ms, **p99 of about 300ms is normal** (of which passing through Daemun takes a few ms).
- **Loss and duplication (gaps)**: per unit, the line number (`seq=`) must increase by 1. Missing or overlapping lines are counted. It must be 0 even during log rotation.
- **Errors**: failed SFTP requests, 10-second timeouts.
- **poll99**: p99 of the time one check (stat→open→read→close) took.
- **Resources**: Daemun RSS and CPU, total RSS of the test processes, size of the test folder.
- On the equipment side: number of connections, `RETR` and `SIZE/MLST/MDTM` received, and whether TLS sessions were resumed.

### 1.2 Pass criteria

0 errors, 0 loss, p99 at or under 1 second, within the memory and disk caps.

## 2. Setup

```
 N units (equipment_bench serve)            Daemun (release)                U users (equipment_bench tail)
 127.0.0.1:20990+i  implicit FTPS  <──FTPS──  shares eq000..eqN-1  <──SFTP──  analyst01..U, one SSH connection each
 equip.log 3 lines every 300ms, size rotation  account home + /eqNNN mounts (r)  each user checks K units every 300ms
```

- **Equipment simulator**: a simple FTPS server like real equipment FTP (USER/PASS/FEAT/PBSZ/PROT/TYPE/EPSV/PASV/SIZE/MDTM/MLST/REST/RETR/LIST/MLSD/ABOR). Data connections are TLS too. It uses a self-signed certificate, which Daemun trusts by pinning its fingerprint. `MLST=off` simulates equipment without MLST (vsftpd, many embedded FTP servers).
- **User simulator**: a russh/russh-sftp client. `MODE=reopen` opens and closes on every check; `MODE=handle` keeps one handle open and keeps reading (`tail -f` on sshfs, log viewers).
- **Daemun**: the real release executable, started with a temporary data folder and configured through the CLI (`share add`, `user add`, `user mount import`). The web console is turned off.

### 2.1 Differences from a real environment

- Instead of port 990 on a different IP per unit, it uses **different ports on 127.0.0.1** (from 20990). Adding addresses to the macOS loopback needs administrator rights. The implicit mode, where TLS starts from the first byte, is the same.
- The equipment, Daemun and users share the CPU of **a single PC** (Apple M4, 10 cores). In the large stages the equipment simulator uses as much CPU as Daemun, so the limit on a real server is higher than the tables show.
- There is no network latency (loopback). If real equipment is far away or slow, each check takes longer, and the throughput possible with the same number of connections drops accordingly (§5).

## 3. Running

```bash
cd web && npm ci && npm run build && cd ..
cargo build --release -p daemun
cargo build --release -p daemun-server --example equipment_bench
```

All stages at once (20 seconds per stage, stopping at the first stage that fails the criteria):

```bash
scripts/loadtest-ladder.sh
```

Stages are `equipment:users:equipment-per-user`. To change them:

```bash
STAGES="40:15:10 40:60:10 160:15:40" DURATION=30 scripts/loadtest-ladder.sh
```

Add `PROTO=sftp` to make the equipment SFTP servers, and `KEEP_GOING=1` to run to the end even past the criteria (for comparing the two):

```bash
for P in ftps sftp; do PROTO=$P KEEP_GOING=1 scripts/loadtest-ladder.sh; done
```

One condition in detail (prints latency and throughput every 10 seconds):

```bash
EQUIP=40 USERS=15 PER_USER=10 DURATION=120 scripts/loadtest.sh
```

| Variable | Default | Meaning |
|---|---|---|
| `EQUIP`, `USERS`, `PER_USER` | 40, 15, 10 | Number of units, number of users, units watched by one user |
| `DURATION`, `INTERVAL_MS`, `LINES` | 120, 300, 3 | Test duration (seconds), write/check interval, lines written per interval |
| `PROTO` | `ftps` | `sftp` makes the equipment SFTP servers (§7), `agent` runs a daemun-agent per unit (§8) |
| `MODE` | `reopen` | `handle` reads with a handle kept open |
| `MLST` | `on` | `off` simulates equipment without MLST |
| `LIST_CACHE`, `MAX_CONN` | `0s`, 4 | FTPS share options `list_cache`, `max_connections` |
| `SFTP_CONN` | 1 | SFTP share option `max_connections` |
| `CAP_KB` | auto | Log rotation size. Chosen to fit within 1/3 of the disk cap |
| `MEM_LIMIT_MB`, `DISK_LIMIT_MB` | 700, 1024 | Stop when exceeded (exit code 2) |
| `BIN` | `target/release` | Location of the `daemun` and `daemun-agent` executables (for comparing with another version) |
| `WORK` | temporary folder | Data folder, equipment logs, output of each process (`tail.out`, `equip.out`, `daemun.out`) |

## 4. Results (2026-12-19, branch `linux-macos-docker`)

### 4.1 Problems found on the first run

| Condition | Symptom | Cause |
|---|---|---|
| Equipment without MLST, default settings (`list_cache` 5 seconds) | **p99 5.1 seconds**. New lines appear up to 5 seconds late | Without MLST, the file size was looked up in the parent folder listing, and listings are cached for 5 seconds. The design (§16.6) said to use `SIZE`+`MDTM` first, but the implementation was missing |
| Reading with a handle kept open | Only **6 lines** received in 20 seconds. No new lines after that | A handle that had reached the end once never saw content added afterwards |
| 40 units, 120 users | 900 errors (10-second timeouts), poll99 10 seconds | Requests queued on the 4 connections per unit (`max_connections`). If 30 people read the same log, the same request goes to the unit 30 times |
| 40 units, 240 users | 7,394 errors, throughput collapsed to 600 lines/s | Same as above. Even with 16 connections it collapsed at 240 users |
| (Found while fixing the above) several connections opening FTPS data connections at once | `522 TLS session reuse required on data connection` | The connections of a shared folder shared one TLS session cache, so a data connection could resume the session of a **different** control connection. This fails on servers that check it, like the vsftpd default (`require_ssl_reuse=YES`) |

### 4.2 What was fixed (DESIGN §16.6)

1. **stat uses `SIZE`+`MDTM`**: even without MLST, it asks the equipment for the size directly. The cached listing is used only for folders or when there is no `SIZE`.
2. **A handle at the end checks again**: reading past the end asks for the size again and, if it grew, continues reading. A handle that has read to the end returns its connection to the pool. Holding a handle for a long time doesn't block connections.
3. **Identical requests go to the equipment only once**: while waiting for a connection, if the same stat (same path) or the same tail read (same path and offset, within the last 256KB) overlap, only one is sent and the answer is shared. A request only joins one that hasn't been sent yet, so the answer it gets is no older than if it had asked alone. When idle nothing is batched and behavior is unchanged.
4. **A separate TLS session cache per connection**: a data connection always resumes its own control connection's session.

Tests were added for all of these: 3 `remote::batch` unit tests, `MDTM` reply parsing, following a growing file with an open handle in `tests/remote.rs` (4 handles following a growing log together), and 6 concurrent FTPS downloads.

### 4.3 Results by stage after the fixes

`scripts/loadtest-ladder.sh`, 20 seconds per stage, share options at defaults (`max_connections` 4, `list_cache` 0s):

| Units | Users | Units per user | Lines/s | p99 ms | poll99 ms | Loss | Errors | Daemun MB | Verdict |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| 40 | 15 | 10 | 1,483 | 298 | 4 | 0 | 0 | 40 | Pass |
| 40 | 15 | 40 (everyone, all) | 5,938 | 302 | 13 | 0 | 0 | 42 | Pass |
| 80 | 15 | 20 | 2,968 | 298 | 6 | 0 | 0 | 45 | Pass |
| 160 | 15 | 40 | 5,936 | 301 | 14 | 0 | 0 | 55 | Pass |
| 40 | 30 | 10 | 2,980 | 300 | 5 | 0 | 0 | 44 | Pass |
| 40 | 60 | 10 | 6,023 | 299 | 15 | 0 | 0 | 52 | Pass |
| 40 | 120 | 10 | 12,254 | 720 | 449 | 0 | 0 | 70 | Pass (before the fix: 900 errors) |
| 40 | 240 | 10 | 29,216 | 1,323 | 829 | 0 | 0 | 100 | Slow (before the fix: 7,394 errors) |

- **Baseline (40 units, 15 users)**: p99 298ms at a 300ms interval; Daemun adds around 4ms per check. In a continuous 2-minute test, 0 loss and 0 errors out of 180,000 lines, Daemun CPU 33% (a third of one core), memory 40MB.
- **More equipment**: all 15 users passed up to 160 units. At 320 units (15 users, 80 per user) p99 was 0.87 seconds with no errors or loss, but the PC's CPU was 95% busy and the equipment simulator was using 380%. The limit was the PC.
- **More users**: no change in latency up to 60. At 120, latency grew but with 0 errors. At 240, p99 was 1.3 seconds with no errors or loss, over the 1-second criterion. The PC's CPU was nearly 90% busy at that point.
- **Log rotation**: 40 units, all 15 users reading all 40 units, 600 rotations (every 64KB). 0 loss.
- **Open handle, equipment without MLST**: both p99 300ms, 0 errors under baseline conditions.
- **Resources**: even at the largest stage, Daemun 100MB, all test processes under 240MB (cap 700MB), test folder under 25MB (cap 1GB). No stage stopped at a cap.
- All data connections on the equipment side were opened with TLS session resumption (0 full handshakes).

## 5. Operating guidelines

If the equipment supports both FTPS and SFTP, **SFTP is recommended** based on the comparison in §7.


- **Even if the equipment FTP doesn't support MLST**, logs show up live as long as it has `SIZE`. If the equipment has no `SIZE` either, turn the listing cache off with the share option `list_cache = "0s"` to bring latency down to the check interval.
- **Number of connections (`max_connections`, default 4)**: when many people watch the same unit at once, requests are batched, so the load on the equipment doesn't grow. But if the equipment is far away (round trips of tens of ms) and each check takes long, 4 may not be enough. Raise it within the number of concurrent connections the equipment FTP allows. Embedded FTP servers often limit connections to 2–4.
- **Check interval**: if analysis tools check more often than every 300ms, latency stays the same and only the load grows.
- **Read-only**: with the account mount set to `r`, equipment logs can't be deleted or modified (the test was configured this way).

## 6. Remaining work

- Verify against real equipment FTP (especially embedded servers with connection limits) and real per-unit IPs on port 990.
- Run the equipment and user simulators on a different PC from Daemun to measure Daemun's own limits. This also tells whether the collapse at 200–280 pieces of equipment on Windows hardware (§9) comes from Daemun or from the emulator on the same PC.
- Request batching is not applied to remote SFTP shares (§16.7) (this scenario was FTPS).

## 7. FTPS vs. SFTP

Under the same conditions, only the equipment was switched to SFTP servers (`PROTO=sftp`). The equipment simulator exports the same logs over read-only SFTP (SSH host key fingerprint pinned, `host_key`). Daemun's remote SFTP shares use the defaults (one SSH connection per share, §16.7). Both were run for 20 seconds per stage, to the end with `KEEP_GOING=1` (2026-12-19, same PC).

| Units | Users | Per user | FTPS p99 | SFTP p99 | FTPS poll99 | SFTP poll99 | FTPS Daemun CPU | SFTP Daemun CPU | FTPS MB | SFTP MB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 40 | 15 | 10 | 294 | 294 | 5 | 2 | 33% | 25% | 40 | 43 |
| 40 | 15 | 40 | 301 | 300 | 14 | 2 | 150% | 76% | 42 | 43 |
| 160 | 15 | 40 | 297 | 297 | 15 | 2 | 148% | 76% | 55 | 72 |
| 320 | 15 | 80 | **737** | 298 | 445 | 2 | 367% | 120% | 86 | 112 |
| 40 | 60 | 10 | 297 | 296 | 15 | 2 | 167% | 79% | 52 | 54 |
| 40 | 120 | 10 | **816** | 298 | 582 | 1 | 422% | 129% | 70 | 67 |
| 40 | 240 | 10 | **1,193** | 297 | 750 | 3 | 432% | 191% | 100 | 95 |
| 40 | 480 | 10 | **1,633** | 298 | 1,023 | 3 | 454% | 414% | 136 | 125 |
| 40 | 960 | 10 | **2,279** | **903** | 1,421 | 591 | 460% | 551% | 235 | 225 |

(p99 and poll99 in ms. At every stage both had 0 loss and 0 errors. Bold marks values noticeably over the 300ms check interval.)

- **Under baseline conditions (40 units, 15 users), both are sufficient.** p99 equals the check interval (300ms) with no difference.
- **SFTP latency didn't grow up to 480 users.** FTPS grew from 120 and passed 1 second at 240. Under the same load, Daemun CPU with SFTP is also around half.
- **320 units (15 users)**: FTPS p99 0.74 seconds, SFTP 0.30 seconds.
- **SFTP also grew to 0.9 seconds at 960 users.** Daemun was using 5.5 cores and the whole PC was almost fully loaded.
- **Open handle (`MODE=handle`)**: SFTP also p99 298ms, 0 errors. The SFTP relay passes the read offset straight through to the remote, so the problem fixed for FTP (§4.1) never existed there.

### 7.1 Why they differ

Requests received by the equipment over 20 seconds with 40 units and 15 users:

| | Connections | What the equipment receives per check | 20-second total |
|---|---:|---|---|
| FTPS | 46 | 2 control commands (two `MLST`s: size check and check on open) + **1 new data connection** (including a TLS resumption handshake) + `RETR` | `RETR` 9,142, `MLST` 18,442, TLS resumptions 9,141 |
| SFTP | 40 | 4 requests on the same SSH connection (stat, open, read, close) | open 9,156, read 9,156, stat 9,311 |

- **FTPS opens a new data connection for every read.** The TCP connection and TLS handshake use CPU on both Daemun and the equipment, and with one transfer per control connection, the number of concurrent reads is bound by the number of connections (`max_connections`). As more people join, a queue for connections forms (request batching shortens this queue and prevents errors, but the latency remains).
- **SFTP sends many requests at once over one connection.** All users' requests flow mixed over one SSH connection per unit, with no new connections or handshakes.
- The load on the equipment is also smaller with SFTP. The FTPS equipment performed over 9,000 TLS handshakes in 20 seconds.

### 7.2 Things to watch with SFTP

- With one SSH connection per unit, if that connection drops, everyone reading that unit waits until it reconnects (§20 reconnection).
- Under very heavy load (960 users in this test), encryption on a single SSH connection can become the bottleneck. If needed, raise the share option `max_connections` to 2–4.
- On first registration, the equipment's host key must be checked and trusted (`share test` → `share trust`, §16.7). This test put the fingerprint directly in the `host_key` option.

## 8. Agent: before and after removing the inner SSH

Agent shares used to open one more inner SSH layer inside the outer SSH connection to carry SFTP (encrypting twice). Since both ends of the channel through which Daemun reads its own shared folder are the same party, it was changed to carry SFTP directly without the inner SSH (DESIGN §18.1). Older agents don't advertise support, so they still connect over inner SSH as before.

`PROTO=agent`: one `daemun-agent` is registered and run per unit (`--export logs=<equipment log folder>:r`), and the agent reads the log files directly. "Before" ran the `daemun` and `daemun-agent` from commit `29b0ee0` under the same conditions (`BIN=`). Each agent takes about 9MB, so the equipment was kept at 40 units and only users were increased.

| Units | Users | Per user | Before p99 | After p99 | Before Daemun CPU | After Daemun CPU | Before Daemun MB | After Daemun MB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 40 | 15 | 10 | 296 | 299 | 22% | 17% | 45 | 39 |
| 40 | 15 | 40 | 295 | 297 | 52% | 46% | 45 | 39 |
| 40 | 60 | 10 | 298 | 296 | 52% | 44% | 52 | 46 |
| 40 | 120 | 10 | 298 | 299 | 104% | 86% | 61 | 55 |
| 40 | 240 | 10 | 298 | 297 | 239% | 194% | 79 | 73 |
| 40 | 480 | 10 | Stopped | 638 | — | 287% | — | 118 |
| 40 | 960 | 10 | Stopped | Stopped | — | — | — | — |

(p99 in ms. Every measured stage had 0 loss and 0 errors. "Stopped" means the total memory of the test processes exceeded the 700MB cap and the test stopped.)

- **Latency**: up to 240 users, both before and after stay at the check interval (300ms). There is no difference in this range.
- **Daemun CPU dropped by 15–20%.** Why not half: Daemun's work still includes the user-side SSH (user → Daemun); only the inner encryption on the agent-side leg went away. The agent side also no longer handles inner SSH, but that is not included in this table.
- **Memory**: Daemun dropped by about 6MB, and for the test as a whole, "before" hit the 700MB cap first at 480 users. After the change, 480 users ran and the cap was hit at 960. That is the amount the inner SSH sessions (connection state, buffers) used to take.
- **p99 0.64 seconds at 480 users**: latency caused by 40 agents, Daemun and the user simulator sharing the CPU of one PC (the SFTP equipment at the same stage was 0.30 seconds; the SFTP equipment simulator is one process, but there are 40 agents).

### 8.1 The three approaches compared (40 units)

| Users | FTPS p99 | SFTP p99 | Agent p99 | FTPS CPU | SFTP CPU | Agent CPU |
|---:|---:|---:|---:|---:|---:|---:|
| 15 | 294 | 294 | 299 | 33% | 25% | 17% |
| 120 | 816 | 298 | 299 | 422% | 129% | 86% |
| 240 | 1,193 | 297 | 297 | 432% | 191% | 194% |

These were measured separately on the same day on the same PC. Under the 15-user baseline all three are sufficient, and as users increase, SFTP and the agent hold up about equally. If you can install software on the equipment and it sits behind NAT or a firewall, use the agent; if the equipment provides an SFTP server, use SFTP; if neither, FTPS.

## 9. Windows hardware (2026-12-19, v0.1.0 installed)

Windows 11 Pro, Intel i7-14700K (28 threads), 64 GB of memory. The stages of §4 and §7 ran against the v0.1.0 `daemun.exe` installed
from the MSI, using `scripts/loadtest.ps1` (§9.1), plus stages that hold 20 users and add equipment. The equipment emulator, Daemun and
the analyst emulator share one PC. Each stage ran 20 seconds, and no stage had gaps. The ranges drawn from this are in
[PERFORMANCE.en.md](PERFORMANCE.en.md).

### 9.1 Running

It runs in Windows PowerShell 5.1 with `equipment_bench.exe` (same folder) and the installed `daemun.exe`. On Windows the control channel
has one name per PC (`\\.\pipe\daemun-ctl`), so a test Daemun cannot run next to the installed service. `-StopService` stops the
service for the test and starts it again afterwards.

```powershell
.\loadtest.ps1 -Stages "40:15:10 40:60:10 40:240:10" -Proto ftps -Duration 20 -KeepGoing -StopService
.\loadtest.ps1 -Equip 40 -Users 15 -PerUser 10 -Proto sftp -StopService -Work C:\bench\w1   # keeps the work folder and logs
```

Besides the columns of `loadtest.sh` it shows the CPU of the equipment emulator (`equipCPU`) and the analyst emulator (`tailCPU`).

### 9.2 More users (40 pieces of equipment)

| users | per user | FTPS p99 | poll99 | Daemun CPU | MB | SFTP p99 | poll99 | Daemun CPU | MB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 15 | 10 | 335 | 63 | 143% | 24 | 342 | 49 | 58% | 12 |
| 15 | 40 | 356 | 83 | 361% | 26 | 341 | 68 | 198% | 14 |
| 30 | 10 | 332 | 74 | 252% | 17 | 330 | 35 | 132% | 13 |
| 60 | 10 | 339 | 83 | 377% | 22 | 331 | 49 | 186% | 34 |
| 120 | 10 | 565 | 368 | 528% | 32 | 354 | 70 | 215% | 41 |
| 240 | 10 | **1,054** | 659 | 567% | 59 | 388 | 117 | 326% | 44 |
| 480 | 10 | **1,616** | 1,004 | 576% | 93 | 600 | 411 | 462% | 76 |
| 960 | 10 | **2,538** | 1,540 | 545% | 167 | **1,284** | 818 | 458% | 145 |

(ms. Bold values are over one second. No stage had errors.)

Against the Mac (§4.3, §7), one poll (poll99) at the base load takes 49–63 ms on Windows and 2–5 ms on the Mac, and Daemun uses 2–4 times
the CPU on Windows. Past 120 users the two latencies come close, because the FTPS data-connection queue sets them.

### 9.3 More equipment

15 users:

| equipment | per user | FTPS p99 | poll99 | Daemun CPU | SFTP p99 | poll99 | Daemun CPU |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 80 | 20 | 368 | 109 | 185% | 367 | 81 | 100% |
| 160 | 40 | 491 | 239 | 301% | 410 | 144 | 152% |
| 320 | 80 | **3,630** | 2,612 | 285% | **4,533** | 2,537 | 110% |

20 users, each watching a quarter of the equipment:

| equipment | per user | FTPS p99 | poll99 | Daemun CPU | emulator CPU | SFTP p99 | poll99 | Daemun CPU | emulator CPU |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 40 | 10 | 342 | 56 | 186% | | 319 | 30 | 47% | |
| 80 | 20 | 402 | 132 | 279% | | 356 | 67 | 100% | |
| 160 | 40 | 521 | 327 | 385% | | 401 | 118 | 176% | |
| 200 | 50 | 856 | 562 | 422% | 390% | 476 | 221 | 194% | 149% |
| 240 | 60 | **1,617** | 957 | 415% | 367% | 577 | 382 | 202% | 152% |
| 280 | 70 | **3,509** | 2,559 | 348% | 326% | **2,048** | 1,498 | 159% | 124% |
| 320 | 80 | **5,886** | 5,264 | 261% | 256% | **4,467** | 3,373 | 169% | 142% |
| 480 | 120 | 17,973, 91 errors | | 63% | | 15,160, 76 errors | | 49% | |
| 640 | 160 | 2,922 errors | | 22% | | 2,994 errors | | 12% | |

(200–320 were measured again separately; the first run at 320 gave FTPS 4,923 and SFTP 4,541 ms. From 480 on the errors are 10-second timeouts.)

- Adding equipment does not slow things gradually: they collapse at one point (FTPS 200–240, SFTP 240–280).
- At the collapse Daemun's CPU drops, and with the emulator it stays under a third of the PC. The number of user requests does not explain it
  either (40 pieces of equipment and 240 users poll 8,000 times a second, yet SFTP p99 is 388 ms). Whether the cause is the number of
  equipment connections itself or the same-PC emulator writing and reading hundreds of log files is not settled (§6).

### 9.4 Other observations

- When the analyst emulator disconnects at the end of a stage, a `russh_sftp::server: I/O: broken pipe` warning is left per user. These are not errors during the test.
- From 480 users on, `russh_cryptovec ... VirtualLock: locked page limit reached (256 pages)` appeared. The limit for locking SSH key
  buffers in memory (`russh-cryptovec`'s 256 pages) was exceeded; nothing stops working, but those buffers can reach the page file. What to do is in PERFORMANCE §7.
- On the equipment side every TLS session after the first was resumed (§4.2).
