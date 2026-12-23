use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use daemun_core::agents::{EnrollRequest, FORWARD_ADDRESS, Hello, SERVICE_IDENTITY, USER_PREFIX};
use daemun_core::api::Event;
use daemun_core::users::{User, log_name};
use russh::keys::{HashAlg, PublicKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};

use crate::State;
use crate::read_ahead::ReadAhead;
use crate::sessions::SessionEntry;
use crate::sftp::SftpHandler;
use crate::shell::{self, PtySize};

/// daemun-agent's answer to a command from Daemun itself (`@daemun`, §18.7): the text to
/// send back, or why it failed. Such commands never reach a shell.
pub type ServiceExec = Arc<
    dyn Fn(String) -> std::pin::Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

pub struct SshHandler {
    state: Arc<State>,
    peer: SocketAddr,
    user: Option<User>,
    /// How the account logged in, for the audit log.
    login_with: String,
    /// Wrong passwords on this connection.
    wrong: usize,
    /// Set once authenticated; removed from the registry when the connection drops.
    entry: Option<Arc<SessionEntry>>,
    channels: HashMap<ChannelId, Channel<Msg>>,
    /// Terminal sizes from `pty-req`, for channels that have not started yet.
    ptys: HashMap<ChannelId, PtySize>,
    /// Channels running a shell or command: client EOF only ends the input.
    processes: HashSet<ChannelId>,
    /// Channels serving SFTP, which end with an exit status as OpenSSH's do.
    sftp: HashSet<ChannelId>,
    /// Set when an agent logged in (`agent:<name>`, §18.3) instead of an account.
    agent: Option<AgentLogin>,
    /// daemun-agent's inner server on a tunnel channel: the one name Daemun vouched for,
    /// which logs in with `none` (§18.5).
    tunneled: Option<String>,
    /// For `exec` by the service identity on a tunnel.
    service_exec: Option<ServiceExec>,
    /// Set once the client has logged in, for the login timeout (`run_connection`).
    logged_in: Option<Arc<AtomicBool>>,
}

/// An agent's connection. It may report (`hello`) or enroll, and offer its tunnel; nothing
/// else (no SFTP, shell or forwarding).
struct AgentLogin {
    name: String,
    /// Logged in with the enrollment token (its secret), not the identity key.
    token: Option<String>,
    /// Its tunnel registration, once it asked for `tcpip-forward`.
    conn: Option<u64>,
    /// The identity key it logged in with. Checked again before the tunnel is attached: a
    /// connection made with a key that was since replaced (rekey) or removed must not get
    /// the tunnel by asking for it later.
    key: Option<PublicKey>,
}

impl AgentLogin {
    fn key_still_current(&self, state: &State) -> bool {
        self.key
            .as_ref()
            .is_some_and(|k| state.agents.identity_matches(&self.name, k))
    }
}

impl Drop for SshHandler {
    fn drop(&mut self) {
        if let Some(AgentLogin {
            name,
            conn: Some(conn),
            ..
        }) = &self.agent
        {
            self.state.agents.detach(name, *conn, self.peer);
        }
        if let Some(entry) = self.entry.take() {
            self.state.sessions.unregister(entry.id);
            self.state.emit(Event::SessionClosed { id: entry.id });
            tracing::info!(target: "audit", user = %entry.user, peer = %entry.peer, op = "logout", path = "");
        }
    }
}

impl SshHandler {
    pub fn new(state: Arc<State>, peer: SocketAddr) -> Self {
        Self {
            state,
            peer,
            user: None,
            login_with: String::new(),
            wrong: 0,
            entry: None,
            channels: HashMap::new(),
            ptys: HashMap::new(),
            processes: HashSet::new(),
            sftp: HashSet::new(),
            agent: None,
            tunneled: None,
            service_exec: None,
            logged_in: None,
        }
    }

    /// `flag` is set when the client logs in.
    pub fn on_login(mut self, flag: Arc<AtomicBool>) -> Self {
        self.logged_in = Some(flag);
        self
    }

