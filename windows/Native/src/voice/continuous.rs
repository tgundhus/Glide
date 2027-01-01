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
const FRAGMENT_LIMIT: Duration = Duration::from_secs(6);
const TICK: Duration = Duration::from_millis(12);

pub(super) type Scope = Option<(isize, u32)>;

// No titles, process inspection or UI Automation on the capture thread.
// The session verifies the live target again before dispatch.
pub(super) fn foreground() -> Scope {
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

// Once a capture loses its target, later samples cannot restore it.
pub(super) fn observe(scope: &mut Scope, current: impl FnOnce() -> Scope) {
    if scope.is_some() && *scope != current() {
        *scope = None;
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
    #[cfg(test)]
    pub(crate) fn is_stopped(&self) -> bool {
        self.state().stopped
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

#[derive(Clone, Copy)]
struct Onset {
    started: Instant,
    scope: Scope,
}

struct Pending {
    at: Instant,
    onset: Onset,
    result: mpsc::Receiver<Result<Transcript, &'static str>>,
}

#[derive(Default)]
struct Listening {
    endpoint: Endpoint,
    onset: Option<Onset>,
    pending: VecDeque<Pending>,
    speech: Utterances,
}
impl Listening {
    fn frame(
        &mut self,
        frame: &[i16; FRAME],
        current: impl FnOnce() -> Scope,
    ) -> Option<(Vec<i16>, Onset)> {
        let pcm = self.endpoint.frame(frame);
        if !self.endpoint.active && self.endpoint.recent == 0 && pcm.is_none() {
            self.onset = None;
            return None;
        }
        // Bind from the first voiced frame, before the endpoint confirms
        // speech. A focus change is final even if the user switches back.
        if let Some(onset) = self.onset.as_mut() {
            observe(&mut onset.scope, current);
        } else {
            self.onset = Some(Onset {
                started: Instant::now(),
                scope: current(),
            });
        }
        Some((pcm?, self.onset.take()?))
    }

    fn expired(&self, quiet: Duration) -> bool {
        // Don't cut off the last phrase just because it crossed the idle
        // boundary. A hot microphone or slow decoder cannot extend it forever.
        quiet >= QUIET_LIMIT
            && ((self.pending.is_empty() && (!self.endpoint.active || self.endpoint.overflow))
                || quiet >= QUIET_LIMIT + Duration::from_secs(31) + DECODE_LIMIT)
    }

    fn check_targets(&mut self, gate: &Gate, current: impl FnOnce() -> Scope) {
        // A long continuation may have started before the pause expired.
        if self.onset.is_none()
            && self.pending.is_empty()
            && self
                .speech
                .fragment
                .as_ref()
                .is_some_and(|(_, at, _)| at.elapsed() > FRAGMENT_LIMIT)
        {
            self.speech.fragment = None;
        }
        let mut s = gate.state();
        // The driver can wake us between complete frames. A focus change
        // observed then must also invalidate the phrase still being recorded.
        let mut targets = self
            .onset
            .iter_mut()
            .map(|onset| &mut onset.scope)
            .chain(self.pending.iter_mut().map(|p| &mut p.onset.scope))
            .chain(self.speech.fragment.iter_mut().map(|(_, _, scope)| scope))
            .chain(s.commands.iter_mut().map(|command| &mut command.scope))
            .filter(|scope| scope.is_some())
            .peekable();
        // Read once for all queued work. Fully idle sessions do no lookup.
        if targets.peek().is_some() {
            let scope = current();
            for target in targets {
                observe(target, || scope);
            }
        }
    }

    fn submit(
        &mut self,
        pack: &Pack,
        gate: &Gate,
        abort: &Arc<AtomicBool>,
        pcm: Vec<i16>,
        onset: Onset,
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
                hints: hints.clone().bound(onset.scope),
                aborted: abort.clone(),
                reply,
            })
            .map_err(|_| BUSY)?;
        self.pending.push_back(Pending {
            at: Instant::now(),
            onset,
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
        let pending = self.pending.len();
        if pending == 0 || abort.load(Ordering::Acquire) {
            return Ok(());
        }
        // An already decoded stop or correction must be applied before the
        // controller can take an earlier command from the same burst. Only
        // poll ready results while holding the lock, never wait for a decode.
        let mut state = gate.state();
        if state.stopped || state.pauses > 0 || abort.load(Ordering::Acquire) {
            return Ok(());
        }
        let outcome = self.drain_ready(&mut state, abort, last);
        if let Err(reason) = outcome {
            state.stop(Some(reason));
        }
        if state.stopped || self.pending.len() != pending {
            gate.0.1.notify_all();
        }
        outcome
    }

    fn drain_ready(
        &mut self,
        state: &mut State,
        abort: &AtomicBool,
        last: &mut Instant,
    ) -> Result<(), &'static str> {
        while let Some(next) = self.pending.front() {
            let at = next.at;
            let onset = next.onset;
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
                    // Unknown words can belong to a pending dictation. Do not
                    // join across them or dispatch its tail on its own.
                    if let Some((_, _, scope)) = &mut self.speech.fragment {
                        *scope = None;
                    }
                    continue;
                }
                Ok(other) => other?,
            };
            self.pending.pop_front();
            if self.speech.accept_recording(state, text, at, onset) {
                *last = at;
            }
            if state.stopped {
                break;
            }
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
        let target = std::cell::OnceCell::new();
        let current = || *target.get_or_init(foreground);
        for frame in samples[..n].as_chunks::<FRAME>().0 {
            if let Some((pcm, onset)) = listening.frame(frame, current) {
                listening.submit(&pack, gate, &abort, pcm, onset, hints)?;
            }
        }
        samples.drain(..n);
        listening.check_targets(gate, current);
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

fn plain_command(text: &str) -> &str {
    text.trim().trim_end_matches(['.', '!', '?', ',', '…', ' '])
}

// Split dictation adds quotes to protect the literal from earlier planners.
// An echo may omit them. Never equate a list, note or named field with
// direct insertion merely because its words match the quoted payload.
fn same_dictation(first: &str, second: &str) -> bool {
    fn equivalent(quoted: &str, other: &str) -> bool {
        let quoted = plain_command(quoted);
        let Some(body) = quoted
            .strip_prefix("type «")
            .or_else(|| quoted.strip_prefix("skriv «"))
            .and_then(|rest| rest.strip_suffix('»'))
        else {
            return false;
        };
        // “Type Hello.” loses the period during command parsing. Strip
        // only that same suffix from the quoted payload, never a different one.
        let command = other.trim_end_matches(['.', '!', ' ']);
        let expected = body.strip_suffix(&other[command.len()..]).unwrap_or(body);
        crate::navigation::Request::writes_literal(command, expected)
            && !crate::messages::matches(command)
            && crate::natural::normalize(command) == command
            && crate::plan::parse(command).is_none()
    }
    equivalent(first, second) || equivalent(second, first)
}

#[derive(Default)]
struct Utterances {
    previous: Option<(String, Instant, Scope)>,
    fragment: Option<(Transcript, Instant, Scope)>,
}
impl Utterances {
    #[cfg(test)]
    fn accept(&mut self, s: &mut State, line: Transcript, at: Instant, scope: Scope) -> bool {
        self.accept_recording(s, line, at, Onset { started: at, scope })
    }

    fn accept_recording(
        &mut self,
        s: &mut State,
        line: Transcript,
        at: Instant,
        onset: Onset,
    ) -> bool {
        if s.stopped {
            return false;
        }
        let Onset { started, mut scope } = onset;
        let Transcript { text, mut language } = line;
        // A pause after “don't” can make the next recording look like a
        // complete, affirmative command. Stop before fragment expiry, focus
        // checks or correction handling can separate it from the negation.
        // A repeated stop can precede another stop or a negation. Require
        // a complete control after it so "stop listening" stays distinct.
        static CANCEL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"^(?:(?:glide|um+|uh+|oh|no|wait|okay|ok|actually|sorry|i mean|i meant|scratch that|make that|",
                r"please|can you|could you|would you|nei|vent|eller nei|unnskyld|jeg mente|jeg mener|",
                r"vennligst|vær så snill|kan du|vil du|du må|du skal|",
                r"(?:stopp?|cancel|avbryt)(?: that| it| this| det| den| dette)?)[ ,.:;!?…–—-]+)*",
                r"(?:(?:cancel (?:sending|(?:the|this|that) (?:message|e-?mail))|",
                r"avbryt (?:melding(?:en|a)|sending(?:en|a)?|e-?posten)|",
                r"cancel|stop|never ?mind|forget it|forget that|avbryt|stopp|glem det|dropp det|",
                r"la (?:det |den )?være|gjør det ikke|gjer det ikkje)",
                r"(?: that| it| this| det| den| dette)?(?:[ ,.:;!?…–—-]+(?:now|nå|please|takk)){0,2}$",
                r"|(?:do +not|do *n['’ ]?t|not|never|ikke|ikkje|aldri)",
                r"(?:[ ,.:;!?…–—-]*$|[ ,.:;!?…–—-]+(?:please|takk|send(?:e)?|write|type|paste|reply|tell|ask|",
                r"message|text|share|post|open|click|press|go|call|hit (?:the )?send|do (?:it|that|this|anything)|",
                r"e-?mail|record|start (?:recording|(?:a |the )?meeting recording)|",
                r"ta opp|starte? (?:møte)?opptak(?:et)?|",
                r"skriv|lim|svar|spør|del|åpne|klikk|trykk|gå|gjør|gjer|ring)\b))"
            )).unwrap()
        });
        static END_LISTENING: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"^(?:(?:stop|finish) listening|(?:slutte?|stoppe?) å lytt[ea]|",
                r"(?:stoppe?|avslutte?) lytting(?:en|a)?)",
                r"(?:[ ,.:;!?…–—-]+(?:now|nå|please|thanks|takk|vær så snill)){0,2}$"
            ))
            .unwrap()
        });
        static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)^(?:no|nei|sorry|actually|wait|i mean|i meant|scratch that|make that|eller nei|unnskyld|jeg mente|jeg mener)(?:,| -|:)? (.{3,})$").unwrap()
        });
        static DICTATION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?i)(?:^| )(?:skriv|write|type|paste|lim inn|a note|note to self|et notat|notat til meg selv|list with|liste med):?$",
            )
            .unwrap()
        });
        let normalized = plain_command(&text).to_lowercase();
        // Apply the same wake words and polite lead-ins as command routing,
        // only for recognizing controls. Keep the original transcript intact.
        let phrase = normalized.trim_end_matches([' ', ':', ';', '–', '—', '-']);
        let control = crate::natural::control_phrase(phrase);
        if CANCEL.is_match(phrase) || (control.len() < phrase.len() && CANCEL.is_match(control)) {
            s.cancel_action.store(true, Ordering::Release);
            s.stop(None);
            return false;
        }
        if END_LISTENING.is_match(control) {
            s.stop(None);
            return false;
        }
        // Limit the pause between utterances, not the duration of the
        // following dictation. Its words may look like a separate command.
        let fragment = self
            .fragment
            .take()
            .filter(|(_, since, _)| started.saturating_duration_since(*since) <= FRAGMENT_LIMIT);
        // A deliberate stop always wins. Otherwise a short reply like "Takk"
        // is the requested text after "Skriv", not a pause before the next action.
        if normalized.is_empty()
            || (normalized == "er" || crate::natural::thinking(&text))
                && !fragment.as_ref().is_some_and(|(prior, _, _)| {
                    DICTATION.is_match(&prior.text) || crate::natural::dictation_intro(&prior.text)
                })
        {
            self.fragment = fragment;
            if let Some((_, _, prior)) = &mut self.fragment {
                observe(prior, || scope);
            }
            return false;
        }
        let mut joined = text;
        let mut split = false;
        if let Some((fragment, since, prior)) = fragment {
            if scope.is_none() || prior != scope {
                // Don't reinterpret a continuation in a different window.
                scope = None;
            } else if fragment.text.to_lowercase() == normalized
                && !crate::natural::dictation_intro(&fragment.text)
            {
                self.fragment = Some((fragment, since, prior));
                return false;
            } else if crate::natural::navigation_intro(&fragment.text)
                && let Some(rest) = CORRECTION.captures(&joined)
            {
                // Restart an unfinished navigation request without changing a
                // previously queued command. Preserve literal dictated corrections.
                joined = rest[1].trim().to_owned();
                split = true;
            } else {
                language = fragment.language.or(language);
                let original = format!("{} {joined}", fragment.text);
                joined = if crate::natural::dictation_intro(&fragment.text) {
                    // Never turn an apparent send into an affirmative write.
                    // Preserve the original request for review if uncertain.
                    if !crate::messages::matches(&joined)
                        && !crate::messages::matches(&original)
                        && let Some(literal) =
                            crate::natural::split_dictation(&fragment.text, &joined)
                    {
                        literal
                    } else {
                        scope = None;
                        original
                    }
                } else {
                    original
                };
                split = true;
            }
        }
        let replace = !split
            && scope.is_some()
            && s.commands.back().is_some_and(|last| last.scope == scope)
            && self.previous.as_ref().is_some_and(|(_, time, _)| {
                started.saturating_duration_since(*time) <= FRAGMENT_LIMIT
            });
        let corrected = if replace && let Some(rest) = CORRECTION.captures(&joined) {
            joined = rest[1].trim().to_owned();
            true
        } else {
            false
        };
        if scope.is_some() && crate::natural::incomplete(&joined) {
            if corrected {
                s.commands.pop_back();
                self.previous = None;
            }
            let mut prefix = plain_command(&joined);
            if prefix.ends_with(':') && crate::natural::navigation_intro(prefix) {
                prefix = prefix.trim_end_matches([':', ' ']);
            }
            self.fragment = Some((
                Transcript {
                    text: prefix.to_owned(),
                    language,
                },
                at,
                scope,
            ));
            return true;
        }
        // Compare complete commands. Comparing only the final fragment let
        // repeated split requests run twice and could suppress a new command.
        let key = joined.trim().to_lowercase();
        if !super::valid_text(&joined)
            || !corrected
                && self.previous.as_ref().is_some_and(|(last, time, prior)| {
                    *prior == scope
                        && at.saturating_duration_since(*time) < Duration::from_secs(3)
                        && (*last == key
                            || plain_command(last) == plain_command(&key)
                                && !crate::navigation::Request::different_writes(last, &key)
                            || same_dictation(last, &key))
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
                onset: Onset {
                    started: last,
                    scope: APP,
                },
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
    fn an_already_decoded_failure_or_stop_never_publishes_partial_work() {
        for end in [Err(FAILED), Ok(line("Cancel"))] {
            let failure = end.is_err();
            let mut listening = Listening::default();
            let gate = Gate::default();
            let abort = gate.state().aborted.clone();
            let mut last = Instant::now();
            for answer in [Ok(line("Open Calculator")), end] {
                let (reply, result) = mpsc::channel();
                reply.send(answer).unwrap();
                listening.pending.push_back(Pending {
                    at: last,
                    onset: Onset {
                        started: last,
                        scope: APP,
                    },
                    result,
                });
            }
            let result = listening.drain(&gate, &abort, &mut last);
            assert_eq!(result.is_err(), failure);
            let state = gate.state();
            assert!(state.stopped && state.commands.is_empty());
            assert_eq!(state.error, failure.then_some(FAILED));
            assert_eq!(state.cancel_action.load(Ordering::Acquire), !failure);
        }
    }

    #[test]
    fn a_missing_middle_of_dictation_requires_review_of_the_tail() {
        let mut listening = Listening::default();
        let gate = Gate::default();
        let mut last = Instant::now();
        for answer in [Ok(line("Type")), Err(QUIET), Ok(line("Send it"))] {
            let (reply, result) = mpsc::channel();
            listening.pending.push_back(Pending {
                at: last,
                onset: Onset {
                    started: last,
                    scope: APP,
                },
                result,
            });
            reply.send(answer).unwrap();
        }
        listening
            .drain(&gate, &AtomicBool::new(false), &mut last)
            .unwrap();
        let state = gate.state();
        assert_eq!(state.commands.len(), 1);
        assert_eq!(state.commands[0].line.text, "Send it");
        assert!(state.commands[0].scope.is_none());
    }

    #[test]
    fn a_switch_while_decoding_downgrades_the_result_to_review() {
        let mut listening = Listening::default();
        let gate = Gate::default();
        listening.check_targets(&gate, || panic!("no pending commands"));
        let mut last = Instant::now();
        let (reply, result) = mpsc::channel();
        listening.pending.push_back(Pending {
            at: last,
            onset: Onset {
                started: last,
                scope: APP,
            },
            result,
        });
        listening.check_targets(&gate, || Some((1, 3)));
        listening.check_targets(&gate, || APP);
        reply.send(Ok(line("Open Teams"))).unwrap();
        listening
            .drain(&gate, &AtomicBool::new(false), &mut last)
            .unwrap();
        assert!(gate.state().commands[0].scope.is_none());
    }

    #[test]
    fn transient_focus_changes_clear_the_capture_scope_until_the_next_phrase() {
        let mut listening = Listening::default();
        for _ in 0..32 {
            assert!(
                listening
                    .frame(&[0; FRAME], || panic!("idle lookup"))
                    .is_none()
            );
        }
        // Switch during detection, during speech, or during the final pause.
        for change in [Some(0), Some(3), Some(9), Some(30), None] {
            let mut recording = None;
            for i in 0..52 {
                let level = if i < 12 { 1400 } else { 0 };
                recording = listening.frame(&[level; FRAME], || {
                    if Some(i) == change { Some((2, 3)) } else { APP }
                });
            }
            let (_, onset) = recording.unwrap();
            assert_eq!(onset.scope, if change.is_some() { None } else { APP });
            assert!(listening.onset.is_none());
        }
    }

    #[test]
    fn a_focus_change_between_frames_invalidates_the_active_phrase() {
        let gate = Gate::default();
        let mut listening = Listening::default();
        for level in [5200, 1800, 1200, 1900, 1400, 2200, 1700, 1100] {
            assert!(listening.frame(&[level; FRAME], || APP).is_none());
        }
        listening.check_targets(&gate, || Some((2, 3)));
        listening.check_targets(&gate, || APP);
        let (pcm, onset) = (0..40)
            .find_map(|_| listening.frame(&[0; FRAME], || APP))
            .unwrap();
        assert!(speech(&pcm));
        assert!(onset.scope.is_none());
        listening.speech.accept_recording(
            &mut gate.state(),
            line("Open Teams"),
            Instant::now(),
            onset,
        );
        assert!(gate.state().commands[0].scope.is_none());
    }

    #[test]
    fn spoken_cancellation_survives_transcriber_punctuation() {
        for phrase in [
            "Wait. Cancel that!",
            "No — stop. Please.",
            "Hei Glide, nei! Stopp!",
            "Vent… avbryt den, takk.",
            "Stop! Stop!",
            "Stopp, stopp!",
            "Stop! Don't send it.",
            "Stopp! Ikke send.",
            "Stop it! Stop! Please don't send it.",
            "Hei Glide, avbryt! Stopp! Ikkje send.",
            "Wait. Cancel! Never mind.",
        ] {
            let mut state = State::default();
            let mut speech = Utterances::default();
            let now = Instant::now();
            speech.accept(&mut state, line("Send it"), now, APP);
            speech.accept(&mut state, line(phrase), now, APP);
            assert!(state.cancel_action.load(Ordering::Acquire), "{phrase}");
            assert!(state.stopped && state.commands.is_empty(), "{phrase}");
        }
        for phrase in [
            "Type Wait. Cancel that!",
            "Skriv til Kari: Nei! Stopp!",
            "Type Stop! Don't send it.",
            "Skriv Stopp! Ikke send.",
            "Stopwatch",
        ] {
            let mut state = State::default();
            Utterances::default().accept(&mut state, line(phrase), Instant::now(), APP);
            assert_eq!(state.commands, [command(phrase, false)]);
            assert!(!state.cancel_action.load(Ordering::Acquire));
        }
    }

    #[test]
    fn explicit_delivery_and_call_stops_cancel_active_and_queued_work() {
        for phrase in [
            "Stop! Don't hit send.",
            "Stop, don’t do anything!",
            "Cancel the message.",
            "Hei Glide, avbryt meldingen, takk!",
            "Stopp! Ikke ring.",
            "Stopp, ikkje ring Kari!",
        ] {
            let active = Arc::new(AtomicBool::new(false));
            let gate = Gate::new(active.clone());
            let mut state = gate.state();
            state.commands.push_back(command("Send it", false));
            Utterances::default().accept(&mut state, line(phrase), Instant::now(), APP);
            assert!(active.load(Ordering::Acquire), "{phrase}");
            assert!(state.stopped && state.commands.is_empty(), "{phrase}");
        }
        for phrase in [
            "Type Cancel the message.",
            "Skriv Stopp! Ikke ring.",
            "Send til Kari: «Avbryt meldingen»",
        ] {
            let mut state = State::default();
            Utterances::default().accept(&mut state, line(phrase), Instant::now(), APP);
            assert_eq!(state.commands, [command(phrase, false)]);
            assert!(!state.cancel_action.load(Ordering::Acquire));
        }
    }

    #[test]
    fn polite_listening_stops_drop_queued_work_and_keep_the_active_task() {
        for phrase in [
            "Stop listening, please.",
            "Hey, Glide: stop listening now, thanks!",
            "Could you finish listening, please?",
            "Hei Glide, stopp å lytte:",
            "Slutt å lytte, takk!",
            "Kan du slutte å lytte nå, takk?",
            "Avslutt lyttingen nå.",
        ] {
            let mut state = State::default();
            state.commands.push_back(command("Open Calculator", false));
            Utterances::default().accept(&mut state, line(phrase), Instant::now(), APP);
            assert!(state.stopped && state.commands.is_empty(), "{phrase}");
            assert!(!state.cancel_action.load(Ordering::Acquire), "{phrase}");
        }
    }

    #[test]
    fn explicit_recording_and_delivery_negations_cancel_active_and_queued_work() {
        for phrase in [
            "Don't record this.",
            "Please do not start recording.",
            "Ikke ta opp møtet.",
            "Hei Glide, ikke start opptak.",
            "Ikkje start møteopptaket!",
            "Don’t email Alex.",
            "Cancel sending.",
            "Avbryt sendingen nå, takk!",
        ] {
            let mut state = State::default();
            state
                .commands
                .push_back(command("Record this meeting", false));
            Utterances::default().accept(&mut state, line(phrase), Instant::now(), APP);
            assert!(state.stopped && state.commands.is_empty(), "{phrase}");
            assert!(state.cancel_action.load(Ordering::Acquire), "{phrase}");
        }
        for phrase in [
            "Stop recording.",
            "Slutt å ta opp møtet.",
            "How do I stop listening?",
            "Stop listening to music.",
            "Type «Stop listening now»",
            "Write Don't record this.",
            "Skriv til Kari: Avbryt sendingen.",
        ] {
            let mut state = State::default();
            Utterances::default().accept(&mut state, line(phrase), Instant::now(), APP);
            assert_eq!(state.commands, [command(phrase, false)]);
            assert!(!state.stopped && !state.cancel_action.load(Ordering::Acquire));
        }
    }

    #[test]
    fn negative_prefixes_stop_even_if_the_tail_looks_like_a_new_command() {
        for prefix in [
            "Do not",
            "Hey Glide, don't",
            "Hello Glide, don't",
            "Hei Glide, jeg vil at du skal ikke",
            "Hello, Glide: please do not",
            "Hey, Glide, don't",
            "Hey Glide: don't",
            "Wait, hey Glide, don't",
            "Hei, Glide: ikke send",
            "Hei Glide, ikke",
            "Hey Glide, would you please not",
            "Hei Glide, kan du ikke sende",
            "Hey Glide, don’t do that!",
            "Hei Glide, ikke gjør det",
            "Hei Glide, la det være",
            "Glide, gjer det ikkje",
            "Don t",
            "Don't",
            "Don’t!",
            "Dont",
            "Do not send",
            "No, don't send",
            "Please don’t send",
            "I meant, do not",
            "Ikke",
            "Ikkje",
            "Ikke send",
            "Nei, ikke send",
            "Jeg mente, ikke",
            "Aldri send",
        ] {
            let mut u = Utterances::default();
            let mut state = State::default();
            let t = Instant::now();
            u.accept(&mut state, line("Open Teams"), t, APP);
            u.accept(&mut state, line(prefix), t, APP);
            assert!(
                state.stopped && state.cancel_action.load(Ordering::Acquire),
                "{prefix}"
            );
            for text in [
                "Send a message to Anna Berg on Teams: Hello",
                "Send en melding til Kari Nilsen på Teams: Hei",
                "Actually, send it",
            ] {
                u.accept(&mut state, line(text), t + Duration::from_secs(1), APP);
            }
            assert!(state.commands.is_empty(), "{prefix}");
        }
        for text in [
            "Don't you agree?",
            "Hey Glide, don't you agree?",
            "No",
            "Nei",
            "Write to Anna: Hey Glide, don't",
            "Type do not send",
            "Skriv til Kari: Ikke send",
        ] {
            let mut state = State::default();
            Utterances::default().accept(&mut state, line(text), Instant::now(), APP);
            assert_eq!(state.commands, [command(text, false)]);
            assert!(!state.stopped);
        }
    }

    #[test]
    fn negation_survives_unrecognized_audio_and_a_later_change_of_window() {
        let gate = Gate::default();
        let aborted = gate.state().aborted.clone();
        let mut listening = Listening::default();
        let mut now = Instant::now();
        for (answer, scope) in [
            (Ok(line("Ikke send")), APP),
            (Err(QUIET), None),
            (
                Ok(line("Send en melding til Kari på Teams: Hei")),
                Some((2, 3)),
            ),
        ] {
            let (reply, result) = mpsc::channel();
            reply.send(answer).unwrap();
            listening.pending.push_back(Pending {
                at: now,
                onset: Onset {
                    started: now,
                    scope,
                },
                result,
            });
        }
        listening.drain(&gate, &aborted, &mut now).unwrap();
        assert!(aborted.load(Ordering::Acquire));
        assert!(gate.state().commands.is_empty());
    }

    #[test]
    fn queued_commands_and_waiting_fragments_cannot_rebind_after_a_focus_change() {
        let mut listening = Listening::default();
        let gate = Gate::default();
        let t = Instant::now();
        for text in ["Open Teams", "Skriv"] {
            listening
                .speech
                .accept(&mut gate.state(), line(text), t, APP);
        }
        listening.check_targets(&gate, || Some((1, 3)));
        listening.check_targets(&gate, || APP);
        listening
            .speech
            .accept(&mut gate.state(), line("Hei"), t, APP);
        let state = gate.state();
        assert_eq!(state.commands.len(), 2);
        assert!(state.commands.iter().all(|command| command.scope.is_none()));
    }

    #[test]
    fn split_dictation_only_writes_the_second_utterance() {
        // These complete, single-utterance commands still request a list.
        for request in [
            "Write shopping list: bread and milk",
            "Skriv handleliste: melk",
        ] {
            assert!(matches!(
                crate::plan::parse(request).as_deref(),
                Some([crate::plan::Step::Launch(_), crate::plan::Step::Note(_)])
            ));
        }
        let t = Instant::now();
        for (intro, payload) in [
            ("Type the following:", "See you at five."),
            ("Skriv følgende:", "Vi ses!"),
            ("Type this", "This is important."),
            ("Dikter", "Hyggelig å se deg."),
            ("Write down", "I am in the search box"),
            ("Skriv ned", "Vi ses i morgen."),
            ("Write", "shopping list: bread and milk"),
            ("Skriv", "handleliste: melk"),
            ("Type", "in Notepad: text"),
            ("Write", "an email about tomorrow"),
            (
                "Hey, Glide: type the following",
                "A note in the title field",
            ),
            ("Skriv dette", "Takk"),
            ("Type", "Type"),
        ] {
            let mut u = Utterances::default();
            let mut state = State::default();
            u.accept(&mut state, line(intro), t, APP);
            u.accept(&mut state, line(payload), t + Duration::from_secs(1), APP);
            assert_eq!(state.commands.len(), 1, "{intro}");
            let cmd = &state.commands[0];
            assert!(cmd.joined && cmd.scope == APP, "{intro}");
            let text = crate::natural::normalize(&cmd.line.text);
            assert_eq!(text, cmd.line.text);
            assert!(!crate::messages::matches(&text), "{text}");
            assert!(!crate::mail::matches(&text), "{text}");
            assert!(crate::plan::parse(&text).is_none(), "{text}");
            assert!(
                crate::navigation::Request::writes_literal(&text, payload),
                "{text}"
            );
        }
    }

    #[test]
    fn split_dictation_uses_the_pause_before_speech_and_preserves_review() {
        let t = Instant::now();
        let end = t + Duration::from_secs(15);
        for (prefix, body) in [
            (
                "Type the following:",
                "Send a message to Anna Berg on Teams: Hello",
            ),
            ("Write the following", "Send it"),
            ("Hey, Glide: type the following", "Send it"),
            ("Hello Glide, write the following", "Send it"),
            ("Type this", "Send it"),
            (
                "Skriv følgende:",
                "Send en melding til Kari Nilsen på Teams: Hei",
            ),
            ("Skriv dette", "Send den"),
            ("Dikter", "Send den"),
            (
                "Type",
                "Send a message to Robin on Teams: I am running late",
            ),
            (
                "Skriv",
                "Send en melding til Kari på Teams: Jeg blir litt sen",
            ),
        ] {
            let mut u = Utterances::default();
            let mut state = State::default();
            u.accept(&mut state, line(prefix), t, APP);
            let onset = Onset {
                started: t + Duration::from_secs(1),
                scope: APP,
            };
            u.accept_recording(&mut state, line(body), end, onset);
            assert_eq!(state.commands.len(), 1);
            assert_eq!(state.commands[0].line.text, format!("{prefix} {body}"));
            assert!(state.commands[0].joined && state.commands[0].scope.is_none());

            let mut state = State::default();
            u.accept(&mut state, line(prefix), t, APP);
            u.accept_recording(
                &mut state,
                line(body),
                end,
                Onset {
                    scope: None,
                    ..onset
                },
            );
            assert_eq!(state.commands.len(), 1);
            assert_eq!(state.commands[0].scope, None);
        }
        let mut u = Utterances::default();
        let mut state = State::default();
        u.accept(&mut state, line("Type"), t, APP);
        let onset = Onset {
            started: t + Duration::from_secs(7),
            scope: APP,
        };
        u.accept_recording(&mut state, line("Open Calculator"), end, onset);
        assert_eq!(state.commands, [command("Open Calculator", false)]);
    }

    #[test]
    fn a_long_correction_can_replace_only_a_still_queued_command() {
        let mut u = Utterances::default();
        let mut state = State::default();
        let t = Instant::now();
        u.accept(&mut state, line("Open Teams"), t, APP);
        let onset = Onset {
            started: t + Duration::from_secs(2),
            scope: APP,
        };
        u.accept_recording(
            &mut state,
            line("Wait, send it"),
            t + Duration::from_secs(9),
            onset,
        );
        assert_eq!(state.commands, [command("send it", true)]);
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
        for (prefix, literal, verb) in [
            ("Skriv", "Takk", "Skriv"),
            ("Type", "Thanks", "Type"),
            ("Write", "Okay", "Type"),
        ] {
            let mut u = Utterances::default();
            let mut s = State::default();
            for text in [prefix, literal, "Åpne Teams"] {
                u.accept(&mut s, line(text), t, APP);
            }
            assert_eq!(
                s.commands,
                [
                    command(&format!("{verb} «{literal}»"), true),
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
            [command("Åpne Teams.", true), command("Skriv «Teams»", true)]
        );
        u.accept(&mut s, line("Skriv Teams"), t + Duration::from_secs(1), APP);
        assert_eq!(s.commands.len(), 2);
        u.accept(&mut s, line("Skriv Teams"), t + Duration::from_secs(4), APP);
        assert_eq!(s.commands.len(), 3);
    }

    #[test]
    fn quoted_split_writes_deduplicate_only_equivalent_field_echoes() {
        let t = Instant::now();
        for (intro, payload, echo, duplicate) in [
            ("Skriv", "Teams", "Skriv Teams", true),
            ("Write", "Hello", "Write Hello", true),
            (
                "Skriv",
                "handleliste: melk",
                "Skriv handleliste: melk",
                false,
            ),
            (
                "Write",
                "shopping list: bread",
                "Write shopping list: bread",
                false,
            ),
            ("Type", "Hello", "Type Hello in the search box", false),
            ("Type", "Hello", "Append Hello", false),
        ] {
            let mut u = Utterances::default();
            let mut s = State::default();
            u.accept(&mut s, line(intro), t, APP);
            u.accept(&mut s, line(payload), t, APP);
            assert_eq!(s.commands.len(), 1);
            u.accept(&mut s, line(echo), t + Duration::from_secs(1), APP);
            assert_eq!(s.commands.len(), if duplicate { 1 } else { 2 }, "{echo}");
        }
    }

    #[test]
    fn punctuated_dictation_echoes_match_in_either_order() {
        let t = Instant::now();
        for (intro, payload, echo, duplicate) in [
            ("Type", "Hello.", "Type Hello.", true),
            ("Skriv", "Hei!", "Skriv Hei!", true),
            ("Write", "Coming?", "Write Coming?", true),
            ("Type", "Hello.", "Type Hello!", false),
            ("Type", "Hello.", "Append Hello.", false),
            ("Type", "Hello.", "Type Hello in the search box.", false),
            (
                "Write",
                "shopping list: milk.",
                "Write shopping list: milk.",
                false,
            ),
        ] {
            for reverse in [false, true] {
                let mut u = Utterances::default();
                let mut state = State::default();
                let sequence = if reverse {
                    [echo, intro, payload]
                } else {
                    [intro, payload, echo]
                };
                for text in sequence {
                    u.accept(&mut state, line(text), t, APP);
                }
                assert_eq!(
                    state.commands.len(),
                    if duplicate { 1 } else { 2 },
                    "{sequence:?}"
                );
            }
        }
    }

    #[test]
    fn repeat_detection_preserves_distinct_literal_punctuation() {
        let now = Instant::now();
        for (plain, changed) in [
            ("Type Coming", "Type Coming?"),
            ("Skriv Hei", "Skriv Hei,"),
            ("Type Hello", "Type Hello…"),
        ] {
            let (intro, body) = plain.split_once(' ').unwrap();
            for sequence in [
                vec![plain, changed],
                vec![intro, body, changed],
                vec![changed, intro, body],
            ] {
                let mut speech = Utterances::default();
                let mut state = State::default();
                for phrase in &sequence {
                    speech.accept(&mut state, line(phrase), now, APP);
                }
                assert_eq!(state.commands.len(), 2, "{sequence:?}");
            }
        }
    }

    #[test]
    fn a_polite_navigation_fragment_can_be_corrected_without_erasing_prior_work() {
        let now = Instant::now();
        for (prefix, correction, expected) in [
            ("Hey Glide, open:", "Actually, open Notepad", "open Notepad"),
            ("Kan du åpne", "Nei, åpne Teams", "åpne Teams"),
            (
                "Please switch to",
                "Wait, open Calculator",
                "open Calculator",
            ),
            ("Åpne:", "Teams", "Åpne Teams"),
        ] {
            let mut speech = Utterances::default();
            let mut state = State::default();
            for phrase in ["Next tab", prefix, correction] {
                speech.accept(&mut state, line(phrase), now, APP);
            }
            assert_eq!(
                state.commands,
                [command("Next tab", false), command(expected, true)],
                "{prefix}"
            );
        }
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
                command("Skriv «Nei, jeg kan ikke.»", true)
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
        for phrase in [
            "Avbryt!",
            "Stopp",
            "Cancel.",
            "Never mind",
            "Hey Glide, cancel.",
            "Hei Glide, stopp!",
            "Hey Glide, please stop",
            "Hei Glide, avbryt det",
        ] {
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
                onset: Onset {
                    started: Instant::now(),
                    scope: APP,
                },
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
        for phrase in [
            "Finish listening",
            "Stop listening.",
            "Slutt å lytte",
            "Hey Glide, stop listening",
            "Hei Glide, slutt å lytte",
        ] {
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
