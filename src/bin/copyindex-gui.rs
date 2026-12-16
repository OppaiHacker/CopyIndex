#![windows_subsystem = "windows"]

use copyindex::{Phase, Progress, Report, dest::Target, human};
use eframe::egui::text::{LayoutJob, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Button, Color32, CornerRadius, FontFamily, FontId, Id, Key, Layout, Margin, Painter, Pos2, Rect, RichText, ScrollArea, Sense,
    Shape, Stroke, StrokeKind, TextStyle, Ui, UiBuilder, emath::easing::cubic_out, pos2, vec2,
};
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;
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
const ACCENT: Color32 = Color32::from_rgb(0x5f, 0xb8, 0x96); // "verified" green
const ON_ACCENT: Color32 = Color32::from_rgb(0x0d, 0x14, 0x11);
const COPIED: Color32 = Color32::from_rgb(0x5a, 0x5d, 0x63); // copied, not yet verified
const BAD: Color32 = Color32::from_rgb(0xd9, 0x7b, 0x6c);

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
    space: Option<(u64, u64)>, // drives: (free, total)
}

/// Explorer-like folder view. `cwd == None` is "This PC" (drive list).
struct Browser {
    cwd: Option<PathBuf>,
    items: Vec<Entry>,
    err: Option<String>,
    at: Instant,
    edit: Option<String>,
    focus: bool,
    dir: f32, // +1 went deeper, -1 went up: listing slides in from that side
    drives: Vec<Entry>,
    places: Vec<(&'static str, PathBuf)>,
    live: Arc<Mutex<(u64, Vec<Entry>)>>, // drive list from the poller, bumped on change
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
        // Poll drive letters so USB plug-in and BitLocker unlock show up without a restart.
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

/// Free/total of the volume that holds `s` (nearest existing ancestor).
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
    progress: Arc<Progress>,
    job: Option<(JoinHandle<io::Result<Report>>, Instant)>,
    phase_start: (Phase, Instant),
    result: Option<Result<Report, String>>,
    upd: Arc<Mutex<Upd>>,
    dspace: (String, Option<(u64, u64)>), // cached free space of the local target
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

    fn start(&mut self) {
        // a selected folder already covers everything under it
        let srcs: Vec<PathBuf> = self.sel.iter().filter(|e| !e.path.ancestors().skip(1).any(|a| has(&self.sel, a))).map(|e| e.path.clone()).collect();
        let target = match self.target() {
            Err(e) => return self.result = Some(Err(e)),
            Ok(t) => t,
        };
        self.result = None;
        self.progress = Arc::new(Progress::default());
        let (p, threads, verify) = (self.progress.clone(), self.threads, self.verify);
        let h = std::thread::spawn(move || copyindex::run(&srcs, &target, threads, verify, &p));
        self.job = Some((h, Instant::now()));
    }

    fn poll(&mut self) {
        if self.job.as_ref().is_some_and(|(h, _)| h.is_finished()) {
            let (h, _) = self.job.take().unwrap();
            self.result = Some(match h.join() {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(_) => Err("Internal thread error".into()),
            });
            self.dspace.0 = "\0".into(); // free space changed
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
            ui.label(RichText::new("indexed copy with BLAKE3 verification").color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("v{VERSION}")).monospace().color(MUTED));
                let u = self.upd.lock().unwrap().clone();
                match u {
                    Upd::New(v) => {
                        if ui.add(Button::new(RichText::new(format!("Update to v{v}")).color(ON_ACCENT)).fill(ACCENT)).clicked() {
                            install(self.upd.clone());
                        }
                    }
                    Upd::Busy(s) => {
                        ui.label(RichText::new(s).color(TEXT2));
                        ui.add(egui::Spinner::new().size(14.0).color(MUTED));
                    }
                    Upd::Current => {
                        if installed() && link(ui, "Repair install").clicked() {
                            install(self.upd.clone());
                        }
                        ui.label(RichText::new("Up to date").color(MUTED));
                    }
                    Upd::Err(e) => {
                        if link(ui, "Check for updates").on_hover_text(e).clicked() {
                            check_update(self.upd.clone());
                        }
                    }
                    Upd::Idle => {
                        if link(ui, "Check for updates").clicked() {
                            check_update(self.upd.clone());
                        }
                    }
                }
            });
        });
    }

    fn side(&mut self, ui: &mut Ui, running: bool) {
        let fade_p = ui.ctx().animate_bool_with_time_and_easing(id("fade_p"), running || matches!(self.result, Some(Ok(_))), 0.25, cubic_out);
        let fade_r = ui.ctx().animate_bool_with_time_and_easing(id("fade_r"), self.result.is_some(), 0.25, cubic_out);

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
                    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || x.hovered(), 0.12);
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
                            let tw = text(ui.painter(), pos2(r.right(), r.center().y), &format!("{} wolne z {}", human(free), human(total)), FontId::monospace(12.0), MUTED, r.width(), true);
                            usage(ui.painter(), Rect::from_min_max(pos2(r.left(), r.center().y - 2.0), pos2(r.right() - tw - 12.0, r.center().y + 2.0)), free, total);
                        }
                    }
                    Kind::Sftp | Kind::Ftp => remote_fields(ui, self),
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Parallel transfers").color(TEXT2));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(egui::DragValue::new(&mut self.threads).range(1..=32).speed(0.1));
                    });
                });
                toggle(ui, &mut self.verify, "Verify hashes after copying");
            });
        });

        ui.add_space(16.0);
        let n = self.sel.len();
        if running {
            if cta(ui, "Stop", FIELD, TEXT, true) {
                self.progress.cancel.store(true, Relaxed);
            }
        } else if cta(ui, &if n == 0 { "Select what to copy".into() } else { format!("Copy {n} {}", plural(n, "item", "items")) }, ACCENT, ON_ACCENT, n > 0) {
            self.start();
        }

        ui.add_space(16.0);
        if fade_p > 0.0 && (running || matches!(self.result, Some(Ok(_)))) {
            ui.scope(|ui| {
                ui.multiply_opacity(fade_p);
                ui.add_space((1.0 - fade_p) * 8.0);
                let seal = matches!(&self.result, Some(Ok(r)) if r.verified && r.ok());
                progress_card(ui, &self.progress, self.phase_start.1, running, self.verify, seal);
            });
            ui.add_space(12.0);
        }
        if let Some(r) = &self.result {
            ui.scope(|ui| {
                ui.multiply_opacity(fade_r);
                ui.add_space((1.0 - fade_r) * 8.0);
                match r {
                    Ok(r) => result_card(ui, r),
                    Err(e) => {
                        ui.label(RichText::new(e).color(BAD));
                    }
                }
            });
        }
    }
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
        let wide = ui.available_width() > 560.0; // narrow window: breadcrumb + "This PC" is enough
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
    let edit_hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || b.edit.is_some(), 0.12);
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
        // click on empty space: type a path, like Explorer
        b.edit = Some(b.cwd.as_ref().map_or(String::new(), |c| c.display().to_string()));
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
    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let a = ui.ctx().animate_bool_with_time(resp.id.with("a"), active, 0.16);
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
    let room = ui.available_width() > 360.0; // meta column only when the name still has space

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
                let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                let s = ui.ctx().animate_bool_with_time_and_easing(resp.id.with("s"), on, 0.16, cubic_out);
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
                    let tw = text(p, pos2(right, cy), &format!("{} wolne z {}", human(free), human(total)), FontId::monospace(12.0), MUTED, 220.0, true);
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
                // double click = two clicks (selection unchanged) + open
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


