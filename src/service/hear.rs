//! The process that holds the models (`listen`): records, writes live text while the user talks and the final text
//! afterwards. The service starts it for a dictation and ends it when it has been idle, which returns all of its memory.

use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use dictation_core::engine::{self, Engine, Said};
use dictation_core::{pieces, spoken, words::Words};
use serde::{Deserialize, Serialize};

use crate::config::{Config, folders};
use crate::ipc::{self, Trouble};
use crate::mic::{RATE, Recorder, level};
use crate::service::models::{Models, Voice};

/// The recorder ends by itself when the key goes up. One that hangs is waited for no longer than this.
const RECORDER_ENDS: Duration = Duration::from_millis(300);
/// Shorter than this holds no word.
const TOO_SHORT: usize = RATE * 3 / 10;
/// More sound than this waiting means the live text cannot keep up.
const BEHIND: usize = RATE * 3 / 2;
/// What a live model that leaves old sound out still has to hear.
const NEWEST: usize = RATE / 2;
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
/// Silence this long from the start, and the user is told at once.
const DEAF: usize = RATE * 2;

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
    /// Nothing but silence has come for a while, or sound has come after that.
    Muted(bool),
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
    /// Something other than silence has come.
    sounded: bool,
    /// The user has been told that nothing does.
    muted: bool,
}

