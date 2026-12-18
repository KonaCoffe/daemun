//! Account mounts as CSV: `user,path,share,sub,perm` (docs/DESIGN.md §23).
//!
//! Import is checked as a whole before anything changes: every row error is reported
//! with its line number, and one error means nothing is applied.

use serde::{Deserialize, Serialize};

use crate::perm::Perm;
use crate::users::{self, Mount, UserDb};

const COLUMNS: [&str; 5] = ["user", "path", "share", "sub", "perm"];
const REQUIRED: [&str; 4] = ["user", "path", "share", "perm"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    /// Each row adds or replaces that account's mount at that path.
    #[default]
    Merge,
    /// Each account in the file gets exactly the file's rows.
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowError {
    /// Line in the file, counting from 1 (the header is line 1).
    pub line: usize,
    pub message: String,
}

/// What an import does to one account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountChange {
    pub user: String,
    pub added: Vec<Mount>,
    /// The new values of mounts whose path was already there.
    pub changed: Vec<Mount>,
    pub removed: Vec<Mount>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    /// How the file was read: `utf-8` or `cp949` (`euc-kr`).
    pub encoding: String,
    pub rows: usize,
    pub errors: Vec<RowError>,
    /// Accounts whose mounts change; accounts the file leaves as they are are not listed.
    pub changes: Vec<MountChange>,
    pub applied: bool,
}

/// The checked result: each changed account with its whole new mount list.
pub struct Plan {
    pub report: ImportReport,
    pub mounts: Vec<(String, Vec<Mount>)>,
}

/// Text of a CSV file: UTF-8 (with or without BOM), UTF-16 with BOM, else CP949, which
/// is what Excel on Korean Windows saves unless "CSV UTF-8" is picked.
pub fn decode(bytes: &[u8]) -> (String, &'static str) {
    if let Some((enc, _)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_with_bom_removal(bytes);
        return (text.into_owned(), enc.name());
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), "UTF-8"),
        Err(_) => {
            let (text, _, _) = encoding_rs::EUC_KR.decode(bytes);
            (text.into_owned(), "CP949")
        }
    }
}

/// Records of `text` with the line each starts on. Quotes follow RFC 4180: a quoted
/// field may hold commas, newlines and doubled quotes.
fn records(text: &str) -> Result<Vec<(usize, Vec<String>)>, RowError> {
    let mut out = Vec::new();
    let mut fields = Vec::new();
    let mut field = String::new();
    let (mut line, mut start) = (1, 1);
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                '\n' => {
                    line += 1;
                    field.push('\n');
                }
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            ',' => fields.push(std::mem::take(&mut field)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                fields.push(std::mem::take(&mut field));
                out.push((start, std::mem::take(&mut fields)));
                line += 1;
                start = line;
            }
            _ => field.push(c),
        }
    }
    if quoted {
        return Err(RowError {
            line: start,
            message: "a quoted field is not closed".into(),
        });
    }
    if !field.is_empty() || !fields.is_empty() {
        fields.push(field);
        out.push((start, fields));
    }
    // Blank lines (Excel leaves some at the end) are not rows.
    out.retain(|(_, f)| f.iter().any(|v| !v.trim().is_empty()));
    Ok(out)
}

/// Undoes the export's guard against spreadsheet formulas (`'=...` back to `=...`).
fn cell(v: &str) -> String {
    let v = v.trim();
    match v.strip_prefix('\'') {
        Some(rest) if rest.starts_with(['=', '+', '-', '@']) => rest.to_string(),
        _ => v.to_string(),
    }
}