/// Single-line text, truncated with … to `max_w`. Returns drawn width.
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
    p.hline(r.x_range().shrink(3.0), r.bottom() - 1.0, Stroke::new(1.0, EDGE)); // keycap lip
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
    let h = ui.ctx().animate_bool_with_time(resp.id, enabled && resp.hovered(), 0.12);
    let d = ui.ctx().animate_bool_with_time(resp.id.with("d"), enabled && resp.is_pointer_button_down_on(), 0.06);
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
    let t = ui.ctx().animate_bool_with_time_and_easing(resp.id, *v, 0.16, cubic_out);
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

fn ledger(ui: &mut Ui, ph: Phase, frac: f32, seal: Option<f32>) {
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
            Phase::Index => FIELD.lerp_to_gamma(EDGE, (1.0 - (scan - c).abs() / 4.0).max(0.0)), // live scan while indexing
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
}

fn hline(ui: &mut Ui) {
    let r = ui.available_rect_before_wrap();
    ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, LINE));
    ui.add_space(1.0);
}

fn link(ui: &mut Ui, t: &str) -> egui::Response {
    ui.add(Button::new(RichText::new(t).color(TEXT2)).frame(false))
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(SURFACE).stroke(Stroke::new(1.0, LINE)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(20)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    });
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
    let x = ui.ctx().animate_value_with_time(id("seg"), idx, 0.18);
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

