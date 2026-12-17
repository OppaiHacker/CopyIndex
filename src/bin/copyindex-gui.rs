#![windows_subsystem = "windows"]

use copyindex::{Files, Hash, Phase, Problem, Progress, Report, dest::Target, human, log, st};
use eframe::egui::text::{LayoutJob, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Button, Color32, CornerRadius, FontFamily, FontId, Id, Key, Layout, Margin, Painter, Pos2, Rect, RichText, ScrollArea, Sense,
    Shape, Stroke, StrokeKind, TextStyle, Ui, UiBuilder, Vec2, emath::easing::cubic_out, pos2, vec2,
};
use std::collections::HashMap;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "OppaiHacker/CopyIndex";

const BG: Color32 = Color32::from_rgb(0x15, 0x16, 0x18);
const SURFACE: Color32 = Color32::from_rgb(0x1d, 0x1e, 0x21);
const FIELD: Color32 = Color32::from_rgb(0x24, 0x25, 0x29);
const HOVER: Color32 = Color32::from_rgb(0x2c, 0x2d, 0x32);
const LINE: Color32 = Color32::from_rgb(0x2e, 0x30, 0x34);
const EDGE: Color32 = Color32::from_rgb(0x4a, 0x4c, 0x52);
const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe8, 0xea);
const TEXT2: Color32 = Color32::from_rgb(0xa4, 0xa6, 0xab);
const MUTED: Color32 = Color32::from_rgb(0x6e, 0x71, 0x77);
const ACCENT: Color32 = Color32::from_rgb(0x5f, 0xb8, 0x96);
const ON_ACCENT: Color32 = Color32::from_rgb(0x0d, 0x14, 0x11);
const COPIED: Color32 = Color32::from_rgb(0x5a, 0x5d, 0x63);
const BAD: Color32 = Color32::from_rgb(0xe0, 0x6c, 0x5c);
const WARN: Color32 = Color32::from_rgb(0xd4, 0xa2, 0x4c);
const WAIT: Color32 = Color32::from_rgb(0x2b, 0x2d, 0x32);

static CALM: AtomicBool = AtomicBool::new(false);

fn calm() -> bool {
    CALM.load(Relaxed)
}

fn dt(s: f32) -> f32 {
    if calm() { 0.0 } else { s }
}

fn animations_off() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, out: *mut i32, ini: u32) -> i32;
    }
    let mut on = 1;
    unsafe { SystemParametersInfoW(0x1042, 0, &mut on, 0) != 0 && on == 0 }
}

