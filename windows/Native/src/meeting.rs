//! Local Meeting Assistant. The command worker handles routing and consent.
//! A separate MTA owns the two WASAPI clients and their visible stop control.
mod audio;
mod indicator;
mod request;
mod target;
mod tracks;

use crate::{Prefs, transcript};
use request::Action;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use target::{Binding, Target};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

struct Apartment;
impl Apartment {
    fn new() -> Result<Self, ()> {
        // SAFETY: Initialize this worker, balancing S_OK and S_FALSE on this same thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|_| ())?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: All worker COM interfaces are dropped before this guard.
        unsafe { CoUninitialize() }
    }
}

fn tr(no: bool, en: &str, nb: &str) -> String {
    if no { nb.to_owned() } else { en.to_owned() }
}

fn stopping(no: bool) -> String {
    tr(
        no,
        "Stopping and saving locally…",
        "Stopper og lagrer lokalt…",
    )
}

fn transcript_status(no: bool, status: transcript::SpeakerStatus) -> String {
    use transcript::SpeakerStatus;
    match status {
        SpeakerStatus::Off => tr(no, "Audio and transcript saved.", "Lyd og tekst lagret."),
        SpeakerStatus::Unavailable => tr(
            no,
            "Audio and transcript saved. Speaker detection failed. Check Meeting Assistant in Downloads.",
            "Lyd og tekst lagret. Kunne ikke skille talerne. Sjekk Meeting Assistant i Downloads.",
        ),
        SpeakerStatus::NoTurns => tr(
            no,
            "Audio and transcript saved. No speakers detected in the call audio.",
            "Lyd og tekst lagret. Fant ingen talere i samtalelyden.",
        ),
        SpeakerStatus::Unassigned => tr(
            no,
            "Audio and transcript saved. Couldn’t match speakers to the text.",
            "Lyd og tekst lagret. Kunne ikke knytte talerne til teksten.",
        ),
        SpeakerStatus::Numbered => tr(
            no,
            "Audio and numbered transcript saved.",
            "Lyd og nummerert tekst lagret.",
        ),
    }
}

fn is_set(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Acquire)
}

// Reserve a slot before capture so a completed recording always has room to
// finish locally. Up to two older calls may still be processing or in review.
const MAX_JOBS: usize = 3;

#[derive(Default)]
pub struct Assistant {
    jobs: Vec<Arc<Job>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Starting,
    Recording(&'static str),
    Saving { text: bool },
    Queued,
    Transcribing,
    Reviewing,
    Finished,
}

impl Phase {
    fn owns_capture(self) -> bool {
        matches!(self, Self::Starting | Self::Recording(_))
    }

