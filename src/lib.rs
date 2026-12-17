//! CopyIndex core: index -> space check -> copy (hash on the fly) -> re-index + hash dest -> compare.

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
/// Indexed files: (path relative to the destination root, '/'-separated; size).
pub type Files = Arc<Vec<(String, u64)>>;
/// Smallest read/write buffer; `tune` picks a bigger one on machines with more RAM.
const BUF: usize = 1 << 20;

/// Workers and buffer size for this machine. `threads` 0 = automatic.
/// Buffer grows with RAM (1 MiB at < 8 GB up to 8 MiB at 32 GB+), workers follow CPU cores (2..8,
/// more mostly adds seeking on hard disks), and all buffers together stay under 1/64 of RAM.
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

/// Installed RAM in bytes.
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

/// Per-file state, kept live in `Progress::state` so a UI can draw every file.
pub mod st {
    pub const WAITING: u8 = 0;
    pub const BUSY: u8 = 1;
    pub const COPIED: u8 = 2;
    pub const VERIFIED: u8 = 3;
    /// Could not be copied: source unreadable or destination write failed.
    pub const FAILED: u8 = 4;
    /// Copied, but the destination file is missing or differs from the source.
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

/// Shared state polled by GUI/CLI while `run` works in another thread.
#[derive(Default)]
pub struct Progress {
    pub phase: Mutex<Phase>,
    pub current: Mutex<String>,
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    pub files: AtomicUsize,
    pub file_total: AtomicUsize,
    pub cancel: AtomicBool,
    /// Files of this job, set once indexing is done.
    pub list: OnceLock<Files>,
    /// One `st::*` per file of `list`.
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
    /// Index into `Report::files`; None for folders.
    pub file: Option<usize>,
    pub stage: &'static str,
    pub path: String,
    pub err: String,
    /// Per-file detail kept out of `err`, so problems with the same cause group together.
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

pub struct Report {
    pub files: Files,
    /// Source hash per file; None = not copied.
    pub hashes: Vec<Option<Hash>>,
    /// Final `st::*` per file.
    pub state: Vec<u8>,
    pub problems: Vec<Problem>,
    /// Files present in destination but not in source (not an error).
    pub extra: Vec<String>,
    /// The verification pass ran to the end.
    pub verified: bool,
    pub cancelled: bool,
    pub secs: f64,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.problems.is_empty() && !self.cancelled
    }
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.1).sum()
    }
    /// Files in state `s` and their total size.
    pub fn count(&self, s: u8) -> (usize, u64) {
        self.state.iter().zip(self.files.iter()).filter(|(x, _)| **x == s).fold((0, 0), |(n, b), (_, f)| (n + 1, b + f.1))
    }
    /// Problems grouped by cause, biggest group first: (cause, indexes into `problems`).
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
        } else if !self.ok() {
            format!("{} {} in {n} files", self.problems.len(), if self.problems.len() == 1 { "problem" } else { "problems" })
        } else if self.verified {
            format!("All {n} files copied and verified, hashes match")
        } else {
            format!("{n} files copied, not verified")
        }
    }
}

/// Relative paths always use '/', joined component-wise so long (\\?\) paths keep working.
pub fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').filter(|c| !c.is_empty()).fold(root.to_path_buf(), |p, c| p.join(c))
}

pub struct Walk {
    pub dirs: Vec<String>,
    pub files: Vec<(String, u64)>,
    /// Folders or entries that could not be read: (rel, error). The walk goes on without them.
    pub errs: Vec<(String, String)>,
}