fn state_look(s: u8) -> (Color32, &'static str) {
    match s {
        st::BUSY => (TEXT, "In progress"),
        st::COPIED => (COPIED, "Copied"),
        st::VERIFIED => (ACCENT, "Verified"),
        st::FAILED => (WARN, "Copy failed"),
        st::MISMATCH => (BAD, "Mismatch"),
        _ => (WAIT, "Waiting"),
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Local,
    Sftp,
    Ftp,
}

#[derive(Clone)]
struct Entry {
    name: String,
    path: PathBuf,
    dir: bool,
    size: u64,
    space: Option<(u64, u64)>,
}

struct Browser {
    cwd: Option<PathBuf>,
    items: Vec<Entry>,
    err: Option<String>,
    at: Instant,
    edit: Option<String>,
    focus: bool,
    dir: f32,
    drives: Vec<Entry>,
    places: Vec<(&'static str, PathBuf)>,
    live: Arc<Mutex<(u64, Vec<Entry>)>>,
    seen: u64,
}

impl Browser {
    fn new(ctx: egui::Context) -> Self {
        let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
        let places = [("Desktop", "Desktop"), ("Documents", "Documents"), ("Downloads", "Downloads"), ("Pictures", "Pictures")]
            .into_iter()
            .map(|(n, d)| (n, home.join(d)))
            .filter(|p| p.1.is_dir())
            .collect();
        let mut b = Browser { cwd: None, items: vec![], err: None, at: Instant::now(), edit: None, focus: false, dir: 0.0, drives: vec![], places, live: Default::default(), seen: 0 };
        let live = b.live.clone();
        std::thread::spawn(move || loop {
            let d = drives();
            let key = |v: &[Entry]| v.iter().map(|e| (e.path.clone(), e.space.map(|s| s.1))).collect::<Vec<_>>();
            let mut l = live.lock().unwrap();
            if key(&l.1) != key(&d) {
                *l = (l.0 + 1, d);
                ctx.request_repaint();
            }
            drop(l);
            std::thread::sleep(Duration::from_secs(2));
        });
        b.go(None);
        b
    }

    fn go(&mut self, to: Option<PathBuf>) {
        let r = match &to {
            None => {
                self.drives = drives();
                Ok(self.drives.clone())
            }
            Some(d) => read(d),
        };
        (self.items, self.err) = match r {
            Ok(v) => (v, None),
            Err(e) => (vec![], Some(e.to_string())),
        };
        self.dir = match (&self.cwd, &to) {
            (None, Some(_)) => 1.0,
            (Some(_), None) => -1.0,
            (Some(a), Some(b)) if a == b => 0.0,
            (Some(a), Some(b)) if b.starts_with(a) => 1.0,
            (Some(a), Some(b)) if a.starts_with(b) => -1.0,
            _ => 0.0,
        };
        self.cwd = to;
        self.edit = None;
        self.at = Instant::now();
    }

    fn up(&mut self) {
        let to = self.cwd.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        self.go(to);
    }
}

fn drives() -> Vec<Entry> {
    (b'C'..=b'Z')
        .filter_map(|c| {
            let p = PathBuf::from(format!("{}:\\", c as char));
            let total = fs4::total_space(&p).ok()?;
            Some(Entry { name: format!("Drive {}:", c as char), dir: true, size: 0, space: Some((fs4::available_space(&p).unwrap_or(0), total)), path: p })
        })
        .collect()
}

fn read(d: &Path) -> io::Result<Vec<Entry>> {
    let mut v: Vec<Entry> = std::fs::read_dir(d)?
        .filter_map(|e| {
            let e = e.ok()?;
            let ft = e.file_type().ok()?;
            (!ft.is_symlink()).then(|| Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                path: e.path(),
                dir: ft.is_dir(),
                size: e.metadata().map_or(0, |m| m.len()),
                space: None,
            })
        })
        .collect();
    v.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
    Ok(v)
}

fn entry(p: PathBuf) -> Option<Entry> {
    let m = std::fs::metadata(&p).ok()?;
    Some(Entry { name: p.file_name()?.to_string_lossy().into_owned(), dir: m.is_dir(), size: m.len(), space: None, path: p })
}

fn space_of(s: &str) -> Option<(u64, u64)> {
    let a = Path::new(s.trim()).ancestors().find(|a| !a.as_os_str().is_empty() && a.exists())?;
    Some((fs4::available_space(a).ok()?, fs4::total_space(a).ok()?))
}

fn has(sel: &[Entry], p: &Path) -> bool {
    sel.iter().any(|e| e.path == p)
}

#[derive(Clone)]
enum Upd {
    Idle,
    Busy(&'static str),
    Current,
    New(String),
    Err(String),
}

type Outcome = (Result<Report, String>, Result<PathBuf, String>);

struct App {
    br: Browser,
    sel: Vec<Entry>,
    kind: Kind,
    local: String,
    host: String,
    port: String,
    user: String,
    pass: String,
    key: String,
    rpath: String,
    threads: usize,
    verify: bool,
    resume: bool,
    progress: Arc<Progress>,
    job: Option<(JoinHandle<Outcome>, Instant)>,
    what: &'static str,
    phase_start: (Phase, Instant),
    result: Option<Result<Report, String>>,
    log: Option<Result<PathBuf, String>>,
    view: Option<View>,
    popup: bool,
    mini: Rect,
    reveal: bool,
    flash: Flash,
    upd: Arc<Mutex<Upd>>,
    dspace: (String, Option<(u64, u64)>),
    born: Instant,
}

impl App {
    fn target(&self) -> Result<Target, String> {
        let port = |d: u16| if self.port.trim().is_empty() { Ok(d) } else { self.port.trim().parse().map_err(|_| "Port must be a number".to_string()) };
        let need = |v: &str, what: &str| if v.trim().is_empty() { Err(format!("Enter {what}")) } else { Ok(v.trim().to_string()) };
        Ok(match self.kind {
            Kind::Local => Target::Local(need(&self.local, "a destination folder")?.into()),
            Kind::Sftp => Target::Sftp {
                host: need(&self.host, "a host")?,
                port: port(22)?,
                user: need(&self.user, "a user name")?,
                pass: (!self.pass.is_empty()).then(|| self.pass.clone()),
                key: (!self.key.trim().is_empty()).then(|| PathBuf::from(self.key.trim())),
                path: need(&self.rpath, "a path on the server")?,
            },
            Kind::Ftp => Target::Ftp {
                host: need(&self.host, "a host")?,
                port: port(21)?,
                user: if self.user.trim().is_empty() { "anonymous".into() } else { self.user.trim().into() },
                pass: self.pass.clone(),
                path: need(&self.rpath, "a path on the server")?,
            },
        })
    }

    fn launch(&mut self, what: &'static str, from: Vec<String>, work: impl FnOnce(&Target, &Progress) -> io::Result<Report> + Send + 'static) {
        let target = match self.target() {
            Err(e) => return self.result = Some(Err(e)),
            Ok(t) => t,
        };
        (self.result, self.log, self.view, self.flash) = (None, None, None, Flash::default());
        self.progress = Arc::new(Progress::default());
        self.what = what;
        self.popup = true;
        let p = self.progress.clone();
        let h = std::thread::spawn(move || {
            let res = work(&target, &p).map_err(|e| e.to_string());
            let log = log::save(&log::root(), what, &from, &target.label(), &res).map_err(|e| e.to_string());
            (res, log)
        });
        self.job = Some((h, Instant::now()));
    }

    fn start(&mut self, skip_denied: bool) {
        let srcs: Vec<PathBuf> = self.sel.iter().filter(|e| !e.path.ancestors().skip(1).any(|a| has(&self.sel, a))).map(|e| e.path.clone()).collect();
        let from = srcs.iter().map(|s| s.display().to_string()).collect();
        let (threads, verify, resume) = (self.threads, self.verify, self.resume);
        self.launch("copy", from, move |t, p| copyindex::run(&srcs, t, threads, verify, resume, skip_denied, p));
    }

    fn verify_again(&mut self, files: Files, hashes: Vec<Option<Hash>>, from: String) {
        let threads = self.threads;
        self.launch("verify", vec![from], move |t, p| copyindex::reverify(files, hashes, t, threads, p));
    }

    fn restart_as_admin(&self) -> Result<(), String> {
        let mut args: Vec<String> = self.sel.iter().map(|e| quote_arg(&e.path.to_string_lossy())).collect();
        if self.kind == Kind::Local && !self.local.trim().is_empty() {
            args.push("--dest".into());
            args.push(quote_arg(self.local.trim()));
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(hwnd: *mut std::ffi::c_void, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
        }
        let (op, file, params) = (wide("runas"), wide(&exe.to_string_lossy()), wide(&args.join(" ")));
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), file.as_ptr(), params.as_ptr(), std::ptr::null(), 1) };
        if r <= 32 {
            return Err("Administrator rights were not granted".into());
        }
        std::process::exit(0)
    }

    fn verify_last(&mut self) {
        if let Some(Ok(r)) = &self.result {
            let from = match &self.log {
                Some(Ok(d)) => d.display().to_string(),
                _ => "previous run".into(),
            };
            self.verify_again(r.files.clone(), r.hashes.clone(), from);
        }
    }

    fn verify_from_log(&mut self) {
        let Some(dir) = rfd::FileDialog::new().set_title("Log folder of the copy to check").set_directory(log::root()).pick_folder() else { return };
        match log::load(&dir) {
            Err(e) => self.result = Some(Err(format!("Cannot read {}: {e}", dir.join("index.tsv").display()))),
            Ok((files, hashes, dest)) => {
                if Target::parse(&dest).is_ok_and(|t| matches!(t, Target::Local(_))) && !dest.is_empty() {
                    self.kind = Kind::Local;
                    self.local = dest;
                }
                self.verify_again(files, hashes, dir.display().to_string());
            }
        }
    }

    fn poll(&mut self) {
        if self.job.as_ref().is_some_and(|(h, _)| h.is_finished()) {
            let (h, _) = self.job.take().unwrap();
            let (res, log) = h.join().unwrap_or_else(|_| (Err("Internal thread error".into()), Err("not saved".into())));
            self.view = res.as_ref().ok().map(View::new);
            self.result = Some(res);
            self.log = Some(log);
            self.dspace.0 = "\0".into();
        }
        let ph = *self.progress.phase.lock().unwrap();
        if ph != self.phase_start.0 {
            self.phase_start = (ph, Instant::now());
        }
    }

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            mark(ui.painter(), r.center());
            ui.label(RichText::new("CopyIndex").family(semi()).size(18.0).color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, &github_icon(ui.ctx())).on_hover_text("CopyIndex on GitHub").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://github.com/{REPO}")));
                }
                if link(ui, "Report a problem").on_hover_text("Opens a new issue on GitHub").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(issue_url()));
                }
                vsep(ui);
                self.update_status(ui);
            });
        });
    }

    fn update_status(&mut self, ui: &mut Ui) {
        let version = || RichText::new(format!("v{VERSION}")).monospace().color(MUTED);
        let u = self.upd.lock().unwrap().clone();
        match u {
            Upd::New(v) => {
                ui.label(version());
                if ui.add(Button::new(RichText::new(format!("Update to v{v}")).color(ON_ACCENT)).fill(ACCENT)).clicked() {
                    install(self.upd.clone());
                }
            }
            Upd::Busy(s) => {
                ui.label(version());
                ui.add(egui::Spinner::new().size(14.0).color(MUTED));
                ui.label(RichText::new(s).color(TEXT2));
            }
            Upd::Current => {
                let upd = self.upd.clone();
                ui.menu_button(RichText::new(format!("v{VERSION}")).monospace().color(TEXT2), |ui| {
                    ui.label(RichText::new("Up to date").color(MUTED));
                    if ui.button("Check again").clicked() {
                        check_update(upd.clone());
                        ui.close();
                    }
                    if installed() && ui.button("Repair install").clicked() {
                        install(upd.clone());
                        ui.close();
                    }
                    if ui.button("Release notes").clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://github.com/{REPO}/releases")));
                        ui.close();
                    }
                })
                .response
                .on_hover_text("Up to date");
                dot(ui, ACCENT);
            }
            Upd::Err(e) => {
                ui.label(version());
                if link(ui, "Check for updates").on_hover_text(e).clicked() {
                    check_update(self.upd.clone());
                }
                dot(ui, WARN);
            }
            Upd::Idle => {
                ui.label(version());
                if link(ui, "Check for updates").clicked() {
                    check_update(self.upd.clone());
                }
            }
        }
    }

    fn side(&mut self, ui: &mut Ui, running: bool) {
        let fade_p = ui.ctx().animate_bool_with_time_and_easing(id("fade_p"), running || self.log.is_some(), dt(0.25), cubic_out);
        let fade_r = ui.ctx().animate_bool_with_time_and_easing(id("fade_r"), self.result.is_some(), dt(0.25), cubic_out);

        card(ui, |ui| {
            ui.horizontal(|ui| {
                label(ui, "Selected");
                if !self.sel.is_empty() {
                    ui.label(RichText::new(self.sel.len().to_string()).monospace().color(MUTED));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.sel.is_empty() && !running && link(ui, "Clear").clicked() {
                        self.sel.clear();
                    }
                });
            });
            if self.sel.is_empty() {
                egui::Frame::new().fill(BG).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(16)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Nothing selected yet").color(TEXT2));
                    ui.add_space(4.0);
                    for (k, what) in [("Click", "selects a file or folder"), ("Double-click", "opens a folder")] {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            keycap(ui, k);
                            ui.label(RichText::new(what).color(MUTED));
                        });
                    }
                });
                return;
            }
            let (mut rm, mut reveal) = (None, None);
            ScrollArea::vertical().id_salt("sel").max_height(216.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, e) in self.sel.iter().enumerate() {
                    let (r0, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                    let born = ui.ctx().memory_mut(|m| *m.data.get_temp_mut_or_insert_with(id(("born", &e.path)), Instant::now));
                    let k = ease(ui, born, 0.0, 0.22);
                    let r = r0.translate(vec2(-8.0 * (1.0 - k), 0.0));
                    let resp = ui.interact(r0, id(("sel", &e.path)), Sense::click());
                    let xr = Rect::from_center_size(pos2(r.right() - 18.0, r.center().y), vec2(24.0, 24.0));
                    let x = ui.interact(xr, id(("x", &e.path)), Sense::click());
                    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || x.hovered(), dt(0.12));
                    let mut p = ui.painter().clone();
                    p.multiply_opacity(k);
                    let p = &p;
                    p.rect_filled(r, 6.0, HOVER.gamma_multiply(h));
                    let cy = r.center().y;
                    icon(p, pos2(r.left() + 16.0, cy), e, TEXT2);
                    let w = r.width() - 72.0;
                    text(p, pos2(r.left() + 36.0, cy - 8.0), &e.name, FontId::proportional(14.0), TEXT, w, false);
                    let parent = e.path.parent().map_or(String::new(), |p| p.display().to_string());
                    text(p, pos2(r.left() + 36.0, cy + 9.0), &parent, FontId::proportional(12.0), MUTED, w, false);
                    if h > 0.0 && !running {
                        p.rect_filled(xr, 6.0, FIELD.gamma_multiply(if x.hovered() { h } else { 0.0 }));
                        p.text(xr.center(), Align2::CENTER_CENTER, "×", FontId::proportional(16.0), TEXT2.gamma_multiply(h));
                    }
                    if x.clicked() && !running {
                        rm = Some(i);
                    } else if resp.clicked() {
                        reveal = Some(e.path.parent().map(Path::to_path_buf));
                    }
                }
            });
            if let Some(i) = rm {
                let e = self.sel.remove(i);
                ui.ctx().memory_mut(|m| m.data.remove::<Instant>(id(("born", &e.path))));
            }
            if let Some(to) = reveal {
                self.br.go(to);
            }
        });
        ui.add_space(12.0);

        ui.add_enabled_ui(!running, |ui| {
            card(ui, |ui| {
                label(ui, "Destination");
                seg(ui, &mut self.kind);
                ui.add_space(4.0);
                match self.kind {
                    Kind::Local => {
                        ui.horizontal(|ui| {
                            let w = ui.available_width() - 88.0;
                            field(ui, &mut self.local, "E:\\Backup  or  \\\\server\\share", w, false);
                            if ui.button("Browse").clicked() {
                                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                                    self.local = p.display().to_string();
                                }
                            }
                        });
                        if self.dspace.0 != self.local {
                            self.dspace = (self.local.clone(), space_of(&self.local));
                        }
                        if let Some((free, total)) = self.dspace.1 {
                            ui.add_space(4.0);
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
                            let tw = text(ui.painter(), pos2(r.right(), r.center().y), &format!("{} free of {}", human(free), human(total)), FontId::monospace(12.0), MUTED, r.width(), true);
                            usage(ui.painter(), Rect::from_min_max(pos2(r.left(), r.center().y - 2.0), pos2(r.right() - tw - 12.0, r.center().y + 2.0)), free, total);
                        }
                    }
                    Kind::Sftp | Kind::Ftp => remote_fields(ui, self),
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Parallel transfers").color(TEXT2));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (auto, buf) = copyindex::tune(0);
                        let ram = copyindex::total_ram().map_or("unknown".into(), human);
                        let on = self.threads == 0;
                        let why = format!("Automatic: {auto} transfers with {} buffers each, from {} CPU threads and {ram} RAM", human(buf as u64), std::thread::available_parallelism().map_or(0, |n| n.get()));
                        if ui.selectable_label(on, "Auto").on_hover_text(why).clicked() {
                            self.threads = if on { auto } else { 0 };
                        }
                        ui.label(RichText::new(if on { auto } else { self.threads }.to_string()).monospace().color(MUTED));
                    });
                });
                if self.threads != 0 {
                    ui.scope(|ui| {
                        ui.spacing_mut().slider_width = ui.available_width();
                        ui.add(egui::Slider::new(&mut self.threads, 1..=32).show_value(false));
                    });
                }
                toggle(ui, &mut self.verify, "Verify hashes after copying");
                toggle(ui, &mut self.resume, "Copy only what is missing in the destination");
            });
        });

        ui.add_space(16.0);
        let n = self.sel.len();
        if running {
            if cta(ui, "Stop", FIELD, TEXT, true) {
                self.progress.cancel.store(true, Relaxed);
            }
        } else {
            if cta(ui, &if n == 0 { "Select what to copy".into() } else { format!("Copy {n} {}", plural(n, "item", "items")) }, ACCENT, ON_ACCENT, n > 0) {
                self.start(false);
            }
            ui.vertical_centered(|ui| {
                if link(ui, "Check an earlier copy from its log folder").clicked() {
                    self.verify_from_log();
                }
            });
        }

        ui.add_space(12.0);
        let has_run = running || self.log.is_some();
        if fade_p > 0.0 && has_run {
            ui.scope(|ui| {
                ui.multiply_opacity(fade_p);
                ui.add_space((1.0 - fade_p) * 8.0);
                let seal = matches!(&self.result, Some(Ok(r)) if r.verified && r.ok());
                let steps = steps_of(self.what, self.verify || self.resume);
                let (rect, open) = progress_card(ui, &self.progress, self.phase_start.1, running, end_tone(&self.result), steps, seal);
                self.mini = rect;
                if std::mem::take(&mut self.reveal) {
                    ui.scroll_to_rect(rect, Some(Align::Min));
                }
                if open {
                    self.popup = true;
                }
            });
            ui.add_space(12.0);
        }
        if let Some(r) = &self.result {
            let mut act = None;
            ui.scope(|ui| {
                ui.multiply_opacity(fade_r);
                ui.add_space((1.0 - fade_r) * 8.0);
                act = result_card(ui, r, self.log.as_ref());
            });
            match act {
                Some(Act::Details) => self.popup = true,
                Some(Act::Again) => self.verify_last(),
                Some(Act::Log) => open_log(self.log.as_ref()),
                _ => {}
            }
        }
    }

    fn minimize(&mut self) {
        self.popup = false;
        self.reveal = true;
    }

    fn overlay(&mut self, ctx: &egui::Context, running: bool) {
        let show = self.popup && (running || self.log.is_some());
        let k = ctx.animate_bool_with_time_and_easing(id("popup"), show, dt(0.32), cubic_out);
        if k <= 0.0 {
            return;
        }
        if show && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.minimize();
        }
        let screen = ctx.content_rect();
        let full = screen.shrink2(vec2(40.0, 32.0));
        let mini = if self.mini.width() > 0.0 { self.mini } else { Rect::from_center_size(full.center(), full.size() * 0.6) };
        let rect = Rect::from_min_max(mini.min.lerp(full.min, k), mini.max.lerp(full.max, k));

        egui::Area::new(id("dim")).order(egui::Order::Middle).fixed_pos(screen.min).constrain(false).show(ctx, |ui| {
            let resp = ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha((150.0 * k) as u8));
            if resp.clicked() {
                self.minimize();
            }
        });
        egui::Area::new(id("popup")).order(egui::Order::Foreground).fixed_pos(rect.min).constrain(false).show(ctx, |ui| {
            ui.allocate_rect(rect, Sense::click());
            ui.painter().rect(rect, 10.0, SURFACE, Stroke::new(1.0, EDGE.gamma_multiply(0.6)), StrokeKind::Inside);
            let c = ((k - 0.4) / 0.6).clamp(0.0, 1.0);
            if c <= 0.0 {
                return;
            }
            let inner = rect.shrink2(vec2(28.0, 24.0));
            ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)), |ui| {
                ui.set_clip_rect(inner.expand(6.0));
                ui.multiply_opacity(c);
                self.popup_body(ui, running);
            });
        });
    }

    fn popup_body(&mut self, ui: &mut Ui, running: bool) {
        let p = self.progress.clone();
        let ph = *p.phase.lock().unwrap();
        let verify_job = self.what == "verify";
        ui.horizontal(|ui| {
            let title = match (&self.result, ph) {
                (Some(Err(_)), _) => "Stopped by an error",
                (Some(Ok(r)), _) if !r.denied.is_empty() => "Needs administrator",
                (Some(Ok(r)), _) if r.cancelled => "Cancelled",
                (Some(Ok(_)), _) if verify_job => "Check finished",
                (Some(Ok(_)), _) => "Copy finished",
                (_, Phase::Index) if verify_job => "Preparing",
                (_, Phase::Index) => "Indexing",
                (_, Phase::Copy) => "Copying",
                (_, Phase::Verify) => "Verifying",
                _ => "Starting",
            };
            ui.label(RichText::new(title).family(semi()).size(20.0).color(TEXT));
            ui.add_space(12.0);
            steps(ui, &p, ph, running, end_tone(&self.result), steps_of(self.what, self.verify || self.resume));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(if running { "Minimize" } else { "Close" }).on_hover_text("Esc").clicked() {
                    self.minimize();
                }
                if running && ui.button("Stop").clicked() {
                    p.cancel.store(true, Relaxed);
                }
            });
        });
        ui.add_space(12.0);
        stats(ui, &p, ph, self.phase_start.1, running);
        ui.add_space(12.0);

        let tally = tally(&p);
        legend(ui, &tally, p.state.get().is_some());
        ui.add_space(10.0);

        let done_h = match &self.result {
            None => 0.0,
            Some(Ok(r)) if !r.denied.is_empty() => 150.0 + 22.0 * r.denied.len().min(7) as f32,
            Some(Ok(r)) if !r.problems.is_empty() => {
                let causes = (self.view.as_ref().map_or(1, |v| v.causes.len()) + 1).min(6) as f32;
                let files = r.problems.len().min(8) as f32;
                (150.0 + (causes * 30.0).max(files * 22.0)).min(ui.available_height() - 100.0)
            }
            Some(_) => 96.0,
        };
        let map = vec2(ui.available_width(), (ui.available_height() - done_h).max(40.0));
        let (flash, result, view) = (&mut self.flash, &self.result, &self.view);
        let tip = |ui: &mut Ui, i: usize| {
            let Some(list) = p.list.get() else { return };
            let (rel, size) = &list[i];
            let s = p.state.get().map_or(st::WAITING, |v| v[i].load(Relaxed));
            let (col, name) = state_look(s);
            ui.label(RichText::new(rel).monospace().color(TEXT));
            ui.horizontal(|ui| {
                swatch(ui, col);
                ui.label(RichText::new(format!("{name} · {}", human(*size))).color(TEXT2));
            });
            if let (Some(Ok(r)), Some(v)) = (result, view) {
                if let Some(&k) = v.err_of.get(&i) {
                    ui.label(RichText::new(format!("{}{}", r.problems[k].err, r.problems[k].detail)).color(if s == st::MISMATCH { BAD } else { WARN }));
                }
            }
        };
        file_map(ui, map, &p, running, end_tone(result), flash, &tip);

        let Some(res) = &self.result else { return };
        ui.add_space(14.0);
        let mut act = None;
        match res {
            Err(e) => {
                ui.label(RichText::new(e).color(BAD));
            }
            Ok(r) => {
                ui.horizontal(|ui| {
                    if r.verified && r.ok() {
                        let (rr, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                        ui.painter().circle_filled(rr.center(), 10.0, ACCENT);
                        tick(ui.painter(), rr.center(), ON_ACCENT);
                    }
                    ui.label(RichText::new(r.verdict()).family(semi()).size(15.0).color(verdict_color(r)));
                    ui.label(RichText::new(format!("{} in {}", human(r.bytes()), dur(r.secs as u64))).monospace().color(MUTED));
                });
                if !r.denied.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Windows refused access to these. Restart CopyIndex as administrator to copy them, or copy everything else and list them as problems.").color(TEXT2));
                    ui.add_space(6.0);
                    for d in r.denied.iter().take(6) {
                        ui.label(RichText::new(d).monospace().color(TEXT));
                    }
                    if r.denied.len() > 6 {
                        ui.label(RichText::new(format!("and {} more", r.denied.len() - 6)).color(MUTED));
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if !copyindex::is_admin() && ui.add(Button::new(RichText::new("Restart as administrator").color(ON_ACCENT)).fill(ACCENT)).clicked() {
                            act = Some(Act::Admin);
                        }
                        if ui.button("Copy without them").clicked() {
                            act = Some(Act::Skip);
                        }
                    });
                }
                if let Some(line) = unverified_note(r) {
                    ui.label(RichText::new(line).color(TEXT2));
                }
                if let Some(v) = &mut self.view {
                    if !r.problems.is_empty() {
                        ui.add_space(8.0);
                        let h = (ui.available_height() - 44.0).max(60.0);
                        problems_panel(ui, r, v, h);
                    }
                }
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if matches!(self.log, Some(Ok(_))) && ui.button("Open log folder").clicked() {
                act = Some(Act::Log);
            }
            if matches!(res, Ok(r) if r.hashes.iter().any(Option::is_some)) && ui.button("Verify again").on_hover_text("Read the destination again and compare with these hashes").clicked() {
                act = Some(Act::Again);
            }
            log_line(ui, self.log.as_ref());
        });
        match act {
            Some(Act::Again) => self.verify_last(),
            Some(Act::Log) => open_log(self.log.as_ref()),
            Some(Act::Skip) => self.start(true),
            Some(Act::Admin) => {
                if let Err(e) = self.restart_as_admin() {
                    self.result = Some(Err(e));
                }
            }
            _ => {}
        }
    }
}