    /// For daemun-agent: a handler on a tunnel channel that lets in `identity` (the
    /// channel's originator, said by the Daemun the agent enrolled with) and nobody else.
    /// `state` must hold an account of that name.
    pub fn tunneled(state: Arc<State>, peer: SocketAddr, identity: String) -> Self {
        let mut h = Self::new(state, peer);
        h.tunneled = Some(identity);
        h
    }

    /// Commands that the service identity runs (`exec` as `@daemun`) go to `f`.
    pub fn with_service_exec(mut self, f: ServiceExec) -> Self {
        self.service_exec = Some(f);
        self
    }

    /// `exec` by Daemun on a tunnel: answered by the agent, never run as a command.
    fn service_command(
        &mut self,
        id: ChannelId,
        command: String,
        session: &mut Session,
    ) -> anyhow::Result<()> {
        let (Some(f), Some(channel)) = (self.service_exec.clone(), self.channels.remove(&id))
        else {
            session.channel_failure(id)?;
            return Ok(());
        };
        session.channel_success(id)?;
        tokio::spawn(async move {
            let (code, out) = match f(command).await {
                Ok(out) => (0, out),
                Err(e) => (1, e),
            };
            let _ = if code == 0 {
                channel.data(out.as_bytes()).await
            } else {
                channel.extended_data(1, out.as_bytes()).await
            };
            let _ = channel.exit_status(code).await;
            let _ = channel.eof().await;
            let _ = channel.close().await;
        });
        Ok(())
    }

    /// The agent name in `agent:<name>`, if `user` is one.
    fn agent_name(user: &str) -> Option<&str> {
        user.strip_prefix(USER_PREFIX).filter(|n| !n.is_empty())
    }

    fn agent_key_ok(&self, user: &str, key: &PublicKey) -> bool {
        Self::agent_name(user).is_some_and(|n| self.state.agents.identity_matches(n, key))
    }

    /// `exec` on an agent connection: `hello <json>`, or `enroll <json>` with the token.
    /// Nothing is ever run.
    fn agent_exec(
        &mut self,
        id: ChannelId,
        command: &str,
        session: &mut Session,
    ) -> anyhow::Result<()> {
        let Some(agent) = &self.agent else {
            return Ok(());
        };
        let (verb, body) = command.split_once(' ').unwrap_or((command, ""));
        let result = match (verb, &agent.token) {
            ("enroll", Some(secret)) => serde_json::from_str::<EnrollRequest>(body)
                .map_err(anyhow::Error::from)
                .and_then(|req| self.state.agents.enroll(&agent.name, secret, &req)),
            ("hello", None) if !agent.key_still_current(&self.state) => Err(anyhow::anyhow!(
                "the key this connection logged in with was replaced"
            )),
            ("hello", None) => serde_json::from_str::<Hello>(body)
                .map_err(anyhow::Error::from)
                .and_then(|h| self.state.agents.hello(&agent.name, &h)),
            _ => Err(anyhow::anyhow!("not allowed on an agent connection")),
        };
        let user = format!("{USER_PREFIX}{}", agent.name);
        match &result {
            Ok(()) if verb == "enroll" => {
                tracing::info!(target: "audit", user = %user, peer = %self.peer, op = "agent-enroll", path = "");
            }
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(target: "audit", user = %user, peer = %self.peer, op = "agent-denied", path = %format!("{verb}: {e:#}"));
            }
        }
        session.channel_success(id)?;
        if let Err(e) = &result {
            session.extended_data(id, 1, format!("daemun: {e:#}\n").into_bytes())?;
        }
        session.exit_status_request(id, if result.is_ok() { 0 } else { 1 })?;
        session.eof(id)?;
        session.close(id)?;
        Ok(())
    }

    /// Starts a shell (`command` none) or a command on `id` if the account may.
    fn start_process(
        &mut self,
        id: ChannelId,
        command: Option<String>,
        session: &mut Session,
    ) -> Result<(), anyhow::Error> {
        // The right is read now, not at login: taking it away applies to new channels at once.
        let user = self
            .user
            .as_ref()
            .and_then(|u| self.state.users().get(&u.name).cloned());
        let Some(user) = user.filter(|u| u.shell && u.enabled) else {
            if let Some(u) = &self.user {
                tracing::warn!(target: "audit", user = %u.name, peer = %self.peer, op = "shell-denied", path = command.as_deref().unwrap_or(""));
            }
            session.channel_failure(id)?;
            return Ok(());
        };
        let Some(channel) = self.channels.remove(&id) else {
            session.channel_failure(id)?;
            return Ok(());
        };
        let op = if command.is_some() { "exec" } else { "shell" };
        tracing::info!(target: "audit", user = %user.name, peer = %self.peer, op, path = command.as_deref().unwrap_or(""));
        session.channel_success(id)?;
        self.processes.insert(id);
        let spec = shell::Spec {
            command,
            pty: self.ptys.remove(&id),
            home: user.home.clone(),
            user: user.name.clone(),
        };
        let (name, peer, started) = (user.name, self.peer, std::time::Instant::now());
        tokio::spawn(async move {
            let end = match shell::run(channel, spec).await {
                Some(code) => format!("exit {code}"),
                None => "ended".into(),
            };
            let secs = started.elapsed().as_secs();
            tracing::info!(target: "audit", user = %name, peer = %peer, op = "shell-end", path = %format!("{op} {secs}s {end}"));
        });
        Ok(())
    }

    /// The enabled account `name` with `key` among its keys.
    fn account_with_key(&self, name: &str, key: &PublicKey) -> Option<User> {
        let blob = key.to_bytes().ok()?;
        self.state
            .users()
            .get(name)
            .filter(|u| u.enabled && u.has_key(&blob))
            .cloned()
    }

    /// Counts a wrong password; `auth_password` ends the connection after too many.
    fn wrong_password(&mut self) -> anyhow::Result<Auth> {
        self.wrong += 1;
        Ok(Self::reject())
    }

    fn reject() -> Auth {
        Auth::Reject {
            proceed_with_methods: None,
            partial_success: false,
        }
    }
}

