// Mirrors crates/daemun-core/src/api.rs field for field; change both together.

import { t } from "./i18n/index.svelte";
import { reasonText } from "./lib/errors";

export type RunMode = "foreground" | "service";

export type FirewallState =
  | { state: "unmanaged" }
  | { state: "in_sync"; rule: string }
  | { state: "out_of_sync"; reason: string }
  | { state: "overridden_by_policy" }
  | { state: "no_permission" };

export interface Status {
  version: string;
  listen_addr: string;
  port: number;
  /** False while the gate is closed: no new connections, running sessions continue. */
  gate_open: boolean;
  sessions: number;
  uptime_secs: number;
  host_key_fingerprint: string;
  firewall: FirewallState;
  /** Who the rule lets in; missing from servers before 0.2.0. */
  firewall_remote?: string;
  run_mode: RunMode;
  /** Outcome of the most recent self-update or rollback; null when none has run. */
  last_update?: LastUpdate | null;
  /** What the server runs on; missing from servers that ran on Windows only. */
  platform?: Platform;
  /** Inside a Docker or Podman container. */
  container?: boolean;
  /** The server's data folder. */
  data_dir?: string;
}

export type Platform = "windows" | "linux" | "macos" | "unix";

/** `audit`: who did what. `server`: everything the server logged. */
export type LogKind = "audit" | "server";

export interface LogUsage {
  files: number;
  bytes: number;
  /** Oldest day kept, YYYY-MM-DD (UTC). */
  oldest: string | null;
  /** Days the hourly cleanup keeps; 0 keeps everything. */
  keep_days: number;
  /** MB the hourly cleanup keeps in all, oldest days first; 0 for no limit. */
  max_mb: number;
}

export interface LogStorage {
  audit: LogUsage;
  server: LogUsage;
}

/** How the console is reached: `[web]` in config.toml. */
export interface WebAccess {
  /** IP:port */
  listen: string;
  /** PEM files on the server; both or neither. */
  tls_cert: string | null;
  tls_key: string | null;
  /** Plain HTTP beyond loopback. */
  allow_http: boolean;
}

/** `[retention]` in config.toml; 0 means no limit. */
export interface Retention {
  audit_days: number;
  audit_max_mb: number;
  log_days: number;
  log_max_mb: number;
  log_file_max_mb: number;
}

export interface PruneResult {
  files: number;
  bytes: number;
}

export type UpdatePhase = "prepared" | "stopped" | "swapped" | "started" | "verified" | "rolled-back" | "failed";

export interface LastUpdate {
  kind: "update" | "rollback";
  from: string;
  to: string;
  phase: UpdatePhase;
  error: string | null;
  finished_unix: number | null;
}

/** Letters of "rwdm": read, write, delete/rename, mkdir. */
export type Perm = string;

/** "10GB", "512MB", or a plain byte count; 1024-based. */
export type ByteSize = string | number;

/** A shared folder placed in a user's tree. */
export interface Mount {
  path: string;
  share: string;
  sub?: string | null;
  perm: Perm;
}

export interface UserInfo {
  name: string;
  home: string;
  perm: Perm;
  enabled: boolean;
  /** May open a shell or run commands over SSH, as the service's account. */
  shell: boolean;
  /** Limit for the home, if any. */
  quota: ByteSize | null;
  /** Bytes used in the home; known only when it has a limit. */
  used: number | null;
  mounts: Mount[];
  /** Agents it may reach with `ssh -J`: names or patterns. */
  agents: string[];
  keys: SshKeyInfo[];
  /** Only a key logs in, the password does not. */
  key_only: boolean;
}

export interface SshKeyInfo {
  /** The authorized_keys line. */
  line: string;
  fingerprint: string;
}

/** A web console administrator. */
export interface AdminInfo {
  name: string;
  server: boolean;
  terminal: boolean;
}

export interface AdminPatch {
  password?: string;
  server?: boolean;
  terminal?: boolean;
}

/** What is left out stays. */
export interface FirewallPatch {
  /** false also removes Daemun's rule. */
  manage?: boolean;
  remote?: string;
}

export interface AgentInfo {
  name: string;
  /** Its keys are registered; before that only the token logs in. */
  enrolled: boolean;
  online: boolean;
  peer: string | null;
  connected_unix: number | null;
  last_seen_unix: number | null;
  version: string | null;
  shell: boolean;
  exports: { name: string; perm: Perm }[];
  host_key: string | null;
  /** While a token is outstanding: when it expires. */
  enroll_expires_unix: number | null;
}

