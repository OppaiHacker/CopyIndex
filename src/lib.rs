pub mod dest;
pub mod log;

use dest::{Dest, Target};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime};

pub type Hash = [u8; 32];
pub type Files = Arc<Vec<(String, u64)>>;
const BUF: usize = 1 << 20;

pub fn tune(threads: usize) -> (usize, usize) {
    let ram = total_ram().unwrap_or(4 << 30);
    let buf = match ram >> 30 {
        32.. => 8 << 20,
        16.. => 4 << 20,
        8.. => 2 << 20,
        _ => BUF,
    };
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let auto = cores.clamp(2, 8).min((ram / 64 / buf as u64).max(1) as usize);
    (if threads == 0 { auto } else { threads }, buf)
}

pub fn total_ram() -> Option<u64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            len: u32,
            load: u32,
            total_phys: u64,
            rest: [u64; 6],
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(m: *mut MemoryStatusEx) -> i32;
        }
        let mut m = MemoryStatusEx { len: size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, rest: [0; 6] };
        (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.total_phys)
    }
    #[cfg(not(windows))]
    {
        let s = fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = s.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kb * 1024)
    }
}

pub mod st {
    pub const WAITING: u8 = 0;
    pub const BUSY: u8 = 1;
    pub const COPIED: u8 = 2;
    pub const VERIFIED: u8 = 3;
    pub const FAILED: u8 = 4;
    pub const MISMATCH: u8 = 5;
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Phase {
    #[default]
    Idle,
    Index,
    Copy,
    Verify,
    Done,
}

#[derive(Default)]
pub struct Progress {
    pub phase: Mutex<Phase>,
    pub current: Mutex<String>,
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    pub files: AtomicUsize,
    pub file_total: AtomicUsize,
    pub cancel: AtomicBool,
    pub list: OnceLock<Files>,
    pub state: OnceLock<Vec<AtomicU8>>,
}

impl Progress {
    fn start(&self, ph: Phase) {
        *self.phase.lock().unwrap() = ph;
        self.bytes.store(0, Relaxed);
        self.files.store(0, Relaxed);
    }
    fn check(&self) -> io::Result<()> {
        if self.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        Ok(())
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    fn set(&self, i: usize, s: u8) {
        if let Some(v) = self.state.get() {
            v[i].store(s, Relaxed);
        }
    }
    fn get(&self, i: usize) -> u8 {
        self.state.get().map_or(st::WAITING, |v| v[i].load(Relaxed))
    }
    fn begin(&self, files: &Files, state: impl Iterator<Item = u8>) {
        self.list.set(files.clone()).ok();
        self.state.set(state.map(AtomicU8::new).collect()).ok();
    }
}

pub struct Problem {
    pub file: Option<usize>,
    pub stage: &'static str,
    pub path: String,
    pub err: String,
    pub detail: String,
}

impl Problem {
    fn new(file: Option<usize>, stage: &'static str, path: &str, err: impl Into<String>) -> Self {
        Problem { file, stage, path: path.to_string(), err: err.into(), detail: String::new() }
    }
    pub fn cause(&self) -> String {
        format!("{}: {}", self.stage, self.err)
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} {}: {}{}", self.stage, self.path, self.err, self.detail)
    }
}

#[derive(Default)]
pub struct Report {
    pub files: Files,
    pub hashes: Vec<Option<Hash>>,
    pub state: Vec<u8>,
    pub problems: Vec<Problem>,
    pub extra: Vec<String>,
    pub skipped: usize,
    pub verified: bool,
    pub cancelled: bool,
    pub denied: Vec<String>,
    pub secs: f64,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.problems.is_empty() && !self.cancelled && self.denied.is_empty()
    }
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.1).sum()
    }
    pub fn count(&self, s: u8) -> (usize, u64) {
        self.state.iter().zip(self.files.iter()).filter(|(x, _)| **x == s).fold((0, 0), |(n, b), (_, f)| (n + 1, b + f.1))
    }
    pub fn causes(&self) -> Vec<(String, Vec<usize>)> {
        let mut m: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, p) in self.problems.iter().enumerate() {
            m.entry(p.cause()).or_default().push(i);
        }
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
        v
    }
    pub fn verdict(&self) -> String {
        let n = self.files.len();
        if self.cancelled {
            "Cancelled".into()
        } else if !self.denied.is_empty() {
            let k = self.denied.len();
            format!("{k} {} need administrator rights, nothing was copied", if k == 1 { "path" } else { "paths" })
        } else if !self.ok() {
            format!("{} {} in {n} files", self.problems.len(), if self.problems.len() == 1 { "problem" } else { "problems" })
        } else if self.verified {
            format!("All {n} files copied and verified, hashes match")
        } else {
            format!("{n} files copied, not verified")
        }
    }
}

