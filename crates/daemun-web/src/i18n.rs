//! Language packs for the web console (docs/DESIGN.md §26).
//!
//! The console is written in Korean and looks its text up by that Korean source string
//! (gettext style), so Korean needs no messages. The built-in packs live in
//! `crates/daemun-web/i18n/` (`en.<area>.json`, one file per group of screens); every `*.json` in `<data folder>/i18n/` adds a language or
//! overrides built-in messages, read at startup, without rebuilding. A pack:
//!
//! ```json
//! { "lang": "ja", "name": "日本語",
//!   "messages": { "계정": "アカウント", "파일 {n}개": { "other": "{n} 件" } } }
//! ```
//!
//! A message is a string or an object of plural forms keyed by `Intl.PluralRules` categories
//! (`one`, `other`, ...), chosen by the `n` parameter. Several files of one language merge in
//! file name order. A pack that does not parse is logged and skipped, so a bad translation
//! file never keeps the server from starting.
//!
//! `GET /i18n/langs.json` lists the languages, `GET /i18n/<lang>.json` gives one language's
//! messages. Both are open without a session: the login page needs them.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, bail};
use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::AppState;

/// The language the console is written in.
pub const SOURCE: &str = "ko";

const BUILTIN: &[&str] = &[
    include_str!("../i18n/ko.json"),
    include_str!("../i18n/en.common.json"),
    include_str!("../i18n/en.accounts.json"),
    include_str!("../i18n/en.server.json"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackFile {
    lang: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    messages: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LangInfo {
    pub lang: String,
    pub name: String,
}

/// Every language's messages, ready to serve.
pub struct Packs {
    langs: Vec<LangInfo>,
    list: String,
    /// `(lang, messages JSON)`, in [`Packs::langs`] order.
    messages: Vec<(String, String)>,
}

fn valid_lang(s: &str) -> bool {
    let mut parts = s.split('-');
    let first = parts.next().unwrap_or_default();
    (2..=3).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_lowercase())
        && parts.all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn check_message(key: &str, v: &Value) -> anyhow::Result<()> {
    match v {
        Value::String(_) => Ok(()),
        Value::Object(forms) if forms.contains_key("other") => {
            for (cat, form) in forms {
                if !matches!(
                    cat.as_str(),
                    "zero" | "one" | "two" | "few" | "many" | "other"
                ) {
                    bail!("message {key:?}: unknown plural form {cat:?}");
                }
                if !form.is_string() {
                    bail!("message {key:?}: plural form {cat:?} is not a string");
                }
            }
            Ok(())
        }
        Value::Object(_) => bail!("message {key:?}: plural forms need \"other\""),
        _ => bail!("message {key:?}: not a string or plural forms"),
    }
}

fn parse(text: &str) -> anyhow::Result<PackFile> {
    let p: PackFile = serde_json::from_str(text)?;
    if !valid_lang(&p.lang) {
        bail!(
            "lang {:?} is not a language tag such as en or pt-BR",
            p.lang
        );
    }
    for (k, v) in &p.messages {
        check_message(k, v)?;
    }
    Ok(p)
}

/// The add-on pack files in `dir`, in name order; a missing folder has none.
fn extra_files(dir: &Path) -> Vec<PackFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| {
            let read = std::fs::read_to_string(&p)
                .context("reading")
                .and_then(|t| parse(&t));
            match read {
                Ok(f) => Some(f),
                Err(e) => {
                    tracing::warn!(file = %p.display(), "language pack skipped: {e:#}");
                    None
                }
            }
        })
        .collect()
}

impl Packs {
    /// Built-in packs, then the `*.json` files in `extra_dir`.
    pub fn load(extra_dir: &Path) -> Self {
        let mut files: Vec<PackFile> = BUILTIN
            .iter()
            .map(|t| parse(t).expect("built-in language packs parse"))
            .collect();
        files.extend(extra_files(extra_dir));
        let mut langs: Vec<LangInfo> = Vec::new();
        let mut merged: Vec<BTreeMap<String, Value>> = Vec::new();
        for f in files {
            let i = match langs.iter().position(|l| l.lang == f.lang) {
                Some(i) => i,
                None => {
                    langs.push(LangInfo {
                        lang: f.lang.clone(),
                        name: String::new(),
                    });
                    merged.push(BTreeMap::new());
                    langs.len() - 1
                }
            };
            if !f.name.trim().is_empty() {
                langs[i].name = f.name.trim().to_string();
            }
            merged[i].extend(f.messages);
        }
        for l in &mut langs {
            if l.name.is_empty() {
                l.name = l.lang.clone();
            }
        }
        let messages = langs
            .iter()
            .zip(merged)
            .map(|(l, m)| {
                let body = serde_json::to_string(&m).expect("messages serialize");
                (l.lang.clone(), body)
            })
            .collect();
        let list = serde_json::to_string(&langs).expect("langs serialize");
        Self {
            langs,
            list,
            messages,
        }
    }

    pub fn langs(&self) -> &[LangInfo] {
        &self.langs
    }

    /// One language's messages as JSON.
    pub fn messages(&self, lang: &str) -> Option<&str> {
        self.messages
            .iter()
            .find(|(l, _)| l == lang)
            .map(|(_, s)| s.as_str())
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/i18n/{file}", get(serve))
}

async fn serve(State(st): State<AppState>, UrlPath(file): UrlPath<String>) -> Response {
    let packs = &st.i18n;
    let body = match file.as_str() {
        "langs.json" => &packs.list,
        f => match f.strip_suffix(".json").and_then(|l| packs.messages(l)) {
            Some(s) => s,
            None => return (StatusCode::NOT_FOUND, "not found\n").into_response(),
        },
    };
    let mut h = HeaderMap::new();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    (h, body.to_string()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_and_extra_packs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ja.json"),
            r#"{ "lang": "ja", "name": "日本語", "messages": { "계정": "アカウント" } }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("zz-en.json"),
            r#"{ "lang": "en", "messages": { "계정": "Users" } }"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.json"), "{ not json").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
        let p = Packs::load(dir.path());
        let langs: Vec<(&str, &str)> = p
            .langs()
            .iter()
            .map(|l| (l.lang.as_str(), l.name.as_str()))
            .collect();
        assert_eq!(
            langs,
            [("ko", "한국어"), ("en", "English"), ("ja", "日本語")]
        );
        let en: Value = serde_json::from_str(p.messages("en").unwrap()).unwrap();
        assert_eq!(
            en["계정"], "Users",
            "an extra pack overrides a built-in message"
        );
        assert!(p.messages("fr").is_none());
    }

    #[test]
    fn missing_folder_gives_the_built_in_packs() {
        let p = Packs::load(Path::new("/no/such/folder"));
        assert_eq!(p.langs().len(), 2);
        assert_eq!(p.messages(SOURCE), Some("{}"));
    }

    #[test]
    fn bad_packs_are_refused() {
        for bad in [
            r#"{ "lang": "EN" }"#,
            r#"{ "lang": "en", "messages": { "a": 1 } }"#,
            r#"{ "lang": "en", "messages": { "a": { "one": "x" } } }"#,
            r#"{ "lang": "en", "messages": { "a": { "other": "x", "lots": "y" } } }"#,
            r#"{ "lang": "en", "extra": true }"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(
            parse(r#"{ "lang": "pt-BR", "messages": { "a": { "one": "x", "other": "y" } } }"#)
                .is_ok()
        );
    }
}

#[cfg(test)]
mod reason_tests {
    /// Every `Reason` the server can send has a code in `web/src/api.ts`, whose `Record<Reason,
    /// …>` in `web/src/lib/errors.ts` then makes the console give it a message (§26).
    #[test]
    fn the_console_knows_every_reason() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let rust = std::fs::read_to_string(root.join("crates/daemun-core/src/reason.rs")).unwrap();
        let body = rust
            .split_once("pub enum Reason {")
            .unwrap()
            .1
            .split_once("\n}")
            .unwrap()
            .0;
        let codes: Vec<String> = body
            .lines()
            .filter_map(|l| {
                let l = l.strip_prefix("    ")?;
                let name: String = l
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                (name.starts_with(|c: char| c.is_ascii_uppercase())).then_some(name)
            })
            .map(|name| {
                let mut snake = String::new();
                for (i, c) in name.chars().enumerate() {
                    if c.is_ascii_uppercase() && i > 0 {
                        snake.push('_');
                    }
                    snake.push(c.to_ascii_lowercase());
                }
                snake
            })
            .collect();
        assert!(codes.len() > 30, "{codes:?}");
        let ts = std::fs::read_to_string(root.join("web/src/api.ts")).unwrap();
        let union = ts
            .split_once("export type Reason =")
            .unwrap()
            .1
            .split_once(';')
            .unwrap()
            .0;
        for code in &codes {
            assert!(
                union.contains(&format!("\"{code}\"")),
                "web/src/api.ts `Reason` lacks \"{code}\""
            );
        }
        let listed = union.matches('"').count() / 2;
        assert_eq!(
            listed,
            codes.len(),
            "web/src/api.ts lists codes the server has not"
        );
    }
}