export interface AgentToken {
  name: string;
  token: string;
  expires_unix: number;
  /** The command line for the agent's server. */
  command: string;
}

export interface AgentUpdateResult {
  name: string;
  version: string | null;
  ok: boolean;
  message: string;
}

export interface NewUser {
  name: string;
  password: string;
  home: string;
  perm: Perm;
  shell?: boolean;
  quota?: ByteSize | null;
  mounts?: Mount[];
  agents?: string[];
  keys?: string[];
  key_only?: boolean;
}

export type ImportMode = "merge" | "replace";

export interface RowError {
  /** Line in the file, the header being line 1. */
  line: number;
  message: string;
}

export interface MountChange {
  user: string;
  added: Mount[];
  changed: Mount[];
  removed: Mount[];
}

export interface ImportReport {
  encoding: string;
  rows: number;
  errors: RowError[];
  changes: MountChange[];
  applied: boolean;
}

export interface UserPatch {
  password?: string | null;
  home?: string | null;
  perm?: Perm | null;
  enabled?: boolean | null;
  shell?: boolean | null;
  /** New home limit; "0" removes it. */
  quota?: ByteSize | null;
  agents?: string[] | null;
  /** Replaces the public keys. */
  keys?: string[] | null;
  key_only?: boolean | null;
}

/** A remote option's value, as the server stores it (only non-default options are listed). */
export type OptValue = string | number | boolean | string[];

export type ShareKind =
  | { kind: "local"; path: string }
  | ({ kind: "ftp"; host: string; user?: string; [opt: string]: OptValue | undefined })
  | ({ kind: "sftp"; host: string; user: string; host_key?: string; [opt: string]: OptValue | undefined })
  | ({ kind: "agent"; agent: string; export: string; [opt: string]: OptValue | undefined });

/** Passwords and keys on their way to the server; never sent back. */
export interface ShareSecrets {
  password?: string;
  /** The text of an OpenSSH private key file. */
  key?: string;
  key_passphrase?: string;
}

export type ShareInfo = ShareKind & {
  name: string;
  quota: ByteSize | null;
  /** Bytes used; known only when the share has a limit. */
  used: number | null;
  allow_symlink_create: boolean;
  /** Accounts that mount it. */
  mounted_by: string[];
  /** A password is saved (remote shares). */
  has_password: boolean;
  /** A private key is saved (SFTP shares). */
  has_key: boolean;
  /** Connection state of a remote share; null for a local one. */
  health: ShareHealth | null;
};

export type HealthState = "idle" | "connected" | "connecting" | "failed" | "needs_trust" | "disabled";

/** Where a remote share's connection stands (DESIGN §20.1). Times are Unix seconds. */
export interface ShareHealth {
  state: HealthState;
  error: string | null;
  since_unix: number | null;
  next_try_unix: number | null;
  checked_unix: number | null;
}

export type NewShare = ShareKind & {
  name: string;
  quota?: ByteSize | null;
  allow_symlink_create?: boolean;
  secrets?: ShareSecrets;
};

export interface SharePatch {
  kind?: ShareKind | null;
  /** Remote option changes; "" restores an option's default. */
  opts?: Record<string, OptValue> | null;
  secrets?: ShareSecrets;
  /** New limit; "0" removes it. */
  quota?: ByteSize | null;
  allow_symlink_create?: boolean | null;
}

export interface ShareTestReport {
  ok: boolean;
  steps: { step: string; ok: boolean; message: string | null }[];
  /** The host key an SFTP server offered, to trust it. */
  host_key?: string;
  /** SHA-256 of the certificate an FTPS server offered, when it was refused. */
  certificate?: string;
}

export interface SessionInfo {
  id: number;
  user: string;
  peer: string;
  started_unix: number;
  /** Bytes the client downloaded. */
  bytes_sent: number;
  /** Bytes the client uploaded. */
  bytes_received: number;
}

export type PortStep = "bind_new" | "firewall_both" | "self_check" | "stop_old" | "firewall_new";

export const PORT_STEPS: PortStep[] = ["bind_new", "firewall_both", "self_check", "stop_old", "firewall_new"];

export interface AuditQuery {
  from_unix?: number | null;
  to_unix?: number | null;
  user?: string | null;
  action?: string | null;
  /** 0 = server default. */
  limit?: number;
}

export interface AuditEntry {
  time_unix: number;
  action: string;
  user: string | null;
  peer: string | null;
  target: string | null;
  ok: boolean;
  detail: string | null;
}

