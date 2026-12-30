//! Where the models run. A GPU is used when it has room for both models and clearly beats the CPU on a short test. Its
//! memory is freed soon after a dictation and filled again when the next one starts. The CPU copy is loaded only when
//! there is no such GPU, or when it fails or is late.
use crate::download::{LAST, LIVE};
use crate::pieces::Word;
use crate::race;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};
use transcribe_cpp::{
    CancelToken, Device, DeviceType, Error, Model, ModelOptions, Result, RunOptions, StreamOptions, TimestampKind,
    Transcript, devices,
};

/// Both models take about 1.5 GiB; the rest is headroom for longer recordings.
const GPU_NEEDS: u64 = 2300 << 20;
/// Second pass on the GPU: longer than this and the CPU starts on the same audio.
const DEADLINE: Duration = Duration::from_millis(400);
/// and this much more for each second of sound.
const PER_SECOND: Duration = Duration::from_millis(5);
/// Added to it while the CPU's copy is not in memory: loading that takes longer than most delays of a GPU.
const CPU_LOADS: Duration = Duration::from_millis(1500);
/// The GPU that won the test gets this long to load before the CPU's copy is loaded instead.
const HEAD_START: Duration = Duration::from_secs(3);

/// A GPU must need less than this share of the CPU's time. A near tie on a busy computer says little.
const CLEARLY: f32 = 0.7;

/// What the accurate model wrote.
pub struct Said {
    pub text: String,
    pub words: Vec<Word>,
    /// Where it ran, or why there is no text.
    pub place: String,
    pub failed: bool,
}

impl Said {
    fn nothing(why: String) -> Said {
        Said {
            text: String::new(),
            words: vec![],
            place: why,
            failed: true,
        }
    }
}

fn said(t: Transcript) -> Said {
    let word = |w: &transcribe_cpp::Word| Word {
        text: w.text.trim().to_string(),
        from: w.t0_ms.max(0) as usize * 16,
    };
    Said {
        text: t.text.trim().to_string(),
        words: t.words.iter().map(word).collect(),
        place: String::new(),
        failed: false,
    }
}

#[derive(Clone)]
pub struct Place {
    pub name: String,
    pub live: Model,
    last: Model,
    pub gpu: bool,
}

/// After a failure the GPU gets one more test this much later.
const RETRY: Duration = Duration::from_secs(30);
/// How long the GPU models stay loaded after the last dictation.
const IDLE: Duration = Duration::from_secs(10);

/// Where things are on disk.
#[derive(Clone)]
pub struct Folders {
    pub models: PathBuf,
    pub cache: PathBuf,
}

impl Place {
    fn load(d: &Device, f: &Folders) -> Result<Place> {
        let o = ModelOptions {
            device: Some(d.clone()),
            ..Default::default()
        };
        Ok(Place {
            name: d.description.clone(),
            live: Model::load_with(f.models.join(LIVE.name), &o)?,
            last: Model::load_with(f.models.join(LAST.name), &o)?,
            gpu: d.device_type != DeviceType::Cpu,
        })
    }
    /// Time for the live text of a 5 s clip plus its second pass. The last run counts: GPUs compile on first use.
    fn probe(&self, clip: &[f32], runs: usize) -> Result<Duration> {
        let mut took = Duration::ZERO;
        for _ in 0..runs {
            let t = Instant::now();
            self.live_probe(clip, || true)?;
            self.last.session()?.run(clip, &RunOptions::default())?;
            took = t.elapsed();
        }
        Ok(took)
    }
    /// The live text of `clip`, as long as `go_on` says so. False when it stopped early.
    fn live_probe(&self, clip: &[f32], go_on: impl Fn() -> bool) -> Result<bool> {
        let mut s = self.live.session()?;
        let mut st = s.stream(&RunOptions::default(), &StreamOptions::default())?;
        for c in clip.chunks(1600) {
            if !go_on() {
                return Ok(false);
            }
            st.feed(c)?;
        }
        st.finalize()?;
        Ok(true)
    }
    /// The driver builds shaders again for recordings of a different length, up to 20 s for the first long one.
    /// Doing it once here puts them in the driver's cache on disk.
    fn prepare(&self, clip: &[f32]) -> Result<()> {
        for s in [1, 2, 10, 20, 40, 60, 90, 120] {
            let audio: Vec<f32> = clip.iter().copied().cycle().take(s * 16000).collect();
            self.last.session()?.run(&audio, &RunOptions::default())?;
        }
        Ok(())
    }
}

