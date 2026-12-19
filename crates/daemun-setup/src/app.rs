//! The screens.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use daemun_core::admins::validate_password;
use daemun_core::config::{Config, InstallSettings, WEB_OFF, check_port, check_web_listen};
use daemun_core::users::validate_name;
use egui::{Color32, FontFamily, RichText, Ui, vec2};

use crate::install::{self, Action, Found, NewAdmin, Outcome, Stage, VERSION};
use crate::text::{EN, KO, Text};
use crate::window;

// design/README.md
const GUNCHUNG: Color32 = Color32::from_rgb(0x2B, 0x3F, 0x7E);
const SEOKGANJU: Color32 = Color32::from_rgb(0x8A, 0x3A, 0x2B);
const INK: Color32 = Color32::from_rgb(0x1E, 0x24, 0x22);
const INK_SOFT: Color32 = Color32::from_rgb(0x4F, 0x5A, 0x56);
const PLASTER: Color32 = Color32::from_rgb(0xE8, 0xEC, 0xEA);
const PLASTER_DEEP: Color32 = Color32::from_rgb(0xDC, 0xE2, 0xDF);
const PAPER: Color32 = Color32::from_rgb(0xF6, 0xF8, 0xF7);
const LINE: Color32 = Color32::from_rgb(0xC9, 0xD1, 0xCD);
const MARK: &[u8] = include_bytes!("../../../docs/brand/mark.png");

#[derive(Clone, PartialEq)]
enum Page {
    Welcome,
    /// Installed already, or settings are left: what to do with them.
    Choose,
    Server,
    Console,
    Admin,
    Review,
    Installing,
    Done,
    Removed,
    Failed(String),
    Newer(String),
    Manual,
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Keep,
    Change,
    Remove,
}

/// The settings as typed.
#[derive(Clone, PartialEq)]
struct Form {
    port: String,
    web_on: bool,
    web_port: String,
    web_open: bool,
    /// The address the console listens on when open to other computers.
    open_ip: IpAddr,
    cert: String,
    key: String,
}

impl Form {
    fn from(cfg: &Config) -> Self {
        let web = check_web_listen(&cfg.web.listen)
            .unwrap_or_else(|_| SocketAddr::from((Ipv4Addr::LOCALHOST, 8022)));
        let path = |p: &Option<std::path::PathBuf>| {
            p.as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        };
        Self {
            port: cfg.server.port.to_string(),
            web_on: cfg.web.enabled,
            web_port: web.port().to_string(),
            web_open: !web.ip().is_loopback(),
            open_ip: if web.ip().is_loopback() {
                Ipv4Addr::UNSPECIFIED.into()
            } else {
                web.ip()
            },
            cert: path(&cfg.web.tls_cert),
            key: path(&cfg.web.tls_key),
        }
    }

    fn port(&self) -> Option<u16> {
        check_port(&self.port).ok()
    }

    fn web_port(&self) -> Option<u16> {
        check_port(&self.web_port).ok()
    }

    fn web(&self) -> String {
        if !self.web_on {
            return WEB_OFF.into();
        }
        let ip = if self.web_open {
            self.open_ip
        } else {
            Ipv4Addr::LOCALHOST.into()
        };
        SocketAddr::new(ip, self.web_port().unwrap_or(0)).to_string()
    }

    fn tls(&self) -> bool {
        self.web_on && self.web_open
    }

    /// A path for config.toml: a file that exists, with no quote to break the MSI's line.
    fn file_ok(path: &str) -> bool {
        !path.contains('"') && Path::new(path.trim()).is_file()
    }

    /// Everything, for a new config.toml.
    fn settings(&self) -> InstallSettings {
        let tls = self.tls();
        InstallSettings {
            port: self.port(),
            web: Some(self.web()),
            tls_cert: tls.then(|| self.cert.trim().into()),
            tls_key: tls.then(|| self.key.trim().into()),
        }
    }
}