pub fn open_src(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).custom_flags(0x0200_0000).open(path)
    }
    #[cfg(not(windows))]
    File::open(path)
}

pub fn is_admin() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn IsUserAnAdmin() -> i32;
        }
        unsafe { IsUserAnAdmin() != 0 }
    }
    #[cfg(not(windows))]
    true
}

fn backup_privilege() {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[repr(C)]
        struct TokenPrivileges {
            count: u32,
            low: u32,
            high: i32,
            attrs: u32,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn CloseHandle(h: *mut c_void) -> i32;
        }
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn OpenProcessToken(p: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
            fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut u64) -> i32;
            fn AdjustTokenPrivileges(token: *mut c_void, disable_all: i32, new: *const TokenPrivileges, len: u32, prev: *mut c_void, ret: *mut u32) -> i32;
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), 0x28, &mut token) == 0 {
                return;
            }
            let name: Vec<u16> = "SeBackupPrivilege\0".encode_utf16().collect();
            let mut luid = 0u64;
            if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) != 0 {
                let tp = TokenPrivileges { count: 1, low: luid as u32, high: (luid >> 32) as i32, attrs: 2 };
                AdjustTokenPrivileges(token, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut());
            }
            CloseHandle(token);
        });
    }
}

fn unique(name: &str, taken: &[(String, String)], is_file: bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if is_file && i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !taken.iter().any(|t| &t.0 == c)).unwrap()
}

fn to_dest(rel: &str, real: &str, prefix: &str) -> String {
    match (real.is_empty(), rel.is_empty()) {
        (true, true) => prefix.into(),
        (true, false) => format!("{prefix}/{rel}"),
        _ => format!("{prefix}{}", &rel[real.len()..]),
    }
}

fn to_src(rel: &str, real: &str, prefix: &str) -> String {
    if prefix == real {
        return rel.into();
    }
    let rest = &rel[prefix.len()..];
    if real.is_empty() { rest.trim_start_matches('/').into() } else { format!("{real}{rest}") }
}

pub fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').filter(|c| !c.is_empty()).fold(root.to_path_buf(), |p, c| p.join(c))
}

pub struct Walk {
    pub denied: Vec<String>,
    pub dirs: Vec<String>,
    pub files: Vec<(String, u64)>,
    pub errs: Vec<(String, String)>,
}

pub fn walk(base: &Path, prefix: &str, p: Option<&Progress>) -> io::Result<Walk> {
    let mut w = Walk { denied: vec![], dirs: vec![], files: vec![], errs: vec![] };
    let probe = p.is_some() && !is_admin();
    let readable = |rel: &str| !probe || open_src(&join(base, rel)).err().is_none_or(|e| e.kind() != io::ErrorKind::PermissionDenied);
    let meta = fs::metadata(join(base, prefix))?;
    if meta.is_file() {
        match readable(prefix) {
            true => w.files.push((prefix.to_string(), meta.len())),
            false => w.denied.push(prefix.to_string()),
        }
        return Ok(w);
    }
    if !prefix.is_empty() {
        w.dirs.push(prefix.to_string());
    }
    let mut stack = vec![prefix.to_string()];
    while let Some(rel) = stack.pop() {
        if let Some(p) = p {
            p.check()?;
        }
        let rd = match fs::read_dir(join(base, &rel)) {
            Ok(rd) => rd,
            Err(e) => {
                match e.kind() {
                    io::ErrorKind::PermissionDenied => w.denied.push(rel),
                    _ => w.errs.push((rel, e.to_string())),
                }
                continue;
            }
        };
        for e in rd {
            let entry = e.and_then(|e| {
                let ft = e.file_type()?;
                let len = if ft.is_file() { e.metadata()?.len() } else { 0 };
                Ok((e.file_name().to_string_lossy().into_owned(), ft, len))
            });
            let (name, ft, len) = match entry {
                Ok(x) => x,
                Err(e) => {
                    w.errs.push((rel.clone(), e.to_string()));
                    continue;
                }
            };
            let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if ft.is_dir() {
                w.dirs.push(r.clone());
                stack.push(r);
            } else if ft.is_file() {
                if !readable(&r) {
                    w.denied.push(r);
                    continue;
                }
                if let Some(p) = p {
                    p.files.fetch_add(1, Relaxed);
                    p.bytes.fetch_add(len, Relaxed);
                }
                w.files.push((r, len));
            }
        }
    }
    Ok(w)
}