enum Act {
    Admin,
    Skip,
    Details,
    Again,
    Log,
}

struct View {
    causes: Vec<(String, Vec<usize>)>,
    sel: Option<usize>,
    err_of: HashMap<usize, usize>,
}

impl View {
    fn new(r: &Report) -> Self {
        let err_of = r.problems.iter().enumerate().filter_map(|(k, p)| Some((p.file?, k))).collect();
        View { causes: r.causes(), sel: None, err_of }
    }
}

#[derive(Default)]
struct Flash {
    seen: Vec<u8>,
    at: Vec<f32>,
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.poll();
        let running = self.job.is_some();
        if running {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
        egui::Frame::new().fill(BG).inner_margin(Margin::same(24)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            let enter = |ui: &mut Ui, k: f32| {
                ui.multiply_opacity(k);
                ui.add_space(8.0 * (1.0 - k));
            };
            let k = [0.0, 0.06, 0.12].map(|d| ease(ui, self.born, d, 0.35));
            ui.scope(|ui| {
                enter(ui, k[0]);
                self.header(ui);
            });
            ui.add_space(16.0 - 8.0 * (1.0 - k[0]));
            let h = ui.available_height();
            let rw = (ui.available_width() * 0.36).clamp(320.0, 420.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                let lw = ui.available_width() - rw - 16.0;
                ui.allocate_ui_with_layout(vec2(lw, h), Layout::top_down(Align::Min), |ui| {
                    enter(ui, k[1]);
                    ui.set_min_size(vec2(lw, h));
                    ui.add_enabled_ui(!running, |ui| browser(ui, &mut self.br, &mut self.sel));
                });
                ui.allocate_ui_with_layout(vec2(rw, h), Layout::top_down(Align::Min), |ui| {
                    enter(ui, k[2]);
                    ui.set_min_size(vec2(rw, h));
                    ScrollArea::vertical().id_salt("right").auto_shrink([false, false]).show(ui, |ui| self.side(ui, running));
                });
            });
        });
        let ctx = ui.ctx().clone();
        self.overlay(&ctx, running);
    }
}

