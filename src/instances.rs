//! Several lvc at once: each listens on a socket of its own, `$XDG_RUNTIME_DIR/lvim-commander/<pid>.sock`,
//! so the others (and `lvc --list` / `lvc --send`) find it and talk to it.
//!
//! The protocol is the `control` actions' one, a line each: `cd PATH`, `other-cd PATH`, `select NAME`,
//! `mark NAME`, `reload`, `message TEXT`, `error TEXT` — plus `status`, answered with one line:
//! `<pid>\t<left dir>\t<right dir>\t<active 0|1>`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Where the sockets are: the runtime directory (private to the user), else a per-user one in /tmp.
pub fn dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d).join("lvim-commander"),
        // SAFETY: getuid cannot fail.
        None => std::env::temp_dir().join(format!("lvim-commander-{}", unsafe { libc::getuid() })),
    }
}

/// This instance's socket; removed when dropped (lvc ends).
pub struct Server {
    path: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Listen: `status` is answered from `status` (kept current by the UI), every other line goes to
/// `on_lines` (one connection's lines at once).
pub fn serve<F>(status: Arc<Mutex<String>>, on_lines: F) -> Option<Server>
where
    F: Fn(Vec<String>) + Send + 'static,
{
    let d = dir();
    // a directory of ours that nobody else can enter (a socket in someone else's directory would be theirs to take)
    lvim_fuzzy_ui::util::private_dir(&d).ok()?;
    let path = d.join(format!("{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).ok()?;
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut lines = Vec::new();
            let mut r = BufReader::new(match s.try_clone() {
                Ok(c) => c,
                Err(_) => continue,
            });
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 0) {
                let l = line.trim_end().to_string();
                line.clear();
                if l == "status" {
                    let st = status.lock().unwrap().clone();
                    let _ = writeln!(s, "{st}");
                    let _ = s.flush();
                    // a status question is the whole conversation
                    break;
                }
                if !l.is_empty() {
                    lines.push(l);
                }
            }
            if !lines.is_empty() {
                on_lines(lines);
            }
        }
    });
    Some(Server { path })
}

/// Another running lvc.
#[derive(Clone, Debug)]
pub struct Peer {
    pub pid: u32,
    pub left: String,
    pub right: String,
    pub active: usize,
}

impl Peer {
    /// The directory of its active panel.
    pub fn dir(&self) -> &str {
        if self.active == 1 { &self.right } else { &self.left }
    }
}

/// Why an instance did not answer: nobody listens at its socket (it is gone: the file is a leftover), or somebody does and said nothing in
/// time (a slow or stopped lvc: its socket is still its own).
#[derive(Debug, PartialEq)]
enum AskError {
    Refused,
    Silent,
}

fn ask_status(path: &std::path::Path) -> Result<Peer, AskError> {
    let mut s = UnixStream::connect(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound => AskError::Refused,
        _ => AskError::Silent,
    })?;
    let silent = |_| AskError::Silent;
    s.set_read_timeout(Some(Duration::from_millis(500))).map_err(silent)?;
    writeln!(s, "status").map_err(silent)?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(silent)?;
    let f: Vec<&str> = line.trim_end().split('\t').collect();
    (|| {
        Some(Peer {
            pid: f.first()?.parse().ok()?,
            left: f.get(1)?.to_string(),
            right: f.get(2)?.to_string(),
            active: f.get(3).and_then(|a| a.parse().ok()).unwrap_or(0),
        })
    })()
    .ok_or(AskError::Silent)
}

/// The other running instances (not this one); a socket nobody answers is left over: removed.
pub fn peers() -> Vec<Peer> {
    let me = std::process::id();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir()) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let Some(pid) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me || p.extension().is_none_or(|x| x != "sock") {
            continue;
        }
        match ask_status(&p) {
            Ok(peer) => out.push(peer),
            // only a socket nobody listens at is removed; a slow instance keeps its own
            Err(AskError::Refused) => {
                let _ = std::fs::remove_file(&p);
            }
            Err(AskError::Silent) => {}
        }
    }
    out.sort_by_key(|p| p.pid);
    out
}

/// Send `lines` to instance `pid`.
pub fn send(pid: u32, lines: &[String]) -> Result<(), String> {
    let path = dir().join(format!("{pid}.sock"));
    let mut s = UnixStream::connect(&path).map_err(|e| format!("lvc {pid}: {e}"))?;
    for l in lines {
        writeln!(s, "{l}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A listener that accepts and does not answer keeps its socket file; a path nobody listens at is a leftover.
    #[test]
    fn a_silent_instance_is_kept_and_a_gone_one_is_not() {
        let d = lvim_fuzzy_plugin::testutil::TempDir::new("lvc-inst", "t");
        std::fs::create_dir_all(&d).unwrap();
        let live = d.join("1.sock");
        let l = std::os::unix::net::UnixListener::bind(&live).unwrap();
        assert_eq!(ask_status(&live).unwrap_err(), AskError::Silent);
        drop(l);
        // the file is still there, but nobody listens
        assert_eq!(ask_status(&live).unwrap_err(), AskError::Refused);
        assert_eq!(ask_status(&d.join("2.sock")).unwrap_err(), AskError::Refused);
        let _ = std::fs::remove_dir_all(&d);
    }
}
