mod facts;
mod status;
use crate::{
    Prefs, Reply, Request, advanced, calculator, catalog, chat, client, executor, mail, meeting,
    memory::Memory, messages, natural, navigation, plan, planning, pointer, profile::Profile,
    provider, reply, settings_ui, ui, veya, voice, workflow,
};
use plan::direct_plan;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{FindWindowW, MB_ICONERROR, MessageBoxW, PostMessageW, WM_APP},
        },
    },
    core::w,
};

const EXECUTOR: &str = match option_env!("GLIDE_EXECUTOR_HASH") {
    Some(s) => s,
    None => "",
};
const WORKER: &str = match option_env!("GLIDE_WORKER_HASH") {
    Some(s) => s,
    None => "",
};
const STOPPED: &str = "Stopped.";

impl Prefs {
    fn load() -> Self {
        match Profile::read() {
            Ok(profile) => Self {
                profile_key: profile.key(),
                ..Self::from_settings(Some(&profile.value))
            },
            Err(_) => Self::from_settings(None),
        }
    }
    pub(crate) fn from_settings(settings: Option<&Value>) -> Self {
        let p = settings.unwrap_or(&Value::Null);
        let anonymous = match p.get("AnonymousMode") {
            None => settings.is_none(),
            Some(v) => v.as_bool().unwrap_or(true),
        };
        let default = p["MailDefault"].as_str().unwrap_or("");
        let accounts = !anonymous && p["Mail"].as_array().is_some_and(|m| !m.is_empty());
        Self {
            type_shortcut: p["TypeShortcut"].as_str().unwrap_or("").into(),
            voice_shortcut: p["VoiceShortcut"].as_str().unwrap_or("").into(),
            follow: p["Follow"].as_bool().unwrap_or(true),
            voice_toggle: p["VoiceToggle"].as_bool().unwrap_or(false),
            review_voice: p["ReviewVoice"].as_bool().unwrap_or(settings.is_none()),
            context: settings.is_some() && p["Context"].as_bool().unwrap_or(true),
            desktop_mail: default == "Outlook" || (default.is_empty() && !accounts),
            auto_draft: p["AutoDraft"].as_bool().unwrap_or(settings.is_some()),
            auto_ask: p["AutoAsk"].as_bool().unwrap_or(settings.is_some()),
            recent_chat: p["RecentChat"].as_bool().unwrap_or(settings.is_some()),
            spoken: p["Spoken"].as_bool().unwrap_or(settings.is_some()),
            share_window: p["ShareWindow"].as_bool().unwrap_or(settings.is_some()),
            profile_key: String::new(),
            provider_name: client::label(p)
                .or_else(|| provider::label(p))
                .unwrap_or_default(),
            anonymous,
        }
    }
}

#[derive(Clone, Copy)]
enum Input {
    Typed,
    Voice(Option<crate::synth::Language>),
}

impl Input {
    fn locale(self) -> Option<crate::synth::Language> {
        match self {
            Self::Typed => None,
            Self::Voice(language) => language,
        }
    }
}

fn voice_review(
    text: String,
    language: Option<crate::synth::Language>,
    scope: Option<(isize, u32)>,
) -> Reply {
    match scope {
        Some(target) if target.0 != 0 && target.1 != 0 => {
            Reply::VoiceReview(text, language, target)
        }
        _ => Reply::Suggest(text),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SessionCommand {
    Status,
    Downloads,
    Settings,
    Clear,
}

fn session_command(lower: &str) -> Option<SessionCommand> {
    // Speech recognizers add terminal punctuation. Do not strip text after a
    // command or accept a question as a request to discard the session.
    let phrase = lower.trim_end_matches(['.', '!', ' ']);
    if status::matches(phrase) {
        return Some(SessionCommand::Status);
    }
    match phrase {
        "set up glide"
        | "glide setup"
        | "glide downloads"
        | "sett opp glide"
        | "glide-nedlastinger"
        | "åpne glide-nedlastinger" => Some(SessionCommand::Downloads),
        "settings"
        | "glide settings"
        | "innstillinger"
        | "open glide settings"
        | "åpne glide-innstillinger"
        | "åpne glide innstillinger" => Some(SessionCommand::Settings),
        "clear session" | "clear the session" | "tøm økten" | "tøm økt" => {
            Some(SessionCommand::Clear)
        }
        _ => None,
    }
}

enum Review {
    Navigation,
    Question(String, chat::Consent, Input),
    Propose(String),
    Execute(Vec<workflow::Action>, Option<navigation::Surface>),
}

// Only steps that start in the current document need its identity. An app
// launch or switch has its own bound destination and must work without UIA.
fn plan_surface<T>(
    steps: &[workflow::Action],
    capture: impl FnOnce() -> Option<T>,
) -> Result<Option<T>, &'static str> {
    match steps.first() {
        Some(workflow::Action::Browser(_) | workflow::Action::Point(_)) => capture()
            .map(Some)
            .ok_or("I couldn’t verify the original page. Nothing was run."),
        Some(workflow::Action::App(..)) => Ok(None),
        _ => Err("I couldn’t verify the navigation plan."),
    }
}

fn open_helper(dir: &Path) -> Result<executor::Executor, String> {
    executor::Executor::open(&dir.join("glide-executor.exe"), EXECUTOR)
}

struct Host {
    dir: PathBuf,
    replies: ui::ResponseTx,
    prefs: Prefs,
    pointer: Option<pointer::Pointer>,
    catalog: catalog::Catalog,
    pending: Option<Receiver<catalog::Catalog>>,
    next_scan: Instant,
    scan_failed: bool,
    model: LocalModel<veya::Client>,
    helper: Option<executor::Executor>,
    chat: chat::Chat,
    app_subject: facts::Subject,
    speaker: reply::Speaker,
    memory: Memory,
    meeting: meeting::Assistant,
    pending_review: Option<(Instant, (isize, u32), Review)>,
}
fn scan(memory: &Memory) -> Receiver<catalog::Catalog> {
    let (tx, rx) = mpsc::sync_channel(1);
    let index = memory.indexer();
    // Failed starts and failed scans both disconnect without publishing an
    // empty index to the foreground watcher or the command queue.
    let _ = thread::Builder::new()
        .name("Glide app index".into())
        .spawn(move || {
            if let Some(catalog) = catalog::load() {
                index(&catalog);
                let _ = tx.send(catalog);
            }
        });
    rx
}

// A pending worker may already hold the loaded models in its channel. Keep
// that receiver across ordinary settings edits, and retry a failed startup
// only on demand so missing downloads never cause a background restart loop.
enum LocalModel<T> {
    Starting(Receiver<T>),
    Ready(T),
    Failed(Instant),
    Released,
}

impl<T> LocalModel<T> {
    // Only a verified, model-dependent role query may wait for a cold worker.
    // The receiver survives both cancellation and timeout for the next command.
    fn wait_start(&mut self, cancel: &AtomicBool, budget: Duration) -> Result<(), String> {
        let deadline = Instant::now() + budget;
        while let Self::Starting(rx) = self {
            if cancel.load(Ordering::Acquire) {
                return Err(STOPPED.into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("Veya is still starting. Try again or use the app’s name.".into());
            }
            match rx.recv_timeout(left.min(Duration::from_millis(12))) {
                Ok(client) => *self = Self::Ready(client),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => *self = Self::Failed(Instant::now()),
            }
        }
        Ok(())
    }

    fn poll(
        &mut self,
        now: Instant,
        alive: impl FnOnce(&mut T) -> bool,
        launch: impl FnOnce() -> Receiver<T>,
    ) -> Option<&mut T> {
        if let Self::Starting(rx) = self {
            match rx.try_recv() {
                Ok(client) => *self = Self::Ready(client),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => *self = Self::Failed(now),
            }
        }
        let restart = match self {
            Self::Ready(client) => !alive(client),
            Self::Failed(at) => now.duration_since(*at) >= Duration::from_secs(30),
            _ => false,
        };
        if restart {
            *self = Self::Starting(launch());
        }
        match self {
            Self::Ready(client) => Some(client),
            _ => None,
        }
    }
}

impl LocalModel<veya::Client> {
    fn get(&mut self, dir: &Path, anonymous: bool) -> Option<&mut veya::Client> {
        self.poll(Instant::now(), veya::Client::is_running, || {
            warm(dir.to_owned(), anonymous)
        })
    }
}

fn warm(dir: PathBuf, anonymous: bool) -> Receiver<veya::Client> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        if let Ok(client) = veya::open(&dir, WORKER, anonymous) {
            let _ = tx.send(client);
        }
    });
    rx
}

