//! Logging in (docs/DESIGN.md §27.2): keys, then the password or, on a server that takes no
//! password, the questions it asks (`keyboard-interactive`).

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh::client::{AuthResult, Handle, KeyboardInteractiveAuthResponse as Answer, Prompt};
use russh::keys::agent::AgentIdentity;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, decode_secret_key};
use russh::{MethodKind, MethodSet, SendError};

use crate::hostkey::HostKeys;
use crate::{Error, Options, Password, printable};

/// How often a password or passphrase may be typed.
const TRIES: usize = 3;

pub(crate) async fn login(ssh: &mut Handle<HostKeys>, opts: &Options) -> Result<(), Error> {
    let user = &opts.target.user;
    let failed = |why: &str| Error::Login {
        who: opts.target.who(),
        why: why.into(),
    };
    // What the server still takes, once it has refused something.
    let mut methods: Option<MethodSet> = None;
    for path in keys(opts) {
        if methods
            .as_ref()
            .is_some_and(|m| !m.contains(&MethodKind::PublicKey))
        {
            break;
        }
        match offer(ssh, user, &path).await? {
            Some(AuthResult::Success) => return Ok(()),
            Some(AuthResult::Failure {
                remaining_methods, ..
            }) => methods = Some(remaining_methods),
            None => {}
        }
    }
    // `none` makes the server name its methods. It counts as a failed try on some servers
    // (Daemun allows three), so only when no key did that already.
    let mut methods = match methods {
        Some(methods) => methods,
        None => match ssh.authenticate_none(user).await? {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure {
                remaining_methods, ..
            } => remaining_methods,
        },
    };
    let tries = match opts.password {
        Password::Ask => TRIES,
        Password::Given(_) => 1,
    };

    if methods.contains(&MethodKind::Password) {
        for left in (0..tries).rev() {
            let password = match &opts.password {
                Password::Given(password) => password.clone(),
                Password::Ask => ask_hidden(&format!("{}'s password: ", opts.target.who()))?,
            };
            match ssh.authenticate_password(user, password).await? {
                AuthResult::Success => return Ok(()),
                AuthResult::Failure {
                    remaining_methods,
                    partial_success: true,
                } => {
                    methods = remaining_methods;
                    break;
                }
                AuthResult::Failure {
                    remaining_methods, ..
                } => {
                    if left == 0 || !remaining_methods.contains(&MethodKind::Password) {
                        return Err(failed("wrong account or password"));
                    }
                    eprintln!("Wrong account or password, try again.");
                }
            }
        }
    }

    if methods.contains(&MethodKind::KeyboardInteractive) {
        for _ in 0..tries {
            if converse(ssh, opts).await? {
                return Ok(());
            }
        }
        return Err(failed("the server did not accept the answers"));
    }
    if methods.is_empty() {
        return Err(failed("the server closed the connection"));
    }
    let names: Vec<&str> = methods.iter().map(Into::into).collect();
    Err(failed(&format!(
        "the server only takes {}",
        names.join(", ")
    )))
}

fn keys(opts: &Options) -> Vec<PathBuf> {
    if !opts.keys.is_empty() {
        return opts.keys.clone();
    }
    ["id_ed25519", "id_rsa"]
        .map(|name| opts.ssh_dir.join(name))
        .into_iter()
        .filter(|path| path.exists())
        .collect()
}

/// Offers one key. `None` if it could not be used here; the login goes on without it.
async fn offer(
    ssh: &mut Handle<HostKeys>,
    user: &str,
    path: &Path,
) -> Result<Option<AuthResult>, Error> {
    let skip = |why: String| {
        eprintln!("warning: skipping the key {}: {why}", path.display());
        Ok(None)
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => return skip(e.to_string()),
    };
    // Never SHA-1, even if the server names nothing better.
    let hash = ssh.best_supported_rsa_hash().await?.flatten();
    let hash = Some(hash.unwrap_or(HashAlg::Sha256));
    let key = match decode_secret_key(&text, None) {
        Ok(key) => key,
        Err(russh::keys::Error::KeyIsEncrypted) => {
            // The public half is readable: no need to ask for the passphrase of a key the
            // server would not take.
            if let Ok(locked) = PrivateKey::from_openssh(&text) {
                let public = locked.public_key().clone();
                match ssh
                    .authenticate_publickey_with(user, public, hash, &mut Probe)
                    .await
                {
                    Ok(refused) => return Ok(Some(refused)),
                    Err(Probed::Wanted) => {}
                    Err(Probed::Gone) => return Err(russh::Error::Disconnect.into()),
                }
            }
            match unlock(&text, path) {
                Ok(key) => key,
                Err(why) => return skip(why),
            }
        }
        Err(e) => return skip(e.to_string()),
    };
    let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
    Ok(Some(ssh.authenticate_publickey(user, key).await?))
}

