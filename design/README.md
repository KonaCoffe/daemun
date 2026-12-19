**한국어** | [English](README.en.md)

# Daemun 디자인 시스템

웹 콘솔([`web/`](../web))이 쓰는 색, 글꼴, 크기, 움직임, 그림입니다. 값의 원본은
[`web/src/app.css`](../web/src/app.css) 맨 위의 CSS 변수이고, 이 문서는 그 값을 언제 쓰는지 적습니다.

## 방향

관리자가 서버의 **대문**을 여닫고 누가 드나드는지 보는 화면입니다. 한옥 대문과 단청 안료에서 색과 모양을
가져왔습니다. 눈에 띄는 요소는 대시보드의 대문 그림과 현판에 새긴 포트 번호 하나뿐이고, 나머지 화면은
조용한 표와 폼입니다.

## 색

| 변수 | 이름 | 값 | 쓰임 |
|---|---|---|---|
| `--plaster` | 회벽 | `#E8ECEA` | 바탕 |
| `--plaster-deep` | 짙은 회벽 | `#DCE2DF` | 왼쪽 메뉴, 로그인 폼 바탕 |
| `--paper` | 종이 | `#F6F8F7` | 표, 입력칸 |
| `--line` | 선 | `#C9D1CD` | 테두리, 구분선 |
| `--ink` | 먹 | `#1E2422` | 글자, 선 |
| `--ink-soft` | 옅은 먹 | `#4F5A56` | 보조 글자 |
| `--seokganju` | 석간주 | `#8A3A2B` | 문짝, 닫힘 상태, 삭제처럼 되돌리기 어려운 동작 |
| `--noerok` | 뇌록 | `#3D7566` | 열림, 정상, 켜진 권한 |
| `--gunchung` | 군청 | `#2B3F7E` | 주요 버튼, 링크, 포커스, 현판 |
| `--ochre` | 황토 | `#C08F2A` | 빗장, 경고 |

상태는 색만으로 알리지 않고 글자를 함께 씁니다(열림/닫힘, 연결됨/실패).

## 글꼴

| 변수 | 글꼴 | 쓰임 |
|---|---|---|
| `--serif` | 고운바탕 (Gowun Batang) | 제목, 현판 |
| `--sans` | IBM Plex Sans KR | 본문 |
| `--mono` | IBM Plex Mono | 실제 값에만: 지문, IP, 경로, 시각 |

세 글꼴 모두 OFL이고, 서브셋한 woff2를 [`web/src/fonts/`](../web/src/fonts)에 두어 실행 파일 안에 넣습니다.
웹 콘솔은 인터넷 없는 서버에서도 돌고 CSP가 `default-src 'self'`라서 CDN을 쓰지 않습니다.

## 크기

| 변수 | 값 | 쓰임 |
|---|---|---|
| `--t-small` | 13px | 보조 설명, 표 머리 |
| `--t-body` | 15px | 본문 |
| `--t-lead` | 18px | `h3`, 강조 문단 |
| `--t-h2` | 24px | `h2` |
| `--t-h1` | 32px | `h1` |
| `--t-plaque` | 72px | 현판의 포트 번호 |

## 움직임

- 포트를 바꾸면 단계가 차례로 체크되고, 끝나면 현판 숫자가 뒤집히며 바뀝니다(`flip`). 화면에서 유일한 연출입니다.
- 대문을 열고 닫으면 대문 그림 두 장이 서서히 겹쳐 바뀝니다.
- 알림(toast)은 아래에서 올라옵니다.
- `prefers-reduced-motion`이면 모든 애니메이션과 전환을 끕니다.

## 아이콘

메뉴 아이콘은 [`web/src/assets/icons/`](../web/src/assets/icons)의 SVG입니다. 24px 격자에 선으로만 그리고,
색은 `currentColor`라서 글자색을 따릅니다. [`Icon.svelte`](../web/src/lib/Icon.svelte)가 이름으로 불러 씁니다.

## 그림

그림은 [`web/src/assets/`](../web/src/assets)의 WebP입니다. 먹 윤곽선에 단색 면, 그라데이션·그림자·글자 없이
위 팔레트 색만 씁니다. 글자가 필요하면 그림 위에 HTML로 얹습니다.

| 파일 | 화면 |
|---|---|
| `gate-open` / `gate-closed` | 대시보드. 두 장은 지붕과 기둥 위치가 픽셀 단위로 같아서 겹쳐 바꿀 수 있습니다 |
| `login-scene` + `pattern-lattice` | 로그인. 왼쪽 그림, 오른쪽 폼 뒤에 창살 무늬 |
| `empty-accounts` / `empty-sessions` / `empty-audit` | 계정, 접속 중, 기록이 비었을 때. 가장자리를 둥글게 흐려서 바탕과 이어집니다 |
| `error-disconnected` / `error-notfound` | 서버 연결 끊김, 없는 주소 |
| `logo-mark` | 왼쪽 메뉴 로고. 24px 이상에서만 씁니다 |

파비콘과 바로가기 아이콘은 [`web/public/`](../web/public)에, README 배너와 마크는 [`docs/brand/`](../docs/brand)에 있습니다.
