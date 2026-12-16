//! CopyIndex core: index -> space check -> copy (hash on the fly) -> re-index + hash dest -> compare.

pub mod dest;

use dest::{Dest, Target};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime};

pub type Hash = [u8; 32];
const BUF: usize = 1 << 20;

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
}

impl Progress {
    fn start(&self, ph: Phase) {
        *self.phase.lock().unwrap() = ph;
        self.bytes.store(0, Relaxed);
        self.files.store(0, Relaxed);
    }
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Relaxed) {
            return Err(io::Error::other("przerwano"));
        }
        Ok(())
    }
}

pub struct Report {
    pub files: usize,
    pub bytes: u64,
    pub verified: bool,
    /// Missing / wrong size / wrong hash / copy errors. Empty = all good.
    pub problems: Vec<String>,
    /// Files present in destination but not in source (not an error).
    pub extra: Vec<String>,
    pub secs: f64,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Relative paths always use '/', joined component-wise so long (\\?\) paths keep working.
pub fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').filter(|c| !c.is_empty()).fold(root.to_path_buf(), |p, c| p.join(c))
}

pub struct Walk {
    pub dirs: Vec<String>,
    pub files: Vec<(String, u64)>,
}

/// Recursive listing of `base/prefix`. Dirs come parent-first. Symlinks/junctions skipped.
pub fn walk(base: &Path, prefix: &str, p: Option<&Progress>) -> io::Result<Walk> {
    let mut w = Walk { dirs: vec![], files: vec![] };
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
        for e in fs::read_dir(join(base, &rel))? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let ft = e.file_type()?;
            if ft.is_dir() {
                w.dirs.push(r.clone());
                stack.push(r);
            } else if ft.is_file() {
                let len = e.metadata()?.len();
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
fn pump(r: &mut dyn Read, buf: &mut [u8], p: &Progress, mut sink: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<Hash> {
    let mut h = blake3::Hasher::new();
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
        p.bytes.fetch_add(n as u64, Relaxed);
    }
    Ok(*h.finalize().as_bytes())
}

/// Run `job(dest, buf, i)` for i in 0..n on `threads` workers, each with its own connection.
fn parallel(
    target: &Target,
    threads: usize,
    n: usize,
    p: &Progress,
    job: impl Fn(&mut dyn Dest, &mut [u8], usize) -> io::Result<()> + Sync,
) -> Vec<(usize, String)> {
    let next = AtomicUsize::new(0);
    let errs = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, n.max(1)) {
            s.spawn(|| {
                let mut d = match target.connect() {
                    Ok(d) => d,
                    Err(e) => return errs.lock().unwrap().push((usize::MAX, format!("connection: {e}"))),
                };
                let mut buf = vec![0u8; BUF];
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= n || p.cancel.load(Relaxed) {
                        break;
                    }
                    if let Err(e) = job(&mut *d, &mut buf, i) {
                        errs.lock().unwrap().push((i, e.to_string()));
                    }
                    p.files.fetch_add(1, Relaxed);
                }
            });
        }
    });
    errs.into_inner().unwrap()
}