fn browser(ui: &mut Ui, b: &mut Browser, sel: &mut Vec<Entry>) {
    let fresh = { let l = b.live.lock().unwrap(); (l.0 != b.seen).then(|| (l.0, l.1.clone())) };
    if let Some((v, d)) = fresh {
        b.seen = v;
        b.drives = d;
        if b.cwd.is_none() {
            b.items = b.drives.clone();
        }
    }
    if ui.is_enabled() && ui.input(|i| i.key_pressed(Key::F5)) {
        b.go(b.cwd.clone());
    }
    if ui.is_enabled() && b.edit.is_none() && ui.ctx().memory(|m| m.focused().is_none()) && ui.input(|i| i.key_pressed(Key::Backspace)) && b.cwd.is_some() {
        b.up();
    }
    egui::Frame::new().fill(SURFACE).stroke(Stroke::new(1.0, LINE)).corner_radius(CornerRadius::same(12)).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

        egui::Frame::new().inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if ui.add_enabled(b.cwd.is_some(), Button::new("↑").min_size(vec2(32.0, 32.0))).on_hover_text("Up one folder (Backspace)").clicked() {
                    b.up();
                }
                if ui.add(Button::new("⟳").min_size(vec2(32.0, 32.0))).on_hover_text("Refresh (F5)").clicked() {
                    b.go(b.cwd.clone());
                }
                let all = !b.items.is_empty() && b.items.iter().all(|e| has(sel, &e.path));
                let label = if all { "Deselect all" } else { "Select all" };
                crumbs(ui, b, ui.available_width() - 140.0);
                if ui.add_enabled(!b.items.is_empty(), Button::new(label).min_size(vec2(132.0, 32.0))).clicked() {
                    if all {
                        sel.retain(|s| !b.items.iter().any(|e| e.path == s.path));
                    } else {
                        sel.extend(b.items.iter().filter(|e| !has(sel, &e.path)).cloned().collect::<Vec<_>>());
                    }
                }
            });
        });
        hline(ui);

        let h = ui.available_height();
        let wide = ui.available_width() > 560.0;
        ui.horizontal_top(|ui| {
            if wide {
                ui.allocate_ui_with_layout(vec2(184.0, h), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_size(vec2(184.0, h));
                    egui::Frame::new().inner_margin(Margin::same(8)).show(ui, |ui| sidebar(ui, b));
                });
                let x = ui.cursor().left();
                ui.painter().vline(x, ui.max_rect().y_range(), Stroke::new(1.0, LINE));
                ui.add_space(1.0);
            }
            egui::Frame::new().inner_margin(Margin::same(8)).show(ui, |ui| ui.vertical(|ui| list(ui, b, sel)));
        });
    });
}

fn crumbs(ui: &mut Ui, b: &mut Browser, w: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    let edit_hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || b.edit.is_some(), dt(0.12));
    ui.painter().rect(rect, 8.0, FIELD, Stroke::new(1.0, LINE.lerp_to_gamma(EDGE, edit_hover)), StrokeKind::Inside);

    if let Some(s) = &mut b.edit {
        let r = ui.put(rect.shrink2(vec2(10.0, 0.0)), egui::TextEdit::singleline(s).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
        if std::mem::take(&mut b.focus) {
            r.request_focus();
        }
        if r.lost_focus() {
            let p = PathBuf::from(s.trim());
            if ui.input(|i| i.key_pressed(Key::Enter)) && p.exists() {
                b.go(Some(if p.is_dir() { p } else { p.parent().map_or(p.clone(), Path::to_path_buf) }));
            } else {
                b.edit = None;
            }
        }
        return;
    }

    let mut segs: Vec<(String, Option<PathBuf>)> = vec![("This PC".into(), None)];
    if let Some(c) = &b.cwd {
        let mut a: Vec<&Path> = c.ancestors().collect();
        a.reverse();
        segs.extend(a.into_iter().map(|p| {
            let name = p.file_name().map_or_else(|| p.display().to_string().trim_end_matches('\\').to_string(), |n| n.to_string_lossy().into_owned());
            (name, Some(p.to_path_buf()))
        }));
    }
    let fits = |segs: &[(String, Option<PathBuf>)]| segs.iter().map(|s| ui.painter().layout_no_wrap(s.0.clone(), FontId::proportional(14.0), TEXT).size().x + 30.0).sum::<f32>() < w;
    while !fits(&segs) && segs.len() > 2 {
        let i = if segs[1].0 == "…" { 2 } else { 1 };
        if i == segs.len() - 1 {
            segs.remove(0);
            continue;
        }
        segs.remove(i);
        if i == 1 {
            segs.insert(1, ("…".into(), None));
        }
    }
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
    child.set_clip_rect(rect.shrink(1.0));
    child.spacing_mut().item_spacing.x = 0.0;
    let mut go = None;
    let n = segs.len();
    for (i, (name, path)) in segs.into_iter().enumerate() {
        if i > 0 {
            child.label(RichText::new(" › ").color(MUTED));
        }
        if name == "…" {
            child.label(RichText::new("…").color(MUTED));
            continue;
        }
        let col = if i == n - 1 { TEXT } else { TEXT2 };
        if child.add(Button::new(RichText::new(name).color(col)).frame(false).min_size(vec2(0.0, 26.0))).clicked() {
            go = Some(path);
        }
    }
    if let Some(g) = go {
        b.go(g);
    } else if resp.clicked() {
        b.edit =Some(b.cwd.as_ref().map_or(String::new(), |c| c.display().to_string()));
        b.focus = true;
    }
}

fn sidebar(ui: &mut Ui, b: &mut Browser) {
    ui.spacing_mut().item_spacing.y = 2.0;
    let mut to: Option<Option<PathBuf>> = None;
    let pc = Entry { name: String::new(), path: PathBuf::new(), dir: true, size: 0, space: Some((0, 0)) };
    if side_row(ui, &pc, "This PC", b.cwd.is_none()) {
        to = Some(None);
    }
    section(ui, "Places");
    for (name, p) in &b.places {
        let e = Entry { name: String::new(), path: p.clone(), dir: true, size: 0, space: None };
        if side_row(ui, &e, name, b.cwd.as_ref() == Some(p)) {
            to = Some(Some(p.clone()));
        }
    }
    section(ui, "Drives");
    for d in &b.drives {
        let active = b.cwd.as_ref().is_some_and(|c| c.starts_with(&d.path));
        if side_row(ui, d, &d.name, active) {
            to = Some(Some(d.path.clone()));
        }
    }
    if let Some(t) = to {
        b.go(t);
    }
}

fn section(ui: &mut Ui, t: &str) {
    ui.add_space(16.0);
    ui.add(egui::Label::new(RichText::new(t).color(MUTED).small()).selectable(false));
    ui.add_space(2.0);
}

fn side_row(ui: &mut Ui, e: &Entry, label: &str, active: bool) -> bool {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let resp = ui.interact(r, id(("side", label)), Sense::click());
    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), dt(0.12));
    let a = ui.ctx().animate_bool_with_time(resp.id.with("a"), active, dt(0.16));
    let p = ui.painter();
    p.rect_filled(r, 6.0, HOVER.gamma_multiply((0.6 * h).max(a)));
    if a > 0.0 {
        let bar = Rect::from_center_size(pos2(r.left() + 1.5, r.center().y), vec2(3.0, 16.0 * a));
        p.rect_filled(bar, 1.5, ACCENT);
    }
    let col = if active { TEXT } else { TEXT2 };
    icon(p, pos2(r.left() + 20.0, r.center().y), e, col);
    text(p, pos2(r.left() + 40.0, r.center().y), label, FontId::proportional(14.0), col, r.width() - 48.0, false);
    resp.clicked()
}

fn list(ui: &mut Ui, b: &mut Browser, sel: &mut Vec<Entry>) {
    ui.set_min_size(ui.available_size());
    let room = ui.available_width() > 360.0;

    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let small = FontId::proportional(12.0);
    text(ui.painter(), pos2(hr.left() + 68.0, hr.center().y), "Name", small.clone(), MUTED, 200.0, false);
    if room {
        text(ui.painter(), pos2(hr.right() - 12.0, hr.center().y), if b.cwd.is_none() { "Space" } else { "Size" }, small, MUTED, 200.0, true);
    }

    let implied = b.cwd.as_ref().is_some_and(|c| c.ancestors().any(|a| has(sel, a)));
    let body = vec2(ui.available_width(), (ui.available_height() - 33.0).max(0.0));
    let mut nav = None;
    ui.allocate_ui_with_layout(body, Layout::top_down(Align::Min), |ui| {
        ui.set_min_size(body);
        let empty = |ui: &mut Ui, msg: &str, col: Color32| {
            ui.add_space(48.0);
            ui.vertical_centered(|ui| ui.label(RichText::new(msg).color(col)));
        };
        if let Some(e) = &b.err {
            return empty(ui, &format!("Cannot open: {e}"), TEXT2);
        }
        if b.items.is_empty() {
            return empty(ui, "Empty folder", MUTED);
        }
        ScrollArea::vertical().id_salt(("list", &b.cwd)).auto_shrink([false, false]).show_rows(ui, 36.0, b.items.len(), |ui, range| {
            for (k, e) in b.items[range].iter().enumerate() {
                let (r0, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
                let resp = ui.interact(r0, id(&e.path), Sense::click());
                let t = ease(ui, b.at, k.min(16) as f32 * 0.012, 0.22);
                let r = r0.translate(vec2(b.dir * 12.0 * (1.0 - t), 0.0));
                let on = implied || has(sel, &e.path);
                let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), dt(0.12));
                let s = ui.ctx().animate_bool_with_time_and_easing(resp.id.with("s"), on, dt(0.16), cubic_out);
                let mut p = ui.painter().clone();
                p.multiply_opacity(t);
                let p = &p;
                p.rect_filled(r, 6.0, HOVER.gamma_multiply(h * 0.8));
                p.rect_filled(r, 6.0, ACCENT.gamma_multiply(0.08 * s));
                let cy = r.center().y;
                check(p, pos2(r.left() + 20.0, cy), s, implied);
                icon(p, pos2(r.left() + 48.0, cy), e, TEXT2);

                let right = r.right() - 12.0;
                let meta_w = if !room {
                    0.0
                } else if let Some((free, total)) = e.space {
                    let tw = text(p, pos2(right, cy), &format!("{} free of {}", human(free), human(total)), FontId::monospace(12.0), MUTED, 220.0, true);
                    usage(p, Rect::from_min_size(pos2(right - tw - 76.0, cy - 2.0), vec2(64.0, 4.0)), free, total);
                    tw + 88.0
                } else if !e.dir {
                    text(p, pos2(right, cy), &human(e.size), FontId::monospace(12.0), MUTED, 120.0, true)
                } else {
                    0.0
                };
                text(p, pos2(r.left() + 68.0, cy), &e.name, FontId::proportional(14.0), TEXT, r.width() - 68.0 - meta_w - 24.0, false);

                if resp.clicked() && !implied {
                    match sel.iter().position(|x| x.path == e.path) {
                        Some(i) => drop(sel.remove(i)),
                        None => sel.push(e.clone()),
                    }
                }
                if resp.double_clicked() && e.dir {
                    nav = Some(e.path.clone());
                }
            }
        });
    });

    hline(ui);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let n = b.items.len();
    let mut msg = format!("{} {}", group(n as u64), plural(n, "item", "items"));
    if implied {
        msg += " · whole folder selected";
    }
    text(ui.painter(), pos2(r.left() + 12.0, r.center().y), &msg, FontId::proportional(12.0), MUTED, r.width() - 200.0, false);
    if b.cwd.is_some() {
        let tw = text(ui.painter(), pos2(r.right() - 12.0, r.center().y), "up one folder", FontId::proportional(12.0), MUTED, 120.0, true);
        keycap_at(ui.painter(), pos2(r.right() - 20.0 - tw, r.center().y), "Backspace");
    }
    if let Some(p) = nav {
        b.go(Some(p));
    }
}

