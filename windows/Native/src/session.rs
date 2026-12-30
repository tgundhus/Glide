use crate::{
    Prefs, Reply, Request, advanced, calculator, catalog, chat, client, executor, mail, meeting,
    memory::Memory, messages, natural, navigation, plan, planning, pointer, profile::Profile,
    provider, reply, settings_ui, ui, veya, voice, workflow,
};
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

enum Review {
    Navigation,
    Question(String, chat::Consent, Input),
    Propose(String),
    Execute(Vec<workflow::Action>),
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
    indexed: Instant,
    model: LocalModel<veya::Client>,
    helper: Option<executor::Executor>,
    chat: chat::Chat,
    speaker: reply::Speaker,
    memory: Memory,
    meeting: meeting::Assistant,
    pending_review: Option<(Instant, (isize, u32), Review)>,
}
fn scan(memory: &Memory) -> Receiver<catalog::Catalog> {
    let (tx, rx) = mpsc::sync_channel(1);
    let index = memory.indexer();
    thread::spawn(move || {
        let catalog = catalog::load();
        index(&catalog);
        let _ = tx.send(catalog);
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
        r"(?i)^(?:open|start|launch|åpne|opne) (?:an? |en |et )?(?:(?:something|somewhere|app|program|tool|noe|verktøy) (?:for|to|for å|å) [\p{L} -]+|[\p{L} -]+ (?:app|viewer|player|editor|reader|leser|spiller|verktøy))$"
    ).unwrap()
    });
    static AMBIGUOUS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)\b(?:and|or|og|eller|ikke|not|tell|ask|call|ring|send\w*|message\w*|chat\w*|melding\w*|e-?mail\w*|e-?post\w*)\b"
    ).unwrap()
    });
    text.len() <= 160 && SUBJECT.is_match(text) && !AMBIGUOUS.is_match(text)
}

impl Host {
    fn new(dir: PathBuf, prefs: Prefs, replies: ui::ResponseTx) -> Self {
        let pointer = prefs.follow.then(|| pointer::start().ok()).flatten();
        let model = warm(dir.clone(), prefs.anonymous);
        let helper = open_helper(&dir).ok();
        let mut memory = Memory::default();
        if let Ok(profile) = Profile::read() {
            memory.configure(&profile.value);
        }
        let pending = Some(scan(&memory));
        Self {
            dir,
            replies,
            prefs,
            pointer,
            catalog: catalog::Catalog::builtins(),
            pending,
            indexed: Instant::now(),
            model: LocalModel::Starting(model),
            helper,
            chat: chat::Chat::default(),
            speaker: reply::Speaker::default(),
            memory,
            meeting: meeting::Assistant::default(),
            pending_review: None,
        }
    }

    fn panel(&mut self) -> Result<(), String> {
        let profile = Profile::read()?;
        let before = Prefs::from_settings(Some(&profile.value));
        match settings_ui::show(&before, &self.dir)? {
            settings_ui::Outcome::Cancel => return Ok(()),
            settings_ui::Outcome::Save(p) => return profile.save(&p),
            settings_ui::Outcome::More(p) => {
                profile.save(&p)?;
                if p.anonymous {
                    self.meeting.anonymous();
                }
            }
        }
        // Release verified file leases before the user updates a model.
        self.speaker = reply::Speaker::default();
        self.model = LocalModel::Released;
        self.chat.clear();
        let mut profile = Profile::read()?;
        let original = profile.value.clone();
        if advanced::show(&mut profile.value, &self.dir)? && original != profile.value {
            profile.commit()?;
        }
        Ok(())
    }

    fn settings(&mut self, stop: &AtomicBool) -> Result<Reply, String> {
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
            self.panel()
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
        }
        self.pending = Some(scan(&self.memory));
        self.indexed = Instant::now();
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

    fn ensure_helper(&mut self) -> Result<(), String> {
        if self.helper.is_none() {
            self.helper = Some(open_helper(&self.dir)?);
        }
        Ok(())
    }

    fn clear_pending(&mut self) {
        self.pending_review = None;
        navigation::clear();
    }

    fn review(&mut self, action: Review, origin: (isize, u32), message: String) -> Reply {
        self.pending_review = Some((Instant::now(), origin, action));
        Reply::ReviewNavigation(message)
    }