impl russh::server::Handler for SshHandler {
    type Error = anyhow::Error;

    async fn auth_none(&mut self, name: &str) -> Result<Auth, Self::Error> {
        if self.tunneled.as_deref() != Some(name) {
            if self.tunneled.is_some() {
                tracing::warn!(target: "audit", user = %log_name(name), peer = %self.peer, op = "login-failed", path = "not the account Daemun named");
            }
            return Ok(Self::reject());
        }
        let Some(user) = self.state.users().get(name).cloned() else {
            return Ok(Self::reject());
        };
        if !user.home.is_dir() {
            tracing::error!(user = %user.name, home = %user.home.display(), "home directory missing; refusing login");
            return Ok(Self::reject());
        }
        self.user = Some(user);
        Ok(Auth::Accept)
    }

    async fn auth_password(&mut self, name: &str, password: &str) -> Result<Auth, Self::Error> {
        if self.tunneled.is_some() {
            return Ok(Self::reject());
        }
        let max = self.state.limits.max_attempts;
        if max > 0 && self.wrong >= max {
            anyhow::bail!("too many wrong passwords on this connection");
        }
        let ip = self.peer.ip();
        if self.state.limits.blocked(ip) {
            tracing::warn!(target: "audit", user = %log_name(name), peer = %self.peer, op = "login-failed", path = "too many failed logins from this address");
            return Ok(Self::reject());
        }
        if let Some(agent) = Self::agent_name(name) {
            // An enrollment token's secret: good for one enrollment and nothing else.
            if self.state.agents.token_matches(agent, password) {
                self.agent = Some(AgentLogin {
                    name: agent.to_string(),
                    token: Some(password.to_string()),
                    conn: None,
                    key: None,
                });
                return Ok(Auth::Accept);
            }
            self.state.limits.failed(ip);
            tracing::warn!(target: "audit", user = %log_name(name), peer = %self.peer, op = "login-failed", path = "");
            self.state.emit(Event::LoginFailed {
                user: log_name(name).to_string(),
                peer: self.peer.to_string(),
            });
            return self.wrong_password();
        }
        let state = self.state.clone();
        let _permit = state.hasher.acquire().await?;
        let db = self.state.users();
        let (name, password) = (name.to_string(), password.to_string());
        let lookup = name.clone();
        let user =
            tokio::task::spawn_blocking(move || db.verify(&lookup, &password).cloned()).await?;

        let Some(user) = user else {
            self.state.limits.failed(ip);
            tracing::warn!(target: "audit", user = %log_name(&name), peer = %self.peer, op = "login-failed", path = "");
            self.state.emit(Event::LoginFailed {
                user: log_name(&name).to_string(),
                peer: self.peer.to_string(),
            });
            return self.wrong_password();
        };
        if !user.home.is_dir() {
            tracing::error!(user = %user.name, home = %user.home.display(), "home directory missing; refusing login");
            return Ok(Self::reject());
        }
        self.login_with = "password".into();
        self.user = Some(user);
        Ok(Auth::Accept)
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        // An unknown key is no failed login: clients offer each one they have.
        let known = self.tunneled.is_none()
            && !self.state.limits.blocked(self.peer.ip())
            && (self.agent_key_ok(user, offer.public_key)
                || self.account_with_key(user, offer.public_key).is_some());
        Ok(if known { Auth::Accept } else { Self::reject() })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if self.tunneled.is_some() || self.state.limits.blocked(self.peer.ip()) {
            return Ok(Self::reject());
        }
        if let Some(account) = self.account_with_key(user, key.public_key) {
            if !account.home.is_dir() {
                tracing::error!(user = %account.name, home = %account.home.display(), "home directory missing; refusing login");
                return Ok(Self::reject());
            }
            self.login_with = format!("key {}", key.public_key.fingerprint(HashAlg::Sha256));
            self.user = Some(account);
            return Ok(Auth::Accept);
        }
        if !self.agent_key_ok(user, key.public_key) {
            tracing::warn!(target: "audit", user = %log_name(user), peer = %self.peer, op = "login-failed", path = "");
            return Ok(Self::reject());
        }
        self.agent = Some(AgentLogin {
            name: Self::agent_name(user).unwrap_or_default().to_string(),
            token: None,
            conn: None,
            key: Some(key.public_key.clone()),
        });
        Ok(Auth::Accept)
    }

