//! Control pipe `\\.\pipe\daemun-ctl` for the CLI (docs/DESIGN.md §11): one JSON request per
//! line, one JSON response per line. Only SYSTEM, Administrators and the account that runs
//! the server may connect; remote clients are refused. On Linux and macOS the same protocol
//! runs over a Unix socket in the data folder, open to root and the server's own account.

use std::sync::Arc;

use daemun_core::api::AdminError;
use daemun_core::ipc::{Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

use crate::admin::AdminService;

/// Takes the standard address (`ipc::control_address`). Fails when it is taken already: by
/// another Daemun, or by a program waiting for the CLI to hand it passwords.
pub fn listen(address: &str) -> anyhow::Result<Listener> {
    listen_on(address)
}

/// `listen_on(name)` and `serve` in one, for tests.
pub async fn serve_on(
    admin: Arc<AdminService>,
    name: String,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    listen_on(&name)?.serve(admin, cancel).await
}

/// Runs one request against the service. Shared by the pipe and tests.
pub async fn dispatch(admin: &AdminService, req: Request) -> Response {
    let done = |r: Result<(), AdminError>| r.map_or_else(Response::Error, |()| Response::Ok);
    match req {
        Request::Status => Response::Status(admin.status()),
        Request::UserList => Response::Users(admin.list_users()),
        Request::UserAdd { user } => done(admin.add_user(user).await),
        Request::UserUpdate { name, patch } => done(admin.update_user(&name, patch).await),
        Request::UserDel { name } => done(admin.remove_user(&name).await),
        Request::SessionList => Response::Sessions(admin.list_sessions()),
        Request::SessionKick { id } => done(admin.kick_session(id)),
        Request::SetPort { port, firewall } => done(admin.change_port(port, firewall).await),
        Request::FirewallSync => done(admin.sync_firewall().await.map(|_| ())),
        Request::FirewallSet { patch } => done(admin.set_firewall(patch).await.map(|_| ())),
        Request::WebTerminal { set } => {
            if let Some(on) = set
                && let Err(e) = admin.set_web_terminal(on).await
            {
                return Response::Error(e);
            }
            Response::WebTerminal(admin.config().web.terminal)
        }
        Request::AdminList => admin
            .list_admins()
            .map_or_else(Response::Error, Response::Admins),
        Request::AdminAdd { admin: new } => done(admin.add_admin(new).await),
        Request::AdminUpdate { name, patch } => done(admin.update_admin(&name, patch).await),
        Request::AdminDel { name } => done(admin.remove_admin(&name).await),
        Request::SetGate { open } => done(admin.set_gate(open).await),
        Request::ConfigReload => done(admin.reload().await),
        Request::Audit { query } => admin
            .query_audit(&query)
            .await
            .map_or_else(Response::Error, Response::Audit),
        Request::ShareList => Response::Shares(admin.list_shares()),
        Request::ShareAdd { share } => done(admin.add_share(share).await),
        Request::ShareUpdate { name, patch } => done(admin.update_share(&name, patch).await),
        Request::ShareDel { name, force } => done(admin.remove_share(&name, force).await),
        Request::ShareTest { name } => admin
            .test_share(&name)
            .await
            .map_or_else(Response::Error, Response::ShareTest),
        Request::ShareTrust { name, host_key } => done(admin.trust_share(&name, &host_key).await),
        Request::UserMounts { name, mounts } => done(admin.set_user_mounts(&name, mounts).await),
        Request::ShareReconnect { name } => admin
            .reconnect_share(&name)
            .await
            .map_or_else(Response::Error, Response::Health),
        Request::LogSince {
            after,
            filter,
            limit,
        } => {
            let hub = crate::livelog::hub();
            let last = hub.last_seq();
            let lines = hub
                .since(after, &filter, limit.clamp(1, crate::livelog::RING))
                .iter()
                .map(|l| (**l).clone())
                .collect();
            Response::Logs { lines, last }
        }
        Request::Retention { set } => match set {
            None => Response::Retention(admin.retention()),
            Some(r) => admin
                .set_retention(r, "")
                .await
                .map_or_else(Response::Error, Response::Retention),
        },
        Request::LogStorage => admin
            .log_storage()
            .map_or_else(Response::Error, Response::LogStorage),
        Request::LogPrune { kind, keep_days } => admin
            .prune_logs(kind, keep_days, "")
            .map_or_else(Response::Error, Response::LogPruned),
        Request::LogLevel { spec, minutes } => match spec {
            None => Response::LogLevel(crate::livelog::hub().level()),
            Some(spec) => crate::livelog::hub()
                .set_level(
                    Some(&spec),
                    minutes.map(|m| std::time::Duration::from_secs(m * 60)),
                )
                .map_or_else(
                    |e| Response::Error(daemun_core::api::AdminError::Invalid(e.into())),
                    Response::LogLevel,
                ),
        },
        Request::MountImport { import } => admin
            .import_mounts(import)
            .await
            .map_or_else(Response::Error, Response::MountImport),
        Request::MountExport { user } => admin
            .export_mounts(user.as_deref())
            .map_or_else(Response::Error, Response::Text),
        Request::UpdateBegin {
            kind,
            from,
            to,
            sha256,
            user,
        } => {
            admin.update_begin(kind, &from, &to, &sha256, user.as_deref());
            Response::Ok
        }
        Request::UpdateReport => {
            admin.report_update();
            Response::Ok
        }
        Request::QuotaRescan => {
            admin.quota_rescan();
            Response::Ok
        }
        Request::AgentList => Response::Agents(admin.list_agents()),
        Request::AgentAdd { name, address } => admin
            .add_agent(&name, address)
            .await
            .map_or_else(Response::Error, Response::AgentToken),
        Request::AgentRekey { name, address } => admin
            .rekey_agent(&name, address)
            .await
            .map_or_else(Response::Error, Response::AgentToken),
        Request::AgentDel { name } => done(admin.remove_agent(&name).await),
        Request::AgentUpdate {
            names,
            exe,
            sha256,
            allow_downgrade,
        } => admin
            .update_agents(names, &exe, sha256, allow_downgrade)
            .await
            .map_or_else(Response::Error, Response::AgentUpdate),
    }
}

#[cfg(windows)]
pub use imp::{Listener, call, listen_on};
#[cfg(unix)]
pub use unix::{Listener, call, listen_on};

async fn answer<S>(admin: Arc<AdminService>, stream: S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => crate::audit::acting("command line".into(), dispatch(&admin, req)).await,
            Err(e) => Response::Error(AdminError::Invalid(format!("bad request: {e}").into())),
        };
        let mut out = serde_json::to_vec(&resp).expect("responses serialize");
        out.push(b'\n');
        if write.write_all(&out).await.is_err() {
            break;
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::Context;
    use daemun_core::ipc::{Request, Response};
    use std::os::windows::io::AsRawHandle;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use tokio_util::sync::CancellationToken;
    use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;

    use crate::admin::AdminService;

    /// SYSTEM, Administrators and the pipe's owner (the account running the server).
    const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)";

    struct Descriptor(PSECURITY_DESCRIPTOR);

    // The descriptor is immutable once built and only read by CreateNamedPipe.
    unsafe impl Send for Descriptor {}
    unsafe impl Sync for Descriptor {}

    impl Descriptor {
        fn new() -> io::Result<Self> {
            let wide: Vec<u16> = SDDL.encode_utf16().chain([0]).collect();
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated; on success `sd` is a LocalAlloc'd descriptor.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(sd))
        }

        fn create(&self, name: &str, first: bool) -> io::Result<NamedPipeServer> {
            let mut attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0,
                bInheritHandle: 0,
            };
            // SAFETY: `attrs` points at a valid descriptor that outlives the call.
            unsafe {
                ServerOptions::new()
                    .first_pipe_instance(first)
                    .reject_remote_clients(true)
                    .create_with_security_attributes_raw(name, (&raw mut attrs).cast())
            }
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.0) };
        }
    }

    /// The pipe's first instance, held so no one else can take the name.
    pub struct Listener {
        sd: Descriptor,
        name: String,
        pipe: NamedPipeServer,
    }

    pub fn listen_on(name: &str) -> anyhow::Result<Listener> {
        let sd = Descriptor::new().context("building the control pipe's security descriptor")?;
        // Serving on without it would leave the name to whoever takes it next, and the CLI
        // would talk to them.
        let pipe = sd.create(name, true).with_context(|| {
            format!(
                "cannot create the control pipe {name}: another Daemun (the service, or \
                 `daemun run`) or another program holds it. Stop it first"
            )
        })?;
        Ok(Listener {
            sd,
            name: name.to_string(),
            pipe,
        })
    }

    impl Listener {
        /// Answers CLI requests until `cancel` fires.
        pub async fn serve(
            self,
            admin: Arc<AdminService>,
            cancel: CancellationToken,
        ) -> anyhow::Result<()> {
            let Listener { sd, name, mut pipe } = self;
            loop {
                tokio::select! {
                    r = pipe.connect() => r.context("waiting for a CLI connection")?,
                    () = cancel.cancelled() => return Ok(()),
                }
                let next = sd
                    .create(&name, false)
                    .context("creating the next pipe instance")?;
                let conn = std::mem::replace(&mut pipe, next);
                tokio::spawn(super::answer(admin.clone(), conn));
            }
        }
    }

    /// Refuses a pipe served by anyone but SYSTEM, an elevated administrator or this
    /// account: a squatter that took the name first would get every request, passwords too.
    fn check_server(pipe: &NamedPipeClient, name: &str) -> anyhow::Result<()> {
        let mut pid = 0u32;
        // SAFETY: the handle is the open pipe; the id is written to a local.
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error()).context("asking who serves the control pipe");
        }
        let trusted = daemun_core::acl::process_is_trusted(pid)
            .with_context(|| format!("checking process {pid}, which serves {name}"))?;
        if !trusted {
            anyhow::bail!(
                "{name} is served by process {pid}, which runs neither as SYSTEM nor as an \
                 administrator; it is not Daemun, so nothing was sent to it"
            );
        }
        Ok(())
    }

    /// Sends one request to the running server. `Ok(None)` when no server is listening.
    pub async fn call(name: &str, req: &Request) -> anyhow::Result<Option<Response>> {
        let pipe = loop {
            match ClientOptions::new().open(name) {
                Ok(p) => break p,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => anyhow::bail!(
                    "the running server refused this account; use an elevated (Administrator) terminal"
                ),
                Err(e) => return Err(e).context("connecting to the control pipe"),
            }
        };
        check_server(&pipe, name)?;
        let (read, mut write) = tokio::io::split(pipe);
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        write.write_all(&line).await?;
        let reply = BufReader::new(read)
            .lines()
            .next_line()
            .await?
            .context("the server closed the control pipe without answering")?;
        Ok(Some(serde_json::from_str(&reply)?))
    }
}

