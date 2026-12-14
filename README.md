# floating-ai-usage

Claude Code, Codex CLI, Antigravity CLI의 **남은 사용량**을 화면 위에 띄워 두는 Windows 플로팅 위젯입니다.
5시간 한도와 주간 한도가 얼마나 남았는지, 언제 초기화되는지, 지금 속도로 쓰면 리셋 전에 바닥나는지를 한눈에 보여 줍니다.

- 순수 Rust + Win32 + Direct2D. 웹뷰·런타임 없음
- 실행 파일 약 420KB, 메모리(개인) 약 10MB, 쉬는 동안 CPU 0%대
- 항상 위, 포커스를 빼앗지 않음, 뒤가 흐리게 비치는 Acrylic 배경

## 화면

| 목록 보기 | 메뉴 |
|---|---|
| ![목록 보기](screenshots/list.png) | ![메뉴](screenshots/menu.png) |

한 줄 보기. 구간에 마우스를 올리면 그 에이전트의 상세 창이 뜹니다.

![한 줄 보기와 상세 창](screenshots/line-detail.png)

- 숫자는 기본으로 **남은 %** 입니다. 메뉴의 "사용량으로 보기"로 **사용한 %** 로 바꿀 수 있습니다. 색은 어느 쪽이든 남은 양 기준으로 20% 이하는 주황, 5% 이하는 빨강
- 막대 위의 세로 눈금은 **페이스**입니다. 채워진 막대가 눈금보다 짧으면 지금 속도로는 리셋 전에 한도가 바닥납니다
- 오른쪽은 초기화까지 남은 시간. 아직 시작하지 않은 한도는 `시작 전`
- 수집에 실패하면 마지막 값을 그대로 두고 이름 옆에 `n분 전 값`을 붙입니다

## 요구 사항