export type Event =
  | { type: "session_opened"; session: SessionInfo }
  | { type: "session_closed"; id: number }
  | { type: "login_failed"; user: string; peer: string }
  | { type: "port_step"; port: number; step: PortStep; ok: boolean; message: string | null }
  | { type: "port_changed"; port: number }
  | { type: "gate_changed"; open: boolean }
  | { type: "users_changed" }
  | { type: "shares_changed" }
  | { type: "share_health"; name: string; health: ShareHealth }
  | { type: "agent_health"; agent: AgentInfo }
  | { type: "agent_removed"; name: string };

/** One line of the live log (DESIGN §21). */
export interface LogLine {
  seq: number;
  time_ms: number;
  level: "ERROR" | "WARN" | "INFO" | "DEBUG" | "TRACE";
  target: string;
  message: string;
  fields: Record<string, string>;
}

export interface LogFilter {
  level?: string;
  share?: string;
  user?: string;
  text?: string;
}

export interface LogLevelInfo {
  spec: string;
  base: string;
  until_unix: number | null;
  changeable: boolean;
}

export type AdminErrorCode = "not_found" | "conflict" | "invalid" | "forbidden" | "not_implemented" | "internal";

/** Why a request failed (crates/daemun-core/src/reason.rs); new codes may come from newer servers. */
export type Reason =
  | "api_not_found"
  | "user_not_found"
  | "share_not_found"
  | "agent_not_found"
  | "session_not_found"
  | "admin_not_found"
  | "terminal_target_not_found"
  | "user_exists"
  | "share_exists"
  | "admin_exists"
  | "admins_exist"
  | "share_mounted"
  | "import_stale"
  | "not_listening"
  | "port_in_use"
  | "port_reserved"
  | "agent_offline"
  | "bad_request"
  | "port_out_of_range"
  | "invalid_session_id"
  | "invalid_user_name"
  | "invalid_share_name"
  | "password_too_short"
  | "password_too_simple"
  | "password_has_name"
  | "invalid_ssh_key"
  | "duplicate_ssh_key"
  | "key_only_needs_key"
  | "firewall_remote"
  | "firewall_shuts_you_out"
  | "folder_missing"
  | "network_folder_missing"
  | "invalid_mount_path"
  | "mount_at_root"
  | "invalid_sub_path"
  | "duplicate_mount"
  | "mount_share_missing"
  | "share_kind_fixed"
  | "share_self_relay"
  | "share_not_remote"
  | "keep_at_least_one_day"
  | "log_file_over_total"
  | "web_address"
  | "web_address_missing"
  | "web_needs_tls"
  | "web_tls_pair"
  | "web_tls_files"
  | "web_port_is_sftp"
  | "needs_server_right"
  | "wrong_password"
  | "setup_code_wrong"
  | "own_rights"
  | "web_terminal_off"
  | "csrf_mismatch"
  | "terminal_not_allowed"
  | "terminal_cross_origin"
  | "admin_name_is_account"
  | "agent_no_shell";

export type ErrorParams = Record<string, string | number>;

/** `message` is English, for logs and the CLI; the console shows `reason` in its own language. */
export interface AdminError {
  code: AdminErrorCode;
  message: string;
  reason?: Reason;
  params?: ErrorParams;
}

// ---- web-only (crates/daemun-web), not in api.rs ----

/** `GET /api/v1/auth/session`, and the body of a successful login. */
export interface SessionState {
  admins_exist: boolean;
  admin: string | null;
  csrf: string | null;
  /** A server administrator (`daemun admin set <name> --server true`). */
  server: boolean;
  /** May open the web terminal now: the right, and the terminal turned on. */
  terminal: boolean;
}

/** Where a web terminal can open (`GET /api/v1/terminal/targets`). */
export interface TerminalTarget {
  /** "server" is the Daemun server itself; an agent is "agent:<name>". */
  id: string;
  kind: "server" | "agent";
  /** The agent's name (agents only). */
  name?: string;
}

/** Errors only the web layer returns, in the same `{code, message}` shape. */
export type WebErrorCode = "unauthorized" | "too_many_attempts";

// ---- client ----

export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: AdminErrorCode | WebErrorCode | "network",
    message: string,
    readonly reason?: string,
    readonly params?: ErrorParams,
  ) {
    super(message);
  }
}

let csrf: string | null = null;
let onUnauthorized: () => void = () => {};

export function setCsrf(token: string | null) {
  csrf = token;
}

/** Called when a request comes back 401: the session expired or was revoked. */
export function handleUnauthorized(fn: () => void) {
  onUnauthorized = fn;
}