fn pump(r: &mut dyn Read, buf: &mut [u8], p: &Progress, mut sink: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<(Hash, u64)> {
    let mut h = blake3::Hasher::new();
    let mut len = 0;
    loop {
        p.check()?;
        let n = match r.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        h.update(&buf[..n]);
        sink(&buf[..n])?;
        len += n as u64;
        p.bytes.fetch_add(n as u64, Relaxed);
    }
    Ok((*h.finalize().as_bytes(), len))
}

fn parallel(
    target: &Target,
    threads: usize,
    items: &[usize],
    p: &Progress,
    (from, ok, fail): (u8, u8, u8),
    job: impl Fn(&mut dyn Dest, &mut [u8], usize) -> io::Result<()> + Sync,
) -> (Vec<(usize, String)>, Option<String>) {
    let next = AtomicUsize::new(0);
    let errs = Mutex::new(vec![]);
    let conn = Mutex::new(None);
    let (threads, size) = tune(threads);
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, items.len().max(1)) {
            s.spawn(|| {
                let mut d = match target.connect() {
                    Ok(d) => d,
                    Err(e) => return *conn.lock().unwrap() = Some(format!("cannot connect: {e}")),
                };
                let mut raw = vec![0u8; size + 4096];
                let off = raw.as_ptr().align_offset(4096);
                let buf = &mut raw[off..off + size];
                loop {
                    let j = next.fetch_add(1, Relaxed);
                    if j >= items.len() || p.cancelled() {
                        break;
                    }
                    let i = items[j];
                    p.set(i, st::BUSY);
                    match job(&mut *d, buf, i) {
                        Ok(()) => p.set(i, ok),
                        Err(_) if p.cancelled() => p.set(i, from),
                        Err(e) => {
                            p.set(i, fail);
                            errs.lock().unwrap().push((i, e.to_string()));
                        }
                    }
                    p.files.fetch_add(1, Relaxed);
                }
            });
        }
    });
    (errs.into_inner().unwrap(), conn.into_inner().unwrap())
}

