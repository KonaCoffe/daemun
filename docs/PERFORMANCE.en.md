[한국어](PERFORMANCE.md) | **English**

# Performance: how far it goes

When one Daemun gathers equipment logs and many people read them live, this document gives the range one gateway handles reliably
and what to choose beyond it. Every number comes from the [load test](LOADTEST.en.md).

## 1. Summary

The range of one gateway (one Daemun). **Stable** means p99 latency at or under 0.6 s with a 300 ms poll interval, no gaps and no errors,
with headroom. **Limit** is the last measurement that stayed under a p99 of 1 s.

| What grows | Equipment connection | Stable | Limit | Beyond it |
|---|---|---|---|---|
| Users (40 pieces of equipment) | FTPS | 60 users | 120 | Switch to SFTP or the agent (§2) |
| Users (40 pieces of equipment) | SFTP, agent | 240 users | 480 | Lengthen the poll interval, split gateways (§2) |
| Equipment (15–20 users) | FTPS | 160 pieces | 200 | Split gateways (§3) |
| Equipment (15–20 users) | SFTP | 200 pieces | 240 | Split gateways (§3) |

- The base load (40 pieces of equipment, 15–20 users, 10 pieces per user) is comfortable either way, at a p99 of about 0.35 s.
- The numbers come from Windows 11, Intel i7-14700K (28 threads), 64 GB of memory, **with the equipment and analyst emulators on the same
  PC** (§5). Real equipment is separate hardware, so the load on the gateway is smaller than here.
- Daemun stayed under 170 MB of memory even at the largest stage. Memory does not set the range.

## 2. Many users

40 pieces of equipment, each user polling 10 of them every 300 ms (Windows hardware, LOADTEST §9):

| Users | FTPS p99 | SFTP p99 | FTPS Daemun CPU | SFTP Daemun CPU |
|---:|---:|---:|---:|---:|
| 15 | 0.34 s | 0.34 s | 143% | 58% |
| 60 | 0.34 s | 0.33 s | 377% | 186% |
| 120 | 0.57 s | 0.35 s | 528% | 215% |
| 240 | **1.05 s** | 0.39 s | 567% | 326% |
| 480 | **1.62 s** | 0.60 s | 576% | 462% |
| 960 | **2.54 s** | **1.28 s** | 545% | 458% |

(100% CPU is one core. No stage had gaps or errors.)

**What to choose**

1. **Connect the equipment over SFTP.** FTPS opens a new data connection and TLS handshake for every read, so requests queue on the
   connections per piece of equipment (`max_connections`, default 4). SFTP carries every request over one connection per piece of
   equipment, uses about half the CPU for the same load, and holds up to 480 users.
2. **The agent, if you can install software on the equipment.** It holds up like SFTP (LOADTEST §8) and also works behind NAT and firewalls.
3. **Past that, lengthen the poll interval.** Changing the analysis tool's interval from 300 ms to 1 s cuts requests to a third and adds
   only the interval to the latency. For screens people watch, 1 s is often enough.
4. **Finally, split gateways** (§4).

With FTPS-only equipment and many users, Daemun sends identical requests to the equipment once even when many people read the same log
(DESIGN §16.6), so the load on the equipment hardly grows. What grows is the gateway's latency.

## 3. Many pieces of equipment (FTP servers)

20 users, each polling a quarter of all equipment every 300 ms (Windows hardware, LOADTEST §9):

| Equipment | Per user | FTPS p99 | SFTP p99 | FTPS Daemun CPU | SFTP Daemun CPU |
|---:|---:|---:|---:|---:|---:|
| 40 | 10 | 0.34 s | 0.32 s | 186% | 47% |
| 80 | 20 | 0.40 s | 0.36 s | 279% | 100% |
| 160 | 40 | 0.52 s | 0.40 s | 385% | 176% |
| 200 | 50 | 0.86 s | 0.48 s | 422% | 194% |
| 240 | 60 | **1.62 s** | 0.58 s | 415% | 202% |
| 280 | 70 | **3.51 s** | **2.05 s** | 348% | 159% |
| 320 | 80 | **5.89 s** | **4.47 s** | 261% | 169% |
| 480 | 120 | errors | errors | | |

(No stage had gaps. From 480 on there were 10-second timeouts.)

- With more equipment it **collapses at one point**, unlike users, where it slows down gradually.
- At the collapse Daemun's CPU went down, and even with the equipment emulator it stayed under a third of the PC. The cause is not CPU but
  the number of equipment connections or the emulator on the same PC (writing and reading hundreds of log files). Which one is not yet
  settled (§5).
