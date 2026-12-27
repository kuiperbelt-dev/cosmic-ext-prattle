use super::*;
use dictation_core::words::Words;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Sender, channel};

use crate::service::models::{Job, Live};

#[test]
fn a_waking_microphone_does_not_hear_yet() {
    let zeros = [0.0; 480];
    assert!(!awake(&zeros, 480), "just opened");
    assert!(!awake(&zeros, 9600), "0.6 s of nothing");
    assert!(awake(&[0.0, 0.0001], 9602), "the hiss of an open microphone");
    assert!(awake(&zeros, 16_000), "a whole second: muted, not waking");
}

#[test]
fn a_muted_microphone_is_told_of_after_two_seconds_and_taken_back_when_it_sounds() {
    let (send, sound) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let mut fake = Fake {
        seen: Arc::default(),
        sound: Some(sound),
        writes: Duration::ZERO,
        slow_once: Duration::ZERO,
        gpu_step: Duration::ZERO,
        has_gpu: false,
        spare: false,
    };
    let mut ear = Ear::open(&mut fake, "", &stop).unwrap();
    let told = Mutex::new(vec![]);
    let tell = |h| {
        if let Heard::Muted(m) = h {
            told.lock().unwrap().push(m);
        }
    };
    let mut hear = |seconds: f32, level: f32| {
        send.send(vec![level; (RATE as f32 * seconds) as usize]).unwrap();
        ear.take(Duration::from_secs(1), &tell);
        std::mem::take(&mut *told.lock().unwrap())
    };
    assert_eq!(hear(1.9, 0.0), Vec::<bool>::new());
    assert_eq!(hear(0.2, 0.0), [true]);
    assert_eq!(hear(1.0, 0.0), Vec::<bool>::new(), "said once");
    assert_eq!(hear(0.1, 0.01), [false]);
    assert_eq!(hear(5.0, 0.0), Vec::<bool>::new(), "a pause is not a muted microphone");
}

// Made-up speech: word k is the k-th second, 0.4 s of sound whose loudness says k, then silence. Every fourth word
// ends a sentence.

const STEP: f32 = 0.002;

fn word(k: usize) -> String {
    format!("w{k}{}", if k % 4 == 3 { "." } else { "" })
}

fn second(k: usize) -> Vec<f32> {
    let mut s = vec![0.0; RATE];
    s[..RATE * 2 / 5].fill(0.2 + k as f32 * STEP);
    s
}

/// The words in `sound` and where each starts.
fn heard(sound: &[f32]) -> Vec<pieces::Word> {
    let mut words: Vec<pieces::Word> = vec![];
    let mut silent = true;
    for (from, x) in sound.iter().enumerate() {
        if silent && *x != 0.0 {
            let k = ((x - 0.2) / STEP).round() as usize;
            words.push(pieces::Word { text: word(k), from });
        }
        silent = *x == 0.0;
    }
    words
}

/// What the models saw and were asked.
#[derive(Default)]
struct Seen {
    /// The accurate model is at work.
    writing: AtomicBool,
    /// Live texts that came while it was.
    meanwhile: AtomicUsize,
    stopped: AtomicBool,
    /// Where each live model ran.
    on_gpu: Mutex<Vec<bool>>,
    asked_cpu: Mutex<Vec<bool>>,
}

#[derive(Clone)]
struct FakeVoice {
    gpu: bool,
    /// What each step of the live model takes.
    step: Duration,
}

#[derive(Default)]
struct FakeLive {
    words: Vec<String>,
    /// The last sample was sound.
    sounding: bool,
    step: Duration,
}

impl Live for FakeLive {
    fn feed(&mut self, sound: &[f32]) -> Result<(), String> {
        std::thread::sleep(self.step);
        for x in sound {
            if !self.sounding && *x != 0.0 {
                self.words.push(word(((x - 0.2) / STEP).round() as usize));
            }
            self.sounding = *x != 0.0;
        }
        Ok(())
    }
    fn text(&mut self) -> String {
        self.words.join(" ")
    }
}

impl Voice for FakeVoice {
    fn gpu(&self) -> bool {
        self.gpu
    }
    fn live<R>(&self, with: impl FnOnce(&mut dyn Live) -> R) -> Result<R, String> {
        Ok(with(&mut FakeLive {
            step: self.step,
            ..FakeLive::default()
        }))
    }
}

struct Fake {
    seen: Arc<Seen>,
    sound: Option<Receiver<Vec<f32>>>,
    /// What the accurate model takes.
    writes: Duration,
    /// The first live model on the GPU is this slow.
    slow_once: Duration,
    /// Every live model on the GPU is at least this slow.
    gpu_step: Duration,
    /// Without one the live model never moves, however far behind it is.
    has_gpu: bool,
    /// The processor has idle cores.
    spare: bool,
}