/// Call first, before any thread or GPU use: the driver keeps its compiled shaders in our cache folder, beside the
/// result of the speed test, so the two are kept or lost together. NVIDIA keeps separate shaders for sessions with and
/// without DISPLAY, and we have no use for X11.
///
/// # Safety
/// Changes the environment, so no other thread may run yet.
pub unsafe fn prepare_env(cache: &Path) {
    let _ = std::fs::create_dir_all(cache);
    unsafe {
        std::env::remove_var("DISPLAY");
        std::env::set_var("__GL_SHADER_DISK_CACHE_PATH", cache);
        std::env::set_var("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1");
        std::env::set_var("MESA_SHADER_CACHE_DIR", cache);
    }
}
/// Which GPU won the test, remembered between starts. A new driver, kernel or model file makes it test again.
fn memo(f: &Folders) -> PathBuf {
    f.cache.join("gpu")
}
/// Forgets which GPU won. For a crash that may be its driver's doing.
pub fn forget(f: &Folders) {
    let _ = std::fs::remove_file(memo(f));
}
/// Which GPU did not win.
fn lost_memo(f: &Folders) -> PathBuf {
    f.cache.join("gpu-slower")
}
/// What an earlier test found: the name of the GPU that won, or that none did. Nothing without such a test.
pub fn remembered(f: &Folders) -> Option<Option<String>> {
    match std::fs::read_to_string(memo(f)) {
        Ok(text) => Some(text.lines().next().map(str::to_string)),
        Err(_) => lost_memo(f).exists().then_some(None),
    }
}
fn memo_text(d: &Device, f: &Folders) -> String {
    let driver = std::fs::read_to_string("/proc/driver/nvidia/version").unwrap_or_default();
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let size = |name| std::fs::metadata(f.models.join(name)).map_or(0, |m| m.len());
    format!(
        "{}\n{}\n{}{} {}\n{} {}\n",
        d.description,
        driver.lines().next().unwrap_or(""),
        kernel,
        LIVE.name,
        size(LIVE.name),
        LAST.name,
        size(LAST.name)
    )
}

/// Keeps the test of the CPU out of the way of the user: a model writes one live text at a time, and a second one is
/// refused.
#[derive(Default)]
struct Turn {
    user: AtomicBool,
    test: Mutex<()>,
}

impl Turn {
    /// The user talks. Returns once the test has let go of the model, which it does within one step.
    fn take(&self) {
        self.user.store(true, SeqCst);
        drop(self.test.lock().unwrap_or_else(|e| e.into_inner()));
    }
    fn give_back(&self) {
        self.user.store(false, SeqCst);
    }
    /// `Place::probe` for the CPU, which starts over whenever the user talks.
    fn probe(&self, cpu: &Place, clip: &[f32], runs: usize) -> Result<Duration> {
        let free = || !self.user.load(SeqCst);
        'again: loop {
            while !free() {
                std::thread::sleep(Duration::from_millis(50));
            }
            let mut took = Duration::ZERO;
            for _ in 0..runs {
                let t = Instant::now();
                {
                    let _turn = self.test.lock().unwrap_or_else(|e| e.into_inner());
                    if !free() || !cpu.live_probe(clip, free)? {
                        continue 'again;
                    }
                }
                cpu.last.session()?.run(clip, &RunOptions::default())?;
                took = t.elapsed();
            }
            if free() {
                return Ok(took);
            }
        }
    }
}

/// A lost test counts for this long only: another program may have been using the GPU during the test.
const LOST_FOR: Duration = Duration::from_secs(7 * 24 * 3600);

/// Whether `known`, written `age` ago, says that the GPU described by `text` need not be tested again.
fn lost_before(known: &str, age: Option<Duration>, text: &str) -> bool {
    known == text && age.is_some_and(|a| a < LOST_FOR)
}

