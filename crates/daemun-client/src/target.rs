//! `[user@]host[:path]` from the command line.

use crate::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl Target {
    /// Parses `[user@]host`. An IPv6 address may stand in brackets. Without a user it is the
    /// account running this program.
    pub fn parse(spec: &str, port: u16) -> Result<Self, Error> {
        // The last @: an account may itself be named user@domain.
        let (user, host) = match spec.rsplit_once('@') {
            Some((user, host)) => (user.to_string(), host),
            None => (os_user()?, spec),
        };
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        // The host also becomes a word of known_hosts.
        let bad = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '[' | ']' | ',');
        if user.is_empty() || host.is_empty() || host.contains(bad) {
            return Err(Error::Target(format!("'{spec}' is not [user@]host")));
        }
        Ok(Self {
            user,
            host: host.to_ascii_lowercase(),
            port,
        })
    }

    /// Splits `[user@]host[:path]` at the first colon outside brackets.
    pub fn split_path(spec: &str) -> (&str, Option<&str>) {
        let mut brackets = false;
        for (i, c) in spec.char_indices() {
            match c {
                '[' => brackets = true,
                ']' => brackets = false,
                ':' if !brackets => return (&spec[..i], Some(&spec[i + 1..])),
                _ => {}
            }
        }
        (spec, None)
    }

    pub(crate) fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub(crate) fn who(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }
}

fn os_user() -> Result<String, Error> {
    let var = if cfg!(windows) { "USERNAME" } else { "USER" };
    std::env::var(var)
        .ok()
        .filter(|u| !u.is_empty())
        .ok_or_else(|| Error::Target("who are you? Write the target as user@host".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(spec: &str) -> (String, String) {
        let t = Target::parse(spec, 22).unwrap();
        (t.user, t.host)
    }

    #[test]
    fn users_hosts_and_ipv6() {
        assert_eq!(
            parsed("alice@Host.Example"),
            ("alice".into(), "host.example".into())
        );
        assert_eq!(
            parsed("bob@corp@10.0.0.1"),
            ("bob@corp".into(), "10.0.0.1".into())
        );
        assert_eq!(parsed("a@[fe80::1]"), ("a".into(), "fe80::1".into()));
        assert_eq!(parsed("a@::1"), ("a".into(), "::1".into()));
        for bad in ["", "a@", "@host", "a@ho st", "a@h\nx", "a@h,*"] {
            assert!(Target::parse(bad, 22).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_path_starts_after_the_first_colon_outside_brackets() {
        assert_eq!(Target::split_path("a@h"), ("a@h", None));
        assert_eq!(Target::split_path("a@h:/x:y"), ("a@h", Some("/x:y")));
        assert_eq!(
            Target::split_path("a@[::1]:docs"),
            ("a@[::1]", Some("docs"))
        );
        assert_eq!(Target::split_path("a@[::1]"), ("a@[::1]", None));
    }
}
