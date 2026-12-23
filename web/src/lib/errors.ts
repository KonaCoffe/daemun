// The console's text for each server error reason (crates/daemun-core/src/reason.rs,
// docs/DESIGN.md §26). The server's own message stays English; this is what admins read.
// Keys are Korean source strings for t(); `{name}` placeholders come from the error's params.
import type { ErrorParams, Reason } from "../api";
import { t } from "../i18n/index.svelte";

const REASONS: Record<Reason, string> = {
  api_not_found: "없는 API 주소입니다.",
  user_not_found: "{name} 계정이 없습니다.",
  share_not_found: "{name} 공유 폴더가 없습니다.",
  agent_not_found: "{name} 에이전트가 없습니다.",
  admin_not_found: "{name} 관리자가 없습니다.",
  session_not_found: "{id} 세션이 없습니다. 이미 끊겼을 수 있습니다.",
  terminal_target_not_found: "터미널을 열 대상 {target}이(가) 없습니다.",
  user_exists: "{name} 계정이 이미 있습니다.",
  share_exists: "{name} 공유 폴더가 이미 있습니다.",
  admin_exists: "{name} 관리자가 이미 있습니다.",
  admins_exist: "이미 관리자가 있습니다. 페이지를 새로 고쳐 로그인하세요.",
  share_mounted: "{name} 공유 폴더를 {users} 계정이 쓰고 있습니다. 그 마운트를 먼저 빼거나 강제로 지우세요.",
  import_stale: "가져오는 동안 계정이나 공유 폴더가 바뀌었습니다. 파일을 다시 확인하세요.",
  not_listening: "서버가 포트를 열고 있지 않습니다.",
  port_in_use: "{port}번 포트는 다른 프로그램이 쓰고 있습니다.",
  port_reserved: "{port}번 포트는 쓸 수 없습니다. 시스템이 예약했거나 다른 프로그램이 독점하고 있습니다.",
  agent_offline: "{name} 에이전트가 연결돼 있지 않습니다.",
  bad_request: "요청 형식이 맞지 않습니다: {detail}",
  port_out_of_range: "포트는 1에서 65535 사이여야 합니다.",
  invalid_session_id: "{id}은(는) 세션 번호가 아닙니다.",
  invalid_user_name: "계정 이름은 1~32자의 영문 소문자, 숫자, '_', '-', '.'만 쓸 수 있습니다.",
  invalid_share_name: "공유 폴더 이름은 1~32자의 영문 소문자, 숫자, '_', '-', '.'만 쓸 수 있습니다.",
  password_too_short: "비밀번호는 {min}자 이상이어야 합니다.",
  password_too_simple: "비밀번호가 너무 단순합니다. 대문자, 소문자, 숫자, 그 밖의 글자 가운데 두 가지 이상을 섞고 같은 글자를 되풀이하지 마세요.",
  password_has_name: "비밀번호에 이름을 넣을 수 없습니다.",
  invalid_ssh_key: "쓸 수 없는 공개 키입니다: {detail}",
  duplicate_ssh_key: "같은 키가 두 번 있습니다: {fingerprint}",
  key_only_needs_key: "키로만 로그인하게 하려면 공개 키가 하나 이상 있어야 합니다.",
  firewall_remote: "{value}은(는) 방화벽에 쓸 수 있는 주소가 아닙니다. any 또는 주소, 대역(10.0.0.0/8), 범위(10.0.0.1-10.0.0.9)를 쉼표로 나눠 적으세요.",
  firewall_shuts_you_out: "그렇게 바꾸면 지금 접속한 주소 {peer}도 막힙니다. 이 주소가 들어가게 적으세요.",
  folder_missing: "{path} 폴더가 없습니다.",
  network_folder_missing: "{path} 폴더가 없습니다. 서비스는 네트워크 공유에 이 컴퓨터 계정(DOMAIN\\HOST$)으로 접근합니다.",
  invalid_mount_path: "마운트 경로 {path}이(가) 올바르지 않습니다.",
  mount_at_root: "'/'에는 마운트할 수 없습니다. 홈 폴더 자리입니다.",
  invalid_sub_path: "하위 경로 {sub}이(가) 올바르지 않습니다.",
  duplicate_mount: "{path}에 마운트가 두 개 있습니다.",
  mount_share_missing: "{share} 공유 폴더가 없습니다.",
  share_kind_fixed: "공유 폴더의 종류는 바꿀 수 없습니다. 새 공유 폴더를 추가하세요.",
  share_self_relay: "이 Daemun 서버 자신의 호스트 키입니다. 공유 폴더가 자기 자신을 중계할 수는 없습니다.",
  share_not_remote: "{name}은(는) 로컬 폴더입니다. 원격 공유 폴더만 연결합니다.",
  keep_at_least_one_day: "적어도 1일은 남겨야 합니다.",
  log_file_over_total: "로그 파일 하나의 크기는 전체 보관 크기보다 클 수 없습니다.",
  web_address: "{listen}은(는) 웹 관리가 쓸 수 있는 IP 주소와 포트가 아닙니다.",
  web_address_missing: "이 컴퓨터에는 {listen} 주소가 없습니다.",
  web_needs_tls: "{listen}은(는) 다른 컴퓨터에서 접속할 수 있는 주소입니다. 인증서를 지정하거나 HTTP를 허용하세요.",
  web_tls_pair: "인증서와 개인 키를 둘 다 지정하세요.",
  web_tls_files: "인증서나 개인 키를 쓸 수 없습니다: {detail}",
  web_port_is_sftp: "{port}번은 SFTP 포트입니다. 다른 포트를 입력하세요.",
  needs_server_right: "{what}에는 서버 관리 권한이 필요합니다. 서비스 계정만큼 넓은 권한이기 때문입니다(daemun admin set <이름> --server true).",
  wrong_password: "비밀번호가 맞지 않습니다. 5번 틀리면 10분 동안 막힙니다.",
  setup_code_wrong: "설정 코드가 맞지 않거나 만료됐습니다. 서버에서 daemun admin setup-code로 새 코드를 만드세요.",
  own_rights: "자기 자신을 지우거나 자기 권한을 뺄 수 없습니다. 다른 서버 관리자에게 맡기세요.",
  web_terminal_off: "웹 터미널이 꺼져 있습니다. 설정에서 켤 수 있습니다.",
  csrf_mismatch: "요청 확인 값이 맞지 않습니다. 페이지를 새로 고치세요.",
  terminal_not_allowed: "이 관리자는 터미널을 열 수 없습니다(daemun admin set <이름> --terminal true).",
  terminal_cross_origin: "터미널은 관리 콘솔 안에서만 열 수 있습니다.",
  admin_name_is_account: "SFTP 계정 중에도 {admin}이(가) 있습니다. 에이전트 셸은 어떤 계정과도 이름이 겹치지 않는 관리자로 여세요.",
  agent_no_shell: "{name} 에이전트는 셸을 허용하지 않습니다(--shell로 등록하세요).",
};

/** `needs_server_right` names what needed it. */
const PRIVILEGES: Record<string, string> = {
  home_folder: "계정의 홈 폴더 정하기",
  shell: "계정에 셸 주기",
  agents: "계정이 에이전트에 닿게 하기",
  wide_account: "셸이나 에이전트가 있는 계정의 비밀번호와 키 바꾸기, 켜기",
  share_folder: "이 서버의 폴더 공유하기",
  audit_prune: "감사 기록 정리하기",
  retention: "로그 보관 기간 바꾸기",
  web_access: "웹 관리 접속 설정 바꾸기",
  web_terminal: "웹 터미널 켜고 끄기",
  administrators: "관리자 관리",
  firewall: "접속을 허용할 주소 바꾸기",
  agent_update: "에이전트 업데이트",
};

/** The reason in the console's language, or null for a reason this console does not know. */
export function reasonText(reason: string, params: ErrorParams): string | null {
  const source = REASONS[reason as Reason];
  if (!source) return null;
  const values = { ...params };
  if (typeof values.what === "string" && PRIVILEGES[values.what]) values.what = t(PRIVILEGES[values.what]);
  return t(source, values);
}
