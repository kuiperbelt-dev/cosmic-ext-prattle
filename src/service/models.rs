//! What listening needs of the models and the microphone. The engine provides it; tests stand in for it.

use std::io;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use dictation_core::engine::{Engine, Place, Said, Written};
use transcribe_cpp::{RunOptions, StreamOptions};

use crate::mic::Recorder;
use crate::service::cores;

/// The live model at work on one stretch of sound.
pub trait Live {
    fn feed(&mut self, sound: &[f32]) -> Result<(), String>;
    /// All it has heard so far.
    fn text(&mut self) -> String;
}

/// Where the live model runs.
pub trait Voice {
    fn gpu(&self) -> bool;
    /// Lets `with` use a live model that has heard nothing yet.
    fn live<R>(&self, with: impl FnOnce(&mut dyn Live) -> R) -> Result<R, String>;
}

/// The accurate model on one stretch of sound.
pub type Run<W> = Box<dyn FnOnce(&[f32]) -> W + Send>;

/// A run of the accurate model, ready for a thread of its own.
pub struct Job<W> {
    pub run: Run<W>,
    /// Ends the run early; its text is not wanted.
    pub stop: Box<dyn Fn()>,
}

pub trait Models {
    type Voice: Voice;
    type Written: Send + 'static;
    fn record(&mut self, microphone: &str, stop: Arc<AtomicBool>) -> io::Result<Recorder> {
        Recorder::start(microphone, stop)
    }
    /// Asked again and again: whether the processor has idle cores.
    fn processor(&mut self) -> Box<dyn FnMut() -> bool> {
        cores::spare()
    }
    /// A dictation begins.
    fn wake(&mut self);
    fn place(&mut self, on_cpu: bool) -> Option<Result<Self::Voice, String>>;
    fn check_gpu(&mut self) -> bool;
    fn drop_gpu(&mut self, why: &str);
    fn job(&mut self) -> Result<Job<Self::Written>, String>;
    fn settle(&mut self, written: Self::Written) -> Said;
}

impl Voice for Place {
    fn gpu(&self) -> bool {
        self.gpu
    }
    fn live<R>(&self, with: impl FnOnce(&mut dyn Live) -> R) -> Result<R, String> {
        let mut session = self.live.session().map_err(|e| e.to_string())?;
        let mut stream = session
            .stream(&RunOptions::default(), &StreamOptions::default())
            .map_err(|e| e.to_string())?;
        Ok(with(&mut stream))
    }
}

impl Live for transcribe_cpp::Stream<'_> {
    fn feed(&mut self, sound: &[f32]) -> Result<(), String> {
        transcribe_cpp::Stream::feed(self, sound)
            .map(drop)
            .map_err(|e| e.to_string())
    }
    fn text(&mut self) -> String {
        transcribe_cpp::Stream::text(self).display()
    }
}

impl Models for Engine {
    type Voice = Place;
    type Written = Written;
    fn wake(&mut self) {
        Engine::wake(self);
        self.take_turn();
    }
    fn place(&mut self, on_cpu: bool) -> Option<Result<Place, String>> {
        Engine::place(self, on_cpu)
    }
    fn check_gpu(&mut self) -> bool {
        Engine::check_gpu(self)
    }
    fn drop_gpu(&mut self, why: &str) {
        Engine::drop_gpu(self, why)
    }
    fn job(&mut self) -> Result<Job<Written>, String> {
        let pass = self.pass()?;
        let abort = pass.abort();
        Ok(Job {
            run: Box::new(move |sound| pass.run(sound)),
            stop: Box::new(move || abort.now()),
        })
    }
    fn settle(&mut self, written: Written) -> Said {
        self.settle_pass(written)
    }
}
