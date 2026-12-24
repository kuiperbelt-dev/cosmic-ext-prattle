//! The process that holds the models (`listen`): records, writes live text while the user talks and the final text
//! afterwards. The service starts it for a dictation and ends it when it has been idle, which returns all of its memory.

use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use dictation_core::engine::{self, Engine};
use dictation_core::{log, pieces, spoken, words::Words};
use serde::{Deserialize, Serialize};
use transcribe_cpp::{RunOptions, StreamOptions};

use crate::config::{Config, folders};
use crate::ipc::{self, Trouble};
use crate::mic::{RATE, Recorder, level};

/// The recorder ends by itself when the key goes up. One that hangs is waited for no longer than this.
const RECORDER_ENDS: Duration = Duration::from_millis(300);
/// Shorter than this holds no word.
const TOO_SHORT: usize = RATE * 3 / 10;
/// More sound than this waiting means the live text cannot keep up.
const BEHIND: usize = RATE * 3 / 2;
/// The live model hears no more than this at a time, so a slow one keeps nobody waiting.
const MOUTHFUL: usize = RATE / 10;
/// New sound comes sooner than this.
const SOON: Duration = Duration::from_millis(20);
/// A place that starts by hearing everything again has this long to catch up.
const CATCH_UP: Duration = Duration::from_secs(6);
/// A microphone that sends exact silence for this long is not waking up: it is muted, or cuts out quiet sound.
const WAKES: usize = RATE;
/// Sound below this level is a pause.
const PAUSE: f32 = 0.4;
/// What stays of a recording in which nothing was said: the start of a word, perhaps.
const KEPT: usize = RATE * 2;
/// A muted microphone sends samples below this.
const SILENCE: f32 = 0.0005;

/// With nothing to do for this long, the process is not needed.
const KEEP: Duration = Duration::from_secs(30);

/// From the service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Order {
    /// Record and write until `Stop`.
    Listen(Config),
    Stop,
    /// Stop, and no text is wanted.
    Cancel,
    /// These are the settings. A computer whose GPUs were never tested gets that done.
    Prepare(Config),
}

enum Job {
    /// Listen until the first flag is set. The second: no text is wanted.
    Listen(Config, Arc<AtomicBool>, Arc<AtomicBool>),
    Prepare(Config),
}

/// To the service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Heard {
    /// Nothing to do for a while: the process can be ended.
    Idle,
    Gpu {
        name: Option<String>,
        testing: bool,
    },
    /// The microphone hears from here on.
    Hearing,
    Level(f32),
    /// What was said since the last piece, still changing.
    Live(String),
    /// Whole sentences that will not change any more. More is coming.
    Piece(String),
    /// The rest.
    Final(String),
    Trouble(Trouble),
}

/// `listen`: takes orders on stdin, which is a socket, and answers there.
pub fn work() -> io::Result<()> {
    // SAFETY: no other thread runs yet.
    unsafe { engine::prepare_env(&folders().cache) };
    transcribe_cpp::disable_logging();
    let orders = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let answers = orders.try_clone()?;
    let (jobs, work) = channel();
    std::thread::spawn(move || {
        let (mut stop, mut unwanted) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        for order in ipc::receive(orders) {
            let job = match order {
                Order::Listen(config) => {
                    (stop, unwanted) = Default::default();
                    Job::Listen(config, stop.clone(), unwanted.clone())
                }
                Order::Prepare(config) => Job::Prepare(config),
                Order::Stop => {
                    stop.store(true, SeqCst);
                    continue;
                }
                Order::Cancel => {
                    unwanted.store(true, SeqCst);
                    stop.store(true, SeqCst);
                    continue;
                }
            };
            let _ = jobs.send(job);
        }
        // The service is gone.
        std::process::exit(0)
    });
    run(work, |heard| drop(ipc::send(&answers, &heard)));
    Ok(())
}