struct App {
    t: &'static Text,
    page: Page,
    found: Found,
    /// config.toml as it is, or the defaults.
    config: Config,
    /// Whether a config.toml exists, and whether it could be read.
    has_config: bool,
    readable: bool,
    form: Form,
    /// The form as the settings stand: a change writes only what differs.
    start: Form,
    choice: Choice,
    admins: Vec<String>,
    add_admin: bool,
    admin_name: String,
    password: String,
    password_again: String,
    terminal: bool,
    /// The port last tried, and whether it was taken.
    port_busy: (String, bool),
    result: Option<Receiver<Result<Outcome, String>>>,
    mark: egui::TextureHandle,
    #[cfg(debug_assertions)]
    shot: Option<(String, u32)>,
}

fn decode(bytes: &[u8]) -> image::RgbaImage {
    image::load_from_memory(bytes)
        .expect("built-in image")
        .to_rgba8()
}

/// Windows' own fonts. Malgun Gothic holds the Korean text and comes second, because it
/// draws a backslash as the won sign.
fn fonts(ctx: &egui::Context) -> Result<(), String> {
    let mut fonts = egui::FontDefinitions::empty();
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    for (name, file, family) in [
        ("segoe", "segoeui.ttf", FontFamily::Proportional),
        ("malgun", "malgun.ttf", FontFamily::Proportional),
        ("consolas", "consola.ttf", FontFamily::Monospace),
        ("malgun", "malgun.ttf", FontFamily::Monospace),
    ] {
        if !fonts.font_data.contains_key(name) {
            let Ok(bytes) = std::fs::read(format!(r"{root}\Fonts\{file}")) else {
                continue;
            };
            fonts
                .font_data
                .insert(name.into(), Arc::new(egui::FontData::from_owned(bytes)));
        }
        fonts.families.entry(family).or_default().push(name.into());
    }
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        if fonts.families.get(&family).is_none_or(|f| f.is_empty()) {
            return Err(format!("no font for {family:?} in {root}\\Fonts"));
        }
    }
    ctx.set_fonts(fonts);
    Ok(())
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(14.0, 6.0);
        s.spacing.interact_size.y = 28.0;
        s.visuals.selection.bg_fill = GUNCHUNG;
        s.visuals.selection.stroke.color = Color32::WHITE;
        s.visuals.extreme_bg_color = PAPER;
        s.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, LINE);
        s.visuals.widgets.noninteractive.bg_stroke.color = LINE;
    });
}

/// The primary language of the Windows display language.
fn ui_language() -> u16 {
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: takes no arguments and returns a language identifier.
    unsafe { GetUserDefaultUILanguage() & 0x3ff }
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(21.0).color(INK));
    ui.add_space(12.0);
}

fn field(ui: &mut Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(text).color(INK));
}

fn note(ui: &mut Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).wrap());
}

fn bad(ui: &mut Ui, text: &str) {
    note(ui, text, SEOKGANJU);
}

fn input(ui: &mut Ui, value: &mut String, width: f32, password: bool) {
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(width)
            .password(password)
            .margin(vec2(10.0, 7.0)),
    );
}

