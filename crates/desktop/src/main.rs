//! WyrmDrop: gives files from one device to another.
#![cfg_attr(windows, windows_subsystem = "windows")]
#[allow(dead_code)]
mod icons;
#[allow(dead_code)]
mod lang;
mod life;
mod shell;
mod stats;
#[allow(dead_code)]
mod theme;
mod update;
#[allow(dead_code)]
mod widgets;
mod window;

use eframe::egui::*;
use lang::{server_text, t, tf};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use theme::{look, round, Tone};
use widgets::*;
use wyrmdrop_client::{Do, Meet, Phase, Session, View};
use wyrmdrop_core::code::{self, Code};
use wyrmdrop_core::files::{Manifest, Selection};
use wyrmdrop_core::store::{self, Existing};

const LOGO: &[u8] = include_bytes!("../assets/icon.png");
/// Smallest and first size.
const FULL: (Vec2, Vec2) = (vec2(360., 600.), vec2(1140., 740.));

pub type Waker = Arc<Mutex<Option<Context>>>;
pub fn wake(w: &Waker) {
    // Not while the lock is held: the window may be drawing.
    let ctx = w.lock().unwrap().clone();
    if let Some(ctx) = ctx {
        ctx.request_repaint()
    }
}
pub fn profile_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("WYRMDROP_PROFILE") {
        return dir.into();
    }
    let home = if cfg!(windows) { "APPDATA" } else { "HOME" };
    PathBuf::from(std::env::var_os(home).unwrap_or_else(|| ".".into())).join(".wyrmdrop")
}
fn own_folder() -> PathBuf {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    PathBuf::from(std::env::var_os(home).unwrap_or_else(|| ".".into()))
}
/// Short, and without the name of the user, who may be sharing the screen.
fn short(p: &Path) -> String {
    match p.strip_prefix(own_folder()) {
        Ok(rest) if !cfg!(windows) => Path::new("~").join(rest).display().to_string(),
        _ => p.display().to_string(),
    }
}
/// Where browsers put things as well.
fn downloads() -> PathBuf {
    let home = own_folder();
    let named = std::fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let named = named.lines().find_map(|l| {
        let l = l.strip_prefix("XDG_DOWNLOAD_DIR=\"$HOME/")?;
        Some(home.join(l.strip_suffix('"')?))
    });
    let all = [named, Some(home.join("Downloads"))];
    let there = all.into_iter().flatten().find(|p| p.is_dir());
    there.unwrap_or(home)
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Profile {
    name: String,
    server: String,
    /// Session only. Never serialize a server password to the preferences.
    #[serde(skip)]
    access: String,
    folder: Option<PathBuf>,
    relay_only: bool,
    /// Most when sending, in Mbit/s. 0 is as fast as it goes.
    limit: u32,
    hidden: bool,
    theme: String,
    language: String,
    /// Closing the window leaves the app running.
    tray: bool,
    /// It was said once where the app has gone.
    tray_known: bool,
    /// Look for new versions.
    updates: bool,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            name: String::new(),
            server: String::new(),
            access: String::new(),
            folder: None,
            relay_only: false,
            limit: 0,
            hidden: false,
            theme: String::new(),
            language: String::new(),
            tray: true,
            tray_known: false,
            updates: true,
        }
    }
}
impl Profile {
    fn load() -> Self {
        let data = std::fs::read(profile_dir().join("settings.json"));
        data.ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    fn save(&self) {
        let dir = profile_dir();
        let _ = std::fs::create_dir_all(&dir);
        let tmp = dir.join(format!("settings.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut new = std::fs::OpenOptions::new();
        new.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
        let Ok(data) = serde_json::to_vec_pretty(self) else {
            return;
        };
        let written = new
            .open(&tmp)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &data));
        if written.is_ok() {
            let _ = std::fs::rename(tmp, dir.join("settings.json"));
        }
    }
}
fn notify(title: String, body: String) {
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new()
            .appname("WyrmDrop")
            .icon("wyrmdrop")
            .summary(&title)
            .body(&body)
            .show();
    });
}
/// Opens the folder, never the file itself.
fn reveal(p: &Path) {
    let folder = p.parent().unwrap_or(p).to_owned();
    let program = match () {
        _ if cfg!(windows) => "explorer",
        _ if cfg!(target_os = "macos") => "open",
        _ => "xdg-open",
    };
    std::thread::spawn(move || {
        let _ = std::process::Command::new(program).arg(folder).status();
    });
}
fn pictures(ctx: &Context) -> [TextureHandle; 2] {
    let smooth = TextureOptions::LINEAR.with_mipmap_mode(Some(TextureFilter::Linear));
    let art = include_bytes!("../assets/valley.png");
    [("Dragon", LOGO), ("Valley", art)].map(|(name, bytes)| {
        let img = image::load_from_memory(bytes).unwrap().to_rgba8();
        let size = [img.width() as usize, img.height() as usize];
        let mut img = ColorImage::from_rgba_unmultiplied(size, &img);
        look().tint(&mut img);
        ctx.load_texture(name, img, smooth)
    })
}
/// Fills `area` with the picture, cutting off what does not fit.
fn cover(p: &Painter, texture: &TextureHandle, area: Rect) {
    let ratio = area.aspect_ratio() / texture.aspect_ratio();
    let size = vec2(ratio.min(1.), (1. / ratio).min(1.));
    let from = pos2((1. - size.x) * 0.3, (1. - size.y) * 0.5);
    let part = Rect::from_min_size(from, size);
    p.image(texture.id(), area, part, Color32::WHITE);
}
fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let in_tray = args == ["--tray"];
    if !in_tray && !args.is_empty() {
        hand_over(&args)
    }
    life::open(in_tray)
}