fn unlock(text: &str, path: &Path) -> Result<PrivateKey, String> {
    for _ in 0..TRIES {
        let passphrase = ask_hidden(&format!("Passphrase for {}: ", path.display()))
            .map_err(|e| e.to_string())?;
        match decode_secret_key(text, Some(&passphrase)) {
            Ok(key) => return Ok(key),
            Err(_) => eprintln!("Wrong passphrase."),
        }
    }
    Err("wrong passphrase".into())
}

/// Signs nothing: being asked to sign already means that the server wants the key.
struct Probe;

enum Probed {
    Wanted,
    Gone,
}

impl From<SendError> for Probed {
    fn from(_: SendError) -> Self {
        Probed::Gone
    }
}

impl russh::Signer for Probe {
    type Error = Probed;

    async fn auth_sign(
        &mut self,
        _: &AgentIdentity,
        _: Option<HashAlg>,
        _: Vec<u8>,
    ) -> Result<Vec<u8>, Probed> {
        Err(Probed::Wanted)
    }
}

/// One round of the server's own questions, answered by the person at the terminal.
async fn converse(ssh: &mut Handle<HostKeys>, opts: &Options) -> Result<bool, Error> {
    let mut given = match &opts.password {
        Password::Given(password) => Some(password.clone()),
        Password::Ask => None,
    };
    let mut answer = ssh
        .authenticate_keyboard_interactive_start(&opts.target.user, None)
        .await?;
    loop {
        let (name, instructions, prompts) = match answer {
            Answer::Success => return Ok(true),
            Answer::Failure { .. } => return Ok(false),
            Answer::InfoRequest {
                name,
                instructions,
                prompts,
            } => (name, instructions, prompts),
        };
        for line in name.lines().chain(instructions.lines()) {
            eprintln!("{}", printable(line));
        }
        let mut replies = Vec::with_capacity(prompts.len());
        for prompt in &prompts {
            replies.push(match &opts.password {
                Password::Ask => ask(prompt)?,
                // The password answers the first hidden question and no other.
                Password::Given(_) => match given.take_if(|_| !prompt.echo) {
                    Some(password) => password,
                    None => {
                        return Err(Error::Login {
                            who: opts.target.who(),
                            why: format!("the server also asks \"{}\"", printable(&prompt.prompt)),
                        });
                    }
                },
            });
        }
        answer = ssh
            .authenticate_keyboard_interactive_respond(replies)
            .await?;
    }
}

fn ask(prompt: &Prompt) -> Result<String, Error> {
    let text = printable(&prompt.prompt);
    if !prompt.echo {
        return ask_hidden(&text);
    }
    if !std::io::stdin().is_terminal() {
        return Err(no_terminal(&text));
    }
    eprint!("{text}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Asks on the terminal itself, so it works with stdin redirected.
fn ask_hidden(prompt: &str) -> Result<String, Error> {
    rpassword::prompt_password(prompt).map_err(|_| no_terminal(prompt))
}

fn no_terminal(prompt: &str) -> Error {
    let prompt = prompt.trim_end().trim_end_matches(':');
    std::io::Error::other(format!("no terminal to ask for \"{prompt}\"")).into()
}

#[cfg(test)]
mod tests {
    use russh::keys::Algorithm;
    use russh::keys::ssh_key::LineEnding;

    use super::*;

    /// Needs russh's `key-encryption` feature.
    #[test]
    fn a_key_with_a_passphrase_opens_with_it_and_says_so_without() {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let locked = key.encrypt(&mut rand::rng(), "open sesame").unwrap();
        let text = locked.to_openssh(LineEnding::LF).unwrap();
        assert!(matches!(
            decode_secret_key(&text, None),
            Err(russh::keys::Error::KeyIsEncrypted)
        ));
        assert!(decode_secret_key(&text, Some("wrong")).is_err());
        let opened = decode_secret_key(&text, Some("open sesame")).unwrap();
        assert_eq!(opened.public_key().key_data(), key.public_key().key_data());
    }
}