pub fn run(srcs: &[PathBuf], target: &Target, threads: usize, verify: bool, resume: bool, skip_denied: bool, p: &Progress) -> io::Result<Report> {
    let t0 = Instant::now();
    if is_admin() {
        backup_privilege();
    }
    let mut denied = vec![];
    let verify = verify || resume;

    p.start(Phase::Index);
    let (mut files, mut dirs, mut owner, mut problems) = (vec![], vec![], vec![], vec![]);
    let (mut bases, mut names): (Vec<PathBuf>, Vec<(String, String)>) = (vec![], vec![]);
    for (k, src) in srcs.iter().enumerate() {
        let src = std::path::absolute(src)?;
        let (base, real) = match (src.parent(), src.file_name()) {
            (Some(par), Some(name)) => (par.to_path_buf(), name.to_string_lossy().into_owned()),
            _ => (src.clone(), String::new()),
        };
        let mut w = match walk(&base, &real, Some(p)) {
            Err(_) if p.cancelled() => return Ok(Report { cancelled: true, secs: t0.elapsed().as_secs_f64(), ..Default::default() }),
            r => r?,
        };
        let prefix = if names.iter().any(|n| n.0 == real) {
            let label = if real.is_empty() { src.to_string_lossy().chars().filter(|c| c.is_alphanumeric()).collect() } else { real.clone() };
            unique(&label, &names, w.files.len() == 1 && w.dirs.is_empty() && !real.is_empty())
        } else {
            real.clone()
        };
        if prefix != real {
            let re = |rel: &mut String| *rel = to_dest(rel, &real, &prefix);
            w.files.iter_mut().for_each(|f| re(&mut f.0));
            w.errs.iter_mut().for_each(|e| re(&mut e.0));
            w.denied.iter_mut().for_each(re);
            w.dirs.iter_mut().for_each(re);
            if real.is_empty() {
                w.dirs.insert(0, prefix.clone());
            }
        }
        w.files.sort_unstable();
        denied.append(&mut w.denied);
        problems.extend(w.errs.iter().map(|(rel, e)| Problem::new(None, "index", rel, e.as_str())));
        owner.extend(std::iter::repeat_n(k, w.files.len()));
        dirs.extend(w.dirs);
        files.extend(w.files);
        bases.push(base);
        names.push((prefix, real));
    }
    if !denied.is_empty() && !skip_denied {
        return Ok(Report { denied, secs: t0.elapsed().as_secs_f64(), ..Default::default() });
    }
    problems.extend(denied.iter().map(|d| Problem::new(None, "index", d, "access denied, skipped")));
    let files: Files = Arc::new(files);
    let total: u64 = files.iter().map(|f| f.1).sum();
    p.total.store(total, Relaxed);
    p.file_total.store(files.len(), Relaxed);
    p.begin(&files, files.iter().map(|_| st::WAITING));

    let mut d0 = target.connect()?;
    let have: Vec<bool> = match resume {
        true => {
            let listed = list_dest(&mut *d0, &files, p);
            files.iter().map(|(rel, size)| listed.get(rel) == Some(size)).collect()
        }
        false => vec![false; files.len()],
    };
    let need: u64 = files.iter().zip(&have).filter(|(_, h)| !**h).map(|(f, _)| f.1).sum();
    if let Some(free) = d0.free_space() {
        if free < need {
            return Err(io::Error::other(format!("not enough space: need {}, free {}", human(need), human(free))));
        }
    }
    d0.mkdir("")?;
    for dir in &dirs {
        if p.cancelled() {
            break;
        }
        if let Err(e) = d0.mkdir(dir) {
            problems.push(Problem::new(None, "copy", dir, e.to_string()));
        }
    }

    p.start(Phase::Copy);
    let copied: Vec<OnceLock<(Hash, u64)>> = files.iter().map(|_| OnceLock::new()).collect();
    let all: Vec<usize> = (0..files.len()).collect();
    let (errs, conn) = parallel(target, threads, &all, p, (st::WAITING, st::COPIED, st::FAILED), |d, buf, i| {
        let rel = &files[i].0;
        *p.current.lock().unwrap() = rel.clone();
        let (prefix, real) = &names[owner[i]];
        let mut f = open_src(&join(&bases[owner[i]], &to_src(rel, real, prefix)))?;
        if have[i] {
            copied[i].set(pump(&mut f, buf, p, |_| Ok(()))?).ok();
            return Ok(());
        }
        let meta = f.metadata()?;
        let mtime = meta.modified().unwrap_or(SystemTime::now());
        let mut got = None;
        d.put(rel, meta.len(), mtime, &mut |w| {
            got = Some(pump(&mut f, buf, p, |c| w.write_all(c))?);
            Ok(())
        })?;
        copied[i].set(got.unwrap()).ok();
        Ok(())
    });
    problems.extend(errs.into_iter().map(|(i, e)| Problem::new(Some(i), "copy", &files[i].0, e)));
    if !p.cancelled() {
        for i in (0..files.len()).filter(|&i| p.get(i) == st::WAITING) {
            p.set(i, st::FAILED);
            problems.push(Problem::new(Some(i), "copy", &files[i].0, conn.clone().unwrap_or_else(|| "not copied".into())));
        }
    }
    let copied: Vec<Option<(Hash, u64)>> = copied.into_iter().map(OnceLock::into_inner).collect();
    let hashes: Vec<Option<Hash>> = copied.iter().map(|c| c.map(|c| c.0)).collect();
    let files: Files = Arc::new(files.iter().zip(&copied).map(|((rel, size), c)| (rel.clone(), c.map_or(*size, |c| c.1))).collect());

    let mut extra = vec![];
    if verify && !p.cancelled() {
        extra = verify_stage(target, &mut *d0, &files, &hashes, threads, p, &mut problems);
    }
    let mut r = finish(files, hashes, problems, extra, verify, p, t0);
    r.skipped = have.iter().filter(|h| **h).count();
    Ok(r)
}