/** A body sent as it is instead of as JSON, e.g. an uploaded file. */
class RawBody {
  constructor(
    readonly data: Blob,
    readonly type: string,
  ) {}
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = { Accept: "application/json" };
  if (body instanceof RawBody) headers["Content-Type"] = body.type;
  else if (body !== undefined) headers["Content-Type"] = "application/json";
  if (method !== "GET" && csrf) headers["X-Daemun-CSRF"] = csrf;
  let res: Response;
  try {
    res = await fetch("/api/v1" + path, {
      method,
      headers,
      body: body === undefined ? undefined : body instanceof RawBody ? body.data : JSON.stringify(body),
      credentials: "same-origin",
    });
  } catch (e) {
    throw new ApiError(0, "network", String(e));
  }
  if (res.ok) {
    const text = await res.text();
    return (text ? JSON.parse(text) : undefined) as T;
  }
  let err: { code?: string; message?: string; reason?: string; params?: ErrorParams } = {};
  try {
    err = await res.json();
  } catch {
    // not JSON: a proxy or the dev server answered
  }
  const code = (err.code ?? (res.status >= 500 ? "internal" : "invalid")) as ApiError["code"];
  if (res.status === 401 && path !== "/auth/login" && path !== "/auth/setup") onUnauthorized();
  throw new ApiError(res.status, code, err.message ?? res.statusText, err.reason, err.params);
}

