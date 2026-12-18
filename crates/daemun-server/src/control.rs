//! Control pipe `\\.\pipe\daemun-ctl` for the CLI (docs/DESIGN.md §11): one JSON request per
//! line, one JSON response per line. Only SYSTEM, Administrators and the account that runs
//! the server may connect; remote clients are refused.

use std::sync::Arc;

use daemun_core::api::AdminError;
use daemun_core::ipc::{PIPE_NAME, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

use crate::admin::AdminService;

/// Answers CLI requests on the standard pipe until `cancel` fires.
pub async fn serve(admin: Arc<AdminService>, cancel: CancellationToken) -> anyhow::Result<()> {
    serve_on(admin, PIPE_NAME.to_string(), cancel).await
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
        Request::SetGate { open } => done(admin.set_gate(open).await),
        Request::ConfigReload => done(admin.reload().await),
        Request::Audit { query } => admin
            .query_audit(&query)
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
        Request::LogLevel { spec, minutes } => match spec {
            None => Response::LogLevel(crate::livelog::hub().level()),
            Some(spec) => crate::livelog::hub()
                .set_level(
                    Some(&spec),
                    minutes.map(|m| std::time::Duration::from_secs(m * 60)),
                )
                .map_or_else(
                    |e| Response::Error(daemun_core::api::AdminError::Invalid(e)),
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
pub use imp::{call, serve_on};

#[cfg(not(windows))]
pub async fn serve_on(
    _admin: Arc<AdminService>,
    _name: String,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    cancel.cancelled().await;
    Ok(())
}

#[cfg(not(windows))]
pub async fn call(_name: &str, _req: &Request) -> anyhow::Result<Option<Response>> {
    Ok(None)
}

async fn answer<S>(admin: Arc<AdminService>, stream: S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => dispatch(&admin, req).await,
            Err(e) => Response::Error(AdminError::Invalid(format!("bad request: {e}"))),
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
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
    use tokio_util::sync::CancellationToken;
    use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};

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

    pub async fn serve_on(
        admin: Arc<AdminService>,
        name: String,
        cancel: CancellationToken,
    ) -> anyhow::Result<()> {
        let sd = Descriptor::new().context("building the control pipe's security descriptor")?;
        let mut pipe = match sd.create(&name, true) {
            Ok(p) => p,
            Err(e) => {
                // Usually another Daemun already owns the pipe; serve SFTP anyway.
                tracing::warn!(error = %e, pipe = %name, "control pipe unavailable; CLI management is off");
                cancel.cancelled().await;
                return Ok(());
            }
        };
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