- The request count alone does not decide it. 40 pieces of equipment with 240 users (8,000 polls a second) gave an SFTP p99 of 0.39 s,
  while 320 pieces with 20 users (5,300 a second) gave 4.47 s.

**What to choose**

1. **Split so that one gateway has at most 160 (FTPS) or 200 (SFTP) pieces of equipment.** Split along the lines that separate who
   watches what, such as line, building or process, and have users connect to their own area's gateway. Whatever the cause, it divides the
   load that grows with the equipment, so it is the surest choice.
2. **Connect over SFTP where the equipment supports it.** Latency is shorter for the same equipment count and Daemun uses half the CPU.
3. **If one person must watch several areas together, chain gateways** (§4).
4. Raising `max_connections` is not the answer. It does not reduce the load that comes from the number of equipment, and embedded FTP
   often allows only 2–4 connections.

## 4. Splitting and chaining gateways

| | Split | Chain |
|---|---|---|
| Layout | A Daemun per area; users connect to their own | A front Daemun mounts the area Daemuns as remote SFTP shares |
| Where users connect | Each area | The front only (one tree, like `/line-a/eq001`) |
| Account management | Each area | The front only (each area has one account for the front) |
| Latency | Unchanged | A few ms more for the extra hop |
| Failure scope | One area | All of it if the front stops; one area if its link to the front drops |
| Audit log | Per user in each area | Per user on the front only |
| Measured | §3's range per area | **Not yet measured** |

- Chaining can be built with what exists now (remote SFTP shares, DESIGN §16.7). The front keeps connections to a few areas instead of to
  the equipment, so its work looks like §2's "40 pieces of equipment, many users".
- Remote SFTP shares do not merge identical requests (LOADTEST §6), so user requests reach the areas undiminished. With many users, raise
  `max_connections` of the front's shares to 2–4.
- If each area has its own people, split. If one person needs several areas together, chain.

## 5. Test conditions and caveats

- **Measured on one PC.** The equipment emulator, Daemun and the analyst emulator share it. At the large stages the equipment emulator
  uses as much CPU as Daemun and keeps writing and reading hundreds of log files. Real equipment is elsewhere, so the real range may be
  wider than the tables. Measuring Daemun alone with the equipment emulated on another PC is still to do (LOADTEST §6).
- **One poll takes longer on Windows than on the Mac.** At the same base load one poll (poll99) took 49–63 ms on Windows and 2–5 ms on
  the Mac (Apple M4), and Daemun used 2–4 times the CPU on Windows. The tables above are Windows hardware; Mac numbers are in LOADTEST §4
  and §7.
- **No network latency.** If the equipment is far away with round trips of tens of ms, each poll takes that much longer and the range shrinks.
- Conditions behind the range: 300 ms poll interval, 3 lines per interval, `max_connections` 4 (FTPS) and 1 (SFTP), `list_cache` 0s, and
  open-and-close on every poll (`reopen`). Reading through a held handle (`handle`) gave the same latency at the base load.

## 6. Settings that move the range

| Setting | Effect |
|---|---|
| The analysis tool's poll interval | Longer means proportionally fewer requests and latency longer by the interval. The easiest adjustment |
| Equipment watched per user | User load grows with users × equipment per user ÷ interval |
| Share `max_connections` | Only within what the FTPS equipment allows. Shortens queues with many users but cannot move the equipment-count limit |
| Share `list_cache` | Matters only for equipment without `SIZE`. Then set it to `0s` so latency stays at the interval |
| Account mount permission `r` | Not about performance, but keeps equipment logs from being deleted or changed |

## 7. Known issues

- **480 users or more on Windows**: a `VirtualLock: locked page limit reached (256 pages)` warning appears. Memory holding SSH keys is
  locked so it is never written to the page file, and the SSH library (`russh-cryptovec`) caps that at 256 pages (1 MiB); no Windows
  setting raises it. Nothing stops working, but sessions that arrive past the cap have unlocked keys that can reach the page file. On
  servers with hundreds of concurrent connections, encrypt the page file so keys never rest on disk in the clear: run
  `fsutil behavior set EncryptPagingFile 1` from an administrator command prompt and restart (check with
  `fsutil behavior query EncryptPagingFile`). A change that lets the cap be set has been proposed to russh ([russh#880](https://github.com/Eugeny/russh/pull/880)).
- **One Daemun per Windows PC**: the control channel has one name per PC (`\\.\pipe\daemun-ctl`), so a second Daemun's CLI reaches the
  first server even with `--data-dir`. When splitting or chaining gateways, use separate machines.
