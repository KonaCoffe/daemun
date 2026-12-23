# AGENTS.md

이 저장소에서 일하는 코딩 에이전트(Codex, Cursor, GitHub Copilot, Claude Code 등)를 위한 지침. 이 파일이 원본이고 `CLAUDE.md`는 이 파일을 불러오기만 한다.

Daemun(대문): Rust로 만든 설치형 SSH/SFTP 서버. 자체 계정(Argon2id), 계정별 홈 감옥, 공유 폴더(로컬·FTP·FTPS·SFTP·에이전트),
웹 콘솔(Svelte SPA를 바이너리에 내장), NAT 뒤 서버용 `daemun-agent`. Windows Server가 1차 대상이고 Linux·macOS·Docker도 지원한다.
동작의 원본은 `docs/DESIGN.md`(한국어, 절 번호 §N). 코드 주석과 모듈 첫 줄 `//!`이 해당 절을 가리킨다.

## 명령

```bash
cd web && npm ci && npm run build && cd ..   # release 빌드 전에 필수 (web/dist를 내장). debug는 placeholder로 대체
cargo build --release                        # target/release/daemun, daemun-agent
cargo run -p daemun -- --data-dir /tmp/daemun-dev run --port 2299

# CI와 같은 검사 (.github/workflows/ci.yml: develop PR은 Ubuntu만, release PR은 Windows·Ubuntu·macOS + docker, 태그는 패키징만. DESIGN §14)
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast
cargo deny check
(cd web && npm run check && npm run licenses > /dev/null)

cargo test -p daemun-server --test sftp       # 통합 테스트 하나만
docker build -t daemun .                       # 또는 docker compose up -d --build
scripts/loadtest-ladder.sh                     # 설비 로그 부하 시험 (docs/LOADTEST.md, release 빌드와 equipment_bench 예제 필요). Windows는 scripts/loadtest.ps1 (§9)
cargo deb -p daemun --no-build                 # .deb (release 빌드 뒤, cargo-deb). rpm은 cargo generate-rpm -p crates/daemun
packaging/scripts/installer.sh                 # Windows: package.sh 다음에 .msi(cargo-wix, WiX v3)와 setup.exe (DESIGN.md §14.3)
DAEMUN_BLESS=1 cargo test -p daemun packaging  # packaging/linux/*.service를 고친 뒤 패키지용 unit 다시 만들기
```

다른 플랫폼 컴파일 확인 (C 크로스 컴파일러 없이 ring을 통과시키는 방법, macOS에서 확인함):

```bash
S=$(mktemp -d); printf '#pragma once\n#define assert(x) ((void)0)\n' > $S/assert.h
printf '#pragma once\n#include <stddef.h>\nvoid*memcpy(void*,const void*,size_t);void*memset(void*,int,size_t);int memcmp(const void*,const void*,size_t);void*memmove(void*,const void*,size_t);\n' > $S/string.h
CC_aarch64_unknown_linux_gnu=clang CFLAGS_aarch64_unknown_linux_gnu="--target=aarch64-linux-gnu -I$S" \
  cargo clippy --workspace --all-targets --target aarch64-unknown-linux-gnu -- -D warnings
CC_x86_64_pc_windows_gnu=clang CFLAGS_x86_64_pc_windows_gnu="--target=x86_64-w64-mingw32 -I$S" \
  cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
```

## 크레이트와 의존 방향

`daemun-core` ← `daemun-server` ← `daemun-web` ← `daemun`(CLI 실행 파일), `daemun-agent`(server에 의존). `daemun-setup`(Windows 설치 프로그램)과 `daemun-client`(단독 SSH·SFTP 클라이언트)는 core에만 의존한다(`daemun-client`의 테스트만 server를 쓴다). core는 네트워크 코드도 다른 크레이트 의존도 없다.