    async fn auth_succeeded(&mut self, session: &mut Session) -> Result<(), Self::Error> {
        if let Some(flag) = &self.logged_in {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(agent) = &self.agent {
            let op = if agent.token.is_some() {
                "agent-enroll-login"
            } else {
                "agent-login"
            };
            tracing::info!(target: "audit", user = %format!("{USER_PREFIX}{}", agent.name), peer = %self.peer, op, path = "");
            return Ok(());
        }
        if let Some(user) = &self.user {
            let entry = self
                .state
                .sessions
                .register(&user.name, self.peer, session.handle());
            tracing::info!(target: "audit", user = %user.name, peer = %self.peer, op = "login", path = "", detail = %self.login_with);
            self.state.emit(Event::SessionOpened {
                session: entry.info(),
            });
            self.entry = Some(entry);
        }
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let (Some(user), true) = (self.user.clone(), name == "sftp") else {
            session.channel_failure(id)?;
            return Ok(());
        };
        let Some(channel) = self.channels.remove(&id) else {
            session.channel_failure(id)?;
            return Ok(());
        };
        let fs = match crate::fs::UserFs::new(self.state.clone(), user.name.clone()).await {
            Ok(fs) => fs,
            Err(e) => {
                tracing::error!(user = %user.name, error = %e, "cannot open the user's folders");
                session.channel_failure(id)?;
                return Ok(());
            }
        };
        session.channel_success(id)?;
        self.sftp.insert(id);
        let handler = SftpHandler::new(fs, self.peer, self.entry.clone());
        tokio::spawn(russh_sftp::server::run(
            ReadAhead::new(channel.into_stream()),
            handler,
        ));
        Ok(())
    }

    async fn pty_request(
        &mut self,
        id: ChannelId,
        _term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ptys.insert(
            id,
            PtySize {
                cols: col_width,
                rows: row_height,
            },
        );
        session.channel_success(id)?;
        Ok(())
    }

    // Shells and commands run as the service's account, so only accounts given the
    // `shell` right get them (docs/DESIGN.md §17).
    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.start_process(id, None, session)
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        if self.agent.is_some() {
            return self.agent_exec(id, &command, session);
        }
        if self.tunneled.as_deref() == Some(SERVICE_IDENTITY) {
            return self.service_command(id, command, session);
        }
        self.start_process(id, Some(command), session)
    }

