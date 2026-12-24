//! The download of the speech models from the window.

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
    Failed(String),
    Canceled,
}

#[derive(Default)]
pub struct Download {
    /// Bytes so far, while it runs.
    pub bytes: Option<u64>,
    pub failed: Option<String>,
    /// Some of it is there already.
    pub begun: bool,
    stop: Arc<AtomicBool>,
}

impl Download {
    /// `check`: files that are there may be damaged.
    pub fn start(&mut self, check: bool) -> Task<Message> {
        if self.bytes.is_some() {
            return Task::none();
        }
        (self.bytes, self.failed, self.begun) = (Some(0), None, true);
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
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Step::Canceled,
                        Err(e) => Step::Failed(e.to_string()),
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
    }
    /// True once everything is there.
    pub fn step(&mut self, step: Step) -> bool {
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