| 위치 | 내용 |
|---|---|
| `crates/daemun-core/src` | 설정(`config.rs`: `Config`, `DataDir`), 계정(`users.rs`), SSH 공개 키(`sshkey.rs`), 관리자(`admins.rs`), 첫 관리자 설정 코드(`setup.rs`), 서비스 토큰 특권 줄이기(`privileges.rs`, Windows), 공유(`shares.rs`, `remote.rs`), 권한 `r/w/d/m`(`perm.rs`), SFTP 경로 문법(`vfs.rs`: `split`/`normalize`), 비밀(`secret.rs`), 데이터 폴더 잠금(`acl.rs`), 방화벽(`firewall.rs`), CLI↔서버 프로토콜(`ipc.rs`: `Request`/`Response`, `control_address`), 관리 API 타입(`api.rs`), 오류 사유 코드(`reason.rs`), 셀프 업데이트 기록(`update/`) |
| `crates/daemun-server/src` | `ssh.rs`(russh 핸들러, 인증, 채널), `sftp.rs`(SFTP 서브시스템), `fs/`(파일 계층: `mod.rs`의 `UserFs`, `mounts.rs`의 `MountTable`, `quota.rs`, `win.rs` 핸들 기반 작업 — 이름과 달리 Unix 구현도 여기), `remote/`(FTP·FTPS·SFTP 중계, 상태), `shell.rs`(셸/exec, 웹 터미널 프로세스), `terminal.rs`(웹 터미널 대상), `control.rs`(CLI 제어 채널 서버/클라이언트), `admin/`(모든 관리 작업의 단일 진입점 `AdminService`), `listener.rs`(포트 무중단 교체), `limits.rs`, `sessions.rs`, `audit.rs`, `livelog.rs`(실시간 로그), `retention.rs`(서버 로그 파일 쓰기·나누기, 감사 기록·서버 로그 보관·정리, `[retention]`), `agents.rs`(에이전트 터널), `lib.rs`(`State`, 호스트 키, `shutdown_signal`) |
| `crates/daemun-web/src` | axum `/api/v1`(`api.rs`), 언어팩 `/i18n`(`i18n.rs`, 내장 팩은 `crates/daemun-web/i18n/`), 로그인·CSRF(`auth.rs`), WebSocket 터미널, TLS, SPA 내장(`assets.rs`, `build.rs`), 라우터 테스트(`tests.rs`) |
| `crates/daemun/src` | CLI 하위 명령마다 파일 하나(`user.rs`, `share.rs`, `port.rs`, `session.rs`, `log.rs`, `admin.rs`, `agent.rs`, `web.rs`), `run.rs`(서버 기동·종료), `ctl.rs`(제어 채널 클라이언트), `service.rs`(Windows 서비스), `update/`, `logging.rs` |
| `crates/daemun-agent/src` | 에이전트: 등록(`enroll.rs`), 터널(`lib.rs`), 서비스, 업데이트 |
| `crates/daemun-client/src` | 단독 클라이언트 `daemun-ssh`·`daemun-sftp`(DESIGN §27, 릴리스 zip에만 들어감): 접속과 알고리즘 목록(`session.rs`), known_hosts(`hostkey.rs`), 로그인(`auth.rs`), 터미널(`term.rs`), SFTP 명령과 전송(`sftp/`). 여기서 켜는 russh feature는 워크스페이스 빌드의 서버에도 켜지므로, 서버가 제안하는 목록은 `daemun_server::ALGORITHMS`로 고정하고 `tests/server_offers.rs`가 지킨다 |
| `crates/daemun-setup/src` | Windows setup.exe: egui를 CPU로 그리는 한국어/영어 화면(`app.rs`, `window.rs`, `raster.rs`, `text.rs`), 빌드 때 `DAEMUN_MSI`의 MSI를 담아 조용히 설치하고 `daemun admin setup-code`로 받은 첫 로그인용 코드를 보여 줌(`install.rs`, 관리자는 만들지 않는다). Windows가 아니면 안내만 하는 main. 설정 값 검사는 core `config::{check_port, check_web_listen, Config::apply_install}` |
| `crates/daemun/wix/main.wxs` | MSI(cargo-wix). 서비스 설정은 `service.rs`의 `SERVICE_*` 상수와 같아야 하고 `src/packaging_tests.rs`가 확인한다. config.toml은 숨은 명령 `daemun install-config`(`installer.rs`)가 쓴다 |
| `web/` | Svelte 5 + Vite SPA. `src/pages/*.svelte` 화면, `src/api.ts` API 클라이언트, `src/i18n/` 번역 런타임, `src/lib/errors.ts` 오류 사유 문구. 디자인 규칙은 `design/README.md` |
| `packaging/` | 릴리스 zip·설치 프로그램 스크립트(Git Bash, `scripts/package.sh`, `scripts/installer.sh`), `linux/*.service`(systemd, 손 설치용)와 `linux/package/*.service`(deb·rpm용, 앞의 것에서 생성), `debian/`·`rpm/` 패키지 스크립트(메타데이터는 `crates/daemun/Cargo.toml`), `macos/*.plist`(launchd), `docker/entrypoint.sh` |
| `Dockerfile`, `compose.yaml` | Node→Rust→`debian:bookworm-slim` 멀티 스테이지, uid 10001, `tini`, 볼륨 `/var/lib/daemun`·`/srv/sftp`, 포트 2222·8022 |

