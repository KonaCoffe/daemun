//! One line at `sftp> ` or in a batch file.

use crate::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Ls(Option<String>),
    Cd(String),
    Pwd,
    Get {
        recursive: bool,
        remote: String,
        local: Option<String>,
    },
    Put {
        recursive: bool,
        local: String,
        remote: Option<String>,
    },
    Mkdir(String),
    Rmdir(String),
    Rm(String),
    Rename {
        from: String,
        to: String,
    },
    Lcd(String),
    Lpwd,
    Lls(Option<String>),
    Help,
    Exit,
}

pub const HELP: &str = "\
ls [path]                  list a folder on the server
cd path                    go to a folder on the server
pwd                        show the folder on the server
get [-r] remote [local]    download a file, with -r a folder
put [-r] local [remote]    upload a file, with -r a folder
mkdir path                 make a folder on the server
rmdir path                 remove an empty folder on the server
rm path                    remove a file on the server
rename old new             rename or move on the server
lls [path]                 list a folder on this computer
lcd path                   go to a folder on this computer
lpwd                       show the folder on this computer
exit                       leave (also quit, bye)
Quote names that have spaces: get \"my file.txt\"
";

impl Command {
    /// `None` for an empty line and for a `#` comment.
    pub fn parse(line: &str) -> Result<Option<Self>, Error> {
        // Windows editors may begin a file with a byte order mark.
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            return Ok(None);
        }
        let words = words(line)?;
        let mut words: Vec<&str> = words.iter().map(String::as_str).collect();
        let name = words.remove(0);
        let recursive = matches!(name, "get" | "put") && words.first() == Some(&"-r");
        if recursive {
            words.remove(0);
        }
        if let Some(option) = words.iter().find(|w| w.starts_with('-')) {
            return Err(Error::Command(format!(
                "{name} has no option {option}. A name that begins with - is written ./{option}"
            )));
        }
        let own = |s: &str| s.to_string();
        Ok(Some(match (name, words.as_slice()) {
            ("ls", []) => Self::Ls(None),
            ("ls", [path]) => Self::Ls(Some(own(path))),
            ("cd", [path]) => Self::Cd(own(path)),
            ("pwd", []) => Self::Pwd,
            ("get", [remote, local @ ..]) if local.len() < 2 => Self::Get {
                recursive,
                remote: own(remote),
                local: local.first().map(|l| own(l)),
            },
            ("put", [local, remote @ ..]) if remote.len() < 2 => Self::Put {
                recursive,
                local: own(local),
                remote: remote.first().map(|r| own(r)),
            },
            ("mkdir", [path]) => Self::Mkdir(own(path)),
            ("rmdir", [path]) => Self::Rmdir(own(path)),
            ("rm", [path]) => Self::Rm(own(path)),
            ("rename", [from, to]) => Self::Rename {
                from: own(from),
                to: own(to),
            },
            ("lcd", [path]) => Self::Lcd(own(path)),
            ("lpwd", []) => Self::Lpwd,
            ("lls", []) => Self::Lls(None),
            ("lls", [path]) => Self::Lls(Some(own(path))),
            ("help" | "?", _) => Self::Help,
            ("exit" | "quit" | "bye", []) => Self::Exit,
            _ => {
                let usage = HELP
                    .lines()
                    .find(|l| l.split(' ').next() == Some(name))
                    .and_then(|l| l.split("  ").next());
                return Err(Error::Command(match usage {
                    Some(usage) => format!("usage: {usage} (quote names that have spaces)"),
                    None => format!("no command {name}. help lists them"),
                }));
            }
        }))
    }
}

/// Splits at spaces outside `"…"` and `'…'`. A backslash is an ordinary character, because
/// Windows paths are full of them.
fn words(line: &str) -> Result<Vec<String>, Error> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(Error::Command(format!("a closing {q} is missing")));
    }
    words.extend(word);
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Command {
        Command::parse(line).unwrap().unwrap()
    }

    fn get(recursive: bool, remote: &str, local: Option<&str>) -> Command {
        Command::Get {
            recursive,
            remote: remote.into(),
            local: local.map(Into::into),
        }
    }

    #[test]
    fn commands_and_their_arguments() {
        assert_eq!(parsed("ls"), Command::Ls(None));
        assert_eq!(parsed("  ls   docs \r\n"), Command::Ls(Some("docs".into())));
        assert_eq!(parsed("get a.txt"), get(false, "a.txt", None));
        assert_eq!(parsed("get -r docs out"), get(true, "docs", Some("out")));
        assert_eq!(
            parsed("put -r C:\\data /in"),
            Command::Put {
                recursive: true,
                local: "C:\\data".into(),
                remote: Some("/in".into()),
            }
        );
        for exit in ["exit", "quit", "bye"] {
            assert_eq!(parsed(exit), Command::Exit);
        }
    }

    #[test]
    fn quotes_keep_spaces_and_the_other_quote() {
        assert_eq!(
            parsed(r#"rename "my file.txt" 'it is "new"'"#),
            Command::Rename {
                from: "my file.txt".into(),
                to: r#"it is "new""#.into(),
            }
        );
        assert_eq!(
            parsed(r#"get "C drive"/x "C:\My Files\" "#),
            get(false, "C drive/x", Some(r"C:\My Files\"))
        );
        assert!(Command::parse(r#"get "my file.txt"#).is_err());
    }

    #[test]
    fn empty_lines_and_comments_are_no_commands() {
        for line in ["", "  \r\n", "# get a", "\u{feff}# made on Windows"] {
            assert_eq!(Command::parse(line).unwrap(), None, "{line:?}");
        }
        assert_eq!(parsed("\u{feff}pwd"), Command::Pwd);
    }

    /// A stray space or an unknown option must not turn into the name of a file.
    #[test]
    fn wrong_lines_say_what_is_right() {
        let why = |line| Command::parse(line).unwrap_err().to_string();
        assert!(why("get my long file.txt").contains("usage: get [-r] remote [local]"));
        assert!(why("rename a").contains("usage: rename old new"));
        assert!(why("ls -l").contains("no option -l"));
        assert!(why("rm -r docs").contains("no option -r"));
        assert!(why("rm").contains("usage: rm path"));
        assert!(why("dir").contains("no command dir"));
        assert_eq!(parsed("rm ./-r"), Command::Rm("./-r".into()));
    }
}
