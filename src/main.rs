// CLI: copyindex <SOURCE>... <DEST> [-j THREADS] [--no-verify]
use copyindex::{Phase, Progress, dest::Target, human};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const USAGE: &str = "CopyIndex: indexed file copy with BLAKE3 verification

Usage: copyindex <SOURCE>... <DEST> [-j THREADS] [--no-verify]

DEST:
  D:\\backup                       disk, partition or USB drive
  \\\\server\\share\\folder            SMB share
  sftp://user:pass@host:22/path    SSH (no password: ssh-agent; key: ?key=C:\\id_ed25519)
  ftp://user:pass@host/path        FTP

-j N         parallel transfers (default 4)
--no-verify  skip verification after copying";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = vec![];
    let (mut threads, mut verify) = (4usize, true);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-j" => threads = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| die("-j needs a number")),
            "--no-verify" => verify = false,
            "-h" | "--help" => die(USAGE),
            _ => pos.push(a.clone()),
        }
    }
    let Some((dst, srcs)) = pos.split_last().filter(|(_, s)| !s.is_empty()) else { die(USAGE) };
    let srcs: Vec<std::path::PathBuf> = srcs.iter().map(Into::into).collect();
    let target = Target::parse(dst).unwrap_or_else(|e| die(&format!("invalid destination: {e}")));

    let p = Progress::default();
    let res = std::thread::scope(|s| {
        let job = s.spawn(|| copyindex::run(&srcs, &target, threads, verify, &p));
        while !job.is_finished() {
            std::thread::sleep(Duration::from_millis(250));
            let (b, t, f, ft) = (p.bytes.load(Relaxed), p.total.load(Relaxed), p.files.load(Relaxed), p.file_total.load(Relaxed));
            let line = match *p.phase.lock().unwrap() {
                Phase::Index => format!("[1/3] Indexing: {f} files, {}", human(b)),
                Phase::Copy => format!("[2/3] Copying: {f}/{ft} files, {} / {}", human(b), human(t)),
                Phase::Verify => format!("[3/3] Verifying: {f}/{ft} files, {} / {}", human(b), human(t)),
                _ => continue,
            };
            eprint!("\r{line:<80}");
        }
        eprintln!();
        job.join().unwrap()
    });

    match res {
        Err(e) => die(&format!("ERROR: {e}")),
        Ok(r) => {
            println!("{} files, {} in {:.1}s ({}/s)", r.files, human(r.bytes), r.secs, human((r.bytes as f64 / r.secs.max(0.001)) as u64));
            for x in &r.extra {
                println!("extra in destination: {x}");
            }
            for x in &r.problems {
                println!("PROBLEM: {x}");
            }
            if !r.verified {
                println!("Verification skipped.");
            } else if r.ok() {
                println!("OK, all hashes match.");
            } else {
                std::process::exit(1);
            }
        }
    }
}

fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2)
}
