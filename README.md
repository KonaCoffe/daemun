<p align="center">
  <img src="docs/brand/banner.png" alt="Daemun — 자체 계정과 홈 폴더 감옥을 갖춘 Windows Server용 SSH/SFTP 서버" width="100%">
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="Rust 2024" src="https://img.shields.io/badge/rust-2024-orange.svg?logo=rust">
  <img alt="Platform: Windows | Linux | macOS" src="https://img.shields.io/badge/platform-windows%20%7C%20linux%20%7C%20macos-lightgrey.svg">
</p>

<p align="center">
  <a href="#빠르게-시작하기">빠르게 시작하기</a> ·
  <a href="#기능">기능</a> ·
  <a href="docs/DESIGN.md">설계 문서</a> ·
  <a href="CONTRIBUTING.md">기여하기</a>
</p>

<p align="center">
  <b>한국어</b> | <a href="README.en.md">English</a>
</p>

**Daemun**(대문)은 Rust로 만든 가벼운 설치형 SSH/SFTP 서버예요. Windows Server를 위해 만들었고, Linux·macOS와 Docker에서도 돌아요.
[russh](https://github.com/Eugeny/russh)와 [russh-sftp](https://github.com/AspectUnk/russh-sftp) 위에서 돌아요.
Windows 계정 대신 자체 계정을 쓰고, 계정마다 홈 폴더 밖으로 나가지 못하게 가두고, 런타임 설치 없이 `.exe` 하나로 실행돼요.
이름은 영어 *daemon*처럼 읽히기도 하고, 곳간 앞의 대문이라는 뜻도 있어요.

> [!NOTE]
> [Releases](https://github.com/KonaCoffe/daemun/releases)에서 zip을 받거나 소스에서 빌드하세요.

## 왜 Daemun인가요?

- **Windows 계정이 아닌 계정.** 협력사에 SFTP를 열어 주려고 Windows 사용자를 만들 필요가 없어요.
  Daemun은 Argon2id로 비밀번호를 저장하는 자체 계정을 두고, 계정마다 홈 폴더와 권한을 정해요.
- **진짜 벽이 되는 홈 폴더.** 경로는 디스크에 닿기 전에 검사해요. `..`, 역슬래시, 드라이브 문자, `:` 스트림,
  `CON` 같은 장치 이름, 홈 밖을 가리키는 심볼릭 링크와 정션을 모두 거부해요. 통합 테스트가 이 탈출을 하나씩 시도해요.
- **따로 허용하지 않으면 SFTP만.** 셸과 `exec`는 `shell` 권한을 준 계정에만 열려요. 관리자는 이걸로 SSH에서
  서비스를 다시 시작하거나 업데이트해요. 다른 계정은 자기 폴더 안의 파일만 다루고 명령줄은 못 써요.
  포트 포워딩은 언제나 거부해요.
- **작아요.** 웹 콘솔까지 들어간 실행 파일 하나가 19MB, 대기 중 메모리는 약 10MB예요. GPU도, 데스크톱도, DB도
  필요 없어서 Server Core에서도 돌아요.
- **MIT 라이선스**, 설치형. 가입도, 원격 수집도, 외부 호출도 없어요.

## 기능

| | |
|---|---|
| **SFTP** | 업로드, 다운로드, 목록, 이름 변경, 삭제, 폴더 만들기. 요청당 읽기 크기 제한, 이름 변경은 기존 파일을 덮어쓰지 않음 |
| **계정** | 자체 계정 파일, Argon2id 해시, 사용/중지, 계정별 권한 `r` `w` `d` `m` |
| **홈 감옥** | 모든 경로를 계정의 폴더 안에서 풀이. `..`, `\`, `C:`, `:stream`, `CON`을 통한 탈출 거부 |
| **로그인 방어** | 계정별 SSH 공개 키와 키로만 로그인, 비밀번호 규칙, 없는 계정도 틀린 비밀번호와 같은 시간이 걸림, 실패마다 지연, 연결당 시도 횟수 제한, 자주 틀리는 주소 일시 거부, 동시 연결 수 제한, 로그인 시간 제한, 해시 동시 실행 수 제한 |
| **호스트 키** | 처음 실행할 때 Ed25519 키를 만들고, `daemun hostkey`로 SHA256 지문을 출력 |
| **감사 기록** | 로그인과 파일 변경을 `audit` 대상으로 로그에 남김 |
| **Windows 서비스** | `daemun service install`, 부팅 시 시작, 데이터 폴더 권한 잠금 |
| **실시간 관리** | 실행 중인 서버에 CLI가 바로 요청. 계정을 추가하면 곧바로 로그인 가능, 세션 목록과 끊기 |
| **포트 변경** | 실행 중에 SFTP 포트를 바꿔도 접속이 끊기지 않음 |
| **방화벽** | 포트가 아니라 `daemun.exe` 프로세스에 거는 Windows 방화벽 규칙. 어느 포트에서 듣든 그 포트만 열림. 새로 설치하면 내부망(사설 IP 대역)에서만 접속됨 |
| **웹 콘솔** | 실행 파일에 들어 있는 관리 화면. 대문, 포트, 계정, 공유 폴더, 접속 중, 기록, 로그, 설정 |
| **다국어** | 웹 콘솔은 한국어(기본)와 영어. `<데이터 폴더>/i18n/`에 언어팩 JSON을 두면 다시 빌드하지 않고 언어를 더하거나 문구를 고침. CLI와 로그는 영어 |
| **공유 폴더** | 로컬 폴더나 UNC 폴더를 계정의 원하는 경로(`/공용`, `/teams/a`)에 자기 권한으로 연결. 바꾸면 접속 중인 세션에도 바로 반영 |
| **링크와 바로가기** | 심볼릭 링크, 정션, `.lnk` 바로가기는 계정의 폴더 안을 가리킬 때만 따라가고, 아니면 깨진 링크로 보임 |
| **용량 제한** | 홈 폴더별, 공유 폴더별 제한 |
| **중계** | 원격 FTP, FTPS, SFTP 서버를 공유 폴더로 연결. 비밀번호는 DPAPI로 암호화, SFTP 호스트 키는 직접 확인 |
| **원격 상태** | 원격 공유 폴더마다 연결됨, 실패(이유 포함), 키 확인 대기를 보여 줌. 죽은 서버는 클라이언트를 붙잡지 않고 바로 실패하고, 스스로 다시 연결함 |
| **감사 기록** | 누가, 언제, 무엇을 했는지(로그인, 파일 쓰기·삭제·이름 변경, 셸 명령, 관리 작업). 날짜별 파일로 남고 웹 콘솔 **감사 기록** 화면에서 찾아봄 |
| **서버 로그** | 서버가 지금 하는 일. 웹 콘솔 **서버 로그** 화면이나 `daemun log tail -f`에서 공유 폴더·계정별로 거름. 잠시 수준을 올려 FTP 대화까지 볼 수 있음(비밀번호는 가림) |
| **보관** | 두 기록 모두 기간·용량 기준으로 매시간 자동 정리. 서버 로그는 정한 크기마다 파일을 나눔. 기준은 웹 **설정 › 로그 보관**이나 `daemun log retention`으로 실행 중에 바꾸고, `daemun log prune`으로 바로 정리도 가능 |
| **셀프 업데이트** | SSH 세션에서 `daemun service update <exe>`로 새 빌드를 넣고, 응답하는지 확인하고, 안 되면 이전 버전과 설정을 되돌림 |
| **관리자 셸** | `shell` 권한을 준 계정에 `ssh` 명령과 대화형 셸(ConPTY). 서비스 계정으로 실행됨 |
| **웹 터미널** | 기본은 꺼짐. 켜면 `terminal` 권한을 준 웹 콘솔 관리자에게 브라우저 안의 셸. 권한을 빼면 열린 터미널도 몇 초 안에 닫힘 |
| **에이전트** | NAT 뒤의 서버에 `daemun-agent.exe`를 두면 Daemun으로 먼저 연결해 옴. 그 서버의 폴더를 공유 폴더로 연결하고, `ssh -J`로 셸에 들어가고, 에이전트를 업데이트 |

## 빠르게 시작하기

Windows에 Rust 1.89 이상과 Node.js가 있어야 해요. release 빌드가 웹 콘솔을 실행 파일 안에 넣기 때문에 웹 콘솔을 먼저 빌드해요.

```powershell
git clone https://github.com/KonaCoffe/daemun.git
cd daemun
cd web; npm ci; npm run build; cd ..
cargo build --release

.\target\release\daemun.exe user add alice --home D:\sftp\alice   # 비밀번호를 두 번 물어요 (10자 이상)
.\target\release\daemun.exe run                                    # 0.0.0.0:2222에서 대기
```

그다음 WinSCP, FileZilla, Windows 기본 `sftp` 같은 SFTP 클라이언트로 접속해요.

```powershell
sftp -P 2222 alice@127.0.0.1
```

처음 접속하면 클라이언트가 서버의 호스트 키를 보여 줘요. 받아들이기 전에 `daemun hostkey` 출력과 같은지 확인하세요.

홈 폴더가 미리 있어야 그 계정으로 로그인할 수 있어요. 서버는 Ctrl+C로 멈춰요.

## 서비스로 설치하기

`daemun.exe`를 관리자만 바꿀 수 있는 폴더로 복사하고, 거기서 서비스를 설치해요. 관리자 권한 PowerShell에서:

```powershell
New-Item -ItemType Directory "C:\Program Files\Daemun" -Force
Copy-Item .\target\release\daemun.exe "C:\Program Files\Daemun"
cd "C:\Program Files\Daemun"
.\daemun.exe service install      # LocalSystem, 부팅 시 시작. %ProgramData%\Daemun 권한 잠금
.\daemun.exe service start
.\daemun.exe status
```

`install`은 다른 사용자가 바꿀 수 있는 폴더(다운로드 폴더 같은 곳)의 exe를 거부해요. 서비스가 그 파일을 모든 권한으로
실행하기 때문이에요. `daemun service stop`, `restart`, `status`로 다루고, `daemun service uninstall`은 서비스만 지우고
설정, 계정, 로그는 남겨요.

어느 콘솔에서나, SSH 명령에서도 `daemun`이라고 치려면 그 폴더를 시스템 PATH에 넣어요. 서비스는 다음 재부팅 뒤에
바뀐 PATH를 봐요.

```powershell
$machine = [Environment]::GetEnvironmentVariable("Path", "Machine")
[Environment]::SetEnvironmentVariable("Path", "$machine;C:\Program Files\Daemun", "Machine")
```

### 설치 프로그램 (setup.exe, MSI)

릴리스의 `daemun-<버전>-x86_64-windows-setup.exe`를 실행하면 위 과정을 화면에서 해요. 한국어와 영어 중에 고를 수 있고,
SFTP 포트, 웹 콘솔(포트, 다른 컴퓨터 접속 허용 시 TLS 인증서와 키), 접속을 허용할 주소를 물은 뒤 설치해요. 관리자는 설치 중에 만들지 않아요.
마지막 화면에 나오는 일회용 설정 코드를 웹 콘솔에 넣고 이름과 비밀번호를 직접 정해요.
`C:\Program Files\Daemun`에 설치하고, 그 폴더를 PATH에 넣고, 서비스를 등록해 시작해요. 다시 실행하면 설정 유지 업데이트,
설정 변경, 제거 중에 고를 수 있어요. 제거해도 `%ProgramData%\Daemun`(설정, 계정, 호스트 키, 로그)은 남아요.

화면 없이 설치하려면 같은 릴리스의 `.msi`를 써요.

```powershell
msiexec /i daemun-<버전>-x86_64-windows.msi /qn DAEMUN_PORT=2222 DAEMUN_WEB=127.0.0.1:8022
daemun admin setup-code           # 새 관리자 터미널에서. 나온 코드를 웹 콘솔에 넣어 첫 관리자를 만들어요
```

`DAEMUN_WEB`에는 `off`도 쓸 수 있고, 루프백이 아닌 주소에는 `DAEMUN_WEB_CERT`와 `DAEMUN_WEB_KEY`(PEM 경로)가 필요해요.
`DAEMUN_REMOTE`는 접속을 허용할 주소예요(기본은 사설 IP 대역, 모두 허용은 `any`).
이미 있는 `config.toml`은 `DAEMUN_UPDATE=1`일 때만 바뀌어요. 자세한 동작은 [docs/DESIGN.md §14.3](docs/DESIGN.md)에 있어요.

### Linux 패키지 (deb, rpm)

```bash
sudo apt install ./daemun_<버전>-1_amd64.deb        # 또는 sudo dnf install ./daemun-<버전>-1.x86_64.rpm
sudo -u daemun daemun admin setup-code              # 웹 콘솔 첫 로그인에 넣을 일회용 코드
systemctl status daemun
```

패키지는 `daemun` 계정과 `/var/lib/daemun`(`0700`)을 만들고 서비스를 켜서 시작해요(SFTP 2222, 웹 콘솔 `127.0.0.1:8022`).
업그레이드하면 다시 시작하고, 제거해도 데이터 폴더는 남겨요. `daemun-agent` 서비스는 설치만 하고 켜지 않아요.

### 릴리스 zip

`packaging/scripts/package.sh`(Git Bash)가 `daemun-<버전>-x86_64-windows.zip`을 만들어요. 안에는 `daemun.exe`,
`daemun-agent.exe`, 단독 클라이언트 `daemun-ssh.exe`와 `daemun-sftp.exe`, `LICENSE`, `THIRDPARTY.md`(exe에 들어간 모든 것의 라이선스)가 있어요. 옆의
`daemun-<버전>-x86_64-windows.sha256`에는 zip과 각 exe의 SHA-256이 있어요. exe에는 코드 서명이 없어서 처음 실행할 때 SmartScreen이 경고할 수 있어요.
`Get-FileHash daemun.exe`를 `.sha256` 파일과 비교하세요. 버전 번호와 릴리스 절차는 [docs/DESIGN.md §14.1](docs/DESIGN.md)에 있어요.

### 단독 클라이언트

OpenSSH가 없는 PC에서는 zip의 `daemun-ssh.exe`와 `daemun-sftp.exe`를 써요. 설치할 것 없이 파일 하나만 복사하면 되고,
Daemun뿐 아니라 일반 SSH 서버에도 붙어요.

```powershell
.\daemun-ssh.exe -p 2222 admin@server                  # 셸 (shell 권한이 있는 계정)
.\daemun-ssh.exe -p 2222 admin@server daemun status    # 명령 하나를 실행하고 그 종료 코드로 끝남
.\daemun-sftp.exe -p 2222 alice@server                 # sftp> 에서 ls, cd, get, put … (help)
.\daemun-sftp.exe -p 2222 -b jobs.txt alice@server     # 파일에 적은 명령을 차례로, 실패하면 멈춤
```

처음 접속하면 서버의 지문을 보여 주고 물어요. `daemun hostkey` 출력과 같으면 `yes`를 입력하세요. 나중에 키가 바뀌어 있으면
접속을 거부해요. 옵션과 명령은 [docs/DESIGN.md §27](docs/DESIGN.md)에 있어요.

## 계정

```powershell
daemun user add bob --home D:\sftp\partners\bob --perm r   # 읽기 전용
daemun user passwd bob
daemun user disable bob
daemun user list
daemun user del bob
```

| 글자 | 허용 |
|---|---|
| `r` | 파일 읽기, 폴더 목록 |
| `w` | 업로드, 덮어쓰기 |
| `d` | 삭제, 이름 변경 |
| `m` | 폴더 만들기 |

비밀번호는 명령 인자로 받지 않아서 셸 기록에 남지 않아요. 스크립트에서는 `--password-stdin`으로 넘겨요.
10자 이상이고 대문자·소문자·숫자·기호 가운데 두 가지 이상이 섞여야 해요.

SSH 공개 키로도 로그인할 수 있어요. 키를 넣은 뒤 비밀번호 로그인을 막을 수도 있어요.

```powershell
daemun user key add bob C:\keys\bob.pub
daemun user set bob --key-only true
```

서버가 실행 중이면 CLI가 바뀐 내용을 서버에 보내고 바로 반영돼요. 멈춰 있으면 CLI가 파일을 고치고, 서버는 다음에 시작할 때 읽어요.

## 공유 폴더

```powershell
daemun share add public --path \\nas\share\public --quota 200GB
daemun user mount add bob /공용 public --perm r
daemun user mount set bob /공용 --path /자료실 --perm rw
daemun user mount import mounts.csv --dry-run   # user,path,share,sub,perm. UTF-8이나 CP949(Excel)
daemun user mount export > mounts.csv
daemun user set bob --quota 10GB            # 홈 폴더 제한. 0이면 없앰
daemun share test public                    # 서비스가 접근하고, 목록을 보고, 쓸 수 있는지
daemun share status --watch                 # 연결됨 / 실패(이유) / 다음 시도, 바뀔 때마다
daemun share reconnect nas                  # 원격 공유 폴더에 지금 다시 연결
daemun log level ftp=trace --for 30m        # 30분 동안 FTP 명령과 응답을 로그에 남김
daemun log tail -f --share nas
daemun log usage                            # 감사 기록·서버 로그가 차지한 양과 보관 기준
daemun log prune server --keep-days 7       # 최근 7일만 남기고 지금 정리
daemun log retention --log-max-mb 4096      # 서버 로그를 모두 합쳐 4GB까지 (실행 중 바로 적용)

daemun share add nas --ftp 10.0.0.5 --user backup --password-stdin --opt encoding=cp949 < pw.txt
daemun share add box --sftp files.example.com --user sync --key-file id_ed25519
daemun share test box                       # 서버의 호스트 키를 보여 줌
daemun share trust box SHA256:...           # 이제부터 그 키로만 연결
daemun share set nas --opt passive_host=reply --opt max_connections=2
```

계정은 홈 폴더를 `/`로, 연결한 폴더를 그 경로로 봐요. 권한은 계정 권한과 연결 권한이 모두 있어야 해서, 연결에
`--perm r`을 주면 읽기·쓰기 계정도 그 폴더는 못 바꿔요. 폴더 사이로 파일을 옮길 수는 없어서 클라이언트가 복사해요.
서비스는 네트워크 공유에 컴퓨터 계정(`DOMAIN\HOST$`)으로 접근하므로, 공유 쪽에서 그 계정에 권한을 주세요.

FTP, FTPS, SFTP 서버도 같은 방식으로 연결해요. 저장한 비밀번호와 키는 다시 보여 주지 않고, SFTP 서버는
`share test`가 보여 준 호스트 키를 신뢰하기 전에는 접속하지 않아요. 원격 파일은 읽기나 쓰기 중 하나로만 열리고,
FTP 업로드는 앞에서부터 차례로 써요.

## 관리자 셸

```powershell
daemun user set ops --shell true
ssh ops@server "daemun service status"
ssh ops@server                              # 콘솔의 cmd.exe
```

명령은 서비스 계정(LocalSystem)으로, 그 계정의 홈 폴더에서 실행돼요. 그래서 `shell` 권한은 사실상 이 서버의
관리자(LocalSystem) 권한이에요. 서버를 관리해도 되는 사람에게만 주세요. 세션에서 시작한 것은 세션이 끝나면 함께 끝나요. SSH에서 서비스를 다시 시작하려면
`daemun service restart`를 쓰세요. 세션 밖 프로세스에 재시작을 넘기고 세션이 끊기며, 결과는 데이터 폴더의
`logs\restart.log`에 남아요. `shell`을 빼면 그 계정의 세션은 바로 끊겨요. `ssh server 명령`은 콘솔이 쓰는
그대로 출력을 넘기는데, 한국어 Windows에서는 CP949예요. `ssh -t`로 열면 UTF-8로 말하는 콘솔이 돼요.

## 셀프 업데이트

새 `daemun.exe`를 SFTP로 올린 다음:

```powershell
ssh ops@server "daemun service update C:\sftp\ops\daemun.exe --sha256 <해시>"
daemun service update --status      # 다시 접속한 뒤: 결과와 logs\update.log 끝부분
daemun service update --rollback    # 마지막 업데이트 전 버전으로
```

`shell` 권한이 있는 계정이어야 해요. 새 exe를 넣을 때는 `--sha256`을 꼭 줘야 해요. 서비스가 그 파일을
LocalSystem으로 실행하기 때문이에요. Daemun은 파일을 설치 폴더로 복사하고 그 사본을 검사해요. 이 CPU용
Windows 프로그램인지, `--version`이 지금보다 높은 `daemun X.Y.Z`를 찍는지, 해시가 같은지 봐요.
그다음 설정을 `backup\<시각>\`에 백업하고 서비스를 다시 시작해요. 이때 세션이 끊겨요. 새 버전이 30초 안에
SSH에 응답하고 버전을 알려 주지 않으면 이전 exe와 설정을 되돌려요. 같거나 낮은 버전은 `--allow-downgrade`로 넣어요.
해시는 릴리스의 `.sha256` 파일에서 가져와요. 서비스의 PATH에 `daemun`이 없으면 전체 경로
`"C:\Program Files\Daemun\daemun.exe"`로 써요.

## 설정

데이터는 `%ProgramData%\Daemun`에 있어요. 다른 폴더를 쓰려면 `--data-dir <폴더>`를 주거나 `DAEMUN_DATA_DIR`을 설정하세요.

Daemun은 이 폴더에 무엇이든 쓰기 전에 SYSTEM과 Administrators만 열 수 있게 잠가요. `daemun run`, 서버가 꺼져
있을 때의 `user`·`share`·`admin` 명령, 첫 실행에서도 마찬가지예요. 관리자 권한 없이 실행하면 그 계정도 열 수
있게 둬요. 관리자가 아닌 다른 계정이 넣어 둔 파일이 있으면 믿지 않고 멈춰요.

| 파일 | 내용 |
|---|---|
| `config.toml` | 서버 설정. 처음 실행할 때 기본값으로 만들어져요 |
| `users.toml` | 계정, 비밀번호 해시, 홈 폴더, 권한, 연결, 홈 용량 제한 |
| `shares.toml` | 공유 폴더와 용량 제한 |
| `usage.toml` | 제한이 있는 폴더의 마지막 사용량. 다시 시작할 때 다시 세기를 기다리지 않게 해요 |
| `hostkeys\ssh_host_ed25519_key` | 서버 호스트 키 |

```toml
[server]
listen_addr = "0.0.0.0"
port = 2222                 # `daemun run --port 2299`로 이번 실행만 바꿀 수 있어요
idle_timeout_secs = 900
max_connections = 512       # 동시 연결, 0이면 제한 없음
max_connections_per_ip = 32 # 한 주소의 동시 연결
login_timeout_secs = 60     # 이 안에 로그인하지 않으면 끊어요

[auth]
max_attempts_per_conn = 3
max_failures_per_ip = 20    # 10분 안에 이만큼 틀린 주소는 잠시 거부해요, 0이면 끔
failure_window_secs = 600
hash_concurrency = 0        # 0 = CPU 코어 수의 절반

[firewall]
manage = true
remote = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7,fe80::/10"   # 접속을 허용할 주소. 모두 허용은 "any"
```

로그는 `DAEMUN_LOG`를 따라요(기본 `info,russh=warn`). 감사 기록만 보려면 `audit=info,warn`으로 설정하세요.

## 웹 콘솔

`daemun.exe`가 관리 콘솔을 `127.0.0.1:8022`에서 직접 제공해서 서버에 따로 설치할 것이 없어요.
관리자가 없으면 첫 화면에서 직접 만들어요. 서버에서 `daemun admin setup-code`로 받은 일회용 코드가 필요해요.

웹 터미널은 기본으로 꺼져 있어요. 설정 화면이나 `daemun web terminal on`으로 켜고, `terminal` 권한이 있는 관리자만 쓸 수 있어요.
새 관리자에게는 이 권한이 없어요.

`server` 권한이 있는 웹 콘솔 관리자는 사실상 서버 관리자(LocalSystem) 권한을 가져요. 다른 관리자와 방화벽을 관리하고,
계정에 `shell` 권한이나 에이전트를 주고, 홈 폴더와 로컬 공유 폴더를 서버의 어느 경로에나 둘 수 있어요.
`terminal` 권한은 이것을 포함해요.
이 권한이 없는 관리자는 이런 변경을 할 수 없고, `shell`이나 에이전트가 있는 계정의 비밀번호를 바꾸거나 그 계정을
다시 켤 수도 없어요. 다만 홈 폴더가 넓은 계정을 넘겨받으면 그 폴더만큼의 권한을 얻으니, 관리자는 믿을 수 있는
사람만 만드세요.

<p align="center">
  <img src="docs/images/web-console.png" alt="Daemun 웹 콘솔 대문 화면: 대문 그림, 포트 현판, 접속 중인 세션, 거부된 로그인, 서버 정보" width="820">
</p>

## Linux, macOS, Docker

같은 소스가 Linux와 macOS에서도 빌드되고 테스트를 통과해요. 플랫폼마다 다른 부분은 이래요.

| | Windows | Linux / macOS |
|---|---|---|
| 데이터 폴더 | `%ProgramData%\Daemun` (ACL로 잠금) | `/var/lib/daemun` · `/Library/Application Support/Daemun` (`0700`, 다른 사용자 소유면 거부) |
| CLI ↔ 서버 | 이름 있는 파이프 `\\.\pipe\daemun-ctl` | 데이터 폴더의 `control.sock` (`0600`, root와 서버 계정만) |
| 원격 공유 비밀번호 | DPAPI | 데이터 폴더의 `secret.key`(`0600`)로 AES-256-GCM |
| 셸, 웹 터미널 | `cmd.exe` + ConPTY, 잡 오브젝트 | `$SHELL`(없으면 `/bin/sh`) + pty, 자기 세션·프로세스 그룹 |
| 링크 감옥 | 심볼릭 링크, 정션, `.lnk` | 심볼릭 링크 (`O_PATH`/`O_SYMLINK`로 연 핸들 기준으로 검사) |
| 서비스 | `daemun service install` | systemd [`packaging/linux/daemun.service`](packaging/linux/daemun.service), launchd [`packaging/macos/`](packaging/macos) |
| 방화벽 규칙, 셀프 업데이트 | 지원 | 없음 (방화벽은 직접, 업데이트는 새 바이너리나 새 이미지로) |

```bash
cd web && npm ci && npm run build && cd ..
cargo build --release
./target/release/daemun --data-dir ./data user add alice --home /srv/sftp/alice
./target/release/daemun --data-dir ./data run
```

Docker 이미지는 [`Dockerfile`](Dockerfile)과 [`compose.yaml`](compose.yaml)로 만들어요. 자세한 내용은
[`packaging/docker/README.md`](packaging/docker/README.md)에 있어요.

```bash
docker compose up -d --build
docker compose exec daemun mkdir -p /srv/sftp/alice
docker compose exec daemun daemun user add alice --home /srv/sftp/alice
```

## 프로젝트 구조

| 경로 | 내용 |
|---|---|
| [`crates/daemun-core`](crates/daemun-core) | 설정, 계정, 권한, 경로 감옥. 네트워크 코드 없음 |
| [`crates/daemun-server`](crates/daemun-server) | russh 위의 SSH·SFTP 핸들러, 공유 폴더, 감사 기록과 통합 테스트 |
| [`crates/daemun-web`](crates/daemun-web) | 웹 콘솔 API. [`web/`](web)의 SPA를 실행 파일에 넣어 제공 |
| [`crates/daemun`](crates/daemun) | `daemun` 실행 파일과 CLI |
| [`crates/daemun-agent`](crates/daemun-agent) | 다른 서버에 두는 `daemun-agent` 실행 파일 |
| [`docs/DESIGN.md`](docs/DESIGN.md) | 전체 설계 문서 |
| [`docs/PERFORMANCE.md`](docs/PERFORMANCE.md) | 게이트웨이 한 대로 쓸 수 있는 범위와 넘을 때 고를 방식 |
| [`design/`](design/README.md) | 웹 콘솔 디자인 시스템: 색, 글꼴, 아이콘, 그림 |

## 기여하기

PR을 열기 전에 [CONTRIBUTING.md](CONTRIBUTING.md)를 읽어 주세요. 보안 문제는 [SECURITY.md](SECURITY.md)에
적힌 대로 비공개로 알려 주세요.

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## 라이선스

[MIT](LICENSE).

<p align="center">
  <img src="docs/brand/mark.png" alt="" width="96"><br>
  <sub>곳간 앞의 대문.</sub>
</p>
