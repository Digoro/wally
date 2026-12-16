<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img src="docs/wally/logo.svg" alt="Wally" height="96">
  </picture>
</p>

<hr>

<p align="center"><b>작업 관리자</b> · 프로세스부터 포트, 파일 점유, 기록까지.</p>

Wally는 프로세스별 CPU·메모리·디스크·GPU 사용량에 더해, **어떤 프로세스가 어느 포트를 열고 있는지**, **어떤 프로세스가 이 파일을 잡고 있는지**, **지난 한 시간 동안 무엇이 자원을 썼는지**까지 보여 주는 Windows 작업 관리자입니다. 설치 없이 exe 하나로 실행하고, PC가 느려졌을 때나 파일이 지워지지 않을 때 원인을 바로 찾을 수 있게 만들었습니다.

![프로세스](docs/screenshots/processes.png)

## 다운로드

[**최신 릴리즈에서 wally.exe 받기**](https://github.com/Digoro/wally/releases/latest) — 받은 파일을 실행하면 바로 시작합니다. 직접 빌드하려면 아래 [설치와 실행](#설치와-실행)을 참고하세요.

## 기능

### 프로세스
- 시스템 전체 CPU, 메모리, 디스크, GPU 사용량을 위쪽 카드로 보여줍니다.
- 프로세스를 **앱**과 **백그라운드 프로세스**로 나누고, 같은 프로그램의 프로세스는 하나로 묶어서 펼쳐 볼 수 있습니다(예: Code.exe 27개).
- 이름, PID, CPU, 메모리, 디스크, GPU 열로 정렬하고, 이름이나 PID로 검색합니다.
- 행의 메뉴에서 이름·PID·경로 복사, 파일 위치 열기, 일시 중지·재개, 우선순위 변경, 종료를 할 수 있습니다. 시스템 핵심 프로세스는 실수로 종료하지 않도록 보호합니다.

### 포트
- 열려 있는 TCP·UDP 포트(IPv4·IPv6)와 그 포트를 쓰는 프로세스를 한눈에 봅니다.
- 포트 번호나 프로세스 이름으로 검색할 수 있고, 행을 오른쪽 클릭하면 로컬·원격 주소를 복사합니다.

![포트](docs/screenshots/ports.png)

### 파일 점유
- 파일이나 폴더를 끌어다 놓으면 **그 대상을 잡고 있는 프로세스**를 찾아줍니다. 삭제나 이름 변경이 막힐 때 원인을 바로 알 수 있습니다.
- 목록에서 빼는 것은 검사 대상만 지우는 것이고, 프로세스는 종료되지 않습니다.

![파일 점유](docs/screenshots/files.png)

### 기록
- 시스템 사용량(CPU·메모리·디스크·GPU)을 1시간, 24시간, 7일 구간의 그래프로 보여줍니다.
- 그래프를 클릭하면 그 시간대에 **자원을 가장 많이 쓴 프로세스 순위**를 볼 수 있습니다.
- 평균, 최대, 현재 값 같은 통계도 함께 보여줍니다.

![기록](docs/screenshots/history.png)

### 설정
- **테마**: 라이트, 다크.
- **샘플링 주기**: 1초, 1.5초, 2초, 5초. 짧을수록 정확하지만 CPU를 조금 더 씁니다.
- **기록 보관 기간**: 1시간, 24시간, 7일. 저장된 기록은 한 번에 삭제할 수 있습니다.
- **알림 규칙**: 시스템 CPU·메모리·GPU 사용률, 단일 프로세스 CPU 사용률이 기준을 넘는 상태가 3번 연속 감지되면 알려줍니다. 같은 알림은 2분에 한 번만 울립니다.
- **관리자 권한**: 평소에는 일반 권한으로 실행하고, 시스템 프로세스를 종료하거나 일시 중지해야 할 때만 앱에서 관리자 권한으로 다시 시작합니다.

![설정](docs/screenshots/settings.png)

## 설치와 실행

설치 프로그램은 없습니다. 빌드한 `wally.exe` 하나만 실행하면 됩니다. 아이콘과 글꼴은 실행 파일에 들어 있습니다.

### 요구 사항
- Windows 10 이상
- 직접 빌드할 때: [Rust](https://rustup.rs/) (edition 2024를 지원하는 최신 stable)와 MSVC 빌드 도구

### 빌드

```powershell
cargo build --release
```

결과물은 `target/release/wally.exe`입니다.

## 저장되는 데이터

Wally는 네트워크로 아무것도 보내지 않고, 모든 데이터를 내 PC에만 저장합니다.

| 파일 | 내용 |
|---|---|
| `%APPDATA%\Wally\settings.txt` | 테마, 샘플링 주기, 기록 보관 기간, 알림 규칙 |
| `%APPDATA%\Wally\history.log` | 1분 단위 시스템 사용량과 프로세스별 상위 사용량 기록 |

설정 화면의 **기록 삭제**로 기록을 지울 수 있습니다.

## 기술 스택

- Rust, [Slint](https://slint.dev/) (소프트웨어 렌더러)
- 시스템 정보: [`sysinfo`](https://crates.io/crates/sysinfo)
- 포트 조회: Windows IP Helper API
- 파일 점유 검사: Windows Restart Manager API
- GPU 사용량: Windows 성능 카운터
