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
    Foundation::WAIT_FAILED,
    Media::Audio::waveInStart,
    System::Threading::WaitForSingleObject,
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

pub(super) const CAPACITY: usize = 12;
const QUIET_LIMIT: Duration = Duration::from_secs(120);
const QUEUE_FULL: &str = "Too many commands waiting. Listening stopped.";
const DECODE_LIMIT: Duration = Duration::from_secs(40);
const TICK: Duration = Duration::from_millis(12);

type Scope = Option<(isize, u32)>;

// No titles, process inspection or UI Automation on the capture thread.
// The session verifies the live target again before dispatch.
fn foreground() -> Scope {
    let mut pid = 0;
    // SAFETY: the borrowed window is only queried and pid is writable.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null() || GetWindowThreadProcessId(window, &mut pid) == 0 || pid == 0 {
            return None;
        }
        Some((window as isize, pid))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Command {
    pub(crate) line: Transcript,
    pub(crate) scope: Scope,
    pub(crate) joined: bool,
}

#[derive(Default)]
struct State {
    // Shared with the current session's executor. Stopping capture alone
    // must leave the in-flight task alone.
    cancel_action: Arc<AtomicBool>,
    // Every mute invalidates all the audio and results from the previous
    // listening period, even when mute/unmute both happen between two frames.
    aborted: Arc<AtomicBool>,
    // Several replies can overlap briefly while an interrupted worker unwinds.
    // Only the last owner may release the microphone.
    pauses: usize,
    muted: bool,
    stopped: bool,
    error: Option<&'static str>,
    commands: VecDeque<Command>,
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
    fn new(cancel_action: Arc<AtomicBool>) -> Self {
        let state = State {
            cancel_action,
            ..State::default()
        };
        Self(Arc::new((Mutex::new(state), Condvar::new())))
    }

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
    pub fn start(
        pack: Pack,
        hints: Hints,
        cancel_action: Arc<AtomicBool>,
        progress: impl Fn(super::Progress) -> Result<(), &'static str> + Send + 'static,
    ) -> Result<Self, String> {
        let gate = Gate::new(cancel_action);
        let control = gate.clone();
        let thread = thread::Builder::new()
            .name("Glide listening".into())
            .spawn(move || {
                let outcome = run(pack, &control, &hints, &progress);
                control.finish(outcome.err());
                // A spoken stop or idle timeout can end input while the last
                // command is still running on the controller thread.
                let _ = progress(super::Progress::Stopped);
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
    pub fn next(&self, stop: &AtomicBool, cancel: &AtomicBool) -> Result<Option<Command>, String> {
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
    scope: Scope,
    result: mpsc::Receiver<Result<Transcript, &'static str>>,
}

#[derive(Default)]
struct Listening {
    endpoint: Endpoint,
    scope: Scope,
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
        let scope = self
            .scope
            .take()
            .filter(|scope| Some(*scope) == foreground());
        let (reply, result) = mpsc::channel();
        decoder()
            .try_send(Job::Decode {
                pack: pack.clone(),
                pcm,
                hints: hints.clone().bound(scope),
                aborted: abort.clone(),
                reply,
            })
            .map_err(|_| BUSY)?;
        self.pending.push_back(Pending {
            at: Instant::now(),
            scope,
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
            let scope = next.scope;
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
            if self.speech.accept(&mut s, text, at, scope) {
                *last = at;
            }
            gate.0.1.notify_all();
        }
        Ok(())
    }
}

fn run(
    pack: Pack,
    gate: &Gate,
    hints: &Hints,
    progress: impl Fn(super::Progress) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut abort = gate.state().aborted.clone();
    decoder()
        .try_send(Job::Warm(pack.clone(), abort.clone()))
        .map_err(|_| BUSY)?;
    let mut mic = super::start_capture(Recorder::open, || gate.state().stopped, &progress)?;
    let mut listening = Listening::default();
    let mut last = Instant::now();
    let mut samples = Vec::with_capacity(FRAME * super::BUFFERS);
    loop {
        if abort.load(Ordering::Acquire) {
            // Reset returns every queued buffer, so no queued words or
            // in-flight microphone frames can cross the pause boundary.
            samples.clear();
            mic.collect(&mut samples, true)?;
            samples.clear();
            listening = Listening::default();
            if !gate.state().stopped {
                progress(super::Progress::Paused)?;
            }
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
            // Pausing can interrupt the last worker startup or decode.
            let _ = decoder().try_send(Job::Warm(pack.clone(), abort.clone()));
            mic.next = 0;
            for &slot in &mic.buffers {
                mic.submit(slot)?;
            }
            // SAFETY: waveInReset released all slots and we requeued each exactly once.
            if unsafe { waveInStart(mic.input) } != 0 {
                return Err(MIC);
            }
            if !abort.load(Ordering::Acquire) {
                progress(super::Progress::Listening)?;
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
            let active = listening.endpoint.active;
            if let Some(pcm) = listening.endpoint.frame(frame) {
                listening.submit(&pack, gate, &abort, pcm, hints)?;
            } else if !active && listening.endpoint.active {
                listening.scope = foreground();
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
    previous: Option<(String, Instant, Scope)>,
    fragment: Option<(Transcript, Instant, Scope)>,
}
impl Utterances {
    fn accept(&mut self, s: &mut State, line: Transcript, at: Instant, mut scope: Scope) -> bool {
        let Transcript { text, mut language } = line;
        static STOP: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"^(?:(?:um+|uh+|oh|no|wait|okay|ok|actually|nei|vent)[, ]+)*(?:cancel|stop|never ?mind|forget it|forget that|avbryt|stopp|glem det)(?: that| it| this| det)?$").unwrap()
        });
        static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)^(?:no|nei|sorry|actually|wait|i mean|i meant|scratch that|make that|eller nei|unnskyld|jeg mente|jeg mener)(?:,| -|:)? (.{3,})$").unwrap()
        });
        static NAVIGATION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?i)^(?:open|go to|switch to|navigate to|take me to|åpne|gå til|bytt til)$",
            )
            .unwrap()
        });
        static DICTATION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?i)(?:^| )(?:skriv|write|type|paste|lim inn|a note|note to self|et notat|notat til meg selv|list with|liste med):?$",
            )
            .unwrap()
        });
        let plain = text.trim().trim_end_matches(['.', '!', '?', ',', '…', ' ']);
        let normalized = plain.to_lowercase();
        if STOP.is_match(&normalized) {
            s.cancel_action.store(true, Ordering::Release);
            s.stop(None);
            return false;
        }
        if matches!(
            normalized.as_str(),
            "stop listening"
                | "finish listening"
                | "slutt å lytte"
                | "stopp lytting"
                | "avslutt lyttingen"
        ) {
            s.stop(None);
            return false;
        }
        let fragment = self
            .fragment
            .take()
            .filter(|(_, since, _)| at.saturating_duration_since(*since) <= Duration::from_secs(6));
        // A deliberate stop always wins. Otherwise a short reply like "Takk"
        // is the requested text after "Skriv", not a pause before the next action.
        if normalized.is_empty()
            || (normalized == "er" || crate::natural::thinking(&text))
                && !fragment
                    .as_ref()
                    .is_some_and(|(prior, _, _)| DICTATION.is_match(&prior.text))
        {
            self.fragment = fragment.filter(|(_, _, prior)| *prior == scope);
            return false;
        }
        let mut joined = text;
        let mut split = false;
        if let Some((fragment, since, prior)) = fragment {
            if scope.is_none() || prior != scope {
                // Don't reinterpret a continuation in a different window.
                scope = None;
            } else if fragment.text.to_lowercase() == normalized {
                self.fragment = Some((fragment, since, prior));
                return false;
            } else if NAVIGATION.is_match(&fragment.text)
                && let Some(rest) = CORRECTION.captures(&joined)
            {
                // Restart an unfinished navigation request without changing a
                // previously queued command. Preserve literal dictated corrections.
                joined = rest[1].trim().to_owned();
                split = true;
            } else {
                language = fragment.language.or(language);
                joined = format!("{} {joined}", fragment.text);
                split = true;
            }
        }
        let replace = !split
            && scope.is_some()
            && s.commands.back().is_some_and(|last| last.scope == scope)
            && self.previous.as_ref().is_some_and(|(_, time, _)| {
                at.saturating_duration_since(*time) <= Duration::from_secs(6)
            });
        let corrected = if replace && let Some(rest) = CORRECTION.captures(&joined) {
            joined = rest[1].trim().to_owned();
            true
        } else {
            false
        };
        let plain = joined
            .trim()
            .trim_end_matches(['.', '!', '?', ',', '…', ' ']);
        let key = plain.to_lowercase();
        if scope.is_some() && crate::natural::incomplete(&joined) {
            if corrected {
                s.commands.pop_back();
                self.previous = None;
            }
            self.fragment = Some((
                Transcript {
                    text: plain.to_owned(),
                    language,
                },
                at,
                scope,
            ));
            return true;
        }
        // Compare complete commands. Comparing only the final fragment let
        // repeated split requests run twice and could suppress a new command.
        if !super::valid_text(&joined)
            || !corrected
                && self.previous.as_ref().is_some_and(|(last, time, prior)| {
                    *prior == scope
                        && *last == key
                        && at.saturating_duration_since(*time) < Duration::from_secs(3)
                })
        {
            return false;
        }
        self.previous = Some((key, at, scope));
        if corrected {
            s.commands.pop_back();
        }
        s.commands.push_back(Command {
            line: Transcript {
                text: joined,
                language,
            },
            scope,
            // Removing "Wait," or "Nei," can turn a correction into an
            // apparent send command. Apply the same review as a split request.
            joined: split || corrected,
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const APP: Scope = Some((1, 2));
    fn command(text: &str, joined: bool) -> Command {
        Command {
            line: line(text),
            scope: APP,
            joined,
        }
    }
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
            listening.pending.push_back(Pending {
                at: last,
                scope: APP,
                result,
            });
        }
        second.send(Ok(line("Open Notepad"))).unwrap();
        listening.drain(&gate, &cancel, &mut last).unwrap();
        assert!(gate.state().commands.is_empty());
        first.send(Ok(line("Show calendar"))).unwrap();
        listening.drain(&gate, &cancel, &mut last).unwrap();
        assert_eq!(
            gate.state().commands,
            [
                command("Show calendar", false),
                command("Open Notepad", false)
            ]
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
            "Åpne e-post!",
        ] {
            u.accept(&mut state, line(text), t, APP);
        }
        assert_eq!(
            state.commands,
            [
                command("Search for cute cats", true),
                command("åpne e-post.", true)
            ]
        );
        u.accept(&mut state, line("Stopp"), t, APP);
        assert!(state.stopped && state.commands.is_empty());
    }
    #[test]
    fn corrected_sends_always_take_the_split_message_review_path() {
        let t = Instant::now();
        for (prior, correction, expected) in [
            ("Open Teams", "Wait, send it", "send it"),
            ("Åpne Teams", "Nei, send den", "send den"),
            ("Send it", "Wait, send it", "send it"),
        ] {
            let mut u = Utterances::default();
            let mut s = State::default();
            u.accept(&mut s, line(prior), t, APP);
            u.accept(&mut s, line(correction), t, APP);
            assert_eq!(s.commands, [command(expected, true)]);
            assert!(crate::messages::matches(&s.commands[0].line.text));
        }
    }

    #[test]
    fn short_dictation_consumes_its_fragment_and_stop_still_cancels() {
        let t = Instant::now();
        for (prefix, literal) in [("Skriv", "Takk"), ("Type", "Thanks"), ("Write", "Okay")] {
            let mut u = Utterances::default();
            let mut s = State::default();
            for text in [prefix, literal, "Åpne Teams"] {
                u.accept(&mut s, line(text), t, APP);
            }
            assert_eq!(
                s.commands,
                [
                    command(&format!("{prefix} {literal}"), true),
                    command("Åpne Teams", false)
                ]
            );
            u.accept(&mut s, line(prefix), t, APP);
            u.accept(&mut s, line("Stopp"), t, APP);
            assert!(s.stopped && s.commands.is_empty());
        }
    }

    #[test]
    fn split_commands_are_deduplicated_only_after_assembly() {
        let mut u = Utterances::default();
        let mut s = State::default();
        let t = Instant::now();
        for text in [
            "Åpne",
            "Åpne",
            "Teams.",
            "Åpne",
            "Teams!",
            "Åpne Teams",
            "Skriv",
            "Teams",
        ] {
            u.accept(&mut s, line(text), t, APP);
        }
        assert_eq!(
            s.commands,
            [command("Åpne Teams.", true), command("Skriv Teams", true)]
        );
        u.accept(&mut s, line("Skriv Teams"), t + Duration::from_secs(4), APP);
        assert_eq!(s.commands.len(), 3);
    }

    #[test]
    fn correcting_partial_navigation_preserves_queued_work_and_dictation() {
        let mut u = Utterances::default();
        let mut s = State::default();
        let t = Instant::now();
        for text in [
            "Vis kalenderen",
            "Åpne",
            "Nei, åpne Teams.",
            "Skriv",
            "Nei, jeg kan ikke.",
        ] {
            u.accept(&mut s, line(text), t, APP);
        }
        assert_eq!(
            s.commands,
            [
                command("Vis kalenderen", false),
                command("åpne Teams.", true),
                command("Skriv Nei, jeg kan ikke.", true)
            ]
        );
    }

    #[test]
    fn window_changes_and_literal_messages_break_fragment_assembly() {
        let mut u = Utterances::default();
        let mut s = State::default();
        let t = Instant::now();
        u.accept(&mut s, line("Skriv"), t, APP);
        u.accept(&mut s, line("åpne Teams"), t, Some((1, 3)));
        assert_eq!(s.commands.len(), 1);
        assert_eq!(s.commands[0].line.text, "åpne Teams");
        assert_eq!(s.commands[0].scope, None);
        u.accept(&mut s, line("Write a message to"), t, APP);
        u.accept(&mut s, line("Open Notepad"), t, APP);
        assert_eq!(s.commands[1], command("Write a message to", false));
        assert_eq!(s.commands[2], command("Open Notepad", false));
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
            APP,
        );
        u.accept(
            &mut state,
            Transcript {
                text: "Teams".into(),
                language: Some(English),
            },
            t,
            APP,
        );
        u.accept(
            &mut state,
            Transcript {
                text: "Show calendar".into(),
                language: Some(English),
            },
            t,
            APP,
        );
        assert_eq!(state.commands[0].line.language, Some(Norwegian));
        assert_eq!(state.commands[1].line.language, Some(English));
        u.accept(
            &mut state,
            Transcript {
                text: "Nei, åpne e-post".into(),
                language: Some(Norwegian),
            },
            t,
            APP,
        );
        assert_eq!(state.commands.len(), 2);
        assert_eq!(state.commands[1].line.language, Some(Norwegian));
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
        gate.state()
            .commands
            .push_back(command("Open calculator", false));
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
        gate.state()
            .commands
            .push_back(command("Open my calendar", false));
        assert_eq!(
            stream.next(&no, &no).unwrap(),
            Some(command("Open my calendar", false))
        );
        gate.stop();
        assert!(stream.next(&no, &no).unwrap().is_none());
    }
    #[test]
    fn spoken_cancel_prevents_the_next_write_and_clears_queued_commands() {
        for phrase in ["Avbryt!", "Stopp", "Cancel.", "Never mind"] {
            let cancel = Arc::new(AtomicBool::new(false));
            let gate = Gate::new(cancel.clone());
            let aborted = gate.state().aborted.clone();
            gate.state()
                .commands
                .push_back(command("Open calculator", false));
            let (ready_tx, ready) = mpsc::sync_channel(0);
            let (release_tx, release) = mpsc::sync_channel(0);
            let executor = thread::spawn(move || {
                let mut writes = Vec::new();
                ready_tx.send(()).unwrap();
                release.recv().unwrap();
                if !cancel.load(Ordering::Acquire) {
                    writes.push("mock write");
                }
                writes
            });
            ready.recv().unwrap();
            let (tx, result) = mpsc::channel();
            let mut listening = Listening::default();
            listening.pending.push_back(Pending {
                at: Instant::now(),
                scope: APP,
                result,
            });
            tx.send(Ok(line(phrase))).unwrap();
            listening
                .drain(&gate, &aborted, &mut Instant::now())
                .unwrap();
            release_tx.send(()).unwrap();
            assert!(executor.join().unwrap().is_empty(), "{phrase}");
            assert!(gate.state().commands.is_empty());
            assert!(gate.state().stopped);
        }
    }

    #[test]
    fn ending_listening_preserves_the_active_task() {
        for phrase in ["Finish listening", "Stop listening.", "Slutt å lytte"] {
            let cancel = Arc::new(AtomicBool::new(false));
            let gate = Gate::new(cancel.clone());
            Utterances::default().accept(&mut gate.state(), line(phrase), Instant::now(), APP);
            assert!(gate.state().stopped, "{phrase}");
            assert!(!cancel.load(Ordering::Acquire));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        Gate::new(cancel.clone()).stop();
        assert!(!cancel.load(Ordering::Acquire));
    }

    #[test]
    fn cancellation_drops_the_remaining_queue() {
        let stream = fake();
        stream
            .gate
            .state()
            .commands
            .push_back(command("old", false));
        assert!(
            stream
                .next(&AtomicBool::new(false), &AtomicBool::new(true))
                .unwrap()
                .is_none()
        );
        assert!(stream.gate.state().commands.is_empty());
    }
}