관리 작업은 CLI(제어 채널)와 웹 API가 모두 `AdminService`(`daemun-server/src/admin/`)를 거친다. 서버가 돌고 있으면 CLI는 서버에 요청하고(`ctl::call`), 멈춰 있으면 파일을 직접 고친다.

## 플랫폼 분기

플랫폼별 코드는 `#[cfg(windows)] mod imp` / `#[cfg(unix)] mod imp`(또는 `mod sys`, `mod unix`) 쌍으로 두고 같은 이름·시그니처를 내보낸다. 한쪽을 고치면 짝도 고친다. 표는 DESIGN.md §25.

- 데이터 폴더: Windows `%ProgramData%\Daemun`, Linux `/var/lib/daemun`, macOS `/Library/Application Support/Daemun`. `--data-dir` 또는 `DAEMUN_DATA_DIR`.
- 제어 채널: Windows 파이프 `\\.\pipe\daemun-ctl`, Unix `<데이터 폴더>/control.sock`.
- 비밀: Windows DPAPI, Unix `<데이터 폴더>/secret.key` AES-256-GCM (둘 다 `dpapi:v2:` 표기).
- 셸: Windows `cmd.exe`+ConPTY+잡 오브젝트, Unix `$SHELL`+pty+세션/프로세스 그룹.
- Windows 전용: 서비스 설치(`daemun service`), 방화벽 규칙, 셀프 업데이트, `.lnk` 바로가기, 정션.
- `libc`는 `cfg(unix)` 의존성(core, server). Windows는 `windows`/`windows-sys`.

## 지켜야 할 것 (보안 경계)

- 클라이언트 경로는 `vfs::normalize` → `UserFs::locate`(마운트 테이블) 순서로만 디스크에 닿는다. 디스크 작업 뒤에는 연 핸들의 최종 경로로 `UserFs::place`/`MountTable::map_real`을 다시 해서 링크가 감옥 밖을 가리키면 거부한다(TOCTOU 방지, `fs/win.rs`). 이걸 건너뛰는 파일 작업을 추가하지 말고, 새 탈출 경로를 막으면 테스트를 더한다(`tests/sftp.rs`, `tests/mounts.rs`).
- 경로 비교 키(`fs/win.rs::compare_key`): Windows는 소문자, Unix는 대소문자 그대로. Unix에서 대소문자 무시로 바꾸지 말 것(형제 폴더 탈출).
- 비밀번호는 명령 인자로 받지 않는다(프롬프트 또는 `--password-stdin`). 평문 비밀은 `Secret::Plain`으로만 메모리에 있고 저장 전에 `seal`, `Debug`는 가린다.
- 셸·exec는 `shell` 권한 계정만, 웹 터미널은 `[web].terminal`을 켰을 때(기본 꺼짐) `terminal` 권한 관리자만. 권한을 빼면 열린 세션도 끊는다. 포트 포워딩은 등록된 에이전트 경로 외에는 거부.
- 데이터 폴더는 무엇이든 쓰기 전에 `acl::secure_data_dir`로 잠근다(Unix에서는 비밀 키 위치도 여기서 정해진다).
- 제어 채널은 양 끝을 확인한다: 서버는 접속자, CLI는 서버(파이프 프로세스·소켓 소유자)가 신뢰할 수 있는지.
- 웹 콘솔은 루프백이 아니면 TLS 필수. 예외는 관리자가 `[web].allow_http`를 켠 경우(`config.toml` 또는 웹 설정 화면, `server` 권한과 확인 필요)뿐이고, 기본값을 바꾸거나 자동으로 켜지 않는다.