fn text(p: &Painter, pos: Pos2, s: &str, font: FontId, col: Color32, max_w: f32, right: bool) -> f32 {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, col);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    let g = p.layout_job(job);
    let sz = g.size();
    let x = if right { pos.x - sz.x } else { pos.x };
    p.galley(pos2(x, pos.y - sz.y / 2.0), g, col);
    sz.x
}

fn icon(p: &Painter, c: Pos2, e: &Entry, col: Color32) {
    let s = Stroke::new(1.5, col);
    if e.space.is_some() {
        if e.path.as_os_str().is_empty() {
            let r = Rect::from_center_size(c - vec2(0.0, 2.0), vec2(16.0, 11.0));
            p.rect_stroke(r, 2.0, s, StrokeKind::Middle);
            p.line_segment([pos2(c.x - 4.0, r.bottom() + 3.5), pos2(c.x + 4.0, r.bottom() + 3.5)], s);
        } else {
            let r = Rect::from_center_size(c, vec2(16.0, 10.0));
            p.rect_stroke(r, 2.0, s, StrokeKind::Middle);
            p.circle_filled(pos2(r.right() - 4.0, c.y), 1.3, col);
        }
    } else if e.dir {
        let r = Rect::from_center_size(c + vec2(0.0, 1.0), vec2(16.0, 12.0));
        p.add(Shape::closed_line(
            vec![
                pos2(r.left(), r.top() - 2.0),
                pos2(r.left() + 5.5, r.top() - 2.0),
                pos2(r.left() + 7.5, r.top()),
                pos2(r.right(), r.top()),
                r.right_bottom(),
                r.left_bottom(),
            ],
            s,
        ));
    } else {
        let r = Rect::from_center_size(c, vec2(12.0, 16.0));
        p.add(Shape::closed_line(vec![r.left_top(), pos2(r.right() - 4.0, r.top()), pos2(r.right(), r.top() + 4.0), r.right_bottom(), r.left_bottom()], s));
        p.add(Shape::line(vec![pos2(r.right() - 4.0, r.top()), pos2(r.right() - 4.0, r.top() + 4.0), pos2(r.right(), r.top() + 4.0)], s));
    }
}

fn check(p: &Painter, c: Pos2, t: f32, implied: bool) {
    let r = Rect::from_center_size(c, vec2(16.0, 16.0));
    let (fill, ink) = if implied { (MUTED, BG) } else { (ACCENT, ON_ACCENT) };
    p.rect_stroke(r, 4.0, Stroke::new(1.0, EDGE.lerp_to_gamma(fill, t)), StrokeKind::Inside);
    if t > 0.0 {
        p.rect_filled(r.shrink(8.0 * (1.0 - t)), 4.0 * t, fill);
        tick(p, c, ink.gamma_multiply(t));
    }
}

fn tick(p: &Painter, c: Pos2, col: Color32) {
    p.add(Shape::line(vec![c + vec2(-4.0, 0.0), c + vec2(-1.0, 3.0), c + vec2(4.0, -3.5)], Stroke::new(1.8, col)));
}

fn mark(p: &Painter, c: Pos2) {
    let back = Rect::from_center_size(c - vec2(3.0, 3.0), vec2(18.0, 18.0));
    p.rect_stroke(back, 5.0, Stroke::new(1.5, MUTED), StrokeKind::Inside);
    let front = back.translate(vec2(6.0, 6.0));
    p.rect_filled(front.expand(2.0), 7.0, BG);
    p.rect_filled(front, 5.0, ACCENT);
    tick(p, front.center(), ON_ACCENT);
}

fn ease(ui: &Ui, since: Instant, delay: f32, dur: f32) -> f32 {
    if calm() {
        return 1.0;
    }
    let t = ((since.elapsed().as_secs_f32() - delay) / dur).clamp(0.0, 1.0);
    if t < 1.0 {
        ui.ctx().request_repaint();
    }
    cubic_out(t)
}

fn keycap_at(p: &Painter, right_center: Pos2, k: &str) -> f32 {
    let g = p.layout_no_wrap(k.into(), FontId::monospace(11.0), TEXT2);
    let r = Rect::from_min_max(pos2(right_center.x - g.size().x - 12.0, right_center.y - 10.0), pos2(right_center.x, right_center.y + 10.0));
    p.rect(r, 4.0, FIELD, Stroke::new(1.0, EDGE), StrokeKind::Inside);
    p.hline(r.x_range().shrink(3.0), r.bottom() - 1.0, Stroke::new(1.0, EDGE));
    p.galley(r.center() - g.size() / 2.0 - vec2(0.0, 1.0), g, TEXT2);
    r.width()
}

fn keycap(ui: &mut Ui, k: &str) {
    let w = ui.painter().layout_no_wrap(k.into(), FontId::monospace(11.0), TEXT2).size().x + 12.0;
    let (r, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
    keycap_at(ui.painter(), r.right_center(), k);
}

fn cta(ui: &mut Ui, label: &str, fill: Color32, ink: Color32, enabled: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), if enabled { Sense::click() } else { Sense::hover() });
    let h = ui.ctx().animate_bool_with_time(resp.id, enabled && resp.hovered(), dt(0.12));
    let d = ui.ctx().animate_bool_with_time(resp.id.with("d"), enabled && resp.is_pointer_button_down_on(), dt(0.06));
    let r = r.shrink(1.5 * d);
    let (fill, stroke, ink) = if enabled { (fill.lerp_to_gamma(Color32::WHITE, 0.08 * h), fill.lerp_to_gamma(Color32::WHITE, 0.12), ink) } else { (SURFACE, LINE, MUTED) };
    ui.painter().rect(r, 8.0, fill, Stroke::new(1.0, stroke), StrokeKind::Inside);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::new(14.0, semi()), ink);
    if enabled {
        resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn toggle(ui: &mut Ui, v: &mut bool, label: &str) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    if resp.clicked() {
        *v = !*v;
    }
    let t = ui.ctx().animate_bool_with_time_and_easing(resp.id, *v, dt(0.16), cubic_out);
    check(ui.painter(), pos2(r.left() + 8.0, r.center().y), t, false);
    text(ui.painter(), pos2(r.left() + 28.0, r.center().y), label, FontId::proportional(14.0), if resp.hovered() { TEXT } else { TEXT2 }, r.width() - 28.0, false);
}

fn usage(p: &Painter, r: Rect, free: u64, total: u64) {
    let used = if total > 0 { 1.0 - free as f32 / total as f32 } else { 0.0 };
    p.rect_filled(r, 2.0, FIELD);
    p.rect_filled(Rect::from_min_size(r.min, vec2(r.width() * used, r.height())), 2.0, if used > 0.9 { BAD } else { TEXT2 });
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

fn semi() -> FontFamily {
    FontFamily::Name("semi".into())
}

fn ledger(ui: &mut Ui, ph: Phase, frac: f32, seal: Option<f32>) -> Rect {
    let (cell, gap, rows) = (8.0, 3.0, 6);
    let w = ui.available_width();
    let cols = ((w + gap) / (cell + gap)).floor().max(1.0) as usize;
    let n = (cols * rows) as f32;
    let (r, _) = ui.allocate_exact_size(vec2(w, rows as f32 * (cell + gap) - gap), Sense::hover());
    let x0 = r.left() + (w - (cols as f32 * (cell + gap) - gap)) / 2.0;
    let scan = (ui.input(|i| i.time) as f32 * 0.7).fract() * (cols as f32 + 8.0) - 4.0;
    if seal.is_some_and(|t| t < cols as f32 * 0.012 + 0.4) {
        ui.ctx().request_repaint();
    }
    let p = ui.painter();
    for i in 0..cols * rows {
        let (c, row) = ((i / rows) as f32, (i % rows) as f32);
        let v = (frac * n - i as f32).clamp(0.0, 1.0);
        let col = match ph {
            Phase::Index => FIELD.lerp_to_gamma(EDGE, (1.0 - (scan - c).abs() / 4.0).max(0.0)),
            Phase::Copy => FIELD.lerp_to_gamma(COPIED, v),
            Phase::Verify => COPIED.lerp_to_gamma(ACCENT, v),
            Phase::Done => match seal {
                Some(t) => COPIED.lerp_to_gamma(ACCENT, cubic_out(((t - c * 0.012) / 0.3).clamp(0.0, 1.0))),
                None => COPIED,
            },
            Phase::Idle => FIELD,
        };
        p.rect_filled(Rect::from_min_size(pos2(x0 + c * (cell + gap), r.top() + row * (cell + gap)), vec2(cell, cell)), 2.0, col);
    }
    r
}

fn hline(ui: &mut Ui) {
    let r = ui.available_rect_before_wrap();
    ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, LINE));
    ui.add_space(1.0);
}