impl<'a> Ear<'a> {
    fn open(e: &mut impl Models, microphone: &str, stop: &'a Arc<AtomicBool>) -> io::Result<Ear<'a>> {
        Ok(Ear {
            recorder: e.record(microphone, stop.clone())?,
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
            sounded: false,
            muted: false,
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
                    cosmic_ext_log::warning!(
                        "microphone-fallback",
                        "The chosen microphone does not record; using the default one"
                    );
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
            cosmic_ext_log::debug!("hearing", "Hears after {} ms", self.began.elapsed().as_millis());
            tell(Heard::Hearing);
        }
        self.sounded |= sound.iter().any(|s| s.abs() >= SILENCE);
        let muted = !self.sounded && self.all.len() >= DEAF;
        if muted != self.muted {
            self.muted = muted;
            tell(Heard::Muted(muted));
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

/// What live text does about the sound it has not heard yet.
#[derive(Debug, PartialEq)]
enum Lag {
    /// Hears it all.
    Hear,
    /// Goes to the other place.
    Move,
    /// Leaves the old sound out. The live text is a preview; the accurate model hears everything.
    Skip,
}

/// Live text leaves the GPU when that fails, or when it is behind and the processor has idle cores: a busy processor is
/// slower still, and hears the sound since the last piece again. `queued`: samples not heard. `settled`: the live model
/// had caught up, or had long enough to. `gpu_came`: it runs on the processor for want of a GPU, and one is there now.
fn lag(queued: usize, settled: bool, on_gpu: bool, gpu_came: impl FnOnce() -> bool, spare: bool) -> Lag {
    if queued <= BEHIND || !settled {
        Lag::Hear
    } else if on_gpu {
        if spare { Lag::Move } else { Lag::Skip }
    } else if gpu_came() {
        Lag::Move
    } else {
        Lag::Hear
    }
}

/// Why the live model stopped hearing.
enum After {
    /// The dictation is over, or cannot go on.
    Ended,
    /// The GPU gets another try, with a live model that starts afresh.
    Afresh,
    Behind(String),
    Failed(String),
}

/// A look for whole sentences, on a thread of its own so that the live text goes on meanwhile.
struct Writing<W> {
    /// What the model wrote, and the sound it was given.
    done: Receiver<(W, Vec<f32>)>,
    stop: Box<dyn Fn()>,
    began: Instant,
    /// How long that sound had been quiet.
    quiet: usize,
    /// How much sound it was given,
    end: usize,
    /// and how many words the live model had written when it got that far.
    mark: Option<usize>,
}

/// What a piece leaves behind.
struct Landed {
    /// What was said since, as the accurate model heard it,
    rest: String,
    /// and all that it heard.
    written: String,
    /// Where the sound was cut, and how much of it the model had.
    at: usize,
    end: usize,
    mark: Option<usize>,
}

/// The live text on screen: the accurate model's text of what it heard after the last piece, then what the live model
/// has written since it got as far as that. The live model runs on across pieces: starting it again would have it hear
/// the rest a second time, which takes long on a busy computer.
struct View {
    head: String,
    written: String,
    /// The live model's words that are done with. None while it has not got as far as the piece.
    skip: Option<usize>,
    /// How much of the sound it has to hear to get there.
    until: usize,
}

impl View {
    fn new() -> View {
        View {
            head: String::new(),
            written: String::new(),
            skip: Some(0),
            until: 0,
        }
    }
    fn after(piece: Landed) -> View {
        View {
            head: piece.rest,
            written: piece.written,
            skip: piece.mark,
            until: piece.end - piece.at,
        }
    }
    /// The live model has got through `fed` samples and written `heard`.
    fn reach(&mut self, fed: usize, heard: &str) {
        if self.skip.is_none() && fed >= self.until {
            self.skip = Some(count(heard));
        }
    }
    fn text(&mut self, fed: usize, heard: &str) -> String {
        self.reach(fed, heard);
        match self.skip {
            Some(n) => since(&self.head, &self.written, heard, n),
            None => self.head.clone(),
        }
    }
}

fn count(text: &str) -> usize {
    text.split_whitespace().count()
}

impl<W: Send + 'static> Writing<W> {
    /// `mark`: the words of a live model that has heard all the sound so far.
    fn begin<M: Models<Written = W>>(e: &mut M, ear: &Ear, mark: Option<usize>) -> Result<Writing<W>, String> {
        let job = e.job()?;
        let (tx, done) = channel();
        let (run, sound) = (job.run, ear.all.clone());
        std::thread::spawn(move || tx.send((run(&sound), sound)));
        Ok(Writing {
            done,
            stop: job.stop,
            began: Instant::now(),
            quiet: ear.quiet,
            end: ear.all.len(),
            mark,
        })
    }

    /// The live model has got through `fed` samples and written `heard`.
    fn reach(&mut self, fed: usize, heard: &str) {
        if self.mark.is_none() && fed >= self.end {
            self.mark = Some(count(heard));
        }
    }

    /// Tells the sentences that are over and cuts their sound off. None when nothing was over yet.
    fn end<M: Models<Written = W>>(
        self,
        (written, sound): (W, Vec<f32>),
        e: &mut M,
        ear: &mut Ear,
        words: &mut Words,
        config: &Config,
        tell: &impl Fn(Heard),
    ) -> Option<Landed> {
        let said = e.settle(written);
        let long = sound.len();
        let landed = |rest, written, at| Landed {
            rest,
            written,
            at,
            end: long,
            mark: self.mark,
        };
        if !said.failed && said.words.is_empty() && self.quiet > KEPT {
            ear.cut_off(long - KEPT);
            return Some(landed(String::new(), String::new(), long - KEPT));
        }
        let Some(cut) = pieces::cut(&said.words, &sound, self.quiet) else {
            ear.look_at = long + pieces::wait(self.began.elapsed());
            return None;
        };
        cosmic_ext_log::debug!(
            "piece-written",
            "{:.1} of {:.1} s of sound are whole sentences, written in {} ms on {}",
            cut.at as f32 / RATE as f32,
            long as f32 / RATE as f32,
            self.began.elapsed().as_millis(),
            said.place
        );
        let text = polish(&cut.text, ear.cut, config, words);
        ear.cut_off(cut.at);
        tell(Heard::Piece(text));
        Some(landed(cut.rest, said.text, cut.at))
    }
}

/// The live text once a piece is in: `rest`, which the accurate model heard after it, and what the live text has added
/// to its first `before` words since the piece was begun. The live model runs a little behind, so the first of those may
/// repeat the end of `written`, all that the accurate model heard.
fn since(rest: &str, written: &str, live: &str, before: usize) -> String {
    let plain = |w: &str| -> String {
        w.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let written: Vec<String> = written.split_whitespace().map(plain).collect();
    let new: Vec<&str> = live.split_whitespace().skip(before).collect();
    let twice = (1..=new.len().min(written.len())).rev().find(|n| {
        written[written.len() - n..]
            .iter()
            .eq(new[..*n].iter().map(|w| plain(w)).collect::<Vec<_>>().iter())
    });
    let new = &new[twice.unwrap_or(0)..];
    tidy(&format!("{rest} {}", new.join(" ")))
}

/// The accurate model's text of `sound`.
fn write(e: &mut impl Models, sound: &[f32]) -> Result<Said, String> {
    let written = (e.job()?.run)(sound);
    Ok(e.settle(written))
}

fn listen<M: Models>(
    e: &mut M,
    words: &mut Option<Words>,
    config: &Config,
    stop: &Arc<AtomicBool>,
    unwanted: &AtomicBool,
    tell: &impl Fn(Heard),
) {
    let mut ear = match Ear::open(e, &config.microphone, stop) {
        Ok(r) => r,
        Err(err) => {
            cosmic_ext_log::error!("recorder-failed", "The recorder did not start: {:?}", err.kind());
            return tell(Heard::Trouble(Trouble::NoMicrophone));
        }
    };
    e.wake();
    let mut processor = e.processor();
    let words = words.get_or_insert_with(Words::new);
    words.set(&config.words, &config.heard_as);
    let mut last = String::new();
    let mut on_cpu = false;
    // The GPU was slow, not broken: it gets the live text again after a piece. Each time it is slow again, it waits
    // for twice as many pieces.
    let (mut slowed, mut patience, mut wait) = (false, 0, 0);
    let mut writing: Option<Writing<M::Written>> = None;
    // Runs again from the start on the CPU when the GPU fails or falls behind, or on the GPU when that comes back
    // while the CPU struggles.
    while !ear.over() {
        let place = match e.place(on_cpu) {
            Some(Ok(p)) => p,
            Some(Err(_)) => {
                cosmic_ext_log::error!("models-failed", "The speech models failed");
                return tell(Heard::Trouble(Trouble::ModelsFailed));
            }
            None => {
                ear.take(SOON, tell);
                continue;
            }
        };
        let (mut caught_up, turn) = (ear.all.is_empty(), Instant::now());
        if let Some(w) = &mut writing {
            w.mark = None;
        }
        let after = place.live(|live| {
            // Without a silent lead-in the model misses words that start right away.
            if let Err(x) = live.feed(&[0.0; RATE / 2]) {
                return After::Failed(x);
            }
            // How much of `all` the live model has heard. It starts with what was said while the models loaded, or what
            // an earlier place has heard.
            let mut fed = 0;
            let (mut view, mut heard) = (View::new(), String::new());
            let mut left_out = 0;
            while !ear.over() {
                let spare = processor();
                let queued = ear.all.len() - fed;
                ear.take(if queued > 0 { Duration::ZERO } else { SOON }, tell);
                // The second pass has the say once the key is up, so the live model's backlog is dropped.
                if stop.load(SeqCst) {
                    continue;
                }
                if ear.due() && writing.is_none() {
                    let mark = (fed >= ear.all.len()).then(|| count(&heard));
                    match Writing::begin(e, &ear, mark) {
                        Ok(w) => writing = Some(w),
                        Err(_) => {
                            cosmic_ext_log::error!("models-failed", "The speech models failed");
                            tell(Heard::Trouble(Trouble::ModelsFailed));
                            return After::Ended;
                        }
                    }
                }
                if let Some(done) = writing.as_ref().and_then(|w| w.done.try_recv().ok())
                    && let Some(w) = writing.take()
                    && let Some(piece) = w.end(done, e, &mut ear, words, config, tell)
                {
                    // Sound that was written before the live model came to it is left out.
                    fed = fed.saturating_sub(piece.at);
                    view = View::after(piece);
                    last = view.text(fed, &heard);
                    tell(Heard::Live(words.fix(&last).0));
                    if slowed {
                        wait -= 1;
                        if wait == 0 {
                            return After::Afresh;
                        }
                    }
                }
                let queued = ear.all.len() - fed;
                caught_up |= queued < RATE / 2;
                let settled = caught_up || turn.elapsed() > CATCH_UP;
                match lag(queued, settled, place.gpu(), || !on_cpu && e.check_gpu(), spare) {
                    Lag::Hear => {}
                    Lag::Move => {
                        return After::Behind(format!("live text fell {:.1} s behind", queued as f32 / RATE as f32));
                    }
                    Lag::Skip => {
                        left_out += queued - NEWEST;
                        fed = ear.all.len() - NEWEST;
                        view.reach(fed, &heard);
                        if let Some(w) = &mut writing {
                            w.reach(fed, &heard);
                        }
                    }
                }
                let queued = ear.all.len() - fed;
                if queued == 0 {
                    continue;
                }
                let next = &ear.all[fed..][..queued.min(MOUTHFUL)];
                if let Err(x) = live.feed(next) {
                    return After::Failed(x);
                }
                fed += next.len();
                heard = tidy(&live.text());
                if let Some(w) = &mut writing {
                    w.reach(fed, &heard);
                }
                let text = view.text(fed, &heard);
                // While it hears old sound again, the text on screen knows more.
                if text != last && (caught_up || text.len() > last.len()) {
                    last = text;
                    tell(Heard::Live(words.fix(&last).0));
                }
            }
            if left_out > 0 {
                cosmic_ext_log::debug!(
                    "live-text-skipped",
                    "Live text left {:.1} s of sound out to keep up",
                    left_out as f32 / RATE as f32
                );
            }
            After::Ended
        });
        let (trouble, slow) = match after {
            Ok(After::Ended) => break,
            Ok(After::Afresh) => {
                (slowed, on_cpu) = (false, false);
                continue;
            }
            Ok(After::Behind(why)) => (why, true),
            Ok(After::Failed(why)) | Err(why) => (why, false),
        };
        if on_cpu {
            cosmic_ext_log::warning!("live-text-failed", "Live text failed");
            break;
        }
        if place.gpu() {
            on_cpu = true;
            // Slow live text says little about the second pass, which has its own deadline.
            if slow {
                patience = (patience * 2).max(1);
                (slowed, wait) = (true, patience);
                cosmic_ext_log::debug!("live-text-moved", "Live text moves to the processor: {trouble}")
            } else {
                e.drop_gpu("live text failed")
            }
        } else if e.check_gpu() {
            cosmic_ext_log::debug!("live-text-moved", "Live text moves to the graphics card");
        } else {
            on_cpu = true;
        }
    }
    // Without live text, the sound is still taken in until the key goes up.
    while !ear.over() {
        ear.take(SOON, tell);
        if ear.due() && writing.is_none() {
            match Writing::begin(e, &ear, None) {
                Ok(w) => writing = Some(w),
                Err(_) => {
                    cosmic_ext_log::error!("models-failed", "The speech models failed");
                    return tell(Heard::Trouble(Trouble::ModelsFailed));
                }
            }
        }
        if let Some(done) = writing.as_ref().and_then(|w| w.done.try_recv().ok())
            && let Some(w) = writing.take()
        {
            w.end(done, e, &mut ear, words, config, tell);
        }
    }
    // A piece still being written goes in before the rest. One that is not wanted is not waited for.
    if let Some(w) = writing.take() {
        loop {
            if unwanted.load(SeqCst) {
                (w.stop)();
                break;
            }
            match w.done.recv_timeout(SOON) {
                Ok(done) => {
                    w.end(done, e, &mut ear, words, config, tell);
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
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
        cosmic_ext_log::error!("recorder-ended", "The recorder ended by itself");
        return tell(Heard::Trouble(Trouble::NoMicrophone));
    }
    if all.len() < TOO_SHORT {
        return tell(Heard::Final(String::new()));
    }
    if !cut && all.len() > RATE && all.iter().all(|s| s.abs() < SILENCE) {
        return tell(Heard::Trouble(Trouble::Silent));
    }
    let t = Instant::now();
    let said = match write(e, &all) {
        Ok(done) => done,
        Err(_) => {
            cosmic_ext_log::error!("models-failed", "The speech models failed");
            return tell(Heard::Trouble(Trouble::ModelsFailed));
        }
    };
    cosmic_ext_log::debug!(
        "final-text",
        "{:.1} s of sound, final text in {} ms on {}",
        all.len() as f32 / RATE as f32,
        t.elapsed().as_millis(),
        said.place
    );
    let text = if said.text.is_empty() { last } else { said.text };
    tell(Heard::Final(polish(&text, cut, config, words)));
}

#[cfg(test)]
#[path = "hear_tests.rs"]
mod tests;
