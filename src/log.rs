//! Every run leaves a folder `<Desktop>\CopyIndex\<date time> <what>` with:
//! - `summary.txt`  what was copied where, the result, problems grouped by cause
//! - `index.tsv`    every source file: size, BLAKE3 (`-` = not copied), path; `reverify` reads it back
//! - `hashes.b3`    the same hashes in `b3sum` format: `b3sum --check hashes.b3` run in the destination
//! - `problems.txt` every problem, one per line, then files found only in the destination

use crate::{Files, Hash, Report, human, st};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `<Desktop>\CopyIndex`.
pub fn root() -> PathBuf {
    desktop().unwrap_or_else(std::env::temp_dir).join("CopyIndex")
}

/// Write the log of one run into a new folder under `root`. `what`: "copy" or "verify";
/// `from`: the sources, or the log being checked again.
pub fn save(root: &Path, what: &str, from: &[String], dest: &str, res: &Result<Report, String>) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let when = stamp();
    let mut dir = root.join(format!("{when} {what}"));
    let mut n = 1;
    while let Err(e) = fs::create_dir(&dir) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e);
        }
        n += 1;
        dir = root.join(format!("{when} {what} ({n})"));
    }

    let mut s = String::new();
    let _ = writeln!(s, "CopyIndex {} {what}\n", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(s, "Date          {when}");
    for f in from {
        let _ = writeln!(s, "{}{f}", if what == "copy" { "Source        " } else { "Checking      " });
    }
    let _ = writeln!(s, "Destination   {dest}\n");
    match res {
        Err(e) => {
            let _ = writeln!(s, "Result        failed: {e}");
        }
        Ok(r) => {
            let _ = writeln!(s, "Result        {}", r.verdict());
            let row = |s: &mut String, label: &str, (n, b): (usize, u64)| {
                let _ = writeln!(s, "{label:<14}{n} files, {}", human(b));
            };
            row(&mut s, "Indexed", (r.files.len(), r.bytes()));
            row(&mut s, "Verified", r.count(st::VERIFIED));
            row(&mut s, "Copied only", r.count(st::COPIED));
            row(&mut s, "Copy failed", r.count(st::FAILED));
            row(&mut s, "Mismatch", r.count(st::MISMATCH));
            row(&mut s, "Not reached", r.count(st::WAITING));
            let _ = writeln!(s, "Extra files   {} (in destination only, not an error)", r.extra.len());
            let _ = writeln!(s, "Time          {:.1} s", r.secs);
            let causes = r.causes();
            if !causes.is_empty() {
                let _ = writeln!(s, "\nProblems by cause (every file is in problems.txt):");
                for (c, v) in &causes {
                    let _ = writeln!(s, "{:>9}  {c}", v.len());
                }
            }

            let mut idx = format!("# CopyIndex {}\n# destination\t{dest}\n# size\tblake3\tpath\n", env!("CARGO_PKG_VERSION"));
            let mut b3 = String::new();
            for ((rel, size), h) in r.files.iter().zip(&r.hashes) {
                let hex = h.map(|h| blake3::Hash::from(h).to_hex());
                let _ = writeln!(idx, "{size}\t{}\t{rel}", hex.as_ref().map_or("-", |h| h.as_str()));
                if let Some(h) = hex {
                    let _ = writeln!(b3, "{h}  {rel}");
                }
            }
            fs::write(dir.join("index.tsv"), idx)?;
            fs::write(dir.join("hashes.b3"), b3)?;

            let mut pr = String::new();
            for p in &r.problems {
                let _ = writeln!(pr, "{p}");
            }
            for x in &r.extra {
                let _ = writeln!(pr, "extra in destination: {x}");
            }
            fs::write(dir.join("problems.txt"), pr)?;
        }
    }
    fs::write(dir.join("summary.txt"), s)?;
    Ok(dir)
}

/// Read `index.tsv` from a log folder: files, their hashes, and the destination it was copied to.
pub fn load(dir: &Path) -> io::Result<(Files, Vec<Option<Hash>>, String)> {
    let s = fs::read_to_string(dir.join("index.tsv"))?;
    let bad = |n: usize| io::Error::new(io::ErrorKind::InvalidData, format!("index.tsv line {n} is damaged"));
    let (mut files, mut hashes, mut dest) = (vec![], vec![], String::new());
    for (n, line) in s.lines().enumerate() {
        if let Some(d) = line.strip_prefix("# destination\t") {
            dest = d.to_string();
        }
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let mut it = line.splitn(3, '\t');
        let (Some(size), Some(hash), Some(rel)) = (it.next(), it.next(), it.next()) else { return Err(bad(n + 1)) };
        files.push((rel.to_string(), size.parse().map_err(|_| bad(n + 1))?));
        hashes.push(if hash == "-" { None } else { Some(*blake3::Hash::from_hex(hash).map_err(|_| bad(n + 1))?.as_bytes()) });
    }
    Ok((Arc::new(files), hashes, dest))
}

/// Local date and time, safe for a folder name: `2026-12-17 14-30-05`.
pub fn stamp() -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(t: *mut [u16; 8]); // SYSTEMTIME
        }
        let mut t = [0u16; 8];
        unsafe { GetLocalTime(&mut t) };
        format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t[0], t[1], t[3], t[4], t[5], t[6])
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        format!("{s}")
    }
}

/// The real desktop folder, also when OneDrive or a policy moved it.
#[cfg(windows)]
fn desktop() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(id: *const Guid, flags: u32, token: isize, out: *mut *mut u16) -> i32;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(p: *mut u16);
    }
    const DESKTOP: Guid = Guid(0xB4BF_CC3A, 0xDB2C, 0x424C, [0xB0, 0x29, 0x7F, 0xE9, 0x9A, 0x87, 0xC6, 0x41]);
    let mut p = std::ptr::null_mut();
    unsafe {
        let ok = SHGetKnownFolderPath(&DESKTOP, 0, 0, &mut p) == 0;
        let path = ok.then(|| {
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, n)))
        });
        CoTaskMemFree(p);
        path
    }
}

#[cfg(not(windows))]
fn desktop() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Desktop"))
}