/// A track as wide as the page, so the bar reads as one from the start.
fn progress_bar(ui: &mut Ui, done: f32) {
    ui.label(
        RichText::new(format!("{:.0}%", done * 100.0))
            .size(13.0)
            .color(INK_SOFT),
    );
    let size = vec2(ui.available_width(), 8.0);
    let (track, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(track, 4.0, PLASTER_DEEP);
    let mut filled = track;
    filled.set_width(track.width() * done.clamp(0.0, 1.0));
    ui.painter().rect_filled(filled, 4.0, GUNCHUNG);
}

fn primary(ui: &mut Ui, label: &str, enabled: bool) -> bool {
    let button = egui::Button::new(RichText::new(label).color(Color32::WHITE))
        .fill(GUNCHUNG)
        .min_size(vec2(84.0, 34.0));
    ui.add_enabled(enabled, button).clicked()
}

fn plain(ui: &mut Ui, label: &str) -> bool {
    ui.add(egui::Button::new(label).min_size(vec2(84.0, 34.0)))
        .clicked()
}

/// A path field with a file picker.
fn file(ui: &mut Ui, t: &Text, label: &str, value: &mut String) {
    field(ui, label);
    ui.horizontal(|ui| {
        let width = ui.available_width() - 110.0;
        input(ui, value, width, false);
        if ui.button(t.browse).clicked()
            && let Some(path) = rfd::FileDialog::new().pick_file()
        {
            *value = path.display().to_string();
        }
    });
    if !value.trim().is_empty() && !Form::file_ok(value) {
        bad(ui, t.file_missing);
    }
}

impl App {
    fn new(ctx: &egui::Context) -> Result<Self, String> {
        fonts(ctx)?;
        style(ctx);
        let found = install::found();
        let current = install::current_config();
        let readable = current.is_ok();
        let has_config = !matches!(current, Ok(None));
        let config = current.ok().flatten().unwrap_or_default();
        let form = Form::from(&config);
        let page = match &found {
            Found::Nothing => Page::Welcome,
            Found::Data | Found::Older | Found::Same => Page::Choose,
            Found::Newer(v) => Page::Newer(v.clone()),
            Found::Manual => Page::Manual,
        };
        let admins = install::admins();
        let korean = ui_language() == 0x12; // LANG_KOREAN
        #[allow(unused_mut)]
        let mut app = Self {
            t: if korean { &KO } else { &EN },
            page,
            found,
            config,
            has_config,
            readable,
            start: form.clone(),
            form,
            choice: Choice::Keep,
            add_admin: admins.is_empty(),
            admins,
            admin_name: "admin".into(),
            password: String::new(),
            password_again: String::new(),
            terminal: false,
            port_busy: Default::default(),
            result: None,
            mark: {
                let mark = decode(MARK);
                let size = [mark.width() as usize, mark.height() as usize];
                ctx.load_texture(
                    "mark",
                    egui::ColorImage::from_rgba_unmultiplied(size, &mark),
                    egui::TextureOptions::LINEAR,
                )
            },
            #[cfg(debug_assertions)]
            shot: std::env::var("DAEMUN_SETUP_SHOT").ok().map(|p| (p, 0)),
        };
        #[cfg(debug_assertions)]
        app.preview();
        Ok(app)
    }

    fn installed(&self) -> bool {
        matches!(self.found, Found::Older | Found::Same)
    }

    /// Whether `port` is taken. The installed service may hold its own.
    fn taken(&mut self, port: u16, own: u16) -> bool {
        let key = format!("{port}/{own}");
        if self.port_busy.0 != key {
            let taken = !(self.installed() && port == own)
                && std::net::TcpListener::bind(("0.0.0.0", port)).is_err();
            self.port_busy = (key, taken);
        }
        self.port_busy.1
    }

    fn server_ok(&mut self) -> bool {
        match self.form.port() {
            Some(p) => !self.taken(p, self.config.server.port),
            None => false,
        }
    }

    /// The config.toml this run would leave, or why it cannot.
    fn result_config(&self) -> Result<Config, String> {
        let mut cfg = self.config.clone();
        cfg.apply_install(&self.form.settings())
            .map_err(|e| format!("{e:#}"))?;
        Ok(cfg)
    }

    fn console_ok(&self) -> bool {
        let f = &self.form;
        if !f.web_on {
            return true;
        }
        let tls = !f.tls() || (Form::file_ok(&f.cert) && Form::file_ok(&f.key));
        f.web_port().is_some() && f.web_port() != f.port() && tls && self.result_config().is_ok()
    }

    fn admin_ok(&self) -> bool {
        if !self.add_admin {
            return true;
        }
        let name = self.admin_name.trim();
        validate_name(name).is_ok()
            && !self.admins.iter().any(|a| a.eq_ignore_ascii_case(name))
            && validate_password(&self.password).is_ok()
            && self.password == self.password_again
    }

    /// The admin page comes only with the console on.
    fn asks_admin(&self) -> bool {
        self.form.web_on
    }

    /// The MSI's public properties for this run.
    fn properties(&self) -> Vec<(&'static str, String)> {
        let mut p = Vec::new();
        if self.has_config && self.choice != Choice::Change {
            return p;
        }
        // A new file takes every answer; a changed one only what was touched.
        let new = !self.has_config;
        let (f, s) = (&self.form, &self.start);
        if new || f.port != s.port {
            p.push(("DAEMUN_PORT", f.port.trim().to_string()));
        }
        if new || f.web() != s.web() {
            p.push(("DAEMUN_WEB", f.web()));
        }
        if f.tls() && (new || f.cert != s.cert || f.key != s.key || !s.tls()) {
            p.push(("DAEMUN_WEB_CERT", f.cert.trim().to_string()));
            p.push(("DAEMUN_WEB_KEY", f.key.trim().to_string()));
        }
        if !new {
            p.push(("DAEMUN_UPDATE", "1".into()));
        }
        p
    }

    fn new_admin(&self) -> Option<NewAdmin> {
        (self.choice != Choice::Remove && self.asks_admin() && self.add_admin).then(|| NewAdmin {
            name: self.admin_name.trim().to_string(),
            password: self.password.clone(),
            terminal: self.terminal,
        })
    }

    fn start_install(&mut self, ctx: &egui::Context) {
        let action = match self.choice {
            Choice::Remove => Action::Remove,
            _ => Action::Install {
                properties: self.properties(),
                admin: self.new_admin(),
            },
        };
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(install::run(action));
            ctx.request_repaint();
        });
        self.result = Some(rx);
        self.page = Page::Installing;
    }

    fn console_url(&self) -> String {
        let scheme = if self.config_after().web.tls_cert.is_some() {
            "https"
        } else {
            "http"
        };
        let port = self.form.web_port().unwrap_or(8022);
        format!("{scheme}://localhost:{port}/")
    }

    /// The settings after the run, for the last screens.
    fn config_after(&self) -> Config {
        if self.has_config && self.choice != Choice::Change {
            return self.config.clone();
        }
        self.result_config().unwrap_or_else(|_| self.config.clone())
    }

    fn choose(&mut self, ui: &mut Ui) {
        let t = self.t;
        let installed = self.installed();
        title(ui, if installed { t.again } else { t.existing });
        let keep = match self.found {
            Found::Older => t.keep_update,
            Found::Same => t.keep,
            _ => t.keep_install,
        };
        ui.radio_value(&mut self.choice, Choice::Keep, keep);
        ui.add_enabled_ui(self.readable, |ui| {
            ui.radio_value(&mut self.choice, Choice::Change, t.redo);
        });
        if installed {
            ui.radio_value(&mut self.choice, Choice::Remove, t.remove);
        }
        ui.add_space(10.0);
        match self.choice {
            Choice::Keep => {}
            Choice::Change => note(ui, t.redo_note, INK_SOFT),
            Choice::Remove => note(ui, t.remove_note, INK_SOFT),
        }
        if !self.readable {
            bad(ui, t.unreadable);
        }
        note(
            ui,
            &install::data_dir().path().display().to_string(),
            INK_SOFT,
        );
    }

    fn server(&mut self, ui: &mut Ui) {
        let t = self.t;
        title(ui, t.server);
        field(ui, t.port);
        input(ui, &mut self.form.port, 120.0, false);
        match self.form.port() {
            None => bad(ui, t.port_range),
            Some(p) if self.taken(p, self.config.server.port) => bad(ui, t.port_used),
            Some(_) => {}
        }
        ui.add_space(12.0);
        if self.config.firewall.manage {
            note(ui, t.firewall_note, INK_SOFT);
        }
    }

    fn console(&mut self, ui: &mut Ui) {
        let t = self.t;
        title(ui, t.console);
        ui.checkbox(&mut self.form.web_on, t.web_on);
        if !self.form.web_on {
            return;
        }
        field(ui, t.web_port);
        input(ui, &mut self.form.web_port, 120.0, false);
        match self.form.web_port() {
            None => bad(ui, t.port_range),
            Some(p) if Some(p) == self.form.port() => bad(ui, t.port_same),
            Some(_) => {}
        }
        ui.add_space(8.0);
        ui.checkbox(&mut self.form.web_open, t.web_open);
        if !self.form.web_open {
            note(ui, t.web_local, INK_SOFT);
            return;
        }
        file(ui, t, t.cert, &mut self.form.cert);
        file(ui, t, t.key, &mut self.form.key);
    }

    fn admin(&mut self, ui: &mut Ui) {
        let t = self.t;
        title(ui, t.admin);
        if !self.admins.is_empty() {
            note(
                ui,
                &format!("{} ({})", t.admins_kept, self.admins.join(", ")),
                INK_SOFT,
            );
            ui.checkbox(&mut self.add_admin, t.add_admin);
            if !self.add_admin {
                return;
            }
        }
        field(ui, t.admin_name);
        input(ui, &mut self.admin_name, 240.0, false);
        let name = self.admin_name.trim();
        if validate_name(name).is_err() {
            bad(ui, t.admin_name_bad);
        } else if self.admins.iter().any(|a| a.eq_ignore_ascii_case(name)) {
            bad(ui, t.admin_exists);
        }
        field(ui, t.password);
        input(ui, &mut self.password, 240.0, true);
        if !self.password.is_empty() && validate_password(&self.password).is_err() {
            bad(ui, t.password_short);
        }
        field(ui, t.password_again);
        input(ui, &mut self.password_again, 240.0, true);
        if !self.password_again.is_empty() && self.password != self.password_again {
            bad(ui, t.password_differs);
        }
        ui.add_space(8.0);
        ui.checkbox(&mut self.terminal, t.terminal);
    }

    fn review(&mut self, ui: &mut Ui) {
        let t = self.t;
        title(ui, t.review);
        let cfg = self.config_after();
        let kept = self.has_config && self.choice != Choice::Change;
        let web = if !cfg.web.enabled {
            t.web_off.to_string()
        } else {
            cfg.web.listen.clone()
        };
        let admin = match self.new_admin() {
            Some(a) => a.name,
            None => t.admin_none.into(),
        };
        let mut rows = vec![
            (t.program, install::program_dir().display().to_string()),
            (t.data, install::data_dir().path().display().to_string()),
            (t.service, t.service_value.into()),
        ];
        if kept {
            rows.push((t.port, t.keep_config.into()));
        } else {
            rows.push((t.port, cfg.server.port.to_string()));
            rows.push((t.console, web));
        }
        rows.push((t.admin, admin));
        for (name, value) in rows {
            field(ui, name);
            note(ui, &value, INK_SOFT);
        }
    }

    fn side(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.mark).fit_to_exact_size(vec2(40.0, 40.0)));
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new("Daemun").size(19.0).color(INK));
            ui.label(RichText::new("대문").size(15.0).color(INK_SOFT));
        });
        ui.add_space(28.0);
        let t = self.t;
        let mut steps = vec![(Page::Server, t.server), (Page::Console, t.console)];
        if self.asks_admin() {
            steps.push((Page::Admin, t.admin));
        }
        steps.push((Page::Review, t.review));
        if self.choice != Choice::Keep || self.found == Found::Nothing {
            for (page, name) in steps {
                let color = if page == self.page {
                    GUNCHUNG
                } else {
                    INK_SOFT
                };
                let mark = if page == self.page { "▸ " } else { "   " };
                ui.label(
                    RichText::new(format!("{mark}{name}"))
                        .size(14.0)
                        .color(color),
                );
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.label(RichText::new(VERSION).size(12.0).color(INK_SOFT));
        });
    }

    fn content(&mut self, ui: &mut Ui) {
        let t = self.t;
        match self.page.clone() {
            Page::Welcome => {
                ui.add_space(80.0);
                title(ui, t.welcome);
                note(ui, t.welcome_note, INK_SOFT);
            }
            Page::Newer(version) => {
                ui.add_space(70.0);
                title(ui, t.newer);
                note(ui, &format!("{version} > {VERSION}"), INK_SOFT);
            }
            Page::Manual => {
                ui.add_space(60.0);
                title(ui, t.manual);
                note(ui, t.manual_note, INK_SOFT);
            }
            Page::Choose => self.choose(ui),
            Page::Server => self.server(ui),
            Page::Console => self.console(ui),
            Page::Admin => self.admin(ui),
            Page::Review => self.review(ui),
            Page::Installing => {
                ui.add_space(90.0);
                let now = install::progress();
                title(
                    ui,
                    match now.stage {
                        Stage::Installing => t.installing,
                        Stage::Removing => t.removing,
                        Stage::Admin => t.adding_admin,
                        Stage::Starting => t.starting,
                    },
                );
                let (from, to) = match now.stage {
                    Stage::Installing => (0.0, 0.8),
                    Stage::Removing => (0.0, 1.0),
                    Stage::Admin => (0.8, 0.85),
                    Stage::Starting => (0.85, 1.0),
                };
                progress_bar(ui, from + (to - from) * now.done);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            Page::Removed => {
                ui.add_space(70.0);
                title(ui, t.removed);
                note(ui, t.removed_kept, INK_SOFT);
                note(
                    ui,
                    &install::data_dir().path().display().to_string(),
                    INK_SOFT,
                );
            }
            Page::Done => {
                ui.add_space(50.0);
                title(ui, t.done);
                let cfg = self.config_after();
                if cfg.web.enabled {
                    field(ui, t.console);
                    ui.label(
                        RichText::new(self.console_url())
                            .monospace()
                            .color(GUNCHUNG),
                    );
                }
                field(ui, t.done_sftp);
                ui.label(
                    RichText::new(format!("sftp -P {} <account>@<host>", cfg.server.port))
                        .monospace()
                        .color(INK),
                );
                ui.add_space(12.0);
                note(ui, t.done_cli, INK_SOFT);
            }
            Page::Failed(why) => {
                ui.add_space(50.0);
                title(ui, t.failed);
                ui.add(egui::Label::new(RichText::new(why).monospace().size(12.0)).wrap());
            }
        }
    }

    /// The page after the console settings.
    fn after_console(&self) -> Page {
        if self.asks_admin() {
            Page::Admin
        } else {
            Page::Review
        }
    }

    fn footer(&mut self, ui: &mut Ui) {
        let t = self.t;
        let ctx = ui.ctx().clone();
        let close = || ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ui.horizontal_centered(|ui| {
            let cancellable = matches!(
                self.page,
                Page::Welcome
                    | Page::Choose
                    | Page::Server
                    | Page::Console
                    | Page::Admin
                    | Page::Review
            );
            let cancel = egui::Button::new(RichText::new(t.cancel).color(INK_SOFT)).frame(false);
            if cancellable && ui.add(cancel).clicked() {
                close();
            }
            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| match self.page.clone() {
                    Page::Welcome => {
                        if primary(ui, t.next, true) {
                            self.page = Page::Server;
                        }
                    }
                    Page::Choose => match self.choice {
                        Choice::Keep => {
                            let label = match self.found {
                                Found::Older => t.update,
                                Found::Same => t.reinstall,
                                _ => t.install,
                            };
                            if primary(ui, label, true) {
                                // Existing settings, and no admin unless none exists.
                                self.add_admin = false;
                                self.start_install(&ctx);
                            }
                        }
                        Choice::Remove => {
                            if primary(ui, t.remove, true) {
                                self.start_install(&ctx);
                            }
                        }
                        Choice::Change => {
                            if primary(ui, t.next, self.readable) {
                                self.form = self.start.clone();
                                self.port_busy = Default::default();
                                self.page = Page::Server;
                            }
                        }
                    },
                    Page::Server => {
                        let ok = self.server_ok();
                        if primary(ui, t.next, ok) {
                            self.page = Page::Console;
                        }
                        if plain(ui, t.back) {
                            self.page = if self.found == Found::Nothing {
                                Page::Welcome
                            } else {
                                Page::Choose
                            };
                        }
                    }
                    Page::Console => {
                        if primary(ui, t.next, self.console_ok()) {
                            self.page = self.after_console();
                        }
                        if plain(ui, t.back) {
                            self.page = Page::Server;
                        }
                    }
                    Page::Admin => {
                        if primary(ui, t.next, self.admin_ok()) {
                            self.page = Page::Review;
                        }
                        if plain(ui, t.back) {
                            self.page = Page::Console;
                        }
                    }
                    Page::Review => {
                        if primary(ui, t.install, true) {
                            self.start_install(&ctx);
                        }
                        if plain(ui, t.back) {
                            self.page = if self.asks_admin() {
                                Page::Admin
                            } else {
                                Page::Console
                            };
                        }
                    }
                    Page::Installing => {}
                    Page::Done => {
                        if self.config_after().web.enabled && primary(ui, t.open, true) {
                            // explorer.exe hands the address to the user's browser, which
                            // then does not run elevated.
                            let _ = std::process::Command::new("explorer.exe")
                                .arg(self.console_url())
                                .spawn();
                            close();
                        }
                        if plain(ui, t.close) {
                            close();
                        }
                    }
                    Page::Removed | Page::Failed(_) | Page::Newer(_) | Page::Manual => {
                        if plain(ui, t.close) {
                            close();
                        }
                    }
                },
            );
        });
    }

    fn language(&mut self, ui: &mut Ui) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            let korean = self.t.title == KO.title;
            egui::ComboBox::from_id_salt("language")
                .selected_text(if korean { "한국어" } else { "English" })
                .show_ui(ui, |ui| {
                    for (name, text, on) in [("한국어", &KO, korean), ("English", &EN, !korean)]
                    {
                        if ui.selectable_label(on, name).clicked() {
                            self.t = text;
                            ui.ctx()
                                .send_viewport_cmd(egui::ViewportCommand::Title(text.title.into()));
                        }
                    }
                });
        });
    }

    fn ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if let Some(result) = self.result.as_ref().and_then(|r| r.try_recv().ok()) {
            self.result = None;
            // The password is not needed any more.
            self.password.clear();
            self.password_again.clear();
            self.page = match result {
                Ok(Outcome::Installed) => Page::Done,
                Ok(Outcome::NotStarted) => Page::Failed(self.t.not_started.into()),
                Ok(Outcome::NoAdmin(why)) => {
                    Page::Failed(format!("{}\n\n{why}", self.t.admin_failed))
                }
                Ok(Outcome::Removed) => Page::Removed,
                Err(why) => Page::Failed(why),
            };
        }
        // Closing would stop the installation halfway: the window stays until the end.
        if self.page == Page::Installing && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        egui::Panel::left("side")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(232.0)
            .frame(egui::Frame::new().fill(PLASTER_DEEP).inner_margin(18))
            .show(ui, |ui| self.side(ui));
        let frame = |y| {
            egui::Frame::new()
                .fill(PLASTER)
                .inner_margin(egui::Margin::symmetric(30, y))
        };
        egui::Panel::bottom("footer")
            .resizable(false)
            .exact_size(62.0)
            .frame(frame(12))
            .show(ui, |ui| self.footer(ui));
        egui::CentralPanel::default()
            .frame(frame(18))
            .show(ui, |ui| {
                self.language(ui);
                egui::ScrollArea::vertical().show(ui, |ui| self.content(ui));
            });
        #[cfg(debug_assertions)]
        self.screenshot(&ctx);
    }
}