## 테스트

- 통합 테스트는 프로세스 안에서 실제 서버를 띄우고 russh/russh-sftp 클라이언트로 접속한다: `crates/daemun-server/tests/{sftp,keys,mounts,control,shell,remote,port,agent_tunnel}.rs`, `crates/daemun-agent/tests/`, `crates/daemun-client/tests/`(빌드한 exe도 실행한다).
- `remote.rs`는 libunftp(FTP)와 또 다른 Daemun(SFTP)을 원격으로 쓴다. 약 20초 걸린다.
- Windows 전용 테스트: 정션·`.lnk`(`mounts.rs`의 `links_lead_to_the_users_folders_only`), DPAPI 0.1.0 호환. Unix 짝: `symlinks_lead_to_the_users_folders_only`.
- `shell.rs` 테스트는 `cfg!(windows)`로 `cmd` 문법과 `sh` 문법을 나눈다.

## 문서와 스타일

- 사용자 문서(README, CONTRIBUTING, DESIGN, LOADTEST, PERFORMANCE, `packaging/docker/README.md`, `design/README.md`)는 한국어가 원본이고, 같은 이름에 `.en.md`를 붙인 영어판을 함께 둔다. 한국어판을 고치면 영어판도 같은 커밋에서 고친다(절 번호 §N은 같게). 코드·주석·커밋 메시지는 영어.
- 동작을 바꾸면 `docs/DESIGN.md`와 `docs/DESIGN.en.md`의 해당 절도 고친다.

## 다국어 (DESIGN §26)

- CLI 출력, 서버 로그, API 오류의 `message`는 영어. 웹 콘솔만 다국어다(한국어 기본, 영어 내장, `<데이터 폴더>/i18n/*.json` 추가 팩).
- 웹 콘솔 문구는 한국어 원문을 키로 `t("…")`/`parts("…")`에 넣는다(`web/src/i18n/index.svelte.ts`). 마크업 글자·속성값·템플릿 문자열에 한국어를 직접 쓰지 않는다. 같은 한국어가 자리마다 다른 영어가 돼야 하면 `tx("문맥", "…")`(팩 키 `"문맥|…"`). 새 문구는 `crates/daemun-web/i18n/en.<묶음>.json`에 영어를 더한다. `npm run check`(`scripts/check-i18n.mjs`)가 빠짐과 안 쓰는 문구를 잡는다.
- 관리 작업 오류는 문자열 대신 `daemun_core::reason::Reason`으로 만든다(`Err(Reason::X { .. }.into())`). 새 사유를 더하면 `web/src/api.ts`의 `Reason`과 `web/src/lib/errors.ts`의 문구도 더한다(`the_console_knows_every_reason` 테스트, TS 타입 검사). 코드 이름은 API라 바꾸거나 다시 쓰지 않는다.
- 브랜치: `develop`(기본, 개발) → `release`(릴리스 준비) → `main`(배포). 기능은 `develop`에서 `feature/<이름>`을 만들어 `develop`으로 PR한다. 릴리스는 `develop` → `release` PR, `release`에서 버전·노트를 마친 뒤 `release` → `main` PR 병합, `main` 커밋에 `vX.Y.Z` 태그(DESIGN §14). `main`·`release`는 PR로만 바뀐다.
- 커밋 메시지는 접두어 없이 바뀐 동작을 문장으로 쓴다(예: "The control pipe must be ours on both ends").
- `unsafe` 블록에는 `// SAFETY:` 주석을 단다.
- 의존성을 추가하면 `deny.toml` 라이선스 허용 목록을 통과해야 하고, 서드파티 Action은 커밋으로 고정한다.
