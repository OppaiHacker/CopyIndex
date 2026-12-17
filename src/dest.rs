//! Destinations. Local covers disks, partitions, USB drives and SMB shares (UNC paths: \\server\share).
//! Remote: SFTP (ssh2) and FTP (suppaftp). Each worker thread opens its own connection.

use crate::join;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub trait Dest: Send {
    /// rel == "" means create the destination root (with parents).
    fn mkdir(&mut self, rel: &str) -> io::Result<()>;
    fn put(&mut self, rel: &str, size: u64, mtime: SystemTime, f: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<()>;
    fn get(&mut self, rel: &str, f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>) -> io::Result<()>;
    /// All files under `prefix`, recursive: (rel, size).
    fn list(&mut self, prefix: &str) -> io::Result<Vec<(String, u64)>>;
    /// None = protocol cannot tell.
    fn free_space(&mut self) -> Option<u64>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Local(PathBuf),
    Sftp { host: String, port: u16, user: String, pass: Option<String>, key: Option<PathBuf>, path: String },
    Ftp { host: String, port: u16, user: String, pass: String, path: String },
}

impl Target {
    /// `D:\backup`, `\\nas\share\x`, `sftp://user:pass@host:22/path?key=C:\id_ed25519`, `ftp://user:pass@host/path`
    pub fn parse(s: &str) -> io::Result<Self> {
        let lower = s.to_ascii_lowercase();
        if !lower.starts_with("sftp://") && !lower.starts_with("ftp://") {
            return Ok(Target::Local(PathBuf::from(s)));
        }
        let u = url::Url::parse(s).map_err(io::Error::other)?;
        let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
        let host = u.host_str().ok_or_else(|| io::Error::other("missing host"))?.to_string();
        let user = dec(u.username());
        let pass = u.password().map(dec);
        let path = dec(u.path());
        if u.scheme() == "sftp" {
            let key = u.query_pairs().find(|(k, _)| k == "key").map(|(_, v)| PathBuf::from(v.into_owned()));
            Ok(Target::Sftp { host, port: u.port().unwrap_or(22), user, pass, key, path })
        } else {
            let user = if user.is_empty() { "anonymous".into() } else { user };
            Ok(Target::Ftp { host, port: u.port().unwrap_or(21), user, pass: pass.unwrap_or_default(), path })
        }
    }

    /// For logs and the UI: never contains the password.
    pub fn label(&self) -> String {
        match self {
            Target::Local(p) => p.display().to_string(),
            Target::Sftp { host, port, user, key, path, .. } => {
                format!("sftp://{user}@{host}:{port}{path}{}", key.as_ref().map_or(String::new(), |k| format!("?key={}", k.display())))
            }
            Target::Ftp { host, port, user, path, .. } => format!("ftp://{user}@{host}:{port}{path}"),
        }
    }

    pub fn connect(&self) -> io::Result<Box<dyn Dest>> {
        Ok(match self {
            Target::Local(root) => Box::new(Local(std::path::absolute(root)?)),
            Target::Sftp { host, port, user, pass, key, path } => {
                let mut s = ssh2::Session::new()?;
                s.set_tcp_stream(TcpStream::connect((host.as_str(), *port))?);
                s.handshake()?;
                match (pass, key) {
                    (_, Some(k)) => s.userauth_pubkey_file(user, None, k, pass.as_deref())?,
                    (Some(p), None) => s.userauth_password(user, p)?,
                    (None, None) => s.userauth_agent(user)?,
                }
                Box::new(Sftp { sftp: s.sftp()?, root: path.trim_end_matches('/').to_string(), _s: s })
            }
            Target::Ftp { host, port, user, pass, path } => {
                let mut s = suppaftp::FtpStream::connect((host.as_str(), *port)).map_err(io::Error::other)?;
                s.login(user.as_str(), pass.as_str()).map_err(io::Error::other)?;
                s.transfer_type(suppaftp::types::FileType::Binary).map_err(io::Error::other)?;
                Box::new(Ftp { s, root: path.trim_end_matches('/').to_string() })
            }
        })
    }
}

// ---------- local / SMB ----------

struct Local(PathBuf);

impl Dest for Local {
    fn mkdir(&mut self, rel: &str) -> io::Result<()> {
        fs::create_dir_all(join(&self.0, rel))
    }
    fn put(&mut self, rel: &str, size: u64, mtime: SystemTime, f: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        let path = join(&self.0, rel);
        // replacing an existing file: delete + create is ~1/3 faster on NTFS than truncating it in place
        let _ = fs::remove_file(&path);
        let mut file = File::create(&path)?;
        let r = (|| {
            file.set_len(size)?; // preallocate: less fragmentation, fail early on full disk
            f(&mut file)?;
            let end = file.stream_position()?;
            if end != size {
                file.set_len(end)?; // source changed size while copying
            }
            file.set_modified(mtime)
        })();
        if r.is_err() {
            // a preallocated, half-written file has the right size and looks complete: never leave one
            drop(file);
            let _ = fs::remove_file(&path);
        }
        r
    }
    fn get(&mut self, rel: &str, f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>) -> io::Result<()> {
        let path = join(&self.0, rel);
        #[cfg(windows)]
        {
            // FILE_FLAG_NO_BUFFERING: read what is on the disk, not the cache the copy just filled.
            // Needs sector-aligned reads: `parallel` hands out an aligned 1 MiB buffer.
            use std::os::windows::fs::OpenOptionsExt;
            if let Ok(mut file) = fs::OpenOptions::new().read(true).custom_flags(0x2000_0000).open(&path) {
                return f(&mut file);
            }
        }
        f(&mut File::open(path)?)
    }
    fn list(&mut self, prefix: &str) -> io::Result<Vec<(String, u64)>> {
        Ok(crate::walk(&self.0, prefix, None)?.files)
    }
    fn free_space(&mut self) -> Option<u64> {
        // destination may not exist yet: ask the nearest existing ancestor
        self.0.ancestors().find(|p| p.exists()).and_then(|p| fs4::available_space(p).ok())
    }
}

// ---------- SFTP ----------

struct Sftp {
    sftp: ssh2::Sftp,
    root: String,
    _s: ssh2::Session,
}

impl Sftp {
    fn path(&self, rel: &str) -> PathBuf {
        PathBuf::from(if rel.is_empty() { self.root.clone() } else { format!("{}/{rel}", self.root) })
    }
}

impl Dest for Sftp {
    fn mkdir(&mut self, rel: &str) -> io::Result<()> {
        let full = self.path(rel);
        if self.sftp.stat(&full).is_ok() {
            return Ok(());
        }
        if rel.is_empty() {
            // mkdir -p for the root
            let mut cur = String::new();
            for c in self.root.split('/').filter(|c| !c.is_empty()) {
                cur = format!("{cur}/{c}");
                let _ = self.sftp.mkdir(Path::new(&cur), 0o755);
            }
            self.sftp.stat(&full)?;
            return Ok(());
        }
        Ok(self.sftp.mkdir(&full, 0o755)?)
    }
    fn put(&mut self, rel: &str, _size: u64, mtime: SystemTime, f: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        let p = self.path(rel);
        let r = self.sftp.create(&p).map_err(io::Error::from).and_then(|mut w| f(&mut w));
        if r.is_err() {
            let _ = self.sftp.unlink(&p); // no half-written file under the real name
        }
        r?;
        let t = mtime.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let st = ssh2::FileStat { size: None, uid: None, gid: None, perm: None, atime: Some(t), mtime: Some(t) };
        let _ = self.sftp.setstat(&p, st); // best effort, some servers refuse
        Ok(())
    }
    fn get(&mut self, rel: &str, f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>) -> io::Result<()> {
        f(&mut self.sftp.open(self.path(rel))?)
    }
    fn list(&mut self, prefix: &str) -> io::Result<Vec<(String, u64)>> {
        let mut out = vec![];
        let st = self.sftp.stat(&self.path(prefix))?;
        if !st.is_dir() {
            return Ok(vec![(prefix.to_string(), st.size.unwrap_or(0))]);
        }
        let mut stack = vec![prefix.to_string()];
        while let Some(rel) = stack.pop() {
            for (p, st) in self.sftp.readdir(&self.path(&rel))? {
                let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                if st.is_dir() {
                    stack.push(r);
                } else if st.is_file() {
                    out.push((r, st.size.unwrap_or(0)));
                }
            }
        }
        Ok(out)
    }
    fn free_space(&mut self) -> Option<u64> {
        None // ssh2 has no statvfs
    }
}

// ---------- FTP ----------

struct Ftp {
    s: suppaftp::FtpStream,
    root: String,
}

impl Ftp {
    fn path(&self, rel: &str) -> String {
        if rel.is_empty() { self.root.clone() } else { format!("{}/{rel}", self.root) }
    }
}

impl Dest for Ftp {
    fn mkdir(&mut self, rel: &str) -> io::Result<()> {
        if rel.is_empty() {
            let mut cur = String::new();
            for c in self.root.split('/').filter(|c| !c.is_empty()) {
                cur = format!("{cur}/{c}");
                let _ = self.s.mkdir(&cur); // exists -> error, fine
            }
            return Ok(());
        }
        let _ = self.s.mkdir(self.path(rel)); // may already exist; real errors show up on put
        Ok(())
    }
    fn put(&mut self, rel: &str, _size: u64, _mtime: SystemTime, f: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        let mut w = self.s.put_with_stream(self.path(rel)).map_err(io::Error::other)?;
        f(&mut w)?;
        w.finish().map_err(io::Error::other)
    }
    fn get(&mut self, rel: &str, f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>) -> io::Result<()> {
        let mut r = self.s.retr_as_stream(self.path(rel)).map_err(io::Error::other)?;
        f(&mut r)?;
        r.finish().map_err(io::Error::other)
    }
    fn list(&mut self, prefix: &str) -> io::Result<Vec<(String, u64)>> {
        let mut out = vec![];
        let mut stack = vec![prefix.to_string()];
        while let Some(rel) = stack.pop() {
            let lines = match self.s.mlsd(Some(&self.path(&rel))) {
                Ok(l) => l,
                // single-file copy: prefix is a file, not a dir
                Err(_) if rel == prefix => {
                    let size = self.s.size(self.path(&rel)).map_err(io::Error::other)?;
                    return Ok(vec![(rel, size as u64)]);
                }
                Err(e) => return Err(io::Error::other(e)),
            };
            for l in lines {
                let Ok(f) = suppaftp::list::ListParser::parse_mlsd(&l) else { continue };
                let name = f.name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                if f.is_directory() {
                    stack.push(r);
                } else {
                    out.push((r, f.size() as u64));
                }
            }
        }
        Ok(out)
    }
    fn free_space(&mut self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_targets() {
        assert_eq!(Target::parse(r"\\nas\share\x").unwrap(), Target::Local(r"\\nas\share\x".into()));
        assert_eq!(
            Target::parse("sftp://bob:p%40ss@host:2222/home/bob/bk").unwrap(),
            Target::Sftp { host: "host".into(), port: 2222, user: "bob".into(), pass: Some("p@ss".into()), key: None, path: "/home/bob/bk".into() }
        );
        assert_eq!(
            Target::parse("ftp://host/up").unwrap(),
            Target::Ftp { host: "host".into(), port: 21, user: "anonymous".into(), pass: "".into(), path: "/up".into() }
        );
    }
}