fn link(ui: &mut Ui, t: &str) -> egui::Response {
    ui.add(Button::new(RichText::new(t).color(TEXT2)).frame(false))
}

fn dot(ui: &mut Ui, c: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 3.0, c);
}

fn vsep(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(9.0, 16.0), Sense::hover());
    ui.painter().vline(r.center().x, r.y_range(), Stroke::new(1.0, LINE));
}

fn icon_button(ui: &mut Ui, tex: &egui::TextureHandle) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = resp.hovered() || resp.has_focus();
    if hot {
        ui.painter().rect_filled(r, 8.0, HOVER);
    }
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    ui.painter().image(tex.id(), Rect::from_center_size(r.center(), vec2(18.0, 18.0)), uv, if hot { TEXT } else { TEXT2 });
    resp
}

fn github_icon(ctx: &egui::Context) -> egui::TextureHandle {
    let key = id("github_icon");
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        return t;
    }
    let png = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/github.png")).expect("github.png");
    let img = egui::ColorImage::from_rgba_unmultiplied([png.width as usize, png.height as usize], &png.rgba);
    let t = ctx.load_texture("github", img, egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)));
    ctx.data_mut(|d| d.insert_temp(key, t.clone()));
    t
}

fn quote_arg(a: &str) -> String {
    let tail = a.len() - a.trim_end_matches('\\').len();
    format!("\"{a}{}\"", "\\".repeat(tail))
}

fn issue_url() -> String {
    let body = format!("CopyIndex v{VERSION}\n\nWhat happened:\n\nWhat you expected:\n\nSteps to reproduce:\n");
    format!("https://github.com/{REPO}/issues/new?body={}", percent_encoding::utf8_percent_encode(&body, percent_encoding::NON_ALPHANUMERIC))
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> Rect {
    egui::Frame::new().fill(SURFACE).stroke(Stroke::new(1.0, LINE)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(20)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    })
    .response
    .rect
}

fn label(ui: &mut Ui, t: &str) {
    ui.label(RichText::new(t).family(semi()).color(TEXT));
}

fn field(ui: &mut Ui, s: &mut String, hint: &str, w: f32, pw: bool) {
    ui.add(egui::TextEdit::singleline(s).hint_text(RichText::new(hint).color(MUTED)).password(pw).desired_width(w).margin(Margin::symmetric(10, 8)));
}

fn seg(ui: &mut Ui, kind: &mut Kind) {
    let opts = [(Kind::Local, "Disk / SMB"), (Kind::Sftp, "SFTP / SSH"), (Kind::Ftp, "FTP")];
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    let w = (r.width() - 4.0) / 3.0;
    let idx = opts.iter().position(|o| o.0 == *kind).unwrap_or(0) as f32;
    let x = ui.ctx().animate_value_with_time(id("seg"), idx, dt(0.18));
    let p = ui.painter().clone();
    p.rect_filled(r, 8.0, FIELD);
    let cell = |i: f32| Rect::from_min_size(pos2(r.left() + 2.0 + i * w, r.top() + 2.0), vec2(w, r.height() - 4.0));
    p.rect(cell(x), 6.0, HOVER, Stroke::new(1.0, Color32::from_white_alpha(12)), StrokeKind::Inside);
    for (i, (k, name)) in opts.into_iter().enumerate() {
        let resp = ui.interact(cell(i as f32), id(("seg", i)), Sense::click());
        if resp.clicked() {
            *kind = k;
        }
        let col = if *kind == k { TEXT } else if resp.hovered() { TEXT2 } else { MUTED };
        p.text(cell(i as f32).center(), Align2::CENTER_CENTER, name, FontId::proportional(13.0), col);
    }
}

fn remote_fields(ui: &mut Ui, a: &mut App) {
    let sftp = a.kind == Kind::Sftp;
    egui::Grid::new("remote").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        let w = ui.available_width() - 92.0;
        let row = |ui: &mut Ui, l: &str, v: &mut String, hint: &str, pw: bool| {
            ui.label(RichText::new(l).color(MUTED));
            field(ui, v, hint, w, pw);
            ui.end_row();
        };
        row(ui, "Host", &mut a.host, "192.168.1.20", false);
        row(ui, "Port", &mut a.port, if sftp { "22" } else { "21" }, false);
        row(ui, "User", &mut a.user, if sftp { "admin" } else { "anonymous" }, false);
        row(ui, "Password", &mut a.pass, if sftp { "empty = ssh-agent" } else { "" }, true);
        if sftp {
            row(ui, "Key", &mut a.key, "C:\\Users\\ja\\.ssh\\id_ed25519", false);
        }
        row(ui, "Path", &mut a.rpath, "/srv/backup", false);
    });
}

fn steps_of(what: &str, verify: bool) -> &'static [(Phase, &'static str)] {
    match (what, verify) {
        ("verify", _) => &[(Phase::Verify, "Read back and compare")],
        (_, true) => &[(Phase::Index, "Index"), (Phase::Copy, "Copy"), (Phase::Verify, "Verify")],
        (_, false) => &[(Phase::Index, "Index"), (Phase::Copy, "Copy")],
    }
}

fn steps(ui: &mut Ui, p: &Progress, ph: Phase, running: bool, end: Option<Color32>, list: &[(Phase, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (i, &(step, name)) in list.iter().enumerate() {
            let (done, cur) = ((ph as u8) > (step as u8), ph == step);
            if i > 0 {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 12.0), Sense::hover());
                ui.painter().line_segment([r.left_center(), r.right_center()], Stroke::new(1.5, if done || cur { ACCENT } else { LINE }));
            }
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            let c = r.center();
            if cur && running {
                ui.painter().circle_stroke(c, 6.0, Stroke::new(2.0, LINE));
                let (b, tot) = (p.bytes.load(Relaxed), p.total.load(Relaxed));
                if ph == Phase::Index || tot == 0 {
                    let a =if calm() { 0.0 } else { ui.input(|i| i.time) as f32 * 4.0 };
                    arc(ui.painter(), c, 6.0, a, a + 1.6, Stroke::new(2.0, ACCENT));
                } else {
                    let f = (b as f32 / tot as f32).clamp(0.0, 1.0);
                    arc(ui.painter(), c, 6.0, -std::f32::consts::FRAC_PI_2, -std::f32::consts::FRAC_PI_2 + f * std::f32::consts::TAU, Stroke::new(2.0, ACCENT));
                }
            } else {
                ui.painter().circle_filled(c, 4.0, if done { ACCENT } else if cur { end.unwrap_or(TEXT) } else { LINE });
            }
            ui.label(RichText::new(name).color(if cur { TEXT } else if done { TEXT2 } else { MUTED }));
        }
    });
}

fn end_tone(result: &Option<Result<Report, String>>) -> Option<Color32> {
    match result {
        Some(Err(_)) => Some(BAD),
        Some(Ok(r)) if r.cancelled || !r.denied.is_empty() => Some(WARN),
        _ => None,
    }
}

fn arc(p: &Painter, c: Pos2, r: f32, from: f32, to: f32, s: Stroke) {
    let pts = (0..=32).map(|k| from + (to - from) * k as f32 / 32.0).map(|a| c + vec2(a.cos(), a.sin()) * r).collect();
    p.add(Shape::line(pts, s));
}

fn stats(ui: &mut Ui, p: &Progress, ph: Phase, since: Instant, running: bool) {
    let (b, tot, f, ft) = (p.bytes.load(Relaxed), p.total.load(Relaxed), p.files.load(Relaxed), p.file_total.load(Relaxed));
    let frac = done_frac(p, ph);
    let fs = ui.ctx().animate_value_with_time(id("frac"), frac, dt(0.3)).clamp(0.0, 1.0);
    let secs = since.elapsed().as_secs_f64().max(0.001);
    let speed = b as f64 / secs;
    match ph {
        Phase::Index | Phase::Idle => {
            ui.horizontal(|ui| {
                ui.label(RichText::new(group(f as u64)).monospace().size(28.0).color(TEXT));
                ui.label(RichText::new(format!("files found · {}", human(b))).monospace().color(TEXT2));
            });
        }
        Phase::Copy | Phase::Verify | Phase::Done => {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                ui.label(RichText::new(format!("{:.0}", fs * 100.0)).monospace().size(28.0).color(TEXT));
                ui.label(RichText::new("%").monospace().size(16.0).color(MUTED));
                if running {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let fspeed = f as f64 / secs;
                        let by_bytes = if speed > 0.0 { tot.saturating_sub(b) as f64 / speed } else { 0.0 };
                        let by_files = if fspeed > 0.0 { ft.saturating_sub(f) as f64 / fspeed } else { 0.0 };
                        let eta = by_bytes.max(by_files) as u64;
                        ui.label(RichText::new(format!("{}/s · {} left", human(speed as u64), dur(eta))).monospace().color(MUTED));
                    });
                }
            });
            ui.label(RichText::new(format!("{} / {} files · {} / {}", group(f as u64), group(ft as u64), human(b), human(tot))).monospace().color(TEXT2));
        }
    }
    if running {
        let cur = p.current.lock().unwrap().clone();
        ui.add(egui::Label::new(RichText::new(cur).color(MUTED).small()).truncate());
    }
}

fn done_frac(p: &Progress, ph: Phase) -> f32 {
    if ph == Phase::Done {
        return 1.0;
    }
    let part = |a: u64, b: u64| if b > 0 { a as f32 / b as f32 } else { 1.0 };
    let (b, tot, f, ft) = (p.bytes.load(Relaxed), p.total.load(Relaxed), p.files.load(Relaxed), p.file_total.load(Relaxed));
    if ft == 0 { 0.0 } else { (part(b, tot) + part(f as u64, ft as u64)) / 2.0 }
}

fn tally(p: &Progress) -> [(usize, u64); 6] {
    let mut out = [(0, 0); 6];
    if let (Some(list), Some(state)) = (p.list.get(), p.state.get()) {
        for (s, f) in state.iter().zip(list.iter()) {
            let o = &mut out[s.load(Relaxed) as usize];
            o.0 += 1;
            o.1 += f.1;
        }
    }
    out
}

fn swatch(ui: &mut Ui, col: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().rect_filled(r, 2.0, col);
}