fn app_purpose(text: &str) -> bool {
    use regex::Regex;
    use std::sync::LazyLock;
    static SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)^(?:open|start|launch|åpne|opne) (?:an? |en |et |eit |ei )?(?:(?:something|somewhere|app|application|program|tool|noe|noko|verktøy(?:et)?) (?:for å|til å|for|to|å) [\p{L} -]+|[\p{L} -]+ (?:app|viewer|player|editor|reader|leser|spiller|verktøy))$"
    ).unwrap()
    });
    static AMBIGUOUS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)\b(?:and|or|og|eller|ikke|ikkje|aldri|not|never|without|uten|if|hvis|then|deretter|tell|ask|call|ring|send\w*|message\w*|chat\w*|melding\w*|e-?mail\w*|e-?post\w*)\b"
    ).unwrap()
    });
    let phrase = text.trim_end_matches(['.', '!', '?']);
    text.len() <= 160 && SUBJECT.is_match(phrase) && !AMBIGUOUS.is_match(phrase)
}

impl Host {
    fn new(dir: PathBuf, prefs: Prefs, replies: ui::ResponseTx) -> Self {
        let pointer = prefs.follow.then(|| pointer::start().ok()).flatten();
        let model = warm(dir.clone(), prefs.anonymous);
        let helper = open_helper(&dir).ok();
        let mut memory = Memory::default();
        let mut catalog = catalog::Catalog::builtins();
        if let Ok(profile) = Profile::read() {
            catalog.import(&profile.value);
            memory.configure(&profile.value);
        }
        let pending = Some(scan(&memory));
        Self {
            dir,
            replies,
            prefs,
            pointer,
            catalog,
            pending,
            next_scan: Instant::now(),
            scan_failed: false,
            model: LocalModel::Starting(model),
            helper,
            chat: chat::Chat::default(),
            app_subject: facts::Subject::default(),
            speaker: reply::Speaker::default(),
            memory,
            meeting: meeting::Assistant::default(),
            pending_review: None,
        }
    }

    fn panel(&mut self, mut downloads: bool) -> Result<(), String> {
        if !downloads {
            let profile = Profile::read()?;
            let before = Prefs::from_settings(Some(&profile.value));
            let outcome = settings_ui::show(&before, &self.dir)?;
            downloads = matches!(outcome, settings_ui::Outcome::Downloads(_));
            match outcome {
                settings_ui::Outcome::Cancel => return Ok(()),
                settings_ui::Outcome::Save(p) => return profile.save(&p),
                settings_ui::Outcome::More(p) | settings_ui::Outcome::Downloads(p) => {
                    profile.save(&p)?;
                    if p.anonymous {
                        self.chat.clear();
                        self.meeting.anonymous();
                        if !self.prefs.anonymous {
                            self.model = LocalModel::Released;
                        }
                    }
                }
            }
        }
        let mut profile = Profile::read()?;
        let original = profile.value.clone();
        // Release the affected leases immediately before a pack mutation.
        // Browsing settings must not re-hash and reload both local models.
        if advanced::show(
            &mut profile.value,
            &self.dir,
            downloads,
            |pack| match pack {
                crate::downloads::Pack::English | crate::downloads::Pack::Multilingual => {
                    self.model = LocalModel::Released;
                }
                crate::downloads::Pack::ReplyVoices => self.speaker = reply::Speaker::default(),
                _ => {}
            },
        )? && original != profile.value
        {
            profile.commit()?;
        }
        Ok(())
    }

    fn settings(&mut self, stop: &AtomicBool, downloads: bool) -> Result<Reply, String> {
        self.app_subject = facts::Subject::None;
        if stop.load(Ordering::Acquire) {
            return Ok(Reply::Hide);
        }
        let (send, ack) = mpsc::channel();
        self.replies
            .send(Reply::Suspend(send))
            .map_err(|_| STOPPED)?;
        if ack.recv_timeout(Duration::from_secs(2)).is_err() {
            let _ = self.replies.send(Reply::Resume(self.prefs.clone()));
            return Err(STOPPED.into());
        }
        self.pointer.take();
        navigation::forget_point();
        self.memory = Memory::default();
        let result = if stop.load(Ordering::Acquire) {
            Ok(())
        } else {
            self.panel(downloads)
        };
        let prefs = Prefs::load();
        if prefs.anonymous {
            self.meeting.anonymous();
        }
        if prefs.profile_key != self.prefs.profile_key || prefs.anonymous || !prefs.recent_chat {
            self.chat.clear();
        }
        if let Ok(current) = Profile::read() {
            self.catalog.import(&current.value);
            self.memory.configure(&current.value);
        } else {
            self.catalog.import(&Value::Null);
        }
        // A pre-settings scan belongs to the old memory session.
        self.pending = Some(scan(&self.memory));
        if self.prefs.anonymous != prefs.anonymous {
            self.model = LocalModel::Released;
        }
        if matches!(self.model, LocalModel::Released | LocalModel::Failed(_)) {
            self.model = LocalModel::Starting(warm(self.dir.clone(), prefs.anonymous));
        } else {
            self.model.get(&self.dir, prefs.anonymous);
        }
        self.prefs = prefs;
        self.pointer = self.prefs.follow.then(|| pointer::start().ok()).flatten();
        self.replies
            .send(Reply::Resume(self.prefs.clone()))
            .map_err(|_| STOPPED)?;
        result.map(|_| Reply::Hide)
    }

    fn clear_pending(&mut self) {
        self.pending_review = None;
        navigation::clear();
    }

    fn review(&mut self, action: Review, origin: (isize, u32), message: String) -> Reply {
        let until = Instant::now() + Duration::from_secs(60);
        self.pending_review = Some((until, origin, action));
        Reply::ReviewNavigation(message, until)
    }