pub fn reverify(files: Files, hashes: Vec<Option<Hash>>, target: &Target, threads: usize, p: &Progress) -> io::Result<Report> {
    let t0 = Instant::now();
    p.start(Phase::Index);
    p.begin(&files, hashes.iter().map(|h| if h.is_some() { st::COPIED } else { st::FAILED }));
    let mut d0 = target.connect()?;
    let mut problems: Vec<Problem> = (0..files.len())
        .filter(|&i| hashes[i].is_none())
        .map(|i| Problem::new(Some(i), "copy", &files[i].0, "was not copied in the original run"))
        .collect();
    let extra = verify_stage(target, &mut *d0, &files, &hashes, threads, p, &mut problems);
    Ok(finish(files, hashes, problems, extra, true, p, t0))
}

fn verify_stage(target: &Target, d0: &mut dyn Dest, files: &[(String, u64)], hashes: &[Option<Hash>], threads: usize, p: &Progress, problems: &mut Vec<Problem>) -> Vec<String> {
    p.start(Phase::Verify);
    let listed = list_dest(d0, files, p);
    if p.cancelled() {
        return vec![];
    }
    let mut todo = vec![];
    for (i, (rel, size)) in files.iter().enumerate() {
        if hashes[i].is_none() {
            continue;
        }
        match listed.get(rel) {
            None => {
                p.set(i, st::MISMATCH);
                problems.push(Problem::new(Some(i), "verify", rel, "missing in destination"));
            }
            Some(s) if s != size => {
                p.set(i, st::MISMATCH);
                let mut pr = Problem::new(Some(i), "verify", rel, "size differs");
                pr.detail = format!(" (source {size} B, destination {s} B)");
                problems.push(pr);
            }
            Some(_) => todo.push(i),
        }
    }
    let src: HashSet<&str> = files.iter().map(|f| f.0.as_str()).collect();
    let mut extra: Vec<String> = listed.into_keys().filter(|k| !src.contains(k.as_str())).collect();
    extra.sort();

    p.total.store(todo.iter().map(|&i| files[i].1).sum(), Relaxed);
    p.file_total.store(todo.len(), Relaxed);
    let (errs, conn) = parallel(target, threads, &todo, p, (st::COPIED, st::VERIFIED, st::MISMATCH), |d, buf, i| {
        let rel = &files[i].0;
        *p.current.lock().unwrap() = rel.clone();
        let mut got = None;
        d.get(rel, &mut |r| {
            got = Some(pump(r, buf, p, |_| Ok(()))?.0);
            Ok(())
        })?;
        if got != hashes[i] {
            return Err(io::Error::other("content differs (hash mismatch)"));
        }
        Ok(())
    });
    problems.extend(errs.into_iter().map(|(i, e)| Problem::new(Some(i), "verify", &files[i].0, e)));
    if !p.cancelled() {
        for &i in todo.iter().filter(|&&i| p.get(i) == st::COPIED) {
            problems.push(Problem::new(Some(i), "verify", &files[i].0, conn.clone().unwrap_or_else(|| "not verified".into())));
        }
    }
    extra
}

fn list_dest(d0: &mut dyn Dest, files: &[(String, u64)], p: &Progress) -> HashMap<String, u64> {
    let mut tops: Vec<&str> = files.iter().map(|f| f.0.split('/').next().unwrap_or_default()).collect();
    tops.sort_unstable();
    tops.dedup();
    let mut listed = HashMap::new();
    for t in tops {
        if p.cancelled() {
            break;
        }
        *p.current.lock().unwrap() = format!("listing destination: {t}");
        listed.extend(d0.list(t).unwrap_or_default());
    }
    listed
}