/// Checks `text` against the accounts in `db` and the shares `share` knows, and works out
/// the new mount lists. `share` gives a share's own spelling of its name, or `None`.
pub fn plan(
    text: &str,
    encoding: &str,
    mode: ImportMode,
    db: &UserDb,
    share: impl Fn(&str) -> Option<String>,
) -> Plan {
    let mut report = ImportReport {
        encoding: encoding.to_string(),
        ..Default::default()
    };
    let fail = |report: ImportReport| Plan {
        report,
        mounts: Vec::new(),
    };
    let recs = match records(text) {
        Ok(r) => r,
        Err(e) => {
            report.errors.push(e);
            return fail(report);
        }
    };
    let Some(((_, header), rows)) = recs.split_first() else {
        report.errors.push(RowError {
            line: 1,
            message: format!(
                "the file is empty; the first line must be {}",
                COLUMNS.join(",")
            ),
        });
        return fail(report);
    };
    let header: Vec<String> = header.iter().map(|h| h.trim().to_lowercase()).collect();
    let col = |name: &str| header.iter().position(|h| h == name);
    let missing: Vec<&str> = REQUIRED.into_iter().filter(|c| col(c).is_none()).collect();
    if !missing.is_empty() {
        report.errors.push(RowError {
            line: 1,
            message: format!(
                "missing column {}; the first line must be {}",
                missing.join(", "),
                COLUMNS.join(",")
            ),
        });
        return fail(report);
    }
    if let Some(h) = header
        .iter()
        .find(|h| !h.is_empty() && !COLUMNS.contains(&h.as_str()))
    {
        report.errors.push(RowError {
            line: 1,
            message: format!(
                "unknown column '{h}'; the columns are {}",
                COLUMNS.join(",")
            ),
        });
        return fail(report);
    }
    report.rows = rows.len();

    // (user's own spelling, mount, line) for each good row.
    let mut good: Vec<(String, Mount, usize)> = Vec::new();
    for (line, fields) in rows {
        let line = *line;
        let get = |name: &str| {
            col(name)
                .and_then(|i| fields.get(i))
                .map(|v| cell(v))
                .unwrap_or_default()
        };
        let mut err = |message: String| report.errors.push(RowError { line, message });
        if fields.len() > header.len() {
            err(format!(
                "{} fields, the header has {}",
                fields.len(),
                header.len()
            ));
            continue;
        }
        let user_name = get("user");
        let Some(user) = db.get(&user_name) else {
            err(if user_name.is_empty() {
                "user is empty".into()
            } else {
                format!("no account '{user_name}'")
            });
            continue;
        };
        let share_name = get("share");
        let Some(share_name) = share(&share_name) else {
            err(if share_name.is_empty() {
                "share is empty".into()
            } else {
                format!("no shared folder '{share_name}'")
            });
            continue;
        };
        let perm_text = get("perm");
        let perm = match perm_text.parse::<Perm>() {
            Ok(p) if !perm_text.is_empty() => p,
            _ => {
                err(format!("perm '{perm_text}' is not letters from rwdm"));
                continue;
            }
        };
        let sub = get("sub");
        let mount = Mount {
            path: get("path"),
            share: share_name,
            sub: (!sub.is_empty()).then_some(sub),
            perm,
        };
        let mount = match users::normalize_mount(&mount) {
            Ok(m) => m,
            Err(e) => {
                err(e.to_string());
                continue;
            }
        };
        if let Some((_, _, first)) = good.iter().find(|(u, m, _)| {
            u.eq_ignore_ascii_case(&user.name) && m.path.eq_ignore_ascii_case(&mount.path)
        }) {
            err(format!(
                "{} {} is already on line {first}",
                user.name, mount.path
            ));
            continue;
        }
        good.push((user.name.clone(), mount, line));
    }
    if !report.errors.is_empty() {
        return fail(report);
    }

    let mut names: Vec<String> = Vec::new();
    for (u, _, _) in &good {
        if !names.contains(u) {
            names.push(u.clone());
        }
    }
    let mut mounts = Vec::new();
    for name in names {
        let old = db.get(&name).map(|u| u.mounts.clone()).unwrap_or_default();
        let rows: Vec<&(String, Mount, usize)> =
            good.iter().filter(|(u, _, _)| *u == name).collect();
        let new: Vec<Mount> = match mode {
            ImportMode::Replace => rows.iter().map(|(_, m, _)| m.clone()).collect(),
            ImportMode::Merge => {
                let mut list = old.clone();
                for (_, m, _) in &rows {
                    match list
                        .iter_mut()
                        .find(|o| o.path.eq_ignore_ascii_case(&m.path))
                    {
                        Some(o) => *o = m.clone(),
                        None => list.push(m.clone()),
                    }
                }
                list
            }
        };
        if let Err(e) = users::normalize_mounts(&new) {
            report.errors.push(RowError {
                line: rows[0].2,
                message: format!("{name}: {e}"),
            });
            continue;
        }
        let same_path = |a: &Mount, b: &Mount| a.path.eq_ignore_ascii_case(&b.path);
        let change = MountChange {
            user: name.clone(),
            added: new
                .iter()
                .filter(|n| !old.iter().any(|o| same_path(o, n)))
                .cloned()
                .collect(),
            changed: new
                .iter()
                .filter(|n| old.iter().any(|o| same_path(o, n) && o != *n))
                .cloned()
                .collect(),
            removed: old
                .iter()
                .filter(|o| !new.iter().any(|n| same_path(o, n)))
                .cloned()
                .collect(),
        };
        if change.added.is_empty() && change.changed.is_empty() && change.removed.is_empty() {
            continue;
        }
        report.changes.push(change);
        mounts.push((name, new));
    }
    if !report.errors.is_empty() {
        return fail(report);
    }
    Plan { report, mounts }
}

