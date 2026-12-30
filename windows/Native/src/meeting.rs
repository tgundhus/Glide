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
        Arc, Mutex,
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

#[derive(Default)]
pub struct Assistant {
    job: Option<Arc<Job>>,
}

struct Job {
    stop: Arc<AtomicBool>,
    anonymous: Arc<AtomicBool>,
    quit: AtomicBool,
    cancel_text: Arc<AtomicBool>,
    recording: AtomicBool,
    text_pending: AtomicBool,
    busy: AtomicBool,
    status: Mutex<String>,
    no: bool,
}

impl Job {
    fn new(no: bool, anonymous: bool) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            anonymous: Arc::new(AtomicBool::new(anonymous)),
            quit: AtomicBool::new(false),
            cancel_text: Arc::new(AtomicBool::new(false)),
            recording: AtomicBool::new(false),
            text_pending: AtomicBool::new(false),
            busy: AtomicBool::new(true),
            status: Mutex::new(tr(no, "Checking the call…", "Sjekker samtalen…")),
            no,
        }
    }
    fn update(&self, text: String) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = text;
    }
    fn message(&self) -> String {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn quit(&self) {
        self.stop.store(true, Ordering::Release);
        self.anonymous.store(true, Ordering::Release);
        self.cancel_text.store(true, Ordering::Release);
        self.quit.store(true, Ordering::Release);
    }
    fn cancel_transcription(&self) -> bool {
        if !is_set(&self.text_pending) {
            return false;
        }
        self.cancel_text.store(true, Ordering::Release);
        true
    }
}

impl Drop for Assistant {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.quit();
            // Give the two streams a chance to close and repair both WAV headers.
            let deadline = Instant::now() + Duration::from_secs(2);
            while is_set(&job.busy) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

pub fn matches(text: &str) -> bool {
    request::parse(text).is_some()
}

impl Assistant {
    pub fn active(&self) -> bool {
        self.job.as_ref().is_some_and(|j| is_set(&j.recording))
    }
    pub fn anonymous(&mut self) {
        if let Some(job) = &self.job {
            job.anonymous.store(true, Ordering::Release);
        }
    }

    pub fn handle(
        &mut self,
        text: &str,
        origin: (isize, u32),
        dir: &Path,
        prefs: &Prefs,
        stop: &AtomicBool,
    ) -> Option<Result<String, String>> {
        let (action, no) = request::parse(text)?;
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
        Some(match action {
            Action::Stop => Ok(
                if let Some(job) = self.job.as_ref().filter(|_| self.active()) {
                    job.stop.store(true, Ordering::Release);
                    tr(
                        no,
                        "Stopping and saving locally…",
                        "Stopper og lagrer lokalt…",
                    )
                } else {
                    none()
                },
            ),
            Action::Status => Ok(self.job.as_ref().map_or_else(none, |j| j.message())),
            Action::CancelText => Ok(
                if self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.cancel_transcription())
                {
                    tr(no, "Cancelling transcription…", "Avbryter transkribering…")
                } else {
                    tr(
                        no,
                        "No transcription is running.",
                        "Ingen transkribering pågår.",
                    )
                },
            ),
            Action::Help => Ok(tr(
                no,
                "Say “Record my meeting” or “Stop recording”.",
                "Si «Ta opp møtet» eller «Stopp opptaket».",
            )),
            Action::Start(app) => self.start(app, origin, dir, prefs, stop, no),
        })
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
        if let Some(previous) = &self.job {
            if is_set(&previous.busy) {
                return Ok(previous.message());
            }
            previous.quit();
        }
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
        let job = Arc::new(Job::new(no, prefs.anonymous));
        let plan = Plan {
            source: Arc::new(source),
            origin,
            dir: dir.to_owned(),
            text,
            speakers,
            names: names && speakers && !prefs.anonymous,
        };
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
                if record(&worker, plan, ready).is_err() {
                    worker.update(tr(
                        no,
                        "Recording interrupted. Check local files.",
                        "Opptaket ble avbrutt. Sjekk lokale filer.",
                    ));
                }
            })
            .map_err(|_| failed())?;
        self.job = Some(job.clone());
        let deadline = Instant::now() + Duration::from_secs(15);
        while !is_set(stop) && Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(()) => return Ok(job.message()),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
        job.quit();
        Err(if is_set(stop) { abort() } else { failed() })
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
        self.0.recording.store(false, Ordering::Release);
        self.0.text_pending.store(false, Ordering::Release);
        self.0.busy.store(false, Ordering::Release);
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

fn record(job: &Job, plan: Plan, ready: mpsc::SyncSender<()>) -> Result<(), ()> {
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
    job.recording.store(true, Ordering::Release);
    job.update(format!(
        "{} {app}",
        if no { "Tar opp" } else { "Recording" }
    ));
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
    job.text_pending.store(plan.text, Ordering::Release);
    job.recording.store(false, Ordering::Release);
    drop(panel);
    job.update(tr(no, "Saving audio…", "Lagrer lyd…"));
    let (mic, call) = tracks.finish(end)?;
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
    if plan.text && (mic || call) && !is_set(&job.cancel_text) {
        job.update(tr(no, "Transcribing locally…", "Transkriberer lokalt…"));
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
                job.update(format!(
                    "{} {percent}%",
                    if no { "Transkriberer" } else { "Transcribing" }
                ));
            },
        );
        job.text_pending.store(false, Ordering::Release);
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
    } else {
        job.text_pending.store(false, Ordering::Release);
    }
    if !warning.is_empty() {
        status.push(' ');
        status.push_str(&warning);
    }
    job.update(status.clone());
    if let Some(review) = review
        && !is_set(&job.anonymous)
        && !is_set(&job.cancel_text)
        && !is_set(&job.quit)
    {
        transcript::review(review, job.anonymous.clone(), no);
    }
    job.busy.store(false, Ordering::Release);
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
    fn cancellation_is_idempotent_and_only_applies_to_pending_text() {
        let job = Job::new(false, false);
        assert!(!job.cancel_transcription());
        assert!(!is_set(&job.cancel_text));
        job.text_pending.store(true, Ordering::Release);
        assert!(job.cancel_transcription());
        assert!(is_set(&job.cancel_text));
        assert!(job.cancel_transcription());
        job.text_pending.store(false, Ordering::Release);
        assert!(!job.cancel_transcription());
        assert!(!is_set(&job.stop));
    }

    #[test]
    fn anonymity_latches_for_current_call_without_stopping_audio() {
        let job = Arc::new(Job::new(false, false));
        let mut assistant = Assistant {
            job: Some(job.clone()),
        };
        job.recording.store(true, Ordering::Release);
        assistant.anonymous();
        assert!(assistant.active());
        assert!(is_set(&job.anonymous));
        assert!(!is_set(&job.stop));
        assert!(!is_set(&job.cancel_text));
        drop(Done(job.clone()));
        assert!(!assistant.active());
        assert!(is_set(&job.stop));
        assert!(!is_set(&job.busy));
        drop(assistant);
        assert!(is_set(&job.quit));
        assert!(is_set(&job.cancel_text));
        assert!(!is_set(&Job::new(false, false).anonymous));
    }
}
