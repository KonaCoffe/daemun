//! Which server keys are trusted (docs/DESIGN.md §27.2): `known_hosts`, in OpenSSH's format.

use std::io::{BufRead, ErrorKind, IsTerminal, Write};
use std::path::PathBuf;

use russh::client;
use russh::keys::known_hosts::{known_host_keys_path, learn_known_hosts_path};
use russh::keys::{Algorithm, HashAlg, PublicKey, PublicKeyOrCertificate};

use crate::{Error, Options, printable};

/// What to do with a server that `known_hosts` does not name. A server it names with
/// another key is refused whatever the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum HostKeyPolicy {
    /// Show the fingerprint and ask
    Ask,
    /// Trust it and remember its key
    AcceptNew,
    /// Refuse it
    Strict,
}

pub(crate) struct HostKeys {
    host: String,
    port: u16,
    file: PathBuf,
    policy: HostKeyPolicy,
    /// The key this connection started with. The server shows it again at every rekey.
    accepted: Option<PublicKey>,
}

impl HostKeys {
    pub fn new(opts: &Options) -> Self {
        Self {
            host: opts.target.host.clone(),
            port: opts.target.port,
            file: opts.ssh_dir.join("known_hosts"),
            policy: opts.host_keys,
            accepted: None,
        }
    }

    fn known(&self) -> Result<Vec<PublicKey>, Error> {
        let failed = |why: String| Error::KnownHosts {
            file: self.file.display().to_string(),
            why,
        };
        // russh takes a file it cannot open for an empty one.
        match std::fs::File::open(&self.file) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(failed(e.to_string())),
            Ok(_) => {}
        }
        let keys = known_host_keys_path(&self.host, self.port, &self.file)
            .map_err(|e| failed(e.to_string()))?;
        Ok(keys.into_iter().map(|(_, key)| key).collect())
    }

    /// `all`, with those of the recorded keys first: a server with several keys then shows
    /// the one we know.
    pub fn known_first(&self, mut all: Vec<Algorithm>) -> Result<Vec<Algorithm>, Error> {
        let known = self.known()?;
        let rsa = |a: &Algorithm| matches!(a, Algorithm::Rsa { .. });
        let recorded = |a: &Algorithm| {
            let same = |k: Algorithm| k == *a || (rsa(&k) && rsa(a));
            known.iter().any(|k| same(k.algorithm()))
        };
        all.sort_by_key(|a| !recorded(a));
        Ok(all)
    }

    fn check(&mut self, key: &PublicKey) -> Result<(), Error> {
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let known = match &self.accepted {
            Some(first) => vec![first.clone()],
            None => self.known()?,
        };
        if known.iter().any(|k| k.key_data() == key.key_data()) {
            self.accepted = Some(key.clone());
            return Ok(());
        }
        // Any recorded key counts, not only one of the same type: else an impostor would
        // pass for a new server by showing a key of another type.
        if !known.is_empty() {
            return Err(Error::HostKeyChanged {
                host: self.host.clone(),
                fingerprint,
                file: self.file.display().to_string(),
            });
        }
        let trusted = match self.policy {
            HostKeyPolicy::Strict => false,
            HostKeyPolicy::AcceptNew => true,
            HostKeyPolicy::Ask => {
                std::io::stdin().is_terminal() && self.ask(&key.algorithm(), &fingerprint)?
            }
        };
        if !trusted {
            return Err(Error::HostKeyUnknown {
                host: self.host.clone(),
                fingerprint,
            });
        }
        match learn_known_hosts_path(&self.host, self.port, key, &self.file) {
            Ok(()) => eprintln!("{fingerprint} is now trusted for {}", self.host),
            Err(e) => eprintln!(
                "warning: cannot remember the host key in {}: {e}",
                self.file.display()
            ),
        }
        self.accepted = Some(key.clone());
        Ok(())
    }

    fn ask(&self, algorithm: &Algorithm, fingerprint: &str) -> std::io::Result<bool> {
        eprintln!(
            "{} port {} is not a known server.\n{algorithm} key fingerprint: {fingerprint}\n\
             Compare it with the server's own (on Daemun: daemun hostkey).",
            self.host, self.port
        );
        eprint!("Trust this server and remember its key (yes/no)? ");
        loop {
            std::io::stderr().flush()?;
            let mut answer = String::new();
            if std::io::stdin().lock().read_line(&mut answer)? == 0 {
                return Ok(false);
            }
            match answer.trim().to_ascii_lowercase().as_str() {
                "yes" => return Ok(true),
                "no" => return Ok(false),
                _ => eprint!("Please type yes or no: "),
            }
        }
    }
}

impl client::Handler for HostKeys {
    type Error = Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Error> {
        match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => self.check(key).map(|()| true),
            // Never offered in the key exchange, so no honest server shows one.
            PublicKeyOrCertificate::Certificate(_) => Ok(false),
        }
    }

    async fn auth_banner(&mut self, banner: &str, _: &mut client::Session) -> Result<(), Error> {
        for line in banner.lines() {
            eprintln!("{}", printable(line));
        }
        Ok(())
    }
}
