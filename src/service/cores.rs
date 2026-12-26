//! Whether the processor has cores to spare, by /proc/stat.

use std::time::{Duration, Instant};

/// The processor is looked at no more often than this, and an answer speaks of about this long.
const EVERY: Duration = Duration::from_secs(1);

/// Asked again and again: whether cores stood idle lately. No until it has watched for a while, and when it cannot tell.
pub fn spare() -> Box<dyn FnMut() -> bool> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let (mut last, mut answer) = (None::<(Instant, Times)>, false);
    Box::new(move || {
        if last.is_none_or(|(at, _)| at.elapsed() >= EVERY) {
            let now = std::fs::read_to_string("/proc/stat").ok().and_then(|s| times(&s));
            answer = matches!((last, now), (Some((_, then)), Some(now)) if enough(then, now, cores));
            last = now.map(|t| (Instant::now(), t));
        }
        answer
    })
}

/// Processor time since the start, of all cores together.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Times {
    idle: u64,
    all: u64,
}

/// The first line of /proc/stat: user, nice, system, idle, iowait, irq, softirq, steal, and guest time, which the first
/// two hold already.
fn times(stat: &str) -> Option<Times> {
    let mut fields = stat.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let t: Vec<u64> = fields.take(8).map(str::parse).collect::<Result<_, _>>().ok()?;
    (t.len() == 8).then(|| Times {
        idle: t[3] + t[4],
        all: t.iter().sum(),
    })
}

/// Whether a quarter of the cores, and two at least, stood idle between the two looks.
fn enough(then: Times, now: Times, cores: usize) -> bool {
    let all = now.all.saturating_sub(then.all);
    let idle = now.idle.saturating_sub(then.idle);
    all > 0 && idle as f64 / all as f64 * cores as f64 >= (cores as f64 / 4.0).max(2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_and_waiting_time_count_as_idle_and_guest_time_only_once() {
        let stat = "cpu  10 2 3 40 5 6 7 8 9 1\ncpu0 1 1 1 1 1 1 1 1 1 1\n";
        assert_eq!(times(stat), Some(Times { idle: 45, all: 81 }));
        assert_eq!(times("intr 1 2 3"), None);
        assert_eq!(times("cpu  1 2 3"), None);
    }

    #[test]
    fn a_quarter_of_the_cores_idle_is_enough() {
        let then = Times { idle: 100, all: 1000 };
        let after = |idle: u64| Times {
            idle: 100 + idle,
            all: 4200,
        };
        // Of 32 cores, 8 are a quarter: 800 of 3200.
        assert!(enough(then, after(800), 32));
        assert!(!enough(then, after(799), 32));
        // Of 4 cores, two have to be idle.
        assert!(enough(then, after(1600), 4));
        assert!(!enough(then, after(1599), 4));
        assert!(!enough(then, then, 32), "no time has passed");
    }
}
