//! The process that holds the speech models, seen from the service: it runs only around dictations.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use super::hear::Order;
use super::input::{In, Inbox};
use crate::ipc;

pub struct Worker {
    inbox: Inbox,
    running: Option<Running>,
    /// Tells the news of this process from late news of an earlier one.
    pub number: u32,
}

struct Running {
    orders: UnixStream,
    child: Arc<Mutex<Child>>,
}

fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(|e| e.into_inner())
}

impl Worker {
    pub fn new(inbox: Inbox) -> Worker {
        Worker {
            inbox,
            running: None,
            number: 0,
        }
    }
    pub fn runs(&self) -> bool {
        self.running.is_some()
    }
    /// Starts the process if it is not there.
    pub fn send(&mut self, order: &Order) -> io::Result<()> {
        if self.running.is_none() {
            self.running = Some(self.start()?)
        }
        self.running.as_ref().map_or(Ok(()), |r| ipc::send(&r.orders, order))
    }
    fn start(&mut self) -> io::Result<Running> {
        let (orders, theirs) = UnixStream::pair()?;
        let answers = orders.try_clone()?;
        let child = Command::new(std::env::current_exe()?)
            .arg("listen")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .spawn()?;
        let child = Arc::new(Mutex::new(child));
        self.number += 1;
        let (inbox, number, ended) = (self.inbox.clone(), self.number, child.clone());
        std::thread::spawn(move || {
            for heard in ipc::receive(answers) {
                inbox.put(In::Heard(number, heard))
            }
            let _ = lock(&ended).wait();
            inbox.put(In::WorkerEnded(number))
        });
        Ok(Running { orders, child })
    }
    /// Ends the process at once: it has nothing to save, and a driver that hangs would not let it end by itself.
    pub fn end(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = lock(&r.child).kill();
        }
    }
}