impl Models for Fake {
    type Voice = FakeVoice;
    type Written = Vec<pieces::Word>;
    fn record(&mut self, _: &str, _: Arc<AtomicBool>) -> io::Result<Recorder> {
        Recorder::fed(self.sound.take().unwrap())
    }
    fn processor(&mut self) -> Box<dyn FnMut() -> bool> {
        let spare = self.spare;
        Box::new(move || spare)
    }
    fn wake(&mut self) {}
    fn place(&mut self, on_cpu: bool) -> Option<Result<FakeVoice, String>> {
        self.seen.asked_cpu.lock().unwrap().push(on_cpu);
        self.seen.on_gpu.lock().unwrap().push(!on_cpu);
        let step = if on_cpu {
            Duration::ZERO
        } else {
            std::mem::take(&mut self.slow_once).max(self.gpu_step)
        };
        Some(Ok(FakeVoice {
            gpu: self.has_gpu && !on_cpu,
            step,
        }))
    }
    fn check_gpu(&mut self) -> bool {
        self.has_gpu
    }
    fn drop_gpu(&mut self, _: &str) {}
    fn job(&mut self) -> Result<Job<Self::Written>, String> {
        let (writes, seen, told) = (self.writes, self.seen.clone(), self.seen.clone());
        Ok(Job {
            run: Box::new(move |sound| {
                seen.writing.store(true, SeqCst);
                let began = Instant::now();
                while began.elapsed() < writes && !seen.stopped.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                seen.writing.store(false, SeqCst);
                heard(sound)
            }),
            stop: Box::new(move || told.stopped.store(true, SeqCst)),
        })
    }
    fn settle(&mut self, words: Self::Written) -> Said {
        let text = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        Said {
            text,
            words,
            place: "test".into(),
            failed: false,
        }
    }
}

/// A dictation under way, on its own thread.
struct Talk {
    mic: Option<Sender<Vec<f32>>>,
    told: Receiver<Heard>,
    seen: Arc<Seen>,
    stop: Arc<AtomicBool>,
    unwanted: Arc<AtomicBool>,
    done: Receiver<()>,
}