fn legend(ui: &mut Ui, tally: &[(usize, u64); 6], known: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for s in [st::WAITING, st::BUSY, st::COPIED, st::VERIFIED, st::FAILED, st::MISMATCH] {
            let (n, b) = tally[s as usize];
            let always = matches!(s, st::WAITING | st::COPIED | st::VERIFIED);
            if !known || (n == 0 && !always) {
                continue;
            }
            let (col, name) = state_look(s);
            swatch(ui, col);
            ui.label(RichText::new(name).color(TEXT2));
            ui.label(RichText::new(group(n as u64)).monospace().color(TEXT));
            if s != st::BUSY {
                ui.label(RichText::new(human(b)).monospace().color(MUTED));
            }
            ui.add_space(14.0);
        }
        if !known {
            ui.label(RichText::new("Every square is one file. The map fills in as files are found.").color(MUTED));
        }
    });
}

fn file_map(ui: &mut Ui, size: Vec2, p: &Progress, running: bool, end: Option<Color32>, fl: &mut Flash, tip: &dyn Fn(&mut Ui, usize)) {
    let left = end.map_or(WAIT, |e| WAIT.lerp_to_gamma(e, 0.4));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let (list, states) = (p.list.get(), p.state.get());
    let n = list.map_or(p.files.load(Relaxed), |l| l.len());
    ui.painter().rect_filled(rect, 6.0, BG);
    if n == 0 {
        return;
    }
    let now = ui.input(|i| i.time) as f32;
    if let Some(s) = states {
        if fl.seen.len() != s.len() {
            fl.seen = s.iter().map(|x| x.load(Relaxed)).collect();
            fl.at = vec![f32::MIN; s.len()];
        }
        for (i, x) in s.iter().enumerate() {
            let v = x.load(Relaxed);
            if v != fl.seen[i] {
                fl.seen[i] = v;
                fl.at[i] = now;
            }
        }
    }

    let area = rect.shrink(8.0);
    let ppp = ui.ctx().pixels_per_point();
    let (w, h) = (area.width() * ppp, area.height() * ppp);
    let pitch = (w * h / n as f32).sqrt().floor().clamp(2.0, (22.0 * ppp).round());
    let gap = if pitch >= 9.0 { 2.0 } else if pitch >= 3.0 { 1.0 } else { 0.0 };
    let cols = ((w / pitch).floor() as usize).max(1);
    let rows = n.div_ceil(cols);
    let x0 = ((area.left() * ppp).round() + ((w - cols as f32 * pitch) / 2.0).floor()) / ppp;
    let (step, cell) = (pitch / ppp, (pitch - gap) / ppp);
    let mut flashing = false;

    ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
        ScrollArea::vertical().id_salt("map").auto_shrink([false, false]).show_viewport(ui, |ui, vp| {
            ui.set_height(rows as f32 * step);
            let slack = (area.height() - rows as f32 * step).max(0.0) / 2.0;
            let y0 = ((ui.max_rect().top() + slack) * ppp).round() / ppp;
            let r0 = (vp.min.y / step).floor().max(0.0) as usize;
            let r1 = ((vp.max.y / step).ceil() as usize + 1).min(rows);
            let mut mesh = egui::Mesh::default();
            let count = (r1.saturating_sub(r0) * cols).min(n);
            mesh.reserve_vertices(count * 4);
            mesh.reserve_triangles(count * 2);
            for r in r0..r1 {
                for c in 0..cols {
                    let i = r * cols + c;
                    if i >= n {
                        break;
                    }
                    let mut col = match states {
                        Some(s) => match s[i].load(Relaxed) {
                            st::WAITING if !running => left,
                            v => state_look(v).0,
                        },
                        None if !running => left,
                        None if calm() => WAIT,
                        None => WAIT.lerp_to_gamma(EDGE, (((c + r) as f32 * 0.06 - now * 2.5).sin() * 0.5 + 0.5).powi(8)),
                    };
                    if states.is_some() && !calm() {
                        let age = now - fl.at[i];
                        if age < 0.5 {
                            col = col.lerp_to_gamma(Color32::WHITE, 0.45 * (1.0 - age / 0.5).powi(2));
                            flashing = true;
                        }
                    }
                    mesh.add_colored_rect(Rect::from_min_size(pos2(x0 + c as f32 * step, y0 + r as f32 * step), vec2(cell, cell)), col);
                }
            }
            ui.painter().add(Shape::mesh(mesh));

            let resp = ui.interact(ui.max_rect(), id("map-hover"), Sense::hover());
            if let (Some(pos), Some(_)) = (resp.hover_pos(), list) {
                let (c, r) = (((pos.x - x0) / step).floor(), ((pos.y - y0) / step).floor());
                let i = r as usize * cols + c as usize;
                if c >= 0.0 && (c as usize) < cols && r >= 0.0 && i < n {
                    let cr = Rect::from_min_size(pos2(x0 + c * step, y0 + r * step), vec2(cell, cell));
                    ui.painter().rect_stroke(cr.expand(1.5), 2.0, Stroke::new(1.5, TEXT), StrokeKind::Outside);
                    resp.on_hover_ui_at_pointer(|ui| tip(ui, i));
                }
            }
        });
    });
    if flashing || (states.is_none() && running) {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
}

fn problems_panel(ui: &mut Ui, r: &Report, v: &mut View, h: f32) {
    let w = ui.available_width();
    let lw = (w * 0.42).min(460.0);
    ui.allocate_ui_with_layout(vec2(w, h), Layout::left_to_right(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        ui.allocate_ui_with_layout(vec2(lw, h), Layout::top_down(Align::Min), |ui| {
            ui.set_min_size(vec2(lw, h));
            ui.label(RichText::new("Problems by cause").family(semi()).color(TEXT));
            ScrollArea::vertical().id_salt("causes").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let rows: Vec<(Option<usize>, String, usize)> =
                    std::iter::once((None, "All problems".to_string(), r.problems.len())).chain(v.causes.iter().enumerate().map(|(k, (c, l))| (Some(k), c.clone(), l.len()))).collect();
                for (k, cause, count) in rows {
                    let (rr, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                    let on = v.sel == k;
                    let hv = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), dt(0.12));
                    ui.painter().rect_filled(rr, 6.0, if on { HOVER } else { HOVER.gamma_multiply(0.6 * hv) });
                    let ink = if on { TEXT } else { TEXT2 };
                    text(ui.painter(), pos2(rr.left() + 64.0, rr.center().y), &group(count as u64), FontId::monospace(12.0), ink, 60.0, true);
                    text(ui.painter(), pos2(rr.left() + 76.0, rr.center().y), &cause, FontId::proportional(13.0), ink, rr.width() - 84.0, false);
                    if resp.clone().on_hover_text(&cause).clicked() {
                        v.sel = k;
                    }
                }
            });
        });
        let rw = ui.available_width();
        ui.allocate_ui_with_layout(vec2(rw, h), Layout::top_down(Align::Min), |ui| {
            ui.set_min_size(vec2(rw, h));
            let all: Vec<usize>;
            let list: &[usize] = match v.sel {
                Some(k) => &v.causes[k].1,
                None => {
                    all = (0..r.problems.len()).collect();
                    &all
                }
            };
            ui.label(RichText::new(format!("{} {}", group(list.len() as u64), plural(list.len(), "file or folder", "files and folders"))).family(semi()).color(TEXT));
            ScrollArea::vertical().id_salt(("plist", v.sel)).auto_shrink([false, false]).show_rows(ui, 22.0, list.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for &k in &list[range] {
                    let pr: &Problem = &r.problems[k];
                    let (rr, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                    let col = if pr.stage == "verify" { BAD } else { WARN };
                    ui.painter().rect_filled(Rect::from_center_size(pos2(rr.left() + 5.0, rr.center().y), vec2(6.0, 6.0)), 1.0, col);
                    text(ui.painter(), pos2(rr.left() + 16.0, rr.center().y), &format!("{}{}", pr.path, pr.detail), FontId::monospace(12.0), TEXT2, rr.width() - 20.0, false);
                    resp.on_hover_text(pr.to_string());
                }
            });
        });
    });
}

fn verdict_color(r: &Report) -> Color32 {
    if r.ok() {
        TEXT
    } else if r.problems.iter().any(|p| p.stage == "verify") {
        BAD
    } else {
        WARN
    }
}

fn unverified_note(r: &Report) -> Option<String> {
    let (nf, bf) = r.count(st::FAILED);
    let (nw, bw) = r.count(st::WAITING);
    let mut parts = vec![];
    if nf > 0 {
        parts.push(format!("{} {} ({}) could not be copied, so there was nothing to verify", group(nf as u64), plural(nf, "file", "files"), human(bf)));
    }
    if nw > 0 {
        parts.push(format!("{} {} ({}) were not reached", group(nw as u64), plural(nw, "file", "files"), human(bw)));
    }
    if r.skipped > 0 {
        parts.push(format!("{} {} already in the destination, not copied again but checked by hash", group(r.skipped as u64), plural(r.skipped, "file was", "files were")));
    }
    if !r.extra.is_empty() {
        parts.push(format!("{} extra {} in the destination (not an error)", group(r.extra.len() as u64), plural(r.extra.len(), "file", "files")));
    }
    (!parts.is_empty()).then(|| parts.join(" · ") + ".")
}

fn log_line(ui: &mut Ui, log: Option<&Result<PathBuf, String>>) {
    match log {
        Some(Ok(d)) => ui.add(egui::Label::new(RichText::new(format!("Log: {}", d.display())).color(MUTED).small()).truncate()),
        Some(Err(e)) => ui.add(egui::Label::new(RichText::new(format!("Log not saved: {e}")).color(WARN).small()).truncate()),
        None => return,
    };
}

fn open_log(log: Option<&Result<PathBuf, String>>) {
    if let Some(Ok(d)) = log {
        let _ = Command::new("explorer").arg(d).spawn();
    }
}

fn progress_card(ui: &mut Ui, p: &Progress, since: Instant, running: bool, end: Option<Color32>, list: &[(Phase, &str)], seal: bool) -> (Rect, bool) {
    let ph = *p.phase.lock().unwrap();
    let mut open = false;
    let rect = card(ui, |ui| {
        ui.horizontal(|ui| {
            steps(ui, p, ph, running, end, list);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if link(ui, "Show files").clicked() {
                    open = true;
                }
            });
        });
        ui.add_space(14.0);
        let frac = done_frac(p, ph);
        let fs = ui.ctx().animate_value_with_time(id("frac"), frac, dt(0.3));
        let r = ledger(ui, ph, fs.clamp(0.0, 1.0), (ph == Phase::Done && seal).then(|| since.elapsed().as_secs_f32()));
        if ui.interact(r, id("ledger"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            open = true;
        }
        ui.add_space(14.0);
        stats(ui, p, ph, since, running);
    });
    (rect, open)
}

