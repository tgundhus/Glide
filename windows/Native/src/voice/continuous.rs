//! Keep a single WinMM handle throughout a toggle session. Segment on the
//! capture thread and enqueue complete utterances to the resident decoder.
use super::{
    BUSY, FAILED, FRAME, Hints, Job, LIMIT, MIC, Pack, QUIET, RATE, Recorder, Transcript, decoder,
    speech,
};
use regex::Regex;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::WAIT_FAILED, Media::Audio::waveInStart, System::Threading::WaitForSingleObject,
};

pub(super) const CAPACITY: usize = 12;
const QUIET_LIMIT: Duration = Duration::from_secs(120);
const QUEUE_FULL: &str = "Too many commands waiting. Listening stopped.";
const DECODE_LIMIT: Duration = Duration::from_secs(40);
const TICK: Duration = Duration::from_millis(12);

#[derive(Default)]
struct State {
    // Every mute invalidates all the audio and results from the previous
    // listening period, even when mute/unmute both happen between two frames.
    aborted: Arc<AtomicBool>,
    // Several replies can overlap briefly while an interrupted worker unwinds.
    // Only the last owner may release the microphone.
    pauses: usize,
    muted: bool,
    stopped: bool,
    error: Option<&'static str>,
    commands: VecDeque<Transcript>,
}

