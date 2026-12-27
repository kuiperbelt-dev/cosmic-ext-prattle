//! The speech models: which files, where they come from, and fetching them once.
//!
//! A file is written as `NAME.part`, resumed after an interruption, and renamed only when its checksum is right,
//! so a file with its final name is always whole.

use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// Writes the text while the user talks.
pub const LIVE: ModelFile = ModelFile {
    name: "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
    url: "https://huggingface.co/handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf/resolve/53ce288f69326b415aeef030cfcb02a08a8096dd/nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
    bytes: 751_094_240,
    sha256: "b94545b313b3223fda7b2857a52681da813935c2127643d1e9ff0c23d988089c",
};
/// Goes over the whole recording again at the end.
pub const LAST: ModelFile = ModelFile {
    name: "parakeet-tdt-0.6b-v3-Q8_0.gguf",
    url: "https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf/resolve/d8d8c32cb2017c57e5307767343e97870f8a7f53/parakeet-tdt-0.6b-v3-Q8_0.gguf",
    bytes: 739_508_576,
    sha256: "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7",
};
/// A connection that is silent for this long has failed.
const STALLED: Duration = Duration::from_secs(20);
pub const ALL: [&ModelFile; 2] = [&LIVE, &LAST];

pub fn total_bytes() -> u64 {
    ALL.iter().map(|m| m.bytes).sum()
}

/// Removes the files whose checksum is wrong, so that `fetch` gets them again.
pub fn remove_damaged(dir: &Path) -> io::Result<()> {
    remove_damaged_files(&ALL, dir)
}

fn remove_damaged_files(files: &[&ModelFile], dir: &Path) -> io::Result<()> {
    for m in files {
        let path = dir.join(m.name);
        let Ok(mut f) = File::open(&path) else { continue };
        let mut hash = Sha256::new();
        io::copy(&mut f, &mut hash)?;
        if hex(hash) != m.sha256 {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether both files are there with the right size. Checksums are only taken while downloading.
pub fn present(dir: &Path) -> bool {
    ALL.iter()
        .all(|m| fs::metadata(dir.join(m.name)).is_ok_and(|f| f.len() == m.bytes))
}

/// How much of the files is there already, unfinished ones too.
pub fn have(dir: &Path) -> u64 {
    have_of(&ALL, dir)
}

fn have_of(files: &[&ModelFile], dir: &Path) -> u64 {
    files
        .iter()
        .map(|m| {
            let size = |name: String| fs::metadata(dir.join(name)).map(|f| f.len()).ok();
            size(m.name.to_string())
                .or_else(|| size(format!("{}.part", m.name)))
                .map_or(0, |n| n.min(m.bytes))
        })
        .sum()
}

/// A failure of the network, not of this computer: its kind is `NotConnected`.
fn network(e: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, e)
}

/// Fetches what is missing. `progress` gets the bytes done over all files, and stops the download by returning false.
pub fn fetch(dir: &Path, progress: impl FnMut(u64) -> bool) -> io::Result<()> {
    fetch_files(&ALL, dir, progress)
}

fn fetch_files(files: &[&ModelFile], dir: &Path, mut progress: impl FnMut(u64) -> bool) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut before = 0;
    for m in files {
        let done = dir.join(m.name);
        if !fs::metadata(&done).is_ok_and(|f| f.len() == m.bytes) {
            let part = dir.join(format!("{}.part", m.name));
            fetch_one(m, &part, |n| progress(before + n))?;
            fs::rename(&part, &done)?;
        }
        before += m.bytes;
        if !progress(before) {
            return Err(canceled());
        }
    }
    Ok(())
}

fn canceled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "canceled")
}