fn progress_card(ui: &mut Ui, p: &Progress, since: Instant, running: bool, verify: bool, seal: bool) {
    let ph = *p.phase.lock().unwrap();
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let steps: &[(Phase, &str)] = if verify { &[(Phase::Index, "Index"), (Phase::Copy, "Copy"), (Phase::Verify, "Verify")] } else { &[(Phase::Index, "Index"), (Phase::Copy, "Copy")] };
            for (i, &(step, name)) in steps.iter().enumerate() {
                let (done, cur) = ((ph as u8) > (step as u8), ph == step);
                if i > 0 {
                    let (r, _) = ui.allocate_exact_size(vec2(12.0, 10.0), Sense::hover());
                    ui.painter().line_segment([r.left_center(), r.right_center()], Stroke::new(1.5, if done || cur { ACCENT } else { LINE }));
                }
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                if cur && running {
                    let t = (ui.input(|i| i.time) % 1.4 / 1.4) as f32;
                    ui.painter().circle_stroke(r.center(), 4.0 + 6.0 * cubic_out(t), Stroke::new(1.5, ACCENT.gamma_multiply(1.0 - t)));
                }
                ui.painter().circle_filled(r.center(), 4.0, if done { ACCENT } else if cur { TEXT } else { LINE });
                ui.label(RichText::new(name).color(if cur { TEXT } else if done { TEXT2 } else { MUTED }));
            }
        });
        ui.add_space(16.0);

        let (b, t, f, ft) = (p.bytes.load(Relaxed), p.total.load(Relaxed), p.files.load(Relaxed), p.file_total.load(Relaxed));
        let frac = if ph == Phase::Done { 1.0 } else if t > 0 { b as f32 / t as f32 } else { 0.0 };
        let fs = ui.ctx().animate_value_with_time(id("frac"), frac, 0.3);
        ledger(ui, ph, fs.clamp(0.0, 1.0), (ph == Phase::Done && seal).then(|| since.elapsed().as_secs_f32()));
        ui.add_space(16.0);

        let secs = since.elapsed().as_secs_f64().max(0.001);
        let speed = b as f64 / secs;
        match ph {
            Phase::Index => {
                ui.label(RichText::new(group(f as u64)).monospace().size(28.0).color(TEXT));
                ui.label(RichText::new(format!("files found · {}", human(b))).monospace().color(TEXT2));
            }
            Phase::Copy | Phase::Verify | Phase::Done => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    ui.label(RichText::new(format!("{:.0}", fs * 100.0)).monospace().size(28.0).color(TEXT));
                    ui.label(RichText::new("%").monospace().size(16.0).color(MUTED));
                    if running {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let eta = if speed > 0.0 { (t.saturating_sub(b) as f64 / speed) as u64 } else { 0 };
                            ui.label(RichText::new(format!("{}/s · {}", human(speed as u64), dur(eta))).monospace().color(MUTED));
                        });
                    }
                });
                ui.label(RichText::new(format!("{} / {} files · {} / {}", group(f as u64), group(ft as u64), human(b), human(t))).monospace().color(TEXT2));
            }
            Phase::Idle => {}
        }
        if running {
            let cur = p.current.lock().unwrap().clone();
            ui.add(egui::Label::new(RichText::new(cur).color(MUTED).small()).truncate());
        }
    });
}

