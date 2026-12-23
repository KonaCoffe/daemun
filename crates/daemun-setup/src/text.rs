//! Screen text in Korean and English.

macro_rules! texts {
    ($($name:ident: $ko:literal, $en:literal;)*) => {
        pub struct Text {
            $(pub $name: &'static str,)*
        }
        pub const KO: Text = Text { $($name: $ko,)* };
        pub const EN: Text = Text { $($name: $en,)* };
    };
}

texts! {
    title: "Daemun 설치", "Daemun Setup";
    welcome: "Daemun을 설치해요", "Install Daemun";
    welcome_note: "SSH/SFTP 서버를 Windows 서비스로 설치하고 시작해요.", "Installs the SSH/SFTP server as a Windows service and starts it.";
    server: "SFTP 서버", "SFTP server";
    port: "SSH/SFTP 포트", "SSH/SFTP port";
    port_range: "1에서 65535 사이 숫자를 입력해 주세요.", "Enter a number from 1 to 65535.";
    port_used: "다른 프로그램이 쓰는 포트예요.", "Another program is using this port.";
    port_same: "SFTP와 웹 콘솔은 같은 포트를 쓸 수 없어요.", "SFTP and the web console cannot share a port.";
    firewall_note: "서비스가 시작하면 Windows 방화벽에 daemun.exe 허용 규칙을 만들어요.", "When the service starts it adds a Windows Firewall rule for daemun.exe.";
    remote: "접속을 허용할 주소", "Addresses that may connect";
    remote_note: "처음 값은 내부망(사설 IP 대역)이에요. 주소, 대역, 범위를 쉼표로 나눠 적고, 모두 허용하려면 any라고 써 주세요. 웹 콘솔에도 적용돼요.", "Starts as the internal network (private IP ranges). Separate addresses, prefixes and ranges with commas; any lets everyone in. Applies to the web console too.";
    remote_bad: "주소 모양이 아니에요. 예: 10.0.0.0/8,192.168.0.5", "Not a list of addresses. Example: 10.0.0.0/8,192.168.0.5";
    remote_any: "인터넷을 포함해 모든 주소에서 접속할 수 있어요.", "Every address can connect, the internet included.";
    console: "웹 콘솔", "Web console";
    web_on: "웹 콘솔 사용", "Use the web console";
    web_port: "웹 콘솔 포트", "Web console port";
    web_open: "다른 컴퓨터에서도 접속 허용 (HTTPS 필요)", "Allow other computers (needs HTTPS)";
    web_local: "이 컴퓨터에서만 열려요 (127.0.0.1).", "Opens on this computer only (127.0.0.1).";
    cert: "TLS 인증서 (PEM)", "TLS certificate (PEM)";
    key: "TLS 개인 키 (PEM)", "TLS private key (PEM)";
    file_missing: "파일이 없어요.", "The file does not exist.";
    browse: "찾아보기", "Browse";
    review: "설치 확인", "Review";
    program: "프로그램", "Program";
    data: "데이터 폴더 (설정, 계정, 호스트 키, 로그)", "Data folder (settings, accounts, host keys, logs)";
    service: "서비스", "Service";
    service_value: "Daemun, 자동 시작, LocalSystem", "Daemun, automatic, LocalSystem";
    web_off: "사용 안 함", "Off";
    keep_config: "기존 설정 유지", "Existing settings kept";
    installing: "설치하고 있어요", "Installing";
    removing: "제거하고 있어요", "Removing";
    starting: "서비스를 시작하고 있어요", "Starting the service";
    done: "설치를 마쳤어요", "Daemun is installed";
    done_sftp: "SFTP 접속", "SFTP";
    done_code: "첫 로그인용 설정 코드 (1시간 동안 한 번)", "Setup code for the first login (once, within an hour)";
    done_code_note: "웹 콘솔을 열고 이 코드를 넣은 뒤 관리자 이름과 비밀번호를 직접 정해 주세요. 이 창을 닫으면 다시 볼 수 없어요. 새 코드는 관리자 터미널에서 daemun admin setup-code로 만들어요.", "Open the web console, enter this code and choose the administrator name and password yourself. It is not shown again after this window closes; daemun admin setup-code in an elevated terminal makes a new one.";
    done_no_code: "첫 관리자를 만들려면 관리자 터미널에서 daemun admin setup-code를 실행하고, 나온 코드를 웹 콘솔에 넣어 주세요.", "To make the first administrator, run daemun admin setup-code in an elevated terminal and enter the code in the web console.";
    copy: "복사", "Copy";
    done_cli: "관리 명령은 새 관리자 터미널에서 daemun을 실행해요.", "For the command line, run daemun in a new elevated terminal.";
    failed: "작업을 마치지 못했어요", "Setup failed";
    not_started: "설치했지만 서비스가 시작하지 않았어요. %ProgramData%\\Daemun\\logs 의 로그를 확인해 주세요.", "Installed, but the service did not start. See the log in %ProgramData%\\Daemun\\logs.";
    existing: "이전 설정이 남아 있어요", "Settings from before are here";
    again: "이미 설치되어 있어요", "Daemun is already installed";
    keep: "설정을 유지하고 다시 설치", "Reinstall and keep the settings";
    keep_update: "설정을 유지하고 업데이트", "Update and keep the settings";
    keep_install: "기존 설정으로 설치", "Install with these settings";
    redo: "설정을 바꾸고 설치", "Change the settings and install";
    redo_note: "바꾼 값만 config.toml에 써요. 나머지 설정은 그대로예요.", "Only the values you change are written to config.toml; the rest stays.";
    remove: "제거", "Remove";
    remove_note: "프로그램, 서비스, 방화벽 규칙을 지워요. 데이터 폴더는 남겨요.", "Removes the program, the service and the firewall rule. The data folder is kept.";
    removed: "제거했어요", "Daemun is removed";
    removed_kept: "데이터 폴더는 남아 있어요. 필요 없으면 직접 지워 주세요.", "The data folder is kept; delete it yourself if it is no longer needed.";
    newer: "더 새 버전이 설치되어 있어요", "A newer version is installed";
    manual: "daemun service install로 등록한 서비스가 있어요", "A service registered with daemun service install exists";
    manual_note: "관리자 터미널에서 daemun service uninstall을 실행한 뒤 다시 설치해 주세요. 데이터 폴더는 그대로 쓰여요.", "Run daemun service uninstall in an elevated terminal, then run setup again. The data folder is used as it is.";
    unreadable: "config.toml을 읽을 수 없어 설정은 바꿀 수 없어요.", "config.toml cannot be read, so the settings cannot be changed here.";
    back: "이전", "Back";
    next: "다음", "Next";
    cancel: "취소", "Cancel";
    install: "설치", "Install";
    update: "업데이트", "Update";
    reinstall: "다시 설치", "Reinstall";
    open: "웹 콘솔 열기", "Open web console";
    close: "닫기", "Close";
}
