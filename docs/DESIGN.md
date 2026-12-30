**한국어** | [English](DESIGN.en.md)

# Daemun — 설계 문서

> **Daemun** (대문) — the front gate to your goatgan.
> Lightweight self-hosted SSH/SFTP server for Windows Server
> Rust · russh + russh-sftp · 자체 계정 · CPU only · MIT

---

## 1. 이름

| 항목 | 값 |
|---|---|
| 제품명 | **Daemun** — '대문'(집과 곳간으로 들어가는 정문)이면서 영어로는 *daemon*으로 읽힘. 인증을 거쳐야 들어오는 SSH 서버이자 백그라운드 서비스라는 두 뜻을 함께 담음 |
| 곳간 | `goatgan` — 파일이 쌓이는 창고, Daemun은 그 창고의 정문 |
| 실행 파일 | `daemun.exe` 하나 (서버 + CLI + 서비스 + 내장 웹 UI). 다른 서버에 두는 `daemun-agent.exe`(§18), 단독 클라이언트 `daemun-ssh.exe`·`daemun-sftp.exe`(§27) |
| 웹 관리 UI | `http://127.0.0.1:8022/` (SPA, 실행 파일에 내장) |
| Windows 서비스 이름 | `Daemun` (표시 이름: `Daemun SSH/SFTP Server`) |
| 서비스 계정 | `LocalSystem` 하나 (선택지 없음, §3) |
| SFTP 계정 | Daemun 자체 계정(`users.toml`). Windows 계정·AD와 무관하게 별도 관리 |
| 데이터 경로 | `%ProgramData%\Daemun\` |
| 제어 파이프 | `\\.\pipe\daemun-ctl` |
| 방화벽 규칙 그룹 | `Daemun` |

작명 규칙: 한국어 단어를 소리 나는 대로 로마자로 쓰되, 영어 단어가 겹쳐 읽히게 한다 (goatgan ⊃ *goat*, daemun ≈ *daemon*).

---

## 2. 목표 / 비목표

### 목표
1. Windows Server 2016 / 2019 / 2022 / 2025 (x86_64)에서 **단일 실행 파일**로 동작 (설치 없이 실행 가능, MSVC 정적 CRT)
2. **SFTP 중심** SSH 서버 (russh + russh-sftp)
3. **자체 계정/비밀번호** — Windows 계정·AD와 무관하게 Daemun이 별도 관리(Windows에 계정을 만들지 않음), 사용자별 가상 루트(chroot)
4. 실행 방식: **단독 실행(foreground)**, **Windows 서비스**. 관리는 **SPA 웹 UI + CLI** (별도 GUI 프로그램 없음)
5. **GPU 없는 환경** — 서버 쪽에는 렌더링이 없고 암호화도 CPU만 사용. 웹 UI는 아무 PC의 브라우저에서 열면 되므로 서버에 GPU나 데스크톱 환경이 필요 없음 (Server Core 포함)
6. **런타임 포트 변경** (세션 끊김 없음) + **프로세스(프로그램) 기반 Windows 방화벽 규칙** 자동 연동
7. 가볍게: 대기 상태 메모리 수십 MB 이하, 외부 런타임·DB 없음
8. **가상 폴더** — 여러 로컬·원격 저장 위치를 사용자 트리에 마운트, 원격 **FTP/FTPS/SFTP 서버 중계**, 심볼릭 링크·정션·바로가기 연결, 홈·공유 폴더 용량 제한 (§16)

### 비목표
- 계정별 Windows 사용자로 셸 실행(셸은 계정에 `shell` 권한을 준 경우에만, 서비스 계정으로 실행, §17)
- 포트 포워딩, X11, agent forwarding (에이전트로 가는 `ssh -J`만 예외, §18.5)
- 일반 계정의 공개키 인증 (공개키는 에이전트 연결에만 쓴다)
- SSH 로그인 실패 IP 자동 차단 (§15.2)
- Windows 계정/AD 연동, LDAP
- 클러스터링
- 웹 UI를 통한 파일 브라우징/업로드 (웹 UI는 관리 전용)
- FTP·FTPS·WebDAV로 **접속을 받는 것** (클라이언트 쪽 프로토콜은 SFTP 하나. FTP는 Daemun이 원격 서버에 붙는 쪽으로만 쓴다, §16)
- SMB에 별도 자격 증명으로 접속 (§16.5)
- S3·Azure Blob 백엔드 (`opendal`은 MSRV와 exe 크기, 직접 구현은 서명·목록·멀티파트 부담 때문에 두지 않는다)

---

## 3. 전체 구조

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

**핵심 원칙**
- **실행 파일은 하나**다. 웹 UI 정적 파일(HTML/JS/CSS)은 빌드할 때 `daemun.exe` 안에 넣는다. 설치나 외부 런타임(Node, IIS)이 필요 없다.
- 관리 기능은 **`AdminService` 한 곳**에만 구현한다. 웹 API(`/api/v1`)와 CLI용 파이프는 이 서비스를 부르는 얇은 어댑터다. 그래서 웹과 CLI가 할 수 있는 일이 대부분 같다.
- 설정과 계정 파일의 **쓰기 주체는 하나**(실행 중인 서버)다. 서버가 꺼져 있을 때만 CLI가 파일을 직접 고친다(오프라인 모드).
- 서비스 계정은 **LocalSystem 하나**다. 까닭과 줄인 권한은 §6에 있다. SFTP 계정은 Windows 계정이 아니므로 계정별 접근 제어(홈 감옥, `rwdm` 권한)는 Daemun이 직접 하고, 경로 방어는 Vfs 검사(§8.3)에 달려 있다.

---

## 4. 워크스페이스 구성

```
daemun/                       # 저장소 루트
├─ Cargo.toml                 # [workspace], 버전은 여기 한 곳 (§14.1)
├─ LICENSE                    # MIT
├─ deny.toml                  # cargo-deny: 라이선스 허용 목록
├─ .cargo/config.toml         # msvc 대상 crt-static
├─ .github/workflows/ci.yml
├─ crates/
│  ├─ daemun-core/           # 공용: config, users, shares, agents, remote 옵션, vfs, ipc, firewall, acl, lnk, mountcsv, update
│  ├─ daemun-server/         # russh / russh-sftp 핸들러, ListenerManager, AdminService, ControlServer, fs, remote, shell, terminal
│  ├─ daemun-web/            # axum 웹 서버: /api/v1, SSE, WebSocket 터미널, 관리자 로그인, 내장 SPA 제공
│  ├─ daemun/                # bin: daemun.exe (CLI + run + service + update)
│  ├─ daemun-agent/          # bin: daemun-agent.exe (§18)
│  └─ daemun-client/         # bin: daemun-ssh.exe, daemun-sftp.exe (§27)
├─ web/                      # SPA 소스 (Svelte + Vite) → web/dist 를 daemun-web이 내장
└─ packaging/
   ├─ about.toml, about.hbs  # cargo-about 고지 템플릿
   ├─ notes/<tag>.md         # 릴리스 노트
   └─ scripts/{package.sh, thirdparty.sh}
```

### 주요 의존성

| 용도 | crate | 비고 |
|---|---|---|
| SSH | `russh` | 서버·클라이언트, 암호 백엔드 `ring` (Windows 빌드에 CMake/NASM 불필요) |
| SFTP | `russh-sftp` | `server::Handler` 구현, 원격 SFTP 중계에는 클라이언트 |
| 비동기 | `tokio` (rt-multi-thread, net, fs, sync, signal) | 워커 스레드 수 = `min(코어 수, 8)` |
| 비밀번호 | `argon2` | Argon2id, CPU 전용 |
| 설정 | `serde`, `toml` | |
| 로그 | `tracing`, `tracing-subscriber` | 날짜·크기로 나누는 파일 쓰기는 직접 구현(`retention.rs`) |
| 서비스 | `windows-service` | SCM 등록/제어 |
| Win32 / COM | `windows`, `windows-sys` | 방화벽(INetFwPolicy2), 파일 ACL, 파이프 보안 설명자, DPAPI, ConPTY |
| CLI | `clap` (derive), `rpassword` | |
| 웹 서버 | `axum` (`ws` 포함), `tower-http` | REST API + SSE + WebSocket |
| 정적 파일 내장 | `rust-embed` | `web/dist`를 exe에 포함, 없는 경로는 `index.html`로 (SPA 라우팅) |
| TLS | `tokio-rustls`, `rustls-native-certs` | 웹 콘솔 TLS(PEM 인증서·키 지정), FTPS |
| FTP | `suppaftp` (`tokio-rustls-ring`), `encoding_rs` | 원격 FTP/FTPS 중계, 이름 인코딩 |
| 웹 세션 | `cookie`, `rand` | 서버 메모리 세션, HttpOnly 쿠키 |
| SPA | Svelte 5 + Vite (TypeScript), xterm.js | 빌드 결과 gzip 수십 KB, 터미널은 따로 나눈 청크 |
| 취소/수명 | `tokio-util` (`CancellationToken`) | |

> **라이선스**: 프로젝트는 MIT. russh 계열은 Apache-2.0이고 MIT 프로젝트와 함께 쓸 수 있다. `cargo-deny`로 허용 목록(MIT, Apache-2.0, BSD-2/3, ISC, Zlib, Unicode-3.0)을 강제하고, 패키징할 때 서드파티 고지를 만든다(§14).

---

## 5. CPU only 고려 사항

| 영역 | 결정 |
|---|---|
| 암호 | 우선순위: `chacha20-poly1305@openssh.com`, `aes256-gcm@openssh.com`, `aes*-ctr`. MAC은 HMAC-SHA2. 모두 CPU 연산 |
| 키 교환 | `curve25519-sha256`만 |
| 제안 목록 | 서버, SFTP 중계, 에이전트가 모두 `daemun_server::ALGORITHMS`를 쓴다. russh의 기본 목록은 함께 빌드한 크레이트가 켠 feature(단독 클라이언트, §27.3)에 따라 달라지므로 쓰지 않는다. `daemun-client/tests/server_offers.rs`가 목록을 지킨다 |
| 호스트 키 | Ed25519 하나 |
| 비밀번호 해시 | Argon2id `m=19 MiB, t=2, p=1` (OWASP 권장선). **동시 해시 연산 수를 세마포어로 제한**(기본 `코어 수 / 2`) — 로그인 폭주가 CPU를 다 먹지 않게 |
| 파일 I/O | `tokio::fs` (내부적으로 blocking pool). 요청당 읽기 최대 256 KiB, SFTP 패킷 최대 크기는 russh-sftp 기본값 사용 |
| 관리 UI | 웹 UI라서 서버는 JSON과 정적 파일만 보낸다. 화면 렌더링은 접속한 브라우저가 하므로 서버에 GPU나 데스크톱 환경이 필요 없음 |
| 스레드 | `worker_threads = min(코어 수, 8)` |

> Server Core(데스크톱 없는 설치)에서도 웹 UI는 다른 PC의 브라우저로 열 수 있다. 웹 UI를 끈 환경(`[web].enabled = false`)에서는 CLI로 관리한다.

---

## 6. 실행 모드와 CLI

```text
daemun [--data-dir <DIR>] ...                         # 데이터 폴더 (또는 DAEMUN_DATA_DIR)
daemun run                [--port <PORT>]             # 단독 실행 (콘솔, Ctrl+C로 종료). --port는 이번 실행만
daemun service install|uninstall|start|stop|restart|status   # install은 LocalSystem으로 등록
daemun service update <exe> --sha256 <hex> [--allow-downgrade] | --rollback | --status   # §22

daemun status                                         # 포트, 세션 수, 대문, 버전, 마지막 업데이트
daemun port get
daemun port set <PORT>    [--no-firewall]             # 런타임 포트 변경 + 방화벽 확인
daemun firewall set [--remote <LIST|any|private>] [--manage true|false]   # §10
daemun firewall sync|remove                           # 규칙을 현재 설정에 맞춤 (멱등) / 제거
daemun gate open|close                                # §15.1

daemun user add <NAME>    --home <DIR> [--perm rwdm] [--quota <크기>] [--shell] [--key <FILE>] [--key-only] [--password-stdin]
daemun user set <NAME>    [--home ..] [--perm ..] [--quota ..] [--shell true|false] [--agents a,b] [--key-only true|false]
daemun user passwd|del|enable|disable <NAME>
daemun user key list|add|del <NAME> ...               # SSH 공개 키 (§8.2)
daemun user list
daemun user mount list|add|set|del|import|export ...  # §16.11, §23

daemun share add|set|del|list|test|trust|status|reconnect ...   # §16.11, §20
daemun quota rescan
daemun log tail [-f] ... | daemun log level ...       # §21

daemun session list
daemun session kick <ID>

daemun admin setup-code                               # 첫 관리자를 만들 일회용 코드 (§12.4)
daemun admin add <NAME>   [--server] [--terminal] [--password-stdin]   # 웹 UI 관리자 계정
daemun admin set <NAME>   [--server true|false] [--terminal true|false]
daemun admin passwd|del <NAME>
daemun admin list
daemun admin url                                      # 웹 UI 주소 출력
daemun web terminal       [on|off]                    # 웹 터미널 (§24, 기본 꺼짐)

daemun hostkey                                        # SHA256 지문 출력
daemun agent add|list|del|rekey|update ...            # §18
```

- 모든 관리 명령은 먼저 파이프로 실행 중인 서버에 요청한다. 파이프가 없으면(서버 꺼짐) 설정 파일을 직접 고치는 **오프라인 모드**로 처리하고 그 사실을 출력한다.
- 비밀번호는 인자로 받지 않는다(명령 기록·프로세스 목록 노출 방지). 대화형 입력(`rpassword`) 또는 `--password-stdin`.
- 관리자 권한이 필요한 명령(`service *`, `port set`, `firewall *`, `user add --home`의 ACL 부여)은 권한 상승 여부를 확인하고, 없으면 명확한 오류를 낸다.
- 웹 콘솔에서 할 수 없는 것은 둘이다: `run`과 `service *`(콘솔을 제공하는 서비스 자신을 설치·중지·교체한다), `admin setup-code`(서버를 관리할 수 있음을 증명하는 코드라 서버에서만 만든다). 나머지는 CLI와 콘솔이 모두 한다.

**서비스 계정이 LocalSystem인 까닭**: 다음이 모두 되려면 관리자 수준의 계정이 있어야 한다.
- 실행 중에 Windows 방화벽 규칙을 만들고 고친다(§10).
- 서비스 자신을 멈추고 `Program Files`의 exe를 바꾼다(셀프 업데이트, §22).
- 관리자가 고른 어느 폴더든 홈이나 공유 폴더로 쓴다. 가상 계정(`NT SERVICE\Daemun`)이면 폴더마다 ACL을 고쳐야 하고, 이미 설치한 서버의 홈이 열리지 않는다.
- 도메인에서는 컴퓨터 계정으로 SMB 공유에 붙는다(§16.5).

그래서 계정은 그대로 두고 토큰을 줄인다. 서비스(에이전트도)는 시작하면 쓰지 않는 특권을 토큰에서 **지운다**(`daemun-core/src/privileges.rs`, `SE_PRIVILEGE_REMOVED`라 되살릴 수 없다). 남기는 것은 `SeChangeNotify`, `SeCreateGlobal`, `SeCreateSymbolicLink`, `SeImpersonate`, `SeShutdown`뿐이고, `SeDebug`, `SeLoadDriver`, `SeTcb`, `SeBackup`, `SeRestore`, `SeTakeOwnership` 등은 없다. 셸, 웹 터미널, 업데이트 도우미도 이 토큰을 물려받는다. 지우지 못하면 경고를 남기고 계속 뜬다. **남는 위험**: LocalSystem은 여전히 `Administrators`에 속해 서비스를 등록하거나 고칠 수 있으므로, 이것은 피해를 줄이는 조치이지 `shell`·웹 터미널 권한을 안전하게 만드는 경계가 아니다(§13).

---

## 7. 설정과 데이터

### 7.1 디렉터리
```
%ProgramData%\Daemun\
├─ config.toml
├─ users.toml                # SFTP 사용자
├─ admins.toml               # 웹 UI 관리자 (SFTP 사용자와 분리)
├─ shares.toml               # 공유 폴더(로컬·원격), 원격 비밀번호는 DPAPI 암호화 (§16.2)
├─ agents.toml               # 등록한 에이전트 (§18.3)
├─ usage.toml                # 용량 사용량 캐시 (§16.10)
├─ hostkeys\ssh_host_ed25519_key
├─ logs\daemun.YYYY-MM-DD.log, daemun.YYYY-MM-DD.N.log, restart.log, update.log
├─ audit\audit-YYYY-MM-DD.jsonl   # 감사 기록, 한 줄에 JSON 하나, UTC 날짜
├─ backup\<시각>\            # 셀프 업데이트 전 설정 백업 (§22)
└─ update\state.json         # 셀프 업데이트 진행 상태 (§22)
```
ACL: `SYSTEM`, `Administrators` 모든 권한 / 그 외 접근 없음(`D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`). 로그 파일과 감사 기록 파일의 보관은 아래 "보관"을 따른다.

**보관** (`daemun-server/src/retention.rs`): 감사 기록은 `audit/audit-YYYY-MM-DD.jsonl`, UTC 하루에 한 파일이다. 서버 로그는 `logs/daemun.YYYY-MM-DD.log`로 시작해, 파일이 `log_file_max_mb`를 넘으려 하면 같은 날의 `daemun.YYYY-MM-DD.1.log`, `.2.log` …로 이어 쓴다. 한 줄(이벤트 하나)은 나뉘지 않는다. 다시 시작하면 오늘의 마지막 파일에 이어 쓴다. 이 이름 꼴만 다루고 `restart.log`·`update.log`는 건드리지 않는다.
- 자동: 서버가 시작할 때, 그 뒤 매시간, 보관 설정을 바꿨을 때 `[retention]`대로 정리한다. 먼저 `*_days`보다 오래된 날의 파일을 지우고(오늘 파일은 남긴다), 이어서 모두 합친 크기가 `*_max_mb`를 넘으면 가장 오래된 파일부터 지운다. 크기 기준에서는 가장 새 파일(지금 쓰는 파일)만 남기므로, 디버그 수준으로 하루 만에 많이 쌓여도 오늘의 앞쪽 파일부터 지워져 전체가 `log_max_mb` 안에 머문다. 0은 제한 없음. 실제로 지운 것이 있을 때만 감사 기록 `log-prune`(peer `retention`)을 남긴다.
- 실행 중 변경: CLI `daemun log retention [--audit-days N] [--audit-max-mb N] [--log-days N] [--log-max-mb N] [--log-file-max-mb N]`, 웹 `GET/PUT /api/v1/logs/retention`과 **설정 › 로그 보관**. `config.toml`에 저장하고, 파일 크기는 다음 줄부터, 정리는 바로 새 기준을 따른다. 서버가 멈춰 있으면 CLI가 파일만 고친다. `log_file_max_mb`는 `log_max_mb`보다 클 수 없다. 보관을 줄이면 감사 기록이 지워질 수 있으므로 웹에서는 서버 관리자(§12.4)만 바꿀 수 있고, 감사 기록 `retention-set`이 남는다.
- 감사 기록 항목의 `target`·`detail`은 4KB, `action`은 128바이트에서 자른다.
- 수동: CLI `daemun log usage`, `daemun log prune {audit|server} --keep-days N`(서버가 멈춰 있으면 파일을 직접 다룬다), 웹 `GET /api/v1/logs/storage`, `POST /api/v1/logs/prune {kind, keep_days}`와 감사 기록·서버 로그 화면의 "보관" 영역. `keep_days`는 1 이상(오늘 포함 N일 남김). 감사 기록을 지우는 것은 흔적을 지우는 일이므로 웹에서는 서버 관리자(§12.4)만 할 수 있고, 언제나 감사 기록 `log-prune`이 오늘 파일에 남는다.
- 조회: 감사 기록 조회(`AuditLog::query`)는 날짜 파일을 뒤에서부터 64KB씩 읽어 최신 항목부터 돌려주고, `limit`(기본 500, 최대 5,000)에 차거나 `from`보다 이른 항목을 만나면 멈춘다. 메모리는 돌려주는 항목만큼만 쓰고, 64KB가 넘는 줄은 읽지 않고 건너뛴다.

- 서비스 설치 때만이 아니라 **폴더에 무언가를 쓰는 모든 경로가 쓰기 전에** 잠근다(`acl::secure_data_dir`): `daemun run`, `user`·`share`·`port`·`firewall`·`admin`(서버가 없으면 파일을 직접 고친다), `hostkey`, 서비스 시작, 에이전트의 `enroll`·`run`·서비스 시작. 없으면 만든다. `ProgramData`는 `Users`에게 읽기와 만들기를 물려주므로, 잠그기 전에 쓰면 호스트 키와 계정 파일을 다른 사용자가 읽을 수 있다.
- 권한 상승 상태(또는 SYSTEM)면 소유자를 `Administrators`로 바꾼다. 권한 상승 없이 실행하면 소유자는 그대로 두고 실행한 계정에도 모든 권한을 준다. 그러지 않으면 자기 폴더를 읽지 못한다. 이때 폴더 소유자가 실행한 계정도 관리자도 아니면 거부한다(소유자는 언제든 잠금을 풀 수 있다).
- 잠근 뒤 `SYSTEM`·`Administrators`·`TrustedInstaller`(권한 상승 없이 실행했으면 실행한 계정도)가 아닌 소유자의 파일이 있으면 믿지 않고 거부한다. 관리자가 아닌 사용자가 미리 넣어 둔 계정이나 호스트 키일 수 있다. 서비스는 이때 시작하지 않는다.
- 이미 잠긴 폴더(소유자가 맞고 ACL이 같음)는 소유자와 ACL만 읽고 넘어간다. 그래서 명령마다 불러도 싸다.

### 7.2 `config.toml`
```toml
[server]
listen_addr       = "0.0.0.0"
port              = 2222        # 22는 Windows 내장 OpenSSH와 충돌하기 쉬움
idle_timeout_secs = 900         # 0이면 끔
max_connections        = 512    # 동시 연결(로그인 전 포함), 0이면 제한 없음
max_connections_per_ip = 32     # 한 주소의 동시 연결, 0이면 제한 없음
login_timeout_secs     = 60     # 이 안에 로그인하지 않으면 끊음

[auth]
max_attempts_per_conn = 3       # 연결 하나가 틀릴 수 있는 비밀번호 수 (§15.2)
max_failures_per_ip   = 20      # 창 안에 이만큼 실패한 주소는 창이 지날 때까지 거부, 0이면 끔
failure_window_secs   = 600
hash_concurrency      = 0       # 0 = 코어 수 / 2

[firewall]
manage    = true
rule_name = "Daemun SSH"
remote    = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7,fe80::/10"   # 기본은 사설 IP 대역. 모두 허용은 "any" (§10)

[web]
enabled  = true
listen   = "127.0.0.1:8022"     # 기본은 로컬만. 외부에 열려면 tls_cert, tls_key 또는 allow_http 필요
# tls_cert = 'C:\certs\web.pem'
# tls_key  = 'C:\certs\web.key'
allow_http = false              # true면 인증서 없이 HTTP로 외부에 여는 것을 허용 (§12.4)
session_ttl_secs = 28800
terminal = false                # 웹 터미널 (§24)