fn result_card(ui: &mut Ui, r: &Result<Report, String>, log: Option<&Result<PathBuf, String>>) -> Option<Act> {
    let mut act = None;
    card(ui, |ui| {
        match r {
            Err(e) => {
                ui.label(RichText::new(e).color(BAD));
            }
            Ok(r) => {
                ui.horizontal(|ui| {
                    if r.verified && r.ok() {
                        let (rr, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                        ui.painter().circle_filled(rr.center(), 10.0, ACCENT);
                        tick(ui.painter(), rr.center(), ON_ACCENT);
                    }
                    ui.add(egui::Label::new(RichText::new(r.verdict()).family(semi()).size(15.0).color(verdict_color(r))).wrap());
                });
                ui.label(RichText::new(format!("{} in {} · {}/s average", human(r.bytes()), dur(r.secs as u64), human((r.bytes() as f64 / r.secs.max(0.001)) as u64))).monospace().color(MUTED));
                ui.add_space(6.0);
                for s in [st::VERIFIED, st::COPIED, st::FAILED, st::MISMATCH, st::WAITING] {
                    let (n, b) = r.count(s);
                    if n == 0 {
                        continue;
                    }
                    ui.horizontal(|ui| {
                        let (col, name) = state_look(s);
                        swatch(ui, col);
                        ui.label(RichText::new(if s == st::WAITING { "Not reached" } else { name }).color(TEXT2));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(human(b)).monospace().color(MUTED));
                            ui.label(RichText::new(group(n as u64)).monospace().color(TEXT));
                        });
                    });
                }
                if let Some(line) = unverified_note(r) {
                    ui.add(egui::Label::new(RichText::new(line).color(TEXT2).small()).wrap());
                }
                for (c, v) in r.causes().iter().take(3) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(group(v.len() as u64)).monospace().color(TEXT));
                        ui.add(egui::Label::new(RichText::new(c).color(MUTED).small()).truncate());
                    });
                }
            }
        }
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if r.is_ok() && ui.button("Details").clicked() {
                act = Some(Act::Details);
            }
            if matches!(log, Some(Ok(_))) && ui.button("Open log folder").clicked() {
                act = Some(Act::Log);
            }
            if matches!(r, Ok(r) if r.hashes.iter().any(Option::is_some)) && ui.button("Verify again").clicked() {
                act = Some(Act::Again);
            }
        });
        log_line(ui, log);
    });
    act
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

fn dur(s: u64) -> String {
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

fn curl(args: &[&str]) -> Result<String, String> {
    let o = Command::new("curl.exe").args(args).creation_flags(0x0800_0000).output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn ver(s: &str) -> Vec<u32> {
    s.split('.').map(|x| x.parse().unwrap_or(0)).collect()
}

fn check_update(u: Arc<Mutex<Upd>>) {
    *u.lock().unwrap() = Upd::Busy("Checking");
    std::thread::spawn(move || {
        let url = format!("https://github.com/{REPO}/releases/latest");
        let r = curl(&["-sS", "-o", "NUL", "-w", "%{redirect_url}", &url]).and_then(|loc| {
            loc.rsplit_once("/tag/v").map(|(_, v)| v.trim().to_string()).ok_or_else(|| "no public releases on GitHub".to_string())
        });
        *u.lock().unwrap() = match r {
            Ok(v) if ver(&v) > ver(VERSION) => Upd::New(v),
            Ok(_) => Upd::Current,
            Err(e) => Upd::Err(e),
        };
    });
}

fn install(u: Arc<Mutex<Upd>>) {
    *u.lock().unwrap() = Upd::Busy("Downloading installer");
    std::thread::spawn(move || {
        let f = std::env::temp_dir().join("CopyIndex-setup.exe");
        let url = format!("https://github.com/{REPO}/releases/latest/download/CopyIndex-setup.exe");
        let r = curl(&["-sSLf", "-o", &f.to_string_lossy(), &url])
            .and_then(|_| Command::new(&f).args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]).spawn().map_err(|e| e.to_string()));
        match r {
            Ok(_) => std::process::exit(0),
            Err(e) => *u.lock().unwrap() = Upd::Err(e),
        }
    });
}

fn installed() -> bool {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("unins000.exe").exists())).unwrap_or(false)
}

fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, file, fam) in [("ui", "segoeui.ttf", FontFamily::Proportional), ("consolas", "consola.ttf", FontFamily::Monospace), ("cascadia", "CascadiaMono.ttf", FontFamily::Monospace)] {
        if let Ok(b) = std::fs::read(format!("C:\\Windows\\Fonts\\{file}")) {
            fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(b)));
            fonts.families.get_mut(&fam).unwrap().insert(0, name.into());
        }
    }
    let mut semi_fam = fonts.families[&FontFamily::Proportional].clone();
    if let Ok(b) = std::fs::read("C:\\Windows\\Fonts\\seguisb.ttf") {
        fonts.font_data.insert("semi".into(), Arc::new(egui::FontData::from_owned(b)));
        semi_fam.insert(0, "semi".into());
    }
    fonts.families.insert(semi(), semi_fam);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::proportional(20.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 32.0;
        s.animation_time = dt(0.12);
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.extreme_bg_color = FIELD;
        v.override_text_color = None;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        let r = CornerRadius::same(8);
        for (w, fill, stroke) in [
            (&mut v.widgets.noninteractive, SURFACE, LINE),
            (&mut v.widgets.inactive, FIELD, LINE),
            (&mut v.widgets.hovered, HOVER, EDGE),
            (&mut v.widgets.active, HOVER, ACCENT),
            (&mut v.widgets.open, HOVER, LINE),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, stroke);
            w.corner_radius = r;
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.fg_stroke.color = TEXT;
        v.widgets.inactive.fg_stroke.color = TEXT;
        v.widgets.hovered.fg_stroke.color = TEXT;
        v.widgets.active.fg_stroke.color = TEXT;
    });
}

fn main() -> eframe::Result {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("CopyIndex").with_inner_size([1200.0, 780.0]).with_min_inner_size([980.0, 620.0])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon.png")).unwrap_or_default()),
        ..Default::default()
    };
    eframe::run_native(
        "CopyIndex",
        opts,
        Box::new(|cc| {
            CALM.store(animations_off(), Relaxed);
            style(&cc.egui_ctx);
            let upd = Arc::new(Mutex::new(Upd::Idle));
            check_update(upd.clone());
            let (mut sel, mut dest, mut args) = (vec![], String::new(), std::env::args_os().skip(1));
            while let Some(a) = args.next() {
                if a == "--dest" {
                    dest = args.next().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                } else if let Some(e) = std::path::absolute(&a).ok().and_then(entry) {
                    sel.push(e);
                }
            }
            let mut br = Browser::new(cc.egui_ctx.clone());
            if let Some(e) = sel.first() {
                br.go(e.path.parent().map(Path::to_path_buf));
            }
            Ok(Box::new(App {
                br,
                sel,
                kind: Kind::Local,
                local: dest,
                host: String::new(),
                port: String::new(),
                user: String::new(),
                pass: String::new(),
                key: String::new(),
                rpath: String::new(),
                threads: 0,
                verify: true,
                resume: false,
                progress: Arc::new(Progress::default()),
                job: None,
                what: "copy",
                phase_start: (Phase::Idle, Instant::now()),
                result: None,
                log: None,
                view: None,
                popup: false,
                mini: Rect::NOTHING,
                reveal: false,
                flash: Flash::default(),
                upd,
                dspace: ("\0".into(), None),
                born: Instant::now(),
            }))
        }),
    )
}

fn id(k: impl std::hash::Hash + std::fmt::Debug) -> Id {
    Id::NULL.with(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_tone_marks_error_and_cancel() {
        assert_eq!(end_tone(&None), None);
        assert_eq!(end_tone(&Some(Err("boom".into()))), Some(BAD));
        assert_eq!(end_tone(&Some(Ok(Report { cancelled: true, ..Default::default() }))), Some(WARN));
        assert_eq!(end_tone(&Some(Ok(Report::default()))), None);
    }

    #[test]
    fn end_tone_marks_denied() {
        assert_eq!(end_tone(&Some(Ok(Report { denied: vec!["x".into()], ..Default::default() }))), Some(WARN));
    }

    #[test]
    fn admin_restart_args_survive_windows_parsing() {
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn CommandLineToArgvW(cmd: *const u16, n: *mut i32) -> *mut *mut u16;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LocalFree(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        }
        let orig = [r"E:\", r"C:\Program Files\My App", r"\\server\share\dir\", "D:\\a b\\\\", r"C:\x"];
        let line = std::iter::once("app.exe".to_string()).chain(orig.iter().map(|a| quote_arg(a))).collect::<Vec<_>>().join(" ");
        let wide: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let mut n = 0;
        let argv = unsafe { CommandLineToArgvW(wide.as_ptr(), &mut n) };
        let parsed: Vec<String> = (1..n as usize)
            .map(|i| unsafe {
                let p = *argv.add(i);
                let len = (0..).take_while(|&k| *p.add(k) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
            })
            .collect();
        unsafe { LocalFree(argv.cast()) };
        assert_eq!(parsed, orig, "{line}");
    }

    #[test]
    fn issue_link_carries_version() {
        let u = issue_url();
        assert!(u.starts_with(&format!("https://github.com/{REPO}/issues/new?body=")));
        assert!(u.contains(&format!("CopyIndex%20v{}", VERSION.replace('.', "%2E"))), "{u}");
        assert!(!u[u.find('?').unwrap()..].contains(' ') && !u.contains('\n'));
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(ver("0.10.0") > ver("0.9.9"));
        assert!(ver("1.0") > ver("0.99.99"));
        assert_eq!(ver(VERSION).len(), 3);
        assert!(ver(VERSION) > ver("0.4.0"));
    }

    #[test]
    fn github_icon_is_a_white_mask() {
        let png = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/github.png")).unwrap();
        assert_eq!((png.width, png.height), (64, 64));
        let alpha: Vec<u8> = png.rgba.chunks(4).map(|p| p[3]).collect();
        assert!(alpha.contains(&0) && alpha.contains(&255));
        assert!(png.rgba.chunks(4).filter(|p| p[3] > 0).all(|p| p[0] == 255 && p[1] == 255 && p[2] == 255));
    }
}