/// Files named at the start, as by "open with". They lie in the profile for a
/// moment, because the app may be running already.
fn hand_over(args: &[std::ffi::OsString]) {
    let all = args.iter().filter_map(|a| std::path::absolute(a).ok());
    let all: Vec<_> = all.filter(|p| p.exists()).collect();
    let _ = std::fs::create_dir_all(profile_dir());
    if let Ok(data) = serde_json::to_vec(&all) {
        let _ = std::fs::write(profile_dir().join(HANDED), data);
    }
}
const HANDED: &str = "handed.json";
/// What is on the right while nothing is moving.
#[derive(PartialEq)]
enum Page {
    Start,
    Send,
    Receive,
}
/// From threads that wait for a dialog or read a folder.
enum Found {
    Selection(Selection, Option<String>),
    Folder(PathBuf),
    Nothing,
}
/// A file or folder at the top of the list.
struct Top {
    name: String,
    folder: bool,
    files: usize,
    size: u64,
    entries: Vec<u32>,
}
fn tops(m: &Manifest) -> Vec<Top> {
    let mut all: Vec<Top> = vec![];
    let mut at = std::collections::HashMap::new();
    for (i, e) in m.entries.iter().enumerate() {
        let Some(name) = e.path.first() else { continue };
        let n = *at.entry(name).or_insert_with(|| {
            all.push(Top {
                name: name.clone(),
                folder: false,
                files: 0,
                size: 0,
                entries: vec![],
            });
            all.len() - 1
        });
        let t = &mut all[n];
        t.folder |= e.size.is_none() || e.path.len() > 1;
        t.files += e.size.is_some() as usize;
        t.size += e.size.unwrap_or(0);
        t.entries.push(i as u32);
    }
    all
}
fn count(files: usize) -> String {
    match files {
        1 => t("1 Datei").into(),
        n => tf("{} Dateien", &[&n.to_string()]),
    }
}
struct App {
    shell: shell::Shell,
    /// The window is closed, the app goes on.
    hidden: bool,
    quitting: bool,
    /// Frames since the start in the tray.
    frames: u8,
    /// The system starts the app at login.
    at_login: bool,
    normal: window::WindowState,
    logo: Option<TextureHandle>,
    art: Option<TextureHandle>,
    pointers: theme::Pointers,
    profile: Profile,
    settings: bool,
    note: Option<(String, Instant)>,
    news: update::News,
    runtime: tokio::runtime::Runtime,
    waker: Waker,
    page: Page,
    selection: Selection,
    code: String,
    /// A dialog is open or a folder is being read.
    finding: Option<mpsc::Receiver<Found>>,
    session: Option<(bool, Session)>,
    stats: stats::Stats,
    /// The phase that was announced last.
    told: Option<Phase>,
    /// Receiver: where to, what not, and what if it exists.
    folder: PathBuf,
    unwanted: BTreeSet<usize>,
    existing: Existing,
    accepted: bool,
    confirm_replace: bool,
    confirm_delete: bool,
}
impl App {
    fn new(shell: shell::Shell) -> anyhow::Result<Self> {
        let profile = Profile::load();
        theme::set(&profile.theme);
        lang::set(&profile.language);
        let folder = profile.folder.clone().filter(|p| p.is_dir());
        Ok(Self {
            shell,
            hidden: false,
            quitting: false,
            frames: 0,
            at_login: false,
            normal: window::WindowState::load(),
            logo: None,
            art: None,
            pointers: Default::default(),
            profile,
            settings: false,
            note: None,
            news: update::News::new(),
            runtime: tokio::runtime::Runtime::new()?,
            waker: Default::default(),
            page: Page::Start,
            selection: Selection::default(),
            code: String::new(),
            finding: None,
            session: None,
            stats: Default::default(),
            told: None,
            folder: folder.unwrap_or_else(downloads),
            unwanted: BTreeSet::new(),
            existing: Existing::KeepBoth,
            accepted: false,
            confirm_replace: false,
            confirm_delete: false,
        })
    }
    fn say(&mut self, s: String) {
        self.note = Some((s, Instant::now()))
    }
    fn view(&self) -> Option<(bool, View)> {
        let (sends, s) = self.session.as_ref()?;
        Some((*sends, s.view.borrow().clone()))
    }
    fn busy(&self) -> bool {
        self.view().is_some_and(|(_, v)| v.phase == Phase::Moving)
    }
    fn act(&self, d: Do) {
        if let Some((_, s)) = &self.session {
            let _ = s.act.try_send(d);
        }
    }
    fn begin(&mut self, sends: bool, start: impl FnOnce() -> Session) {
        self.leave();
        self.profile.save();
        let _inside = self.runtime.enter();
        let s = start();
        let (mut view, waker) = (s.view.clone(), self.waker.clone());
        tokio::spawn(async move {
            while view.changed().await.is_ok() {
                wake(&waker)
            }
        });
        self.session = Some((sends, s));
        self.act(Do::Limit(self.profile.limit as u64 * 125_000));
    }
    /// The selection stays, for the next person or another try.
    fn leave(&mut self) {
        self.act(Do::End);
        self.session = None;
        self.stats = Default::default();
        self.told = None;
        self.unwanted.clear();
        self.accepted = false;
        self.existing = Existing::KeepBoth;
        self.confirm_replace = false;
        self.confirm_delete = false;
        self.code.clear();
    }
    /// Also without a window: questions and the end.
    fn mind(&mut self) {
        if let Some(Ok(f)) = self.finding.as_ref().map(|f| f.try_recv()) {
            self.finding = None;
            match f {
                Found::Selection(s, why) => {
                    self.selection = s;
                    if let Some(why) = why {
                        self.say(server_text(&why))
                    }
                }
                Found::Folder(p) => {
                    self.confirm_replace = false;
                    self.folder = p.clone();
                    self.profile.folder = Some(p);
                    self.profile.save();
                }
                Found::Nothing => (),
            }
        }
        let Some((sends, v)) = self.view() else {
            return;
        };
        if v.phase == Phase::Moving
            || (matches!(v.phase, Phase::Done | Phase::Ended) && self.told != Some(v.phase))
        {
            self.stats
                .follow(v.done.saturating_sub(v.reused), Instant::now())
        }
        if self.told == Some(v.phase) {
            return;
        }
        self.told = Some(v.phase);
        let waker = self.waker.lock().unwrap().clone();
        if waker.is_some_and(|c| c.input(|i| i.focused)) {
            return;
        }
        match v.phase {
            Phase::Asking if sends => {
                notify(tf("{} möchte die Dateien", &[&v.partner]), String::new())
            }
            Phase::Asking => notify(
                tf("{} möchte dir Dateien geben", &[&v.partner]),
                String::new(),
            ),
            Phase::Done if v.left_out > 0 => {
                notify(t("Übertragung unvollständig").into(), String::new())
            }
            Phase::Done => notify(t("Übertragung fertig").into(), String::new()),
            Phase::Ended if v.end != "Beendet" => {
                notify(t("Übertragung beendet").into(), server_text(&v.end))
            }
            _ => (),
        }
    }