[retention]                     # §7.1 보관. 0이면 제한 없음
audit_days     = 365
audit_max_mb   = 4096           # 감사 기록 전체
log_days       = 30
log_max_mb     = 2048           # 서버 로그 전체
log_file_max_mb = 100           # 서버 로그 파일 하나. 넘으면 같은 날의 다음 파일로
```
처음 실행할 때 기본값으로 만든다. 로그 수준은 설정 파일이 아니라 환경 변수 `DAEMUN_LOG`(기본 `info,russh=warn`)와 실행 중 변경(§21)으로 정한다.

### 7.3 `users.toml`
```toml
[[user]]
name      = "alice"
hash      = "$argon2id$v=19$m=19456,t=2,p=1$..."
home      = 'D:\sftp\alice'
perm      = "rwdm"        # r=읽기 w=쓰기 d=삭제/이름변경 m=디렉터리 생성
enabled   = true
shell     = true          # 선택, §17
quota     = "10GB"        # 선택, §16.10
agents    = ["srv01"]     # 선택, §18.5
keys      = ["ssh-ed25519 AAAA... alice@pc"]   # 선택, SSH 공개 키 (§8.2)
key_only  = true          # 선택, 비밀번호 로그인을 받지 않음

[[user.mount]]            # 선택, §16.2
path  = "/공용"
share = "pub"
perm  = "r"
```
쓰기는 **임시 파일에 쓴 뒤 이름 바꾸기로 원자적 교체**. 서버는 메모리에 `RwLock<Arc<UserDb>>`로 들고 있다가 변경 시 통째로 교체한다.

**비밀번호 규칙** (SFTP 계정과 웹 관리자, `users::validate_password`): 10자 이상, 대문자·소문자·숫자·그 밖의 글자 가운데 두 가지 이상, 서로 다른 글자 5개 이상, 계정 이름(3자 이상일 때)을 포함하지 않음. 새로 정할 때만 본다. 이미 저장된 비밀번호는 그대로 쓸 수 있다. 정기 교체는 강제하지 않는다.

---

## 8. SSH / SFTP 계층

### 8.1 접속 흐름
```
TCP accept ─▶ 대문 확인(§15.1) ─▶ russh::server::run_stream
   ─▶ auth_password ─▶ (세마포어) Argon2id 검증, 또는 auth_publickey
   ─▶ channel_open_session ─▶ subsystem_request("sftp")
   ─▶ russh_sftp::server::run(channel.into_stream(), SftpHandler{ fs })
```

### 8.2 SSH 핸들러
- `auth_password`: 해시 세마포어를 얻은 뒤 `spawn_blocking`으로 검증한다. 없는 사용자도 더미 해시로 검증해 응답 시간을 같게 한다(계정 존재 여부 노출 방지). 거절할 때마다 russh가 1초 기다린다(`auth_rejection_time`).
- `auth_publickey`: 계정에 등록한 공개 키(`users.toml`의 `keys`)와 `agent:<이름>` 계정(에이전트 터널, §18)의 키를 받는다. Ed25519, ECDSA(P-256/384/521), 2048비트 이상 RSA만 등록할 수 있고 계정마다 64개까지다. `authorized_keys`의 옵션(`command=` 등)은 지원하지 않으므로 옵션이 있는 줄은 거부한다. `key_only`면 비밀번호를 틀린 것과 똑같이 거부하고, 키가 하나도 없으면 켤 수 없다. 키를 빼거나 `key_only`를 켜면 그 계정의 세션을 끊는다.
- `subsystem_request("sftp")`: 인증된 계정의 마운트 테이블(`fs::UserFs`)로 SFTP 핸들러를 띄운다.
- SFTP 채널의 요청은 4 MiB까지 미리 읽어 둔다(`read_ahead.rs`). russh는 연결 하나를 루프 하나로 읽으므로, 답을 보내려고 클라이언트의 창이 열리기를 기다리는 동안 요청 큐가 차면 창을 여는 메시지도 읽지 못해 전송이 멈춘다. 클라이언트가 EOF를 보내면 `exit-status` 0을 보내고 닫는다. 없으면 OpenSSH `scp`가 실패로 끝난다.
- `shell_request` / `exec_request`: `shell` 권한이 있는 계정만 (§17).
- SSH keepalive는 보내지 않는다. russh가 인증 전에도 보내면 비밀번호를 기다리는 OpenSSH 클라이언트가 연결을 끊기 때문이다. 죽은 연결은 TCP keepalive(60초)로 찾는다.

### 8.3 가상 파일시스템(Vfs) — 경로 감옥
SFTP 경로(`/a/b.txt`)를 사용자 홈 아래 실제 경로로 바꾸는 유일한 통로. **Windows 특유의 우회 경로를 전부 막는 것이 핵심**이다.

| 검사 | 이유 |
|---|---|
| `\` 포함 경로 거부, `/`만 구분자로 인정 | 클라이언트가 Windows 구분자를 섞어 우회 |
| `.`/`..`를 문자열 수준에서 정규화, 루트 위로 못 올라감 | 디렉터리 탈출 |
| 이름에 `:` 거부 | NTFS 대체 데이터 스트림(`file:stream`), 드라이브 문자 |
| `CON, PRN, AUX, NUL, COM1-9, LPT1-9` (확장자 포함) 거부 | 장치 이름 |
| 이름 끝의 `.`과 공백 거부 | Win32가 조용히 잘라내서 다른 파일을 가리킴 |
| `\\?\`, `\\.\`, UNC, 드라이브 절대경로 거부 | 경로 주입 |
| 링크·정션·바로가기는 따라가되 **최종 경로가 사용자의 마운트 안일 때만 허용**, 권한은 대상 마운트 기준 (§16.8) | 홈 안에 만든 정션으로 밖을 가리키는 공격 |
| 최종 경로를 `GetFinalPathNameByHandleW`로 다시 확인해 홈 접두어 검사 | TOCTOU 완화의 마지막 방어선 |
| 대소문자 구분 없이 비교 | NTFS 기본 동작 |

서버는 LocalSystem으로 돌고 SFTP 계정은 Windows 계정이 아니므로, 파일 접근에 대한 OS ACL은 계정을 구분하지 못한다. **로컬 마운트 루트 밖으로 나가지 못하게 하는 것은 이 검사뿐**이다. 경로 처리는 두 층으로 나뉜다(§16.3–16.5): 정규화와 마운트 선택은 모든 백엔드 공통이고, 위 표의 Windows 전용 검사(장치 이름, `:`, 재분석 지점, 최종 경로 접두어)는 local 백엔드가 마운트 루트마다 적용한다. 원격 백엔드의 경계는 원격 계정 권한이다(§16.6). 경로 탈출(`..`, `\`, 드라이브, `:` 스트림, 장치 이름, 링크·정션)은 통합 테스트로 고정한다.

### 8.4 셸/exec는 권한을 준 계정만
자체 계정은 Windows 계정이 아니다. 셸을 열면 **서비스 계정 권한으로** 명령이 실행되어 계정 분리가 의미 없어진다. 그래서 셸과 `exec`는 기본으로 거부하고, 관리자가 계정에 `shell` 권한을 준 경우에만 허용한다. 서비스 재시작·상태 확인 같은 서버 관리용이다. 자세한 내용은 §17.

### 8.5 SFTP 연산 매핑
| SFTP | 구현 | 필요 권한 |
|---|---|---|
| open(read) / read / opendir / readdir / stat / lstat / fstat / realpath | 마운트별 백엔드 (§16.4) | r |
| open(write/create/trunc/append) / write / setstat(크기·시각) | local은 `OpenOptions`, 원격은 백엔드 | w |
| remove / rmdir / rename | `remove_file`, `remove_dir`, `rename` (덮어쓰기 금지) | d |
| mkdir | `create_dir` | m |
| readlink / lstat | 링크 대상을 가상 경로로 (§16.8) | r |
| symlink | 기본 거부, 공유 폴더 옵션으로 같은 마운트 안만 허용 (§16.8) | w |

- 핸들 테이블: 세션당 상한 256개.
- 권한 비트(`permissions`): Windows에는 없으므로 파일은 읽기 전용 속성 기준으로 `0o644`/`0o444`, 디렉터리는 `0o755`, 링크는 `0o777`로 보여준다.
- 모든 쓰기/삭제/이름 변경은 감사 로그에 남긴다 (`user, ip, op, path, bytes, result`).

---

## 9. 런타임 포트 변경

### 9.1 ListenerManager
russh의 `run_on_address` 대신 **직접 `TcpListener`로 accept 루프**를 돌리고, 받은 스트림을 `russh::server::run_stream`에 넘긴다. 그래야 리스너만 교체하고 기존 세션은 유지할 수 있다. 리스너마다 자기 accept 루프가 있고, 넘겨받은 연결은 따로 돌기 때문에 리스너를 멈춰도 세션은 영향을 받지 않는다.

```rust
impl ListenerManager {
    /// 1단계: 새 포트 bind (실패하면 여기서 끝, 아무것도 안 바뀜)
    pub async fn prepare(&self, port: u16) -> io::Result<SocketAddr>;
    /// 옛 리스너 accept만 중지. 기존 세션은 계속 유지
    pub async fn commit(&self) -> Result<SocketAddr>;
    /// 실패 시: 새 리스너 닫고 원상 복구
    pub async fn abort(&self);
}
```

### 9.2 2단계 전환 순서 (`daemun port set 2022`)
```
웹 UI / CLI ── PUT /api/v1/port {2022} 또는 파이프 SetPort ──▶ AdminService

AdminService (서버 프로세스 안에서 순서대로 실행)
1. bind 0.0.0.0:2022                 → 실패(AddrInUse 등)하면 여기서 끝
   (2222, 2022 둘 다 listen)
2. 방화벽 규칙이 있고 맞는지 확인 (규칙은 프로세스 기준이라 새 포트도 이미 열림)
3. 새 포트 자가 확인 (127.0.0.1:2022 접속 → SSH 배너 수신. 대문이 닫혀 있으면 연결이 받아지는지만 본다)
4. config.toml 저장, 2222 accept 중지
5. 방화벽 규칙 다시 확인 (실패는 알리기만 하고 되돌리지 않음)

진행 상황은 단계마다 SSE(`/api/v1/events`의 `port_step`)로 웹 UI에 보낸다.
```
- 2~4단계 중 하나라도 실패하면 새 리스너를 닫고 원상태로 돌린다. 저장을 먼저 하므로 저장 실패 때도 옛 리스너는 살아 있다.
- **이미 연결된 세션은 끊기지 않는다**(옛 포트에서 accept만 멈춤).
- 같은 요청을 두 번 보내도 결과가 같다 (현재 포트와 같으면 아무것도 하지 않음).
- `--no-firewall`이거나 `[firewall].manage = false`면 2·5단계를 건너뛴다.
- 바인드 실패가 `WSAEACCES`이면 Hyper-V/WinNAT가 예약한 포트 범위일 수 있다고 안내한다.

---

## 10. Windows 방화벽 연동 (프로세스 기반)

### 10.1 규칙 형태
**프로그램 경로 + 프로토콜**(서비스 모드는 서비스 SID까지)로 지정한 인바운드 허용 규칙 한 개만 관리한다. **포트는 지정하지 않는다.** 다른 프로세스는 같은 포트를 잡아도 열리지 않고, `daemun.exe`가 듣는 포트만 열린다. 그래서 포트를 바꿔도 규칙을 고칠 필요가 없고, 옛 포트는 듣기를 멈추는 순간 닫힌 것과 같다. 웹 관리 화면을 루프백이 아닌 주소에 열면 그 포트도 이 규칙으로 허용된다.

| 속성 | 값 |
|---|---|
| Name | `Daemun SSH` (설정 가능) |
| Grouping | `Daemun` |
| ApplicationName | `daemun.exe`의 전체 경로 (`std::env::current_exe` → 정규화) |
| ServiceName | 서비스 모드일 때 `Daemun` (이 서비스 SID일 때만 허용) |
| Protocol | TCP (6) |
| LocalPorts | `*` (모든 포트: 프로세스가 듣는 포트만 의미가 있음). 포트를 지정한 옛 규칙은 다음 동기화 때 `*`로 넓힌다 |
| RemoteAddresses | `[firewall].remote` (기본은 사설 IP 대역) |
| Direction / Action | Inbound / Allow |
| Profiles | 모든 프로필 |

### 10.2 구현
- `windows` crate의 COM API: `INetFwPolicy2` → `Rules()` → `INetFwRules::Item(name)`.
- **멱등 동기화**: 규칙이 있으면 속성만 맞추고, 없으면 만든다. 같은 이름 규칙이 여러 개면 모두 지우고 하나를 새로 만든다.
- 규칙 이름이 아니라 **`Grouping = Daemun`** 으로 소유권을 판단한다 (사용자가 만든 같은 이름 규칙을 읽지도 바꾸지도 않음).
- 서비스 시작 시 규칙을 자동으로 맞춘다 (exe 경로가 바뀐 경우 포함).
- 단독 실행(`daemun run`)을 관리자 권한 없이 하면 방화벽 권한이 없다. 이때는 방화벽 단계를 건너뛰고, 웹 UI에 "관리자 PowerShell에서 `daemun firewall sync` 실행 필요"를 표시한다.
- 그룹 정책(GPO)이 로컬 규칙을 무시하는 환경이면 `INetFwPolicy2::LocalPolicyModifyState`로 감지해 경고한다.

- **허용 주소**: 새로 설치하면 `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `fc00::/7`, `fe80::/10`에서만 들어올 수 있다. 규칙이 프로세스에 걸리므로 SFTP와 웹 콘솔에 함께 적용된다. 이 대역 밖의 클라이언트와 에이전트(§18)는 주소를 더해야 접속한다. 0.2.0 전에 만든 `config.toml`에는 `any`가 적혀 있고, 접속을 끊지 않으려고 그대로 두되 시작할 때 경고하고 포트 화면에도 알린다.
- **바꾸기**: `daemun firewall set`, `PUT /api/v1/firewall {remote?, manage?}`, 웹 **포트** 화면(서버 관리자만). 저장하고 규칙에 바로 적용한다. 웹에서는 지금 접속한 주소가 막히는 값을 거부한다(`firewall_shuts_you_out`). `manage = false`로 바꾸면 Daemun이 만든 규칙을 지운다. 감사 기록 `firewall-set`.
- Linux, macOS, Docker에서는 방화벽을 관리하지 않으므로 이 값은 효과가 없다. 접속 주소는 그 환경의 방화벽으로 좁힌다.

```rust
pub trait Firewall {
    fn sync(&self, rule: &FirewallRule) -> Result<SyncOutcome>;   // Created | Updated | Unchanged
    fn remove(&self, name: &str) -> Result<()>;
    fn state(&self, rule: &FirewallRule) -> FirewallState;        // 관리 안 함 / 정상 / 불일치 / GPO가 무시 / 권한 없음
}
```

---

## 11. 제어 채널 (IPC)

- `tokio::net::windows::named_pipe`, 이름 `\\.\pipe\daemun-ctl`.
- **보안 설명자**: `SYSTEM`, `Administrators`, 소유자만 연결 가능 (`D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)`). 원격 접속 거부(`PIPE_REJECT_REMOTE_CLIENTS`).
- **선점 방지**: 서버는 첫 인스턴스(`FILE_FLAG_FIRST_PIPE_INSTANCE`)를 만들지 못하면 시작하지 않는다. SSH 포트보다 먼저 만든다. 다른 Daemun이 이미 돌고 있거나 다른 프로그램이 이름을 먼저 차지한 경우다.
- CLI는 연결한 뒤 `GetNamedPipeServerProcessId`로 파이프를 연 프로세스를 찾고, 그 토큰이 SYSTEM이거나 `Administrators`가 켜진(권한 상승) 토큰이거나 CLI와 같은 계정일 때만 요청을 보낸다. 아니면 아무것도 보내지 않고 오류를 낸다. 관리자가 아닌 사용자가 이름을 먼저 차지해 비밀번호가 담긴 요청을 받는 것을 막는다.
- 프로토콜: 요청 하나에 응답 하나인 JSON (`serde_json`).
- 요청(`daemun_core::ipc::Request`): `Status`, `UserList`, `UserAdd`, `UserUpdate`, `UserDel`, `SessionList`, `SessionKick`, `SetPort`, `FirewallSync`, `FirewallSet`, `WebTerminal`, `AdminList`, `AdminAdd`, `AdminUpdate`, `AdminDel`, `SetGate`, `ConfigReload`, `Audit`, `ShareList`, `ShareAdd`, `ShareUpdate`, `ShareDel`, `ShareTest`, `ShareTrust`, `ShareReconnect`, `UserMounts`, `QuotaRescan`, `MountImport`, `MountExport`, `LogSince`, `LogLevel`, 에이전트 관리(§18)와 업데이트 보고(§22).

비밀번호는 파이프 안에서만 평문으로 오가고(로컬 전용·관리자 전용), 서버가 받자마자 해시한다.

---

## 12. 웹 관리 UI (SPA)

### 12.1 구성
- `daemun-web` crate: axum 라우터를 서버 프로세스 안에서 함께 실행한다.
- `web/` (Svelte 5 + Vite + TypeScript)를 `npm run build` → `web/dist`. `rust-embed`가 빌드할 때 exe에 넣는다. 런타임에는 Node가 필요 없다.
- 개발 중에는 Vite dev server(5173)가 `/api`와 `/i18n`을 `127.0.0.1:8022`로 프록시한다(WebSocket 포함).
- 화면 문구는 한국어 원문을 키로 번역한다. 언어팩, 오류 사유 코드는 §26.
- 라우팅은 클라이언트 쪽(hash 아님, History API). 서버는 `/api/*`가 아닌 모르는 경로에 `index.html`을 돌려준다.

### 12.2 API (`/api/v1`, JSON)
| 메서드 | 경로 | 내용 |
|---|---|---|
| GET | `/auth/session` | 로그인 여부, 관리자 이름, `server` 권한, `terminal`(권한이 있고 웹 터미널이 켜짐) |
| POST | `/auth/login`, `/auth/logout` | 관리자 로그인 (Argon2id, 실패 횟수 제한) |
| GET | `/status` | 포트, 세션 수, 가동 시간, 대문, 호스트 키 지문, 방화벽 상태, 버전 |
| PUT | `/port` | 런타임 포트 변경 (§9.2), 진행은 SSE |
| POST | `/auth/setup` | 설정 코드로 첫 관리자 만들기 `{code, name, password}` (§12.4) |
| POST | `/auth/password` | 자기 비밀번호 바꾸기 `{current, password}` |
| GET/POST, PATCH/DELETE | `/admins`, `/admins/{name}` | 관리자 (서버 관리자만, 본문에 자기 비밀번호 `confirm`) |
| POST | `/firewall/sync` | 방화벽 규칙 다시 맞추기 |
| PUT | `/firewall` | 허용 주소와 관리 여부 `{remote?, manage?}` (§10) |
| PUT | `/gate` | 대문 열기/닫기 `{open: bool}` (§15.1) |
| GET/POST | `/users` | SFTP 사용자 목록 / 추가 |
| PATCH/DELETE | `/users/{name}` | 비밀번호·키·홈·권한·활성·셸·에이전트·용량 변경 / 삭제 |
| PUT | `/users/{name}/mounts` | 계정의 마운트 전체 교체 (§16.11) |
| POST / GET | `/mounts/import`, `/mounts/export` | CSV 가져오기·내보내기 (§23) |
| GET/POST, PATCH/DELETE | `/shares`, `/shares/{name}` | 공유 폴더 (§16.11) |
| POST | `/shares/{name}/test`, `/trust`, `/reconnect` | 접속 확인, 호스트 키·FTPS 인증서 신뢰(둘 다 `host_key` 필드에 지문), 다시 연결 |
| POST | `/quota/rescan` | 용량 다시 세기 |
| GET/POST, DELETE, POST | `/agents`, `/agents/{name}`, `/agents/{name}/rekey` | 에이전트 (§18) |
| POST | `/agent-update` | 에이전트 업데이트 `{names, exe, sha256, allow_downgrade}`. `exe`는 이 서버의 경로 (§18.7) |
| GET | `/sessions` | 접속 중 세션 |
| DELETE | `/sessions/{id}` | 세션 끊기 |
| GET | `/events` | SSE: 세션 접속·종료, 로그인 실패, 포트 전환 단계, 대문, 계정·공유 폴더 변경, 원격·에이전트 상태 |
| GET | `/audit` | 감사 로그 조회 |
| GET | `/logs/stream` | 실시간 로그 SSE (§21) |
| GET/PUT | `/logs/level` | 실행 중 로그 수준 |
| GET | `/terminal`, `/terminal/targets` | 웹 터미널 WebSocket과 대상 목록 (§24) |
| GET/PUT | `/web/terminal` | 웹 터미널 켜고 끄기 `{on, confirm}` (§24) |

### 12.3 화면
| 화면 | 내용 |
|---|---|
| 대시보드 | 서버 상태, 대문 열기/닫기, 현재 포트, 세션 수, 거부된 로그인, 방화벽 규칙 상태(정상/불일치/GPO가 무시) |
| 포트 | 포트 입력 + [적용] → 5단계 진행 표시 / [방화벽 다시 맞추기], 접속을 허용할 주소, 방화벽 관리 켜고 끄기 |
| 사용자 | 목록(이름, 홈, 권한, 셸, 키, 용량), 추가/편집/삭제, SSH 키, 닿을 수 있는 에이전트, 마운트, CSV 가져오기 |
| 공유 폴더 | local·FTP·SFTP·에이전트 공유 폴더 추가·편집(기본/고급), 접속 확인, 호스트 키 신뢰, 상태, 다시 연결 |
| 에이전트 | 목록과 상태, 추가·새 토큰(등록 명령 표시), 삭제, 업데이트 (§18) |
| 세션 | 실시간 목록(SSE), [끊기] |
| 감사 로그 | 기간·사용자·동작 필터 |
| 로그 | 실시간 로그 (§21) |
| 터미널 | 웹 터미널 (§24, 켜져 있고 `terminal` 권한이 있을 때만) |
| 설정 | SFTP 주소, 대문, 웹 관리 접속(§12.4)·웹 터미널(§24)·로그 보관(§7.1) 바꾸기, 자기 비밀번호, 관리자(§12.4), 호스트 키 지문 (나머지는 읽기 전용. 바꾸려면 `config.toml`을 고치고 다시 시작) |