impl Talk {
    fn start(writes: Duration, slow_once: Duration) -> Talk {
        Talk::on(true, writes, slow_once)
    }
    fn on(has_gpu: bool, writes: Duration, slow_once: Duration) -> Talk {
        Talk::with(has_gpu, writes, slow_once, Duration::ZERO, true)
    }
    fn with(has_gpu: bool, writes: Duration, slow_once: Duration, gpu_step: Duration, spare: bool) -> Talk {
        let (mic, sound) = channel();
        let (tell, told) = channel();
        let (ended, done) = channel();
        let seen = Arc::new(Seen::default());
        let (stop, unwanted) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let mut fake = Fake {
            seen: seen.clone(),
            sound: Some(sound),
            writes,
            slow_once,
            gpu_step,
            has_gpu,
            spare,
        };
        let (s, u, w) = (stop.clone(), unwanted.clone(), seen.clone());
        std::thread::spawn(move || {
            let config = Config {
                spoken_marks: false,
                ..Config::default()
            };
            // The speech library behind the word list starts once at a time.
            static STARTING: Mutex<()> = Mutex::new(());
            let mut words = {
                let _one = STARTING.lock().unwrap_or_else(|e| e.into_inner());
                Some(Words::new())
            };
            listen(&mut fake, &mut words, &config, &s, &u, &|h| {
                if matches!(h, Heard::Live(_)) && w.writing.load(SeqCst) {
                    w.meanwhile.fetch_add(1, SeqCst);
                }
                let _ = tell.send(h);
            });
            let _ = ended.send(());
        });
        Talk {
            mic: Some(mic),
            told,
            seen,
            stop,
            unwanted,
            done,
        }
    }
    /// Speaks the words `from..until`, a tenth of a second of sound every `pace`.
    fn say(&self, from: usize, until: usize, pace: Duration) {
        for k in from..until {
            for part in second(k).chunks(RATE / 10) {
                let _ = self.mic.as_ref().unwrap().send(part.to_vec());
                std::thread::sleep(pace);
            }
        }
    }
    /// Waits until the accurate model is at work.
    fn until_writing(&self) {
        let began = Instant::now();
        while !self.seen.writing.load(SeqCst) {
            assert!(began.elapsed() < Duration::from_secs(10), "no piece was begun");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    /// Lets go of the key and returns all that was told.
    fn stop(mut self) -> (Vec<Heard>, Arc<Seen>) {
        self.stop.store(true, SeqCst);
        self.mic = None;
        self.done.recv_timeout(Duration::from_secs(30)).unwrap();
        (self.told.try_iter().collect(), self.seen)
    }
}

/// The pieces and the final text in order, as one line.
fn written(told: &[Heard]) -> String {
    let parts = told.iter().filter_map(|h| match h {
        Heard::Piece(t) | Heard::Final(t) if !t.is_empty() => Some(t.as_str()),
        _ => None,
    });
    parts.collect::<Vec<_>>().join(" ")
}

fn number(word: &str) -> usize {
    word.trim_start_matches('w').trim_end_matches('.').parse().unwrap()
}

fn all(words: usize) -> String {
    (0..words).map(word).collect::<Vec<_>>().join(" ")
}

#[test]
fn a_live_text_behind_the_sound_repeats_nothing_written() {
    assert_eq!(since("", "One two.", "one two three", 1), "three");
    assert_eq!(since("three", "One, two. Three", "one two three four", 1), "three four");
    assert_eq!(since("Three.", "Two. Three.", "two", 1), "Three.");
}

#[test]
fn live_text_goes_on_while_a_slow_piece_is_written() {
    let talk = Talk::on(false, Duration::from_millis(600), Duration::ZERO);
    talk.say(0, 40, Duration::from_millis(3));
    let (told, seen) = talk.stop();
    assert!(told.iter().any(|h| matches!(h, Heard::Piece(_))), "no piece");
    let meanwhile = seen.meanwhile.load(SeqCst);
    assert!(meanwhile > 3, "{meanwhile} live texts while the piece was written");
    // A live model that starts again has to hear the rest a second time.
    assert_eq!(seen.on_gpu.lock().unwrap().len(), 1, "the live model started again");
    assert_eq!(written(&told), all(40));
}

#[test]
fn a_late_live_text_holds_nothing_that_is_written() {
    let talk = Talk::start(Duration::from_millis(300), Duration::ZERO);
    talk.say(0, 70, Duration::from_millis(3));
    let (told, _) = talk.stop();
    let mut in_text = 0;
    let mut pieces_seen = 0;
    for h in &told {
        match h {
            Heard::Piece(t) => {
                in_text = number(t.split(' ').next_back().unwrap()) + 1;
                pieces_seen += 1;
            }
            Heard::Live(t) => {
                let words: Vec<usize> = t.split_whitespace().map(number).collect();
                assert!(words.iter().all(|k| *k >= in_text), "written up to {in_text}: {t}");
                assert!(words.is_sorted_by(|a, b| a < b), "a word twice: {t}");
            }
            _ => {}
        }
    }
    assert!(pieces_seen > 1, "{pieces_seen} pieces");
    assert_eq!(written(&told), all(70));
}

#[test]
fn a_stop_during_a_slow_piece_writes_every_word_once() {
    let talk = Talk::start(Duration::from_secs(3), Duration::ZERO);
    talk.say(0, 36, Duration::from_millis(3));
    talk.until_writing();
    talk.say(36, 39, Duration::from_millis(3));
    let (told, _) = talk.stop();
    assert_eq!(written(&told), all(39));
}

#[test]
fn a_cancel_does_not_wait_for_the_piece() {
    let talk = Talk::start(Duration::from_secs(20), Duration::ZERO);
    talk.say(0, 36, Duration::from_millis(3));
    talk.until_writing();
    let began = Instant::now();
    talk.unwanted.store(true, SeqCst);
    let (told, seen) = talk.stop();
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    assert!(seen.stopped.load(SeqCst), "the model was left at work");
    assert_eq!(written(&told), "");
}

#[test]
fn a_gpu_that_was_slow_once_is_tried_again_after_a_piece() {
    // The first step on the GPU takes long enough to fall behind.
    let talk = Talk::start(Duration::from_millis(50), Duration::from_millis(400));
    talk.say(0, 50, Duration::from_millis(3));
    let (told, seen) = talk.stop();
    let places = seen.on_gpu.lock().unwrap().clone();
    assert_eq!(places[..2], [true, false], "{places:?}");
    assert!(places[2..].contains(&true), "stayed on the CPU: {places:?}");
    assert_eq!(written(&told), all(50));
}

/// The last live text told.
fn on_screen(told: &[Heard]) -> &str {
    let live = told.iter().rev().find_map(|h| match h {
        Heard::Live(t) => Some(t.as_str()),
        _ => None,
    });
    live.unwrap_or_default()
}

#[test]
fn a_slow_gpu_keeps_the_live_text_when_the_processor_is_busy() {
    // A tenth of a second of sound takes the GPU three times as long as it takes to say.
    let talk = Talk::with(true, Duration::ZERO, Duration::ZERO, Duration::from_millis(30), false);
    talk.say(0, 18, Duration::from_millis(10));
    let (told, seen) = talk.stop();
    assert_eq!(*seen.on_gpu.lock().unwrap(), [true], "moved off the GPU");
    let newest = on_screen(&told).split_whitespace().next_back().map(number);
    assert!(newest >= Some(14), "the screen stayed behind: {}", on_screen(&told));
    assert_eq!(written(&told), all(18));
}

#[test]
fn live_text_leaves_the_gpu_only_for_idle_cores() {
    let far = RATE * 3 / 2 + 1;
    let none = || false;
    assert_eq!(lag(far, true, true, none, false), Lag::Skip);
    assert_eq!(lag(far, true, true, none, true), Lag::Move);
    assert_eq!(lag(far - 1, true, true, none, true), Lag::Hear, "not clearly behind");
    assert_eq!(lag(far, false, true, none, false), Lag::Hear, "still catching up");
    // On the processor: to a GPU that has come, and nowhere else.
    assert_eq!(lag(far, true, false, || true, false), Lag::Move);
    assert_eq!(lag(far, true, false, none, true), Lag::Hear);
}