/// One CSV field: quoted when it must be, and kept from reading as a formula.
fn field(v: &str) -> String {
    let v = if v.starts_with(['=', '+', '-', '@']) {
        format!("'{v}")
    } else {
        v.to_string()
    };
    if v.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v
    }
}

/// The mounts of every account (or of `user` only) as CSV, with a UTF-8 BOM so Excel
/// reads Korean names correctly.
pub fn export(db: &UserDb, user: Option<&str>) -> String {
    let mut out = String::from("\u{feff}");
    out.push_str(&COLUMNS.join(","));
    out.push_str("\r\n");
    for u in db.users() {
        if user.is_some_and(|f| !u.name.eq_ignore_ascii_case(f)) {
            continue;
        }
        for m in &u.mounts {
            let row = [
                u.name.as_str(),
                m.path.as_str(),
                m.share.as_str(),
                m.sub.as_deref().unwrap_or(""),
                &m.perm.to_string(),
            ]
            .map(field)
            .join(",");
            out.push_str(&row);
            out.push_str("\r\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn db() -> UserDb {
        let mut db = UserDb::default();
        for name in ["alice", "Bob"] {
            db.add(name, "correct-horse", PathBuf::from(r"C:\h"), Perm::ALL)
                .unwrap();
        }
        db.set_mounts(
            "alice",
            &[Mount {
                path: "/old".into(),
                share: "pub".into(),
                sub: None,
                perm: "r".parse().unwrap(),
            }],
        )
        .unwrap();
        db
    }

    fn shares(name: &str) -> Option<String> {
        ["pub", "dev-a", "공용자료"]
            .into_iter()
            .find(|s| s.eq_ignore_ascii_case(name))
            .map(String::from)
    }

    fn run(text: &str, mode: ImportMode) -> Plan {
        plan(text, "UTF-8", mode, &db(), shares)
    }

    #[test]
    fn reads_utf8_with_and_without_bom_and_cp949() {
        let text = "user,path,share,sub,perm\r\nalice,/공용,공용자료,,r\r\n";
        let (t, enc) = decode(format!("\u{feff}{text}").as_bytes());
        assert_eq!((t.as_str(), enc), (text, "UTF-8"));
        assert_eq!(decode(text.as_bytes()), (text.to_string(), "UTF-8"));
        let (cp949, _, _) = encoding_rs::EUC_KR.encode(text);
        assert_eq!(decode(&cp949), (text.to_string(), "CP949"));
    }

    #[test]
    fn merge_adds_and_changes_and_keeps_the_rest() {
        let p = run(
            "user,path,share,sub,perm\nALICE,/공용,공용자료,,r\nalice,/old,pub,/x,rw\nbob,/dev,dev-a,/out,rwdm\n",
            ImportMode::Merge,
        );
        assert!(p.report.errors.is_empty(), "{:?}", p.report.errors);
        assert_eq!(p.report.rows, 3);
        let alice = &p.report.changes[0];
        assert_eq!(alice.user, "alice");
        assert_eq!(alice.added[0].path, "/공용");
        assert_eq!(alice.changed[0].sub.as_deref(), Some("/x"));
        assert!(alice.removed.is_empty());
        assert_eq!(p.mounts[1].0, "Bob");
        assert_eq!(p.mounts[1].1[0].share, "dev-a");
    }

    #[test]
    fn replace_removes_what_the_file_leaves_out() {
        let p = run(
            "user,path,share,perm\nalice,/new,pub,r\n",
            ImportMode::Replace,
        );
        let alice = &p.report.changes[0];
        assert_eq!(alice.removed[0].path, "/old");
        assert_eq!(p.mounts[0].1.len(), 1);
    }

    #[test]
    fn every_bad_row_is_reported_and_nothing_is_planned() {
        let p = run(
            "user,path,share,sub,perm\n\
             alice,/a,pub,,r\n\
             carol,/a,pub,,r\n\
             alice,/b,nope,,r\n\
             alice,/c,pub,,rx\n\
             alice,/,pub,,r\n\
             alice,/A,pub,,r\n\
             bob,/d,pub,,\n",
            ImportMode::Merge,
        );
        let lines: Vec<usize> = p.report.errors.iter().map(|e| e.line).collect();
        assert_eq!(lines, [3, 4, 5, 6, 7, 8], "{:?}", p.report.errors);
        assert!(p.mounts.is_empty());
        assert!(p.report.errors[4].message.contains("already on line 2"));
    }

    #[test]
    fn header_problems_are_line_one() {
        for text in ["", "user,path,share\n", "user,path,share,perm,color\n"] {
            let p = run(text, ImportMode::Merge);
            assert_eq!(p.report.errors[0].line, 1, "{text:?}");
        }
    }

    #[test]
    fn quoted_fields_and_line_numbers() {
        let p = run(
            "user,path,share,sub,perm\n\"alice\",\"/a,b\",pub,\"/x\",r\n\n\"bob\",/z,pub,,zz\n",
            ImportMode::Merge,
        );
        assert_eq!(p.report.errors.len(), 1);
        assert_eq!(p.report.errors[0].line, 4);
        let recs = records("a,\"say \"\"hi\"\"\nthere\",c\r\nd\n").unwrap();
        assert_eq!(
            recs[0],
            (1, vec!["a".into(), "say \"hi\"\nthere".into(), "c".into()])
        );
        assert_eq!(recs[1], (3, vec!["d".into()]));
        let p = run(
            "user,path,share,perm\nalice,\"/open,pub,r\n",
            ImportMode::Merge,
        );
        assert_eq!(p.report.errors[0].line, 2);
    }

    #[test]
    fn export_round_trips_and_guards_formulas() {
        let mut db = db();
        db.set_mounts(
            "bob",
            &[Mount {
                path: "/공용, 자료".into(),
                share: "pub".into(),
                sub: Some("/=sum".into()),
                perm: "rw".parse().unwrap(),
            }],
        )
        .unwrap();
        let csv = export(&db, None);
        assert!(csv.starts_with("\u{feff}user,path,share,sub,perm\r\n"));
        assert!(csv.contains("Bob,\"/공용, 자료\",pub,/=sum,rw"));
        // A cell that would start with '=' gets a quote mark, and import takes it off.
        assert_eq!(field("=1+1"), "'=1+1");
        assert_eq!(cell("'=1+1"), "=1+1");
        let (text, enc) = decode(csv.as_bytes());
        let p = plan(&text, enc, ImportMode::Replace, &db, shares);
        assert!(p.report.errors.is_empty(), "{:?}", p.report.errors);
        assert!(p.report.changes.is_empty(), "{:?}", p.report.changes);
        assert_eq!(export(&db, Some("alice")).lines().count(), 2);
    }
}