### 12.4 웹 보안
- 기본 리슨은 **`127.0.0.1:8022`** (서버에 RDP로 들어가 브라우저로 열거나 SSH 터널로 접근). 루프백이 아닌 주소로 열면 **TLS가 필수**(`tls_cert`, `tls_key` PEM 파일)이고, TLS 없이 설정하면 시작을 거부한다.
- 예외는 `[web].allow_http = true`(기본 `false`)뿐이다. 이때만 인증서 없이 루프백이 아닌 주소를 HTTP로 연다. 관리자 비밀번호, 세션 쿠키, 웹 터미널 내용이 네트워크에서 그대로 보이므로 믿을 수 있는 내부망이나 TLS를 끝내 주는 프록시 뒤에서만 쓰고, `[firewall].remote`로 접속 주소를 좁힌다. 시작할 때 경고 로그를 남긴다. 인증서와 키가 둘 다 있으면 이 값과 관계없이 HTTPS로 열고, 하나만 있거나 읽을 수 없으면 HTTP로 넘어가지 않고 시작을 거부한다. setup.exe에는 이 선택이 없다.
- **실행 중 변경**: 웹 설정 화면이나 `GET/PUT /api/v1/web`(`{listen, tls_cert, tls_key, allow_http}`)으로 주소, 포트, 인증서, HTTP 허용을 바꾼다. 서버 관리자만 할 수 있고 감사 기록 `web-set`이 남는다. 새 주소를 열고 `config.toml`에 저장한 뒤 옛 주소를 닫는다. 포트가 같으면 옛 리스너를 먼저 닫고 연다. 어느 단계든 실패하면 옛 주소로 되돌리고 저장하지 않는다. 요청의 응답은 옛 연결로 보낸다. 실시간 피드와 웹 터미널은 끊긴다. 로그인은 유지하되 HTTP와 HTTPS가 바뀌면 모든 세션을 끝낸다. SFTP 포트는 쓸 수 없다. HTTP로 외부에 열 때는 화면이 위험을 알리고 확인을 받는다. 코드는 `daemun-web/src/lib.rs`의 `Console`.
- 관리자 계정(`admins.toml`)은 SFTP 사용자와 분리한다. 권한은 셋으로 나뉜다. **일반**, **서버 관리**(`server`: §13의 넓은 권한 나눠 주기, 관리자·방화벽·웹 접속 설정, 에이전트 업데이트, 감사 기록 정리), **터미널**(`terminal`: 웹 터미널, 서버 관리를 포함). 0.2.0 전에는 `terminal` 하나였으므로 그때 `terminal`이던 관리자는 그대로 서버 관리자이기도 하다.
- **첫 관리자**: 설치할 때 만들지 않고, 콘솔에 처음 들어온 사람이 이름과 비밀번호를 정한다. 먼저 접속한 아무나 관리자가 되지 않도록 서버에서 관리자만 만들 수 있는 일회용 코드(`daemun admin setup-code`, 80비트, 1시간)를 요구한다. setup.exe는 마지막 화면에 이 코드를 보여 준다. 데이터 폴더에는 코드의 SHA-256만 둔다(`admin-setup.toml`). 관리자가 한 명이라도 있으면 코드는 쓸 수 없고, 틀린 코드는 로그인 실패로 센다. 이렇게 만든 관리자는 서버 관리자이고 `terminal` 권한은 없다. 무인 설치에는 `daemun admin add --password-stdin`을 쓴다.
- **다시 확인**: 관리자 추가·변경·삭제와 웹 터미널 켜고 끄기는 요청한 관리자의 비밀번호를 한 번 더 받는다. 열린 브라우저나 훔친 세션만으로는 관리자를 바꾸거나 웹 터미널을 켜지 못한다. 다른 작업은 다시 묻지 않는다. 특히 서버 관리자의 세션이면 `shell` 계정을 만들거나 에이전트를 업데이트할 수 있으므로, 서버 관리자 세션을 뺏기면 서버를 뺏긴 것으로 본다. 자기 자신을 지우거나 자기 `server` 권한을 뺄 수 없으므로 콘솔에는 언제나 서버 관리자가 남는다.
- 세션 쿠키: 무작위 256비트, `HttpOnly`, `SameSite=Strict`, TLS일 때 `Secure`. 이름은 HTTP `daemun_session`, HTTPS `daemun_session_tls`로 나눈다(브라우저에 남은 `Secure` 쿠키를 HTTP 페이지가 덮어쓸 수 없어, 이름이 같으면 HTTPS에서 HTTP로 바꾼 뒤 로그인이 안 된다). 서버 메모리에 보관하며 만료는 `session_ttl_secs`.
- 세션은 로그인할 때의 관리자 비밀번호 해시를 기억한다. 관리자가 지워지거나 비밀번호가 바뀌면 그 세션은 끝난다(유출 뒤 비밀번호를 바꾸는 이유). 이벤트·로그 스트림(SSE)도 열린 터미널처럼 주기적으로 세션을 다시 확인해 끝난 세션이면 닫는다.
- 루프백에서 들을 때는 `Host`가 `localhost`·`127.0.0.1`·`[::1]`인 요청만 받는다(421). 공격자 도메인을 127.0.0.1로 돌리는 DNS 리바인딩 페이지가 같은 출처처럼 콘솔에 말을 걸지 못하게 한다.
- CSRF: `SameSite=Strict`에 더해 상태를 바꾸는 요청은 `X-Daemun-CSRF` 헤더(로그인 응답으로 받은 토큰)를 요구한다.
- 로그인 실패: IP당 5번 실패하면 10분 동안 로그인을 받지 않는다. 비밀번호 확인 전에 시도를 세므로 동시에 보낸 추측도 한도를 넘지 못한다.
- 응답 헤더: 엄격한 `Content-Security-Policy`(`default-src 'self'`, `frame-ancestors 'none'`, `'unsafe-inline'` 없음), `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`.
- 비밀번호는 API로 받자마자 해시하고, 로그와 감사 기록에 남기지 않는다.

---

## 13. 보안 요약

| 위협 | 대응 |
|---|---|
| 무차별 대입 | 연결당 틀린 비밀번호 3번, 거절마다 1초 지연, 비밀번호 규칙(§7.3), 키로만 로그인(§8.2), 방화벽 허용 주소(§10), 해시 동시 실행 제한. 웹 로그인은 IP당 5회 실패 시 10분 잠금 (§15.2) |
| 첫 관리자 가로채기 | 서버에서만 만들 수 있는 일회용 설정 코드 (§12.4) |
| 서비스 계정의 과한 권한 | 쓰지 않는 특권을 토큰에서 제거 (§6) |
| 계정 존재 여부 노출 | 없는 사용자도 더미 해시 검증 |
| 경로 탈출 | Vfs 검사(§8.3)가 유일한 방어선 — 탈출 시도 통합 테스트로 고정 |
| 셸을 통한 권한 상승 | 셸/exec는 `shell` 권한 계정만(기본 꺼짐, 감사 기록, 회수 시 즉시 끊김), 포워딩 거부 (§17) |
| 에이전트 경유 접근 | `direct-tcpip`은 등록된 에이전트 이름만, 계정별 허용 목록. 대상 서버 범위는 에이전트 설정(내보내기·`--shell`)이 최종 결정 (§18.4–18.5) |
| 관리 채널 악용 | 파이프 ACL 관리자 전용·원격 거부, 첫 인스턴스 필수·CLI가 서버 프로세스 확인 (§11) / 웹은 기본 루프백, 외부 노출 시 TLS 필수(`allow_http`로 명시한 경우만 예외, §12.4), 관리자 계정 분리 |
| 웹 공격 (CSRF, XSS, 클릭재킹) | SameSite=Strict + CSRF 헤더, 엄격한 CSP, `X-Frame-Options: DENY`, WebSocket은 `Origin` 검사 |
| 설정 파일 탈취 | 모든 실행 방식에서 쓰기 전에 데이터 폴더 ACL 잠금 (§7.1), 해시만 저장, 원격 비밀은 DPAPI (§16.9) |
| 업데이트 파일 바꿔치기 | `service update`는 릴리스의 SHA-256(`--sha256`)이 필수, 설치 폴더 사본을 검사 (§22) |
| 약한 알고리즘 | SHA-1 키 교환, CBC, SHA-1 MAC 없음 (고정 목록, §5) |
| 호스트 키 위조 | 첫 실행 시 생성, 지문을 CLI/웹 UI에서 확인 가능 |

**관리자와 같은 권한**: 다음은 모두 사실상 서버 관리자(LocalSystem) 권한이다. 서버를 관리해도 되는 사람에게만 준다.
- `shell` 권한이 있는 SSH 계정. 명령이 서비스 계정(LocalSystem)으로 돈다(§17).
- `server` 권한이 있는 웹 콘솔 관리자(§12.4, `terminal`은 이를 포함하고 웹 터미널이 켜져 있으면 서비스 계정 셸도 연다). 웹에서 서비스만큼 넓은 권한을 나눠 주는 일은 이 권한이 있어야 한다: 계정 만들기(홈 폴더를 고르므로), 홈 폴더 바꾸기, `shell` 켜기, 에이전트(`ssh -J`) 주기, 로컬 공유 폴더 만들기·경로 바꾸기, 그리고 `shell`이나 에이전트가 있는 계정의 비밀번호·키 바꾸기와 다시 켜기, 관리자·방화벽·웹 접속 설정, 에이전트 업데이트. 권한이 없으면 403이다.
- `server` 권한이 없는 웹 콘솔 관리자는 위 일을 못 하지만, 홈 폴더가 넓은 계정의 비밀번호를 바꿔 그 폴더만큼의 권한을 얻을 수는 있다. 관리자는 믿을 수 있는 사람만 만든다.

**감사 기록에 남는 것** (§7.1): 로그인과 실패(비밀번호인지 키인지, 키면 지문), 파일 쓰기·삭제·이름 변경, `exec` 명령문과 셸·터미널의 시작과 끝(`shell-end`에 걸린 시간과 종료 코드), 콘솔 로그인·실패·비밀번호 확인 실패, 모든 관리 작업. 관리 작업은 `detail`이 `by <관리자>`로 시작하고, CLI로 했으면 `by command line`이다. 계정 변경은 무엇을 바꿨는지 적고 비밀번호 값은 적지 않는다. **대화형 셸 안에서 친 명령은 남지 않는다**. 키 입력에는 비밀번호가 섞이고, 셸 안에서 스크립트를 돌리면 어차피 빠져나가기 때문이다. 명령까지 남겨야 하면 셸 대신 `exec`를 쓰게 하거나 Windows의 프로세스 만들기 감사(4688)를 켠다.

---

## 14. 빌드 / 배포