    fn approve(&mut self, origin: (isize, u32), stop: &AtomicBool) -> Result<Reply, String> {
        const CHANGED: &str = "The preview expired or the app changed. Ask again.";
        let (until, expected, review) = self.pending_review.take().ok_or(CHANGED)?;
        let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == origin) else {
            return Err(CHANGED.into());
        };
        if origin != expected
            || Instant::now() >= until
            || stop.load(Ordering::Acquire)
            || Profile::read()?.key() != self.prefs.profile_key
        {
            navigation::clear();
            return Err(CHANGED.into());
        }
        match review {
            Review::Question(text, consent, input) => self
                .question(&text, origin, input, stop, Some(consent))?
                .ok_or_else(|| CHANGED.into()),
            Review::Propose(text) => {
                self.replies
                    .send(Reply::Status("Checking the proposed steps…".into()))
                    .map_err(|_| STOPPED)?;
                let proposal = planning::propose(&text, &target, &self.prefs, &self.catalog, stop)?;
                let surface =
                    plan_surface(&proposal.steps, || navigation::Surface::capture(&target))?;
                Ok(self.review(
                    Review::Execute(proposal.steps, surface),
                    origin,
                    format!("Run these steps?\n{}", proposal.summary),
                ))
            }
            Review::Execute(steps, surface) => {
                if surface.is_some_and(|view| !view.current(&target)) {
                    return Err(CHANGED.into());
                }
                self.execute(steps, origin, stop)
            }
            Review::Navigation => {
                let Some(helper) = executor::Executor::continuation(&mut self.helper) else {
                    navigation::clear();
                    return Err(CHANGED.into());
                };
                let result = navigation::approve(
                    origin,
                    helper,
                    || self.model.get(&self.dir, self.prefs.anonymous),
                    stop,
                )?;
                Ok(self.navigation_reply(result, origin))
            }
        }
    }

    fn navigation_reply(&mut self, reply: Reply, origin: (isize, u32)) -> Reply {
        if let Reply::ReviewNavigation(_, until) = &reply {
            self.pending_review = Some((*until, origin, Review::Navigation));
        }
        reply
    }

    fn question(
        &mut self,
        text: &str,
        origin: (isize, u32),
        input: Input,
        stop: &AtomicBool,
        consent: Option<chat::Consent>,
    ) -> Result<Option<Reply>, String> {
        match self.chat.answer(
            text,
            origin,
            &self.prefs,
            stop,
            |status| {
                let _ = self.replies.send(Reply::Status(status));
            },
            consent,
        )? {
            Some(chat::Response::Review(prompt, consent)) => Ok(Some(self.review(
                Review::Question(text.into(), consent, input),
                origin,
                prompt,
            ))),
            Some(chat::Response::Answer(answer)) => {
                self.read_answer(input, text, &answer, stop);
                Ok(Some(Reply::Done(answer)))
            }
            None => Ok(None),
        }
    }

    fn suggest(
        &mut self,
        text: &str,
        input: Input,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        if !app_purpose(text) {
            return Ok(None);
        }
        if !self.await_catalog(cancel)? {
            return Err("I couldn’t verify the installed apps. Try the app’s name.".into());
        }
        if self.model.get(&self.dir, self.prefs.anonymous).is_none()
            && matches!(self.model, LocalModel::Starting(_))
            && self.catalog.may_rank_role(text)
        {
            let _ = self.replies.send(Reply::Status("Starting Veya…".into()));
            self.model.wait_start(cancel, Duration::from_secs(4))?;
        }
        if cancel.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        Ok(self.role_proposal(text, input, cancel))
    }

    fn role_proposal(&mut self, text: &str, input: Input, cancel: &AtomicBool) -> Option<String> {
        let LocalModel::Ready(client) = &mut self.model else {
            return None;
        };
        let id = self
            .catalog
            .suggest_role(client, text, input.locale(), cancel)
            .ok()??;
        let app = self.catalog.resolve(&id)?;
        // Never parse a model label or observed Start menu name as a command. Only propose
        // a known role, and make sure that exact command resolves to the same app.
        let phrase = format!("Open {}", id.replace('_', " "));
        let steps = workflow::compile(&phrase, &self.catalog, &self.prefs)?;
        matches!(&steps[..],[workflow::Action::App(found,_)] if found.action==app.action)
            .then_some(phrase)
    }

    fn execute(
        &mut self,
        steps: Vec<workflow::Action>,
        origin: (isize, u32),
        stop: &AtomicBool,
    ) -> Result<Reply, String> {
        let result = workflow::run(
            steps,
            origin,
            &self.catalog,
            executor::Executor::for_request(&mut self.helper, &self.dir, EXECUTOR)?,
            stop,
        );
        if self.prefs.anonymous {
            navigation::forget_point();
        }
        if result.is_err() {
            self.helper.take();
        }
        result.map(Reply::Done)
    }

    fn read_answer(&mut self, input: Input, text: &str, answer: &str, stop: &AtomicBool) {
        if let Input::Voice(language) = input
            && self.prefs.spoken
            && !self.meeting.active()
            // Don't pause listening and discard queued commands for a missing voice pack.
            && crate::downloads::installed(crate::downloads::Pack::ReplyVoices, &self.dir)
            && !stop.load(Ordering::Acquire)
        {
            self.speaker.speak(&self.dir, text, answer, language);
        }
    }

    fn finish_scan(&mut self, snapshot: Option<catalog::Catalog>) -> bool {
        self.pending = None;
        self.scan_failed = snapshot.is_none();
        if let Some(snapshot) = snapshot {
            self.catalog.replace_apps(snapshot);
            self.next_scan = Instant::now() + Duration::from_secs(120);
            true
        } else {
            // Keep the last good index. Retry on demand rather than spawning
            // a new thread for every utterance during a shell outage.
            self.next_scan = Instant::now() + Duration::from_secs(2);
            false
        }
    }

    fn refresh_catalog(&mut self) {
        // Never delay the microphone for a scan. Reuse a completed snapshot
        // even when the first command after launch is spoken.
        if let Some(result) = self.pending.as_ref().map(Receiver::try_recv) {
            let snapshot = match result {
                Ok(snapshot) => Some(snapshot),
                Err(mpsc::TryRecvError::Disconnected) => None,
                Err(mpsc::TryRecvError::Empty) => return,
            };
            self.finish_scan(snapshot);
        } else if Instant::now() >= self.next_scan {
            self.pending = Some(scan(&self.memory));
        }
    }

    // A pending index can finish while we parse the request. Wait only for
    // commands whose meaning depends on that index, and remain cancellable.
    fn await_catalog(&mut self, stop: &AtomicBool) -> Result<bool, String> {
        let Some(pending) = &self.pending else {
            return Ok(!self.scan_failed);
        };
        let deadline = Instant::now() + Duration::from_millis(600);
        loop {
            if stop.load(Ordering::Acquire) {
                return Err(STOPPED.into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            match pending.recv_timeout(left.min(Duration::from_millis(12))) {
                Ok(snapshot) => return Ok(self.finish_scan(Some(snapshot))),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(self.finish_scan(None)),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn parse_plan(&mut self, text: &str, stop: &AtomicBool) -> Result<Vec<plan::Step>, String> {
        if stop.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        let mut ready = Ok(true);
        let steps = plan::parse_with_catalog(text, |label| {
            // Dotted names and Norwegian compounds need this check. A cached exact app
            // still gets live executor verification. Absence in a stale
            // index is never evidence that the user meant a website.
            if matches!(ready, Ok(true)) && (self.pending.is_some() || self.scan_failed) {
                if self.catalog.exact_installed(label) {
                    return true;
                }
                ready = self.await_catalog(stop);
            }
            self.catalog.has_direct_name(label)
        })
        .unwrap_or_default();
        if !ready? {
            return Err("Still checking installed apps. Try again or specify a browser.".into());
        }
        // Only navigation can review a translated search field while retaining
        // the requested scope. Keep complete workflows on their original path.
        if matches!(steps.as_slice(), [plan::Step::Point(_)]) && navigation::scoped_point(text) {
            return Ok(Vec::new());
        }
        Ok(steps)
    }

    fn resolve_steps(
        &mut self,
        steps: &[plan::Step],
        stop: &AtomicBool,
    ) -> Result<Option<Vec<workflow::Action>>, String> {
        if stop.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        // The executor can recheck an exact Start entry, but cannot tell if a
        // new app makes an alias, role or favorite ambiguous. Resolve the whole
        // workflow against one snapshot before looking up any live windows.
        if (self.pending.is_some() || self.scan_failed)
            && steps.iter().any(|step| match step {
                plan::Step::Launch(name) | plan::Step::Focus(name) => {
                    !matches!(name.as_str(), "calculator" | "notepad" | "file explorer")
                        && !self.catalog.exact_installed(name)
                }
                plan::Step::Purpose(_) => true,
                _ => false,
            })
            && !self.await_catalog(stop)?
        {
            return Err("I couldn’t verify the installed apps. Try the app’s name.".into());
        }
        let mut actions = workflow::resolve(steps, &self.catalog, &self.prefs)?;
        if actions.is_none()
            && self.pending.is_some()
            && (self.prefs.desktop_mail || self.prefs.anonymous)
            && steps.iter().any(|step| step.mail_view().is_some())
            && self.await_catalog(stop)?
        {
            actions = workflow::resolve(steps, &self.catalog, &self.prefs)?;
        }
        Ok(actions)
    }

    fn run_steps(
        &mut self,
        steps: &[plan::Step],
        text: &str,
        binding: (isize, u32),
        input: Input,
        stop: &AtomicBool,
    ) -> Result<Option<Reply>, String> {
        if steps.is_empty() {
            return Ok(None);
        }
        if let Some(actions) = self.resolve_steps(steps, stop)? {
            self.chat.clear();
            if let [workflow::Action::Answer(answer)] = &actions[..] {
                self.read_answer(input, text, answer, stop);
                return Ok(Some(Reply::Done(answer.clone())));
            }
            return self.execute(actions, binding, stop).map(Some);
        }
        if steps.iter().any(|s| matches!(s, plan::Step::Purpose(_))) {
            return Err(
                "I couldn’t match every step to one installed app. Try naming the app.".into(),
            );
        }
        if let Some(views) = mail::Views::from_steps(steps) {
            self.chat.clear();
            return views
                .run(
                    text,
                    binding,
                    &self.catalog,
                    executor::Executor::for_request(&mut self.helper, &self.dir, EXECUTOR)?,
                    &self.prefs,
                    stop,
                )
                .map(|answer| Some(Reply::Done(answer)));
        }
        Ok(None)
    }

    fn submit(
        &mut self,
        text: String,
        origin: isize,
        pid: u32,
        input: Input,
        stop: &AtomicBool,
    ) -> Result<Reply, String> {
        let text = text.trim();
        if text.is_empty()
            || text.encode_utf16().count() > 4096
            || text.chars().any(char::is_control)
        {
            return Err("Enter a single command of up to 4,096 characters.".into());
        }
        if stop.load(Ordering::Acquire) {
            return Ok(Reply::Hide);
        }
        let mut subject = std::mem::take(&mut self.app_subject);
        let command = text.to_lowercase();
        if let Some(control) = session_command(&command) {
            mail::clear();
            if control == SessionCommand::Status {
                return Ok(self.status());
            }
            // Discard queued speech and any per-session spelling hints before
            // announcing a reset. An older transcript must not run afterwards.
            if let Some(gate) = &self.speaker.gate {
                gate.stop();
            }
            if control != SessionCommand::Clear {
                return self.settings(stop, control == SessionCommand::Downloads);
            }
            self.chat.clear();
            self.memory.clear();
            navigation::forget_point();
            // Acknowledge deletion of the worker's decision cache before
            // reusing its loaded weights. A starting worker has no history.
            if let Some(client) = self.model.get(&self.dir, self.prefs.anonymous)
                && client.clear().is_err()
            {
                self.model = LocalModel::Starting(warm(self.dir.clone(), self.prefs.anonymous));
            }
            return Ok(Reply::Done("Session cleared.".into()));
        }
        if mail::continuing(text) {
            self.chat.clear();
            return mail::run(
                text,
                (origin, pid),
                &self.catalog,
                executor::Executor::for_request(&mut self.helper, &self.dir, EXECUTOR)?,
                &self.prefs,
                stop,
            )
            .map(Reply::Done);
        }
        mail::clear();
        // Only exact, complete commands may bypass free-form classification.
        // Mail continuations and session controls always take priority.
        let exact = command.trim_end_matches(['.', '!', '?']);
        let quick = direct_plan(exact);
        if quick.is_none()
            && let Some(command) = meeting::parse(text)
        {
            if let Some(gate) = &self.speaker.gate {
                gate.stop();
            }
            self.chat.clear();
            return self
                .meeting
                .handle(command, (origin, pid), &self.dir, &self.prefs, stop)
                .map(Reply::Done);
        }
        let binding = (origin, pid);
        let fact = if quick.is_none() {
            facts::request(exact)
        } else {
            None
        };
        // Reading history must not race a new observation of the current
        // chat or site. Only opted-in app history needs the Start index.
        if quick.is_none()
            && fact.is_none()
            && let Some(request) = self.memory.request(text)
        {
            if request.needs_catalog {
                self.refresh_catalog();
            }
            self.chat.clear();
            return Ok(Reply::Done(self.memory.query(request)));
        }
        if fact
            .as_ref()
            .is_none_or(|(request, _)| request.needs_catalog(&subject, &self.prefs))
        {
            self.refresh_catalog();
            if self.prefs.context
                && !self.prefs.anonymous
                && self.memory.observing_enabled()
                && let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == binding)
            {
                self.memory.observe(&target);
            }
        }
        if let Some(steps) = quick {
            return self.run_steps(&steps, text, binding, input, stop)?.ok_or_else(|| {
                "I couldn’t verify the destination. Check the app and Glide's active window settings.".into()
            });
        }
        if let Some(answer) = facts::answer(fact, binding, &self.catalog, &self.prefs, &mut subject)
        {
            self.app_subject = subject;
            self.chat.clear();
            self.read_answer(input, text, &answer, stop);
            return Ok(Reply::Done(answer));
        }
        if let Some(choices) = natural::news(text) {
            // “First” now refers to the local site list, never an older
            // provider question waiting for a choice.
            self.chat.clear();
            let prompt = if choices.first() == Some(&"vg.no") {
                "Hvilken avis vil du åpne?"
            } else {
                "Which site should I open?"
            };
            return Ok(Reply::Done(format!("{prompt}\n{}", choices.join(" · "))));
        }
        if let Some(question) = natural::provider_question(text, &self.prefs.provider_name)? {
            return self.question(&question, binding, input, stop, None)?.ok_or_else(|| {
                "I couldn’t share this question. Rephrase it without private details or actions.".into()
            });
        }
        if messages::matches(text) {
            self.chat.clear();
            if let Some(edit) = messages::suggest(text, binding, &self.prefs, stop) {
                return Ok(Reply::Suggest(edit));
            }
            return messages::run(
                text,
                binding,
                &self.catalog,
                executor::Executor::for_request(&mut self.helper, &self.dir, EXECUTOR)?,
                &self.prefs,
                stop,
            )
            .map(Reply::Done);
        }
        let original = text;
        let normalized = natural::normalize(text);
        let text = normalized.as_str();
        if crate::questions::guide_request(text) {
            return self.question(text, binding, input, stop, None)?.ok_or_else(|| {
                "I couldn’t find a guide locally. Check the active window and your provider settings.".into()
            });
        }
        if calculator::matches(text) {
            self.chat.clear();
            return calculator::run(
                text,
                binding,
                &self.catalog,
                executor::Executor::for_request(&mut self.helper, &self.dir, EXECUTOR)?,
                stop,
            )
            .map(Reply::Done);
        }
        let steps = self.parse_plan(text, stop)?;
        if let Some(reply) = self.run_steps(&steps, text, binding, input, stop)? {
            return Ok(reply);
        }
        if let Some(proposal) = self.suggest(text, input, stop)? {
            self.chat.clear();
            return Ok(Reply::Suggest(proposal));
        }
        let message = text != original && messages::matches(text);
        if message || mail::matches(text) {
            self.chat.clear();
            if message && let Some(edit) = messages::suggest(text, binding, &self.prefs, stop) {
                return Ok(Reply::Suggest(edit));
            }
            let route = if message { messages::run } else { mail::run };
            return route(
                text,
                binding,
                &self.catalog,
                executor::Executor::for_request(&mut self.helper, &self.dir, EXECUTOR)?,
                &self.prefs,
                stop,
            )
            .map(Reply::Done);
        }
        if let Some(request) = navigation::parse(text) {
            self.chat.clear();
            let result = navigation::run(
                request,
                binding,
                executor::Executor::for_request(&mut self.helper, &self.dir, EXECUTOR)?,
                || self.model.get(&self.dir, self.prefs.anonymous),
                &self.prefs,
                input.locale(),
                stop,
            )?;
            return Ok(self.navigation_reply(result, binding));
        }
        if let Some(answer) = self.question(text, binding, input, stop, None)? {
            return Ok(answer);
        }
        if self.prefs.context
            && !self.prefs.provider_name.is_empty()
            && let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == binding)
            && planning::eligible(text, &target)
        {
            return Ok(self.review(
                Review::Propose(text.into()),
                binding,
                format!(
                    "Ask {} to plan this task using the request and app name?\n“{text}”",
                    self.prefs.provider_name
                ),
            ));
        }
        Err(if self.prefs.provider_name.is_empty() {
            "No local match. Open Settings to connect a provider for questions."
        } else {
            "I couldn’t verify a safe action. Name the app and what you want to do."
        }
        .into())
    }

    fn spoken_app_review(
        &self,
        text: &str,
        language: Option<crate::synth::Language>,
        scope: Option<(isize, u32)>,
    ) -> Option<Reply> {
        if !self.prefs.context || self.prefs.anonymous {
            return None;
        }
        let scope = scope?;
        let app = catalog::foreground().filter(|t| (t.window, t.pid) == scope)?;
        let edit = messages::review_spoken_app(text, &app.process)?;
        Some(Reply::VoiceReview(edit, language, scope))
    }

    fn continuous(
        &mut self,
        signals: &Signals,
        pack: voice::Pack,
        hints: voice::Hints,
    ) -> Result<Reply, String> {
        let replies = self.replies.clone();
        let stream = voice::Continuous::start(pack, hints, signals.cancel.clone(), move |phase| {
            replies.send(Reply::Microphone(phase)).map_err(|_| STOPPED)
        })?;
        let gate = stream.gate();
        *signals.gate.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate.clone());
        self.speaker.gate = Some(gate.clone());
        let mut last = Reply::Hide;
        let result = (|| {
            while let Some(command) = stream.next(&signals.stop, &signals.cancel)? {
                if signals.stop.load(Ordering::Acquire) || signals.cancel.load(Ordering::Acquire) {
                    break;
                }
                if Profile::read()?.key() != self.prefs.profile_key {
                    mail::clear();
                    return Err("Settings changed. Open and close Settings, then try again.".into());
                }
                let voice::Transcript { text, language } = command.line;
                if !command.joined
                    && let Some(review) = self.spoken_app_review(&text, language, command.scope)
                {
                    return Ok(review);
                }
                if self.prefs.review_voice
                    || command.scope.is_none()
                    || command.joined
                        && (messages::matches(&text)
                            || mail::matches(&text) && plan::parse(&text).is_none())
                {
                    return Ok(voice_review(text, language, command.scope));
                }
                let Some(target) = catalog::foreground() else {
                    self.replies
                        .send(Reply::Status("Switch to the app you want to use.".into()))
                        .map_err(|_| STOPPED)?;
                    continue;
                };
                if command.scope != Some((target.window, target.pid)) {
                    return Ok(voice_review(text, language, command.scope));
                }
                self.speaker.stop();
                let reply = self
                    .submit(
                        text,
                        target.window,
                        target.pid,
                        Input::Voice(language),
                        &signals.cancel,
                    )
                    .unwrap_or_else(Reply::Done);
                match reply {
                    Reply::Done(text) => {
                        self.replies
                            .send(Reply::VoiceAnswer(text.clone()))
                            .map_err(|_| STOPPED)?;
                        last = Reply::Done(text);
                    }
                    other => return Ok(other),
                }
            }
            Ok(last)
        })();
        gate.stop();
        self.speaker.gate = None;
        signals
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        result
    }

    fn handle(&mut self, request: Request, signals: &Signals) -> Result<Reply, String> {
        let cancel = &signals.cancel;
        if !matches!(request, Request::Approve { .. }) {
            self.clear_pending();
        }
        match request {
            Request::Status => Ok(self.status()),
            Request::Settings | Request::Setup => {
                mail::clear();
                self.settings(cancel, matches!(request, Request::Setup))
            }
            Request::Approve { origin, pid } => self.approve((origin, pid), cancel),
            Request::Submit { text, origin, pid } => {
                self.submit(text, origin, pid, Input::Typed, cancel)
            }
            Request::ReviewedVoice {
                text,
                origin,
                pid,
                language,
            } => {
                if Profile::read()?.key() != self.prefs.profile_key
                    || !catalog::foreground().is_some_and(|t| (t.window, t.pid) == (origin, pid))
                {
                    mail::clear();
                    return Err(
                        "The target or settings changed. Please repeat your request.".into(),
                    );
                }
                self.submit(text, origin, pid, Input::Voice(language), cancel)
            }
            Request::Voice { origin, pid, hold } => {
                let profile = Profile::read()?;
                if profile.key() != self.prefs.profile_key {
                    return Err("Settings changed. Open and close Settings, then try again.".into());
                }
                let pack = voice::installed(&self.dir, &profile)
                    .ok_or("Open Settings → Downloads and install a speech model.")?;
                if self.prefs.context && !self.prefs.anonymous {
                    self.refresh_catalog();
                }
                let hints = if !pack.uses_hints() {
                    voice::Hints::default()
                } else {
                    voice::Hints::for_catalog(&self.catalog, &self.prefs, &self.memory, &profile)
                };
                drop(profile);
                if self.prefs.voice_toggle && !hold {
                    return self.continuous(signals, pack, hints);
                }
                let (voice::Transcript { text, language }, stable) = voice::listen(
                    pack,
                    &signals.stop,
                    cancel,
                    hints.bound(Some((origin, pid))),
                    |phase| {
                        self.replies
                            .send(Reply::Microphone(phase))
                            .map_err(|_| STOPPED)
                    },
                )?;
                if cancel.load(Ordering::Acquire) {
                    return Ok(Reply::Hide);
                }
                if natural::thinking(&text) {
                    return Ok(Reply::Hide);
                }
                if Profile::read()?.key() != self.prefs.profile_key {
                    mail::clear();
                    return Err("Settings changed. Open and close Settings, then try again.".into());
                }
                if !stable {
                    return Ok(voice_review(text, language, Some((origin, pid))));
                }
                if let Some(review) = self.spoken_app_review(&text, language, Some((origin, pid))) {
                    return Ok(review);
                }
                if self.prefs.review_voice
                    || natural::incomplete(&text)
                    || !catalog::foreground().is_some_and(|t| (t.window, t.pid) == (origin, pid))
                {
                    return Ok(voice_review(text, language, Some((origin, pid))));
                }
                self.replies
                    .send(Reply::Status("Working…".into()))
                    .map_err(|_| STOPPED)?;
                self.submit(text, origin, pid, Input::Voice(language), cancel)
            }
            _ => Ok(Reply::Hide),
        }
    }
}

#[derive(Default)]
struct Signals {
    gate: std::sync::Mutex<Option<voice::Gate>>,
    stop: AtomicBool,
    cancel: Arc<AtomicBool>,
}

fn desktop(dir: PathBuf) -> Result<(), String> {
    let prefs = Prefs::load();
    let (tx, rx) = mpsc::channel();
    let (replies, view) = mpsc::channel();
    let (send, jobs) = mpsc::sync_channel::<(Request, Arc<Signals>)>(1);
    // The dispatcher can interrupt the current request even if UI Automation or speech is waiting.
    let dispatcher = thread::spawn(move || {
        let mut current = Arc::new(Signals::default());
        while let Ok(request) = rx.recv() {
            match request {
                Request::Quit => break,
                Request::StopVoice | Request::Cancel => {
                    if matches!(request, Request::Cancel) {
                        current.cancel.store(true, Ordering::Release);
                    } else {
                        current.stop.store(true, Ordering::Release);
                    }
                    if let Ok(guard) = current.gate.lock()
                        && let Some(gate) = guard.as_ref()
                    {
                        gate.stop();
                    }
                }
                Request::StopReply => {
                    // An already queued command also stops playback. Keep the
                    // dispatcher free to cancel an in-flight request immediately.
                    let _ = send.try_send((request, current.clone()));
                }
                _ => {
                    current = Arc::new(Signals::default());
                    if send.send((request, current.clone())).is_err() {
                        break;
                    }
                }
            }
        }
        current.cancel.store(true, Ordering::Release);
    });
    let initial = prefs.clone();
    let actions = thread::spawn(move || {
        let mut host = Host::new(dir, initial, ui::ResponseTx::new(replies));
        loop {
            // No polling when idle. Drop expired text even if the user never
            // submits another question in this session.
            let review = host
                .pending_review
                .as_ref()
                .map(|(until, _, _)| until.saturating_duration_since(Instant::now()));
            let job = if let Some(left) = [
                host.chat.expires_in(),
                host.app_subject.expires_in(),
                review,
                mail::expires_in(),
            ]
            .into_iter()
            .flatten()
            .min()
            {
                match jobs.recv_timeout(left) {
                    Ok(job) => Some(job),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if host.chat.expires_in().is_some_and(|d| d.is_zero()) {
                            host.chat.clear();
                        }
                        if host.app_subject.expires_in().is_some_and(|d| d.is_zero()) {
                            host.app_subject = facts::Subject::Unavailable;
                        }
                        if mail::expires_in().is_some_and(|d| d.is_zero()) {
                            mail::clear();
                        }
                        if host
                            .pending_review
                            .as_ref()
                            .is_some_and(|(until, _, _)| Instant::now() >= *until)
                        {
                            host.clear_pending();
                        }
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                }
            } else {
                jobs.recv().ok()
            };
            let Some((request, signals)) = job else { break };
            host.speaker.stop();
            if matches!(request, Request::StopReply) {
                host.clear_pending();
                mail::clear();
                continue;
            }
            let reply = host.handle(request, &signals).unwrap_or_else(Reply::Done);
            if signals.cancel.load(Ordering::Acquire) {
                host.app_subject = facts::Subject::None;
                host.clear_pending();
                mail::clear();
                host.speaker.stop();
            }
            if host.replies.send(reply).is_err() {
                break;
            }
        }
    });
    let result = ui::run(tx, view, prefs);
    let _ = dispatcher.join();
    let _ = actions.join();
    result
}

fn check(dir: &Path, model: bool, bilingual: bool) -> Result<(), String> {
    ui::smoke()?;
    settings_ui::smoke()?;
    let mut helper = open_helper(dir)?;
    let stop = AtomicBool::new(false);
    helper.execute(json!({"ping":{}}), &stop)?;
    let _worker = executor::verified_file(&dir.join("veya-worker.exe"), WORKER, None)?;
    for command in [
        "Open my email and check my calendar for today",
        "Åpne e-posten min og sjekk kalenderen min i dag",
    ] {
        if !matches!(
            plan::parse(command).as_deref(),
            Some([plan::Step::Mail, plan::Step::Calendar { today: true }])
        ) {
            return Err("Mail and calendar plan failed.".into());
        }
    }
    if model {
        let mut client = veya::open(dir, WORKER, true)?;
        let choices = vec![
            ("payment".into(), "billing, payments and charges".into()),
            ("delivery".into(), "shipping, tracking and delivery".into()),
            (
                "access".into(),
                "account login and password problems".into(),
            ),
        ];
        if client
            .choose(
                "I paid twice for the same order.",
                "Which team should help?",
                &choices,
                0.75,
                &stop,
            )?
            .as_deref()
            != Some("payment")
        {
            return Err("Decision failed.".into());
        }
        if bilingual
            && (!client.multilingual()
                || client
                    .choose(
                        "Jeg har glemt passordet til kontoen min.",
                        "Which support team should take this request?",
                        &choices,
                        0.75,
                        &stop,
                    )?
                    .as_deref()
                    != Some("access"))
        {
            return Err("Multilingual decision failed.".into());
        }
    }
    Ok(())
}

pub fn start() -> ExitCode {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("runtime")))
    else {
        return ExitCode::FAILURE;
    };
    // SAFETY: Set once before creating any native windows.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let install = matches!(args.as_slice(), [arg] if arg == OsStr::new("--install-veya-bilingual"));
    if let [arg] = args.as_slice()
        && !install
    {
        if arg == OsStr::new("--speech-engine") {
            return match voice::serve_accelerator(&dir) {
                Ok(()) => ExitCode::SUCCESS,
                Err(()) => ExitCode::FAILURE,
            };
        }
        if arg == OsStr::new("--reply-engine") {
            return match crate::synth::run(&dir) {
                Ok(()) => ExitCode::SUCCESS,
                Err(()) => ExitCode::FAILURE,
            };
        }
        let bilingual = arg == OsStr::new("--check-bilingual");
        if arg == OsStr::new("--check-install") || arg == OsStr::new("--check-model") || bilingual {
            return match check(&dir, arg != OsStr::new("--check-install"), bilingual) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            };
        }
        return ExitCode::from(2);
    }
    if !args.is_empty() && !install {
        return ExitCode::from(2);
    }
    // SAFETY: Name and class are static NUL-terminated strings. Only a notification
    // without arguments is sent, never a command or pointer into another process.
    let mutex = unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, w!("Local\\Glide.Native.Running"));
        if handle.is_null() {
            return ExitCode::FAILURE;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if install {
                CloseHandle(handle);
                return ExitCode::from(3);
            }
            let existing = FindWindowW(w!("Glide.Native.CommandBar"), std::ptr::null());
            if !existing.is_null() {
                PostMessageW(existing, WM_APP + 2, 0, 0);
            }
            CloseHandle(handle);
            return ExitCode::SUCCESS;
        }
        handle
    };
    if install {
        let result = check(&dir, false, false)
            .and_then(|_| crate::downloads::add_bilingual(&dir))
            .and_then(|_| check(&dir, true, true));
        // SAFETY: This invocation acquired the singleton handle before installing.
        unsafe { CloseHandle(mutex) };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    let result = desktop(dir);
    // SAFETY: The application owns this mutex until shutdown. Error strings are constant.
    unsafe {
        CloseHandle(mutex);
        if result.is_err() {
            MessageBoxW(
                std::ptr::null_mut(),
                w!("Could not start Glide. Check that you extracted the whole folder."),
                w!("Glide"),
                MB_ICONERROR,
            );
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    // No shell scans, model startup, user profile reads or worker processes.
    fn catalog_host(names: &[&str]) -> Host {
        Host {
            dir: PathBuf::new(),
            replies: ui::ResponseTx::new(mpsc::channel().0),
            prefs: Prefs::from_settings(None),
            pointer: None,
            catalog: catalog::synthetic_apps(names),
            pending: None,
            next_scan: Instant::now(),
            scan_failed: false,
            model: LocalModel::Released,
            helper: None,
            chat: chat::Chat::default(),
            app_subject: facts::Subject::default(),
            speaker: reply::Speaker::default(),
            memory: Memory::default(),
            meeting: meeting::Assistant::default(),
            pending_review: None,
        }
    }

    #[test]
    fn history_reads_do_not_start_discovery_or_reuse_a_provider_choice() {
        let mut host = catalog_host(&[]);
        let stop = AtomicBool::new(false);
        for (request, expected) in [
            ("Show recent sites", "chat and site"),
            (
                "Hei Glide, hvem snakket jeg sist med på Teams?",
                "chat and site",
            ),
            ("Which apps do I use most?", "app history"),
            ("Kan du vise siste nettsider?", "chat and site"),
        ] {
            host.chat = chat::Chat::awaiting_choice();
            let reply = host.submit(request.into(), 11, 22, Input::Typed, &stop);
            assert!(
                matches!(reply, Ok(Reply::Done(text)) if text.contains(expected)),
                "{request}"
            );
            assert!(host.pending.is_none(), "{request}");
            assert!(host.chat.expires_in().is_none());
        }
    }

    #[test]
    fn date_and_time_answers_skip_app_discovery_even_with_wake_words() {
        let mut host = catalog_host(&[]);
        let stop = AtomicBool::new(false);
        for (request, expected) in [
            ("Glide, what's the date today?", ", "),
            ("Hei Glide, hva er klokka?", "Klokka er "),
            ("Hey, Glide: what time is it?", "It’s "),
            ("Kan du si meg hvilken dato det er, takk?", "Det er "),
            ("What is the date?", ", "),
        ] {
            host.chat = chat::Chat::awaiting_choice();
            let result = host.submit(request.into(), 11, 22, Input::Typed, &stop);
            assert!(
                matches!(result, Ok(Reply::Done(text)) if text.contains(expected)),
                "{request}"
            );
            assert!(host.chat.expires_in().is_none());
            assert!(host.pending.is_none(), "{request}");
        }
    }

    #[test]
    fn a_single_question_can_get_the_date_and_time_without_a_scan() {
        let mut host = catalog_host(&[]);
        host.next_scan = Instant::now() + Duration::from_secs(120);
        let stop = AtomicBool::new(false);
        for (question, day, time) in [
            ("What’s the date and time?", ", ", "It’s "),
            ("What time and date is it?", ", ", "It’s "),
            (
                "Hei Glide, hva er datoen og klokka?",
                "Det er ",
                "Klokka er ",
            ),
            (
                "Hva er klokken og hvilken dato er det?",
                "Det er ",
                "Klokka er ",
            ),
        ] {
            // A ready index must stay untouched when a request needs only local time.
            let (tx, rx) = mpsc::channel();
            tx.send(catalog::synthetic_apps(&[])).unwrap();
            host.pending = Some(rx);
            host.chat = chat::Chat::awaiting_choice();
            let result = host.submit(question.into(), 11, 22, Input::Voice(None), &stop);
            assert!(
                matches!(result, Ok(Reply::Done(ref s)) if s.contains(day) && s.contains(time)),
                "{question}"
            );
            assert!(host.pending.is_some());
            assert!(host.chat.expires_in().is_none());
        }
    }

    #[test]
    fn unavailable_app_answers_leave_the_start_index_alone() {
        let mut host = catalog_host(&[]);
        let stop = AtomicBool::new(false);
        for (question, context, expected) in [
            ("Which app am I in?", false, "recognition is off"),
            ("What version is this app?", false, "recognition is off"),
            ("Which version is it?", true, "couldn’t verify"),
        ] {
            let (tx, rx) = mpsc::channel();
            tx.send(catalog::synthetic_apps(&[])).unwrap();
            host.pending = Some(rx);
            host.prefs.context = context;
            host.app_subject = facts::Subject::Unavailable;
            let result = host.submit(question.into(), 11, 22, Input::Typed, &stop);
            assert!(matches!(result, Ok(Reply::Done(s)) if s.contains(expected)));
            assert!(host.pending.is_some(), "{question}");
        }
    }

    #[test]
    fn conversational_versions_respect_the_previous_app_subject() {
        let mut host = catalog_host(&[]);
        host.prefs.context = true;
        host.next_scan = Instant::now() + Duration::from_secs(120);
        let stop = AtomicBool::new(false);
        for (request, expected) in [
            ("And what version is it?", "couldn’t verify"),
            ("Which version is it running?", "couldn’t verify"),
            ("Og hvilken versjon har den?", "kunne ikke bekrefte"),
            ("Og hvilken versjon er det?", "kunne ikke bekrefte"),
        ] {
            host.app_subject = facts::Subject::Unavailable;
            host.chat = chat::Chat::awaiting_choice();
            let result = host.submit(request.into(), 11, 22, Input::Typed, &stop);
            assert!(
                matches!(result, Ok(Reply::Done(s)) if s.contains(expected)),
                "{request}"
            );
            assert!(matches!(host.app_subject, facts::Subject::None));
            assert!(host.chat.expires_in().is_none());
        }
    }

    #[test]
    fn tray_status_retires_the_active_app_and_provider_subjects_together() {
        let mut host = catalog_host(&[]);
        host.next_scan = Instant::now() + Duration::from_secs(120);
        host.app_subject = facts::Subject::App {
            stamp: [9; 32],
            profile: "example".into(),
            until: Instant::now() + Duration::from_secs(60),
        };
        host.chat = chat::Chat::awaiting_choice();
        let result = host.handle(Request::Status, &Signals::default()).unwrap();
        assert!(matches!(result, Reply::Done(_)));
        assert!(matches!(host.app_subject, facts::Subject::None));
        assert!(host.chat.expires_in().is_none());
    }

    #[test]
    fn meeting_controls_end_pending_provider_choices_and_stay_local() {
        let mut host = catalog_host(&[]);
        let stop = AtomicBool::new(false);
        for (command, input, expected) in [
            (
                "Stop recording my Teams meeting",
                Input::Typed,
                "No meeting",
            ),
            (
                "Hei, Glide! Stopp opptaket nå, takk",
                Input::Voice(None),
                "Ingen møteopptak",
            ),
            (
                "Stop transcribing now, please",
                Input::Voice(None),
                "No transcription",
            ),
            ("Tar du fortsatt opp?", Input::Typed, "Ingen møteopptak"),
        ] {
            host.chat = chat::Chat::awaiting_choice();
            let outcome = host.submit(command.into(), 11, 22, input, &stop).unwrap();
            assert!(
                matches!(outcome, Reply::Done(ref text) if text.starts_with(expected)),
                "{command}"
            );
            assert!(host.chat.expires_in().is_none());
        }
    }

    #[test]
    fn local_results_retire_unanswered_provider_choices() {
        let stop = AtomicBool::new(false);
        let mut host = catalog_host(&[]);
        host.next_scan = Instant::now() + Duration::from_secs(120);
        for request in [
            "Show recent apps",
            "Vis siste nettsider",
            "Read the news",
            "Vis nyhetene",
        ] {
            host.chat = chat::Chat::awaiting_choice();
            assert!(host.chat.expires_in().is_some());
            let reply = host
                .submit(request.into(), 11, 22, Input::Typed, &stop)
                .unwrap();
            assert!(matches!(reply, Reply::Done(_)), "{request}");
            assert!(host.chat.expires_in().is_none(), "{request}");
        }
    }

    #[test]
    fn only_single_scoped_points_defer_to_screen_navigation() {
        let stop = AtomicBool::new(false);
        let mut host = catalog_host(&[]);
        for command in ["Point to the project search", "Pek på kundesøket"] {
            let text = natural::normalize(command);
            assert!(matches!(
                plan::parse(&text).as_deref(),
                Some([plan::Step::Point(_)])
            ));
            assert!(host.parse_plan(&text, &stop).unwrap().is_empty());
            assert!(!app_purpose(&text) && !mail::matches(&text) && !messages::matches(&text));
            assert!(navigation::scoped_point(&text));
            assert!(navigation::parse(&text).is_some());
        }
        for command in [
            "Point to search in downloads",
            "Pek på søk i dokumenter",
            "Focus search in the bookmarks",
            "Fokuser på søk i historikken",
        ] {
            let text = natural::normalize(command);
            assert!(host.parse_plan(&text, &stop).unwrap().is_empty(), "{text}");
            assert!(!app_purpose(&text) && !mail::matches(&text) && !messages::matches(&text));
            assert!(navigation::parse(&text).is_some(), "{text}");
        }
        assert!(matches!(
            host.parse_plan("point to the search", &stop)
                .unwrap()
                .as_slice(),
            [plan::Step::Point(_)]
        ));
        assert!(matches!(
            host.parse_plan("click the project search", &stop)
                .unwrap()
                .as_slice(),
            [plan::Step::Click(_)]
        ));
        assert!(matches!(
            host.parse_plan("open notepad then point to the project search", &stop)
                .unwrap()
                .as_slice(),
            [plan::Step::Launch(_), plan::Step::Point(_)]
        ));
    }

    #[test]
    fn failed_scan_keeps_apps_and_blocks_implicit_web_until_recovery() {
        let stop = AtomicBool::new(false);
        let mut host = catalog_host(&["paint.net"]);
        host.pending = Some(mpsc::channel().1);
        let before = Instant::now();
        host.refresh_catalog();
        assert!(host.scan_failed && host.pending.is_none());
        assert!(host.next_scan >= before + Duration::from_secs(2));
        assert!(host.next_scan <= Instant::now() + Duration::from_secs(2));
        assert_eq!(
            host.parse_plan("open paint.net", &stop).unwrap(),
            [plan::Step::Launch("paint.net".into())]
        );
        assert!(host.parse_plan("open vg.no", &stop).is_err());
        assert_eq!(
            host.parse_plan("open vg.no in my browser", &stop).unwrap(),
            [plan::Step::Website("https://vg.no/".into())]
        );

        let (tx, rx) = mpsc::channel();
        host.pending = Some(rx);
        tx.send(catalog::synthetic_apps(&[])).unwrap();
        assert_eq!(
            host.parse_plan("open vg.no", &stop).unwrap(),
            [plan::Step::Website("https://vg.no/".into())]
        );
        assert!(!host.scan_failed && host.pending.is_none());
        assert_eq!(host.catalog.indexed_count(), 0);
    }

    #[test]
    fn exact_installed_name_skips_refresh_but_duplicate_requires_new_evidence() {
        let stop = AtomicBool::new(false);
        let mut host = catalog_host(&["paint.net", "battle.net", "Battle.net"]);
        // A disconnected channel makes an accidental wait observable without
        // scheduling any sleeps or racing the wall clock.
        host.pending = Some(mpsc::channel().1);
        assert_eq!(
            host.parse_plan("åpne paint.net", &stop).unwrap(),
            [plan::Step::Launch("paint.net".into())]
        );
        assert!(host.pending.is_some());
        assert!(host.parse_plan("open battle.net", &stop).is_err());
        assert!(host.scan_failed && host.pending.is_none());
        assert!(host.catalog.exact_installed("paint.net"));
    }

    #[test]
    fn favorites_survive_first_scan_failure_and_cannot_be_restored_by_a_late_scan() {
        let mut host = catalog_host(&[]);
        let profile = json!({"Favorites":[
            {"Name":"Example", "Path":r"C:\Fixture\Example.exe", "Fingerprint":"A".repeat(64)}
        ]});
        host.catalog.import(&profile);
        host.finish_scan(None);
        assert!(host.catalog.resolve("Example").is_some());
        host.finish_scan(Some(catalog::synthetic_apps(&["paint.net"])));
        assert!(host.catalog.resolve("Example").is_some());
        host.catalog.import(&Value::Null);
        host.finish_scan(Some(catalog::synthetic_apps(&["battle.net"])));
        assert!(host.catalog.resolve("Example").is_none());
        assert!(host.catalog.exact_installed("battle.net"));
    }

    #[test]
    fn voice_review_requires_a_bound_window_to_retain_language() {
        use crate::synth::Language::Norwegian;
        let draft = |scope| voice_review("Hva nå?".into(), Some(Norwegian), scope);
        assert!(matches!(
            draft(Some((11, 12))),
            Reply::VoiceReview(_, Some(Norwegian), (11, 12))
        ));
        for scope in [None, Some((0, 12)), Some((11, 0))] {
            assert!(matches!(draft(scope), Reply::Suggest(_)));
        }
    }

    #[test]
    fn reviewed_plans_bind_document_actions_but_not_independent_launches() {
        for action in [
            workflow::Action::Browser("next_tab".into()),
            workflow::Action::Point("Search".into()),
        ] {
            let plan = [action];
            assert!(plan_surface(&plan, || None::<u8>).is_err());
            assert_eq!(plan_surface(&plan, || Some(7)), Ok(Some(7)));
        }
        let host = catalog_host(&[]);
        let launch = workflow::compile("Open Calculator", &host.catalog, &host.prefs).unwrap();
        assert_eq!(
            plan_surface::<u8>(&launch, || panic!("unrelated page")),
            Ok(None)
        );
        assert!(plan_surface::<u8>(&[], || None).is_err());
    }

    #[test]
    fn a_cold_worker_retains_the_first_role_request_without_blocking_unrelated_work() {
        let stop = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let mut model = LocalModel::Starting(rx);
        assert!(model.wait_start(&stop, Duration::ZERO).is_err());
        tx.send(7).unwrap();
        stop.store(true, Ordering::Release);
        assert_eq!(
            model.wait_start(&stop, Duration::from_secs(1)),
            Err(STOPPED.into())
        );
        stop.store(false, Ordering::Release);
        model.wait_start(&stop, Duration::from_secs(1)).unwrap();
        assert!(matches!(model, LocalModel::Ready(7)));
        let mut failed = LocalModel::Starting(mpsc::channel::<bool>().1);
        failed.wait_start(&stop, Duration::from_secs(1)).unwrap();
        assert!(matches!(failed, LocalModel::Failed(_)));

        let mut host = catalog_host(&[]);
        host.pending = Some(mpsc::channel().1);
        assert!(
            host.suggest("open calculator", Input::Typed, &stop)
                .unwrap()
                .is_none()
        );
        assert!(host.pending.is_some());
        assert!(
            host.suggest("open a tool to arrange pictures", Input::Typed, &stop)
                .is_err()
        );
        assert!(host.scan_failed);
    }

    #[test]
    fn warm_worker_survives_repolls_and_recovers_after_exit() {
        let now = Instant::now();
        let (tx, rx) = mpsc::channel();
        let mut model = LocalModel::Starting(rx);
        let alive = |running: &mut bool| *running;
        let unexpected = || -> Receiver<bool> { panic!("started a duplicate worker") };
        assert!(model.poll(now, alive, unexpected).is_none());
        tx.send(true).unwrap();
        assert!(model.poll(now, alive, unexpected).is_some());
        *model.poll(now, alive, unexpected).unwrap() = false;
        let (tx, replacement) = mpsc::channel();
        assert!(model.poll(now, alive, || replacement).is_none());
        tx.send(true).unwrap();
        assert!(model.poll(now, alive, unexpected).is_some());
    }

    #[test]
    fn unavailable_worker_retries_only_after_backoff() {
        let now = Instant::now();
        let mut model = LocalModel::Starting(mpsc::channel::<bool>().1);
        let alive = |running: &mut bool| *running;
        let unexpected = || -> Receiver<bool> { panic!("retried too early") };
        for seconds in [0, 1, 29] {
            assert!(
                model
                    .poll(now + Duration::from_secs(seconds), alive, unexpected)
                    .is_none()
            );
        }
        let (tx, rx) = mpsc::channel();
        let later = now + Duration::from_secs(30);
        assert!(model.poll(later, alive, || rx).is_none());
        tx.send(true).unwrap();
        assert!(model.poll(later, alive, unexpected).is_some());
    }

    #[test]
    fn punctuated_session_controls_stay_local_and_match_only_complete_requests() {
        use SessionCommand::*;
        for (request, expected) in [
            ("clear session.", Clear),
            ("tøm økten!", Clear),
            ("open glide settings.", Settings),
            ("åpne glide innstillinger.", Settings),
            ("sett opp glide.", Downloads),
            ("glide status!", Status),
        ] {
            assert_eq!(session_command(request), Some(expected));
        }
        for request in [
            "clear session?",
            "never clear session.",
            "type clear session.",
            "settings and exit",
            "send to Ben: clear session.",
        ] {
            assert_eq!(session_command(request), None);
        }
    }

    #[test]
    fn spoken_session_reset_retires_the_active_listening_gate() {
        let mut host = catalog_host(&[]);
        for phrase in ["Clear session.", "Tøm økten!"] {
            let gate = voice::Gate::default();
            host.speaker.gate = Some(gate.clone());
            assert!(!gate.is_stopped());
            let result = host.submit(
                phrase.to_owned(),
                0,
                0,
                Input::Voice(None),
                &AtomicBool::new(false),
            );
            assert!(matches!(result, Ok(Reply::Done(answer)) if answer == "Session cleared."));
            assert!(gate.is_stopped());
        }
    }

    #[test]
    fn pending_scan_can_invalidate_an_entire_previously_resolved_plan() {
        use plan::Step::{Focus, Launch, Purpose};
        let stop = AtomicBool::new(false);
        for step in [
            Launch("grok bot".into()),
            Launch("notes".into()),
            Purpose("open a tool for taking notes".into()),
            Focus("grok bot".into()),
        ] {
            let mut host = catalog_host(&["GrokBot", "OneNote"]);
            assert!(host.catalog.resolve("grok bot").is_some());
            assert!(host.catalog.resolve("notes").is_some());
            let (tx, rx) = mpsc::channel();
            host.pending = Some(rx);
            tx.send(catalog::synthetic_apps(&[
                "GrokBot", "Grok Bot", "OneNote", "Notion",
            ]))
            .unwrap();
            let steps = [Launch("calculator".into()), step];
            assert!(host.resolve_steps(&steps, &stop).unwrap().is_none());
            assert!(host.pending.is_none());
        }
    }

    #[test]
    fn failed_refresh_blocks_favorites_and_roles_but_keeps_exact_launches_fast() {
        use plan::Step::Launch;
        let mut host = catalog_host(&["OneNote", "paint.net"]);
        host.catalog.import(&json!({"Favorites":[
            {"Name":"Example", "Path":r"C:\Fixture\Example.exe", "Fingerprint":"A".repeat(64)}
        ]}));
        assert!(host.catalog.resolve("Example").is_some());
        let stop = AtomicBool::new(false);
        let direct =
            ["paint.net", "calculator", "notepad", "file explorer"].map(|name| Launch(name.into()));
        host.pending = Some(mpsc::channel().1);
        assert_eq!(
            host.resolve_steps(&direct, &stop).unwrap().unwrap().len(),
            4
        );
        assert!(host.pending.is_some());
        let notes = [Launch("notes".into())];
        assert_eq!(
            host.resolve_steps(&notes, &AtomicBool::new(true))
                .unwrap_err(),
            STOPPED
        );
        assert!(host.pending.is_some());
        assert!(host.resolve_steps(&notes, &stop).is_err());
        assert!(host.scan_failed && host.pending.is_none());
        assert!(
            host.resolve_steps(&[Launch("Example".into())], &stop)
                .is_err()
        );
        assert_eq!(
            host.resolve_steps(&direct, &stop).unwrap().unwrap().len(),
            4
        );
    }

    #[test]
    fn unresolved_role_request_does_not_retry_a_failed_catalog_scan() {
        let mut host = catalog_host(&[]);
        let (tx, rx) = mpsc::channel();
        host.pending = Some(rx);
        drop(tx);
        let text = "open a program for editing diagrams";
        let result = host.run_steps(
            &[plan::Step::Launch(
                "a program for editing diagrams".to_owned(),
            )],
            text,
            (0, 0),
            Input::Typed,
            &AtomicBool::new(false),
        );
        assert!(matches!(result, Err(reason) if reason.contains("installed apps")));
        assert!(host.scan_failed);
    }

    #[test]
    fn slow_index_keeps_its_receiver_without_a_second_role_lookup() {
        let mut host = catalog_host(&[]);
        let (tx, rx) = mpsc::channel();
        host.pending = Some(rx);
        let text = "open a program for editing diagrams";
        let result = host.run_steps(
            &[plan::Step::Launch(
                "a program for editing diagrams".to_owned(),
            )],
            text,
            (0, 0),
            Input::Typed,
            &AtomicBool::new(false),
        );
        assert!(matches!(result, Err(reason) if reason.contains("installed apps")));
        assert!(host.pending.is_some());
        tx.send(catalog::synthetic_apps(&["Diagram Editor"]))
            .unwrap();
        host.refresh_catalog();
        assert!(host.catalog.exact_installed("diagram editor"));
    }

    #[test]
    fn scope_of_model_fallback() {
        for s in [
            "open a tool for editing spreadsheets",
            "åpne et program for å tegne",
        ] {
            assert!(app_purpose(s));
        }
        for s in [
            "open notes and send",
            "open chat app",
            "open a tool to not send",
            "I need help",
            "send to Johan",
        ] {
            assert!(!app_purpose(s));
        }
    }

    #[test]
    fn quick_dispatch_never_runs_a_command_prefix() {
        for phrase in [
            "open calculator",
            "åpne notisblokk",
            "scroll down",
            "neste fane",
            "open my email and check my calendar for today",
            "åpne epost og sjekk kalenderen i dag",
            "kan du åpne kalkulatoren",
            "next tab then zoom in",
            "åpne vg.no i nettleseren",
            "open example.org in my browser",
        ] {
            assert!(direct_plan(phrase).is_some(), "{phrase}");
            assert_eq!(direct_plan(phrase), plan::parse(phrase));
        }
        for phrase in [
            "open calculator and send it",
            "next tab then click send",
            "don't open calculator",
            "åpne epost og send til johan",
            "ask claude what's next",
            "how do i open my email",
            "sjekk ikke kalenderen",
            "open my email for work@example.org",
            "record my meeting",
            "open vg.no",
            "open example.org/AbCd in my browser",
            "open example.org in my browser then send",
            "kan du ikke åpne kalkulatoren",
            "next tab then zoom in then delete",
        ] {
            assert!(direct_plan(phrase).is_none(), "{phrase}");
        }
    }

    #[test]
    fn find_must_end_a_dependent_sequence_before_any_shortcut_runs() {
        let mut host = catalog_host(&[]);
        host.prefs = Prefs::from_settings(Some(&json!({})));
        for phrase in [
            "Next tab then find on page then zoom in",
            "Neste fane og så søk på siden og så zoom inn",
        ] {
            let steps = plan::parse(phrase).unwrap();
            let error = host
                .resolve_steps(&steps, &AtomicBool::new(false))
                .unwrap_err();
            assert!(error.contains("Find"), "{error}");
            assert!(workflow::compile(phrase, &host.catalog, &host.prefs).is_none());
        }
        for phrase in [
            "Next tab then find on page",
            "Find on page then open Calculator",
        ] {
            assert!(
                workflow::compile(phrase, &host.catalog, &host.prefs).is_some(),
                "{phrase}"
            );
        }
    }

    #[test]
    fn desktop_scrolling_can_finish_but_cannot_prove_a_following_control() {
        let mut host = catalog_host(&[]);
        host.prefs = Prefs::from_settings(Some(&json!({})));
        let steps = plan::parse("Open Calculator then scroll down then point to Help").unwrap();
        assert!(host.resolve_steps(&steps, &AtomicBool::new(false)).is_err());
        for phrase in [
            "Open Calculator then scroll down",
            "Scroll down then point to Help",
            "Open Calculator then scroll down then open Notepad",
        ] {
            assert!(
                workflow::compile(phrase, &host.catalog, &host.prefs).is_some(),
                "{phrase}"
            );
        }
    }

    #[test]
    fn compile_before_any_action() {
        let prefs = Prefs::from_settings(Some(&json!({})));
        let apps = catalog::Catalog::builtins();
        let compile = |text| workflow::compile(text, &apps, &prefs);
        assert!(matches!(
            compile("Open Calculator").as_deref(),
            Some([workflow::Action::App(..)])
        ));
        assert!(matches!(
            compile("Open Notepad then type ‘Hello’").as_deref(),
            Some([workflow::Action::App(..), workflow::Action::Note(_)])
        ));
        for text in [
            "Open Calculator and then open MissingProgram",
            "Open Calculator then next tab",
            "Open vg.no then click Continue",
            "Åpne epost og klikk Send",
        ] {
            assert!(compile(text).is_none(), "{text}");
        }
    }
    #[test]
    fn multi_step_commands_survive_the_speech_router() {
        for text in [
            "Open my email and check my calendar for today",
            "I want to see my email, then check my calendar for today",
            "Open my inbox and tell me what meetings I have today",
            "Åpne epost og sjekk kalenderen i dag",
            "Kan du åpne e-posten min og vise meg hvilke møter jeg har i dag?",
        ] {
            assert!(
                !messages::matches(text)
                    && meeting::parse(text).is_none()
                    && !calculator::matches(text)
            );
            let normalized = natural::normalize(text);
            assert!(
                matches!(
                    plan::parse(&normalized).as_deref(),
                    Some([plan::Step::Mail, plan::Step::Calendar { today: true }])
                ),
                "{normalized}"
            );
        }
        assert!(messages::matches(
            "Skriv til Johan på Teams: «Hei, hvordan går det?»"
        ));
        assert!(messages::matches(
            "Kan du sende melding til Sondre og spørre om han har noen planer for jul?"
        ));
    }

    #[test]
    fn privacy_and_mail_profiles() {
        let p = Prefs::from_settings(None);
        assert!(p.anonymous && !p.context && p.review_voice);
        let accounts = json!({"Mail":[{}]});
        assert!(!Prefs::from_settings(Some(&accounts)).desktop_mail);
        let private = json!({"Mail":[{}],"AnonymousMode":true});
        assert!(Prefs::from_settings(Some(&private)).desktop_mail);
        let web = json!({"MailDefault":"OutlookWeb"});
        assert!(!Prefs::from_settings(Some(&web)).desktop_mail);
    }
}
