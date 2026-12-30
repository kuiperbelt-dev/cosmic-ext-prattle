//! The second pass may run in two places at once: the CPU joins a GPU that is late or fails.

use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// Stops a run. Calling it when the run has ended does nothing.
pub type Stop = Box<dyn Fn()>;

/// What a run sends when it ends: whether it ran on the GPU, and what it wrote.
pub type Ran<T> = (bool, Result<T, String>);

pub struct Raced<T> {
    /// The first text, or why there is none.
    pub answer: Result<T, String>,
    /// The answer is the GPU's.
    pub by_gpu: bool,
    /// The GPU failed, which is why the CPU ran.
    pub gpu_failed: Option<String>,
}

/// Runs on the GPU if `gpu`, and on the CPU beside it when that one takes longer than `deadline` or fails. The first
/// text wins and the other run is stopped, so that it does not keep the processor busy. `start` begins a run on the GPU (true) or the CPU (false).
pub fn first_answer<T>(gpu: bool, deadline: Duration, mut start: impl FnMut(bool, Sender<Ran<T>>) -> Stop) -> Raced<T> {
    let (tx, rx) = channel();
    let first = start(gpu, tx.clone());
    let mut waiting_cpu = !gpu;
    let mut beside: Option<Stop> = None;
    let mut gpu_failed = None;
    let done = |answer, by_gpu, gpu_failed| Raced {
        answer,
        by_gpu,
        gpu_failed,
    };
    loop {
        let got = if waiting_cpu {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(deadline)
        };
        match got {
            Ok((by_gpu, Ok(text))) => {
                if !by_gpu && gpu {
                    first();
                } else if let Some(cpu) = beside {
                    cpu();
                }
                return done(Ok(text), by_gpu, gpu_failed);
            }
            Ok((true, Err(_))) if waiting_cpu => {
                cosmic_ext_log::debug!(
                    "gpu-late-error",
                    "The graphics card failed after the processor was started"
                )
            }
            Ok((true, Err(e))) => {
                gpu_failed = Some(e);
                beside = Some(start(false, tx.clone()));
                waiting_cpu = true
            }
            Ok((false, Err(e))) => return done(Err(format!("CPU failed: {e}")), false, gpu_failed),
            Err(_) if waiting_cpu => return done(Err("nothing answered".into()), false, gpu_failed),
            Err(_) => {
                cosmic_ext_log::debug!("gpu-late", "The graphics card is late, starting the processor too");
                beside = Some(start(false, tx.clone()));
                waiting_cpu = true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Long enough never to pass by chance.
    const PATIENT: Duration = Duration::from_secs(60);
    const HASTY: Duration = Duration::from_millis(20);

    /// What happened to the runs, in order.
    type Seen = Rc<RefCell<Vec<&'static str>>>;

    fn stop(seen: &Seen, gpu: bool) -> Stop {
        let seen = seen.clone();
        Box::new(move || seen.borrow_mut().push(if gpu { "stop GPU" } else { "stop CPU" }))
    }

    /// Races runs that end as `ends` says when a run starts.
    fn race(
        deadline: Duration,
        mut ends: impl FnMut(bool) -> Vec<Ran<&'static str>>,
    ) -> (Raced<&'static str>, Vec<&'static str>) {
        let seen = Seen::default();
        let mut open = vec![];
        let raced = first_answer(true, deadline, |gpu, tx| {
            seen.borrow_mut().push(if gpu { "start GPU" } else { "start CPU" });
            for end in ends(gpu) {
                tx.send(end).unwrap();
            }
            open.push(tx);
            stop(&seen, gpu)
        });
        let seen = seen.borrow().clone();
        (raced, seen)
    }

    #[test]
    fn a_gpu_in_time_runs_alone() {
        let (r, seen) = race(PATIENT, |_| vec![(true, Ok("gpu"))]);
        assert_eq!((r.answer, r.by_gpu), (Ok("gpu"), true));
        assert_eq!(seen, ["start GPU"]);
    }

    #[test]
    fn a_late_gpu_that_still_wins_stops_the_cpu() {
        let (r, seen) = race(HASTY, |gpu| if gpu { vec![] } else { vec![(true, Ok("gpu"))] });
        assert_eq!((r.answer, r.by_gpu), (Ok("gpu"), true));
        assert_eq!(seen, ["start GPU", "start CPU", "stop CPU"]);
    }

    #[test]
    fn a_cpu_that_overtakes_stops_the_gpu() {
        let (r, seen) = race(HASTY, |gpu| if gpu { vec![] } else { vec![(false, Ok("cpu"))] });
        assert_eq!((r.answer, r.by_gpu), (Ok("cpu"), false));
        assert_eq!(seen, ["start GPU", "start CPU", "stop GPU"]);
    }

    #[test]
    fn a_failed_gpu_leaves_it_to_the_cpu() {
        let (r, seen) = race(PATIENT, |gpu| {
            if gpu {
                vec![(true, Err("lost".into()))]
            } else {
                vec![(false, Ok("cpu"))]
            }
        });
        assert_eq!((r.answer, r.gpu_failed), (Ok("cpu"), Some("lost".into())));
        assert_eq!(seen[..2], ["start GPU", "start CPU"]);
    }
}