fn run(jobs: Receiver<Job>, tell: impl Fn(Heard)) {
    let mut engine = Engine::new(folders());
    let mut words = None;
    let mut told = None;
    loop {
        // The engine tests a GPU and frees its memory in the pauses.
        let pause = if engine.restless() {
            Duration::from_millis(100)
        } else {
            KEEP.saturating_sub(engine.unused())
        };
        match jobs.recv_timeout(pause) {
            Ok(Job::Listen(config, stop, unwanted)) => {
                engine.set_cpu_only(!config.use_gpu);
                listen(&mut engine, &mut words, &config, &stop, &unwanted, &|h| {
                    if !unwanted.load(SeqCst) {
                        tell(h)
                    }
                });
                engine.done();
            }
            Ok(Job::Prepare(config)) => {
                engine.set_cpu_only(!config.use_gpu);
                engine.test_once();
            }
            Err(RecvTimeoutError::Timeout) if engine.restless() => engine.rest(),
            Err(RecvTimeoutError::Timeout) => {
                engine.done();
                tell(Heard::Idle)
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let now = (engine.gpu_name().map(str::to_string), engine.testing());
        if told.as_ref() != Some(&now) {
            told = Some(now.clone());
            tell(Heard::Gpu {
                name: now.0,
                testing: now.1,
            });
        }
    }
}

/// The recording in progress.
struct Ear<'a> {
    recorder: Recorder,
    stop: &'a Arc<AtomicBool>,
    began: Instant,
    stopped: Option<Instant>,
    /// The recorder has sent its last.
    ended: bool,
    /// Records from the microphone in the settings, not from the default one.
    chosen: bool,
    /// Sound arrives, and not the exact silence of a microphone that is waking up.
    hears: bool,
    /// What was recorded since the last piece.
    all: Vec<f32>,
    /// How many samples it has been quiet for.
    quiet: usize,
    /// With this many samples in `all`, the next look for a whole sentence may come.
    look_at: usize,
    /// A piece has been cut off.
    cut: bool,
}

impl<'a> Ear<'a> {
    fn open(microphone: &str, stop: &'a Arc<AtomicBool>) -> io::Result<Ear<'a>> {
        Ok(Ear {
            recorder: Recorder::start(microphone, stop.clone())?,
            stop,
            began: Instant::now(),
            stopped: None,
            ended: false,
            chosen: !microphone.is_empty(),
            hears: false,
            all: vec![],
            quiet: 0,
            look_at: 0,
            cut: false,
        })
    }
    /// Whether all sound is in: the key is up, or the recorder failed.
    fn over(&mut self) -> bool {
        if self.stopped.is_none() && self.stop.load(SeqCst) {
            self.stopped = Some(Instant::now())
        }
        self.ended || self.stopped.is_some_and(|t| t.elapsed() > RECORDER_ENDS)
    }
    /// Whether to look for whole sentences now.
    fn due(&self) -> bool {
        self.all.len() >= self.look_at && !self.stop.load(SeqCst) && pieces::due(self.all.len(), self.quiet)
    }
    /// Forgets the first `n` samples: they are written.
    fn cut_off(&mut self, n: usize) {
        self.all.drain(..n);
        (self.look_at, self.cut) = (0, true);
    }
    /// Adds the sound that has arrived since the last call to `all`. Waits this long for the first of it.
    fn take(&mut self, wait: Duration, tell: &impl Fn(Heard)) {
        let mut sound = match self.recorder.sound.recv_timeout(wait) {
            Ok(sound) => sound,
            Err(RecvTimeoutError::Timeout) => return,
            Err(RecvTimeoutError::Disconnected) => {
                self.ended = true;
                // The chosen microphone may be unplugged; the system has another one, perhaps.
                if self.chosen && self.all.is_empty() && !self.stop.load(SeqCst) {
                    self.chosen = false;
                    log("the chosen microphone does not record; using the default one");
                    if let Ok(r) = Recorder::start("", self.stop.clone()) {
                        (self.recorder, self.ended) = (r, false)
                    }
                }
                return;
            }
        };
        sound.extend(self.recorder.sound.try_iter().flatten());
        self.all.extend(&sound);
        if !self.hears && awake(&sound, self.all.len()) {
            self.hears = true;
            log(format!("hears after {} ms", self.began.elapsed().as_millis()));
            tell(Heard::Hearing);
        }
        let loud = level(&sound);
        self.quiet = if loud > PAUSE { 0 } else { self.quiet + sound.len() };
        tell(Heard::Level(loud));
    }
}

/// Whether the microphone hears, by the `sound` that came last and the number of samples so far.
fn awake(sound: &[f32], so_far: usize) -> bool {
    sound.iter().any(|s| *s != 0.0) || so_far >= WAKES
}

fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text as the user wants it: marks said aloud, and the words of the list. `more`: a finished sentence is before it.
fn polish(text: &str, more: bool, config: &Config, words: &mut Words) -> String {
    let text = if config.spoken_marks {
        spoken::punctuate(text)
    } else {
        text.to_string()
    };
    // "Period." said after a pause: the sentence before has its mark already.
    let text = if more {
        text.trim_start_matches(['.', ',', '?', '!', ' '])
    } else {
        &text
    };
    words.fix(text).0
}

/// Writes the sentences that are over with the accurate model and tells them. Returns what was said since, or none
/// when nothing was over yet.
fn piece(
    e: &mut Engine,
    ear: &mut Ear,
    words: &mut Words,
    config: &Config,
    tell: &impl Fn(Heard),
) -> Result<Option<String>, String> {
    let t = Instant::now();
    let said = e.second_pass(&ear.all)?;
    let long = ear.all.len();
    if !said.failed && said.words.is_empty() && ear.quiet > KEPT {
        ear.cut_off(long - KEPT);
        return Ok(Some(String::new()));
    }
    let Some(cut) = pieces::cut(&said.words, &ear.all, ear.quiet) else {
        ear.look_at = long + pieces::wait(t.elapsed());
        return Ok(None);
    };
    log(format!(
        "{:.1} of {:.1} s of sound are whole sentences, written in {} ms on {}",
        cut.at as f32 / RATE as f32,
        long as f32 / RATE as f32,
        t.elapsed().as_millis(),
        said.place
    ));
    let text = polish(&cut.text, ear.cut, config, words);
    ear.cut_off(cut.at);
    tell(Heard::Piece(text));
    Ok(Some(cut.rest))
}

fn listen(
    e: &mut Engine,
    words: &mut Option<Words>,
    config: &Config,
    stop: &Arc<AtomicBool>,
    unwanted: &AtomicBool,
    tell: &impl Fn(Heard),
) {
    let mut ear = match Ear::open(&config.microphone, stop) {
        Ok(r) => r,
        Err(err) => {
            log(format!("the recorder did not start: {err}"));
            return tell(Heard::Trouble(Trouble::NoMicrophone));
        }
    };
    e.wake();
    let words = words.get_or_insert_with(Words::new);
    words.set(&config.words);
    e.take_turn();
    let mut last = String::new();
    let mut on_cpu = false;
    // Runs again from the start on the CPU when the GPU fails or falls behind, or on the GPU when that comes back
    // while the CPU struggles.
    'place: while !ear.over() {
        let place = match e.place(on_cpu) {
            Some(Ok(p)) => p,
            Some(Err(why)) => {
                log(why);
                return tell(Heard::Trouble(Trouble::ModelsFailed));
            }
            None => {
                ear.take(SOON, tell);
                continue;
            }
        };
        let (mut caught_up, mut turn, mut slow) = (ear.all.is_empty(), Instant::now(), false);
        let trouble: String = 'run: {
            let mut session = match place.live.session() {
                Ok(s) => s,
                Err(x) => break 'run x.to_string(),
            };
            let mut stream = match session.stream(&RunOptions::default(), &StreamOptions::default()) {
                Ok(s) => s,
                Err(x) => break 'run x.to_string(),
            };
            // Without a silent lead-in the model misses words that start right away.
            if let Err(x) = stream.feed(&[0.0; RATE / 2]) {
                break 'run x.to_string();
            }
            // How much of `all` the live model has heard. It starts with what was said while the models loaded, or what
            // an earlier place has heard.
            let mut fed = 0;
            while !ear.over() {
                let queued = ear.all.len() - fed;
                ear.take(if queued > 0 { Duration::ZERO } else { SOON }, tell);
                // The second pass has the say once the key is up, so the live model's backlog is dropped.
                if stop.load(SeqCst) {
                    continue;
                }
                // Comes before the live text, which starts afresh after a piece and so is never far behind.
                if ear.due() {
                    match piece(e, &mut ear, words, config, tell) {
                        Ok(None) => (caught_up, turn) = (false, Instant::now()),
                        Ok(Some(rest)) => {
                            last = rest;
                            tell(Heard::Live(words.fix(&last).0));
                            continue 'place;
                        }
                        Err(why) => {
                            log(why);
                            return tell(Heard::Trouble(Trouble::ModelsFailed));
                        }
                    }
                }
                let queued = ear.all.len() - fed;
                caught_up |= queued < RATE / 2;
                if queued > BEHIND
                    && (caught_up || turn.elapsed() > CATCH_UP)
                    && (place.gpu || !on_cpu && e.check_gpu())
                {
                    slow = true;
                    break 'run format!("live text fell {:.1} s behind", queued as f32 / RATE as f32);
                }
                if queued == 0 {
                    continue;
                }
                let next = &ear.all[fed..][..queued.min(MOUTHFUL)];
                if let Err(x) = stream.feed(next) {
                    break 'run x.to_string();
                }
                fed += next.len();
                let text = tidy(&stream.text().display());
                // While it hears old sound again, the text on screen knows more.
                if text != last && (caught_up || text.len() > last.len()) {
                    last = text;
                    tell(Heard::Live(words.fix(&last).0));
                }
            }
            break 'place;
        };
        if on_cpu {
            log(format!("live text failed: {trouble}"));
            break;
        }
        if place.gpu {
            on_cpu = true;
            // Slow live text says little about the second pass, which has its own deadline.
            if slow {
                log(format!("live text moves to the CPU: {trouble}"))
            } else {
                e.drop_gpu(&trouble)
            }
        } else if e.check_gpu() {
            log(format!("live text moves to the GPU: {trouble}"));
        } else {
            on_cpu = true;
        }
    }
    // Without live text, the sound is still taken in until the key goes up.
    while !ear.over() {
        ear.take(SOON, tell);
        if ear.due()
            && let Err(why) = piece(e, &mut ear, words, config, tell)
        {
            log(why);
            return tell(Heard::Trouble(Trouble::ModelsFailed));
        }
    }
    let Ear {
        recorder,
        ended,
        all,
        cut,
        ..
    } = ear;
    drop(recorder);
    if unwanted.load(SeqCst) {
        return;
    }
    if ended && !stop.load(SeqCst) && !cut && all.len() < TOO_SHORT {
        log("the recorder ended by itself");
        return tell(Heard::Trouble(Trouble::NoMicrophone));
    }
    if all.len() < TOO_SHORT {
        return tell(Heard::Final(String::new()));
    }
    if !cut && all.len() > RATE && all.iter().all(|s| s.abs() < SILENCE) {
        return tell(Heard::Trouble(Trouble::Silent));
    }
    let t = Instant::now();
    let said = match e.second_pass(&all) {
        Ok(done) => done,
        Err(why) => {
            log(why);
            return tell(Heard::Trouble(Trouble::ModelsFailed));
        }
    };
    log(format!(
        "{:.1} s of sound, final text in {} ms on {}",
        all.len() as f32 / RATE as f32,
        t.elapsed().as_millis(),
        said.place
    ));
    let text = if said.text.is_empty() { last } else { said.text };
    tell(Heard::Final(polish(&text, cut, config, words)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waking_microphone_does_not_hear_yet() {
        let zeros = [0.0; 480];
        assert!(!awake(&zeros, 480), "just opened");
        assert!(!awake(&zeros, 9600), "0.6 s of nothing");
        assert!(awake(&[0.0, 0.0001], 9602), "the hiss of an open microphone");
        assert!(awake(&zeros, 16_000), "a whole second: muted, not waking");
    }
}