fn finish(files: Files, hashes: Vec<Option<Hash>>, mut problems: Vec<Problem>, extra: Vec<String>, verify: bool, p: &Progress, t0: Instant) -> Report {
    problems.sort_by(|a, b| a.path.cmp(&b.path));
    let state = p.state.get().map_or(vec![], |v| v.iter().map(|s| s.load(Relaxed)).collect());
    let cancelled = p.cancelled();
    *p.phase.lock().unwrap() = Phase::Done;
    Report { files, hashes, state, problems, extra, skipped: 0, verified: verify && !cancelled, cancelled, denied: vec![], secs: t0.elapsed().as_secs_f64() }
}

pub fn human(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{b} B") } else { format!("{v:.2} {}", units[u]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let t = std::env::temp_dir().join(format!("copyindex-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        t
    }

    #[test]
    fn tune_follows_ram() {
        assert!(total_ram().unwrap() > 1 << 28);
        let (n, buf) = tune(0);
        assert!((1..=8).contains(&n) && buf >= BUF && buf % 4096 == 0);
        assert_eq!(tune(3).0, 3);
    }

    #[test]
    fn copy_and_verify_local() {
        let tmp = tmp("ok");
        let src = tmp.join("src");
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("x.txt"), b"hello").unwrap();
        fs::write(src.join("a/b/big.bin"), vec![7u8; 3 * BUF + 123]).unwrap();
        let dst = tmp.join("dst");
        let t = Target::Local(dst.clone());
        let r = run(&[src.clone()], &t, 4, true, false, false, &Progress::default()).unwrap();
        assert!(r.ok(), "{:?}", r.problems.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert_eq!(r.files.len(), 2);
        assert_eq!(r.count(st::VERIFIED), (2, 3 * BUF as u64 + 128));
        assert!(dst.join("src/empty").is_dir());
        assert_eq!(fs::read(dst.join("src/x.txt")).unwrap(), b"hello");
        assert_eq!(fs::metadata(dst.join("src/a/b/big.bin")).unwrap().len(), 3 * BUF as u64 + 123);

        let dir = log::save(&tmp.join("logs"), "copy", &[src.display().to_string()], &t.label(), &Ok(r)).unwrap();
        let (files, hashes, dest) = log::load(&dir).unwrap();
        assert_eq!(dest, t.label());
        fs::write(dst.join("src/x.txt"), b"hellO").unwrap();
        fs::write(dst.join("src/a/b/big.bin"), b"short").unwrap();
        let r = reverify(files, hashes, &t, 2, &Progress::default()).unwrap();
        assert_eq!(r.count(st::MISMATCH).0, 2);
        let causes: Vec<String> = r.causes().into_iter().map(|c| c.0).collect();
        assert!(causes.contains(&"verify: content differs (hash mismatch)".to_string()), "{causes:?}");
        assert!(causes.contains(&"verify: size differs".to_string()), "{causes:?}");
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn same_name_sources_get_unique_names() {
        let tmp = tmp("dupe");
        for (dir, body) in [("one", "first"), ("two", "second"), ("three", "third")] {
            fs::create_dir_all(tmp.join(dir).join("XXX/sub")).unwrap();
            fs::write(tmp.join(dir).join("XXX/sub/f.txt"), body).unwrap();
            fs::write(tmp.join(dir).join("a.txt"), body).unwrap();
        }
        let srcs: Vec<PathBuf> = ["one", "two", "three"].iter().flat_map(|d| [tmp.join(d).join("XXX"), tmp.join(d).join("a.txt")]).collect();
        let dst = tmp.join("dst");
        let r = run(&srcs, &Target::Local(dst.clone()), 2, true, false, false, &Progress::default()).unwrap();
        assert!(r.ok(), "{:?}", r.problems.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        for (name, file, body) in [("XXX", "a.txt", "first"), ("XXX (2)", "a (2).txt", "second"), ("XXX (3)", "a (3).txt", "third")] {
            assert_eq!(fs::read_to_string(dst.join(name).join("sub/f.txt")).unwrap(), body);
            assert_eq!(fs::read_to_string(dst.join(file)).unwrap(), body);
        }
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn dest_names_map_back_to_sources() {
        let taken = vec![("XXX".to_string(), String::new()), ("a.txt".into(), String::new()), (".env".into(), String::new()), ("E".into(), String::new())];
        assert_eq!(unique("XXX", &taken, false), "XXX (2)");
        assert_eq!(unique("a.txt", &taken, true), "a (2).txt");
        assert_eq!(unique(".env", &taken, true), ".env (2)");
        assert_eq!(unique("archive.tar.gz", &taken, false), "archive.tar.gz (2)");
        let more = [taken.clone(), vec![("XXX (2)".into(), String::new())]].concat();
        assert_eq!(unique("XXX", &more, false), "XXX (3)");
        for (real, prefix, rels) in [
            ("XXX", "XXX (2)", vec!["XXX", "XXX/a", "XXX/sub/b.txt"]),
            ("a.txt", "a (2).txt", vec!["a.txt"]),
            ("", "E", vec!["", "a", "dir/b.txt"]),
        ] {
            for rel in rels {
                let d = to_dest(rel, real, prefix);
                assert!(d == prefix || d.starts_with(&format!("{prefix}/")), "{rel} -> {d}");
                assert_eq!(to_src(&d, real, prefix), rel);
            }
        }
        assert_eq!(to_src("XXX/a", "XXX", "XXX"), "XXX/a");
    }

    #[test]
    fn stop_while_indexing_is_cancel_not_error() {
        let tmp = tmp("stop-index");
        let src = tmp.join("src");
        fs::create_dir_all(src.join("d")).unwrap();
        fs::write(src.join("d/f.txt"), "x").unwrap();
        let dst = tmp.join("dst");
        let p = Progress::default();
        p.cancel.store(true, Relaxed);
        let r = run(&[src], &Target::Local(dst.clone()), 2, true, false, false, &p).expect("cancel must not be an error");
        assert!(r.cancelled && !r.ok() && r.problems.is_empty());
        assert_eq!(r.verdict(), "Cancelled");
        assert!(!dst.exists(), "nothing may be written after a stop");
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn stop_while_copying_leaves_rest_untouched() {
        let tmp = tmp("stop-copy");
        let src = tmp.join("src");
        fs::create_dir_all(&src).unwrap();
        let n = 300;
        for i in 0..n {
            fs::write(src.join(format!("{i:03}.bin")), vec![i as u8; 256 * 1024]).unwrap();
        }
        let dst = tmp.join("dst");
        let p = Arc::new(Progress::default());
        let w = p.clone();
        let watcher = std::thread::spawn(move || {
            while w.state.get().is_none_or(|v| v.iter().filter(|s| s.load(Relaxed) == st::COPIED).count() < 3) {
                std::thread::yield_now();
            }
            w.cancel.store(true, Relaxed);
        });
        let r = run(&[src], &Target::Local(dst.clone()), 1, true, false, false, &p).unwrap();
        watcher.join().unwrap();
        assert!(r.cancelled, "copy finished before the stop landed, test proved nothing");
        assert!(!r.verified);
        let done = r.count(st::COPIED).0;
        assert!(done >= 3 && done < n, "copied {done} of {n}");
        assert_eq!(r.count(st::FAILED).0, 0, "a stop must not mark files as failed");
        assert!(r.problems.is_empty(), "{:?}", r.problems.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        for (i, (rel, size)) in r.files.iter().enumerate() {
            let f = dst.join(rel);
            match r.state[i] {
                st::COPIED => assert_eq!(fs::metadata(&f).unwrap().len(), *size, "{rel}"),
                _ => assert!(!f.exists(), "half-written {rel} left behind"),
            }
        }
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn access_denied_is_found_before_copying() {
        struct Unlock(PathBuf);
        impl Drop for Unlock {
            fn drop(&mut self) {
                let _ = std::process::Command::new("icacls").arg(&self.0).args(["/reset", "/T", "/C", "/Q"]).output();
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let tmp = tmp("denied");
        let src = tmp.join("src");
        fs::create_dir_all(src.join("sealed")).unwrap();
        fs::write(src.join("ok.txt"), "fine").unwrap();
        fs::write(src.join("locked.txt"), "secret").unwrap();
        fs::write(src.join("sealed/inner.txt"), "hidden").unwrap();
        let _guard = Unlock(tmp.clone());
        for p in [src.join("locked.txt"), src.join("sealed")] {
            let o = std::process::Command::new("icacls").arg(&p).args(["/deny", "*S-1-1-0:(R)"]).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
        }
        let dst = tmp.join("dst");
        let t = Target::Local(dst.clone());
        if is_admin() {
            let r = run(std::slice::from_ref(&src), &t, 2, true, false, false, &Progress::default()).unwrap();
            assert!(r.ok() && r.denied.is_empty(), "backup privilege must read denied files: {:?}", r.problems.iter().map(|p| p.to_string()).collect::<Vec<_>>());
            assert_eq!(fs::read_to_string(dst.join("src/locked.txt")).unwrap(), "secret");
            return;
        }
        assert_eq!(File::open(src.join("locked.txt")).unwrap_err().kind(), io::ErrorKind::PermissionDenied);

        let r = run(std::slice::from_ref(&src), &t, 2, true, false, false, &Progress::default()).unwrap();
        let mut denied = r.denied.clone();
        denied.sort();
        assert_eq!(denied, ["src/locked.txt", "src/sealed"]);
        assert!(!r.ok() && !r.cancelled && r.files.is_empty());
        assert!(r.verdict().contains("administrator"), "{}", r.verdict());
        assert!(!dst.exists(), "nothing may be copied before the user decides");

        let r = run(std::slice::from_ref(&src), &t, 2, true, false, true, &Progress::default()).unwrap();
        assert!(r.denied.is_empty());
        assert_eq!(r.count(st::VERIFIED).0, 1);
        assert_eq!(fs::read_to_string(dst.join("src/ok.txt")).unwrap(), "fine");
        assert!(!dst.join("src/locked.txt").exists());
        let mut paths: Vec<&str> = r.problems.iter().map(|p| p.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, ["src/locked.txt", "src/sealed"], "each denied path listed once");
        assert!(r.problems.iter().all(|p| p.stage == "index" && p.err == "access denied, skipped"));
    }

    #[test]
    fn resume_copies_only_missing() {
        let tmp = tmp("resume");
        let src = tmp.join("src");
        fs::create_dir_all(&src).unwrap();
        for (n, c) in [("same.txt", "aaaa"), ("missing.txt", "bbbb"), ("short.txt", "cccc"), ("bad.txt", "dddd")] {
            fs::write(src.join(n), c).unwrap();
        }
        let dst = tmp.join("dst");
        fs::create_dir_all(dst.join("src")).unwrap();
        fs::write(dst.join("src/same.txt"), "aaaa").unwrap();
        fs::write(dst.join("src/short.txt"), "cc").unwrap();
        fs::write(dst.join("src/bad.txt"), "dddX").unwrap();
        let r = run(&[src.clone()], &Target::Local(dst.clone()), 2, false, true, false, &Progress::default()).unwrap();
        assert_eq!(r.skipped, 2);
        assert_eq!(fs::read(dst.join("src/missing.txt")).unwrap(), b"bbbb");
        assert_eq!(fs::read(dst.join("src/short.txt")).unwrap(), b"cccc");
        assert_eq!(r.count(st::VERIFIED).0, 3);
        assert_eq!(r.count(st::MISMATCH).0, 1);
        assert!(r.problems.iter().any(|p| p.path == "src/bad.txt" && p.err.contains("hash mismatch")));
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_is_reported_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tmp("bad");
        let src = tmp.join("src");
        fs::create_dir_all(src.join("locked")).unwrap();
        fs::write(src.join("ok.txt"), b"fine").unwrap();
        fs::write(src.join("secret.txt"), b"no").unwrap();
        fs::set_permissions(src.join("secret.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(src.join("secret.txt")).is_ok() {
            return;
        }
        let dst = tmp.join("dst");
        let r = run(&[src.clone()], &Target::Local(dst.clone()), 2, true, false, false, &Progress::default()).unwrap();
        fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(r.count(st::VERIFIED).0, 1);
        assert_eq!(r.count(st::FAILED).0, 1);
        assert!(r.problems.iter().any(|p| p.stage == "index" && p.path == "src/locked"));
        assert!(!dst.join("src/secret.txt").exists());
        assert_eq!(fs::read_dir(dst.join("src")).unwrap().count(), 2);
        fs::remove_dir_all(&tmp).unwrap();
    }
}
