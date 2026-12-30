//! The download of the speech models from the window.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use cosmic::app::Task;
use dictation_core::download;

use super::Message;
use crate::config::folders;

/// News of a running download.
#[derive(Debug, Clone)]
pub enum Step {
    Bytes(u64),
    Done,
    Failed(Failure),
    Canceled,
}

/// Why a download stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Network,
    /// The disk has no room for what is missing.
    Space,
    /// The folder of the models can't be written.
    Denied,
    Other,
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        cosmic_ext_log::error!(
            "download-failed",
            "The speech models could not be downloaded: {:?}",
            e.kind()
        );
        match e.kind() {
            io::ErrorKind::NotConnected => Failure::Network,
            io::ErrorKind::StorageFull => Failure::Space,
            io::ErrorKind::PermissionDenied => Failure::Denied,
            _ => Failure::Other,
        }
    }
}

/// Says so before the download begins, when the disk that holds `dir` has less than `need` bytes free.
fn room(dir: &Path, need: u64) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let disk = rustix::fs::statvfs(dir)?;
    if disk.f_bavail * disk.f_frsize < need {
        return Err(io::ErrorKind::StorageFull.into());
    }
    Ok(())
}

#[derive(Default)]
pub struct Download {
    /// Bytes so far, while it runs.
    pub bytes: Option<u64>,
    pub failed: Option<Failure>,
    /// What is there while none runs.
    pub have: u64,
    /// Asked to stop, and not yet stopped.
    pub canceling: bool,
    stop: Arc<AtomicBool>,
}

impl Download {
    /// `check`: files that are there may be damaged.
    pub fn start(&mut self, check: bool) -> Task<Message> {
        if self.bytes.is_some() {
            return Task::none();
        }
        (self.bytes, self.failed, self.canceling) = (Some(self.have), None, false);
        self.stop = Arc::default();
        let stop = self.stop.clone();
        cosmic::task::stream(cosmic::iced::stream::channel(
            8,
            move |mut to: cosmic::iced::futures::channel::mpsc::Sender<Message>| async move {
                use cosmic::iced::futures::SinkExt;
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                std::thread::spawn(move || {
                    let mut told = 0;
                    let files = folders().models;
                    let checked = if check {
                        download::remove_damaged(&files)
                    } else {
                        Ok(())
                    };
                    let checked = checked.and_then(|()| room(&files, download::total_bytes() - download::have(&files)));
                    let mut tell = |bytes| {
                        // A step the progress bar can show.
                        if bytes >= told + (4 << 20) {
                            told = bytes;
                            let _ = tx.send(Step::Bytes(bytes));
                        }
                        !stop.load(SeqCst)
                    };
                    let result = checked.and_then(|()| download::fetch(&files, &mut tell));
                    let _ = tx.send(match result {
                        Ok(()) => Step::Done,
                        // Canceled while it was still connecting, which only fails by running out of time.
                        Err(_) if stop.load(SeqCst) => Step::Canceled,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Step::Canceled,
                        Err(e) => Step::Failed(e.into()),
                    });
                });
                while let Some(step) = rx.recv().await {
                    if to.send(Message::Downloaded(step)).await.is_err() {
                        return;
                    }
                }
            },
        ))
    }
    pub fn cancel(&mut self) {
        self.stop.store(true, SeqCst);
        self.canceling = true;
    }
    /// Looks at what is on disk.
    pub fn look(&mut self) {
        self.have = download::have(&folders().models);
    }
    /// True once everything is there.
    pub fn step(&mut self, step: Step) -> bool {
        if !matches!(step, Step::Bytes(_)) {
            self.canceling = false;
            self.look();
        }
        match step {
            Step::Bytes(n) => self.bytes = Some(n),
            Step::Done => {
                self.bytes = None;
                return true;
            }
            Step::Canceled => self.bytes = None,
            Step::Failed(why) => (self.bytes, self.failed) = (None, Some(why)),
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_is_told_by_what_the_user_can_do() {
        let of = |kind| Failure::from(io::Error::new(kind, "why"));
        assert_eq!(of(io::ErrorKind::NotConnected), Failure::Network);
        assert_eq!(of(io::ErrorKind::StorageFull), Failure::Space);
        assert_eq!(of(io::ErrorKind::PermissionDenied), Failure::Denied);
        assert_eq!(of(io::ErrorKind::InvalidData), Failure::Other);
    }

    #[test]
    fn a_full_disk_is_seen_before_the_download() {
        let d = tempfile::tempdir().unwrap();
        assert!(room(d.path(), 1).is_ok());
        assert_eq!(room(d.path(), u64::MAX).unwrap_err().kind(), io::ErrorKind::StorageFull);
    }
}
