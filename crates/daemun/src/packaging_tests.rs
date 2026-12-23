//! The MSI, .deb and .rpm (docs/DESIGN.md §14.3) carry files that repeat what the code does.
//! These tests keep them equal. The packaged systemd units are made from the hand-install
//! units in `packaging/linux/`; after changing one of those, refresh them with
//!
//!     DAEMUN_BLESS=1 cargo test -p daemun packaging

use std::path::{Path, PathBuf};

use daemun_core::firewall;

use crate::service::{
    PACKAGED_UNITS, SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME, SERVICE_FAILURE_RESET_SECS,
    SERVICE_NAME, SERVICE_RESTART_SECS,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    let text =
        std::fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    // A Windows checkout may turn LF into CRLF.
    text.replace("\r\n", "\n")
}

/// Compares `rel` with `expected`, or rewrites it when `DAEMUN_BLESS` is set.
fn check(rel: &str, expected: &str) {
    let path = repo_root().join(rel);
    if std::env::var_os("DAEMUN_BLESS").is_some() {
        std::fs::write(&path, expected).unwrap();
        return;
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        actual == expected,
        "{rel} is out of date with the code that makes it.\n\
         Run `DAEMUN_BLESS=1 cargo test -p daemun packaging` and commit the result.\n\
         --- expected ---\n{expected}"
    );
}

/// The packaged unit: the hand-install unit with its install notes replaced by a line on
/// where it comes from, and the binary where the package puts it.
fn packaged_unit(manual: &str, name: &str) -> String {
    let body: String = manual
        .lines()
        .skip_while(|l| l.starts_with('#'))
        .map(|l| format!("{}\n", l.replace("/usr/local/bin/", "/usr/bin/")))
        .collect();
    format!(
        "# {name}.service as the .deb and .rpm install it (docs/DESIGN.md §14.3). Made from\n\
         # packaging/linux/{name}.service by `DAEMUN_BLESS=1 cargo test -p daemun packaging`;\n\
         # change that file, not this one. Local changes: `systemctl edit {name}`.\n{body}"
    )
}

#[test]
fn packaged_units_match_the_hand_install_units() {
    for name in ["daemun", "daemun-agent"] {
        let manual = read(&format!("packaging/linux/{name}.service"));
        let unit = packaged_unit(&manual, name);
        assert!(unit.contains(&format!("ExecStart=/usr/bin/{name} run")));
        check(&format!("packaging/linux/package/{name}.service"), &unit);
    }
}

/// The unit's data folder is the Linux default the CLI uses without flags, so
/// `sudo -u daemun daemun admin setup-code` reaches the packaged server.
#[test]
fn packaged_unit_uses_the_default_data_folder() {
    let unit = read("packaging/linux/package/daemun.service");
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = daemun_core::config::DataDir::system_default();
        let line = format!("Environment=DAEMUN_DATA_DIR={}", dir.path().display());
        assert!(unit.lines().any(|l| l == line), "no line {line:?}");
    }
    assert!(unit.contains("Environment=DAEMUN_DATA_DIR=/var/lib/daemun\n"));
    assert!(unit.contains("User=daemun\n"));
}

#[test]
fn packages_install_the_unit_where_service_looks_for_it() {
    let manifest = read("crates/daemun/Cargo.toml");
    assert!(manifest.contains(&format!("dest = \"{}\"", PACKAGED_UNITS[0])));
    assert!(manifest.contains("unit-scripts = \"../../packaging/linux/package/\""));
    for script in ["packaging/debian/postinst", "packaging/rpm/post-install.sh"] {
        let text = read(script);
        for want in [
            "for account in daemun daemun-agent; do",
            "useradd --system --user-group --home-dir /var/lib/$account",
            "install -d -o \"$account\" -g \"$account\" -m 0700 \"/var/lib/$account\"",
        ] {
            assert!(text.contains(want), "{script} lacks {want}");
        }
    }
}