#[cfg(unix)]
mod unix {
    use std::io;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::path::Path;
    use std::sync::Arc;

    use anyhow::Context;
    use daemun_core::ipc::{Request, Response};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tokio_util::sync::CancellationToken;

    use crate::admin::AdminService;

    fn me() -> u32 {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    /// The bound socket. The file goes when the listener does.
    pub struct Listener {
        listener: UnixListener,
        path: std::path::PathBuf,
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub fn listen_on(name: &str) -> anyhow::Result<Listener> {
        let path = Path::new(name);
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if !meta.file_type().is_socket() {
                anyhow::bail!("{name} exists and is not a socket; remove it first");
            }
            // A server that answers there is running; one that does not left it behind.
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                anyhow::bail!(
                    "another Daemun is serving {name} (the service, or `daemun run`). Stop it first"
                );
            }
            std::fs::remove_file(path).with_context(|| format!("removing stale {name}"))?;
        }
        let listener = UnixListener::bind(path)
            .with_context(|| format!("cannot create the control socket {name}"))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Listener {
            listener,
            path: path.to_path_buf(),
        })
    }

    impl Listener {
        /// Answers CLI requests until `cancel` fires. Only root and this account are served.
        pub async fn serve(
            self,
            admin: Arc<AdminService>,
            cancel: CancellationToken,
        ) -> anyhow::Result<()> {
            loop {
                let (conn, _) = tokio::select! {
                    r = self.listener.accept() => r.context("waiting for a CLI connection")?,
                    () = cancel.cancelled() => return Ok(()),
                };
                match conn.peer_cred() {
                    Ok(c) if c.uid() == 0 || c.uid() == me() => {
                        tokio::spawn(super::answer(admin.clone(), conn));
                    }
                    Ok(c) => tracing::warn!(uid = c.uid(), "control socket: refused a client"),
                    Err(e) => tracing::warn!(error = %e, "control socket: unknown client"),
                }
            }
        }
    }

    /// Sends one request to the running server. `Ok(None)` when no server is listening.
    pub async fn call(name: &str, req: &Request) -> anyhow::Result<Option<Response>> {
        let meta = match std::fs::symlink_metadata(name) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => anyhow::bail!(
                "this account cannot reach the running server; run as root (sudo) or as the \
                 account that runs Daemun"
            ),
            Err(e) => return Err(e).context("looking at the control socket"),
        };
        // A squatter's socket would get every request, passwords too.
        if !meta.file_type().is_socket() || (meta.uid() != 0 && meta.uid() != me()) {
            anyhow::bail!(
                "{name} belongs to user id {}, neither root nor this account; it is not \
                 Daemun, so nothing was sent to it",
                meta.uid()
            );
        }
        let stream = match UnixStream::connect(name).await {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => anyhow::bail!(
                "the running server refused this account; run as root (sudo) or as the account \
                 that runs Daemun"
            ),
            Err(e) => return Err(e).context("connecting to the control socket"),
        };
        let (read, mut write) = tokio::io::split(stream);
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        write.write_all(&line).await?;
        let reply = BufReader::new(read)
            .lines()
            .next_line()
            .await?
            .context("the server closed the control socket without answering")?;
        Ok(Some(serde_json::from_str(&reply)?))
    }
}