/// Looking at one screen from a debug build: `DAEMUN_SETUP_PAGE`, `DAEMUN_SETUP_LANG` and
/// `DAEMUN_SETUP_SHOT` (a PNG to write, then exit).
#[cfg(debug_assertions)]
impl App {
    fn preview(&mut self) {
        match std::env::var("DAEMUN_SETUP_LANG").as_deref() {
            Ok("en") => self.t = &EN,
            Ok("ko") => self.t = &KO,
            _ => {}
        }
        self.page = match std::env::var("DAEMUN_SETUP_PAGE").as_deref() {
            Ok("server") => Page::Server,
            Ok("console") => Page::Console,
            Ok("admin") => Page::Admin,
            Ok("review") => Page::Review,
            Ok("choose") => {
                self.found = Found::Same;
                Page::Choose
            }
            Ok("manual") => Page::Manual,
            Ok("installing") => Page::Installing,
            Ok("done") => Page::Done,
            _ => return,
        };
    }

    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, frames)) = &mut self.shot else {
            return;
        };
        *frames += 1;
        if *frames == 8 {
            let (path, done) = (path.clone(), ctx.clone());
            let save = egui::ScreenshotCallback::new(move |image| {
                let [w, h] = image.resolution();
                let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_array()).collect();
                let kind = image::ExtendedColorType::Rgba8;
                image::save_buffer(path, &bytes, w as u32, h as u32, kind)
                    .expect("save the screenshot");
                done.send_viewport_cmd(egui::ViewportCommand::Close);
                done.request_repaint();
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(save));
        }
        ctx.request_repaint();
    }
}

pub fn run() -> Result<(), String> {
    let mark = decode(MARK);
    let icon = egui::IconData {
        width: mark.width(),
        height: mark.height(),
        rgba: mark.into_raw(),
    };
    let ctx = egui::Context::default();
    let mut app = App::new(&ctx)?;
    let viewport = egui::ViewportBuilder::default()
        .with_title(app.t.title)
        .with_inner_size([760.0, 520.0])
        .with_icon(icon)
        .with_resizable(false)
        .with_maximize_button(false);
    window::run(ctx, viewport, |ui| app.ui(ui))
}