/// WiX reads `wix/main.wxs` as strict XML in its declared windows-1252: an XML comment
/// cannot hold `--`, and a byte outside ASCII would be read as another character.
#[test]
fn msi_source_is_plain_xml() {
    let wxs = read("crates/daemun/wix/main.wxs");
    assert!(wxs.is_ascii(), "wix/main.wxs has characters outside ASCII");
    for comment in wxs.split("<!--").skip(1) {
        let (body, _) = comment.split_once("-->").expect("an XML comment is closed");
        assert!(
            !body.contains("--") && !body.ends_with('-'),
            "an XML comment in wix/main.wxs holds `--`: {body}"
        );
    }
}

/// `wix/main.wxs` repeats what `service install` sets through the SCM API.
#[test]
fn msi_service_matches_service_install() {
    let wxs = read("crates/daemun/wix/main.wxs");
    let [first, second, later] = SERVICE_RESTART_SECS.map(|s| s * 1000);
    let expect = [
        format!("Name='{SERVICE_NAME}'"),
        format!("DisplayName='{SERVICE_DISPLAY_NAME}'"),
        format!("Description='{SERVICE_DESCRIPTION}'"),
        "Account='LocalSystem'".to_string(),
        "Start='auto'".to_string(),
        "ErrorControl='normal'".to_string(),
        "Type='ownProcess'".to_string(),
        // set_failure_actions_on_non_crash_failures(true)
        "FailureActionsWhen='failedToStopOrReturnedError'".to_string(),
        format!(
            "failure {SERVICE_NAME} reset= {SERVICE_FAILURE_RESET_SECS} actions= \
             restart/{first}/restart/{second}/restart/{later}"
        ),
        // The default data folder, which the CLI also finds without flags.
        "Arguments='service run'".to_string(),
        format!(
            "<ServiceControl Id='DaemunStop' Name='{SERVICE_NAME}' Stop='both' Remove='uninstall'"
        ),
        format!("<ServiceControl Id='DaemunStart' Name='{SERVICE_NAME}' Start='install'"),
        "<Directory Id='APPLICATIONFOLDER' Name='Daemun'>".to_string(),
        "Name='daemun.exe'".to_string(),
        "Name='daemun-agent.exe'".to_string(),
        // Uninstall removes the rules the server made, and only those.
        format!("Remove-NetFirewallRule -Group {}", firewall::GROUP),
        // installer.rs reads these keys.
        "install-config \"port=[DAEMUN_PORT]\" \"web=[DAEMUN_WEB]\" \"cert=[DAEMUN_WEB_CERT]|\" \
         \"key=[DAEMUN_WEB_KEY]|\" \"remote=[DAEMUN_REMOTE]\" \"update=[DAEMUN_UPDATE]\""
            .to_string(),
    ];
    for e in &expect {
        assert!(wxs.contains(e.as_str()), "wix/main.wxs lacks {e}");
    }
}

/// setup.exe passes the properties the MSI declares.
#[test]
fn setup_passes_the_msi_properties() {
    let wxs = read("crates/daemun/wix/main.wxs");
    let setup = read("crates/daemun-setup/src/app.rs");
    for name in [
        "DAEMUN_PORT",
        "DAEMUN_WEB",
        "DAEMUN_WEB_CERT",
        "DAEMUN_WEB_KEY",
        "DAEMUN_REMOTE",
        "DAEMUN_UPDATE",
    ] {
        assert!(
            wxs.contains(&format!("<Property Id='{name}' Secure='yes' />")),
            "wix/main.wxs does not declare {name}"
        );
        assert!(
            setup.contains(&format!("\"{name}\"")),
            "daemun-setup does not pass {name}"
        );
    }
    let install = read("crates/daemun-setup/src/install.rs");
    assert!(install.contains(&format!("const SERVICE: &str = \"{SERVICE_NAME}\";")));
}