/// `warm`: this process has run models on the GPU before, so its shaders are in place.
/// `quick` only takes the GPU that won before: a full test would compete with a dictation in progress.
fn find_gpu(
    f: &Folders,
    cpu: &Cpu,
    turn: &Turn,
    clip: &[f32],
    quick: bool,
    warm: bool,
) -> std::result::Result<(Place, String), String> {
    let needs = GPU_NEEDS;
    let mut all: Vec<_> = devices()
        .into_iter()
        .filter(|d| matches!(d.device_type, DeviceType::Gpu | DeviceType::Igpu))
        .collect();
    all.sort_by_key(|d| d.device_type == DeviceType::Igpu);
    let known = std::fs::read_to_string(memo(f)).unwrap_or_default();
    if let Some(d) = all.iter().find(|d| d.memory_free >= needs && memo_text(d, f) == known) {
        let t = Instant::now();
        if let Ok(p) = Place::load(d, f) {
            let how = format!(
                "{} (won an earlier test; loaded in {} ms)",
                d.description,
                t.elapsed().as_millis()
            );
            if !warm {
                // The first run of a process fetches the shaders. The live model does that with what the user is
                // saying; the other one gets it done meanwhile. An error shows again when it is needed.
                let (last, clip) = (p.last.clone(), clip.to_vec());
                std::thread::spawn(move || last.session()?.run(&clip, &RunOptions::default()).map(drop));
            }
            return Ok((p, how));
        }
    }
    if quick {
        return Err("the GPU is not available right now".into());
    }
    let mut why = vec![];
    let lost = std::fs::read_to_string(lost_memo(f)).unwrap_or_default();
    let age = std::fs::metadata(lost_memo(f))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok());
    for d in all {
        if lost_before(&lost, age, &memo_text(&d, f)) {
            why.push(format!("{} was slower in an earlier test", d.description));
            continue;
        }
        let mib = d.memory_free >> 20;
        if d.memory_free < needs {
            why.push(format!("{} has {mib} MiB free, needs {}", d.description, needs >> 20));
            continue;
        }
        match Place::load(&d, f).and_then(|p| Ok((p.probe(clip, 2)?, p))) {
            Ok((g, p)) => {
                let c = match cpu
                    .get()
                    .and_then(|c| turn.probe(&c, clip, 2).map_err(|e| e.to_string()))
                {
                    Ok(c) => c,
                    Err(_) => {
                        why.push("the CPU could not be timed".to_string());
                        continue;
                    }
                };
                let (g_ms, c_ms) = (g.as_millis(), c.as_millis());
                if g < c.mul_f32(CLEARLY) {
                    if p.prepare(clip).is_err() {
                        why.push(format!("{} failed", d.description));
                        continue;
                    }
                    let _ = std::fs::write(memo(f), memo_text(&d, f));
                    return Ok((
                        p,
                        format!(
                            "{} (test clip {g_ms} ms, CPU {c_ms} ms, {mib} MiB were free)",
                            d.description
                        ),
                    ));
                }
                let _ = std::fs::write(lost_memo(f), memo_text(&d, f));
                why.push(format!(
                    "{} is not clearly faster right now ({g_ms} ms, CPU {c_ms} ms)",
                    d.description
                ));
            }
            Err(_) => why.push(format!("{} failed", d.description)),
        }
    }
    Err(if why.is_empty() {
        "no GPU found".into()
    } else {
        why.join("; ")
    })
}

/// A text that the model broke off is still the best there is.
fn whole_or_part(r: Result<Transcript>) -> Result<Transcript> {
    match r {
        Err(Error::OutputTruncated { partial: Some(t), .. } | Error::OutputRepetition { partial: Some(t), .. }) => {
            Ok(*t)
        }
        r => r,
    }
}

/// The CPU's copy of the models, loaded when it is first needed.
struct Cpu {
    folders: Folders,
    place: Mutex<Option<Place>>,
}

impl Cpu {
    fn get(&self) -> std::result::Result<Place, String> {
        let mut place = self.place.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = &*place {
            return Ok(p.clone());
        }
        let t = Instant::now();
        let d = devices()
            .into_iter()
            .find(|d| d.device_type == DeviceType::Cpu)
            .ok_or("no CPU device")?;
        let p = Place::load(&d, &self.folders).map_err(|e| format!("the models did not load: {e}"))?;
        cosmic_ext_log::debug!(
            "cpu-loaded",
            "Models loaded for the processor in {} ms",
            t.elapsed().as_millis()
        );
        *place = Some(p.clone());
        Ok(p)
    }
    fn loaded(&self) -> bool {
        self.place.try_lock().is_ok_and(|p| p.is_some())
    }
}