    fn pending_text(self) -> bool {
        matches!(
            self,
            Self::Saving { text: true } | Self::Queued | Self::Transcribing
        )
    }
}

struct Job {
    stop: Arc<AtomicBool>,
    anonymous: Arc<AtomicBool>,
    quit: AtomicBool,
    superseded: AtomicBool,
    cancel_text: Arc<AtomicBool>,
    status: Mutex<(Phase, String)>,
    changed: Condvar,
    no: bool,
}

impl Job {
    fn new(no: bool, anonymous: bool) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            anonymous: Arc::new(AtomicBool::new(anonymous)),
            quit: AtomicBool::new(false),
            superseded: AtomicBool::new(false),
            cancel_text: Arc::new(AtomicBool::new(false)),
            status: Mutex::new((
                Phase::Starting,
                tr(no, "Checking the call…", "Sjekker samtalen…"),
            )),
            changed: Condvar::new(),
            no,
        }
    }
    fn update(&self, phase: Phase, text: String) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = (phase, text);
        self.changed.notify_all();
    }
    fn phase(&self) -> Phase {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).0
    }
    fn message(&self) -> String {
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        // The stop button and spoken commands set the same signal. Keep
        // capture ownership until the audio thread releases both streams.
        if matches!(status.0, Phase::Recording(_)) && is_set(&self.stop) {
            return stopping(self.no);
        }
        status.1.clone()
    }
    // No capture thread ever waits on a prior job. Once the WAV files are
    // closed, serialize decoding in capture order. An open review releases
    // the decoder but keeps later speaker dialogs from stacking on top of it.
    fn wait_behind(
        &self,
        earlier: &[Arc<Job>],
        blocked: impl Fn(Phase) -> bool,
        cancel: &AtomicBool,
    ) -> bool {
        for prior in earlier {
            let mut state = prior.status.lock().unwrap_or_else(|e| e.into_inner());
            while blocked(state.0) {
                if is_set(cancel) || is_set(&self.quit) {
                    return false;
                }
                state = prior
                    .changed
                    .wait_timeout(state, Duration::from_millis(100))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        !is_set(cancel) && !is_set(&self.quit)
    }
    fn quit(&self) {
        self.stop.store(true, Ordering::Release);
        self.anonymous.store(true, Ordering::Release);
        self.cancel_text.store(true, Ordering::Release);
        self.quit.store(true, Ordering::Release);
    }
    fn cancel_transcription(&self) -> bool {
        if !self.phase().pending_text() {
            return false;
        }
        self.cancel_text.store(true, Ordering::Release);
        true
    }
}

impl Drop for Assistant {
    fn drop(&mut self) {
        for job in &self.jobs {
            job.quit();
        }
        // One shared deadline, regardless of queue depth.
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.jobs.iter().any(|j| j.phase() != Phase::Finished) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

pub struct Command(Action, bool);

pub fn parse(text: &str) -> Option<Command> {
    request::parse(text).map(|(action, no)| Command(action, no))
}

impl Assistant {
    fn recording(&self) -> Option<(&Job, &'static str)> {
        self.jobs.iter().find_map(|job| match job.phase() {
            Phase::Recording(app) => Some((job.as_ref(), app)),
            _ => None,
        })
    }

    pub fn active(&self) -> bool {
        self.recording().is_some()
    }

    pub fn anonymous(&mut self) {
        for job in &self.jobs {
            job.anonymous.store(true, Ordering::Release);
        }
    }

    fn check_start(&self, no: bool) -> Result<(), String> {
        if self.jobs.iter().any(|j| j.phase().owns_capture()) {
            return Err(tr(
                no,
                "New recording didn’t start. Stop the current recording first.",
                "Nytt opptak startet ikke. Stopp det pågående opptaket først.",
            ));
        }
        if self
            .jobs
            .iter()
            .filter(|j| j.phase() != Phase::Finished)
            .count()
            >= MAX_JOBS
        {
            return Err(tr(
                no,
                "Recording didn’t start. Finish a speaker review or wait for a transcript, then try again.",
                "Opptaket startet ikke. Fullfør en talergjennomgang eller vent på en transkripsjon og prøv igjen.",
            ));
        }
        Ok(())
    }

    fn status(&self) -> Option<String> {
        self.recording()
            .map(|(job, _)| job)
            .or_else(|| {
                self.jobs
                    .iter()
                    .map(Arc::as_ref)
                    .find(|j| j.phase().pending_text())
            })
            .or_else(|| self.jobs.last().map(Arc::as_ref))
            .map(Job::message)
    }

    pub fn handle(
        &mut self,
        Command(action, no): Command,
        origin: (isize, u32),
        dir: &Path,
        prefs: &Prefs,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        if prefs.anonymous {
            self.anonymous();
        }
        let none = || {
            tr(
                no,
                "No meeting is being recorded.",
                "Ingen møteopptak pågår.",
            )
        };
        let still_recording = |job: &Job, app: &str| {
            if is_set(&job.stop) {
                return stopping(no);
            }
            format!(
                "{app} {}",
                tr(
                    no,
                    "is still recording. Say “Stop recording” to stop it.",
                    "tas fortsatt opp. Si «Stopp opptaket» for å avslutte.",
                )
            )
        };
        match action {
            Action::Stop(scope) => Ok(match self.recording() {
                None => none(),
                Some((job, app))
                    if scope
                        .as_deref()
                        .is_some_and(|s| !app.eq_ignore_ascii_case(s)) =>
                {
                    still_recording(job, app)
                }
                Some((job, _)) => {
                    job.stop.store(true, Ordering::Release);
                    stopping(no)
                }
            }),
            Action::Status => Ok(self.status().unwrap_or_else(none)),
            Action::CancelText => Ok(if self.jobs.iter().any(|job| job.cancel_transcription()) {
                tr(no, "Cancelling transcription…", "Avbryter transkribering…")
            } else {
                tr(
                    no,
                    "No transcription is running.",
                    "Ingen transkribering pågår.",
                )
            }),
            Action::Help => Ok(match self.recording() {
                Some((job, app)) => still_recording(job, app),
                None => tr(
                    no,
                    "Say “Record my meeting” or “Stop recording”.",
                    "Si «Ta opp møtet» eller «Stopp opptaket».",
                ),
            }),
            Action::Start(app) => self.start(app, origin, dir, prefs, stop, no),
        }
    }

    fn start(
        &mut self,
        app: Option<String>,
        origin: (isize, u32),
        dir: &Path,
        prefs: &Prefs,
        stop: &AtomicBool,
        no: bool,
    ) -> Result<String, String> {
        self.check_start(no)?;
        if !prefs.context {
            return Err(tr(
                no,
                "Enable window recognition in Settings first.",
                "Slå på vindusgjenkjenning i Innstillinger først.",
            ));
        }
        let abort = || tr(no, "Recording cancelled.", "Opptak avbrutt.");
        let missing = || {
            tr(
                no,
                "Show the call controls in one active desktop meeting and ask again.",
                "Vis samtaleknappene i ett aktivt møte i skrivebordsappen og prøv igjen.",
            )
        };
        if is_set(stop) {
            return Err(abort());
        }
        let source = find(origin, stop).ok_or_else(missing)?;
        if app.is_some_and(|name| !source.app.eq_ignore_ascii_case(&name)) {
            return Err(missing());
        }
        let text = transcript::ready(dir);
        let speakers = text && transcript::installed();
        let names = indicator::consent(source.app, no, text, speakers && !prefs.anonymous, stop)
            .ok_or_else(abort)?;
        if is_set(stop) {
            return Err(abort());
        }
        let plan = Plan {
            source: Arc::new(source),
            origin,
            dir: dir.to_owned(),
            text,
            speakers,
            names: names && speakers && !prefs.anonymous,
        };
        self.launch(no, prefs.anonymous, stop, move |job, earlier, ready| {
            record(job, plan, earlier, ready)
        })
    }

    fn launch(
        &mut self,
        no: bool,
        anonymous: bool,
        stop: &AtomicBool,
        run: impl FnOnce(&Job, &[Arc<Job>], mpsc::SyncSender<()>) -> Result<(), ()> + Send + 'static,
    ) -> Result<String, String> {
        self.check_start(no)?;
        self.jobs.retain(|job| {
            if job.phase() == Phase::Finished {
                job.quit();
                false
            } else {
                true
            }
        });
        // An earlier review may finish while the next call is in progress.
        // It must not take keyboard focus from the new call.
        for prior in &self.jobs {
            prior.superseded.store(true, Ordering::Release);
        }
        let earlier = self.jobs.clone();
        let job = Arc::new(Job::new(no, anonymous));
        let failed = || {
            tr(
                no,
                "Couldn’t start recording. Check the call, microphone and local storage.",
                "Kunne ikke starte opptak. Sjekk samtalen, mikrofonen og lagringsplassen.",
            )
        };
        let (ready, rx) = mpsc::sync_channel(1);
        let worker = job.clone();
        thread::Builder::new()
            .name("meeting-audio".into())
            .spawn(move || {
                let _done = Done(worker.clone());
                if run(&worker, &earlier, ready).is_err() {
                    worker.update(
                        Phase::Finished,
                        tr(
                            no,
                            "Recording interrupted. Check local files.",
                            "Opptaket ble avbrutt. Sjekk lokale filer.",
                        ),
                    );
                }
            })
            .map_err(|_| failed())?;
        self.jobs.push(job.clone());
        let deadline = Instant::now() + Duration::from_secs(15);
        while !is_set(stop) && Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(25)) {
                // Esc can arrive while the ready notification is in flight.
                // Do not detach a new recording after the user cancelled it.
                Ok(()) if !is_set(stop) && Instant::now() < deadline => return Ok(job.message()),
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
        job.quit();
        Err(if is_set(stop) {
            tr(no, "Recording cancelled.", "Opptak avbrutt.")
        } else {
            failed()
        })
    }
}

// The permit is held until Windows returns, even if this request times out.
fn find(origin: (isize, u32), stop: &AtomicBool) -> Option<Target> {
    static ACTIVE: Mutex<()> = Mutex::new(());
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("meeting-call".into())
        .spawn(move || {
            let Ok(_lease) = ACTIVE.try_lock() else {
                return;
            };
            let Ok(_mta) = Apartment::new() else { return };
            let _ = tx.send(Target::find(origin));
        })
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    while !is_set(stop) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(result) => return result.ok(),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
    None
}

struct Plan {
    source: Arc<Target>,
    origin: (isize, u32),
    dir: PathBuf,
    text: bool,
    speakers: bool,
    names: bool,
}

struct Done(Arc<Job>);
impl Drop for Done {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Release);
        self.0.status.lock().unwrap_or_else(|e| e.into_inner()).0 = Phase::Finished;
        self.0.changed.notify_all();
    }
}

// Allow one missing toolbar sample during a redraw. Only the original verified
// call renews the watchdog. A positive identity change ends capture immediately.
fn heartbeat(missing: &mut bool, binding: Binding) -> Result<bool, ()> {
    match binding {
        Binding::Verified => *missing = false,
        Binding::Missing if !*missing => *missing = true,
        _ => return Err(()),
    }
    Ok(!*missing)
}

// A blocking accessibility provider must never stall stop or packet handling.
fn monitor(source: Arc<Target>, job: &Job) -> Result<mpsc::Receiver<Instant>, ()> {
    let (tx, rx) = mpsc::sync_channel(1);
    let stop = job.stop.clone();
    let anonymous = job.anonymous.clone();
    thread::Builder::new()
        .name("meeting-watch".into())
        .spawn(move || {
            let Ok(_mta) = Apartment::new() else { return };
            let mut missing = false;
            while !is_set(&stop) {
                thread::sleep(Duration::from_secs(1));
                if is_set(&stop) {
                    return;
                }
                let state = source.check();
                let Ok(verified) = heartbeat(&mut missing, state) else {
                    if state == Binding::Changed {
                        anonymous.store(true, Ordering::Release);
                    }
                    return;
                };
                if verified && tx.try_send(Instant::now()).is_err() {
                    return;
                }
            }
        })
        .map_err(|_| ())?;
    Ok(rx)
}

fn record(
    job: &Job,
    plan: Plan,
    earlier: &[Arc<Job>],
    ready: mpsc::SyncSender<()>,
) -> Result<(), ()> {
    let _mta = Apartment::new()?;
    let no = job.no;
    let source = &plan.source;
    let app = source.app;
    let panel = indicator::Indicator::open(app, source.window, no, job.stop.clone())?;
    let mut streams = audio::Inputs::prepare(source.pid, &job.stop)?;
    if !panel.healthy() || !source.verify_unique(plan.origin) || !panel.healthy() {
        return Err(());
    }
    let folder = tracks::Folder::create()?;
    if !panel.healthy() || !source.valid() || !panel.healthy() {
        return Err(());
    }
    let tracks = tracks::Tracks::open(&folder.path)?;
    let live = monitor(source.clone(), job)?;
    if !source.owns_window() || !panel.healthy() {
        return Err(());
    }
    let started = streams.start(&job.stop)?;
    panel.started(started);
    job.update(
        Phase::Recording(app),
        format!("{} {app}", if no { "Tar opp" } else { "Recording" }),
    );
    ready.send(()).map_err(|_| ())?;
    drop(ready);
    let evidence = if plan.names && !is_set(&job.anonymous) {
        let checked = source.clone();
        Some(transcript::watch(
            source.window,
            source.pid,
            source.renderer,
            started,
            job.stop.clone(),
            job.anonymous.clone(),
            move || match checked.check() {
                Binding::Verified => Ok(true),
                Binding::Missing => Ok(false),
                Binding::Changed => Err(()),
            },
        ))
    } else {
        None
    };
    let mut last_check = started;
    let mut last_owner = started;
    let mut interrupted = false;
    while !is_set(&job.stop) {
        match live.try_recv() {
            Ok(when) => last_check = when,
            Err(mpsc::TryRecvError::Empty) => (),
            Err(mpsc::TryRecvError::Disconnected) => {
                interrupted = true;
                break;
            }
        }
        if last_owner.elapsed() >= Duration::from_millis(100) {
            if !source.owns_window() {
                interrupted = true;
                break;
            }
            last_owner = Instant::now();
        }
        if !panel.healthy()
            || last_check.elapsed() > Duration::from_secs(5)
            || started.elapsed() >= Duration::from_secs(8 * 3600)
            || streams.poll(&tracks).is_err()
        {
            interrupted = true;
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    job.stop.store(true, Ordering::Release);
    let end = streams.elapsed_frames(started);
    drop(streams);
    drop(panel);
    // Only release the capture slot after both WASAPI clients and their
    // dedicated stop indicator have been torn down.
    job.update(
        Phase::Saving { text: plan.text },
        tr(no, "Saving audio…", "Lagrer lyd…"),
    );
    let saved = tracks.finish(end)?;
    interrupted |= saved.interrupted;
    let (mic, call) = (saved.mic, saved.call);
    let warning = match (interrupted, mic, call) {
        (true, _, _) => tr(
            no,
            "Recording interrupted. Check the files.",
            "Opptak avbrutt. Sjekk filene.",
        ),
        (_, false, false) => tr(no, "No audio detected.", "Ingen lyd registrert."),
        (_, false, _) => tr(
            no,
            "No microphone audio detected.",
            "Ingen lyd fra mikrofonen.",
        ),
        (_, _, false) => tr(no, "No call audio detected.", "Ingen lyd fra samtalen."),
        _ => String::new(),
    };
    let mut status = tr(no, "Audio saved.", "Lyd lagret.");
    let mut review = None;
    let transcribe = plan.text && (mic || call);
    if transcribe {
        job.update(
            Phase::Queued,
            tr(
                no,
                "Audio saved. Waiting to transcribe…",
                "Lyd lagret. Venter på transkribering…",
            ),
        );
    }
    if transcribe && job.wait_behind(earlier, Phase::pending_text, &job.cancel_text) {
        job.update(
            Phase::Transcribing,
            tr(no, "Transcribing locally…", "Transkriberer lokalt…"),
        );
        let progress = indicator::Progress::open(no, job.cancel_text.clone());
        let result = transcript::write(
            &plan.dir,
            &folder.path,
            app,
            plan.speakers && call,
            evidence,
            &job.cancel_text,
            |percent| {
                if let Some(panel) = &progress {
                    panel.percent(percent);
                }
                job.update(
                    Phase::Transcribing,
                    format!(
                        "{} {percent}%",
                        if no { "Transkriberer" } else { "Transcribing" }
                    ),
                );
            },
        );
        drop(progress);
        match result {
            Ok(report) => {
                status = transcript_status(no, report.speakers);
                review = report.review;
            }
            Err(_) if is_set(&job.cancel_text) => {
                status = tr(
                    no,
                    "Transcription cancelled. Audio saved.",
                    "Transkribering avbrutt. Lyd lagret.",
                )
            }
            Err(_) => {
                status = tr(
                    no,
                    "Audio saved without a transcript.",
                    "Lyd lagret uten tekst.",
                )
            }
        }
    } else if transcribe {
        status = tr(
            no,
            "Transcription cancelled. Audio saved.",
            "Transkribering avbrutt. Lyd lagret.",
        );
    }
    if !warning.is_empty() {
        status.push(' ');
        status.push_str(&warning);
    }
    if let Some(review) = review
        && !is_set(&job.anonymous)
        && !is_set(&job.cancel_text)
        && !is_set(&job.quit)
    {
        job.update(Phase::Reviewing, status.clone());
        if job.wait_behind(earlier, |phase| phase != Phase::Finished, &job.anonymous) {
            transcript::review(review, job.anonymous.clone(), no, &job.superseded);
        }
    }
    job.update(Phase::Finished, status.clone());
    if !is_set(&job.quit) {
        indicator::finished(&folder.path, no, &status, &job.quit);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcription_warns_about_failed_speaker_analysis_in_both_languages() {
        use transcript::SpeakerStatus;
        for no in [false, true] {
            let failure = transcript_status(no, SpeakerStatus::Unavailable);
            assert!(failure.contains("Meeting Assistant"));
            assert!(failure.contains(if no { "lagret" } else { "saved" }));
            for status in [
                SpeakerStatus::Off,
                SpeakerStatus::NoTurns,
                SpeakerStatus::Unassigned,
                SpeakerStatus::Numbered,
            ] {
                assert_ne!(failure, transcript_status(no, status));
            }
        }
    }

    #[test]
    fn only_a_verified_call_renews_the_watchdog() {
        let mut missed = false;
        assert_eq!(heartbeat(&mut missed, Binding::Missing), Ok(false));
        assert_eq!(heartbeat(&mut missed, Binding::Verified), Ok(true));
        assert_eq!(heartbeat(&mut missed, Binding::Missing), Ok(false));
        assert!(heartbeat(&mut missed, Binding::Missing).is_err());
        assert!(heartbeat(&mut false, Binding::Changed).is_err());
    }

    #[test]
    fn cancellation_between_start_and_ready_does_not_leave_capture_running() {
        let mut assistant = Assistant::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let result = assistant.launch(false, false, &cancel, move |job, _, ready| {
            job.update(Phase::Recording("Teams"), "Recording".into());
            signal.store(true, Ordering::Release);
            let _ = ready.send(());
            Ok(())
        });
        assert_eq!(result, Err("Recording cancelled.".into()));
        assert!(is_set(&assistant.jobs[0].stop));
        assert!(is_set(&assistant.jobs[0].quit));
    }

    #[test]
    fn a_signalled_stop_reports_progress_without_releasing_capture_early() {
        for no in [false, true] {
            let job = Arc::new(Job::new(no, false));
            job.update(Phase::Recording("Teams"), "Recording Teams".into());
            let assistant = Assistant {
                jobs: vec![job.clone()],
            };
            job.stop.store(true, Ordering::Release);
            let message = assistant.status().unwrap();
            let active = assistant.active();
            let blocked = assistant.check_start(no).is_err();
            job.update(Phase::Saving { text: true }, "Saving".into());
            let saving = assistant.status().unwrap();
            drop(Done(job));
            assert!(message.starts_with(if no { "Stopper" } else { "Stopping" }));
            assert!(active && blocked);
            assert_eq!(saving, "Saving");
            assert!(!assistant.active());
        }
    }

    #[test]
    fn scoped_stop_checks_the_bound_app_even_after_a_foreground_switch() {
        let job = Arc::new(Job::new(false, false));
        job.update(Phase::Recording("Teams"), String::new());
        let mut assistant = Assistant {
            jobs: vec![job.clone()],
        };
        let prefs = Prefs::from_settings(Some(&serde_json::json!({})));
        let mut ask = |text: &str| {
            assistant
                .handle(
                    parse(text).unwrap(),
                    (0, 0),
                    Path::new(""),
                    &prefs,
                    &AtomicBool::new(false),
                )
                .unwrap()
        };
        assert!(ask("Stop recording on Slack").contains("Teams"));
        assert!(
            ask("Stop the recording of my Teams meeting in Zoom")
                .contains("Teams is still recording")
        );
        assert!(
            ask("Don't stop the recording of my Teams meeting")
                .contains("Teams is still recording")
        );
        assert!(ask("Ikke stopp opptaket av Teams").contains("Teams tas fortsatt opp"));
        assert!(ask("Stop the other recording").contains("Teams is still recording"));
        assert!(!is_set(&job.stop));
        assert!(ask("Stopp Teams-opptaket").contains("Stopper"));
        assert!(is_set(&job.stop));
        assert!(!is_set(&job.cancel_text));
        drop(Done(job));
    }

    #[test]
    fn two_calls_have_distinct_stops_while_the_first_awaits_review() {
        let mut assistant = Assistant::default();
        let cancel = AtomicBool::new(false);
        let (release_first, review) = mpsc::channel();
        assistant
            .launch(false, false, &cancel, move |job, prior, ready| {
                assert!(prior.is_empty());
                job.update(Phase::Recording("Teams"), "Recording A".into());
                job.stop.store(true, Ordering::Release);
                job.update(Phase::Reviewing, "Review A".into());
                ready.send(()).unwrap();
                let _ = review.recv_timeout(Duration::from_secs(5));
                Ok(())
            })
            .unwrap();
        let first = assistant.jobs[0].clone();
        assert_eq!(first.phase(), Phase::Reviewing);
        let (indicator, button) = mpsc::channel();
        let (release_second, finish) = mpsc::channel();
        let result = assistant
            .launch(false, false, &cancel, move |job, earlier, ready| {
                assert_eq!(earlier.len(), 1);
                assert!(job.wait_behind(earlier, Phase::pending_text, &job.cancel_text));
                indicator.send(job.stop.clone()).unwrap();
                job.update(Phase::Recording("Slack"), "Recording B".into());
                ready.send(()).unwrap();
                let _ = finish.recv_timeout(Duration::from_secs(5));
                Ok(())
            })
            .unwrap();
        assert_eq!(result, "Recording B");
        assert_eq!(assistant.status().as_deref(), Some("Recording B"));
        assert!(assistant.active());
        assert!(
            assistant
                .check_start(false)
                .unwrap_err()
                .contains("didn’t start")
        );
        assert!(is_set(&first.superseded));
        assert!(!is_set(&first.quit));
        let stop_button = button.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(!Arc::ptr_eq(&first.stop, &stop_button));
        assert!(Arc::ptr_eq(&assistant.jobs[1].stop, &stop_button));
        assert!(!is_set(&stop_button));
        let prefs = Prefs::from_settings(Some(&serde_json::json!({})));
        assistant
            .handle(
                parse("Stop recording").unwrap(),
                (0, 0),
                Path::new(""),
                &prefs,
                &cancel,
            )
            .unwrap();
        assert!(is_set(&stop_button));
        assert!(!is_set(&first.cancel_text));
        assistant.anonymous();
        assert!(assistant.jobs.iter().all(|j| is_set(&j.anonymous)));
        release_second.send(()).unwrap();
        release_first.send(()).unwrap();
        drop(assistant);
        assert!(is_set(&first.quit));
    }

    #[test]
    fn queue_rejects_a_fourth_call_and_cancellation_targets_the_oldest_pending_transcript() {
        let mut assistant = Assistant::default();
        let phases = [Phase::Reviewing, Phase::Transcribing, Phase::Queued];
        for phase in phases {
            let job = Arc::new(Job::new(false, false));
            job.update(phase, format!("{phase:?}"));
            assistant.jobs.push(job);
        }
        let reason = assistant.check_start(false).unwrap_err();
        assert!(reason.contains("didn’t start"));
        assert!(
            assistant
                .check_start(true)
                .unwrap_err()
                .contains("startet ikke")
        );
        let prefs = Prefs::from_settings(Some(&serde_json::json!({})));
        assistant
            .handle(
                parse("Cancel transcription").unwrap(),
                (0, 0),
                Path::new(""),
                &prefs,
                &AtomicBool::new(false),
            )
            .unwrap();
        assert!(!is_set(&assistant.jobs[0].cancel_text));
        assert!(is_set(&assistant.jobs[1].cancel_text));
        assert!(!is_set(&assistant.jobs[2].cancel_text));
        let jobs = assistant.jobs.clone();
        for job in &jobs {
            drop(Done(job.clone()));
        }
        assert_eq!(assistant.check_start(false), Ok(()));
        drop(assistant);
        assert!(
            jobs.iter()
                .all(|j| is_set(&j.quit) && is_set(&j.cancel_text))
        );
    }

    #[test]
    fn cancellation_is_idempotent_and_only_applies_to_pending_text() {
        let job = Job::new(false, false);
        assert!(!job.cancel_transcription());
        assert!(!is_set(&job.cancel_text));
        job.update(Phase::Transcribing, String::new());
        assert!(job.cancel_transcription());
        assert!(is_set(&job.cancel_text));
        assert!(job.cancel_transcription());
        job.update(Phase::Finished, String::new());
        assert!(!job.cancel_transcription());
        assert!(!is_set(&job.stop));
    }

    #[test]
    fn anonymity_latches_for_current_call_without_stopping_audio() {
        let job = Arc::new(Job::new(false, false));
        let mut assistant = Assistant {
            jobs: vec![job.clone()],
        };
        job.update(Phase::Recording("Teams"), String::new());
        assistant.anonymous();
        assert!(assistant.active());
        assert!(is_set(&job.anonymous));
        assert!(!is_set(&job.stop));
        assert!(!is_set(&job.cancel_text));
        drop(Done(job.clone()));
        assert!(!assistant.active());
        assert!(is_set(&job.stop));
        assert_eq!(job.phase(), Phase::Finished);
        drop(assistant);
        assert!(is_set(&job.quit));
        assert!(is_set(&job.cancel_text));
        assert!(!is_set(&Job::new(false, false).anonymous));
    }
}