    fn approve(&mut self, origin: (isize, u32), stop: &AtomicBool) -> Result<Reply, String> {
        const CHANGED: &str = "The preview expired or the app changed. Ask again.";
        let (when, expected, review) = self.pending_review.take().ok_or(CHANGED)?;
        let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == origin) else {
            return Err(CHANGED.into());
        };
        if origin != expected
            || when.elapsed() > Duration::from_secs(60)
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
                Ok(self.review(
                    Review::Execute(proposal.steps),
                    origin,
                    format!("Run these steps?\n{}", proposal.summary),
                ))
            }
            Review::Execute(steps) => self.execute(steps, origin, stop),
            Review::Navigation => {
                self.ensure_helper()?;
                let result = navigation::approve(origin, self.helper.as_mut().unwrap(), stop)?;
                Ok(self.navigation_reply(result, origin))
            }
        }
    }

    fn navigation_reply(&mut self, reply: Reply, origin: (isize, u32)) -> Reply {
        if let Reply::ReviewNavigation(message) = reply {
            self.review(Review::Navigation, origin, message)
        } else {
            reply
        }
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

    fn suggest(&mut self, text: &str, cancel: &AtomicBool) -> Option<String> {
        if !app_purpose(text) {
            return None;
        }
        let client = self.model.get(&self.dir, self.prefs.anonymous)?;
        let options = self.catalog.roles();
        if options.is_empty() {
            return None;
        }
        let id = client
            .choose(
                text,
                "Which kind of app is this request about?",
                &options,
                0.75,
                cancel,
            )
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
        self.ensure_helper()?;
        let result = workflow::run(
            steps,
            origin,
            &self.catalog,
            self.helper.as_mut().unwrap(),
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

    fn refresh_catalog(&mut self) {
        // Never delay the microphone for a scan. Reuse a completed snapshot
        // even when the first command after launch is spoken.
        if let Some(result) = self.pending.as_ref().map(Receiver::try_recv) {
            match result {
                Ok(snapshot) => {
                    self.catalog = snapshot;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => return,
            }
        }
        if self.indexed.elapsed() > Duration::from_secs(120) {
            self.pending = Some(scan(&self.memory));
            self.indexed = Instant::now();
        }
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
        if matches!(
            text.to_lowercase().as_str(),
            "settings"
                | "glide settings"
                | "innstillinger"
                | "open glide settings"
                | "åpne glide-innstillinger"
        ) {
            mail::clear();
            if let Some(gate) = &self.speaker.gate {
                gate.stop();
            }
            return self.settings(stop);
        }
        if matches!(
            text.to_lowercase().as_str(),
            "clear session" | "tøm økten" | "tøm økt"
        ) {
            self.chat.clear();
            mail::clear();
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
            self.ensure_helper()?;
            return mail::run(
                text,
                (origin, pid),
                &self.catalog,
                self.helper.as_mut().unwrap(),
                &self.prefs,
                stop,
            )
            .map(Reply::Done);
        }
        mail::clear();
        if meeting::matches(text)
            && let Some(gate) = &self.speaker.gate
        {
            gate.stop();
        }
        if let Some(result) = self
            .meeting
            .handle(text, (origin, pid), &self.dir, &self.prefs, stop)
        {
            self.chat.clear();
            return result.map(Reply::Done);
        }
        self.refresh_catalog();
        let binding = (origin, pid);
        if self.prefs.context
            && !self.prefs.anonymous
            && let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == binding)
        {
            self.memory.observe(&target);
        }
        if let Some(status) = self.memory.query(text) {
            return Ok(Reply::Done(status));
        }
        if let Some(choices) = natural::news(text) {
            let prompt = if choices.first() == Some(&"vg.no") {
                "Hvilken avis vil du åpne?"
            } else {
                "Which site should I open?"
            };
            return Ok(Reply::Done(format!("{prompt}\n{}", choices.join(" · "))));
        }
        if messages::matches(text) {
            self.chat.clear();
            if let Some(edit) = messages::suggest(text, binding, &self.prefs, stop) {
                return Ok(Reply::Suggest(edit));
            }
            self.ensure_helper()?;
            return messages::run(
                text,
                binding,
                &self.catalog,
                self.helper.as_mut().unwrap(),
                &self.prefs,
                stop,
            )
            .map(Reply::Done);
        }
        let normalized = natural::normalize(text);
        let text = normalized.as_str();
        if calculator::matches(text) {
            self.chat.clear();
            self.ensure_helper()?;
            return calculator::run(
                text,
                binding,
                &self.catalog,
                self.helper.as_mut().unwrap(),
                stop,
            )
            .map(Reply::Done);
        }
        let steps = plan::parse(text).unwrap_or_default();
        let mut actions = workflow::resolve(&steps, &self.catalog, &self.prefs);
        // Only these commands could become valid when the Start menu scan finishes.
        // Questions and incomplete plans never have to wait for an app index.
        if actions.is_none()
            && steps.iter().any(|step| {
                matches!(
                    step,
                    plan::Step::Launch(_)
                        | plan::Step::Focus(_)
                        | plan::Step::Mail
                        | plan::Step::Calendar { .. }
                )
            })
            && let Some(pending) = &self.pending
        {
            match pending.recv_timeout(Duration::from_millis(600)) {
                Ok(snapshot) => {
                    self.catalog = snapshot;
                    self.pending = None;
                    actions = workflow::resolve(&steps, &self.catalog, &self.prefs);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => self.pending = None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        if let Some(actions) = actions {
            self.chat.clear();
            if let [workflow::Action::Answer(answer)] = &actions[..] {
                self.read_answer(input, text, answer, stop);
                return Ok(Reply::Done(answer.clone()));
            }
            return self.execute(actions, (origin, pid), stop);
        }
        if let Some(proposal) = self.suggest(text, stop) {
            self.chat.clear();
            return Ok(Reply::Suggest(proposal));
        }
        if messages::matches(text) || mail::matches(text) {
            self.chat.clear();
            if messages::matches(text)
                && let Some(edit) = messages::suggest(text, binding, &self.prefs, stop)
            {
                return Ok(Reply::Suggest(edit));
            }
            self.ensure_helper()?;
            let route = if messages::matches(text) {
                messages::run
            } else {
                mail::run
            };
            return route(
                text,
                binding,
                &self.catalog,
                self.helper.as_mut().unwrap(),
                &self.prefs,
                stop,
            )
            .map(Reply::Done);
        }
        if navigation::matches(text) {
            self.chat.clear();
            self.ensure_helper()?;
            let result = navigation::run(
                text,
                binding,
                self.helper.as_mut().unwrap(),
                self.model.get(&self.dir, self.prefs.anonymous),
                &self.prefs,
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

    fn continuous(
        &mut self,
        signals: &Signals,
        pack: voice::Pack,
        hints: voice::Hints,
    ) -> Result<Reply, String> {
        let stream = voice::Continuous::start(pack, hints)?;
        let gate = stream.gate();
        *signals.gate.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate.clone());
        self.speaker.gate = Some(gate.clone());
        let mut last = Reply::Hide;
        let mut fragment: Option<(Instant, (isize, u32), voice::Transcript)> = None;
        let result = (|| {
            while let Some(voice::Transcript { text, mut language }) =
                stream.next(&signals.stop, &signals.cancel)?
            {
                if signals.stop.load(Ordering::Acquire) || signals.cancel.load(Ordering::Acquire) {
                    break;
                }
                if natural::thinking(&text) {
                    continue;
                }
                if matches!(
                    text.trim()
                        .trim_end_matches(['.', '!'])
                        .to_lowercase()
                        .as_str(),
                    "stop" | "stopp" | "cancel" | "avbryt" | "never mind" | "glem det"
                ) {
                    mail::clear();
                    return Ok(Reply::Hide);
                }
                if self.prefs.review_voice {
                    return Ok(Reply::Suggest(text));
                }
                let Some(target) = catalog::foreground() else {
                    self.replies
                        .send(Reply::Status("Switch to the app you want to use.".into()))
                        .map_err(|_| STOPPED)?;
                    continue;
                };
                self.speaker.stop();
                let binding = (target.window, target.pid);
                let text = match fragment.take() {
                    Some((when, app, prior))
                        if when.elapsed() < Duration::from_secs(6) && app == binding =>
                    {
                        language = prior.language.or(language);
                        let joined = format!(
                            "{} {text}",
                            prior.text.trim_end_matches([' ', '.', ',', '…'])
                        );
                        // Never turn two independent fragments into an external send.
                        if messages::matches(&joined)
                            || mail::matches(&joined) && plan::parse(&joined).is_none()
                        {
                            return Ok(Reply::Suggest(joined));
                        }
                        joined
                    }
                    _ => text,
                };
                if natural::incomplete(&text) {
                    self.replies
                        .send(Reply::Status(format!("{text}…")))
                        .map_err(|_| STOPPED)?;
                    fragment = Some((
                        Instant::now(),
                        binding,
                        voice::Transcript { text, language },
                    ));
                    continue;
                }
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
                            .send(Reply::Status(format!("{text}\nListening…")))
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
            Request::Settings => {
                mail::clear();
                self.settings(cancel)
            }
            Request::Approve { origin, pid } => self.approve((origin, pid), cancel),
            Request::Submit { text, origin, pid } => {
                self.submit(text, origin, pid, Input::Typed, cancel)
            }
            Request::Voice { origin, pid, hold } => {
                let pack = voice::installed(&self.dir)
                    .ok_or("Open Settings → Downloads and install a speech model.")?;
                if self.prefs.context && !self.prefs.anonymous {
                    self.refresh_catalog();
                }
                let hints = voice::Hints::for_catalog(&self.catalog, &self.prefs);
                self.replies.send(Reply::Listening).map_err(|_| STOPPED)?;
                if self.prefs.voice_toggle && !hold {
                    return self.continuous(signals, pack, hints);
                }
                let voice::Transcript { text, language } =
                    voice::listen(pack, &signals.stop, cancel, hints)?;
                if cancel.load(Ordering::Acquire) {
                    return Ok(Reply::Hide);
                }
                if natural::thinking(&text) {
                    return Ok(Reply::Hide);
                }
                if self.prefs.review_voice || natural::incomplete(&text) {
                    return Ok(Reply::Suggest(text));
                }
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
    cancel: AtomicBool,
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
                .map(|(time, _, _)| Duration::from_secs(60).saturating_sub(time.elapsed()));
            let job =
                if let Some(left) = [host.chat.expires_in(), review, mail::expires_in()]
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
                            if mail::expires_in().is_some_and(|d| d.is_zero()) {
                                mail::clear();
                            }
                            if host.pending_review.as_ref().is_some_and(|(time, _, _)| {
                                time.elapsed() >= Duration::from_secs(60)
                            }) {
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

fn check(dir: &Path, model: bool) -> Result<(), String> {
    ui::smoke()?;
    settings_ui::smoke()?;
    let mut helper = open_helper(dir)?;
    let stop = AtomicBool::new(false);
    helper.execute(json!({"ping":{}}), &stop)?;
    let _worker = executor::verified_file(&dir.join("veya-worker.exe"), WORKER, None)?;
    if !matches!(
        plan::parse("Open my email and check my calendar for today").as_deref(),
        Some([plan::Step::Mail, plan::Step::Calendar { today: true }])
    ) {
        return Err("Plan failed.".into());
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
    if let [arg] = args.as_slice() {
        if arg == OsStr::new("--reply-engine") {
            return match crate::synth::run(&dir) {
                Ok(()) => ExitCode::SUCCESS,
                Err(()) => ExitCode::FAILURE,
            };
        }
        if arg == OsStr::new("--check-install") || arg == OsStr::new("--check-model") {
            return match check(&dir, arg == OsStr::new("--check-model")) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            };
        }
        return ExitCode::from(2);
    }
    if !args.is_empty() {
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
            let existing = FindWindowW(w!("Glide.Native.CommandBar"), std::ptr::null());
            if !existing.is_null() {
                PostMessageW(existing, WM_APP + 2, 0, 0);
            }
            CloseHandle(handle);
            return ExitCode::SUCCESS;
        }
        handle
    };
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
            "Åpne epost og sjekk kalenderen i dag",
        ] {
            assert!(
                !messages::matches(text) && !meeting::matches(text) && !calculator::matches(text)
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