    /// `ssh -J`: a direct-tcpip channel goes through only to an enrolled agent the account
    /// may reach, on port 22 (or 0), never anywhere else (§18.5). Daemun is not a proxy.
    #[allow(clippy::too_many_arguments)]
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let target = format!("{}:{port_to_connect}", log_name(host_to_connect));
        // Rights are read now, so a change applies to the next hop at once.
        let user = match (&self.user, &self.tunneled) {
            (Some(u), None) => self.state.users().get(&u.name).cloned(),
            _ => None,
        };
        let Some(user) = user.filter(|u| u.enabled) else {
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        };
        let denied = |why: &str| {
            tracing::warn!(target: "audit", user = %user.name, peer = %self.peer, op = "agent-connect-denied", path = %format!("{target} ({why})"));
        };
        let db = self.state.agents.db();
        let agent = db.get(host_to_connect).filter(|a| a.enrolled());
        // Matched only for an enrolled agent, whose name is short; the client picks the host.
        let allowed = || {
            user.agents
                .iter()
                .any(|p| daemun_core::agents::pattern_matches(p, host_to_connect))
        };
        let why = match agent {
            _ if !matches!(port_to_connect, 22 | 0) => Some("only port 22 of an agent"),
            None => Some("not an enrolled agent"),
            Some(_) if !allowed() => Some("not allowed for this account"),
            Some(_) => None,
        };
        if let Some(why) = why {
            denied(why);
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        let name = agent.map(|a| a.name.clone()).unwrap_or_default();
        let grant = daemun_core::agents::Grant {
            perm: user.perm,
            shell: user.shell,
            service: false,
        };
        let theirs = match self.state.agents.open(&name, &user.name, grant).await {
            Ok(c) => c,
            Err(e) => {
                denied(&format!("{e:#}"));
                reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            }
        };
        tracing::info!(target: "audit", user = %user.name, peer = %self.peer, op = "agent-connect", path = %name);
        reply.accept().await;
        tokio::spawn(async move {
            let mut ours = channel.into_stream();
            let mut theirs = theirs.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut ours, &mut theirs).await;
        });
        Ok(())
    }

    /// An agent offers its tunnel (§18.1). Only enrolled agents logged in with their key,
    /// and only for the agent address.
    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        let Some(agent) = &mut self.agent else {
            return Ok(false);
        };
        if agent.token.is_some() || address != FORWARD_ADDRESS || agent.conn.is_some() {
            return Ok(false);
        }
        // Removed or given a new key since it logged in: its key no longer counts.
        if !self
            .state
            .agents
            .db()
            .get(&agent.name)
            .is_some_and(|a| a.enrolled())
            || !agent.key_still_current(&self.state)
        {
            tracing::warn!(target: "audit", user = %format!("{USER_PREFIX}{}", agent.name), peer = %self.peer, op = "agent-denied", path = "tcpip-forward: the key was replaced or removed");
            return Ok(false);
        }
        *port = 0;
        agent.conn = Some(
            self.state
                .agents
                .attach(&agent.name, session.handle(), self.peer),
        );
        Ok(true)
    }

    async fn channel_eof(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // A process channel gets the EOF as end of input and closes when it exits.
        if !self.processes.contains(&id) {
            // `scp` reports a failed copy without one.
            if self.sftp.contains(&id) {
                session.exit_status_request(id, 0)?;
            }
            session.close(id)?;
        }
        Ok(())
    }

    async fn channel_close(
        &mut self,
        id: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.processes.remove(&id);
        self.sftp.remove(&id);
        self.ptys.remove(&id);
        self.channels.remove(&id);
        Ok(())
    }
}