/// Recursive listing of `base/prefix`. Dirs come parent-first. Symlinks/junctions skipped.
/// Only a missing `prefix` is an error; unreadable subfolders land in `errs`.
pub fn walk(base: &Path, prefix: &str, p: Option<&Progress>) -> io::Result<Walk> {
    let mut w = Walk { dirs: vec![], files: vec![], errs: vec![] };
    let meta = fs::metadata(join(base, prefix))?;
    if meta.is_file() {
        w.files.push((prefix.to_string(), meta.len()));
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
                w.errs.push((rel, e.to_string()));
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

/// Read everything from `r` in big chunks, hashing; `sink` gets each chunk (copy) or nothing (verify).
/// Returns the hash and the number of bytes read.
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

/// Run `job(dest, buf, file)` for every file in `items` on workers (`tune(threads)`), each with its own connection.
/// File state goes BUSY, then `ok` or `fail`; back to `from` when cancelled mid-file.
/// Returns per-file errors and, if a worker could not connect, that error.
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
                // unbuffered reads (local verify) need a sector-aligned buffer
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

/// Copy each source (file or folder) into `target`. Folder `C:\a\data` lands as `<target>/data`. `threads` 0 = automatic.
pub fn run(srcs: &[PathBuf], target: &Target, threads: usize, verify: bool, p: &Progress) -> io::Result<Report> {
    let t0 = Instant::now();

    // 1. index sources + count
    p.start(Phase::Index);
    let (mut files, mut dirs, mut owner, mut problems) = (vec![], vec![], vec![], vec![]);
    let (mut bases, mut prefixes) = (vec![], vec![]);
    for (k, src) in srcs.iter().enumerate() {
        let src = std::path::absolute(src)?;
        let (base, prefix) = match (src.parent(), src.file_name()) {
            (Some(par), Some(name)) => (par.to_path_buf(), name.to_string_lossy().into_owned()),
            _ => (src.clone(), String::new()), // drive root: copy its contents
        };
        if prefixes.contains(&prefix) {
            return Err(io::Error::other(format!("two sources with the same name: {prefix}")));
        }
        let mut w = walk(&base, &prefix, Some(p))?;
        w.files.sort_unstable(); // folder by folder, so the file map groups related files
        problems.extend(w.errs.iter().map(|(rel, e)| Problem::new(None, "index", rel, e.as_str())));
        owner.extend(std::iter::repeat_n(k, w.files.len()));
        dirs.extend(w.dirs);
        files.extend(w.files);
        bases.push(base);
        prefixes.push(prefix);
    }
    let files: Files = Arc::new(files);
    let total: u64 = files.iter().map(|f| f.1).sum();
    p.total.store(total, Relaxed);
    p.file_total.store(files.len(), Relaxed);
    p.begin(&files, files.iter().map(|_| st::WAITING));

    // 2. does it fit?
    let mut d0 = target.connect()?;
    if let Some(free) = d0.free_space() {
        if free < total {
            return Err(io::Error::other(format!("not enough space: need {}, free {}", human(total), human(free))));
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

    // 3. copy, hashing source on the same read (one pass over source)
    p.start(Phase::Copy);
    // (hash, bytes) of what was actually read: a file in use can change size between index and copy
    let copied: Vec<OnceLock<(Hash, u64)>> = files.iter().map(|_| OnceLock::new()).collect();
    let all: Vec<usize> = (0..files.len()).collect();
    let (errs, conn) = parallel(target, threads, &all, p, (st::WAITING, st::COPIED, st::FAILED), |d, buf, i| {
        let rel = &files[i].0;
        *p.current.lock().unwrap() = rel.clone();
        let mut f = File::open(join(&bases[owner[i]], rel))?;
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
        // never attempted: every worker failed to connect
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
    Ok(finish(files, hashes, problems, extra, verify, p, t0))
}

/// Check an earlier copy again: read every file back from `target` and compare with the hashes from that run.
/// Files that were not copied then are reported, so a clean result means the whole source is there.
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

/// List the destination, compare sizes, then read back and hash every copied file. Returns extra files.
fn verify_stage(target: &Target, d0: &mut dyn Dest, files: &[(String, u64)], hashes: &[Option<Hash>], threads: usize, p: &Progress, problems: &mut Vec<Problem>) -> Vec<String> {
    p.start(Phase::Verify);
    // list only what this job wrote: the top-level entries of the copied paths
    let mut tops: Vec<&str> = files.iter().map(|f| f.0.split('/').next().unwrap_or_default()).collect();
    tops.sort_unstable();
    tops.dedup();
    let mut listed: HashMap<String, u64> = HashMap::new();
    for t in tops {
        if p.cancelled() {
            return vec![];
        }
        *p.current.lock().unwrap() = format!("listing destination: {t}");
        listed.extend(d0.list(t).unwrap_or_default()); // missing -> every file in it is reported below
    }
    let mut todo = vec![];
    for (i, (rel, size)) in files.iter().enumerate() {
        if hashes[i].is_none() {
            continue; // not copied: already reported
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

fn finish(files: Files, hashes: Vec<Option<Hash>>, mut problems: Vec<Problem>, extra: Vec<String>, verify: bool, p: &Progress, t0: Instant) -> Report {
    problems.sort_by(|a, b| a.path.cmp(&b.path));
    let state = p.state.get().map_or(vec![], |v| v.iter().map(|s| s.load(Relaxed)).collect());
    let cancelled = p.cancelled();
    *p.phase.lock().unwrap() = Phase::Done;
    Report { files, hashes, state, problems, extra, verified: verify && !cancelled, cancelled, secs: t0.elapsed().as_secs_f64() }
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
        let r = run(&[src.clone()], &t, 4, true, &Progress::default()).unwrap();
        assert!(r.ok(), "{:?}", r.problems.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert_eq!(r.files.len(), 2);
        assert_eq!(r.count(st::VERIFIED), (2, 3 * BUF as u64 + 128));
        assert!(dst.join("src/empty").is_dir());
        assert_eq!(fs::read(dst.join("src/x.txt")).unwrap(), b"hello");
        assert_eq!(fs::metadata(dst.join("src/a/b/big.bin")).unwrap().len(), 3 * BUF as u64 + 123);

        // log round trip, then corrupt one file and one size: re-verify must catch both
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

    /// Unreadable files and folders are reported, the rest is still copied and verified.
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
            return; // running as root: permissions are not enforced
        }
        let dst = tmp.join("dst");
        let r = run(&[src.clone()], &Target::Local(dst.clone()), 2, true, &Progress::default()).unwrap();
        fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(r.count(st::VERIFIED).0, 1);
        assert_eq!(r.count(st::FAILED).0, 1);
        assert!(r.problems.iter().any(|p| p.stage == "index" && p.path == "src/locked"));
        // no half-written file left behind
        assert!(!dst.join("src/secret.txt").exists());
        assert_eq!(fs::read_dir(dst.join("src")).unwrap().count(), 2); // ok.txt + locked/
        fs::remove_dir_all(&tmp).unwrap();
    }
}