export const api = {
  session: () => request<SessionState>("GET", "/auth/session"),
  login: (name: string, password: string) => request<SessionState>("POST", "/auth/login", { name, password }),
  /** The first administrator, with the code of `daemun admin setup-code`. */
  setup: (code: string, name: string, password: string) =>
    request<SessionState>("POST", "/auth/setup", { code, name, password }),
  /** One's own; the answer is a new session. */
  changePassword: (current: string, password: string) =>
    request<SessionState>("POST", "/auth/password", { current, password }),
  logout: () => request<void>("POST", "/auth/logout"),
  status: () => request<Status>("GET", "/status"),
  changePort: (port: number, firewall = true) => request<Status>("PUT", "/port", { port, firewall }),
  syncFirewall: () => request<FirewallState>("POST", "/firewall/sync"),
  setFirewall: (p: FirewallPatch) => request<Status>("PUT", "/firewall", p),
  // `confirm` is the password of the administrator making the change.
  admins: () => request<AdminInfo[]>("GET", "/admins"),
  addAdmin: (a: { name: string; password: string; server: boolean; terminal: boolean }, confirm: string) =>
    request<void>("POST", "/admins", { ...a, confirm }),
  updateAdmin: (name: string, patch: AdminPatch, confirm: string) =>
    request<void>("PATCH", "/admins/" + encodeURIComponent(name), { ...patch, confirm }),
  removeAdmin: (name: string, confirm: string) =>
    request<void>("DELETE", "/admins/" + encodeURIComponent(name), { confirm }),
  webTerminal: () => request<{ on: boolean }>("GET", "/web/terminal"),
  setWebTerminal: (on: boolean, confirm: string) => request<{ on: boolean }>("PUT", "/web/terminal", { on, confirm }),
  agents: () => request<AgentInfo[]>("GET", "/agents"),
  addAgent: (name: string, address: string | null) => request<AgentToken>("POST", "/agents", { name, address }),
  rekeyAgent: (name: string, address: string | null) =>
    request<AgentToken>("POST", "/agents/" + encodeURIComponent(name) + "/rekey", { address }),
  removeAgent: (name: string) => request<void>("DELETE", "/agents/" + encodeURIComponent(name)),
  /** `exe`: a daemun-agent.exe on the Daemun server; no names for every enrolled agent. */
  updateAgents: (u: { names: string[]; exe: string; sha256: string | null; allow_downgrade: boolean }) =>
    request<AgentUpdateResult[]>("POST", "/agent-update", u),
  setGate: (open: boolean) => request<Status>("PUT", "/gate", { open }),
  users: () => request<UserInfo[]>("GET", "/users"),
  addUser: (u: NewUser) => request<void>("POST", "/users", u),
  updateUser: (name: string, patch: UserPatch) =>
    request<void>("PATCH", "/users/" + encodeURIComponent(name), patch),
  removeUser: (name: string) => request<void>("DELETE", "/users/" + encodeURIComponent(name)),
  setMounts: (name: string, mounts: Mount[]) =>
    request<void>("PUT", "/users/" + encodeURIComponent(name) + "/mounts", mounts),
  /** Checks (`dryRun`) or applies a CSV of account mounts; the server works out the encoding. */
  importMounts: (file: Blob, mode: ImportMode, dryRun: boolean) =>
    request<ImportReport>("POST", `/mounts/import?mode=${mode}&dry_run=${dryRun}`, new RawBody(file, "text/csv")),
  exportMountsUrl: (user?: string) => "/api/v1/mounts/export" + (user ? "?user=" + encodeURIComponent(user) : ""),
  shares: () => request<ShareInfo[]>("GET", "/shares"),
  addShare: (s: NewShare) => request<void>("POST", "/shares", s),
  updateShare: (name: string, patch: SharePatch) =>
    request<void>("PATCH", "/shares/" + encodeURIComponent(name), patch),
  removeShare: (name: string, force = false) =>
    request<void>("DELETE", "/shares/" + encodeURIComponent(name) + (force ? "?force=true" : "")),
  logStreamUrl: (f: LogFilter) => {
    const q = new URLSearchParams();
    for (const [k, v] of Object.entries(f)) if (v) q.set(k, v);
    return "/api/v1/logs/stream" + (q.size ? "?" + q : "");
  },
  logLevel: () => request<LogLevelInfo>("GET", "/logs/level"),
  logStorage: () => request<LogStorage>("GET", "/logs/storage"),
  web: () => request<WebAccess>("GET", "/web"),
  /** Answers over the old address, then the console is at the new one. */
  setWeb: (w: WebAccess) => request<WebAccess>("PUT", "/web", w),
  retention: () => request<Retention>("GET", "/logs/retention"),
  setRetention: (r: Retention) => request<Retention>("PUT", "/logs/retention", r),
  pruneLogs: (kind: LogKind, keep_days: number) => request<PruneResult>("POST", "/logs/prune", { kind, keep_days }),
  terminalTargets: () => request<TerminalTarget[]>("GET", "/terminal/targets"),
  /** The terminal's WebSocket address; the session cookie and Origin go with it. */
  terminalUrl: (target: string, cols: number, rows: number) => {
    const scheme = location.protocol === "https:" ? "wss:" : "ws:";
    const q = new URLSearchParams({ target, cols: String(cols), rows: String(rows) });
    return `${scheme}//${location.host}/api/v1/terminal?${q}`;
  },
  setLogLevel: (spec: string | null, minutes: number | null) =>
    request<LogLevelInfo>("PUT", "/logs/level", { spec, minutes }),
  reconnectShare: (name: string) =>
    request<ShareHealth>("POST", "/shares/" + encodeURIComponent(name) + "/reconnect"),
  testShare: (name: string) => request<ShareTestReport>("POST", "/shares/" + encodeURIComponent(name) + "/test"),
  /** `host_key`: the SFTP host key or FTPS certificate fingerprint the test showed. */
  trustShare: (name: string, host_key: string) =>
    request<void>("POST", "/shares/" + encodeURIComponent(name) + "/trust", { host_key }),
  quotaRescan: () => request<void>("POST", "/quota/rescan"),
  sessions: () => request<SessionInfo[]>("GET", "/sessions"),
  kickSession: (id: number) => request<void>("DELETE", "/sessions/" + id),
  audit: (q: { from?: number; to?: number; user?: string; action?: string; limit?: number }) => {
    const params = new URLSearchParams();
    for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== "") params.set(k, String(v));
    return request<AuditEntry[]>("GET", "/audit?" + params);
  },
};

/** What went wrong, in the console's language (DESIGN §26). */
export function describeError(e: unknown): string {
  if (!(e instanceof ApiError)) return t("알 수 없는 오류가 났습니다: {error}", { error: String(e) });
  const known = e.reason ? reasonText(e.reason, e.params ?? {}) : null;
  if (known) return known;
  const lead: Record<ApiError["code"], string> = {
    not_found: "찾을 수 없습니다.",
    conflict: "이미 있거나 다른 작업과 겹칩니다.",
    invalid: "입력한 값을 확인하세요.",
    forbidden: "이 작업은 허용되지 않습니다.",
    not_implemented: "이 기능은 아직 서버에 들어 있지 않습니다.",
    internal: "서버에서 오류가 났습니다.",
    unauthorized: "로그인이 필요합니다.",
    too_many_attempts: "로그인 실패가 너무 많습니다. 10분 뒤에 다시 시도하세요.",
    network: "서버에 연결할 수 없습니다.",
  };
  // No reason this console knows: the kind in our language, the server's English as detail.
  return `${t(lead[e.code] ?? "오류가 났습니다.")} (${e.message})`;
}
