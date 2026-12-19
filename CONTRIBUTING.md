**한국어** | [English](CONTRIBUTING.en.md)

# Daemun에 기여하기

버그 신고, 문서 수정, 아이디어 모두 반가워요. 이슈와 PR은 한국어로 써 주세요.

## 시작하기 전에

- 작은 수정이 아니면 먼저 이슈를 열어 바꿀 모양을 맞춰요.
- 지금 동작은 [docs/DESIGN.md](docs/DESIGN.md)에 적혀 있어요. 동작을 일부러 바꾸면 그 문서도 함께 고쳐 주세요.
- 웹 콘솔의 색, 글꼴, 그림은 [design/README.md](design/README.md)를 따라요.
- 보안 문제는 공개 이슈가 아니라 비공개로 알려 주세요([SECURITY.md](SECURITY.md)).
- 코딩 에이전트에게 맡길 때 읽힐 지침은 [AGENTS.md](AGENTS.md)에 있어요. `CLAUDE.md`는 그 파일을 불러오기만 하니 지침은 AGENTS.md에서 고쳐 주세요.

## 개발 환경

Rust 1.89 이상과 Node.js가 필요해요. Windows, Linux, macOS 어디서나 개발할 수 있어요. release 빌드가 웹 콘솔을 실행 파일 안에 넣기 때문에 웹 콘솔을 먼저 빌드해요.

```powershell
cd web; npm ci; npm run build; cd ..
cargo run -p daemun -- --data-dir $env:TEMP\daemun-dev run --port 2299
```

PR을 열기 전에 CI가 하는 검사를 직접 돌려 보세요.

```powershell
cd web; npm run check; npm run build; npm run licenses > $null; cd ..
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

CI는 Windows, Ubuntu, macOS에서 같은 검사를 돌리고 Docker 이미지도 빌드해요. 디렉터리 정션(`mklink /J`)과
`.lnk` 바로가기로 홈 감옥을 시험하는 테스트는 Windows에서만, 심볼릭 링크 탈출 테스트는 Unix에서 돌아요.
플랫폼마다 다른 부분은 [docs/DESIGN.md §25](docs/DESIGN.md)에 있어요. Windows 전용 코드를 고쳤다면
Unix 쪽 짝(`#[cfg(unix)]` 모듈)도 함께 고쳐 주세요.

## 지켜 주세요

- 크레이트 의존 방향을 지켜요. `daemun-core`는 다른 크레이트에 의존하지 않고 네트워크 코드도 없어요.
  `daemun-server`는 core에, `daemun-web`은 core와 server에, 실행 파일인 `daemun`과 `daemun-agent`는 그 아래
  크레이트에 의존해요.
- 클라이언트가 보낸 경로는 디스크에 닿기 전에 모두 `Vfs::resolve`를 거쳐요. 이걸 건너뛰는 파일 작업을 더하지
  말고, 새로 생각난 탈출 방법이 있으면 테스트를 더해 주세요.
- 비밀번호는 명령 인자로 받지 않아요. 프롬프트나 `--password-stdin`을 써요.
- 셸과 `exec`는 `shell` 권한을 준 계정에만, 웹 터미널은 `terminal` 권한을 준 관리자에게만 열어요.
  `direct-tcpip`은 계정이 쓸 수 있는 등록된 에이전트로만, `tcpip-forward`는 등록된 에이전트 자신의 터널만
  받아요. 그 밖의 포워딩은 거부해요.

## 브랜치

- `develop`: 진행 중인 개발이고 기본 브랜치예요. PR은 여기로 보내요.
- `feature/<이름>`: 기능 하나. `develop`에서 만들고 다시 `develop`으로 병합해요.
- `release`: 릴리스 준비. `develop`을 PR로 들여와 버전과 릴리스 노트를 마무리해요.
- `main`: 배포한 것. `release`를 PR로 병합한 뒤 `main` 커밋에 `vX.Y.Z` 태그를 붙여요.

`release`에서 고친 것은 `develop`으로도 PR해요. `main`과 `release`는 PR로만 바뀌어요.

## PR

- PR 하나에 주제 하나. 사용자에게 무엇이 바뀌는지 짧게 적어 주세요.
- 위 검사가 모두 통과해야 해요. CI는 `develop`으로 가는 PR을 Ubuntu에서만 검사하니, Windows·macOS에 걸리는 변경은 직접 확인해 주세요. 세 OS 검사는 `release` PR에서 돌아요.
- 외부 기여자의 PR은 관리자가 승인해야 CI가 돌아요.
- 기여한 코드는 [MIT 라이선스](LICENSE)로 공개되는 데 동의하는 것으로 봐요.