fn result_card(ui: &mut Ui, r: &Report) {
    card(ui, |ui| {
        let (head, col) = match (r.verified, r.ok()) {
            (true, true) => (format!("{} files, all hashes match", group(r.files as u64)), ACCENT),
            (false, true) => (format!("{} files copied, not verified", group(r.files as u64)), TEXT),
            (_, false) => (format!("{} problems in {} files", group(r.problems.len() as u64), group(r.files as u64)), BAD),
        };
        ui.horizontal(|ui| {
            if col == ACCENT {
                let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 10.0, ACCENT);
                tick(ui.painter(), r.center(), ON_ACCENT);
            }
            ui.add(egui::Label::new(RichText::new(head).family(semi()).size(15.0).color(if col == ACCENT { TEXT } else { col })).wrap());
        });
        ui.label(RichText::new(format!("{} in {} · {}/s average", human(r.bytes), dur(r.secs as u64), human((r.bytes as f64 / r.secs.max(0.001)) as u64))).monospace().color(MUTED));
        if !r.problems.is_empty() || !r.extra.is_empty() {
            ui.add_space(12.0);
            ScrollArea::vertical().id_salt("problems").max_height(160.0).show(ui, |ui| {
                for x in &r.problems {
                    ui.label(RichText::new(x).monospace().color(BAD).small());
                }
                for x in &r.extra {
                    ui.label(RichText::new(format!("extra in destination: {x}")).monospace().color(MUTED).small());
                }
            });
        }
    });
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

// Uses curl.exe (built into Windows 10+) and the /releases/latest redirect.

fn curl(args: &[&str]) -> Result<String, String> {
    let o = Command::new("curl.exe").args(args).creation_flags(0x0800_0000).output().map_err(|e| e.to_string())?; // CREATE_NO_WINDOW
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

/// Download the latest installer and run it silently (update or repair), then quit.
fn install(u: Arc<Mutex<Upd>>) {
    *u.lock().unwrap() = Upd::Busy("Downloading installer");
    std::thread::spawn(move || {
        let f = std::env::temp_dir().join("CopyIndex-setup.exe");
        let url = format!("https://github.com/{REPO}/releases/latest/download/CopyIndex-setup.exe");
        let r = curl(&["-sSLf", "-o", &f.to_string_lossy(), &url])
            .and_then(|_| Command::new(&f).args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]).spawn().map_err(|e| e.to_string()));
        match r {
            Ok(_) => std::process::exit(0), // installer replaces files and relaunches the app
            Err(e) => *u.lock().unwrap() = Upd::Err(e),
        }
    });
}

/// Installed via setup (uninstaller next to exe) rather than run portable.
fn installed() -> bool {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("unins000.exe").exists())).unwrap_or(false)
}

fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // reversed preference order: each hit goes to the front, so the last found wins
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
        s.animation_time = 0.12;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.extreme_bg_color = FIELD; // text edit background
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
            style(&cc.egui_ctx);
            let upd = Arc::new(Mutex::new(Upd::Idle));
            check_update(upd.clone());
            // paths passed on the command line (Explorer "Send to") start selected
            let sel: Vec<Entry> = std::env::args_os().skip(1).filter_map(|a| entry(std::path::absolute(a).ok()?)).collect();
            let mut br = Browser::new(cc.egui_ctx.clone());
            if let Some(e) = sel.first() {
                br.go(e.path.parent().map(Path::to_path_buf));
            }
            Ok(Box::new(App {
                br,
                sel,
                kind: Kind::Local,
                local: String::new(),
                host: String::new(),
                port: String::new(),
                user: String::new(),
                pass: String::new(),
                key: String::new(),
                rpath: String::new(),
                threads: 4,
                verify: true,
                progress: Arc::new(Progress::default()),
                job: None,
                phase_start: (Phase::Idle, Instant::now()),
                result: None,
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