fn fetch_one(m: &ModelFile, part: &Path, mut progress: impl FnMut(u64) -> bool) -> io::Result<()> {
    let mut hash = Sha256::new();
    let mut have = 0;
    if let Ok(mut f) = File::open(part) {
        have = io::copy(&mut f, &mut hash)?;
    }
    if have > m.bytes {
        (have, hash) = (0, Sha256::new());
    }
    if have < m.bytes {
        let mut request = ureq::get(m.url)
            .config()
            .timeout_connect(Some(STALLED))
            .timeout_recv_response(Some(STALLED))
            .timeout_per_read(Some(STALLED))
            .build();
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let mut answer = request.call().map_err(|e| match e {
            ureq::Error::StatusCode(_) => io::Error::other(e),
            e => network(e),
        })?;
        if have > 0 && answer.status() != 206 {
            // The server sends the whole file again.
            (have, hash) = (0, Sha256::new());
        }
        let mut out = OpenOptions::new()
            .create(true)
            .write(true)
            .append(have > 0)
            .truncate(have == 0)
            .open(part)?;
        let mut body = answer.body_mut().with_config().limit(m.bytes + 1).reader();
        let mut buf = vec![0; 256 * 1024];
        loop {
            let n = body.read(&mut buf).map_err(network)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            have += n as u64;
            if !progress(have) {
                return Err(canceled());
            }
        }
        out.sync_all()?;
    }
    if have < m.bytes {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "the connection ended early",
        ));
    }
    if hex(hash) != m.sha256 {
        fs::remove_file(part)?;
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the file arrived damaged"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};

    // printf 'hello speech' | sha256sum
    const SUM: &str = "a170c5bc9dd2400113ee11eb707f9f6fa618f8b57683564a65fdd18c961dff60";

    /// Answers one request per entry of `bodies` and reports the Range header each request had.
    fn server(bodies: Vec<(&'static str, &'static [u8])>) -> (&'static str, Receiver<Option<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model", l.local_addr().unwrap());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for (status, body) in bodies {
                let (mut c, _) = l.accept().unwrap();
                let mut range = None;
                for line in BufReader::new(c.try_clone().unwrap()).lines() {
                    let line = line.unwrap().to_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(r) = line.strip_prefix("range: ") {
                        range = Some(r.to_string());
                    }
                }
                tx.send(range).unwrap();
                write!(
                    c,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                c.write_all(body).unwrap();
            }
        });
        (Box::leak(url.into_boxed_str()), rx)
    }
    fn model(url: &'static str) -> ModelFile {
        ModelFile {
            name: "m.gguf",
            url,
            bytes: 12,
            sha256: SUM,
        }
    }

    #[test]
    fn a_whole_file_arrives_under_its_name() {
        let d = tempfile::tempdir().unwrap();
        let (url, _rx) = server(vec![("200 OK", b"hello speech")]);
        let mut last = 0;
        fetch_files(&[&model(url)], d.path(), |n| {
            last = n;
            true
        })
        .unwrap();
        assert_eq!(fs::read(d.path().join("m.gguf")).unwrap(), b"hello speech");
        assert_eq!(last, 12);
        assert!(!d.path().join("m.gguf.part").exists());
    }
    #[test]
    fn an_interrupted_file_goes_on_where_it_stopped() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("m.gguf.part"), b"hello ").unwrap();
        let (url, rx) = server(vec![("206 Partial Content", b"speech")]);
        fetch_files(&[&model(url)], d.path(), |_| true).unwrap();
        assert_eq!(rx.recv().unwrap().as_deref(), Some("bytes=6-"));
        assert_eq!(fs::read(d.path().join("m.gguf")).unwrap(), b"hello speech");
    }
    #[test]
    fn a_server_without_resume_starts_over() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("m.gguf.part"), b"hello ").unwrap();
        let (url, _rx) = server(vec![("200 OK", b"hello speech")]);
        fetch_files(&[&model(url)], d.path(), |_| true).unwrap();
        assert_eq!(fs::read(d.path().join("m.gguf")).unwrap(), b"hello speech");
    }
    #[test]
    fn a_damaged_file_is_thrown_away() {
        let d = tempfile::tempdir().unwrap();
        let (url, _rx) = server(vec![("200 OK", b"hello spEech")]);
        let e = fetch_files(&[&model(url)], d.path(), |_| true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }
    #[test]
    fn only_damaged_files_are_removed() {
        let d = tempfile::tempdir().unwrap();
        let bad = ModelFile {
            name: "bad.gguf",
            ..model("")
        };
        fs::write(d.path().join("m.gguf"), b"hello speech").unwrap();
        fs::write(d.path().join("bad.gguf"), b"hello spEech").unwrap();
        remove_damaged_files(&[&model(""), &bad], d.path()).unwrap();
        assert!(d.path().join("m.gguf").exists());
        assert!(!d.path().join("bad.gguf").exists());
    }

    #[test]
    fn no_server_is_told_apart_from_other_failures() {
        let d = tempfile::tempdir().unwrap();
        // Nothing listens on port 1.
        let e = fetch_files(&[&model("http://127.0.0.1:1/model")], d.path(), |_| true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        let (url, _rx) = server(vec![("200 OK", b"hello")]);
        let e = fetch_files(&[&model(url)], d.path(), |_| true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotConnected, "it ended early");
    }

    #[test]
    fn what_is_there_counts_unfinished_files_too() {
        let d = tempfile::tempdir().unwrap();
        let other = ModelFile {
            name: "n.gguf",
            ..model("")
        };
        let both = [&model(""), &other];
        assert_eq!(have_of(&both, d.path()), 0);
        fs::write(d.path().join("m.gguf"), b"hello speech").unwrap();
        fs::write(d.path().join("n.gguf.part"), b"hel").unwrap();
        assert_eq!(have_of(&both, d.path()), 15);
    }

    #[test]
    fn canceling_keeps_the_part() {
        let d = tempfile::tempdir().unwrap();
        let (url, _rx) = server(vec![("200 OK", b"hello speech")]);
        let e = fetch_files(&[&model(url)], d.path(), |_| false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        assert!(d.path().join("m.gguf.part").exists());
        assert!(!d.path().join("m.gguf").exists());
    }
}