- 대상: `x86_64-pc-windows-msvc`, `.cargo/config.toml`에 `rustflags = ["-C", "target-feature=+crt-static"]`(arm64 msvc도 같음) → VC++ 재배포 패키지 불필요. gnu 교차 빌드(`x86_64-pc-windows-gnu`)는 시험용이고 UCRT `api-ms-win-crt-*`와 시스템 DLL만 가져온다.
- 릴리스 프로필: `lto = "thin"`, `codegen-units = 1`, `strip = true`. `panic`은 기본값(`unwind`)이라 세션 하나의 패닉이 전체를 죽이지 않는다.
- 빌드 순서: `npm ci && npm run build` (web/) → `cargo build --release`. `web/dist`가 없으면 `daemun-web`의 `build.rs`가 안내 메시지와 함께 실패한다.
- 배포 형태: zip(포터블: `daemun.exe`, `daemun-agent.exe`, `daemun-ssh.exe`, `daemun-sftp.exe`, LICENSE, THIRDPARTY.md)과 해시 파일, Windows MSI와 그것을 담은 setup.exe, Linux deb·rpm(§14.3).
- CI: GitHub Actions `ci.yml` 하나(`windows-latest`). 외부 액션은 커밋 SHA로 고정하고 주석에 태그를 적는다. 태그 이름 같은 `github.*` 값은 `run:` 스크립트에 직접 넣지 않고 `env:`로 넘긴다. 검사(`cargo fmt --check`, `clippy -D warnings`, `cargo test`, `cargo deny check`, `svelte-check`, npm 라이선스 검사)는 PR에서만 돌고, 가능한 한 적게 돈다. `develop`으로 가는 PR은 Ubuntu에서만, `release`로 가는 PR은 Windows·Ubuntu·macOS와 Docker 이미지 빌드까지. `main`으로 가는 PR과 `main`에서 되돌리는 병합은 `release`에서 검사한 것이라 다시 돌지 않고, 브랜치 push에는 아무것도 돌지 않는다. 문서만 바꾼 PR(`*.md`, `docs/`, `design/`, `LICENSE`)도 돌지 않고, 같은 PR에 새로 푸시하면 앞의 실행은 취소된다. `v*` 태그는 검사 없이 패키징만 하고 GitHub 릴리스 **초안**을 만든다. 손으로 돌리면(`workflow_dispatch`) 전체 검사를 한다.
- 통합 테스트: 테스트에서 서버를 임의 포트로 띄우고 russh 클라이언트 + russh-sftp 클라이언트로 업로드/다운로드/경로 탈출 시도(`..`, `\`, `:`, `CON`, 정션)를 검증.

**라이선스 검사와 고지**
- `deny.toml`의 그래프는 Windows 대상(msvc·gnu x64, arm64)만 본다. 예외는 `option-ext`(MPL-2.0) 하나다: rust-embed의 proc-macro가 컴파일할 때만 쓰고 exe에는 들어가지 않는다. 고지에는 그대로 나온다.
- 워크스페이스 crate는 모두 `publish = false`다. 경로 의존성은 버전이 없어 cargo-deny의 `wildcards = "deny"`에 걸리는데, 게시하지 않는 crate는 예외다. 새 crate도 이것이 있어야 `cargo deny check`가 통과한다.
- Rust 쪽 고지는 cargo-about(`packaging/about.toml`·`about.hbs`)이 만든다. 이중 라이선스 crate는 허용 목록에서 하나를 골라 그 본문만 싣는다(대부분 MIT). 템플릿의 이름은 `{{{ }}}`로 써야 `&quot;`가 안 생긴다.
- npm 쪽은 Vite 플러그인(`web/scripts/bundled-packages.mjs`)이 빌드 때 번들에 실제로 들어간 모듈의 패키지를 `web/build-info/npm-packages.json`에 적고, `web/scripts/third-party.mjs`(`npm run licenses`)가 고지를 만들며 허용 목록을 검사한다. 그래서 검사 대상은 **배포되는 것**뿐이고 빌드 도구는 검사하지 않는다. `src/**/LICENSE-<이름>.txt` 옆의 파일(부분 집합 폰트)도 고지에 넣는다. 폰트 때문에 npm 쪽 허용 목록에만 OFL-1.1을 더했다. Vite의 LICENSE.md는 Vite 자신이 번들한 도구의 라이선스를 덧붙이므로 그 부분은 자른다.
- 둘을 합친 `THIRDPARTY.md`는 저장소에 커밋하지 않고 패키징할 때 만들어 zip에 넣는다. `packaging/scripts/thirdparty.sh [출력]`으로 따로 만들 수도 있다(기본 `target/THIRDPARTY.md`).

**패키징 스크립트** (`packaging/scripts/package.sh`, bash)
- CI(`windows-latest`의 Git Bash)와 macOS 교차 빌드에서 같은 스크립트를 쓴다. 순서: 버전 확인 → `npm ci && npm run build` → `cargo build --release --target <대상>` → 서명 훅 → 고지 생성 → zip + 해시 파일.
- 넣는 exe는 `cargo metadata`의 워크스페이스 bin 대상 전부다. MSI를 담는 `daemun-setup`만 뺀다(§14.3).
- 압축은 `zip` → `7z` → PowerShell `Compress-Archive` 순으로 있는 것을 쓴다.
- 해시 파일은 대상마다 겹치지 않게 `daemun-<버전>-<arch>-windows.sha256`이고, zip과 각 exe의 SHA-256을 담는다(`service update --sha256`에 쓸 값).

### 14.1 버전 번호와 릴리스 절차

셀프 업데이트(§22)는 지금보다 높은 버전만 받는다. 그래서 빌드마다 버전이 겹치지 않아야 한다.

- 버전은 한 곳, 루트 `Cargo.toml`의 `[workspace.package] version`이다. 모든 crate와 bin(`daemun-agent` 포함)이 같은 번호를 쓴다. `web/package.json`의 버전은 쓰지 않는다.
- 릴리스 버전은 `X.Y.Z`(pre-release 없음). 1.0 전에는 기능이 들어가면 `Y`, 고치기만 하면 `Z`를 올린다. 설정 파일 형식이 바뀌는 릴리스는 `Y`를 올리고 릴리스 노트에 적는다.
- 릴리스 바로 다음 커밋에서 다음 패치의 `-dev`로 올린다(`0.1.0` 릴리스 → `0.1.1-dev`). semver 순서로 `0.1.0 < 0.1.1-dev < 0.1.1 < 0.2.0`이므로, 개발 빌드는 지난 릴리스 위에 업데이트할 수 있고, 다음 릴리스는 개발 빌드 위에 업데이트할 수 있다. 다음 릴리스가 `Y`를 올리면 `-dev`를 떼면서 번호도 고친다.
- 같은 `-dev` 번호의 두 개발 빌드끼리는 순서가 없다. 그 사이 업데이트는 `--allow-downgrade`로 한다.
- 브랜치: `develop`은 개발(기본 브랜치), `release`는 릴리스 준비, `main`은 배포한 것. 기능은 `develop`에서 `feature/<이름>`을 만들어 `develop`으로 PR한다. 릴리스는 `develop` → `release` PR로 들여와 버전·노트·고칠 것을 `release`에서 마치고, `release` → `main` PR 병합 뒤 `main` 커밋에 태그를 붙인다. `release`에서 고친 것은 `release` → `develop` PR로 되돌린다. `main`과 `release`는 PR로만 바뀌고, 세 브랜치 모두 삭제와 강제 푸시를 막는다.
- 절차(`release`에서): ① `Cargo.toml` 버전을 `X.Y.Z`로 바꾸고 `cargo update -w`(Cargo.lock), 커밋 `Release vX.Y.Z` ② `release` → `main` PR 병합, `main` 커밋에 태그 `vX.Y.Z` ③ CI가 검사·패키징하고 GitHub 릴리스 **초안**을 만든다(본문은 `packaging/notes/vX.Y.Z.md`, 없으면 GitHub이 커밋으로 만든다. 노트는 태그 전에 커밋한다) ④ 사람이 확인하고 공개 ⑤ `develop`의 다음 커밋에서 `X.Y.(Z+1)-dev`.
- `package.sh --tag`는 태그가 `v<버전>`과 같고, 버전에 pre-release가 없고, 작업 트리가 깨끗한지 확인한다. `--tag` 없이 돌리면 시험 빌드다.

### 14.2 코드 서명

- 코드 서명 인증서가 없어서 릴리스는 서명하지 않은 채로 나가고, Windows SmartScreen이 처음 실행 때 경고할 수 있다.
- `package.sh`에는 서명 훅이 있다: `DAEMUN_SIGN_CMD`에 파일 하나를 서명하는 명령을 주면(마지막 인자가 exe 경로) 해시를 계산하기 전에 서명한다. 예: `signtool sign /fd SHA256 /tr <타임스탬프 URL> /td SHA256 /f cert.pfx /p ...`, 또는 Azure Trusted Signing. 비어 있으면 서명하지 않고 그 사실을 알린다. 서명 명령이 실패하면 스크립트가 멈춘다.
- 셀프 업데이트는 Authenticode 서명을 확인하지 않는다.
- 릴리스 빌드의 `daemun.exe`, `daemun-agent.exe`, setup.exe에는 버전 정보(제품 이름, 설명, 버전, 저작권)와 아이콘이 들어간다. 값은 각 crate `Cargo.toml`의 `[package.metadata.winresource]`, 아이콘은 `docs/brand/daemun.ico`이고 `build.rs`가 `winresource`로 넣는다. 리소스 컴파일러(MSVC의 `rc.exe`, gnu 교차 빌드는 `windres`)가 필요해서 디버그 빌드에는 넣지 않는다. 서명을 대신하지는 않는다.

### 14.3 설치 프로그램과 패키지

| 대상 | 형식 | 도구 | 하는 일 |
|---|---|---|---|
| Windows | `setup.exe` | `crates/daemun-setup` (egui, CPU 그리기) | 한국어(기본)/영어 화면에서 설정을 묻고, 안에 담은 MSI를 조용히 실행한 뒤 첫 로그인용 설정 코드를 보여 준다 |
| Windows | `.msi` | `cargo-wix` (WiX v3), `crates/daemun/wix/main.wxs` | Program Files 설치, 서비스 등록·시작. 제거 때 서비스와 Daemun 방화벽 규칙을 지우고 데이터 폴더는 남긴다 |
| Debian/Ubuntu | `.deb` | `cargo-deb` | `daemun`·`daemun-agent` 계정과 데이터 폴더, 설치 때 `daemun` 활성화·시작, 업그레이드 때 재시작 |
| RHEL/Rocky/Fedora | `.rpm` | `cargo-generate-rpm` | 위와 같음 |
| 공통 | zip | `package.sh` | 지금처럼 포터블. `daemun service install`로 직접 등록. 단독 클라이언트(§27)는 여기에만 있다 |

```
crates/daemun/wix/main.wxs          MSI 정의
crates/daemun/src/installer.rs      숨은 명령 `daemun install-config`: MSI가 config.toml을 쓸 때 부른다
crates/daemun/src/packaging_tests.rs 패키지 파일과 코드가 같은지 보는 테스트
crates/daemun-setup/                setup.exe (Windows 전용 코드, 다른 OS에서는 안내만 하는 main)
packaging/linux/package/*.service   패키지용 unit (packaging/linux/*.service에서 만든다)
packaging/debian/{postinst,postrm}  계정, 데이터 폴더. systemd 처리는 cargo-deb가 #DEBHELPER# 자리에 넣는다
packaging/rpm/*.sh                  %post(계정·폴더, 설치 때 활성화·시작), %preun(중지·해제), %postun(업그레이드 재시작)
packaging/scripts/installer.sh      package.sh 다음에 msi와 setup.exe를 만든다
```

**빌드**

```bash
# Windows (Git Bash). cargo-wix와 WiX Toolset v3(3.14.1 바이너리 zip, WIX가 bin\candle.exe의 상위 폴더)가 필요하다.
cargo install cargo-wix --version 0.3.9 --locked
packaging/scripts/package.sh            # zip, 서명 훅 (§14.2)
packaging/scripts/installer.sh          # dist/daemun-<버전>-<arch>-windows.msi, ...-setup.exe, 해시 추가

# 손으로: msi만, 또는 MSI를 담은 setup.exe만
cargo wix -p daemun --no-build --target x86_64-pc-windows-msvc
DAEMUN_MSI=<msi 경로> cargo build --release -p daemun-setup --target x86_64-pc-windows-msvc

# deb / rpm: Linux에서, 지원할 가장 오래된 배포판(glibc)에서 빌드한다.
cargo install cargo-deb cargo-generate-rpm
(cd web && npm ci && npm run build)
cargo build --release --locked -p daemun -p daemun-agent
cargo deb -p daemun --no-build              # target/debian/daemun_<버전>-1_<arch>.deb
cargo generate-rpm -p crates/daemun         # target/generate-rpm/daemun-<버전>-1.<arch>.rpm
```

- `DAEMUN_MSI` 없이 빌드한 setup.exe는 화면만 볼 수 있고 설치는 하지 않는다. MSI를 담은 빌드만 매니페스트로 관리자 권한을 요청한다. 디버그 빌드는 `DAEMUN_SETUP_PAGE`(`server`·`console`·`review`·`choose`·`done` 등), `DAEMUN_SETUP_LANG`(`ko`·`en`), `DAEMUN_SETUP_SHOT`(PNG 경로)으로 화면 하나를 열거나 찍는다.
- `package.sh`는 `daemun-setup`을 zip에 넣지 않는다. `installer.sh`는 zip에 들어간(서명했다면 서명된) exe를 MSI에 담고, 서명 훅으로 msi와 setup.exe도 서명한다.
- 릴리스 CI(§14): `release` 작업이 zip 다음에 msi·setup.exe를 만들어 초안에 올리고, `linux-packages` 작업이 ubuntu-latest에서 deb·rpm을 만들어 같은 초안에 더한다.

**MSI** (`main.wxs`)
- `C:\Program Files\Daemun\daemun.exe`, `daemun-agent.exe`(실행하지 않음, `daemun agent update`에 쓴다). 이 폴더를 시스템 PATH에 더한다.
- 서비스는 `daemun service install`과 같다: 이름 `Daemun`, 표시 이름, 설명, 자동 시작, LocalSystem, 실패 시 5초·5초·60초 뒤 재시작(하루 뒤 횟수 초기화, 오류 코드로 끝나도 적용). 인자는 `service run`뿐이라 기본 데이터 폴더 `%ProgramData%\Daemun`을 쓰고, CLI도 플래그 없이 같은 폴더를 찾는다. 설치 폴더는 바꿀 수 없다.
- `InstallFiles` 다음, 서비스 시작 전에 SYSTEM으로 `daemun install-config "port=…" "web=…" "cert=…|" "key=…|" "remote=…" "update=…"`를 실행한다. 이 명령은 먼저 `acl::secure_data_dir`로 데이터 폴더를 잠그고(일반 사용자가 미리 넣어 둔 파일이 있으면 거부해서 설치가 실패한다), config.toml이 없을 때만 쓴다. 있으면 `DAEMUN_UPDATE=1`일 때만 받은 값만 바꾼다. 그래서 복구와 업그레이드는 관리자가 고친 설정을 그대로 둔다. 빈 값은 바꾸지 않는다. 끝의 `|`는 경로 끝 `\`가 닫는 따옴표를 먹지 않게 하는 것이고 명령이 떼어 낸다.
- 공개 속성: `DAEMUN_PORT`(SFTP 포트), `DAEMUN_WEB`(`주소:포트` 또는 `off`), `DAEMUN_WEB_CERT`·`DAEMUN_WEB_KEY`(PEM 경로), `DAEMUN_REMOTE`(접속을 허용할 주소, §10), `DAEMUN_UPDATE`. 값 검사는 `daemun-core`의 `config::{check_port, check_web_listen, check_remote, Config::apply_install}` 하나로 하고 setup.exe도 같은 함수를 쓴다: 포트 1~65535, SFTP와 웹 콘솔은 다른 포트, 루프백이 아닌 웹 콘솔은 인증서와 키가 둘 다 있어야 한다(§12).
- 서비스 시작이 실패해도(포트 사용 중 등) 설치는 실패하지 않는다. setup.exe가 10초 동안 서비스 상태를 보고 알려 준다.
- 제거: 서비스 중지·삭제, PowerShell `Remove-NetFirewallRule -Group Daemun`으로 서버가 만든 규칙(§10의 그룹)만 지운다. 업그레이드(`MajorUpgrade`)는 규칙을 남긴다. 데이터 폴더는 MSI가 만들지 않으므로 지우지도 않는다.

**setup.exe** (`crates/daemun-setup`)
- winit 창에 egui를 CPU로 그린다(softbuffer). 원격 데스크톱·VM처럼 그래픽 장치가 없어도 뜬다. 글꼴은 Windows의 Segoe UI·맑은 고딕·Consolas를 읽어 쓰고 egui 기본 글꼴은 넣지 않는다(라이선스 허용 목록, §4).
- 언어는 Windows 표시 언어가 한국어면 한국어, 아니면 영어이고 창 오른쪽 위에서 바꾼다.
- 화면: 시작 → SFTP 포트(사용 중인지 확인)와 접속을 허용할 주소 → 웹 콘솔(사용 여부, 포트, "다른 컴퓨터에서도 접속 허용"이면 PEM 인증서·키 파일) → 확인 → 설치 → 완료(첫 로그인용 설정 코드).
- 이미 설치돼 있거나 데이터 폴더에 config.toml이 있으면 "설정 유지하고 다시 설치/업데이트", "설정 바꾸고 설치"(바꾼 값만 `DAEMUN_UPDATE=1`로 넘긴다), "제거"(데이터는 남김) 중에서 고른다. 더 새 버전이 설치돼 있으면 멈춘다. `daemun service install`로 등록한 서비스가 있으면 `daemun service uninstall`을 먼저 하라고 안내한다.
- 임시 폴더에 MSI를 쓰고 공유 읽기로만 열어 둔 채 다시 읽어 비교한 뒤 `MsiInstallProductW`로 설치한다(창 없음, 진행률은 외부 UI 콜백, 로그 `%TEMP%\daemun-setup.log`).
- 관리자를 만들지 않고 비밀번호도 묻지 않는다. 웹 콘솔을 켰고 관리자가 없으면 설치된 `daemun.exe admin setup-code`로 코드를 받아 마지막 화면에 보여 준다(§12.4). 코드는 로그에 남지 않는다.
- `daemun.exe`는 파이프로 실행되면(stdin이 터미널이 아니면) 끝에 Enter를 기다리지 않는다. 설치 프로그램이 멈추지 않게 하려는 것이다.

**Linux 패키지**

| 시점 | deb | rpm |
|---|---|---|
| 설치 | `daemun`·`daemun-agent` 시스템 계정(셸 `/bin/sh`: SSH 셸 세션이 이 계정의 `$SHELL`로 돈다)과 `/var/lib/daemun`·`/var/lib/daemun-agent`(`0700`, 그 계정 소유) → `daemun` 활성화·시작 | 같음. 실행 중인 systemd가 없으면(이미지 빌드, chroot) 활성화만 |
| 업그레이드 | 재시작(cargo-deb의 `restart-after-upgrade`) | 실행 중이면 `%postun`이 `try-restart`, 멈췄지만 활성화돼 있으면 `%post`가 시작 |
| 제거 | 중지·비활성화 | 같음 |
| purge | 데이터 폴더와 계정은 남기고 안내만 | 해당 없음 |

- 바이너리는 `/usr/bin/daemun`, `/usr/bin/daemun-agent`, unit은 `/usr/lib/systemd/system/`. config.toml은 패키지에 없다. 서버가 첫 시작 때 기본값(SFTP 2222, 웹 콘솔 `127.0.0.1:8022`)으로 쓴다.
- `daemun-agent` unit은 설치만 하고 켜지 않는다. `sudo -u daemun-agent daemun-agent enroll ...`(§18) 다음에 `systemctl enable --now daemun-agent`.
- 첫 관리자: `sudo -u daemun daemun admin setup-code`로 받은 코드를 콘솔에 넣는다(§12.4). 서버와 같은 계정으로 실행해야 파일 소유자가 맞고 제어 소켓(§11)에 닿는다.
- 패키지로 설치하면(`/usr/lib/systemd/system/daemun.service`가 있으면) `daemun service ...`는 `systemctl`과 패키지 관리자를 쓰라고 안내한다. unit을 바꾸려면 `systemctl edit daemun`(drop-in).
- 방화벽(firewalld, ufw)은 건드리지 않는다.

**코드와 패키지 파일을 맞추는 방법**: 패키지 파일은 커밋해 두고 `crates/daemun/src/packaging_tests.rs`가 비교한다.
- `main.wxs`의 서비스 이름·표시 이름·설명·계정·시작 방식·복구 동작(`sc.exe failure` 문자열)이 `service.rs`의 `SERVICE_*` 상수와 같은지, 제거가 `firewall::GROUP` 그룹의 규칙을 지우는지, `install-config`에 넘기는 키와 setup.exe가 넘기는 속성이 MSI에 선언돼 있는지 문자열로 확인한다.
- `packaging/linux/package/*.service`는 손으로 설치하는 `packaging/linux/*.service`에서 앞의 설치 안내 주석을 바꾸고 `/usr/local/bin/`을 `/usr/bin/`으로 바꾼 것이다. 손 설치 unit을 고치면 테스트가 실패하면서 아래 명령을 안내한다.

```bash
DAEMUN_BLESS=1 cargo test -p daemun packaging
```

- WiX·msiexec·setup.exe 실행은 Windows에서만 확인할 수 있다. macOS에서는 `x86_64-pc-windows-gnu` 교차 clippy·빌드로 컴파일만 확인한다.

---

## 15. 대문 닫기와 로그인 실패 제한

### 15.1 대문 열기/닫기

새 접속만 받지 않고, 이미 접속한 세션은 그대로 둔다. 점검 전에 새 접속을 막고 진행 중인 전송이 끝나기를 기다릴 때 쓴다.
OpenSSH에는 이에 해당하는 스위치가 없다(부모 sshd를 멈추는 방식으로 흉내만 낼 수 있음).

- **동작**: 모든 accept 루프가 보는 플래그다. 닫힌 동안 소켓은 **닫지 않고 유지**해 다른 프로세스가 포트를 가져가지 못하게 하고, 들어온 연결은 받은 즉시 SSH 배너 전에 끊는다(클라이언트에는 "connection closed"로 보임).
- **유지되는 것**: 진행 중인 세션, 방화벽 규칙, 포트 설정. 포트 변경(§9.2)은 닫힌 상태에서도 할 수 있고, 새 포트도 닫힌 채로 열린다.
- **지속성**: 메모리에만 있다. 서버를 다시 시작하면 열린 상태로 시작한다.
- **인터페이스**: `daemun gate open|close`, `PUT /api/v1/gate {open}`, 웹 대시보드의 대문 그림, 이벤트 `GateChanged`, 상태가 바뀔 때 로그 한 줄. `daemun status`와 `/status`에 대문 상태가 나온다.

### 15.2 로그인 실패 제한

- **SSH**: 연결 하나에서 틀린 비밀번호는 `max_attempts_per_conn`(기본 3, 0이면 제한 없음)번까지 받고, 거절할 때마다 1초 기다린다. 클라이언트는 가진 키를 차례로 내밀므로 모르는 키는 틀린 비밀번호로 세지 않되, 연결당 10개까지만 더 받는다. 해시 동시 실행 수 제한(§5)이 로그인 폭주의 CPU 사용을 막는다. 실패는 감사 기록 `login-failed`와 이벤트 `LoginFailed`로 남고, 웹 대시보드의 "거부된 로그인"에 보인다. 연결당 제한만으로는 연결을 많이 여는 클라이언트를 막지 못하므로, 주소마다 `failure_window_secs` 안의 실패를 세어 `max_failures_per_ip`에 이르면 창이 지날 때까지 그 주소의 로그인을 해시 계산 없이 거부한다. 동시 연결은 전체 `max_connections`, 주소당 `max_connections_per_ip`까지 받고, 넘는 연결은 받자마자 닫는다. `login_timeout_secs` 안에 로그인하지 않은 연결(버전 줄조차 보내지 않는 연결 포함)도 끊는다. 방화벽 차단은 지원하지 않는다.
- **웹 관리자 로그인**: IP당 5번 실패하면 10분 동안 그 IP의 로그인을 받지 않는다(§12.4). 성공하면 그 IP의 카운터를 지운다. 감사 기록 `web-login`, `web-login-failed`.

---

## 16. 가상 폴더와 저장소 백엔드

### 16.1 개념

- **공유 폴더(share)**: 관리자가 `shares.toml`에 한 번 정의하는 저장 위치다. 이름, 백엔드 종류(`local`, `ftp`, `sftp`, `agent`), 위치, 접속 정보, 용량 상한, 문자 인코딩을 가진다. 접속 정보는 여기 한 곳에만 있다.
- **마운트(mount)**: 사용자에게 붙이는 `가상 경로 → 공유 폴더(+ 하위 경로) + 권한`이다. 여러 사용자가 같은 공유 폴더를 서로 다른 권한으로 마운트할 수 있다.
- **원격 서버 중계는 별도 기능이 아니다.** `ftp`(FTP·FTPS) 또는 `sftp` 백엔드 공유 폴더를 마운트하는 것이다. 클라이언트는 언제나 **SFTP로만** 접속하고, Daemun이 뒤쪽 FTP/FTPS/SFTP 서버에 대신 연결한다.
- 사용자의 마운트와 공유 폴더 설정은 관리자가 **실행 중에 언제든 바꿀 수 있다**(웹·CLI). 바뀐 내용은 접속 중인 세션에도 바로 반영된다(§16.11).

```
SFTP 클라이언트 ──SSH──▶ Daemun ──▶ alice의 마운트 테이블
                                     /        → local  D:\sftp\alice         rwdm
                                     /공용    → local  D:\pub                r
                                     /장비A   → ftps   10.0.5.20 /out/alice  rw   ──FTPS──▶ 레거시 장비
                                     /백업    → sftp   backup.corp:22 /data  rw   ──SSH───▶ 다른 SFTP 서버
```

### 16.2 설정

`shares.toml` (데이터 폴더, §7.1 ACL 적용):
```toml
[[share]]
name  = "pub"
kind  = "local"
path  = 'D:\pub'
quota = "200GB"               # 선택: 공유 폴더 전체 상한

[[share]]
name     = "equip-a"
kind     = "ftp"
host     = "10.0.5.20"
port     = 21
tls      = "explicit"         # explicit(AUTH TLS, 기본) | explicit_if_available | implicit(990) | none(평문)
# ca         = 'C:\certs\equip-ca.pem'   # 자체 서명 장비: CA 파일 또는
# pin_sha256 = "AB:CD:..."               # 인증서 지문 고정
# pin_renew  = true                      # 바뀐 인증서를 자동으로 신뢰
user     = "relay"
password = "dpapi:AQAAANCMnd8B..."       # 저장할 때 암호화(§16.9). API·CLI로는 돌려주지 않음
root     = "/out"
encoding = "cp949"            # utf-8(기본) | cp949 | euc-kr | ...
max_connections = 4
idle_timeout    = "60s"
# 그 밖의 상세 옵션(시간 제한, passive, 목록 형식, 시간대 등)은 §16.6 표

[[share]]
name     = "backup"
kind     = "sftp"
host     = "backup.corp"
host_key = "SHA256:3f9k..."     # share trust로 확정하기 전에는 연결하지 않음 (§16.7)
auth     = "key"
user     = "relay"
key      = "dpapi:AQAAANCMnd8B..."
root     = "/data"
```

`users.toml`:
```toml
[[user]]
name  = "alice"
home  = 'D:\sftp\alice'       # "/"에 local 마운트 하나로 해석
perm  = "rwdm"
quota = "10GB"                # 선택: 홈 마운트 상한

[[user.mount]]
path  = "/공용"
share = "pub"
perm  = "r"

[[user.mount]]
path  = "/장비A"
share = "equip-a"
sub   = "/alice"              # 선택: 공유 폴더 안의 하위 경로로 좁힘
perm  = "rw"
```
- `home`은 필수다. 홈이 `/`의 local 마운트다.
- 공유 폴더 이름은 1–32자의 영문·숫자·`_`·`-`·`.`이다. 용량 키(`share:<name>`), 감사 기록, API 경로, CLI 인자에 그대로 쓰이기 때문이다. 사용자에게 보이는 이름은 마운트 경로(`/공용`)로 정한다.
- 공유 폴더에는 `allow_symlink_create = true`(선택, 기본 거부)를 둘 수 있다(§16.8).
- 마운트가 없는 예전 형식의 `users.toml`도 그대로 읽힌다(마이그레이션 없음).

### 16.3 경로 해석

1. **공통 정규화**: `/`로 나누고 `.`·`..`를 문자열 수준에서 처리한다. 루트 위로는 못 올라간다. 빈 이름, NUL, 제어 문자, `\`는 모든 백엔드에서 거부한다.
2. **마운트 선택**: 구성요소 단위로 **가장 긴 접두어**가 맞는 마운트를 고른다. `/공용x`는 `/공용`에 걸리지 않는다. 대소문자는 구분하지 않는다.
3. **이름 검사는 백엔드별로**: 장치 이름(`CON`, `AUX`…), 이름 끝의 `.`·공백, `:`(대체 데이터 스트림) 거부는 Windows 규칙이라 `local`에만 적용한다. 원격 유닉스 FTP 서버의 `aux.c`, `a:b` 같은 정상 이름에 접근할 수 있어야 한다.
4. **합성 디렉터리**:
   - 마운트 지점과 그 조상(`/a/b`를 마운트하면 `/a`)은 합성 디렉터리다.
   - 목록에는 실제 내용과 마운트 이름이 합쳐 보이고, 이름이 겹치면 마운트가 이긴다.
   - **SFTP 클라이언트는** 마운트 지점 디렉터리를 지우거나 이름을 바꾸거나 덮어쓸 수 없다. 마운트 자체(경로·공유 폴더·하위 경로·권한)를 바꾸는 것은 관리자 몫이다(§16.11).
   - 마운트가 없는 합성 디렉터리는 읽기만 된다.
5. **마운트를 넘는 이름 변경은 거부**한다(`SSH_FX_FAILURE`, "cannot move between folders"). 클라이언트가 복사 후 삭제로 처리하게 둔다. 같은 마운트 안에서만 백엔드의 rename을 쓴다.
6. **유효 권한** = 사용자 `perm` ∩ 마운트 `perm`.
7. 마운트 경로 검증: 절대 경로, 정규화된 형태, 사용자 안에서 중복 금지.

### 16.4 파일시스템 계층

- `sftp.rs`는 디스크를 직접 만지지 않고 세션마다 하나인 `fs::UserFs`(마운트 테이블 해석, 링크 따라가기, 권한·용량 검사)를 부른다.
- 백엔드는 `dyn` 트레이트가 아니라 **enum 디스패치**다. local은 `UserFs`가 직접 처리하고, 원격은 `remote::Pool`(FTP | SFTP)로 나뉜다. `agent`는 SFTP 풀에 연결 수단만 바꿔 쓴다(§19). 백엔드 종류는 빌드 시점에 닫혀 있으므로 `async-trait` 의존성과 박싱을 피한다.
- `FsError`: `NotFound`, `Denied`, `Exists`, `InvalidName`, `QuotaExceeded`, `Failure`, `Io`. SFTP 상태 코드로 바꾸는 곳은 한 곳이다.
- 핸들 테이블은 local 파일·원격 파일 핸들과 디렉터리 목록 커서를 든다.
- 감사 로그 항목에 `share` 필드가 있다.

### 16.5 local 백엔드

- §8.3의 Windows 경로 검사를 이 백엔드가 적용한다. 링크·정션·바로가기는 거부하지 않고 따라가되, 최종 경로가 사용자의 마운트 루트 안일 때만 허용한다(§16.8).
- **UNC 루트**(`\\nas\in`)는 최종 경로가 `\\?\UNC\nas\in\...`로 나온다. 접두어를 비교하기 전에 루트도 같은 형태로 정규화한다.
- **SMB 계정 주의**: 서비스(LocalSystem)는 SMB 공유에 **컴퓨터 계정(`DOMAIN\HOST$`)** 으로 접속한다. 도메인 밖 NAS나 특정 계정만 허용하는 공유는 거부된다. `share test`가 접근을 확인하고 실패하면 이 이유를 안내한다. 별도 자격 증명으로 SMB에 접속하는 기능은 없다.
- 네트워크 드라이브 문자(`Z:`)는 서비스 세션에 보이지 않는다. UNC 경로를 쓰라고 안내한다.

### 16.6 ftp 백엔드 (원격 FTP·FTPS 중계)

라이브러리: `suppaftp`(MIT OR Apache-2.0)에 `tokio` + `tokio-rustls-ring` 기능을 쓴다. 이미 쓰는 rustls/ring을 공유한다. 이름 변환에는 `encoding_rs`를 쓴다.

**연결**
- 공유 폴더마다 제어 연결 풀(`max_connections`)을 둔다. 모든 세션이 함께 쓰는 풀이다.
- SFTP 세션은 연산마다 연결을 빌렸다가 반납한다. 전송 중인 FTP 파일 하나가 연결 하나를 점유한다(FTP는 연결 하나에 전송 하나). 파일 끝까지 읽으면 열린 채로 있어도 연결을 돌려준다(`tail -f`처럼 핸들을 오래 쥔 사람이 풀을 막지 않게).
- 같은 것을 묻는 요청이 연결을 기다리는 동안 겹치면 한 번만 보내고 답을 나눈다. 대상은 stat(경로 기준)과 파일 끝 256KB 이내의 읽기(경로·오프셋 기준)다. 여러 계정이 같은 설비 로그를 동시에 따라 읽을 때 설비가 받는 요청이 사람 수만큼 늘지 않게 하려는 것이다. 아직 보내지 않은 요청에만 합류하므로 받은 답은 혼자 물었을 때보다 오래된 것이 아니다. 연결이 남으면 기다리는 요청이 없어서 아무것도 묶이지 않는다.
- 풀이 비면 기다리고, 타임아웃이 지나면 실패한다.
- 빌릴 때 `NOOP`로 살아 있는지 확인하고, 끊겼으면 다시 로그인한다. 유휴 연결은 `idle_timeout` 뒤 닫는다.

**모드**
- passive만 지원한다. `EPSV`를 먼저 시도하고, 안 되면(500~504, 또는 `EPSV`에 답해 놓고 다음 명령에 425) `PASV`를 쓴다. `mode = "active"`는 저장할 때 거부한다.
- `PASV` 응답의 IP가 제어 연결 주소와 다르면 기본으로 제어 연결 주소를 쓴다. NAT 뒤 장비에서 흔한 문제이고, FTP bounce도 막는다.

**TLS**
- 기본은 explicit(`AUTH TLS`)에 인증서 검증, 데이터 채널은 `PROT P`다. implicit에서도 로그인 뒤 `PBSZ 0`·`PROT P`를 보내고, 모르는 명령이라고 거부하면 그대로 TLS로 잇는다. `data_protection = "clear"`는 거부한다(제어 연결이 보호되면 데이터 연결도 항상 보호).
- `explicit_if_available`은 중간에서 `AUTH TLS`를 막으면 비밀번호가 평문으로 나가므로 기본값이 아니다. 평문으로 가는 것은 서버가 `AUTH TLS`를 거부할 때뿐이고 경고를 남긴다. 인증서나 `PROT P`가 문제면 실패하고, `ca`나 `pin_sha256`이 있는 공유(전에 TLS로 접속한 서버)는 거부해도 평문으로 가지 않는다.
- 장비의 자체 서명 인증서는 `ca` 파일이나 `pin_sha256` 지문 고정으로 허용한다(둘 중 하나만). 검증을 아예 끄는 옵션은 두지 않는다.
- 인증서를 거부하면 `share test`가 `certificate` 단계 실패로 원인과 서버 인증서의 SHA-256 지문을 보여 준다. 로그인 전에 끊으므로 비밀번호는 보내지 않는다. 관리자가 장비 쪽 지문과 비교한 뒤 `daemun share trust <name> <AB:CD:...>` 또는 웹의 "이 인증서를 신뢰"로 확정하면 `pin_sha256`에 저장하고 `ca`는 지운다. 인증서가 바뀌면 다시 확인해야 한다. 상태는 `needs_trust`가 아니라 `failed`다(서버가 인증서를 갱신하면 저절로 다시 연결된다). 웹 콘솔은 원격 공유 폴더를 저장한 직후(추가, 또는 옵션·비밀 변경) 같은 점검을 스스로 하고, 실패했을 때만 이 화면을 띄운다. 지문 확인 없이 신뢰하지는 않는다(예외는 아래의 `pin_renew`).
- **바뀐 인증서 자동 신뢰** (`pin_renew = true`, 기본 `false`): 서버 인증서가 바뀌면 Daemun이 새 지문으로 접속하고 로그인해 본다. 성공하면 새 지문을 `pin_sha256`에 저장하고, 옛 지문과 새 지문을 감사 기록 `share-pin-renew`에 남긴다. 만료일은 보지 않는다. 첫 지문은 관리자가 확정한다. 다른 컴퓨터가 서버인 척하면 비밀번호가 넘어갈 수 있으므로 내부망에서만 켠다. SFTP 호스트 키에는 적용하지 않는다. 코드는 `daemun-server/src/admin/pins.rs`.
- `tls = "none"`(평문 FTP)도 그대로 허용한다.
- TLS 세션 캐시는 연결마다 따로 둔다. 데이터 연결은 자기 제어 연결의 세션을 재개해야 하고(vsftpd `require_ssl_reuse` 기본값 등이 확인), 풀이 함께 쓰는 캐시는 다른 연결의 세션을 줄 수 있다.

**목록과 stat**
- 목록은 `MLSD`/`MLST`(RFC 3659)를 먼저 쓰고, `FEAT`에 없으면 `LIST`를 파싱한다. 유닉스 `ls -l` 형식과 DOS/IIS 형식을 지원하고, 파싱할 수 없는 줄은 건너뛰며 경고 로그를 남긴다.
- 목록 요청에 450이나 550으로 답하면 `CWD`로 폴더가 있는지 확인한다. 없으면 "없음"이다. 있으면 답이 파일이 없다는 뜻(`No files found` 등)일 때만 빈 폴더로 보고, 아니면 서버의 답을 그대로 담아 실패한다(읽지 못한 폴더가 빈 폴더로 보이지 않게). 서버의 답은 서버 로그에 남긴다.
- stat은 `MLST`, 없으면 `SIZE`+`MDTM`(binary 전송일 때), 그것도 없거나 파일이 아니면 부모 목록에서 찾는다. 목록은 캐시되므로 `SIZE`가 있는데 목록을 쓰면 자라는 로그가 최대 `list_cache`만큼 늦게 보인다.
- 목록은 세션 안에서 잠깐(기본 5초) 캐시한다. SFTP 클라이언트는 목록을 받은 뒤 항목마다 stat을 다시 부르기 때문이다.

**문자 인코딩**
- `encoding`에 따라 이름을 변환한다. 레거시 국내 장비는 CP949/EUC-KR이 흔하다. `utf-8`이면 접속할 때 `OPTS UTF8 ON`을 보낸다.
- 그 인코딩으로 표현할 수 없는 이름으로 만들거나 이름을 바꾸려 하면 거부한다(`InvalidName`).
- 목록에 변환할 수 없는 이름이 오면 숨기고 경고 로그를 남긴다. 깨진 이름으로 엉뚱한 파일을 지우는 사고를 막기 위해서다.

**읽기**
- 파일은 읽기나 쓰기 하나로만 열린다.
- `REST <offset>` + `RETR`로 순차 스트리밍한다. 클라이언트가 이어지는 오프셋을 읽으면 같은 전송을 계속 쓴다.
- 다른 오프셋으로 건너뛰면 `ABOR` 후 새 `REST`로 다시 시작한다. 비용은 데이터 연결 하나다.
- OpenSSH `sftp`와 WinSCP는 read 요청을 여러 개 미리 보내지만 오프셋 순서대로 보내므로 다시 시작하는 경우는 드물다.
- 끝에 닿은 핸들로 다시 읽으면 크기를 다시 묻고, 그사이 파일이 자랐으면 이어서 읽는다. 열어 둔 채 따라 읽는 클라이언트도 새 줄을 받는다.
- 파일 끝 256KB 이내를 읽을 때는 끝까지 한 번에 받아(최대 4MB) 같은 자리를 읽는 요청과 나눈다(위 **연결** 참고).
- `REST`를 지원하지 않는 서버는 0부터만 읽는다. 앞으로 건너뛰면 버리며 읽고, 뒤로 가면 처음부터 다시 받는다.

**쓰기** (`upload = "stream"`만 지원, `spool`은 거부)
- `STOR`를 열고 오프셋 순서대로 온 write를 바로 보낸다. 순서가 조금 어긋난 write는 작은 재정렬 버퍼(8 MiB)에서 맞추고, 넘치면 실패한다. 디스크에 임시 파일을 쓰지 않는다.
- 임의 오프셋 쓰기와 크기 변경은 안 된다. 이어쓰기는 끝에서 `APPE`로만 한다.
- 원격의 최종 응답(`226`)이 성공이 아니면 SFTP `close`가 실패를 돌려준다. 그래서 클라이언트는 업로드 실패를 알 수 있다.
- 닫히기 전에 버려진 업로드는 `ABOR`로 끊는다.

**상세 옵션** — 모두 공유 폴더 단위다. 웹 화면은 **기본**(접속·로그인·TLS·루트·인코딩)과 **고급**(나머지)으로 나눠 보여 준다. CLI는 `daemun share set <name> --opt 키=값`(여러 번), API는 같은 키의 JSON이다. 모르는 키나 잘못된 값은 저장할 때 거부한다.

| 분류 | 옵션 | 기본값 | 내용 |
|---|---|---|---|
| 접속 | `host`, `port` | —, 21(implicit은 990) | |
| | `connect_timeout` / `command_timeout` / `data_timeout` | 15s / 30s / 60s | |
| | `retries`, `retry_delay` | 2, 2s | 연결·로그인 실패 시 재시도(지연은 매번 2배) |
| | `reconnect`, `retry_max`, `health_interval` | `auto`, 5m, 60s | 상태와 재연결 (§20) |
| | `max_connections` | 4 | 제어 연결 풀 크기 |
| | `idle_timeout`, `keepalive` | 60s, 30s | 유휴 연결 닫기, `NOOP` 간격 |
| 로그인 | `user`, `password` | anonymous, — | 비밀번호는 DPAPI 저장(§16.9) |
| | `account` | 없음 | `ACCT` 명령이 필요한 서버 |
| | `init_commands` | `[]` | 로그인 직후 차례로 보낼 명령(예: `SITE UMASK 002`). 응답이 2xx·3xx가 아니면 연결 실패 |
| TLS | `tls` | `explicit` | `explicit`(AUTH TLS) \| `explicit_if_available`(서버가 `AUTH TLS`를 5xx로 거부하면 평문) \| `implicit` \| `none` |
| | `tls_min` | `1.2` | `1.2` \| `1.3` |
| | `ca`, `pin_sha256` | 시스템 신뢰 저장소 | 자체 서명 장비: CA 파일 또는 인증서 지문 고정 |
| | `pin_renew` | `false` | 바뀐 인증서를 자동으로 신뢰 |
| | `server_name` | `host` | 인증서 이름 확인에 쓸 이름(IP로 접속할 때) |
| | `data_protection` | `private` | `private`(PROT P)만 |
| 데이터 연결 | `mode` | `passive` | `passive`만 |
| | `passive_cmd` | `auto` | `auto`(EPSV 후 PASV) \| `epsv` \| `pasv` |
| | `passive_host` | `control` | `control`(PASV 응답의 IP 대신 제어 연결 주소, NAT·bounce 대응) \| `reply` |
| | `transfer_type` | `binary` | `binary` \| `ascii`(줄바꿈 변환, 크기가 달라짐) |
| 목록 | `list_cmd` | `auto` | `auto`(MLSD 후 LIST) \| `mlsd` \| `list` \| `list -a` |
| | `list_format` | `auto` | `auto` \| `unix` \| `dos` |
| | `show_hidden` | `false` | 숨김 파일 포함(`LIST -a`) |
| | `server_timezone` | `UTC` | `LIST` 시각의 시간대, `UTC` 또는 고정 오프셋(예: `+09:00`). MLSD·MDTM은 UTC라 영향 없음 |
| | `list_cache` | `5s` | 같은 세션 안 목록 캐시, `0`이면 끔 |
| 인코딩 | `encoding` | `utf-8` | `utf-8` \| `cp949` \| `euc-kr` \| 그 밖의 WHATWG 이름 일부(shift_jis, gb18030, big5 등) |
| | `utf8_opts` | `auto` | 접속할 때 `OPTS UTF8 ON`을 보낼지 `auto` \| `on` \| `off` |
| 전송 | `upload` | `stream` | `stream`만 |
| | `resume` | `true` | 이어 받기(`REST`)·이어 올리기(`APPE`) |
| | `preserve_mtime` | `true` | `MFMT`(없으면 `SITE UTIME`)로 수정 시각 맞춤. 지원 안 하면 조용히 넘어감 |
| 경로 | `root` | `/` | 원격 기준 루트 |

지원하지 않는 옵션(`source_addr`, `active_addr`, `active_ports`, `tls_session_reuse`, `ccc`, `client_cert`, `client_key`, `temp_upload`, `temp_suffix`, `rate_limit`)은 저장할 때 "not supported yet"으로 거부한다.

`share test`는 연결 → TLS → 로그인 → `init_commands` → 목록 → 데이터 연결 → 쓰기 순서로 확인한다. 실패하면 어느 단계에서 실패했는지와 바꿔 볼 옵션을 알려 준다(예: `425` 데이터 연결 실패이면 `passive_host = reply`).

**기타 연산**
- `rename`은 `RNFR`/`RNTO`, `mkdir`은 `MKD`, `rmdir`은 `RMD`, `remove`는 `DELE`로 한다.
- 크기 변경(setstat size)은 지원하지 않는다.
- 시각 설정은 `MFMT`가 있을 때만 하고, 없으면 조용히 넘어간다. WinSCP는 업로드 뒤 시각을 설정하는데, 이게 실패하면 경고 창이 뜨기 때문이다.

**보안 경계**
- 원격 쪽 `root`는 편의 기능일 뿐 보안 경계가 아니다. 원격 서버의 심볼릭 링크 등으로 벗어날 수 있다. 실제 경계는 **원격 FTP 계정의 권한**이다. 공유 폴더마다 필요한 권한만 가진 FTP 계정을 쓰라고 문서와 화면에서 안내한다.
- 원격 주소는 관리자만 정한다. SFTP 사용자가 임의 주소로 연결을 시킬 방법은 없다(SSRF 없음).
- 나가는 연결이므로 Windows 방화벽 인바운드 규칙은 필요 없다. 아웃바운드를 막는 환경이라면 `share test`가 연결 실패 이유로 안내한다.

**테스트**: `tests/remote.rs`가 테스트 안에서 띄우는 FTP 서버(`libunftp`, Apache-2.0, dev-dependency만)로 FTP 중계와 FTPS 인증서 신뢰를 확인한다. `LIST` 파싱은 실제 출력 샘플(유닉스, IIS, CP949 이름)을 고정 테스트로 둔다.

### 16.7 sftp 백엔드 (원격 SFTP 중계)

라이브러리: russh 클라이언트 + russh-sftp 클라이언트. 이미 쓰는 crate라 의존성이 늘지 않는다.

**호스트 키 검증 (필수)**
- `host_key = "SHA256:..."`로 지문을 고정한다.
- 처음 등록할 때 `share test`가 원격 지문을 보여 준다. 관리자가 `daemun share trust <name> <SHA256:...>` 또는 웹의 "이 키를 신뢰"로 확정하기 전에는 이 공유 폴더에 연결하지 않는다(상태 `needs_trust`).
- 키가 바뀌면 연결을 거부하고 감사 기록 `share-host-key-changed`를 남긴다. 검증을 끄는 옵션은 두지 않는다.

**상세 옵션** (FTP와 같은 방식: 기본/고급, `--opt 키=값`)

| 분류 | 옵션 | 기본값 | 내용 |
|---|---|---|---|
| 접속 | `host`, `port` | —, 22 | |
| | `connect_timeout`, `retries`, `retry_delay` | FTP와 같음 | |
| | `reconnect`, `retry_max`, `health_interval` | FTP와 같음 | §20 |
| | `keepalive` | 30s | `keepalive@openssh.com` |
| | `max_connections` | 1 | 공유 폴더당 SSH 연결 수 |
| 인증 | `auth` | `password` | `password` \| `key` \| `key+password` |
| | `user`, `password` | —, — | |
| | `key`, `key_passphrase` | 없음 | OpenSSH 형식 개인 키. DPAPI로 감싸 저장. CLI는 `--key-file <파일>` |
| 인코딩 | `encoding` | `utf-8` | `utf-8`만 |
| 전송 | `preserve_mtime` | `true` | |
| | `rename` | `auto` | `auto`(`posix-rename@openssh.com` 있으면 사용) \| `posix` \| `plain` |
| 경로 | `root` | `/` | |

지원하지 않는 옵션(`source_addr`, `kex`, `ciphers`, `macs`, `host_key_algorithms`, `legacy_algorithms`, `max_channels`, `temp_upload`, `rate_limit`)은 저장할 때 거부한다.

**연산**
- SFTP끼리는 임의 오프셋 읽기·쓰기, 크기·시각 설정이 그대로 전달된다. 다만 파일은 읽기나 쓰기 하나로만 열린다.
- 채널: Daemun 세션이 원격 파일 핸들을 여는 동안 채널 하나를 점유하고, 닫으면 풀로 돌려준다.

**루프 방지**
- 원격 호스트 키가 이 서버의 키와 같으면 신뢰와 연결을 거부한다("a share cannot relay to itself").

**보안 경계**
- FTP와 같다. 경계는 원격 계정 권한이고, 원격 링크는 원격 서버가 따라간다(§16.8).

**테스트**: `tests/remote.rs`가 Daemun 자신을 원격 SFTP로 띄워(루프 방지는 테스트 설정으로 우회) 호스트 키 확정 후 중계와, 열린 다운로드가 다른 공유 폴더 추가 뒤에도 유지되는지 확인한다.

### 16.8 심볼릭 링크·정션·바로가기

**목표**: 사용자가 링크나 바로가기(`.lnk`)를 열면 대상이 열린다. 단, 대상이 그 사용자가 접근할 수 있는 곳일 때만이다.

**원칙: 링크는 따라가고, 권한은 최종 위치로 다시 정한다.** 경로 탈출 방지는 3번 검사가 맡는다.
1. 링크를 끝까지 따라간 **최종 실제 경로**를 핸들에서 구한다(`GetFinalPathNameByHandleW`).
2. 그 경로가 **이 사용자의 어느 local 마운트 루트 안**인지 찾는다(가장 긴 루트).
3. 찾으면 **대상 마운트의 권한과 용량 제한**으로 처리한다. 링크가 놓인 마운트의 권한이 아니다.
   - 여러 마운트의 루트가 최종 경로를 품으면 **가장 깊은 루트**가 대상이다. 홈 안에 둔 공유 폴더는 홈 경로로 들어가도 공유 폴더의 권한과 용량 제한을 따른다.
   - 같은 폴더가 여러 번 마운트되어 있으면(예: `/공용`은 `r`, `/a/b`는 `rw`) 그 경로로 들어온 마운트를 쓴다. 링크로 들어와 어느 쪽인지 정할 수 없으면 권한이 가장 좁은 마운트를 쓴다.
   예를 들어 `rwdm` 홈 안에서 읽기 전용 공유 폴더를 가리키는 링크로는 쓰기가 거부된다.
4. 못 찾으면 **깨진 링크**로 보인다. 마운트 밖, 다른 사용자 홈, 시스템 폴더가 여기에 해당한다. 목록에는 링크로 나오지만 열기와 stat은 `PERMISSION_DENIED`를 돌려준다.

| 종류 | 처리 |
|---|---|
| 파일·디렉터리 심볼릭 링크 (`mklink`, `mklink /D`) | 위 원칙. 상대·절대 대상 모두 |
| 정션 (`mklink /J`), 볼륨 마운트 지점 | 디렉터리 링크와 같게 |
| 바로가기 `.lnk` | 아래 참고 |
| 클라우드 자리표시자(OneDrive 등), 중복 제거(dedup) 파일 | 링크가 아니라 일반 파일로 다룬다(읽을 때 내려받기·복원이 일어남) |
| 그 밖의 모르는 재분석 지점 | 거부 |
| 원격 SFTP | 원격 서버가 따라간다. `readlink`는 대상이 공유 폴더 `root` 안이면 가상 경로로 바꿔 보여 주고, 밖이면 대상을 숨긴다 |
| 원격 FTP | FTP에는 링크 개념이 없다. MLSD의 `type=OS.unix=slink`나 `LIST`의 `l` 항목은 서버가 따라가므로, `CWD`를 시도해 파일인지 디렉터리인지 판별해서 보여 준다 |

**`.lnk` 바로가기**
- MS-SHLLINK 형식에서 대상 경로를 꺼낸다. 순서는 LinkInfo의 로컬 경로, UNC 경로, 상대 경로다. 꺼낸 뒤에는 위 원칙을 그대로 적용한다.
- 파서는 직접 구현했다(`daemun-core/src/lnk.rs`). 신뢰할 수 없는 입력이므로 파일 크기 상한(64 KiB)을 둔다.
- 목록에서 이름은 그대로(`보고서.lnk`) 두고 종류만 링크로 표시한다.
- 환경 변수가 들어간 대상(`%USERPROFILE%\...`)은 서비스 계정 기준으로 풀리면 엉뚱한 곳을 가리킨다. 그래서 풀지 않고 깨진 링크로 처리한다.
- 바로가기가 다른 바로가기를 가리키는 경우 따라가는 깊이는 8까지다.

**SFTP 연산**
- `stat`은 링크를 따라가고, `lstat`은 링크 자체(종류 = 링크)를 돌려준다. 그래서 WinSCP와 FileZilla가 링크 아이콘을 표시하고 대상으로 이동할 수 있다.
- `readlink`는 대상을 **가상 경로**로 돌려준다. 실제 경로(`D:\...`)는 절대 노출하지 않는다. 대상이 마운트 밖이면 실패한다.
- `realpath`는 링크를 따라간 가상 경로를 돌려준다.
- 링크를 지우거나 이름을 바꾸면 **링크 자체만** 바뀌고 대상은 그대로다. 필요한 권한은 링크가 놓인 마운트의 `d`다.
- 정션을 `rmdir`하면 정션만 지워지고 대상 내용은 남는다. 재귀 삭제도 링크 안으로 들어가지 않는다.
- 링크 만들기(`symlink`)는 기본으로 거부한다. 공유 폴더 옵션 `allow_symlink_create = true`이면 같은 마운트 안 대상에 한해 상대 링크로 만든다. Windows 권한(SeCreateSymbolicLinkPrivilege 또는 개발자 모드)이 없으면 `SSH_FX_FAILURE`를 돌려준다.

**경쟁 조건(TOCTOU)**
- 검사와 사용 사이에 링크를 바꿔치기하는 공격을 막는 방법:
  - 파일을 **먼저 핸들로 연다**(`CreateFileW`, 링크를 따라감).
  - 그 핸들의 최종 경로로 마운트를 판정한다.
  - 읽기와 쓰기는 **같은 핸들**로 한다.
- 삭제와 이름 변경도 핸들 기반이다(`FILE_DISPOSITION_INFO`, `FILE_RENAME_INFO`). 링크 자체가 대상이면 `FILE_FLAG_OPEN_REPARSE_POINT`로 연다.
- 순환 링크는 Windows가 `ERROR_CANT_RESOLVE_FILENAME`으로 끊는다.
- 목록에서 항목마다 대상을 해석하면 느리다. 그래서 목록에는 종류만 링크로 표시하고, 대상은 stat이나 open 때 해석한다.

**테스트**: `tests/mounts.rs`(마운트·링크·바로가기·용량), `tests/sftp.rs`, `tests/control.rs`(공유 폴더 관리와 실행 중 마운트 변경). 마운트 안·밖·다른 사용자 홈을 가리키는 링크, 읽기 전용 공유 폴더를 가리키는 링크로 쓰기, 정션 `rmdir`, `.lnk`의 로컬·UNC·상대·환경 변수 대상, 접두어 경계(`/공용x`), 마운트 지점 삭제·rename 거부, 교차 rename 거부, 권한 교집합, UNC 루트 접두어, 예전 `users.toml` 로드를 본다. 바로가기 테스트는 실제 셸(`WScript.Shell`)로 `.lnk`를 만든다.

### 16.9 비밀 정보

- 원격 비밀번호와 키는 `shares.toml`에 **DPAPI 기계 범위**(`CryptProtectData` + `CRYPTPROTECT_LOCAL_MACHINE`)와 Daemun 고유 엔트로피로 암호화해 `dpapi:v2:` 접두어를 붙여 저장한다.
  - 0.1.0은 엔트로피 없이 `dpapi:<base64>`로 저장했다. 이 PC의 어느 프로그램이든 호출 한 번으로 열 수 있는 형태다. 이 값도 그대로 읽고, 다음에 `shares.toml`을 저장할 때 v2로 다시 감싼다(다른 PC에서 가져와 열리지 않는 값은 그대로 둔다). 다시 감싼 공유는 지문(fingerprint)이 한 번 바뀌어 열린 원격 핸들이 한 번 정리된다.
  - 엔트로피는 `daemun.exe` 안에 있으므로 exe를 읽을 수 있는 로컬 사용자는 여전히 열 수 있다. 문턱을 높일 뿐이다.
  - 1차 보호는 파일 ACL(§7.1)이다. DPAPI는 파일이 다른 PC로 복사됐을 때를 막는다.
  - 이 PC의 관리자는 복호화할 수 있다. 관리자에게서 숨기는 것은 목표가 아니다.
- 비밀번호·키는 `secrets` 필드로만 오가고 `--opt` 옵션으로는 받지 않는다. `shares.toml`에 직접 적은 평문은 읽을 때 DPAPI로 감싸 다시 쓴다.
- 웹 API, IPC, CLI 목록은 비밀번호를 돌려주지 않는다(`has_password: true`만). 쓰기 전용 필드다. 일반 로그와 감사 로그에도 남기지 않는다.
- 오프라인 CLI도 같은 DPAPI를 쓴다. 데이터 폴더에 접근하려면 어차피 관리자 권한이 필요하다.

### 16.10 용량 제한

**단위**
- 사용자 `quota`: 그 사용자의 **홈 마운트**에 대한 상한이다.
- 공유 폴더 `quota`: **공유 폴더 전체**에 대한 상한이다. 마운트한 모든 사용자가 함께 쓴다.
- 쓰기는 대상 마운트에 걸린 제한 하나만 검사한다. 사용자 합계 상한은 두지 않는다. 공유 폴더 사용량을 누구에게 매길지 모호하기 때문이다.

**local 사용량 추적**
- 제한이 있는 폴더만 추적한다. 시작할 때 백그라운드로 스캔한다. 스캔이 끝나기 전에는 마지막으로 저장한 값(`usage.toml`)을 쓴다.
- 이후에는 write, 크기 변경, remove, rename 때마다 증분으로 갱신한다.
- 하루에 한 번 다시 스캔해서 Daemun 밖에서 바뀐 내용을 보정한다. 수동으로는 `daemun quota rescan`을 쓴다.
- write마다 `사용량 + 늘어나는 바이트 > 상한`이면 `SSH_FX_FAILURE` "quota exceeded"를 돌려준다(SFTP v3에는 전용 코드가 없음). 그때까지 쓴 부분 파일은 남기고, 지울지는 클라이언트가 정한다.

**원격 백엔드**
- 원격 공유 폴더는 용량 제한을 지원하지 않는다. 설정하면 거부한다. 원격 사용량을 아는 방법이 전체 목록을 도는 것뿐이고, 다른 경로로 쓰인 양은 알 수 없기 때문이다.

**표시**
- 웹의 계정·공유 폴더 화면에 사용량 막대를 보여 준다.
- `daemun user list`와 `daemun share list`에 사용량과 상한을 보여 준다.

### 16.11 관리 인터페이스

| 기능 | CLI | 웹 / API |
|---|---|---|
| 공유 폴더 목록 | `daemun share list` | **공유 폴더** 메뉴 / `GET /shares` |
| 추가 (local) | `daemun share add <name> --path <dir> [--quota 200GB] [--allow-symlink-create]` | `POST /shares` |
| 추가 (FTP/FTPS) | `daemun share add <name> --ftp <host[:port]> --user <u> --password-stdin [--opt tls=implicit\|none] [--opt root=/out] [--opt encoding=cp949]`, 자체 서명이면 `daemun share trust <name> <AB:CD:...>` | `POST /shares`, `POST /shares/{name}/trust` |
| 추가 (SFTP) | `daemun share add <name> --sftp <host[:port]> --user <u> (--password \| --password-stdin \| --key-file <file> [--key-passphrase])`, `daemun share trust <name> <SHA256:...>` | 같은 화면 / `POST /shares/{name}/trust` |
| 추가 (에이전트) | `daemun share add <name> --agent <agent> --export <export> [--opt root=/sub]` | `POST /shares` (화면 없음) |
| 변경 / 삭제 | `daemun share set <name> [--path ..] [--quota ..] [--opt 키=값 …]` / `daemun share del <name> [--force]` | 공유 폴더 편집의 **고급** / `PATCH`·`DELETE /shares/{name}` |
| 접속 확인 | `daemun share test <name>` (연결, 로그인, 목록, 쓰기 가능 여부) | `POST /shares/{name}/test` |
| 상태·다시 연결 | `daemun share status [name] [--watch]`, `daemun share reconnect <name>` | `POST /shares/{name}/reconnect` (§20) |
| 사용자 마운트 | `daemun user mount add <user> <path> <share> [--sub ..] [--perm r]`, `daemun user mount set <user> <path> [--path 새경로] [--share ..] [--sub ..] [--perm ..]`, `daemun user mount del <user> <path>`, `daemun user mount list <user>` | 계정 편집 화면 / `PUT /users/{name}/mounts` (전체 교체) |
| 홈 용량 제한 | `daemun user add|set <name> --quota 10GB` (`0`이면 해제) | 계정 편집 화면 / `PATCH /users/{name}`의 `quota` |
| 용량 재계산 | `daemun quota rescan` | 공유 폴더 화면 버튼 / `POST /quota/rescan` |

- 구현은 `AdminService` 한 곳에만 있다(§3 원칙). IPC 요청은 §11.
- 이벤트는 `SharesChanged`, 감사 로그 동작은 `share-add`, `share-update`, `share-del`, `share-trust`, `share-reconnect`, `user-mount`.
- **변경 적용** — 마운트와 공유 폴더는 실행 중에 언제든 바꿀 수 있고, 접속 중인 세션에도 바로 반영된다:
  - 계정이나 공유 폴더가 바뀌면 `State.fs_generation`이 올라가고, 각 세션은 다음 요청에서 이를 보고 자기 마운트 테이블을 새로 만든다. 다음 연산부터 새 테이블을 쓴다.
  - 마운트 추가, 경로 변경, 권한 변경: 즉시 적용된다. 권한을 줄이면 이미 열린 쓰기 핸들도 다음 write부터 거부된다.
  - 마운트 제거, 공유 폴더 대상·접속 정보 변경: 그 마운트에서 열린 핸들만 닫는다(해당 요청은 `SSH_FX_FAILURE`). 세션 전체를 끊지는 않는다.
  - 원격 공유 폴더의 접속 정보가 바뀌면 연결 풀을 비우고 새 설정으로 다시 연결한다.
  - 마운트한 사용자가 있는 공유 폴더는 `--force` 없이는 지울 수 없다. `--force`이면 마운트도 함께 제거된다.

## 17. SSH 셸과 명령 실행

**목적**: 서버 관리자가 SSH로 서비스 재시작·상태 확인 같은 작업을 하게 한다. SFTP 전용 계정에는 열리지 않는다.

**권한**
- 계정 설정 `shell`(기본 `false`). CLI `daemun user add <name> --shell`, `daemun user set <name> --shell true|false`, 웹 계정 편집의 "SSH 셸과 명령 실행 허용", API `shell` 필드.
- 권한은 로그인 때가 아니라 **채널을 열 때마다** 현재 계정 정보로 확인한다. 꺼진 계정은 `channel_failure`와 감사 `shell-denied`.
- 권한을 **켜져 있다가 끌 때만** 그 계정의 세션을 모두 끊는다(열린 셸 포함). 다른 항목만 바꾼 저장은 아무도 끊지 않는다.
- 명령은 **서비스 계정(LocalSystem)으로** 실행된다. 이 권한은 사실상 서버 관리자 권한이라서 화면과 CLI 도움말에 그렇게 적는다. 이 권한을 줄 수 있는 웹 콘솔 관리자(`server` 권한)도 마찬가지다(§13).

**실행**
- `exec`: `%ComSpec% /d /s /c "<명령>"`. 명령은 받은 그대로 넘긴다(다시 따옴표로 감싸면 파이프·리디렉션이 깨짐). stdout은 데이터, stderr는 확장 데이터(1), 종료 코드는 `exit-status`.
- `shell`: `%ComSpec% /d`.
- `pty-req`가 있으면 ConPTY로 실행하고 `window-change`로 크기를 바꾼다. 크기 0×0(터미널 없는 `ssh -tt`)은 80×24로 본다. 없으면 파이프로 실행한다.
- 작업 폴더는 계정의 홈, 환경은 서비스 환경에 `DAEMUN_SSH_USER=<계정>`을 더한 것.
- 클라이언트의 EOF는 입력의 끝일 뿐이다. 파이프 실행이면 자식의 stdin을 닫고, 채널은 프로세스가 끝나고 출력이 다 나간 뒤 `exit-status` → EOF → close 순서로 닫는다.

**프로세스 정리**
- 자식은 일시 정지 상태로 만들어 **작업 개체(job object)** 에 넣은 뒤 시작한다(`KILL_ON_JOB_CLOSE`). 자식이 띄운 프로세스도 같은 작업에 들어간다.
- 주 프로세스가 끝나거나, 클라이언트가 끊거나, 관리자가 세션을 끊거나, 서비스가 멈추면 작업 전체를 종료한다. 작업에 `BREAKAWAY_OK`를 주므로 `CREATE_BREAKAWAY_FROM_JOB`으로 일부러 빠져나간 프로세스만 남는다(셸 권한이 이미 관리자 권한이라 막지 않음).
- 상속 핸들은 표준 입출력 세 개로 제한한다(`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`).

**서비스 재시작**
- 서비스를 멈추면 세션과 그 안의 모든 프로세스가 끝나므로, 셸에서 `Restart-Service`를 쓰면 다시 시작되지 않는다.
- `daemun service restart`는 `DAEMUN_SSH_USER`가 있으면(= Daemun 세션 안) 자기 자신을 분리된 프로세스로 작업 밖에서(`CREATE_BREAKAWAY_FROM_JOB`) 다시 실행해 재시작을 맡기고 바로 끝난다. 세션은 끊기고, 다시 접속하면 된다.
- 분리된 프로세스의 출력은 데이터 폴더 `logs\restart.log`에 남는다. 다시 접속해서 결과를 확인한다.
- 재시작 프로세스는 띄우기 전에 자기 표준 입출력 핸들을 상속 불가로 바꾼다. 상속되면 세션의 출력 파이프가 열린 채로 남아, 서비스는 그 파이프가 닫히기를, 재시작은 서비스가 멈추기를 서로 기다린다. 같은 이유로 채널은 프로세스가 끝난 뒤 출력을 최대 3초만 기다리고, 서버 런타임 종료도 5초로 제한한다.

**하지 않는 것**
- 포트 포워딩, X11, agent forwarding은 거부한다(에이전트로 가는 `ssh -J`만 예외, §18.5).
- 계정별 Windows 사용자로 실행하지 않는다.
- 파이프 실행(`ssh host 명령`)의 출력은 콘솔 코드 페이지 그대로 나간다. 한국어 Windows에서는 `sc query`, `dir` 같은 명령의 한글이 CP949로 온다. 바이너리 출력을 깨지 않으려고 서버에서 변환하지 않는다. 한글이 필요하면 `ssh -t`(ConPTY, UTF-8)를 쓴다. `chcp 65001`은 효과가 일정하지 않았다.

**테스트**: `tests/shell.rs`(종료 코드·홈 폴더, 입력 후 EOF, stderr 분리, ConPTY 셸, 권한 없음·회수 후 거부), `tests/control.rs`(회수할 때만 끊김), `tests/sftp.rs`(권한 없는 계정 거부).

## 18. daemun-agent: 다른 서버로 가는 문

**목적**: 관리자가 다른 Windows 서버에 작은 에이전트만 두면, Daemun 사용자가 그 서버의 폴더를 마운트하고(SFTP) 그 서버에 SSH로 들어갈 수 있다. 대상 서버에는 SSH 서버, 인바운드 포트, 방화벽 규칙이 필요 없다.

### 18.1 연결 방향과 전송
- 에이전트가 **Daemun으로 나가는** SSH 연결 하나를 맺고 유지한다. Daemun의 SSH 포트를 그대로 쓴다. NAT 뒤 서버도 된다.
- 로그인 뒤 에이전트는 `tcpip-forward`(주소 `daemun-agent`, 포트 0)를 요청한다. Daemun은 그 서버로 가는 연결이 필요할 때마다 같은 연결 위에 `forwarded-tcpip` 채널을 연다.
- 채널 하나가 TCP 연결 하나처럼 쓰인다. 그 위에서 **에이전트가 SSH 서버**, 상대(Daemun 또는 `-J`로 온 클라이언트)가 SSH 클라이언트가 된다. 안쪽 SSH가 끝단 간 암호화·인증을 맡고, 바깥 연결은 터널일 뿐이다.
- 예외: **Daemun이 공유 폴더를 읽고 쓰려고 여는 채널은 안쪽 SSH 없이 SFTP를 바로 싣는다.** 이때는 Daemun이 바깥 연결의 끝이자 안쪽 연결의 끝이라 같은 두 지점 사이를 두 번 암호화하는 셈이고, 바깥 연결이 이미 양쪽을 확인했다(에이전트는 등록 때 고정한 신원 키로, Daemun은 등록 때 고정한 호스트 키로). 요청마다 드는 암호화·포장 비용이 절반으로 준다.
  - 채널 종류는 `forwarded-tcpip`의 connected 포트로 구분한다: `0` = 안쪽 SSH(예전부터의 유일한 종류), `1` = SFTP 직접. 에이전트는 `1`을 신원 `@daemun`에게만 받고, 다른 신원이나 모르는 번호는 거부한다. `ssh -J`와 웹 터미널은 끝단 간 SSH 그대로다.
  - 직접 SFTP도 같은 계정(`@daemun`)과 같은 권한 계산(§18.4), 같은 파일 계층(§8)을 거친다. 바뀌는 것은 운반 방식뿐이다.
  - 에이전트는 `hello`에 `direct_sftp = true`를 실어 지원을 알린다. Daemun은 이를 `agents.toml`에 적고, 없거나 `false`면(예전 에이전트) 안쪽 SSH로 연결한다.
  - 직접 채널은 그 채널을 연 바깥 연결이 살아 있는 동안만 쓴다. 에이전트가 다시 접속하면(연결 번호가 바뀌면) 버리고 새로 연다.
- 에이전트는 TCP 포트를 열지 않는다. 에이전트의 SSH 서버는 터널 채널에서만 동작한다.

### 18.2 구성
- crate `crates/daemun-agent`(실행 파일 `daemun-agent.exe`). `daemun-server`의 `ssh.rs`·`sftp.rs`·`shell.rs`·`fs`(local 백엔드와 경로 검사)를 그대로 재사용한다. 마운트 테이블은 에이전트 설정의 **내보내기 목록**으로 만든다.
- 안쪽 서버는 `daemun-server`의 `SshHandler`를 그대로 쓴다. 터널 채널마다 "이 이름만 `none` 인증" 모드로 만든다. 계정은 에이전트 안에서 신원마다 하나씩 만든다: 홈은 데이터 폴더의 빈 `root\`(읽기 전용, 저장하지 않는 `User.home_perm`), 내보내기는 그 아래 마운트(`/data`, `/logs`).
- 안쪽 서버는 인증 방식이 `none` 하나뿐이라, 이름이 틀린 `none`이 한 번 거부되면 russh가 연결을 끊는다. 다시 시도하려면 채널을 새로 연다.
- 웹 화면은 없다. 서비스로 설치(`daemun-agent service install`, LocalSystem)하거나 `daemun-agent run`으로 띄운다. `daemun-agent status`는 설정과 터널 연결 여부를 보인다.

### 18.3 등록 (enrollment)
1. Daemun 관리자: `daemun agent add srv01 [--address <주소>]` (API `POST /api/v1/agents`). Daemun이 **일회용 토큰**(24시간)을 만들고, 실행할 명령을 보여 준다.
   - 토큰 = `dmn1_` + base64url(JSON `{n, h, p, k, s}`: 이름, 주소, 포트, **Daemun 호스트 키 지문**, 비밀). 그래서 에이전트는 처음 본 키를 믿지 않고 토큰에 적힌 키만 믿는다. 주소 기본값은 이 컴퓨터 이름이다.
2. 대상 서버 관리자: `daemun-agent enroll <토큰> --export data=D:\data:rw [--export logs=E:\logs:r] [--shell] [--server <host:port>]` → `daemun-agent service install`.
   - 내보내기 권한은 `r`, `w`, `d`, `m` 조합이고 기본은 `r`이다. `--server`는 NAT 앞 주소가 토큰과 다를 때 쓴다.
   - 에이전트는 Ed25519 신원 키와 안쪽 호스트 키를 만들어 데이터 폴더(ACL 잠금, §7.1과 같음)에 두고, 토큰의 비밀 값을 `agent:<이름>` 비밀번호로 써서 한 번 로그인한다. 그 연결은 `exec enroll <JSON>`(신원 공개 키, 안쪽 호스트 공개 키, 보고 내용)만 할 수 있다. 토큰은 그 즉시 무효가 된다. Daemun은 비밀 값의 SHA-256과 만료 시각만 저장한다.
3. 이후 접속은 사용자 이름 `agent:srv01` + 신원 키(publickey)로 한다. Daemun은 `agents.toml`에 이름, 고정한 신원 키, 에이전트 호스트 키(안쪽 SSH용), 내보내기 목록(에이전트가 알려 준 것), 마지막 접속 시각·버전을 둔다.
- `daemun agent del srv01`은 등록을 지우고 연결을 끊는다. 지워진 키로는 다시 접속할 수 없다. `daemun agent rekey srv01`은 새 토큰을 내준다(서버 교체 시).
- 에이전트 계정은 일반 계정과 이름 공간이 다르다(`agent:` 접두어). 에이전트 연결에는 SFTP·셸·일반 포워딩 요청을 허용하지 않고, `tcpip-forward`(자기 이름), keepalive, 세션 채널 하나에서 `exec hello <JSON>`(버전, 내보내기, `--shell`)만 받는다. Daemun은 hello를 실행하지 않고 `agents.toml`에 적는다.
- 감사 기록: `agent-enroll`, `agent-online`, `agent-offline`, `agent-denied`, `agent-del`.

### 18.4 대상 서버 쪽 경계
- **에이전트 설정이 최종 경계다.** Daemun이 무엇을 요청하든 에이전트는 내보낸 폴더 밖을 보지 않고(경로 검사는 §8.3 그대로), `--shell`로 허용하지 않았으면 셸·명령을 거부한다. Daemun이 털려도 대상 서버에서 할 수 있는 일은 그 서버 관리자가 정한 범위까지다.
- 채널을 여는 쪽은 `forwarded-tcpip`의 originator 주소에 신원 이름, originator 포트에 권한 비트(`r`=1, `w`=2, `d`=4, `m`=8, `shell`=16, Daemun 서비스=256)를 싣는다. `ssh -J`면 신원은 Daemun 계정 이름이고 비트는 그 계정의 권한·`shell`이다. 마운트·업데이트처럼 Daemun이 스스로 여는 채널은 신원 `@daemun`(계정 이름 규칙에 맞지 않아 계정과 겹치지 않음), 비트 `rwdm`+서비스다(마운트 권한은 Daemun이 적용).
- 에이전트 쪽 권한 = 전달된 비트 ∩ 내보내기 권한. 셸은 전달된 `shell` 비트 **그리고** 에이전트 `--shell`.
- 셸은 대상 서버의 LocalSystem으로 실행된다(§17과 같은 모델).

### 18.5 SSH 접속 (`ssh -J`)
- 사용 예: `ssh -J ops@daemun:2222 ops@srv01`. 첫 홉은 Daemun 로그인, 두 번째 홉은 Daemun이 `srv01` 에이전트로 이어 준 터널이다.
- Daemun은 `direct-tcpip` 채널을 **등록된 에이전트 이름만** 대상으로 받는다(포트 22 또는 0). 그 밖의 호스트·포트는 거부한다. 열린 프록시가 되지 않게 하는 핵심 규칙이다.
- 계정 설정 `agents = ["srv01", "web-*"]`(이름 또는 `*` 패턴, CLI `daemun user set <name> --agents srv01,web-*`)에 맞는 에이전트로만 갈 수 있다. 감사 기록 `agent-connect` / `agent-connect-denied`.
- **안쪽 인증은 Daemun 계정 전달이다.** Daemun이 채널을 열 때 originator 필드로 "이 채널은 계정 ops가 열었다"를 알린다(§18.4). 에이전트는 자기 터널(신원 키로 인증된 Daemun)에서 온 이 주장을 믿고, 같은 이름으로 오는 안쪽 로그인을 `none` 인증으로 받는다. 비밀번호를 한 번만 묻는다.
  - 안쪽 사용자 이름이 전달된 계정과 다르면 거부한다. 에이전트는 터널에서 온 채널이 아니면 이 주장을 받지 않는다(에이전트는 TCP 포트를 열지 않으므로 다른 경로가 없다).
- 에이전트 호스트 키는 등록 때 고정되므로, 클라이언트 `known_hosts`에는 에이전트 이름별로 일정한 키가 남는다.
- 안쪽에서는 셸·`exec`·SFTP가 모두 된다. 셸·`exec`는 Daemun 계정의 `shell` 권한 **그리고** 에이전트의 `--shell`이 모두 있어야 한다.

### 18.6 연결 유지
- 에이전트는 끊기면 지수 백오프(1초부터 최대 60초, 무작위 흔들림)로 다시 접속한다. 30초마다 keepalive를 보내고, 3번 답이 없으면 끊고 다시 연결한다.
- Daemun은 에이전트마다 등록 여부, 연결 여부, 접속 주소, 연결 시각, 마지막 보고 시각, 버전, 내보내기, 안쪽 호스트 키를 보여 준다(`daemun agent list`, `GET /api/v1/agents`, 이벤트 `AgentHealth`·`AgentRemoved`).
- 같은 에이전트가 두 번 접속하면 새 연결이 이기고 옛 연결은 닫는다(서버 재시작 후 반쯤 죽은 연결 정리).

### 18.7 에이전트 업데이트
- `daemun agent update <name|--all> <파일> [--sha256 <hex>] [--allow-downgrade]`. `--all`은 등록을 마친 모든 에이전트다. 이름을 주었는데 없는 에이전트가 있으면 아무 데도 보내지 않는다. 웹 **에이전트** 화면에서도 할 수 있다(서버 관리자만, 파일은 Daemun 서버의 경로로 준다).
- Daemun이 신원 `@daemun`으로 안쪽 SFTP의 예약 경로 `/.daemun-update/daemun-agent.new.exe`(에이전트 데이터 폴더의 `update\upload\`)에 올리고 `exec update <sha256> [--allow-downgrade]`를 보낸다. 이 경로는 `@daemun` 계정에만 마운트되고, 내보내기 이름은 `.`으로 시작할 수 없어서 겹치지 않는다.
- `@daemun`의 `exec`는 셸로 가지 않는다. 터널 모드 `SshHandler`에 에이전트가 넣은 훅(`with_service_exec`)이 받고, `update`만 안다. 계정이 같은 명령을 치면 여느 명령으로 실행될 뿐이다.
- 검사: Daemun은 해시(`--sha256`이 있으면 대조)와 `MZ` 머리만 본다. PE 기계 형식, `--version`, 버전 순서는 에이전트가 셀프 업데이트(§22)와 같은 엔진(`daemun-core::update`)으로 자기 설치 폴더의 `daemun-agent.new.exe` 사본에 한다. 에이전트는 서비스로 등록된 exe가 자기 자신이고 이름이 `daemun-agent.exe`일 때만 받는다.
- 에이전트 도우미(`daemun-agent service update-apply`)는 응답이 Daemun에 닿도록 2초 기다린 뒤 서비스를 멈추고 교체한다. 확인은 `tunnel.json`의 버전이 새 버전이고 시각이 이번 시작 이후인지, 60초까지. 실패하면 되돌린다.
- Daemun은 에이전트마다 동시에 90초까지, 요청할 때와 **다른 연결**(연결 번호로 본다. 초 단위 시각은 같은 초에 다시 붙으면 구별되지 않는다)이 새 버전을 보고할 때까지 기다려 결과를 보인다. 감사 `agent-update`, `agent-update-failed`, `agent-update-refused`.
- 에이전트 쪽에는 `update.lock`이 없다. 끝나지 않은 `state.json`이 10분 안의 것이면 새 업데이트를 거부한다. `agent.toml`은 `backup\<id>\`에 복사하지만 되돌릴 때 자동으로 복원하지는 않는다(업데이트가 바꾸지 않는 파일이다). 에이전트 쪽 `--rollback`·`--status` 명령은 없다(`logs\update.log`, `update\state.json`).

**테스트**: 같은 프로세스 안에서 Daemun과 에이전트를 띄운다(에이전트는 리슨 포트가 없다). 등록 → 터널 → 안쪽 SFTP, `agent` 공유 폴더 업·다운로드와 등록 삭제 후 즉시 실패, 내보내기 밖·읽기 전용 거부, `ssh -J`의 허용 안 된 호스트·포트·에이전트 거부와 이름 불일치 거부, 셸 비트·`--shell` 조합. 업데이트는 `Updater` 트레이트로 교체를 대신하고, "재시작"은 터널을 끊어 다시 붙게 해서 본다. 실제 교체·되돌리기는 업데이트 엔진의 단위 테스트가 맡는다. 셸 실행 자체는 Windows에서만 되므로 다른 OS의 테스트는 "셸 요청이 에이전트까지 가서 시작을 시도함"(종료 코드 127)과 거부를 본다.

## 19. 에이전트 폴더를 마운트로

- 공유 폴더 종류 `agent`: `daemun share add srv01-data --agent srv01 --export data [--opt root=/sub]`. 웹 화면의 공유 폴더 추가에는 이 종류가 없다(CLI·API).
- 백엔드는 `remote/sftp.rs`의 풀을 그대로 쓰고, 연결 단계만 `Connector`(TCP 주소 | 에이전트 채널)로 나뉜다. 풀·핸들·오류 처리·상태·재연결은 같다.
- 호스트 키 확정 단계가 없다(등록 때 고정). 비밀번호·키도 없다(터널이 인증된 Daemun 연결이고, 안쪽은 Daemun 서비스 신원 `@daemun`으로 `none` 인증).
- Daemun의 SFTP는 `posix-rename`을 제공하지 않으므로 `rename = auto`로 둔다. 재시도(`retries`)는 1이다(터널이 없으면 기다려도 소용없고, 끊긴 것은 상태·재연결이 맡는다).
- 옵션: `root`, `connect_timeout`, `retries`, `retry_delay`, `reconnect`, `retry_max`, `health_interval`, `max_connections`(1), `preserve_mtime`.
- 에이전트가 오프라인이면 그 마운트는 §20의 "실패" 상태 규칙을 따른다.

## 20. 마운트 상태와 재연결

### 20.1 상태
원격 공유 폴더(ftp, sftp, agent)마다 상태를 둔다. 에이전트는 연결 여부를 따로 보인다(§18.6).

| 상태 | 뜻 |
|---|---|
| `idle` | 서버 시작이나 설정 변경 뒤 아직 쓰인 적 없음(풀은 필요할 때 연결) |
| `connected` | 마지막 연산·점검이 성공 |
| `connecting` | 연결 중 또는 재시도 중 |
| `failed` | 연결 실패. `since`, `error`(마지막 원인, 예: "TLS: certificate not trusted", "530 login incorrect"), `next_try` |
| `needs_trust` | SFTP 호스트 키 확정 전 또는 키가 바뀜 |
| `disabled` | `reconnect = manual` 상태에서 실패해 관리자의 "다시 연결"을 기다림 |

- 상태가 바뀔 때마다 `Event::ShareHealth { name, health }`(`state`, `error`, `since`, `next_try`, `checked`)를 보낸다. 웹은 기존 SSE로 받아 공유 폴더·계정 마운트 화면의 표시를 바로 바꾼다. 이벤트의 이름은 마운트에 적힌 철자이므로 웹은 대소문자를 무시하고 맞춘다.
- `ShareInfo.health`로 화면을 처음 열 때도 현재 상태가 보인다.
- CLI: `daemun share status [name] [--watch]`, `daemun agent list`.

### 20.2 점검
- 점검은 **이미 열린 유휴 연결**로만 한다: FTP `NOOP`, SFTP `stat .`. 점검 때문에 새 연결을 열지 않는다(`max_connections`와 다투지 않고, 약한 장비에 부담을 주지 않음).
- 유휴 연결이 없으면 점검하지 않고 마지막 상태를 유지한다. 단, `failed`일 때는 `next_try`에 맞춰 연결을 한 번 시도한다(재연결). FTP 유휴 연결은 `idle_timeout`(기본 60초)이 지나면 닫히므로, 쓰지 않는 FTP 공유 폴더는 대개 점검할 연결이 없어 마지막 상태를 유지한다. SFTP는 연결이 이미 닫혔으면 다시 연결해 본다.
- 옵션 `health_interval`(기본 60초, `0`이면 끔).
- 점검 작업은 1초마다 돌며 공유 폴더마다 따로 실행한다(느린 서버가 다른 점검을 막지 않게, 같은 폴더의 점검은 겹치지 않게).

### 20.3 재연결
- 옵션 `reconnect = "auto" | "manual"`(기본 `auto`), `retry_max = "5m"`. 첫 대기는 `retry_delay`(기본 2초)이고, 실패할 때마다 두 배로 늘린다.
- 연결된 상태에서 끊기면 `retries`만큼 다시 시도한 뒤 `failed`가 된다(순간적인 끊김 흡수). 서버가 로그인을 거부하거나 Daemun이 FTPS 인증서를 거부하면 다시 시도하지 않고 바로 `failed`가 된다. `failed`에서 다음 시도 시각이 되면 연산 **하나**만 한 번 연결해 보고, 나머지는 그동안 바로 실패한다.
- 상태는 연결·로그인·점검 결과로만 바뀐다. 파일 하나가 없거나 거부된 것은 서버 상태와 무관하다.
- 이 옵션들을 바꾸면 공유 폴더 설정이 바뀐 것이므로 풀과 상태가 새로 시작된다(`idle`).
- `manual`이면 실패 후 `disabled`가 되고, 관리자가 "다시 연결"할 때까지 시도하지 않는다.
- "다시 연결": CLI `daemun share reconnect <name>`, API `POST /shares/{name}/reconnect`, 웹 버튼. 풀을 비우고 바로 한 번 시도한다. 감사 기록 `share-reconnect`.
- 상태는 풀마다 `remote/health.rs`의 `Health`가 가진다. 검사 지점은 연결을 얻는 두 곳뿐이다: FTP `lease()`(연결 수 제한 대기 **전**), SFTP `conn()`(슬롯 잠금 **전**). 잠금 뒤에 두면 죽은 서버에 연결하는 동안 다른 연산이 모두 그 뒤에 줄을 서서 빠른 실패가 되지 않는다.
- 연결 시도 하나 전체에 마감 시간이 있다. FTP는 `connect_timeout×2 + command_timeout×2`, SFTP는 `connect_timeout×2 + 60초`. FTP 라이브러리는 환영 줄·`FEAT`·`TYPE`을 시간 제한 없이 기다리므로, 연결만 받고 말이 없는 서버(포트를 다른 프로그램이 잡은 경우 등)에서 재시도가 `connecting`에 머물지 않게 한다.
- 서버가 살아 있을 때 들어와 빈 연결을 기다리던 연산은, 그 사이 다른 연산이 끊김을 기록했으면 연결을 시도하지 않고 바로 실패한다(`Ticket::recheck`). 그러지 않으면 줄 선 연산마다 `retries`만큼 죽은 서버를 기다린다.
- 다시 시도하던 연산이 취소되면(클라이언트가 끊음) 다음 연산이 바로 시도할 수 있게 표시를 푼다.

### 20.4 끊긴 동안 SFTP 사용자에게 보이는 것
- `failed`/`disabled`/`needs_trust` 상태에서는 연산이 **바로** `SSH_FX_FAILURE` "remote share unavailable: <원인 요약>"으로 실패한다. 죽은 마운트에서 `connect_timeout × retries`만큼 기다려 클라이언트가 멈춘 것처럼 보이지 않게 한다. SFTP v3에 `NO_CONNECTION` 응답이 있으나 클라이언트들이 세션 전체가 끊긴 것으로 다루므로 쓰지 않는다.
- 마운트 지점 자체는 목록에 그대로 보인다(합성 디렉터리, §16.3). 들어가면 위 오류가 난다. 사라졌다 나타나면 클라이언트 북마크·동기화 도구가 혼란스러워하기 때문이다.
- `next_try` 시각이 지나면 다음 연산이 재연결을 겸한다(그 연산 하나만 기다린다).

## 21. 실시간 로그

- tracing 레이어 하나가 최근 로그를 고정 크기 링 버퍼(5,000줄)에 두고 broadcast로 내보낸다. 파일 로그(§7.1)는 그대로다.
- 웹: **서버 로그** 화면(감사 기록은 **감사 기록** 화면). 줄마다 메시지는 8KB, 필드 값은 2KB에서 잘라 링 버퍼가 수십 MB를 넘지 않게 한다(파일에는 그대로 쓴다). SSE `GET /api/v1/logs/stream?level=..&share=..&user=..`로 실시간 표시하고, 처음에 버퍼 내용을 보낸다. 일시정지, 수준·대상 필터, 검색, 내려받기. 관리자만 볼 수 있다. 스트림은 먼저 구독한 뒤 버퍼를 보내므로 그 사이의 줄을 놓치지 않는다. 읽는 쪽이 뒤처지면 끊지 않고 `skipped` 이벤트로 건너뛴 줄 수를 알린다.
- CLI: `daemun log tail [-f] [-n 50] [--level warn] [--share nas] [--user alice] [--grep 530]`. 제어 파이프는 요청 하나에 응답 하나인 형식을 그대로 두고, `-f`는 "이 번호 다음 줄"(`log_since`)을 0.5초마다 묻는다.
- 원격 연산과 점검은 `remote{share=...}` span 안에서 돈다. 그래서 공유 폴더로 거를 수 있다. 콘솔과 파일이 span 필드 서식을 공유하면 파일에 색 코드가 섞이므로, 파일 쪽은 필드 서식기를 다른 타입으로 둔다.
- 실행 중 상세 로그: `daemun log level remote=debug [--for 30m]`(웹 `GET/PUT /api/v1/logs/level`에도 같은 선택), `default`로 되돌린다. 지정 시간이 지나면 원래 수준으로 돌아간다. 연결 문제를 잡을 때 FTP 명령·응답 코드, TLS 단계, SSH 인증 방식이 보인다. 수준을 바꾸면 감사 기록 `log-level`이 남는다.
  - 짧은 이름: `remote`, `ftp`(FTP 라이브러리 포함), `sftp`, `ssh`(russh 포함), `web`. 그 밖의 값은 `EnvFilter` 지시문 그대로다. 시작 수준(`DAEMUN_LOG`, 없으면 `info,russh=warn`) 뒤에 붙이므로 언제나 "더 자세히"만 된다. 감사 로그는 따로 거르므로 수준을 바꿔도 꺼지지 않는다.
  - 시작 수준의 `russh=warn`처럼 구체적인 지시가 있으면 `trace`만 붙여서는 그 대상이 자세해지지 않는다. russh를 보려면 `ssh=debug`나 `russh=trace`처럼 이름을 적는다.
  - 수준 변경은 콘솔·파일·실시간 로그 세 출력의 필터를 함께 바꾼다(`reload`). FTP 라이브러리는 `log` 크레이트로 남기므로 `LogTracer`를 TRACE까지 열어 두고 걸러내는 것은 필터에 맡긴다. 그래야 실행 중에 올린 수준이 라이브러리 로그에도 닿는다.
- 비밀 정보는 이 레이어에 오지 않는다: 비밀번호·키·토큰은 원래 로그에 남기지 않는다(§16.9). FTP 라이브러리(suppaftp)는 trace 수준에서 보내는 명령을 모두 남기므로(`CC OUT: PASS <비밀번호>`), 실시간 로그는 메시지와 필드를, 콘솔·파일은 쓰기 직전의 줄을 같은 함수로 가린다(`PASS`·`ACCT` → `***`). 테스트가 실시간 로그와 파일 양쪽에 비밀번호가 없음을 확인한다. russh는 trace 수준에서도 사용자 이름과 인증 방식만 남기고 비밀번호는 남기지 않는다.
- FTP 응답은 라이브러리가 바이트 목록으로 남겨서(`CC IN: [50, 50, 48, ...]`) 실시간 로그에서는 글자로 바꿔 보인다(`CC IN: 220 ...`). 파일에는 그대로 남는다.

## 22. SSH/SFTP로 하는 셀프 업데이트

**전제**
- 설치된 서비스만 업데이트한다. `daemun run`(전경 실행)이나 설치되지 않은 상태에서는 거부한다.
- 관리자 계정에 `shell` 권한이 필요하다(§17). 셸 권한이 있는 관리자는 이미 서비스 계정(LocalSystem)으로 아무 프로그램이나 실행할 수 있으므로, 올린 exe의 `--version`을 서비스 계정으로 실행해 보는 것은 새 권한을 주는 것이 아니다. 다만 실행은 10초 제한, 표준 입력 없음, 출력 4 KiB까지만 읽는다.
- 업데이트 파일 경로는 실제 Windows 경로다. 셸 명령은 서비스로 실제 경로에서 돌기 때문이다(§17). 웹 콘솔로 올리는 업데이트는 없다.
- 인터넷에서 새 버전을 받아 오는 자동 업데이트와 Authenticode 서명 확인은 하지 않는다.

**흐름**
1. 새 `daemun.exe`를 SFTP로 자기 홈에 올린다.
2. `ssh ops@server "daemun service update C:\sftp\ops\daemun.exe --sha256 <값> [--allow-downgrade]"`. 새 exe에는 `--sha256`이 필수다. 없으면 릴리스의 `.sha256` 파일 값을 주라는 오류를 낸다. 새 exe는 LocalSystem으로 돌므로, 올리는 도중 바뀐 파일을 받지 않게 한다.
3. 설치된 exe 경로와 `--data-dir`은 CLI 자신이 아니라 서비스에 등록된 명령줄(SCM `query_config`)에서 얻고, `CommandLineToArgvW` 규칙으로 나눈다. 설치된 버전은 설치된 exe의 `--version`을 실행해 읽는다. 서비스 exe 이름은 `daemun.exe`여야 한다(아니면 거부). 설치 폴더와 exe에 `install`과 같은 검사(`refuse_if_changeable`)를 다시 한다. 폴더 권한이 바뀌었으면 거부한다.
4. 후보를 **먼저** 설치 폴더에 `daemun.new.exe`로 복사하고, 모든 검사는 그 사본에 한다. 홈에 올린 파일은 검사한 뒤에도 바뀔 수 있으므로 검사한 파일과 실행할 파일을 같게 한 것이다. 홈의 파일을 그 자리에서 바꿔 끼우지 않는 것도 `install`이 요구하는 폴더 보호를 우회하지 않기 위해서다. 검사에 실패하면 사본을 지운다.
   - 파일 앞이 `MZ`이고 PE 기계 형식이 이 빌드의 CPU(x64 `0x8664`, arm64 `0xAA64`)인지.
   - `<새 exe> --version`의 출력 `daemun X.Y.Z`를 semver로 읽어 지금보다 높은지(`--allow-downgrade`면 낮거나 같아도 됨).
   - SHA-256을 계산해 `--sha256`과 비교한다.
5. `config.toml`·`users.toml`·`shares.toml`·`agents.toml`을 `backup\<시각>\`에 복사한다. 새 버전이 형식을 바꿔 다시 써도 되돌릴 수 있게.
6. 분리된 도우미 프로세스(숨은 하위 명령 `daemun service update-apply <id>`)가 이어받는다. §17의 재시작과 같은 `spawn_detached`(`DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB`, 상속 핸들 없음)로 띄우고, 결과는 `logs\update.log`에 남는다. 도우미는 바꾸기 전의 설치된 `daemun.exe`로 실행한다. 실행 중인 exe도 이름은 바꿀 수 있으므로 자기 자신을 `daemun.old.exe`로 옮겨도 계속 돈다. 되돌리기 코드가 새 버전의 코드에 의존하지 않게 하려는 것이다.
   1. 서비스 중지
   2. 실행 중이던 `daemun.exe`를 `daemun.old.exe`로 이름 변경, `daemun.new.exe`를 `daemun.exe`로
   3. 서비스 시작
   4. 확인(probe): 30초 안에 Running, `config.toml`의 `listen_addr`(`0.0.0.0`→`127.0.0.1`, `::`→`::1`)과 포트가 `SSH-2.0-` 배너로 답하고, 제어 파이프 `status`의 버전이 새 버전. 0.5초마다 다시 시도한다.
   5. 실패하면 되돌린다: 서비스 중지, exe와 설정 백업을 되돌리고 시작. 설정 백업은 exe를 바꾼 뒤 실패했을 때만 되돌린다. 서비스 중지가 실패하면 아무것도 바꾸지 않고 이전 버전을 다시 시작해 본다.
- 경로가 그대로이므로 프로세스 기준 방화벽 규칙(§10)도 그대로 유효하다.

**엔진** (`daemun-core::update`, 에이전트 업데이트와 공용)
- 서비스 조작은 `trait ServiceControl { stop, start, probe }`로 감싼다. `start`가 30초 안에 Running이 될 때까지 기다린다.
- 단계마다 `update\state.json`에 어디까지 했는지(`prepared → stopped → swapped → started → verified | rolled-back | failed`)를 쓴다. 도우미가 중간에 죽어도 다음 실행이 어디서 멈췄는지 안다.
- 되돌리기까지 실패하면 단계는 `failed`이고, `update.log`에 수동 복구 방법(`sc stop`, 동작하던 exe를 `daemun.exe`로, 백업 폴더의 설정 복사, `sc start`)을 적는다.
- 시작하지 못한 빌드는 `daemun.failed.exe`로 남긴다. 남아 있던 `daemun.new.exe`·`daemun.failed.exe`는 다음 업데이트 때 지운다. `daemun.old.exe`는 미리 지우지 않고 교체 단계의 이름 바꾸기가 덮어쓴다. 그래서 준비 중 실패해도 `--rollback`이 남는다.
- 두 업데이트가 겹치지 않게 데이터 폴더에 `update.lock`을 만든다. 잠금에는 PID가 들어 있다. 처음엔 CLI의 PID, 도우미를 띄운 뒤엔 도우미의 PID로 넘긴다. 그 프로세스가 없으면 오래된 잠금으로 보고 가져간다.

**되돌리기와 상태**
- `daemun service update --rollback`: `daemun.old.exe`를 같은 검사(해시 없이, 낮은 버전 허용)에 통과시킨 뒤 `daemun.new.exe`로 이름을 바꿔 같은 엔진에 넣는다. 그래서 되돌리기 전 버전이 다시 `daemun.old.exe`가 된다. 이전 백업의 설정을 자동으로 되돌리지는 않는다(여느 업데이트처럼 지금 설정을 백업한다). 준비가 실패하면 `daemun.new.exe`를 `daemun.old.exe`로 되돌린다.
- `daemun service update --status`는 `state.json` 요약과 `logs\update.log` 끝부분을 보인다. `daemun status`에 `last update` 줄이, `Status` JSON에 `last_update`가 있다.
- 감사: 시작은 `update-start`(`--rollback`이면 `update-rollback-start`), 대상 `from -> to`와 `sha256`, 사용자는 `DAEMUN_SSH_USER`. 결과는 `update-done` / `update-rollback` / `update-failed`. 도우미는 감사 파일을 직접 쓰지 않고, 끝나면 제어 파이프 `Request::UpdateReport`로 서비스에 기록을 맡긴다. 연결되지 않으면 서비스가 다음 시작 때 기록되지 않은 완료 상태를 기록한다. "기록함"은 단계가 아니라 `state.json`의 `reported` 필드다.
- **에이전트 업데이트**: `daemun agent update`(§18.7). 같은 엔진으로 교체·확인·되돌리기를 하고, 확인은 "새 버전으로 다시 터널을 맺었는가"다.

**테스트**: 후보 검사(잘못된 헤더, 버전 문자열이 없는 exe, 낮은 버전, 해시 불일치)와, 가짜 `ServiceControl`로 엔진(정상 교체, 시작 실패 → 되돌림, 확인 실패 → 되돌림, 되돌림 중 시작 실패)의 단위 테스트. 서비스가 필요한 부분은 자동 테스트에 넣지 않는다.

## 23. 마운트 목록 CSV 일괄 업로드

**형식**
```csv
user,path,share,sub,perm
alice,/공용,pub,,r
alice,/장비A,dev-a,/out/alice,rw
bob,/공용,pub,,r
```
- 열: `user,path,share,sub,perm`(헤더 필수, 순서는 헤더를 따른다). `sub`는 비워도 된다.
- 인코딩: BOM이 있으면 그것을 따르고(UTF-16 포함, Excel의 "유니코드 텍스트" 저장), 없으면 엄격한 UTF-8로 읽고, 실패하면 CP949로 읽는다. 한국어 Windows의 Excel은 "CSV UTF-8"을 고르지 않으면 CP949로 저장하는데, `/공용` 같은 이름이 핵심이기 때문이다.

**적용**
- 모드:
  - `merge`(기본): 행마다 그 계정의 `(user, path)` 마운트를 추가하거나 바꾼다. 다른 마운트는 그대로다.
  - `replace`: CSV에 나온 계정마다 마운트를 CSV 내용으로 통째로 바꾼다. CSV에 없는 계정은 건드리지 않는다.
- **먼저 모든 행을 검사하고**(없는 계정·공유 폴더, 잘못된 경로·권한, 같은 계정·경로 중복, 마운트 경로 충돌) 오류를 행 번호와 함께 보여 준다. 오류가 하나라도 있으면 아무것도 바꾸지 않는다.
- 적용은 먼저 잠금 밖에서 계획하고(미리보기와 오류 보고), 계정 잠금 안에서 다시 계획해 한 번에 적용한다(모두 또는 아무것도). 그 사이 계정이나 공유 폴더가 바뀌어 다시 계획한 결과에 오류가 생기면 `conflict`로 거절한다.
- 감사 기록 `mount-import`. `target`은 `merge rows=2 users=alice bob` 형식이다.
- 미리보기: 무엇이 추가·변경·삭제되는지 계정별로 보여 준다.

**인터페이스**
- CLI: `daemun user mount import <file.csv> [--replace] [--dry-run]`, `daemun user mount export [--user ..] > mounts.csv`.
- API: `POST /api/v1/mounts/import?mode=merge|replace&dry_run=true`(본문 `text/csv`), `GET /api/v1/mounts/export`.
- 웹: 계정 화면의 "CSV로 가져오기" → 파일 선택 → 미리보기 표(오류 행 강조) → 적용. 웹은 파일을 그대로 올리고 인코딩은 서버가 판단한다. 브라우저의 `FileReader`가 CP949를 알아서 판별하지 못하기 때문이다.
- 내보내기는 UTF-8 BOM을 붙여 Excel에서 바로 열리게 하고, `= + - @`로 시작하는 칸은 앞에 `'`를 붙여 수식으로 해석되지 않게 한다.
- 해석·검사·계획·내보내기는 `daemun-core/src/mountcsv.rs` 하나에 있다. CLI의 서버 없는 경로도 같은 함수를 쓴다.

## 24. 웹 콘솔 터미널

- 웹 관리 화면에서 Daemun 서버 자신과 에이전트 서버의 셸을 연다. 프런트엔드는 xterm.js(`@xterm/xterm` + `@xterm/addon-fit`, MIT), 서버는 axum WebSocket.
- **기본은 꺼짐**: `[web].terminal`(기본 `false`)이 켜져 있어야 한다. `daemun web terminal on|off`나 웹 설정 화면(서버 관리자, 비밀번호 다시 확인)으로 바꾸고 감사 기록 `web-terminal-set`이 남는다. 끄면 열린 터미널도 몇 초 안에 닫힌다. 0.2.0으로 올리면 이 값이 없으므로 꺼진 상태가 된다. 꺼져 있으면 권한이 있어도 403(`web_terminal_off`)이다.
- **권한**: 웹 관리자는 SSH 계정이 아니다. 웹 관리자 계정마다 `terminal` 권한을 둔다(기본 꺼짐). `daemun admin add <name> --terminal`, `daemun admin set <name> --terminal true|false`, `admin list`에 표시. `admins.toml`에는 켜진 경우에만 `terminal = true`가 쓰인다. 웹 설정 화면의 관리자 목록에서도 바꾼다(§12.4). `/auth/session`이 `terminal`을 알려 SPA가 메뉴를 보일지 정한다.
- 서버 자신의 셸은 §17과 같은 모델이다: `%ComSpec% /d`, ConPTY, 작업 개체, 상속 핸들 제한, 서비스 계정(LocalSystem). 그래서 `terminal` 권한은 `shell` 권한처럼 사실상 서버 관리자 권한이다(화면·CLI 도움말에 적는다). SSH 셸 경로(`shell::run`)와 같은 `sys::Child`를 쓰는 `shell::spawn_terminal`로 연다.
- 작업 폴더는 데이터 폴더, 환경에 `DAEMUN_SSH_USER=web:<관리자>`를 더한다. 셸 안의 `daemun service restart`·`update`가 세션 안에서 돈다는 것을 알고(§17, §22), 감사에 누가 했는지 남는다.

**대상**
- 서버 쪽 추상화는 `daemun-server/src/terminal.rs`(`enum Target { Server, Agent(name) }`, `trait Terminals { targets(), open(target, size, by) }`, 실제 구현 `LocalTerminals`)다. 웹은 이 trait만 안다. `open`은 비동기(boxed future)라 에이전트 대상이 터널 채널을 여는 동안 기다릴 수 있다. 터미널 입출력은 `TermIo`(입력 `Data`·`Resize` 송신기, 출력 `Data`·`Exit` 수신기)이고, 입력 송신기를 버리면 작업 전체를 끝낸다.
- `GET /api/v1/terminal/targets`(권한 없으면 403): 첫 항목은 늘 `{"id":"server","kind":"server"}`이고, 그 뒤에 터널이 연결되어 있고 셸을 허용한(`--shell`) 에이전트가 이름순으로 `{"id":"agent:srv01","kind":"agent","name":"srv01"}`처럼 온다. 에이전트 이름이 `server`일 수도 있어서 접두어를 붙인다.
- 에이전트 대상: `LocalTerminals`는 `AdminService::agents()`로 받은 `Hub`를 쥐고, `Hub::open_shell(name, <웹 관리자 이름>, Grant { shell: true, 나머지 없음 }, cols, rows)`로 터널 안에 PTY 셸 채널을 열어 `TermIo`로 잇는다(채널 출력·stderr → `Data`, `exit-status` → `Exit`, 입력 송신기를 버리면 채널을 닫아 에이전트 쪽 셸이 끝난다).
  - 열기 전에 확인: 등록된 에이전트가 없으면 404, 터널이 끊겨 있으면 409, 에이전트가 `--shell` 없이 등록되었으면 403. 에이전트도 자기 쪽에서 `--shell`과 grant를 다시 본다(§18.4).
  - 에이전트는 셸을 웹 관리자 이름(identity)으로 감사한다. Daemun 쪽 감사는 그대로 `web-terminal`·`web-terminal-end`이고 `path`가 `agent:<name>`이다.
  - 에이전트는 이름마다 grant를 하나만 두고 그 이름의 모든 세션이 함께 쓴다. 그래서 같은 이름(대소문자 무시)의 SFTP 계정이 있는 관리자에게는 에이전트 셸을 열어 주지 않는다(403). 그 계정이 `ssh -J`로 같은 에이전트에 들어와 셸 grant를 이어받지 못하게 하기 위해서다.
  - 터널이 끊기거나 에이전트 등록이 취소되면 채널이 닫혀 터미널이 끝난다(1000, 종료 코드 없음).

**WebSocket** (`daemun-web/src/terminal.rs`)
- `GET /api/v1/terminal?target=<id>&cols=&rows=`(업그레이드). 검사 순서: 세션 쿠키(401) → `Origin`(403, 감사 `web-terminal-denied` "foreign origin") → `terminal` 권한(403, 감사 `web-terminal-denied`) → 대상(없으면 404) → 업그레이드. WebSocket 업그레이드에는 CSRF 헤더를 실을 수 없으므로 `Origin` 검사 + 세션 쿠키(SameSite=Strict)로 막는다. `Origin`은 `<http|https>://<Host 헤더>`와 대소문자 무시로 같아야 하고, 스킴은 콘솔이 TLS인지로 정한다.
- 프레임: 브라우저→서버 바이너리는 키 입력, 텍스트는 JSON 제어(`{"type":"resize","cols","rows"}`). 서버→브라우저 바이너리는 출력, 끝날 때 닫기 코드로 이유를 알린다(1000 셸 종료, 1001 서버 멈춤, 4001 유휴, 4003 권한 회수·로그아웃, 4011 시작 실패).
- 시작 실패는 업그레이드 뒤에 알린다: 오류 문장을 터미널에 쓰고 4011로 닫는다. 브라우저 WebSocket은 HTTP 오류 본문을 읽지 못하기 때문이다.
- 유휴: 브라우저 입력(키·크기 변경)이 15분 없으면 닫는다. 출력만 이어지는 경우(`ping -t`)도 유휴로 본다.
- 열린 동안 5초마다 세션이 살아 있는지, 관리자가 남아 있고 `terminal` 권한이 있는지 다시 본다. 아니면 닫는다(§17의 "회수하면 끊김"과 같은 원칙). 로그아웃(세션 삭제)도 여기서 잡힌다.
- 감사: `web-terminal`(대상, 시작)과 `web-terminal-end`(대상, 유지 시간, 이유). 사용자 필드는 웹 관리자 이름이다.

**화면** (`web/src/pages/Terminal.svelte`)
- 대상 고르기("이 서버", "에이전트 <이름>"), 연결·끊기, 닫힌 이유 표시. 터미널이 닫힐 때마다 목록을 다시 읽고, 고른 대상이 없어졌으면 "이 서버"로 돌아간다.
- xterm.js는 터미널을 열 때 동적 `import()`로 받는다: `xterm-*.js` 330 KB(gzip 83 KB), `xterm-*.css` 4 KB, fit 애드온 1 KB. 첫 화면 번들은 134 KB다.
- **CSP**: xterm.js 6은 테마·글자 크기를 `<style>` 요소에 쓰는데 `'unsafe-inline'` 없는 CSP가 이를 막는다. CSP는 그대로 두고, 그 요소들의 내용을 생성형 스타일시트(`document.adoptedStyleSheets`)로 옮겨 적용한다(`web/src/lib/cspStyles.ts`, MutationObserver로 갱신). 화면은 정상이지만 브라우저 콘솔에 CSP 거부 메시지가 남는다. DOM 렌더러가 칸마다 `style` 속성으로 넣는 24비트 색도 막히므로, 트루컬러 출력은 기본 색으로 보인다(`cmd.exe`의 16색은 클래스라 영향 없음).
- **크기**: 웹 터미널로 `daemun.exe`(`x86_64-pc-windows-gnu` 릴리스)가 약 614 KiB 커졌다. `web/dist`가 1,048 → 1,384 KiB(xterm 청크), 나머지는 axum `ws` 기능(tokio-tungstenite, sha1)이다.

**테스트**: `daemun-web/src/tests.rs`가 실제 TCP로 서버를 띄우고 가짜 에코 터미널과 WebSocket 클라이언트로 다른 Origin·Origin 없음 403, 쿠키 없음 401, 권한 없음 403, 입출력과 크기 변경, 종료 코드, 유휴 4001, 권한 회수·로그아웃 4003, `agent:srv01` 대상이 목록과 `open`까지 가는지 본다. `daemun-agent/tests/terminal.rs`가 프로세스 안 에이전트로 목록(`--shell` 없는 에이전트는 빠짐), 셸 열기, `--shell` 없음 403, 없는 에이전트 404, 터널이 끊긴 뒤 목록에서 빠지고 409, 입력을 닫은 뒤에도 에이전트가 다음 터미널을 여는지 확인한다.

## 25. Linux, macOS, Docker

같은 크레이트가 Linux와 macOS에서도 빌드된다. 플랫폼마다 다른 코드는 `#[cfg(windows)]`/`#[cfg(unix)]` 모듈 쌍으로 두고, 바깥으로 내보내는 함수 이름과 시그니처는 같게 맞춘다.

| 주제 | Windows | Unix (Linux, macOS) | 파일 |
|---|---|---|---|
| 데이터 폴더 기본값 | `%ProgramData%\Daemun` | Linux `/var/lib/daemun`, macOS `/Library/Application Support/Daemun` (에이전트는 `daemun-agent`/`DaemunAgent`) | `daemun-core/src/config.rs`, `daemun-agent/src/config.rs` |
| 데이터 폴더 잠금(§7.1) | ACL | `0700`. 이 계정도 root도 아닌 사용자가 소유하면 시작 거부 | `daemun-core/src/acl.rs` |
| 제어 채널(§11) | 이름 있는 파이프 | `<데이터 폴더>/control.sock`(`0600`). 서버는 `peer_cred`로 root와 자기 uid만 받고, CLI는 소켓 파일 소유자가 root나 자기 uid일 때만 보낸다. 응답하지 않는 낡은 소켓은 지우고 새로 만든다 | `daemun-server/src/control.rs`, `daemun-core/src/ipc.rs` |
| 비밀 정보(§16.9) | DPAPI | `<데이터 폴더>/secret.key`(32바이트, `0600`) AES-256-GCM, 연관 데이터는 v2 엔트로피. 파일 형식(`dpapi:v2:`)은 같다. 키 위치는 `acl::secure_data_dir`가 정한다 | `daemun-core/src/secret.rs` |
| 핸들 기반 파일 작업(§16.8) | `FILE_FLAG_OPEN_REPARSE_POINT`, `GetFinalPathNameByHandleW` | 링크 자체 열기: Linux `O_PATH\|O_NOFOLLOW`, macOS `O_EVTONLY\|O_SYMLINK`. 최종 경로: `/proc/self/fd/N`, `F_GETPATH`. 삭제: 부모 폴더 fd에서 장치·inode가 검사한 것과 같은지 본 뒤 `unlinkat`. 이름 변경: `renameat2(RENAME_NOREPLACE)`, `renamex_np(RENAME_EXCL)` | `daemun-server/src/fs/win.rs` |
| 경로 비교 키 | 소문자, `\` | 대소문자 그대로, `/`. 대소문자만 다른 형제 폴더로 나가지 못한다 | 같은 파일 |
| 셸(§17), 웹 터미널(§24) | `cmd.exe`, ConPTY, 잡 오브젝트 | `$SHELL`(없으면 `/bin/sh`). pty는 `openpty` + `setsid` + `TIOCSCTTY`, pty 없으면 자기 프로세스 그룹. 끝낼 때 `killpg(SIGKILL)` | `daemun-server/src/shell.rs` |
| 종료 신호 | Ctrl+C, 서비스 제어 | Ctrl+C와 SIGTERM (`daemun_server::shutdown_signal`) | `daemun-server/src/lib.rs` |
| 서비스 | `daemun service` | systemd·launchd 파일(`packaging/linux`, `packaging/macos`). `daemun service`는 안내만 한다 | |
| 방화벽(§10), 셀프 업데이트(§22) | 지원 | 없음 | |
| 웹 콘솔 안내 문구 | Windows 기준 | `GET /api/v1/status`의 `platform`(`windows`·`linux`·`macos`·`unix`), `container`(`/.dockerenv`·`/run/.containerenv`), `data_dir`로 예시 경로, 셸 계정, 22번 포트, 재시작 방법, 방화벽 안내를 바꾼다. 필드가 없는 옛 서버는 Windows로 본다 | `daemun-core/src/api.rs`, `web/src/lib/platform.ts` |

**Docker**: `Dockerfile`은 Node로 `web/dist`를 빌드하고, Rust로 `daemun`·`daemun-agent`를 빌드해 `debian:bookworm-slim`에 넣는다. uid 10001 `daemun` 계정, PID 1은 `tini`, 볼륨 `/var/lib/daemun`·`/srv/sftp`, 포트 2222·8022. `packaging/docker/entrypoint.sh`는 `config.toml`이 없을 때만 SFTP `0.0.0.0:2222`, 웹 콘솔 `0.0.0.0:8022`(루프백이 아니라 TLS 필수이므로 자체 서명 인증서를 만듦), 방화벽 관리 끔으로 설정을 쓴다. CI의 `docker` 작업이 이미지를 빌드하고 `daemun status`로 확인한다.

**테스트**: CI가 Windows, Ubuntu, macOS에서 같은 검사를 돌린다. 정션·`.lnk` 테스트는 Windows 전용이고, Unix에서는 `tests/mounts.rs`의 `symlinks_lead_to_the_users_folders_only`가 링크 탈출을, `tests/shell.rs`와 `terminal.rs`가 `sh` 문법으로 셸을 시험한다.

## 26. 다국어

관리 콘솔은 한국어(기본)와 영어로 바꿔 쓸 수 있고, 언어팩을 더해 언어를 늘린다. CLI와 서버 로그, API의 `message`는 영어로 둔다.

### 26.1 원문 키와 언어팩

- 콘솔은 한국어로 쓰고, 그 한국어 문구를 키로 다른 언어 문구를 찾는다(gettext 방식). 한국어는 팩이 없다.
  - `t("계정")`, `t("{name} 계정을 지웠습니다", { name })`. 개수는 `n` 인자와 복수형 묶음(`{"one": "...", "other": "..."}`, `Intl.PluralRules` 범주)으로 고른다.
  - 같은 한국어가 자리마다 다른 영어가 돼야 하면 `tx("문맥", "계정")`을 쓴다. 팩 키는 `"문맥|계정"`이고, 없으면 `t("계정")`의 문구를 쓴다(gettext의 msgctxt). 메뉴의 "계정"은 Accounts, 표 머리와 필터의 `field|계정`은 Account, 감사 기록 동작 이름은 `event|…`(Signed in, Folder created처럼 일어난 일)로 나눈다.
  - 문장 가운데 `<code>`나 링크가 들어가면 `parts("… {cmd} …")`로 나눠 그 자리에 요소를 넣는다. `{@html}`은 쓰지 않는다.
  - 런타임은 `web/src/i18n/index.svelte.ts`. 모든 `t()`가 현재 언어 상태를 읽으므로 언어를 바꾸면 새로 불러오지 않고 그 자리에서 다시 그린다.
- 언어팩은 JSON 파일 하나에 언어 하나다.

  ```json
  { "lang": "ja", "name": "日本語",
    "messages": { "계정": "アカウント", "파일 {n}개": { "other": "{n} 件" } } }
  ```

- 내장 팩은 `crates/daemun-web/i18n/`의 `ko.json`(목록용, 문구 없음)과 화면 묶음별 `en.common.json`·`en.accounts.json`·`en.server.json`이다. 같은 언어의 파일은 이름 순서로 합친다.
- **추가 팩**: `<데이터 폴더>/i18n/*.json`을 시작할 때 이름 순서로 읽는다. 새 `lang`이면 언어가 늘고, 있는 언어면 그 문구를 덮어쓴다. 다시 빌드하지 않아도 되고, 고친 팩은 서버를 다시 시작하면 보인다. 형식이 틀린 팩(언어 태그, 복수형 이름, 값 종류, 모르는 필드)은 경고 로그를 남기고 건너뛴다. 번역 파일 하나 때문에 서비스가 서지 않게 하지 않는다.
- 팩에 없는 문구는 영어로, 영어에도 없으면 한국어 원문으로 보인다.

### 26.2 서버와 언어 고르기

| 경로 | 내용 |
|---|---|
| `GET /i18n/langs.json` | 언어 목록 `[{ lang, name }]` |
| `GET /i18n/<lang>.json` | 그 언어의 문구(합친 것) |

- 로그인 화면에서도 쓰므로 세션 없이 열려 있고 `Cache-Control: no-cache`다. 다른 응답과 같은 보안 헤더와 루프백 `Host` 검사(§12.4)를 거친다. 코드는 `daemun-web/src/i18n.rs`.
- 언어 선택 상자는 로그인 화면과 왼쪽 메뉴 아래에 있다. 고른 언어는 `localStorage`(`daemun.lang`)에 두고, 없으면 한국어다. 고른 언어의 팩을 받은 뒤 첫 화면을 그려서 한국어가 잠깐 비치지 않는다.
- 개발 중에는 Vite가 `/i18n`도 `127.0.0.1:8022`로 프록시한다.

### 26.3 서버 오류의 사유 코드

API 오류는 `{code, message, reason?, params?}`다. `code`는 종류(`not_found`, `conflict`, `invalid`, `forbidden`, `not_implemented`, `internal`)이고 HTTP 상태를 정한다. `message`는 영어 문장으로 CLI와 로그에 그대로 쓴다. `reason`은 오류마다 정한 안정된 코드이고 `params`는 그 값들이다.

```json
{ "code": "not_found", "message": "no such user 'bob'", "reason": "user_not_found", "params": { "name": "bob" } }
```

- 사유 코드는 `daemun-core/src/reason.rs`의 `Reason`이다. 영어 문장(`Display`)과 종류(`Reason::kind`)를 함께 정한다. 코어 함수는 `anyhow::Result`를 돌려주면서 `Err(Reason::X.into())`로 사유를 싣고, `AdminError::from(anyhow::Error)`와 `AdminError::invalid`가 `downcast_ref`로 다시 찾는다.
- 콘솔은 `web/src/lib/errors.ts`의 `Record<Reason, 한국어 원문>`으로 문구를 고르고 `params`로 자리를 채운다. 모르는 사유(더 새 서버)나 사유 없는 오류는 종류별 안내 뒤에 서버의 영어 문장을 괄호로 붙인다.
- 코드와 값 이름은 API다. 새로 더하는 것은 자유지만 이름을 바꾸거나 다른 뜻으로 다시 쓰지 않는다. 사유가 없는 옛 클라이언트도 `code`와 `message`만 읽으면 된다(제어 채널의 CLI 포함). 모르는 `reason`은 버리고 나머지를 읽는다.
- `needs_terminal_right`는 0.2.0에서 없앴고 다시 쓰지 않는다. 필요한 권한이 달라져서 새 코드 `needs_server_right`를 더했다. 그 `what`은 `Privilege` 값(`home_folder`, `shell`, `agents`, `wide_account`, `share_folder`, `audit_prune`, `retention`, `web_access`, `web_terminal`, `administrators`, `firewall`, `agent_update`)이고 콘솔이 따로 번역한다.
- 아직 사유가 없는 오류: 내부 오류, 원격 공유 설정·에이전트 토큰·업데이트 검증처럼 CLI에서 주로 보는 오류, CSV 가져오기의 줄별 오류, 포트 전환 단계 메시지. 이들은 영어 문장이 그대로 보인다.

### 26.4 빠뜨림 검사

- `npm run check`가 `web/scripts/check-i18n.mjs`를 돌린다. `web/src`의 한국어는 모두 큰따옴표 리터럴(키)이어야 하고, 마크업 글자·속성값(`placeholder="…"`)·템플릿 문자열·작은따옴표 안의 한국어는 실패다. 키마다 영어 팩에 같은 `{자리}`를 가진 문구가 있어야 하고, 영어 팩에 쓰이지 않는 문구가 없어야 한다. 줄에 `i18n-ignore`가 있으면 건너뛴다(언어 자신의 이름).
- `daemun-web`의 `the_console_knows_every_reason`이 `Reason`의 모든 코드가 `web/src/api.ts`의 `Reason` 타입에 있는지 본다. `errors.ts`의 `Record<Reason, …>`가 문구 빠짐을 타입 검사로 막는다.
- `i18n.rs` 테스트가 추가 팩 합치기·덮어쓰기·잘못된 팩 거부를, `tests.rs`가 세션 없이 팩을 받는지와 오류 응답의 `reason`·`params`를 본다.

### 26.5 문서

사용자 문서는 한국어가 원본이고, 같은 이름에 `.en.md`를 붙인 영어판을 함께 둔다(`README`, `CONTRIBUTING`, `docs/DESIGN`, `docs/LOADTEST`, `docs/PERFORMANCE`, `packaging/docker/README`, `design/README`). 각 문서 맨 위에 언어 전환 줄이 있다. 한국어판을 고치면 영어판도 같은 커밋에서 고친다. 절 번호(§N)는 두 판이 같다.

## 27. 단독 클라이언트

`daemun-ssh`와 `daemun-sftp`는 설치 없이 파일 하나로 도는 SSH, SFTP 클라이언트다. OpenSSH 클라이언트가 없는 Windows PC가 아직 많아서 릴리스 zip에 `.exe`로 함께 넣는다. Daemun뿐 아니라 일반 SSH 서버에도 붙는다. 서버 쪽은 `daemun.exe`가 이미 파일 하나라 따로 만들지 않는다.

코드는 `crates/daemun-client`다. 두 실행 파일은 라이브러리의 `connect(&Options) -> Session` 하나로 접속·호스트 키 확인·로그인을 하고, 그 위에서 프로그램(`Session::run`)이나 SFTP(`Session::sftp`)를 연다. `daemun-server`와 `daemun-web`에는 의존하지 않는다. zip에만 들어가고 MSI, deb·rpm, Docker 이미지에는 넣지 않는다. Linux와 macOS에서는 소스에서 빌드해 쓸 수 있다.

### 27.1 명령

```
daemun-ssh  [옵션] [user@]host [명령...]
daemun-sftp [옵션] [user@]host[:폴더]
```

| 옵션 | 뜻 |
|---|---|
| `-p`, `--port` (`-P`도 됨) | 포트. 기본 22이므로 Daemun에는 보통 `-p 2222` |
| `-i`, `--identity <파일>` | 로그인할 개인 키. 여러 번 쓸 수 있다. 없으면 `~/.ssh/id_ed25519`, `id_rsa` 가운데 있는 것 |
| `--password-stdin` | 비밀번호를 표준 입력의 첫 줄에서 읽는다. 그다음 줄부터는 원격 명령이나 배치의 입력이다 |
| `--host-key ask\|accept-new\|strict` | 모르는 서버를 만났을 때(§27.2). 기본 `ask` |
| `daemun-ssh -t`, `-T` | 원격 프로그램에 터미널을 항상 준다 / 주지 않는다. 기본은 명령 없이 터미널에서 실행했을 때만 준다 |
| `daemun-sftp -b <파일>` | 명령을 파일에서 한 줄씩 읽는다. `-`는 표준 입력 |

- **`daemun-ssh`**: 명령이 있으면 실행하고, 없으면 셸을 연다. 표준 입출력을 그대로 잇고 원격 종료 코드로 끝난다. 셸에서는 터미널을 raw 모드로 바꾸고(끝나면 되돌림) 창 크기 변경을 전한다. Windows에서는 콘솔 모드와 UTF-8 출력 코드 페이지를 같은 방식으로 바꿨다가 되돌린다.
- **`daemun-sftp`**: `ls`, `cd`, `pwd`, `get [-r]`, `put [-r]`, `mkdir`, `rmdir`, `rm`, `rename`, `lls`, `lcd`, `lpwd`, `help`, `exit`. 빈칸이 있는 이름은 따옴표로 감싼다. `\`는 Windows 경로에 쓰므로 보통 글자다. `*` 같은 와일드카드는 없다.
- `-b`를 주거나 표준 입력이 터미널이 아니면 배치다. 처음 실패한 줄에서 멈추고 줄 번호와 이유를 알린 뒤 1로 끝난다. `#`으로 시작하는 줄은 건너뛴다. 파일은 UTF-8이어야 한다.
- 종료 코드 255는 접속, 호스트 키, 로그인 실패처럼 이 프로그램이 할 일을 시작하지 못했거나 연결이 끊겼다는 뜻이다.
- `get`과 `put`은 있는 파일을 덮어쓰고, 끊긴 전송은 받은 데까지 남는다. 시각과 권한은 옮기지 않는다.

### 27.2 호스트 키와 로그인

- 서버 키는 `~/.ssh/known_hosts`에 OpenSSH와 같은 형식으로 적는다. 해시된 줄도 읽는다. 와일드카드 호스트와 `@revoked`, `@cert-authority` 줄은 해석하지 않는다.
- 모르는 서버: `ask`는 SHA-256 지문을 보여 주고 `yes`를 받아야 적는다. 표준 입력이 터미널이 아니면 거부한다. `accept-new`는 묻지 않고 적고, `strict`는 거부한다.
- **적힌 키와 다르면 어떤 정책에서도 거부한다.** 종류가 다른 키도 다른 키로 본다. 검증을 끄는 옵션은 없다. 서버 키를 정말로 바꿨다면 `known_hosts`에서 그 줄을 직접 지운다.
- 로그인 순서는 공개키, 비밀번호, 서버가 묻는 질문(keyboard-interactive)이다. 암호가 걸린 OpenSSH 형식 키는 서버가 그 키를 받겠다고 한 다음에만 암호를 묻는다.
- 비밀번호는 명령 인자로 받지 않는다. 프롬프트나 `--password-stdin`으로만 받는다.
- 서버가 보낸 이름과 문구는 제어 문자를 `?`로 바꿔 보여 준다. 원격 셸과 명령의 출력은 그대로 내보낸다.
- **`get -r`은 서버가 준 이름을 믿지 않는다.** `/`, `\`, `..`, 제어 문자가 있는 이름은 거부하고, Windows에서는 드라이브 문자, `:` 스트림, `CON` 같은 장치 이름도 거부한다. 폴더를 가리키는 링크와 일반 파일이 아닌 것도 건너뛴다. 나머지는 계속 받되, 하나라도 빠졌으면 이유를 알리고 실패로 끝난다.

### 27.3 알고리즘

옛 Linux와 장비에도 붙도록 Daemun 서버보다 넓게 제안하지만 SHA-1과 CBC는 넣지 않는다. 그것만 받는 서버에는 접속하지 못한다.

| | 제안 |
|---|---|
| 키 교환 | `curve25519-sha256`, `ecdh-sha2-nistp256/384/521`, `diffie-hellman-group-exchange-sha256`(2048비트 이상), `group16`·`group18-sha512`, `group14-sha256` |
| 호스트 키, 로그인 키 | Ed25519, ECDSA(nistp256/384/521), RSA(SHA-2 서명만) |
| 암호, MAC | `chacha20-poly1305`, `aes256`·`aes128-gcm`, `aes256/192/128-ctr`, HMAC-SHA2 |

이 때문에 russh의 feature `kex-dh`, `key-ecdsa`, `key-encryption`, `hash-sha1`(해시된 `known_hosts` 줄을 읽는 데만 씀)을 켠다. Cargo는 함께 빌드하는 크레이트의 feature를 합치므로 `cargo build --workspace`로 만든 서버에도 켜진다. 서버가 제안하는 목록은 §5처럼 고정돼 있어 달라지지 않는다.

### 27.4 넣지 않은 것

포트 포워딩, SSH agent와 agent forwarding, `~/.ssh/config`, 접속 공유, 와일드카드, 이어받기. 필요하면 OpenSSH나 WinSCP를 쓴다. 이 프로그램은 그것이 없는 PC에서 접속하고 파일을 옮기는 데까지만 맡는다.