- Windows 11 (Acrylic 배경은 22H2 이후). Windows 10에서도 동작하지만 배경이 흐려지지 않을 수 있습니다
- 사용량을 보고 싶은 CLI 중 하나 이상이 설치되어 로그인된 상태
  - [Claude Code](https://docs.claude.com/en/docs/claude-code) (`claude`)
  - [Codex CLI](https://github.com/openai/codex) (`codex`)
  - Antigravity CLI (`agy`, 1.5.22 이상)
- 설치되지 않은 에이전트는 위젯에 나오지 않습니다. 앱을 켜 둔 채 새로 설치해도 30초 안에 나타납니다

## 빌드

[Rust](https://rustup.rs/) 1.85 이상(edition 2024)과 MSVC 빌드 도구가 필요합니다.

```powershell
cargo build --release
```

결과물은 `target\release\floating-ai-usage.exe` 하나입니다. 원하는 곳에 두고 실행하면 됩니다.

```powershell
cargo test
```

## 사용법

| 동작 | 방법 |
|---|---|
| 위치 옮기기 | 위젯을 끌기 (위치는 저장됨) |
| 목록 ↔ 한 줄 보기 | 위젯에 마우스를 올리면 나오는 오른쪽 아래 버튼, 또는 메뉴 |
| 새로고침 | 목록 보기의 ⟳ 버튼, 또는 메뉴 |
| 메뉴 | 위젯이나 트레이 아이콘 오른쪽 클릭 |
| 위젯 숨기기/보이기 | 트레이 아이콘 왼쪽 클릭 |
| 잠금 (클릭 통과) | `Ctrl+Alt+U` 또는 메뉴. 잠긴 동안 클릭이 뒤 창으로 갑니다 |

메뉴에서 할 수 있는 것:

- **표시 항목**: Claude · Codex · Antigravity · CPU · 메모리를 각각 켜고 끄기. 끈 에이전트는 수집도 하지 않습니다
- 사용량으로 보기 / 남은 양으로 보기
- 언어: 한국어 · English · 日本語 · 中文 (처음에는 Windows 표시 언어를 따르고, 그 밖의 언어면 영어)
- 부팅 시 자동 실행 (`HKCU\...\Run`에 등록)
- 화면 공유에서 숨기기 (화면 녹화·공유·캡처에 위젯이 찍히지 않음)
- **작업 표시줄에 넣기**: 한 줄 보기를 작업 표시줄 안, 알림 영역 바로 왼쪽에 넣습니다. 떠 있는 위젯은 숨겨지고, 마우스를 올리면 상세 창이 작업 표시줄 위에 뜹니다. 다시 누르면 떠 있는 위젯으로 돌아갑니다
  - 문서화되지 않은 방식(작업 표시줄 창의 자식 창)이라 Windows 업데이트로 깨질 수 있습니다
  - 주 모니터의 작업 표시줄만 지원하고, 이 모드에서는 끌어 옮기기·잠금·화면 공유에서 숨기기가 적용되지 않습니다
  - 작업 버튼과 겹칠 만큼 자리가 없으면 잠시 숨겨집니다

설정은 `%APPDATA%\ai-usage\settings.json`에 저장됩니다.

```json
{
  "view": "list",
  "locked": false,
  "pos": [1520, 24],
  "capture_hidden": false,
  "show_used": false,
  "interval_min": [15, 5, 15],
  "show": [true, true, true, true, true],
  "taskbar": false,
  "lang": "ko"
}
```

`interval_min`은 Claude, Codex, Antigravity의 수집 주기(분)입니다. Claude는 비공개 API라 기본 15분으로 아껴 부르고, 서버가 429와 함께 `Retry-After`를 보내면 그 시간 동안 부르지 않습니다. 최소값은 2, 2, 10분이고 `0`이면 수동 새로고침만 합니다.

## 사용량을 가져오는 방법

| 에이전트 | 방법 | 기본 주기 |
|---|---|---|
| Claude | `~/.claude/.credentials.json`의 로그인 토큰으로 `GET https://api.anthropic.com/api/oauth/usage`. 플랜 이름(예: Ultra)은 `/api/oauth/profile`에서 하루 한 번 가져오고, 이메일·이름 등 나머지 응답은 버립니다 | 15분 |
| Codex | `codex -s read-only -a never app-server`를 띄워 JSON-RPC `account/rateLimits/read` 한 번 호출 후 종료 | 5분 |
| Antigravity | `agy usage --json` | 15분 |
| PC | `GetSystemTimes`, `GlobalMemoryStatusEx` | 2초 (위젯이 보일 때만) |

> [!WARNING]
> Claude의 사용량 엔드포인트는 **공개 문서에 없는 API**이며 예고 없이 바뀌거나 막힐 수 있습니다.
> 이 앱은 Claude Code와 같은 방식(같은 형식의 User-Agent)으로 호출합니다. 이것이 Anthropic 이용약관상 허용되는지는 분명하지 않으며, 계정 제재 위험이 0이라고 말할 수 없습니다. 사용 여부는 직접 판단해 주세요.
> Antigravity 사용량을 자주 조회하는 것도 같은 이유로 15분 주기로 제한했습니다.

## 보안과 개인정보

이 앱은 로그인 토큰을 다루므로 다음을 지킵니다.

- 네트워크 요청은 `api.anthropic.com` 한 곳뿐이며 HTTPS(TLS 1.2 이상)만 씁니다. 리다이렉트를 따르지 않고, 프록시에 Windows 자격 증명을 자동으로 보내지 않습니다
- 토큰은 **읽기만** 합니다. 갱신하지 않으므로 Claude Code의 로그인 상태를 건드리지 않습니다. 토큰이 만료되면 `claude`를 한 번 실행하라고 안내합니다
- 토큰은 요청 직전에 파일에서 읽고, 요청이 끝나면 메모리에서 0으로 덮어씁니다. 로그·화면·설정 파일 어디에도 남기지 않습니다
- 외부 프로그램은 PATH의 절대 경로에서 찾은 `.exe` / `.cmd`만, 고정된 인자로 실행합니다. 각 프로세스는 Job Object 안에서 돌아 앱이 꺼지면 함께 종료됩니다
- 화면에는 오류의 종류만 표시하고, 응답 본문이나 프로세스 출력은 보여 주지 않습니다
- 텔레메트리나 외부 전송은 없습니다

## 구조

```
src/
  main.rs    창, 트레이, 메뉴, 단축키, 메시지 처리
  ui.rs      Direct2D/DirectWrite 그리기 (목록·한 줄·상세)
  state.rs   설정, 수집 스레드, 갱신 주기
  claude.rs  Claude 토큰 읽기와 응답 파싱
  codex.rs   codex app-server JSON-RPC
  agy.rs     agy usage --json 파싱
  http.rs    WinHTTP GET
  proc.rs    실행 파일 찾기, Job Object로 자식 프로세스 실행
  model.rs   데이터 모델, 시간·문자열 처리
  fmt.rs     표시 문자열, 색 단계, 애니메이션 곡선
  sys.rs     PC CPU·메모리
  i18n.rs    화면 문구 (한국어·영어·일본어·중국어)
build.rs     assets/app.manifest(Windows 8+ 호환 선언) 포함 — 작업 표시줄 모드의 레이어드 자식 창에 필요
```

의존성은 `windows`(+ 같은 저장소의 `windows-numerics`), `serde`, `serde_json`뿐입니다.

## 상표

Claude, Codex, Antigravity의 이름과 아이콘은 각각 Anthropic, OpenAI, Google의 상표입니다. 이 프로젝트는 이들 회사와 관계가 없는 비공식 도구입니다.
아이콘 원본은 [@lobehub/icons](https://github.com/lobehub/lobe-icons)(MIT)에서 가져왔습니다.

## 라이선스

[MIT](LICENSE)
