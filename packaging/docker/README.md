**한국어** | [English](README.en.md)

# Docker 이미지

루트의 `Dockerfile`은 웹 콘솔을 빌드해 실행 파일에 넣고, `daemun`과 `daemun-agent`를
Debian slim 이미지에 넣어요. 컨테이너 안에서는 root가 아닌 `daemun`(uid 10001) 계정으로 돌아요.

```bash
docker build -t daemun .
docker run -d --name daemun -p 2222:2222 -p 8022:8022 \
  -v daemun-data:/var/lib/daemun -v daemun-sftp:/srv/sftp daemun
```

`docker compose up -d --build`도 같은 일을 해요(`compose.yaml`).

## 계정 만들기

```bash
docker exec daemun mkdir -p /srv/sftp/alice
docker exec -it daemun daemun user add alice --home /srv/sftp/alice
docker exec daemun daemun admin setup-code          # 웹 콘솔 첫 로그인에 넣을 일회용 코드
docker exec daemun daemun hostkey                  # 클라이언트가 보여 주는 지문과 비교
```

CLI는 데이터 폴더의 `control.sock`으로 실행 중인 서버에 바로 요청해요.

## 처음 실행할 때 하는 일

`config.toml`이 없으면 엔트리포인트(`packaging/docker/entrypoint.sh`)가 만들어요.

| | |
|---|---|
| SFTP | `0.0.0.0:2222` |
| 웹 콘솔 | `0.0.0.0:8022`, HTTPS. 인증서가 없으면 자체 서명 인증서를 `/var/lib/daemun/tls/`에 만듦 |
| 방화벽 관리 | 끔 (Windows 전용 기능) |

| 환경 변수 | 뜻 |
|---|---|
| `DAEMUN_PORT` | SFTP 포트 (기본 2222) |
| `DAEMUN_WEB_PORT` | 웹 콘솔 포트 (기본 8022) |
| `DAEMUN_WEB=0` | 웹 콘솔 끄기 |
| `DAEMUN_WEB_TLS_CERT`, `DAEMUN_WEB_TLS_KEY` | 직접 준비한 인증서 경로 (볼륨으로 넣기) |
| `DAEMUN_WEB_HOSTNAME` | 자체 서명 인증서의 이름 |

이미 `config.toml`이 있으면 손대지 않아요. 바꾸려면 볼륨 안의 파일을 고치거나 `daemun port set` 같은 명령을 써요.

## 알아 둘 점

- 데이터 폴더는 컨테이너 계정(uid 10001)이 가져야 해요. 호스트 폴더를 바인드 마운트한다면
  `sudo chown -R 10001:10001 <폴더>`를 먼저 하세요. 다른 사용자 것이면 서버가 시작을 거부해요.
- 원격 공유 폴더 비밀번호는 데이터 폴더의 `secret.key`(0600)로 AES-256-GCM 암호화돼요. 이 파일을
  잃으면 원격 공유 비밀번호를 다시 넣어야 해요. 볼륨을 백업할 때 함께 백업하세요.
- `shell` 권한 계정의 셸은 컨테이너 안의 `/bin/sh`이고 `daemun` 계정으로 실행돼요.
- 셀프 업데이트(`daemun service update`)는 Windows 서비스 전용이에요. 컨테이너는 새 이미지로 바꿔요.
- PID 1은 이미지에 든 `tini`라서, 셸 세션이 남긴 고아 프로세스도 정리돼요. `--init`은 필요 없어요.