impl State {
    fn stop(&mut self, reason: Option<&'static str>) {
        self.aborted.store(true, Ordering::Release);
        self.stopped = true;
        self.commands.clear();
        if self.error.is_none() {
            self.error = reason;
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Gate(Arc<(Mutex<State>, Condvar)>);
impl Gate {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn finish(&self, reason: Option<&'static str>) {
        self.state().stop(reason);
        self.0.1.notify_all();
    }
    pub fn stop(&self) {
        self.finish(None);
    }
    pub fn pause(&self, paused: bool) {
        let mut s = self.state();
        if s.stopped {
            return;
        }
        if paused {
            s.pauses += 1;
            s.aborted.store(true, Ordering::Release);
            s.commands.clear();
            self.0.1.notify_all();
            // Silence capture before exposing the review UI or playing audio.
            // A stalled input driver must not hold up the UI indefinitely.
            let (mut s, _) = self
                .0
                .1
                .wait_timeout_while(s, Duration::from_millis(300), |s| {
                    !s.stopped && !s.muted && s.pauses > 0
                })
                .unwrap_or_else(|e| e.into_inner());
            if !s.stopped && !s.muted && s.pauses > 0 {
                s.stop(Some(MIC));
            }
        } else {
            if s.pauses == 0 {
                return;
            }
            s.pauses -= 1;
            if s.pauses > 0 {
                return;
            }
            s.aborted = Arc::new(AtomicBool::new(false));
        }
        self.0.1.notify_all();
    }
}

pub(crate) struct Continuous {
    gate: Gate,
    thread: Option<thread::JoinHandle<()>>,
}
impl Continuous {
    pub fn start(pack: Pack, hints: Hints) -> Result<Self, String> {
        let gate = Gate::default();
        let control = gate.clone();
        let thread = thread::Builder::new()
            .name("Glide listening".into())
            .spawn(move || {
                let outcome = run(pack, &control, &hints);
                control.finish(outcome.err());
            })
            .map_err(|_| MIC)?;
        Ok(Self {
            gate,
            thread: Some(thread),
        })
    }
    pub fn gate(&self) -> Gate {
        self.gate.clone()
    }
    pub fn next(
        &self,
        stop: &AtomicBool,
        cancel: &AtomicBool,
    ) -> Result<Option<Transcript>, String> {
        let mut s = self.gate.state();
        loop {
            if stop.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
                s.stop(None);
                self.gate.0.1.notify_all();
                return Ok(None);
            }
            if let Some(error) = s.error {
                return Err(error.into());
            }
            if s.stopped {
                return Ok(None);
            }
            if s.pauses == 0
                && let Some(line) = s.commands.pop_front()
            {
                return Ok(Some(line));
            }
            if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
                return Err(MIC.into());
            }
            s = self
                .gate
                .0
                .1
                .wait_timeout(s, TICK)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}
impl Drop for Continuous {
    fn drop(&mut self) {
        self.gate.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Pending {
    at: Instant,
    result: mpsc::Receiver<Result<Transcript, &'static str>>,
}

#[derive(Default)]
struct Listening {
    endpoint: Endpoint,
    pending: VecDeque<Pending>,
    speech: Utterances,
}
impl Listening {
    fn expired(&self, quiet: Duration) -> bool {
        // Don't cut off the last phrase just because it crossed the idle
        // boundary. A hot microphone or slow decoder cannot extend it forever.
        quiet >= QUIET_LIMIT
            && ((self.pending.is_empty() && (!self.endpoint.active || self.endpoint.overflow))
                || quiet >= QUIET_LIMIT + Duration::from_secs(31) + DECODE_LIMIT)
    }

    fn submit(
        &mut self,
        pack: &Pack,
        gate: &Gate,
        abort: &Arc<AtomicBool>,
        pcm: Vec<i16>,
        hints: &Hints,
    ) -> Result<(), &'static str> {
        if !speech(&pcm) || abort.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.pending.len() + gate.state().commands.len() >= CAPACITY {
            return Err(QUEUE_FULL);
        }
        let (reply, result) = mpsc::channel();
        decoder()
            .try_send(Job::Decode {
                pack: pack.clone(),
                pcm,
                hints: hints.clone(),
                aborted: abort.clone(),
                reply,
            })
            .map_err(|_| BUSY)?;
        self.pending.push_back(Pending {
            at: Instant::now(),
            result,
        });
        Ok(())
    }

    fn drain(
        &mut self,
        gate: &Gate,
        abort: &AtomicBool,
        last: &mut Instant,
    ) -> Result<(), &'static str> {
        while let Some(next) = self.pending.front() {
            let at = next.at;
            let result = next.result.try_recv();
            if abort.load(Ordering::Acquire) {
                return Ok(());
            }
            if at.elapsed() > DECODE_LIMIT {
                return Err(FAILED);
            }
            let text = match result {
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Err(FAILED),
                Ok(Err(QUIET)) => {
                    self.pending.pop_front();
                    self.speech.fragment = None;
                    continue;
                }
                Ok(other) => other?,
            };
            self.pending.pop_front();
            let mut s = gate.state();
            if s.stopped || s.pauses > 0 || abort.load(Ordering::Acquire) {
                return Ok(());
            }
            if self.speech.accept(&mut s, text, at) {
                *last = at;
            }
            gate.0.1.notify_all();
        }
        Ok(())
    }
}

fn run(pack: Pack, gate: &Gate, hints: &Hints) -> Result<(), &'static str> {
    decoder()
        .try_send(Job::Warm(pack.clone()))
        .map_err(|_| BUSY)?;
    if gate.state().stopped {
        return Ok(());
    }
    let mut mic = Recorder::open()?;
    let mut listening = Listening::default();
    let mut last = Instant::now();
    let mut samples = Vec::with_capacity(FRAME * super::BUFFERS);
    let mut abort = gate.state().aborted.clone();
    loop {
        if abort.load(Ordering::Acquire) {
            // Reset returns every queued buffer, so no queued words or
            // in-flight microphone frames can cross the pause boundary.
            samples.clear();
            mic.collect(&mut samples, true)?;
            samples.clear();
            listening = Listening::default();
            let mut s = gate.state();
            s.muted = true;
            gate.0.1.notify_all();
            while s.pauses > 0 && !s.stopped {
                s = gate.0.1.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if s.stopped {
                return Ok(());
            }
            abort = s.aborted.clone();
            s.muted = false;
            drop(s);
            mic.next = 0;
            for &slot in &mic.buffers {
                mic.submit(slot)?;
            }
            // SAFETY: waveInReset released all slots and we requeued each exactly once.
            if unsafe { waveInStart(mic.input) } != 0 {
                return Err(MIC);
            }
            last = Instant::now();
        }
        // SAFETY: Recorder owns the event and this is its sole reader.
        if unsafe { WaitForSingleObject(mic.event, TICK.as_millis() as u32) } == WAIT_FAILED {
            return Err(MIC);
        }
        if abort.load(Ordering::Acquire) {
            continue;
        }
        mic.collect(&mut samples, false)?;
        let n = samples.len() / FRAME * FRAME;
        for frame in samples[..n].as_chunks::<FRAME>().0 {
            if let Some(pcm) = listening.endpoint.frame(frame) {
                listening.submit(&pack, gate, &abort, pcm, hints)?;
            }
        }
        samples.drain(..n);
        listening.drain(gate, &abort, &mut last)?;
        if listening.expired(last.elapsed()) {
            return Ok(());
        }
    }
}

const LEAD: usize = RATE * 3 / 5;
struct Endpoint {
    floor: f64,
    recent: u16,
    quiet: usize,
    active: bool,
    overflow: bool,
    lead: VecDeque<i16>,
    utterance: Vec<i16>,
}
impl Default for Endpoint {
    fn default() -> Self {
        Self {
            floor: 150.,
            recent: 0,
            quiet: 0,
            active: false,
            overflow: false,
            lead: VecDeque::with_capacity(LEAD),
            utterance: Vec::new(),
        }
    }
}
impl Endpoint {
    fn frame(&mut self, frame: &[i16; FRAME]) -> Option<Vec<i16>> {
        let energy = frame.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>();
        let rms = (energy as f64 / FRAME as f64).sqrt();
        let strong = rms > (self.floor * 3.).max(350.);
        if !strong {
            self.floor = (0.95 * self.floor + 0.05 * rms).clamp(40., 1500.);
        }
        self.recent = ((self.recent << 1) | u16::from(strong)) & 0x3ff;
        if !self.active {
            if self.lead.len() == LEAD {
                self.lead.drain(..FRAME);
            }
            self.lead.extend(frame);
            if self.recent.count_ones() >= 6 {
                self.active = true;
                self.utterance.extend(self.lead.drain(..));
            }
            return None;
        }
        if self.utterance.len() + FRAME > LIMIT {
            // Never reinterpret the tail of a long, rejected sentence as a command.
            self.overflow = true;
            self.utterance.clear();
        }
        if !self.overflow {
            self.utterance.extend_from_slice(frame);
        }
        self.quiet = if strong { 0 } else { self.quiet + 1 };
        if self.quiet < 40 {
            return None;
        }
        self.active = false;
        self.quiet = 0;
        self.recent = 0;
        if std::mem::take(&mut self.overflow) {
            return None;
        }
        Some(std::mem::take(&mut self.utterance))
    }
}

#[derive(Default)]
struct Utterances {
    previous: Option<(String, Instant)>,
    fragment: Option<(Transcript, Instant)>,
}
impl Utterances {
    fn accept(&mut self, s: &mut State, line: Transcript, at: Instant) -> bool {
        let Transcript { text, mut language } = line;
        static STOP: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"^(?:(?:um+|uh+|oh|no|wait|okay|ok|actually|nei|vent)[, ]+)*(?:cancel|stop|never ?mind|forget it|forget that|avbryt|stopp|glem det)(?: that| it| this| det)?$").unwrap()
        });
        static ASIDE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"^(?:(?:h+m+|um+|uh+|er+m?|ah+|oh|eh+|øh+|well|so|okay|ok|alright|right|let me think|let's see|let me see|i'm thinking|thanks|thank you|that's all|that is all|that's it|takk|det var alt|hold on|hang on|one moment|one sec(?:ond)?|just a (?:moment|sec|second)|give me a (?:moment|sec|second)|where was i|what was it|la meg tenke|la meg se|vent litt|et øyeblikk|skal vi se)[,. ]*)+$").unwrap()
        });
        static PART: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?:^|\s)(?:to|for|and|the|a|an|my|with|open|go to|search for|look up|switch to|navigate to|take me to|og|til|åpne|gå til|søk etter|bytt til|then|of|from|by|times|plus|minus|divided by|multiplied by|ganger|pluss|delt på|calculate|what is|how much is|hva er|regn ut|write|type|skriv|a note|take a note|note to self|et notat|list with|liste med)$").unwrap()
        });
        static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)^(?:no|nei|sorry|actually|wait|i mean|i meant|scratch that|make that|eller nei|unnskyld|jeg mente|jeg mener)(?:,| -|:)? (.{3,})$").unwrap()
        });
        let plain = text.trim().trim_end_matches(['.', '!', '?', ',', '…', ' ']);
        let normalized = plain.to_lowercase();
        if STOP.is_match(&normalized) {
            s.stop(None);
            return false;
        }
        if normalized.is_empty() || ASIDE.is_match(&normalized) {
            return false;
        }
        if self.previous.as_ref().is_some_and(|(key, time)| {
            *key == normalized && at.saturating_duration_since(*time) < Duration::from_secs(3)
        }) {
            return false;
        }
        self.previous = Some((normalized, at));
        let mut joined = text;
        if let Some((fragment, since)) = self.fragment.take()
            && at.saturating_duration_since(since) <= Duration::from_secs(6)
        {
            language = fragment.language.or(language);
            joined = format!("{} {joined}", fragment.text);
        }
        let plain = joined
            .trim()
            .trim_end_matches(['.', '!', '?', ',', '…', ' ']);
        if plain.chars().count() <= 80 && PART.is_match(&plain.to_lowercase()) {
            self.fragment = Some((
                Transcript {
                    text: plain.to_owned(),
                    language,
                },
                at,
            ));
            return true;
        }
        if !super::valid_text(&joined) {
            return false;
        }
        if let Some(rest) = CORRECTION.captures(&joined)
            && let Some(last) = s.commands.back_mut()
        {
            *last = Transcript {
                text: rest[1].trim().to_owned(),
                language,
            };
        } else {
            s.commands.push_back(Transcript {
                text: joined,
                language,
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn line(text: &str) -> Transcript {
        Transcript {
            text: text.to_owned(),
            language: None,
        }
    }
    fn fake() -> Continuous {
        Continuous {
            gate: Gate::default(),
            thread: None,
        }
    }
    #[test]
    fn endpoint_stops_after_two_quiet_minutes() {
        let mut state = Listening::default();
        assert!(!state.expired(Duration::from_secs(119)));
        assert!(state.expired(Duration::from_secs(120)));
        state.endpoint.active = true;
        assert!(!state.expired(Duration::from_secs(120)));
        state.endpoint.overflow = true;
        assert!(state.expired(Duration::from_secs(120)));
    }
    #[test]
    fn queued_results_are_delivered_in_capture_order() {
        let mut listening = Listening::default();
        let gate = Gate::default();
        let mut last = Instant::now();
        let cancel = AtomicBool::new(false);
        let (first, a) = mpsc::channel();
        let (second, b) = mpsc::channel();
        for result in [a, b] {
            listening.pending.push_back(Pending { at: last, result });
        }
        second.send(Ok(line("Open Notepad"))).unwrap();
        listening.drain(&gate, &cancel, &mut last).unwrap();
        assert!(gate.state().commands.is_empty());
        first.send(Ok(line("Show calendar"))).unwrap();
        listening.drain(&gate, &cancel, &mut last).unwrap();
        assert_eq!(
            gate.state().commands,
            [line("Show calendar"), line("Open Notepad")]
        );
    }
    #[test]
    fn pause_boundaries_and_noise() {
        let mut e = Endpoint::default();
        for _ in 0..400 {
            assert!(e.frame(&[120; FRAME]).is_none());
        }
        e.frame(&[i16::MAX; FRAME]);
        for _ in 0..50 {
            assert!(e.frame(&[0; FRAME]).is_none());
        }
        for _ in 0..2 {
            for _ in 0..8 {
                assert!(e.frame(&[1400; FRAME]).is_none());
            }
            assert!(e.active);
            for _ in 0..39 {
                assert!(e.frame(&[0; FRAME]).is_none());
            }
            for i in 0..8 {
                let level = if i == 0 { 5900 } else { 1200 };
                assert!(e.frame(&[level; FRAME]).is_none());
            }
            for _ in 0..39 {
                assert!(e.frame(&[0; FRAME]).is_none());
            }
            let pcm = e.frame(&[0; FRAME]).unwrap();
            assert!(speech(&pcm));
            assert!(!e.active);
        }
    }
    #[test]
    fn overlong_utterance_never_emits_a_truncated_action() {
        let mut e = Endpoint::default();
        for _ in 0..LIMIT / FRAME + 20 {
            assert!(e.frame(&[3400; FRAME]).is_none());
        }
        for _ in 0..40 {
            assert!(e.frame(&[0; FRAME]).is_none());
        }
        assert!(!e.active);
    }
    #[test]
    fn fragments_asides_corrections_and_repeated_words() {
        let mut u = Utterances::default();
        let mut state = State::default();
        let t = Instant::now();
        for text in [
            "Hmm, let me think.",
            "Search for",
            "cute cats",
            "Åpne kalenderen.",
            "Åpne kalenderen!",
            "Nei, åpne e-post.",
        ] {
            u.accept(&mut state, line(text), t);
        }
        assert_eq!(
            state.commands,
            [line("Search for cute cats"), line("åpne e-post.")]
        );
        u.accept(&mut state, line("Stopp"), t);
        assert!(state.stopped && state.commands.is_empty());
    }
    #[test]
    fn language_follows_each_queued_command_and_its_correction() {
        use crate::synth::Language::{English, Norwegian};
        let mut u = Utterances::default();
        let mut state = State::default();
        let t = Instant::now();
        u.accept(
            &mut state,
            Transcript {
                text: "Åpne".into(),
                language: Some(Norwegian),
            },
            t,
        );
        u.accept(
            &mut state,
            Transcript {
                text: "Teams".into(),
                language: Some(English),
            },
            t,
        );
        u.accept(
            &mut state,
            Transcript {
                text: "Show calendar".into(),
                language: Some(English),
            },
            t,
        );
        assert_eq!(state.commands[0].language, Some(Norwegian));
        assert_eq!(state.commands[1].language, Some(English));
        u.accept(
            &mut state,
            Transcript {
                text: "Nei, åpne e-post".into(),
                language: Some(Norwegian),
            },
            t,
        );
        assert_eq!(state.commands.len(), 2);
        assert_eq!(state.commands[1].language, Some(Norwegian));
    }

    #[test]
    fn interrupted_reply_cannot_resume_the_replacement_reply() {
        let gate = Gate::default();
        gate.state().muted = true;
        gate.pause(true);
        gate.pause(true);
        gate.pause(false);
        assert_eq!(gate.state().pauses, 1);
        assert!(gate.state().aborted.load(Ordering::Acquire));
        gate.pause(false);
        assert_eq!(gate.state().pauses, 0);
        assert!(!gate.state().aborted.load(Ordering::Acquire));
    }

    #[test]
    fn gate_invalidates_already_buffered_input_and_pending_decodes() {
        let stream = fake();
        let gate = stream.gate();
        let pending = gate.state().aborted.clone();
        gate.state().commands.push_back(line("Open calculator"));
        let control = gate.clone();
        let muted = thread::spawn(move || {
            let s = control.state();
            let mut s = control.0.1.wait_while(s, |s| s.pauses == 0).unwrap();
            s.muted = true;
            control.0.1.notify_all();
        });
        stream.gate().pause(true);
        muted.join().unwrap();
        assert!(pending.load(Ordering::Acquire));
        assert!(gate.state().commands.is_empty());
        stream.gate().pause(false);
        assert!(!gate.state().stopped);
        let no = AtomicBool::new(false);
        gate.state().commands.push_back(line("Open my calendar"));
        assert_eq!(
            stream.next(&no, &no).unwrap(),
            Some(line("Open my calendar"))
        );
        gate.stop();
        assert!(stream.next(&no, &no).unwrap().is_none());
    }
    #[test]
    fn cancellation_drops_the_remaining_queue() {
        let stream = fake();
        stream.gate.state().commands.push_back(line("old"));
        assert!(
            stream
                .next(&AtomicBool::new(false), &AtomicBool::new(true))
                .unwrap()
                .is_none()
        );
        assert!(stream.gate.state().commands.is_empty());
    }
}