    fn frame(&mut self, ui: &mut Ui) {
        self.normal.rescue(ui.ctx());
        self.normal.observe(ui.ctx());
        let now = self.view();
        self.dropped(ui.ctx());
        ui.painter().rect_filled(ui.max_rect(), 0., look().bg);
        match now {
            Some((sends, v)) if v.phase == Phase::Moving => self.moving(ui, sends, v),
            now => self.side(ui, now),
        }
        if self.settings {
            self.settings_dialog(ui.ctx())
        }
        self.updates(ui.ctx());
        self.toast(ui);
        let ctx = ui.ctx().clone();
        self.pointers.apply(&ctx);
        if self.finding.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150))
        }
    }
    fn dropped(&mut self, ctx: &Context) {
        let (files, over) = ctx.input(|i| {
            let files: Vec<_> = i
                .raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .collect();
            (files, !i.raw.hovered_files.is_empty())
        });
        if self.session.is_some() {
            return;
        }
        if over {
            self.page = Page::Send
        }
        if !files.is_empty() {
            self.page = Page::Send;
            self.add(move || files)
        }
    }
    fn handed(&mut self) {
        let file = profile_dir().join(HANDED);
        let Ok(data) = std::fs::read(&file) else {
            return;
        };
        let _ = std::fs::remove_file(file);
        let all: Vec<PathBuf> = serde_json::from_slice(&data).unwrap_or_default();
        if all.is_empty() {
            return;
        }
        if self.session.is_some() {
            return self.say(t("Beende zuerst die laufende Übertragung.").into());
        }
        self.page = Page::Send;
        self.add(move || all)
    }
    /// Reads folders outside of the window's thread: they can be large.
    fn add(&mut self, pick: impl FnOnce() -> Vec<PathBuf> + Send + 'static) {
        if self.finding.is_some() {
            return;
        }
        let (tell, found) = mpsc::channel();
        let (mut all, hidden) = (self.selection.clone(), self.profile.hidden);
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let mut why = None;
            for p in pick() {
                if let Err(e) = all.add(&p, hidden) {
                    why = Some(e.to_string())
                }
            }
            let _ = tell.send(Found::Selection(all, why));
            wake(&waker);
        });
        self.finding = Some(found);
    }
    fn choose_folder(&mut self) {
        if self.finding.is_some() {
            return;
        }
        let (tell, found) = mpsc::channel();
        let (at, waker) = (self.folder.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let p = rfd::FileDialog::new().set_directory(at).pick_folder();
            let _ = tell.send(p.map_or(Found::Nothing, Found::Folder));
            wake(&waker);
        });
        self.finding = Some(found);
    }
    fn toast(&mut self, ui: &Ui) {
        let Some((text, at)) = &self.note else { return };
        if at.elapsed() > Duration::from_secs(5) {
            self.note = None;
            return;
        }
        // An area keeps the width of the text before, so this one says its own.
        let font = TextStyle::Body.resolve(ui.style());
        let galley = (ui.painter()).layout_no_wrap(text.clone(), font, look().text);
        let width = (galley.size().x + 1.).min(ui.ctx().content_rect().width() - 64.);
        Area::new(Id::unique("note"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0., -22.))
            .order(Order::Tooltip)
            .show(ui.ctx(), |ui| {
                Frame::new()
                    .fill(look().tile)
                    .stroke(Stroke::new(1., look().edge))
                    .corner_radius(round(10))
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.label(text.as_str())
                    })
            });
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }
    /// Picture on the left, one thing to do on the right.
    fn side(&mut self, ui: &mut Ui, now: Option<(bool, View)>) {
        let area = ui.max_rect();
        let narrow = area.width() < 760.;
        let cut = if narrow {
            pos2(area.right(), area.top() + 130.)
        } else {
            pos2(area.left() + area.width() * 0.54, area.bottom())
        };
        let art = Rect::from_min_max(area.min, cut);
        let p = ui.painter().with_clip_rect(art);
        if let (Some(a), Some(logo)) = (&self.art, &self.logo) {
            cover(&p, a, art);
            // Darker behind the name.
            let mut mesh = Mesh::default();
            let top = art.bottom() - 220_f32.min(art.height());
            for (x, y, c) in [
                (art.left(), top, Color32::TRANSPARENT),
                (art.right(), top, Color32::TRANSPARENT),
                (art.right(), art.bottom(), look().bg),
                (art.left(), art.bottom(), look().bg),
            ] {
                mesh.colored_vertex(pos2(x, y), c);
            }
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            p.add(mesh);
            let size = if narrow { 48. } else { 66. };
            let at = art.left_bottom() + vec2(36., -size - if narrow { 14. } else { 44. });
            let whole = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
            let place = Rect::from_min_size(at, Vec2::splat(size));
            p.image(logo.id(), place, whole, Color32::WHITE);
            let x = place.right() + 18.;
            let y = place.center().y;
            let width = art.right() - x - 16.;
            let text = look().text;
            line(&p, pos2(x, y - 12.), width, "WyrmDrop", bold(28.), text);
            let under = t("Dateien direkt weitergeben");
            let font = FontId::proportional(14.5);
            line(&p, pos2(x, y + 18.), width, under, font, text);
        }
        let rest = if narrow {
            Rect::from_min_max(pos2(area.left(), cut.y), area.max)
        } else {
            Rect::from_min_max(pos2(cut.x, area.top()), area.max)
        };
        look().backdrop(ui.painter(), rest);
        let inner = rest.shrink2(vec2(if narrow { 24. } else { 40. }, 24.));
        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            ScrollArea::vertical().show(ui, |ui| {
                let width = ui.available_width();
                ui.set_width(width);
                let list = matches!(&now, Some((false, v)) if v.phase == Phase::Asking);
                let long = list || now.is_none() && self.page == Page::Send;
                if !narrow && !long {
                    ui.add_space((inner.height() * 0.14).max(0.));
                }
                match (now, &self.page) {
                    (Some((sends, v)), _) => match v.phase {
                        Phase::Done | Phase::Ended => self.over(ui, sends, v, width),
                        Phase::Waiting => self.waiting(ui, v, width),
                        Phase::Asking if sends => self.approve(ui, v, width),
                        Phase::Asking => self.offered(ui, v, width),
                        _ => self.meeting(ui, &v, width),
                    },
                    (_, Page::Start) => self.start(ui, width),
                    (_, Page::Send) => self.send(ui, width),
                    (_, Page::Receive) => self.receive(ui, width),
                }
            })
        });
    }
    fn start(&mut self, ui: &mut Ui, width: f32) {
        ui.label(title("Was möchtest du tun?", 26.));
        ui.add_space(12.);
        for (page, icon, label, info, tone) in [
            (
                Page::Send,
                icons::SEND_HORIZONTAL,
                "Senden",
                "Du wählst Dateien oder Ordner und nennst der anderen Person einen Code.",
                Tone::Primary,
            ),
            (
                Page::Receive,
                icons::DOWNLOAD,
                "Empfangen",
                "Jemand hat dir einen Code genannt oder einen Link geschickt.",
                Tone::On,
            ),
        ] {
            Self::card(ui, |ui, w| {
                hint(ui, info);
                ui.add_space(6.);
                if ui.add(btn(icon, label, tone).width(w)).clicked() {
                    self.page = page;
                }
            });
        }
        let more = btn(icons::SETTINGS_2, "Einstellungen", Tone::Ghost).width(width);
        if ui.add(more).clicked() {
            self.at_login = shell::login::on(life::PROGRAM);
            self.settings = true;
        }
    }
    fn caption(ui: &mut Ui, s: &str) {
        ui.add_space(4.);
        ui.label(RichText::new(t(s)).color(look().dim).size(13.));
    }
    fn name(&mut self, ui: &mut Ui, width: f32) {
        Self::caption(ui, "Dein Name");
        let value = &mut self.profile.name;
        let place = "So sieht dich die andere Person";
        field(ui, "name", icons::USER, value, place, width, false);
    }
    fn server(&mut self, ui: &mut Ui, width: f32) {
        Self::caption(ui, "Server");
        let value = &mut self.profile.server;
        field(
            ui,
            "server",
            icons::SERVER,
            value,
            "drop.example",
            width,
            false,
        );
    }
    fn meet(&mut self, server: Option<String>) -> Option<Meet> {
        let Some(server) = server.or_else(|| code::server(&self.profile.server)) else {
            self.say(t("Die Adresse des Servers stimmt nicht.").into());
            return None;
        };
        Some(Meet {
            server,
            name: self.profile.name.trim().into(),
            relay_only: self.profile.relay_only,
        })
    }
    /// One line of a list: symbol, name, size, and a button or a mark.
    fn item(ui: &mut Ui, top: &Top, dim: bool, mark: impl FnOnce(&mut Ui)) {
        ui.horizontal(|ui| {
            ui.set_min_height(34.);
            let icon = if top.folder {
                icons::FOLDER_OPEN
            } else {
                icons::FILE_TEXT
            };
            let color = if dim { look().dim } else { look().text };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                mark(ui);
                let mut text = stats::size(top.size as f64);
                if top.folder {
                    text = format!("{} · {text}", count(top.files))
                }
                ui.label(RichText::new(text).color(look().dim).size(13.));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let mark = if dim { look().dim } else { look().mint };
                    icon_label(ui, icon, 17., mark);
                    ui.add(Label::new(RichText::new(&top.name).color(color)).truncate())
                        .on_hover_text(&top.name);
                });
            });
        });
    }
    fn send(&mut self, ui: &mut Ui, width: f32) {
        ui.label(title("Senden", 26.));
        ui.add_space(4.);
        let all = tops(&self.selection.manifest);
        let mut gone = None;
        let wide = width - 30.;
        let over = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let edge = if over { look().mint } else { look().edge };
        Frame::new()
            .fill(look().side)
            .stroke(Stroke::new(if over { 2. } else { 1. }, edge))
            .corner_radius(round(12))
            .inner_margin(14)
            .show(ui, |ui| {
                ui.set_width(wide);
                if all.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(14.);
                        icon_label(ui, icons::DOWNLOAD, 30., look().mint);
                        ui.label(title("Dateien hierher ziehen", 16.));
                        ui.add_space(14.);
                    });
                }
                ScrollArea::vertical()
                    .max_height(210.)
                    .id_salt("chosen")
                    .show(ui, |ui| {
                        ui.set_width(wide);
                        for (i, top) in all.iter().enumerate() {
                            ui.push_id(i, |ui| {
                                Self::item(ui, top, false, |ui| {
                                    let b = icon_btn(icons::X, "Entfernen", Tone::Ghost);
                                    if ui.add(b).clicked() {
                                        gone = Some(top.name.clone())
                                    }
                                })
                            });
                        }
                    });
                if self.finding.is_some() {
                    ui.add(Spinner::new().color(look().mint));
                }
            });
        if let Some(name) = gone {
            self.selection.remove(&name)
        }
        if self.selection.skipped > 0 {
            hint(ui, "Verknüpfungen werden nicht mitgeschickt.");
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(btn(icons::FILE_TEXT, "Dateien wählen", Tone::Plain))
                .clicked()
            {
                self.add(|| rfd::FileDialog::new().pick_files().unwrap_or_default())
            }
            if ui
                .add(btn(icons::FOLDER_OPEN, "Ordner wählen", Tone::Plain))
                .clicked()
            {
                self.add(|| rfd::FileDialog::new().pick_folders().unwrap_or_default())
            }
        });
        self.name(ui, width);
        self.server(ui, width);
        ui.add_space(4.);
        let value = &mut self.profile.access;
        field(
            ui,
            "access",
            icons::KEY_ROUND,
            value,
            "Kennwort des Servers",
            width,
            true,
        );
        hint(
            ui,
            "Das Kennwort bleibt nur bis zum Beenden der App gespeichert.",
        );
        ui.add_space(8.);
        let p = &self.profile;
        let full = ![&p.name, &p.server, &p.access]
            .iter()
            .any(|s| s.trim().is_empty());
        let ready = full && !all.is_empty() && self.finding.is_none();
        let m = &self.selection.manifest;
        if !all.is_empty() {
            let sum = stats::size(m.total() as f64);
            let text = format!("{} · {sum}", count(m.files()));
            ui.label(RichText::new(text).color(look().dim));
        }
        let go = btn(icons::KEY_ROUND, "Code erzeugen", Tone::Primary).width(width);
        if ui.add_enabled(ready, go).clicked() {
            if let Some(m) = self.meet(None) {
                let (access, files) = (self.profile.access.clone(), self.selection.clone());
                return self.begin(true, || wyrmdrop_client::send(m, access, files));
            }
        }
        self.back(ui, width);
    }
    fn back(&mut self, ui: &mut Ui, width: f32) {
        let b = btn(icons::X, "Zurück", Tone::Ghost).width(width);
        if ui.add(b).clicked() {
            self.profile.save();
            self.leave();
            self.selection = Selection::default();
            self.page = Page::Start;
        }
    }
    fn receive(&mut self, ui: &mut Ui, width: f32) {
        ui.label(title("Empfangen", 26.));
        Self::caption(ui, "Code oder Link");
        let value = &mut self.code;
        let input = field(
            ui,
            "code",
            icons::KEY_ROUND,
            value,
            "0000 0000 0000",
            width,
            false,
        );
        let enter = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let read = Code::read(&self.code);
        // A link brings its server along. Say which one before asking it.
        let linked = read.as_ref().and_then(|r| r.0.clone());
        match &linked {
            Some(s) => {
                let name = s.split_once("://").map_or(&**s, |s| s.1);
                hint(ui, &format!("{}: {name}", t("Server")));
            }
            None => self.server(ui, width),
        }
        self.name(ui, width);
        ui.add_space(8.);
        let named = !self.profile.name.trim().is_empty();
        let there = linked.is_some() || !self.profile.server.trim().is_empty();
        let go = btn(icons::LOG_IN, "Verbinden", Tone::Primary).width(width);
        let ready = named && there && read.is_some();
        if (ui.add_enabled(ready, go).clicked() || enter) && ready {
            if let (Some((_, code)), Some(m)) = (read, self.meet(linked)) {
                return self.begin(false, || wyrmdrop_client::receive(m, code));
            }
        }
        self.back(ui, width);
    }
    fn waiting(&mut self, ui: &mut Ui, v: View, width: f32) {
        let Some((code, until)) = v.code else {
            return self.meeting(ui, &v, width);
        };
        ui.label(title("Dein Code", 26.));
        hint(ui, "Gib ihn nur der Person, die die Dateien bekommen soll.");
        ui.add_space(10.);
        let size = (width / 8.6).clamp(28., 46.);
        ui.label(
            RichText::new(code.show())
                .font(bold(size))
                .color(look().gold),
        );
        let left = until.saturating_duration_since(Instant::now());
        let s = left.as_secs();
        hint(
            ui,
            &tf("Noch {} gültig", &[&format!("{}:{:02}", s / 60, s % 60)]),
        );
        ui.add(
            ProgressBar::new(left.as_secs_f32() / 300.)
                .desired_width(width)
                .desired_height(5.)
                .fill(if s < 30 { look().gold } else { look().mint }),
        );
        ui.add_space(8.);
        let b = btn(icons::COPY, "Code kopieren", Tone::Primary).width(width);
        if ui.add(b).clicked() {
            self.copy(ui, code.show())
        }
        let b = btn(icons::TICKET, "Link kopieren", Tone::Plain).width(width);
        if ui.add(b).clicked() {
            if let Some(s) = code::server(&self.profile.server) {
                self.copy(ui, code.link(&s))
            }
        }
        self.cancel(ui, width);
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }
    fn copy(&mut self, ui: &Ui, text: String) {
        ui.ctx().copy_text(text);
        self.say(t("Kopiert").into());
    }
    fn cancel(&mut self, ui: &mut Ui, width: f32) {
        let b = btn(icons::X, "Abbrechen", Tone::Ghost).width(width);
        if ui.add(b).clicked() {
            self.leave()
        }
    }
    fn meeting(&mut self, ui: &mut Ui, v: &View, width: f32) {
        // Known as soon as the code was right.
        let asked = !v.partner.is_empty();
        let text = match asked {
            true => tf("Warten auf {}", &[&v.partner]),
            false => t("Verbindung wird aufgebaut").into(),
        };
        ui.horizontal(|ui| {
            ui.add(Spinner::new().color(look().mint));
            ui.add(Label::new(title(&text, 20.)).wrap());
        });
        if asked {
            hint(
                ui,
                "Der Code stimmt. Jetzt muss die andere Person dein Gerät bestätigen.",
            );
        }
        ui.add_space(8.);
        self.cancel(ui, width);
    }
    fn person(ui: &mut Ui, v: &View) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(46.), Sense::hover());
            avatar(ui.painter(), r.center(), 22., &v.partner, 1, true);
            ui.add(Label::new(title(&v.partner, 22.)).truncate());
        });
        let (icon, text) = match v.direct {
            Some(true) => (
                icons::SHIELD_CHECK,
                "Direkt verbunden, Ende zu Ende verschlüsselt",
            ),
            Some(false) => (
                icons::SHIELD_CHECK,
                "Über den Server, Ende zu Ende verschlüsselt",
            ),
            None => (icons::CIRCLE_ALERT, "Verbindung unterbrochen"),
        };
        ui.horizontal(|ui| {
            icon_label(ui, icon, 16., look().mint);
            ui.add(Label::new(RichText::new(t(text)).color(look().dim)).wrap());
        });
    }
    fn approve(&mut self, ui: &mut Ui, v: View, width: f32) {
        ui.label(title("Ist das die richtige Person?", 26.));
        ui.add_space(8.);
        Self::person(ui, &v);
        ui.add_space(6.);
        if self.accepted {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().color(look().mint));
                ui.label(tf("Warten auf {}", &[&v.partner]));
            });
        } else {
            hint(
                ui,
                "Dieses Gerät hat deinen Code benutzt. Es sieht noch nichts von deinen Dateien.",
            );
            ui.add_space(8.);
            let b = btn(icons::CHECK, "Ja, Dateien anbieten", Tone::Primary).width(width);
            if ui.add(b).clicked() {
                self.accepted = true;
                self.act(Do::Approve)
            }
        }
        self.cancel(ui, width);
    }
    /// The receiver sees everything before anything is written.
    fn offered(&mut self, ui: &mut Ui, v: View, width: f32) {
        ui.label(title("Diese Dateien bekommst du", 26.));
        ui.add_space(4.);
        Self::person(ui, &v);
        ui.add_space(4.);
        if self.accepted {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().color(look().mint));
                ui.label(t("Dateien werden geprüft"));
            });
            self.cancel(ui, width);
            return;
        }
        let all = tops(&v.manifest);
        if all.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(self.unwanted.is_empty(), t("Alle auswählen"))
                    .clicked()
                {
                    self.unwanted.clear();
                    self.confirm_replace = false;
                }
                if ui
                    .selectable_label(self.unwanted.len() == all.len(), t("Keine auswählen"))
                    .clicked()
                {
                    self.unwanted = (0..all.len()).collect();
                    self.confirm_replace = false;
                }
            });
        }
        let wide = width - 30.;
        Frame::new()
            .fill(look().side)
            .stroke(Stroke::new(1., look().edge))
            .corner_radius(round(12))
            .inner_margin(14)
            .show(ui, |ui| {
                ui.set_width(wide);
                ScrollArea::vertical()
                    .max_height(220.)
                    .id_salt("offered")
                    .show(ui, |ui| {
                        ui.set_width(wide);
                        for (i, top) in all.iter().enumerate() {
                            let mut on = !self.unwanted.contains(&i);
                            ui.push_id(i, |ui| {
                                Self::item(ui, top, !on, |ui| {
                                    ui.spacing_mut().icon_width = 19.;
                                    let r = ui.checkbox(&mut on, "");
                                    let name = top.name.as_str();
                                    r.widget_info(|| {
                                        WidgetInfo::selected(Role::CheckBox, true, on, name)
                                    });
                                    if r.changed() {
                                        self.confirm_replace = false;
                                        if on {
                                            self.unwanted.remove(&i);
                                        } else {
                                            self.unwanted.insert(i);
                                        }
                                    }
                                })
                            });
                        }
                    });
            });
        let wanted = |i: &usize| !self.unwanted.contains(i);
        let picked: Vec<_> = (0..all.len()).filter(wanted).collect();
        let need: u64 = picked.iter().map(|i| all[*i].size).sum();
        let files: usize = picked.iter().map(|i| all[*i].files).sum();
        let free = fs4::available_space(&self.folder).ok();
        let text = format!("{} · {}", count(files), stats::size(need as f64));
        ui.label(RichText::new(text).font(bold(15.)));
        Self::caption(ui, "Speichern in");
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(btn(icons::FOLDER_OPEN, "Ändern", Tone::Plain))
                    .clicked()
                {
                    self.choose_folder()
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let path = short(&self.folder);
                    ui.add(Label::new(&path).truncate()).on_hover_text(path);
                });
            });
        });
        let resume = store::begun(&self.folder, &v.manifest);
        if resume {
            callout(
                ui,
                icons::INFO,
                look().mint,
                "Vorhandene Daten werden vor dem Fortsetzen geprüft.",
            );
        }
        let short = free.is_some_and(|f| f < need);
        if let Some(f) = free {
            let text = tf("{} frei", &[&stats::size(f as f64)]);
            if short {
                callout(ui, icons::CIRCLE_ALERT, look().red, &text);
            } else {
                hint(ui, &text);
            }
        }
        Self::caption(ui, "Wenn es eine Datei schon gibt");
        let kinds = [Existing::KeepBoth, Existing::Skip, Existing::Replace];
        let now = kinds.iter().position(|k| *k == self.existing);
        let names = ["Beide behalten", "Überspringen", "Ersetzen"];
        if let Some(i) = segments(ui, &names, now) {
            if self.existing != kinds[i] {
                self.confirm_replace = false;
            }
            self.existing = kinds[i]
        }
        let replace = self.existing == Existing::Replace;
        if replace {
            ui.checkbox(
                &mut self.confirm_replace,
                t("Vorhandene Dateien überschreiben"),
            );
        }
        ui.add_space(8.);
        let space_ok = !short || resume || self.existing == Existing::Skip;
        let ready = !picked.is_empty()
            && space_ok
            && self.finding.is_none()
            && (!replace || self.confirm_replace);
        let b = btn(
            icons::DOWNLOAD,
            if resume { "Fortsetzen" } else { "Annehmen" },
            Tone::Primary,
        )
        .width(width);
        if ui.add_enabled(ready, b).clicked() {
            self.accepted = true;
            let skip = self.unwanted.iter().filter_map(|i| all.get(*i));
            self.act(Do::Accept {
                folder: self.folder.clone(),
                existing: self.existing,
                skip: skip.flat_map(|t| t.entries.clone()).collect(),
            })
        }
        let b = btn(icons::X, "Ablehnen", Tone::Ghost).width(width);
        if ui.add(b).clicked() {
            self.leave();
            self.page = Page::Start
        }
    }
    fn over(&mut self, ui: &mut Ui, sends: bool, v: View, width: f32) {
        let fine = v.phase == Phase::Done;
        let complete = fine && v.left_out == 0;
        ui.horizontal(|ui| {
            let (icon, color) = if complete {
                (icons::CHECK, look().mint)
            } else {
                (icons::CIRCLE_ALERT, look().gold)
            };
            icon_label(ui, icon, 26., color);
            let text = if fine && !complete {
                "Übertragung unvollständig"
            } else if fine {
                "Übertragung fertig"
            } else {
                "Übertragung beendet"
            };
            ui.add(Label::new(title(text, 26.)).wrap());
        });
        ui.add_space(4.);
        if !fine && v.end != "Beendet" {
            ui.label(server_text(&v.end));
        }
        if v.left_out > 0 {
            callout(
                ui,
                icons::INFO,
                look().gold,
                "Einige Dateien haben sich während der Übertragung geändert und fehlen.",
            );
        }
        if fine || v.saved > 0 || v.done > 0 {
            ui.add_space(8.);
            Self::card(ui, |ui, _| stats::summary(ui, &self.stats, &v, sends));
        }
        if complete && !sends && v.saved > 0 {
            hint(
                ui,
                "Geprüft ist, dass alles unverändert ankam. Öffne nur, was du erwartest.",
            );
        }
        ui.add_space(8.);
        if let Some(p) = v.place.as_ref().filter(|_| v.files > 0) {
            let b = btn(icons::FOLDER_OPEN, "Im Ordner zeigen", Tone::Primary).width(width);
            if ui.add(b).clicked() {
                reveal(p)
            }
        }
        if !fine && v.files > v.saved && v.done > 0 {
            hint(ui, "Biete dieselben Dateien noch einmal an und wähle denselben Ordner. Dann geht es dort weiter, wo es aufgehört hat.");
        }
        if !fine && !sends && store::begun(&self.folder, &v.manifest) {
            ui.checkbox(&mut self.confirm_delete, t("Fortsetzen aufgeben"));
            let b = btn(icons::TRASH_2, "Angefangenes löschen", Tone::Off).width(width);
            if ui.add_enabled(self.confirm_delete, b).clicked() {
                match store::discard(&self.folder, &v.manifest) {
                    Ok(()) => self.say(t("Gelöscht").into()),
                    Err(e) => self.say(server_text(&e.to_string())),
                }
            }
        }
        let b = btn(icons::LOG_OUT, "Zurück", Tone::Plain).width(width);
        if ui.add(b).clicked() {
            self.leave();
            if fine {
                self.selection = Selection::default();
                self.page = Page::Start
            }
        }
    }
    /// A bar at the bottom. Returns the place above it.
    fn bar(ui: &mut Ui, body: impl FnOnce(&mut Ui)) -> Rect {
        let area = ui.max_rect();
        let cut = area.bottom() - 72.;
        let low = Rect::from_min_max(pos2(area.left(), cut), area.max);
        ui.painter().rect_filled(low, 0., look().side);
        look().backdrop(ui.painter(), low);
        look().seam(ui.painter(), low.left_top(), low.right_top());
        let inner = low.shrink2(vec2(18., 16.));
        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), body)
        });
        Rect::from_min_max(area.min, pos2(area.right(), cut))
    }
    fn card(ui: &mut Ui, body: impl FnOnce(&mut Ui, f32)) {
        let width = ui.available_width() - 38.;
        Frame::new()
            .fill(look().side)
            .stroke(Stroke::new(1., look().edge))
            .corner_radius(round(12))
            .inner_margin(18)
            .show(ui, |ui| {
                ui.set_width(width);
                body(ui, width)
            });
        ui.add_space(12.);
    }
    fn moving(&mut self, ui: &mut Ui, sends: bool, v: View) {
        let mut act = None;
        let place = Self::bar(ui, |ui| {
            if ui.add(btn(icons::X, "Abbrechen", Tone::Off)).clicked() {
                act = Some(Do::End)
            }
            let (icon, label) = match v.paused.0 {
                true => (icons::PLAY, "Fortsetzen"),
                false => (icons::PAUSE, "Pause"),
            };
            if ui.add(btn(icon, label, Tone::Primary)).clicked() {
                act = Some(Do::Pause(!v.paused.0))
            }
        });
        if let Some(a) = act {
            // The session stays for its summary.
            self.act(a)
        }
        let width = (place.width() - 40.).min(860.);
        let area = Rect::from_center_size(place.center(), vec2(width, place.height()));
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            ScrollArea::vertical().show(ui, |ui| {
                ui.set_width(width);
                ui.add_space(20.);
                let state = match (v.direct, v.paused) {
                    (None, _) => Some("Verbindung unterbrochen. Es geht von selbst weiter."),
                    (_, (true, _)) => Some("Du hast die Übertragung angehalten."),
                    (_, (_, true)) => Some("Die andere Person hat die Übertragung angehalten."),
                    _ => None,
                };
                if let Some(s) = state {
                    callout(ui, icons::PAUSE, look().gold, s);
                    ui.add_space(12.);
                }
                Self::card(ui, |ui, _| {
                    eyebrow(ui, if sends { "Senden an" } else { "Empfangen von" });
                    Self::person(ui, &v);
                });
                Self::card(ui, |ui, width| {
                    if let Some(entry) = v.current.and_then(|n| v.manifest.entries.get(n as usize))
                    {
                        let path = entry
                            .path
                            .iter()
                            .map(|p| wyrmdrop_core::files::tame(p))
                            .collect::<Vec<_>>()
                            .join(" / ");
                        ui.horizontal(|ui| {
                            icon_label(ui, icons::FILE_TEXT, 17., look().mint);
                            ui.add(Label::new(RichText::new(&path).font(bold(14.))).truncate())
                                .on_hover_text(&path);
                        });
                    }
                    let all = v.total;
                    let part = if all == 0 {
                        v.saved as f64 / v.files.max(1) as f64
                    } else {
                        v.done as f64 / all as f64
                    };
                    let percent = if part >= 1. && v.saved < v.files && v.left_out == 0 {
                        t("Dateien werden geprüft").to_owned()
                    } else {
                        format!("{:.0} %", (part * 100.).floor())
                    };
                    ui.label(
                        RichText::new(&percent)
                            .font(bold(if percent.ends_with('%') { 38. } else { 18. }))
                            .color(look().gold),
                    );
                    ui.add(
                        ProgressBar::new(part as f32)
                            .desired_width(width)
                            .desired_height(10.)
                            .fill(look().mint),
                    );
                    ui.add_space(8.);
                    stats::tiles(ui, &self.stats, &v, width);
                    ui.add_space(12.);
                    stats::chart(ui, &self.stats);
                    if sends {
                        self.limit(ui)
                    }
                });
            })
        });
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }
    /// So that others in the same home can still use the line.
    fn limit(&mut self, ui: &mut Ui) {
        Self::caption(ui, "Höchstens senden mit");
        let show = |n: u32| match n {
            0 => t("Ohne Grenze").to_owned(),
            n => format!("{n} Mbit/s"),
        };
        let mut now = self.profile.limit;
        choice(ui, "limit", &show(now), |ui| {
            for n in [0, 5, 10, 25, 50, 100, 250, 500] {
                ui.selectable_value(&mut now, n, show(n));
            }
        });
        if now != self.profile.limit {
            self.profile.limit = now;
            self.profile.save();
            self.act(Do::Limit(now as u64 * 125_000));
        }
    }
    fn settings_dialog(&mut self, ctx: &Context) {
        let before = serde_json::to_string(&self.profile).unwrap_or_default();
        let (closed, _) = modal(ctx, icons::SETTINGS_2, t("Einstellungen"), 460., |ui| {
            let height = (ctx.content_rect().height() - 190.).max(200.);
            ScrollArea::vertical()
                .max_height(height)
                .min_scrolled_height(height.min(560.))
                .show(ui, |ui| {
                    let width = ui.available_width() - 10.;
                    ui.set_width(width);
                    ui.label(RichText::new(t("Design")).color(look().dim).size(13.));
                    Grid::new("themes").spacing(vec2(8., 8.)).show(ui, |ui| {
                        for (i, th) in theme::ALL.iter().enumerate() {
                            if theme_card(ui, th, (width - 8.) / 2.) {
                                self.profile.theme = th.id.into();
                                theme::set(th.id);
                                style(ctx);
                                let [logo, art] = pictures(ctx);
                                (self.logo, self.art) = (Some(logo), Some(art));
                            }
                            if i % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                    ui.label(RichText::new(t("Sprache")).color(look().dim).size(13.));
                    let now = lang::name(&self.profile.language).to_owned();
                    choice(ui, "language", &now, |ui| {
                        for code in std::iter::once("").chain(lang::ALL.iter().map(|l| l.0)) {
                            let on = self.profile.language == code;
                            if ui.selectable_label(on, lang::name(code)).clicked() {
                                self.profile.language = code.into();
                                lang::set(code);
                            }
                        }
                    });
                    ui.add_space(4.);
                    let p = &mut self.profile;
                    switch(ui, &mut p.relay_only, "Nur über den Server");
                    hint(
                        ui,
                        "Dann erfährt die andere Person deine Internetadresse nicht.",
                    );
                    switch(ui, &mut p.hidden, "Versteckte Dateien mitschicken");
                    ui.add_space(4.);
                    self.life_settings(ui);
                    ui.add_space(6.);
                    self.update_settings(ui);
                });
        });
        if before != serde_json::to_string(&self.profile).unwrap_or_default() {
            self.profile.save()
        }
        if closed {
            self.settings = false
        }
    }
}
#[test]
fn lists_show_what_lies_at_the_top() {
    let entry = |p: &str, size| wyrmdrop_core::files::Entry {
        path: p.split('/').map(Into::into).collect(),
        size,
        changed: 0,
    };
    let m = Manifest {
        entries: vec![
            entry("Fotos", None),
            entry("Fotos/a.jpg", Some(5)),
            entry("b.txt", Some(7)),
            entry("Fotos/b.jpg", Some(6)),
        ],
    };
    let all = tops(&m);
    let short: Vec<_> = all
        .iter()
        .map(|t| (&*t.name, t.folder, t.files, t.size))
        .collect();
    assert_eq!(short, [("Fotos", true, 2, 11), ("b.txt", false, 1, 7)]);
    assert_eq!(all[0].entries, [0, 1, 3]);
}

#[test]
fn no_password_in_preferences() {
    let p = Profile {
        access: "test-secret".into(),
        ..Default::default()
    };
    assert!(!serde_json::to_string(&p).unwrap().contains("test-secret"));
}
