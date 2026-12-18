use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// What a user may do inside their home: r=read, w=write, d=delete/rename, m=mkdir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Perm {
    pub read: bool,
    pub write: bool,
    pub delete: bool,
    pub mkdir: bool,
}

impl Perm {
    pub const ALL: Perm = Perm {
        read: true,
        write: true,
        delete: true,
        mkdir: true,
    };

    /// What both allow: a mount's permissions on top of the user's.
    pub fn intersect(self, other: Perm) -> Perm {
        Perm {
            read: self.read && other.read,
            write: self.write && other.write,
            delete: self.delete && other.delete,
            mkdir: self.mkdir && other.mkdir,
        }
    }
}

impl FromStr for Perm {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut p = Perm::default();
        for c in s.chars() {
            match c {
                'r' => p.read = true,
                'w' => p.write = true,
                'd' => p.delete = true,
                'm' => p.mkdir = true,
                other => return Err(format!("unknown permission '{other}' (use r, w, d, m)")),
            }
        }
        Ok(p)
    }
}

impl fmt::Display for Perm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, c) in [
            (self.read, 'r'),
            (self.write, 'w'),
            (self.delete, 'd'),
            (self.mkdir, 'm'),
        ] {
            if on {
                write!(f, "{c}")?;
            }
        }
        Ok(())
    }
}

impl Serialize for Perm {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Perm {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let p: Perm = "rwm".parse().unwrap();
        assert!(p.read && p.write && p.mkdir && !p.delete);
        assert_eq!(p.to_string(), "rwm");
        assert!("rx".parse::<Perm>().is_err());
    }
}