/// Copy each source (file or folder) into `target`. Folder `C:\a\data` lands as `<target>/data`.
pub fn run(srcs: &[PathBuf], target: &Target, threads: usize, verify: bool, p: &Progress) -> io::Result<Report> {
    let t0 = Instant::now();

    // 1. index sources + count
    p.start(Phase::Index);
    let mut idx = Walk { dirs: vec![], files: vec![] };
    let (mut bases, mut prefixes, mut owner) = (vec![], vec![], vec![]);
    for (k, src) in srcs.iter().enumerate() {
        let src = std::path::absolute(src)?;
        let (base, prefix) = match (src.parent(), src.file_name()) {
            (Some(par), Some(name)) => (par.to_path_buf(), name.to_string_lossy().into_owned()),
            _ => (src.clone(), String::new()), // drive root: copy its contents
        };
        if prefixes.contains(&prefix) {
            return Err(io::Error::other(format!("two sources with the same name: {prefix}")));
        }
        let w = walk(&base, &prefix, Some(p))?;
        owner.extend(std::iter::repeat_n(k, w.files.len()));
        idx.dirs.extend(w.dirs);
        idx.files.extend(w.files);
        bases.push(base);
        prefixes.push(prefix);
    }
    let total: u64 = idx.files.iter().map(|f| f.1).sum();
    p.total.store(total, Relaxed);
    p.file_total.store(idx.files.len(), Relaxed);

    // 2. does it fit?
    let mut d0 = target.connect()?;
    if let Some(free) = d0.free_space() {
        if free < total {
            return Err(io::Error::other(format!(
                "not enough space: need {}, free {}",
                human(total),
                human(free)
            )));
        }
    }
    d0.mkdir("")?;
    for dir in &idx.dirs {
        p.check()?;
        d0.mkdir(dir)?;
    }

    // 3. copy, hashing source on the same read (one pass over source)
    p.start(Phase::Copy);
    let src_hash: Vec<OnceLock<Hash>> = idx.files.iter().map(|_| OnceLock::new()).collect();
    let errs = parallel(target, threads, idx.files.len(), p, |d, buf, i| {
        let (rel, size) = &idx.files[i];
        *p.current.lock().unwrap() = rel.clone();
        let mut f = File::open(join(&bases[owner[i]], rel))?;
        let mtime = f.metadata()?.modified().unwrap_or(SystemTime::now());
        let mut hash = None;
        d.put(rel, *size, mtime, &mut |w| {
            hash = Some(pump(&mut f, buf, p, |c| w.write_all(c))?);
            Ok(())
        })?;
        src_hash[i].set(hash.unwrap()).ok();
        Ok(())
    });
    p.check()?;
    let mut problems: Vec<String> = errs.into_iter().map(|(i, e)| fmt_err(&idx, i, "copy", e)).collect();

    let mut rep = Report { files: idx.files.len(), bytes: total, verified: verify, problems: vec![], extra: vec![], secs: 0.0 };
    if verify {
        // 4. index destination, hash it, compare with source index
        p.start(Phase::Verify);
        let mut listed: HashMap<String, u64> = HashMap::new();
        for pre in &prefixes {
            listed.extend(d0.list(pre)?);
        }
        let mut todo = vec![];
        for (i, (rel, size)) in idx.files.iter().enumerate() {
            match listed.get(rel) {
                None => problems.push(format!("MISSING in destination: {rel}")),
                Some(s) if s != size => problems.push(format!("SIZE {rel}: source {size}, destination {s}")),
                Some(_) if src_hash[i].get().is_some() => todo.push(i),
                Some(_) => {} // copy error already reported
            }
        }
        let src_set: std::collections::HashSet<&str> = idx.files.iter().map(|f| f.0.as_str()).collect();
        rep.extra = listed.keys().filter(|k| !src_set.contains(k.as_str())).cloned().collect();
        rep.extra.sort();

        p.total.store(todo.iter().map(|&i| idx.files[i].1).sum(), Relaxed);
        p.file_total.store(todo.len(), Relaxed);
        let errs = parallel(target, threads, todo.len(), p, |d, buf, j| {
            let i = todo[j];
            let rel = &idx.files[i].0;
            *p.current.lock().unwrap() = rel.clone();
            let mut got = None;
            d.get(rel, &mut |r| {
                got = Some(pump(r, buf, p, |_| Ok(()))?);
                Ok(())
            })?;
            if got.as_ref() != src_hash[i].get() {
                return Err(io::Error::other("HASH mismatch"));
            }
            Ok(())
        });
        p.check()?;
        problems.extend(errs.into_iter().map(|(j, e)| fmt_err(&idx, todo.get(j).copied().unwrap_or(usize::MAX), "verify", e)));
    }
    problems.sort();
    rep.problems = problems;
    rep.secs = t0.elapsed().as_secs_f64();
    *p.phase.lock().unwrap() = Phase::Done;
    Ok(rep)
}

fn fmt_err(idx: &Walk, i: usize, what: &str, e: String) -> String {
    match idx.files.get(i) {
        Some((rel, _)) => format!("{what} {rel}: {e}"),
        None => format!("{what}: {e}"),
    }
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

    #[test]
    fn copy_and_verify_local() {
        let tmp = std::env::temp_dir().join(format!("copyindex-test-{}", std::process::id()));
        let src = tmp.join("src");
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("x.txt"), b"hello").unwrap();
        fs::write(src.join("a/b/big.bin"), vec![7u8; 3 * BUF + 123]).unwrap();
        let dst = tmp.join("dst");
        let t = Target::Local(dst.clone());
        let p = Progress::default();
        let r = run(&[src.clone()], &t, 4, true, &p).unwrap();
        assert!(r.ok(), "{:?}", r.problems);
        assert_eq!(r.files, 2);
        assert!(dst.join("src/empty").is_dir());
        assert_eq!(fs::read(dst.join("src/x.txt")).unwrap(), b"hello");
        assert_eq!(fs::metadata(dst.join("src/a/b/big.bin")).unwrap().len(), 3 * BUF as u64 + 123);
        fs::remove_dir_all(&tmp).unwrap();
    }
}
