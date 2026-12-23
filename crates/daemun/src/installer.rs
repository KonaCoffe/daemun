//! `daemun install-config`, hidden: the Windows MSI runs it to write config.toml from the
//! values setup.exe asked for (docs/DESIGN.md §14.3).
//!
//! Values come as `key=value`, so an installer can pass every key and leave some empty:
//! `port=2222 web=127.0.0.1:8022 cert=C:\x\web.crt| key=C:\x\web.key| remote=10.0.0.0/8 update=1`. An empty
//! value changes nothing, and one trailing `|` is dropped (in the MSI it keeps a path's last
//! backslash from escaping the closing quote). An existing config.toml is left alone unless
//! `update=1`, so repairs and upgrades keep what the administrator changed since.

use anyhow::bail;
use daemun_core::config::{Config, DataDir, InstallSettings, check_port};

/// The settings, and whether an existing config.toml may change.
fn parse(values: &[String]) -> anyhow::Result<(InstallSettings, bool)> {
    let mut s = InstallSettings::default();
    let mut update = false;
    for item in values {
        let Some((key, value)) = item.split_once('=') else {
            bail!("{item:?} is not key=value");
        };
        let value = value.strip_suffix('|').unwrap_or(value).trim();
        if value.is_empty() {
            continue;
        }
        match key {
            "port" => s.port = Some(check_port(value)?),
            "web" => s.web = Some(value.to_string()),
            "cert" => s.tls_cert = Some(value.into()),
            "key" => s.tls_key = Some(value.into()),
            "remote" => s.remote = Some(value.to_string()),
            "update" => update = value == "1",
            _ => bail!("unknown setting {key:?}"),
        }
    }
    Ok((s, update))
}

pub fn run(dir: &DataDir, values: &[String]) -> anyhow::Result<()> {
    let (settings, update) = parse(values)?;
    let path = dir.config_file();
    let exists = path.exists();
    if exists && !update {
        println!("kept {}", path.display());
        return Ok(());
    }
    let mut cfg = if exists {
        Config::load(dir)?
    } else {
        Config::default()
    };
    cfg.apply_install(&settings)?;
    cfg.save(dir)?;
    let what = if exists { "updated" } else { "wrote" };
    println!("{what} {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn empty_values_change_nothing() {
        let (s, update) = parse(&args(&[
            "port=", "web=", "cert=|", "key=|", "remote=", "update=",
        ]))
        .unwrap();
        assert_eq!(s, InstallSettings::default());
        assert!(!update);
    }

    #[test]
    fn the_msi_bar_is_dropped_from_paths() {
        let (s, _) = parse(&args(&[r"cert=C:\tls\|", "port=2022"])).unwrap();
        assert_eq!(s.tls_cert.unwrap().to_str(), Some(r"C:\tls\"));
        assert_eq!(s.port, Some(2022));
    }

    #[test]
    fn a_new_config_takes_the_values_and_an_old_one_only_on_update() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path());
        run(
            &dir,
            &args(&["port=2022", "web=127.0.0.1:9022", "remote=10.1.0.0/16"]),
        )
        .unwrap();
        let cfg = Config::load(&dir).unwrap();
        assert_eq!(cfg.firewall.remote, "10.1.0.0/16");
        assert_eq!(
            (cfg.server.port, cfg.web.listen.as_str()),
            (2022, "127.0.0.1:9022")
        );

        run(&dir, &args(&["port=2023"])).unwrap();
        assert_eq!(Config::load(&dir).unwrap().server.port, 2022);
        run(&dir, &args(&["port=2023", "update=1"])).unwrap();
        let cfg = Config::load(&dir).unwrap();
        assert_eq!(
            (cfg.server.port, cfg.web.listen.as_str()),
            (2023, "127.0.0.1:9022")
        );
    }

    #[test]
    fn a_bad_combination_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path());
        assert!(run(&dir, &args(&["web=0.0.0.0:8022"])).is_err());
        assert!(run(&dir, &args(&["remote=office"])).is_err());
        assert!(!dir.config_file().exists());
        assert!(run(&dir, &args(&["colour=blue"])).is_err());
    }
}
