use copyindex::{Phase, Progress, dest::Target, human, log, st};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const USAGE: &str = "CopyIndex: indexed file copy with BLAKE3 verification

Usage: copyindex <SOURCE>... <DEST> [-j THREADS] [--no-verify] [--resume] [--skip-denied]
       copyindex --verify <LOG FOLDER> <DEST> [-j THREADS]

DEST:
  D:\\backup                       disk, partition or USB drive
  \\\\server\\share\\folder            SMB share
  sftp://user:pass@host:22/path    SSH (no password: ssh-agent; key: ?key=C:\\id_ed25519)
  ftp://user:pass@host/path        FTP

-j N           parallel transfers (default: automatic from CPU cores and RAM)
--no-verify    skip verification after copying
--resume       index the destination, copy only what is missing or has another size, then verify everything
--skip-denied  copy what is readable and list files that need administrator rights as problems
--verify       check an earlier copy again against the hashes in its log folder

Every run writes a log folder (summary, index, BLAKE3 hashes, problems) to Desktop\\CopyIndex.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = vec![];
    let (mut threads, mut verify, mut again, mut resume, mut skip_denied) = (0usize, true, false, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-j" => threads = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| die("-j needs a number")),
            "--no-verify" => verify = false,
            "--verify" => again = true,
            "--resume" => resume = true,
            "--skip-denied" => skip_denied = true,
            "-h" | "--help" => die(USAGE),
            _ => pos.push(a.clone()),
        }
    }
    let Some((dst, srcs)) = pos.split_last().filter(|(_, s)| !s.is_empty()) else { die(USAGE) };
    let srcs: Vec<std::path::PathBuf> = srcs.iter().map(Into::into).collect();
    let target = Target::parse(dst).unwrap_or_else(|e| die(&format!("invalid destination: {e}")));
    let from: Vec<String> = srcs.iter().map(|s| s.display().to_string()).collect();
    let old = again.then(|| {
        let [dir] = &srcs[..] else { die("--verify takes one log folder") };
        log::load(dir).unwrap_or_else(|e| die(&format!("cannot read {}: {e}", dir.join("index.tsv").display())))
    });

    let p = Progress::default();
    let res = std::thread::scope(|s| {
        let job = s.spawn(|| match old {
            Some((files, hashes, _)) => copyindex::reverify(files, hashes, &target, threads, &p),
            None => copyindex::run(&srcs, &target, threads, verify, resume, skip_denied, &p),
        });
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

    let res = res.map_err(|e| e.to_string());
    let saved = log::save(&log::root(), if again { "verify" } else { "copy" }, &from, &target.label(), &res);
    let code = match &res {
        Err(e) => {
            eprintln!("ERROR: {e}");
            2
        }
        Ok(r) if !r.denied.is_empty() => {
            eprintln!("Access denied, nothing was copied:");
            for d in r.denied.iter().take(20) {
                eprintln!("  {d}");
            }
            if r.denied.len() > 20 {
                eprintln!("  and {} more", r.denied.len() - 20);
            }
            eprintln!("Run copyindex as administrator to copy them too, or add --skip-denied to copy the rest.");
            3
        }
        Ok(r) => {
            for x in &r.extra {
                println!("extra in destination: {x}");
            }
            for x in &r.problems {
                println!("PROBLEM: {x}");
            }
            println!("{} files, {} in {:.1}s ({}/s)", r.files.len(), human(r.bytes()), r.secs, human((r.bytes() as f64 / r.secs.max(0.001)) as u64));
            for (label, s) in [("verified", st::VERIFIED), ("copied, not verified", st::COPIED), ("copy failed", st::FAILED), ("mismatch", st::MISMATCH), ("not reached", st::WAITING)] {
                let (n, b) = r.count(s);
                if n > 0 {
                    println!("  {n} {label} ({})", human(b));
                }
            }
            if r.skipped > 0 {
                println!("  {} already in destination, not copied again", r.skipped);
            }
            for (c, v) in r.causes().iter().take(10) {
                println!("  {:>7}  {c}", v.len());
            }
            println!("{}", r.verdict());
            if r.ok() { 0 } else { 1 }
        }
    };
    match saved {
        Ok(d) => println!("Log: {}", d.display()),
        Err(e) => eprintln!("Log not saved: {e}"),
    }
    std::process::exit(code)
}

fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2)
}
