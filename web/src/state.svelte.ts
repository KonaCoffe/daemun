// App-wide state: session, server status, live sessions and the SSE feed.

import {
  api,
  ApiError,
  handleUnauthorized,
  setCsrf,
  type Event,
  type PortStep,
  type SessionInfo,
  type SessionState,
  type ShareHealth,
  type Status,
} from "./api";

export const app = $state({
  /** null until the first /auth/session answer. */
  admin: null as string | null,
  /** Whether this admin is a server administrator. */
  server: false,
  /** Whether this admin may open the web terminal now. */
  terminal: false,
  adminsExist: true,
  ready: false,
  offline: false,
  status: null as Status | null,
  sessions: [] as SessionInfo[],
  /** Rejected logins seen since this page opened (newest first). */
  loginFailures: [] as { user: string; peer: string; at: number; count: number }[],
  /** Bumped when the account list changed elsewhere, so the users page refetches. */
  usersVersion: 0,
  /** Bumped when the shared folders changed elsewhere. */
  sharesVersion: 0,
  /** Bumped when an agent came, went or changed. */
  agentsVersion: 0,
  /** Bumped when the feed missed events, so pages refetch. */
  resync: 0,
  /** Remote share states as they change, by lower-case share name. */
  shareHealth: {} as Record<string, ShareHealth>,
});

type StepListener = (e: { port: number; step: PortStep; ok: boolean; message: string | null }) => void;
const stepListeners = new Set<StepListener>();

/** Port-change steps as they arrive over SSE. Returns an unsubscribe function. */
export function onPortStep(fn: StepListener): () => void {
  stepListeners.add(fn);
  return () => stepListeners.delete(fn);
}

let feed: EventSource | null = null;
let statusTimer: ReturnType<typeof setInterval> | undefined;
let offlineTimer: ReturnType<typeof setInterval> | undefined;

handleUnauthorized(() => {
  void loadSession();
});

export async function loadSession() {
  try {
    const s = await api.session();
    setOffline(false);
    applySession(s);
  } catch (e) {
    if (e instanceof ApiError && e.code === "network") setOffline(true);
  } finally {
    app.ready = true;
  }
}

export function applySession({ admin, csrf, admins_exist, server, terminal }: SessionState) {
  setCsrf(csrf);
  app.adminsExist = admins_exist;
  app.server = !!admin && server;
  app.terminal = !!admin && terminal;
  const was = app.admin;
  app.admin = admin;
  if (admin && !was) start();
  if (!admin && was) stop();
}

export async function logout() {
  try {
    await api.logout();
  } catch {
    // already gone: fall through to the login screen anyway
  }
  applySession({ admin: null, csrf: null, admins_exist: true, server: false, terminal: false });
}

export async function refreshStatus() {
  try {
    app.status = await api.status();
    app.sessions = await api.sessions();
  } catch (e) {
    if (e instanceof ApiError && e.code === "network") setOffline(true);
  }
}

function start() {
  void refreshStatus();
  statusTimer = setInterval(refreshStatus, 30_000);
  openFeed();
}

function stop() {
  clearInterval(statusTimer);
  feed?.close();
  feed = null;
  app.status = null;
  app.sessions = [];
}

function openFeed() {
  feed?.close();
  feed = new EventSource("/api/v1/events");
  feed.onmessage = (m) => handle(JSON.parse(m.data) as Event);
  feed.addEventListener("resync", () => {
    app.shareHealth = {};
    app.resync++;
    void refreshStatus();
  });
  feed.onerror = () => {
    // EventSource retries on its own; a 401 or a dead server will not recover that way.
    if (feed?.readyState === EventSource.CLOSED) {
      feed = null;
      void loadSession().then(() => {
        if (app.admin && !app.offline) openFeed();
      });
    }
  };
}

function handle(e: Event) {
  const s = app.status;
  switch (e.type) {
    case "session_opened":
      app.sessions = [...app.sessions.filter((x) => x.id !== e.session.id), e.session];
      if (s) s.sessions = app.sessions.length;
      break;
    case "session_closed":
      app.sessions = app.sessions.filter((x) => x.id !== e.id);
      if (s) s.sessions = app.sessions.length;
      break;
    case "login_failed": {
      const hit = app.loginFailures.find((f) => f.peer === e.peer && f.user === e.user);
      const rest = app.loginFailures.filter((f) => f !== hit);
      app.loginFailures = [
        { user: e.user, peer: e.peer, at: Date.now(), count: (hit?.count ?? 0) + 1 },
        ...rest,
      ].slice(0, 8);
      break;
    }
    case "port_step":
      for (const fn of stepListeners) fn(e);
      break;
    case "port_changed":
      if (s) s.port = e.port;
      void refreshStatus();
      break;
    case "gate_changed":
      if (s) s.gate_open = e.open;
      break;
    case "users_changed":
      app.usersVersion++;
      break;
    case "shares_changed":
      // Changed settings start a new connection pool: the listing has its state now.
      app.shareHealth = {};
      app.sharesVersion++;
      break;
    case "agent_health":
    case "agent_removed":
      app.agentsVersion++;
      break;
    case "share_health":
      app.shareHealth[e.name.toLowerCase()] = e.health;
      break;
  }
}

function setOffline(off: boolean) {
  if (off === app.offline) return;
  app.offline = off;
  clearInterval(offlineTimer);
  if (off) {
    feed?.close();
    feed = null;
    offlineTimer = setInterval(retry, 5_000);
  }
}

/** Tries the server again now; used by the offline screen and its 5-second timer. */
export async function retry() {
  await loadSession();
  if (!app.offline && app.admin) {
    void refreshStatus();
    if (!feed) openFeed();
  }
}