type Loaded = std::result::Result<Place, String>;
type Found = std::result::Result<(Place, String), String>;
pub struct Engine {
    folders: Folders,
    cpu_only: bool,
    cpu: Arc<Cpu>,
    /// The CPU's copy on its way.
    loading: Option<Receiver<Loaded>>,
    gpu: Option<Place>,
    clip: Arc<[f32]>,
    tried: Option<Instant>,
    why: String,
    looking: Option<Receiver<Found>>,
    used: Instant,
    resting: bool,
    warm: bool,
    owed: bool,
    late: u32,
    /// The log was told that the processor stands in for the graphics card.
    fell_back: bool,
    /// The GPU in use, also while its memory is given back between dictations.
    best: Option<String>,
    turn: Arc<Turn>,
    /// The search running now is a full test.
    thorough: bool,
    /// When the dictation began.
    woke: Instant,
}

impl Engine {
    /// Loads nothing yet.
    pub fn new(folders: Folders) -> Engine {
        let clip = include_bytes!("probe.wav")[44..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect::<Vec<_>>()
            .into();
        Engine {
            best: remembered(&folders).flatten(),
            cpu: Arc::new(Cpu {
                folders: folders.clone(),
                place: Mutex::default(),
            }),
            folders,
            loading: None,
            cpu_only: false,
            gpu: None,
            clip,
            tried: None,
            why: String::new(),
            looking: None,
            used: Instant::now(),
            resting: false,
            warm: false,
            owed: false,
            late: 0,
            fell_back: false,
            turn: Arc::default(),
            thorough: false,
            woke: Instant::now(),
        }
    }
    /// Keeps everything on the CPU, or lets a GPU take part.
    pub fn set_cpu_only(&mut self, on: bool) {
        if on == self.cpu_only {
            return;
        }
        self.cpu_only = on;
        if on {
            (self.gpu, self.looking, self.owed, self.best) = (None, None, false, None)
        } else {
            self.best = remembered(&self.folders).flatten()
        }
    }
    /// Tests the GPUs of a computer where that has not been done.
    pub fn test_once(&mut self) {
        if !self.cpu_only && self.looking.is_none() && remembered(&self.folders).is_none() {
            self.look(false)
        }
    }
    /// Where to run, or none while that is still loading. `on_cpu`: not on a GPU.
    pub fn place(&mut self, on_cpu: bool) -> Option<Loaded> {
        if !on_cpu {
            if self.check_gpu() {
                return self.gpu.clone().map(Ok);
            }
            if self.looking.is_some() && !self.thorough && self.woke.elapsed() < HEAD_START {
                return None;
            }
        }
        if self.loading.is_none() {
            let ((tx, rx), cpu) = (channel(), self.cpu.clone());
            std::thread::spawn(move || tx.send(cpu.get()));
            self.loading = Some(rx);
        }
        let loaded = self.loading.as_ref()?.try_recv().ok()?;
        self.loading = None;
        Some(loaded)
    }
    /// How long ago the last dictation was.
    pub fn unused(&self) -> Duration {
        self.used.elapsed()
    }
    /// The name of the GPU that does the work, or none when the processor does.
    pub fn gpu_name(&self) -> Option<&str> {
        self.best.as_deref()
    }
    /// Whether a GPU is being tested. The very first test waits for the driver to compile for minutes.
    pub fn testing(&self) -> bool {
        self.looking.is_some() && self.thorough
    }
    /// Whether `rest` still has something to do. When not, it need not be called until the next dictation.
    pub fn restless(&self) -> bool {
        self.looking.is_some() || self.gpu.is_some() || self.owed
    }
    /// Forget the GPU, which also frees its memory. It gets another chance later.
    pub fn drop_gpu(&mut self, why: &str) {
        if self.gpu.take().is_some() {
            forget(&self.folders);
            cosmic_ext_log::warning!("gpu-failed", "Switching from the graphics card to the processor: {why}");
            self.fell_back = true;
            self.why = why.into();
        }
        self.best = None;
        self.tried = Some(Instant::now());
        self.owed = true;
    }
    fn look(&mut self, quick: bool) {
        let (tx, rx) = channel();
        let (folders, cpu, clip, warm) = (self.folders.clone(), self.cpu.clone(), self.clip.clone(), self.warm);
        let turn = self.turn.clone();
        (self.owed, self.thorough) = (quick, !quick);
        std::thread::spawn(move || tx.send(find_gpu(&folders, &cpu, &turn, &clip, quick, warm)));
        self.looking = Some(rx);
    }
    /// Takes the GPU if the search running beside us has finished. True once a GPU is in use.
    pub fn check_gpu(&mut self) -> bool {
        if let Some(Ok(found)) = self.looking.as_ref().map(|rx| rx.try_recv()) {
            self.looking = None;
            self.settle(found)
        }
        self.gpu.is_some()
    }
    /// Call often while idle. Frees the GPU when nobody has dictated for a while, and looks for one after a failure.
    pub fn rest(&mut self) {
        self.check_gpu();
        if self.looking.is_some() {
            return;
        }
        // One full test after a failure, then quiet until the next dictation.
        if self.gpu.is_none() && self.owed {
            if self.tried.is_none_or(|t| t.elapsed() > RETRY) {
                self.look(false)
            }
        } else if !self.resting && self.used.elapsed() > IDLE {
            self.resting = true;
            if self.gpu.take().is_some() {
                cosmic_ext_log::debug!("gpu-freed", "Idle: graphics memory freed")
            }
        }
    }
    /// Call when a dictation starts: brings the GPU back.
    pub fn wake(&mut self) {
        self.resting = false;
        self.woke = Instant::now();
        if !self.cpu_only && self.gpu.is_none() && self.looking.is_none() {
            self.look(true)
        }
    }
    /// Call before the live text begins, with the recorder running: waits for a test of the CPU to step aside.
    pub fn take_turn(&self) {
        self.turn.take()
    }
    /// Call when a dictation is over.
    pub fn done(&mut self) {
        self.turn.give_back();
        self.used = Instant::now()
    }
    fn settle(&mut self, found: Found) {
        self.tried = Some(Instant::now());
        match found {
            Ok((p, how)) => {
                if std::mem::take(&mut self.fell_back) {
                    cosmic_ext_log::info!("gpu-back", "Using the graphics card again");
                }
                cosmic_ext_log::debug!("gpu-chosen", "Using {how}");
                self.why.clear();
                self.used = Instant::now();
                self.best = Some(p.name.clone());
                self.gpu = Some(p);
                self.warm = true;
                self.owed = false;
                self.late = 0
            }
            Err(why) => {
                if why != self.why {
                    cosmic_ext_log::debug!("cpu-chosen", "Using the processor: {why}");
                    self.why = why
                }
                self.best = None
            }
        }
    }

    /// The recording again with the accurate model. The run may go on another thread while the live model goes on: each model has its
    /// own lock and its own buffers. `settle_pass` takes what it wrote. Waits for a model that is still loading.
    pub fn pass(&mut self) -> std::result::Result<Pass, String> {
        let place = loop {
            match self.place(false) {
                Some(p) => break p?,
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        Ok(Pass {
            place,
            cpu: self.cpu.clone(),
            abort: Abort::default(),
        })
    }
    /// What a pass wrote. A GPU that failed it, or was late twice in a row, is dropped.
    pub fn settle_pass(&mut self, written: Written) -> Said {
        let Written { raced, gpu_name } = written;
        if raced.gpu_failed.is_some() {
            self.drop_gpu("GPU error");
        }
        let mut said = match raced.answer {
            Ok(said) => said,
            Err(why) => return Said::nothing(why),
        };
        if raced.by_gpu {
            self.late = 0;
        } else if self.gpu.is_some() {
            self.late += 1;
            if self.late > 1 {
                self.drop_gpu("the CPU finished first twice in a row")
            }
        }
        said.place = if raced.by_gpu { gpu_name } else { "CPU".into() };
        said
    }
}

/// Ends a pass whose text is no longer wanted.
#[derive(Clone, Default)]
pub struct Abort(Arc<Mutex<(bool, Vec<CancelToken>)>>);

impl Abort {
    pub fn now(&self) {
        let mut a = self.0.lock().unwrap_or_else(|e| e.into_inner());
        a.0 = true;
        a.1.iter().for_each(CancelToken::cancel);
    }
    /// The token of a new run, or none when nothing is to start any more.
    fn token(&self) -> Option<CancelToken> {
        let mut a = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if a.0 {
            return None;
        }
        let token = CancelToken::new();
        a.1.push(token.clone());
        Some(token)
    }
}

pub struct Pass {
    place: Place,
    cpu: Arc<Cpu>,
    abort: Abort,
}

/// What a pass ended with.
pub struct Written {
    raced: race::Raced<Said>,
    gpu_name: String,
}

impl Pass {
    pub fn abort(&self) -> Abort {
        self.abort.clone()
    }
    /// A GPU that is late gets company from the CPU; the first answer wins.
    pub fn run(self, audio: &[f32]) -> Written {
        let Pass { place, cpu, abort } = self;
        let audio: Arc<[f32]> = audio.into();
        // None: the CPU, which may have to load first.
        let run = |on_gpu: bool, tx: Sender<race::Ran<Said>>| -> race::Stop {
            let Some(token) = abort.token() else {
                let _ = tx.send((on_gpu, Err("not wanted".into())));
                return Box::new(|| ());
            };
            let (cpu, a, stop) = (cpu.clone(), audio.clone(), token.clone());
            let gpu = on_gpu.then(|| place.clone());
            std::thread::spawn(move || {
                let r = gpu.map_or_else(|| cpu.get(), Ok).and_then(|p| {
                    let r = p.last.session().and_then(|mut s| {
                        s.set_cancel_token(&token);
                        s.run(
                            &a,
                            &RunOptions {
                                timestamps: TimestampKind::Word,
                                ..RunOptions::default()
                            },
                        )
                    });
                    whole_or_part(r).map_err(|e| e.to_string())
                });
                let _ = tx.send((on_gpu, r.map(said)));
            });
            Box::new(move || stop.cancel())
        };
        let deadline = DEADLINE
            + PER_SECOND * (audio.len() / 16_000) as u32
            + if cpu.loaded() { Duration::ZERO } else { CPU_LOADS };
        Written {
            raced: race::first_answer(place.gpu, deadline, run),
            gpu_name: place.name.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gpu_that_lost_is_left_alone_for_a_week() {
        let day = Duration::from_secs(24 * 3600);
        let known = "Card A\n";
        assert!(lost_before(known, Some(day), "Card A\n"));
        assert!(!lost_before(known, Some(8 * day), "Card A\n"));
        assert!(!lost_before(known, Some(day), "Card A, new driver\n"));
        assert!(!lost_before("", None, "Card A\n"));
    }

    #[test]
    fn a_second_gpu_that_lost_does_not_hide_the_winner() {
        let d = tempfile::tempdir().unwrap();
        let f = Folders {
            models: d.path().into(),
            cache: d.path().into(),
        };
        assert_eq!(remembered(&f), None);
        std::fs::write(d.path().join("gpu-slower"), "Slow card\ndriver\n").unwrap();
        assert_eq!(remembered(&f), Some(None));
        std::fs::write(d.path().join("gpu"), "Fast card\ndriver\n").unwrap();
        assert_eq!(remembered(&f), Some(Some("Fast card".into())));
        forget(&f);
        assert_eq!(remembered(&f), Some(None));
    }

    #[test]
    fn the_user_waits_for_the_test_to_step_aside() {
        let turn = Arc::new(Turn::default());
        let (began, has_begun) = channel();
        let test = std::thread::spawn({
            let turn = turn.clone();
            move || {
                let _turn = turn.test.lock().unwrap();
                began.send(()).unwrap();
                while !turn.user.load(SeqCst) {
                    std::thread::yield_now();
                }
                std::thread::sleep(Duration::from_millis(30));
                Instant::now()
            }
        });
        has_begun.recv().unwrap();
        turn.take();
        let taken = Instant::now();
        assert!(taken >= test.join().unwrap(), "the model was still in use");
        assert!(turn.user.load(SeqCst), "the test must stay away");
        turn.give_back();
        assert!(!turn.user.load(SeqCst));
    }
}
