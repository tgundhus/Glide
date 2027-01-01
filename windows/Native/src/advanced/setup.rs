//! Downloads uses one cancellable worker at a time, including the read-only
//! scan. Layout and repaint never open model files or contact a provider.
use super::*;
use downloads::{
    Pack,
    audit::{self, Status},
    recommend::{self, Plan},
};
use jobs::Event;

#[derive(Default)]
pub(super) struct State {
    pub(super) plan: Plan,
    pub(super) results: Vec<(Pack, Status)>,
    pub(super) queue: Vec<Pack>,
    pub(super) index: usize,
    pub(super) percent: Option<u8>,
}

fn amount(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1e9)
    } else {
        format!("{} MB", bytes.div_ceil(1_000_000))
    }
}

fn costs(plan: &Plan) -> String {
    let mut parts = Vec::new();
    if plan.network_bytes > 0 {
        parts.push(format!("{} download", amount(plan.network_bytes)));
    }
    if plan.local_bytes > 0 {
        parts.push(format!("{} from bundle", amount(plan.local_bytes)));
    }
    parts.join("  ·  ")
}

impl State {
    fn scan(
        dir: &Path,
        mode: &str,
        cancel: &AtomicBool,
        report: impl Fn(Pack, Status) + Sync,
    ) -> Option<Self> {
        let results = audit::scan(dir, cancel, report)?;
        let plan = recommend::plan(dir, mode, &results);
        Some(Self {
            plan,
            results,
            ..Self::default()
        })
    }

    fn component(&self, pack: Pack) -> Option<Status> {
        self.results
            .iter()
            .find(|(p, _)| *p == pack)
            .map(|(_, s)| *s)
    }

    fn blocked(&self, pack: Pack) -> Option<&'static str> {
        self.plan
            .blocked
            .iter()
            .find(|(p, _)| *p == pack)
            .map(|(_, reason)| *reason)
    }

    fn status(&self, pack: Pack) -> Option<Status> {
        if self.blocked(pack).is_some() {
            return Some(Status::Unavailable);
        }
        let own = self.component(pack)?;
        let prerequisite = match pack {
            Pack::Multilingual => Pack::English,
            Pack::Meeting => Pack::WhisperTurbo,
            _ => return Some(own),
        };
        match (own, self.component(prerequisite)?) {
            (Status::BrokenRuntime, _) | (_, Status::BrokenRuntime) => Some(Status::BrokenRuntime),
            (Status::Unavailable, _) | (_, Status::Unavailable) => Some(Status::Unavailable),
            (_, Status::Ready) => Some(own),
            (Status::Missing, Status::Missing) => Some(Status::Missing),
            _ => Some(Status::Repair),
        }
    }

    fn size(&self, pack: Pack) -> &'static str {
        match pack {
            Pack::Meeting if self.component(Pack::WhisperTurbo) == Some(Status::Ready) => "156 MB",
            Pack::Meeting if self.component(pack) == Some(Status::Ready) => {
                Pack::WhisperTurbo.size()
            }
            Pack::Meeting => "1.03 GB incl. Turbo",
            Pack::Multilingual if self.component(Pack::English) != Some(Status::Ready) => {
                if self.component(pack) == Some(Status::Ready) {
                    Pack::English.size()
                } else {
                    "1.56 GB incl. English"
                }
            }
            _ => pack.size(),
        }
    }

    fn included(&self, pack: Pack) -> bool {
        self.plan.packs.contains(&pack)
            || (pack == Pack::English && self.plan.packs.contains(&Pack::Multilingual))
    }

    fn repair(&self) -> bool {
        self.results
            .iter()
            .any(|&(p, s)| s == Status::Repair && self.included(p))
    }

    fn description(&self, pack: Pack) -> String {
        if let Some(current) = self.queue.get(self.index) {
            let queued = if pack == Pack::English
                && self.component(pack) != Some(Status::Ready)
                && self.queue.contains(&Pack::Multilingual)
            {
                Pack::Multilingual
            } else if pack == Pack::WhisperTurbo
                && self.component(pack) != Some(Status::Ready)
                && self.queue.contains(&Pack::Meeting)
            {
                Pack::Meeting
            } else {
                pack
            };
            if *current == queued {
                return "Installing…".into();
            }
            if let Some(i) = self.queue.iter().position(|p| *p == queued) {
                return if i < self.index {
                    "Installed"
                } else {
                    "Queued"
                }
                .into();
            }
            if self.component(pack) != Some(Status::Ready) {
                return String::new();
            }
        }
        match self.status(pack) {
            None => String::new(),
            Some(Status::Ready) => "Verified".into(),
            Some(Status::Unavailable) => self.blocked(pack).unwrap_or("Check location").into(),
            Some(Status::BrokenRuntime) => "Run Glide Setup again".into(),
            Some(Status::Repair | Status::Missing) => {
                let size = self.size(pack);
                let label = if self.included(pack) {
                    "  ·  Setup"
                } else {
                    ""
                };
                let local = if matches!(pack, Pack::English | Pack::Multilingual)
                    && !size.contains("incl.")
                {
                    " local"
                } else {
                    ""
                };
                format!("{size}{local}{label}")
            }
        }
    }
}

impl Panel<'_> {
    pub(super) fn check_packs(&self) {
        let dir = self.dir.to_owned();
        let mode = self.value("VoiceMode");
        self.setup.replace(State::default());
        self.start_job(None, "", move |cancel, tx| {
            State::scan(&dir, &mode, cancel, |pack, status| {
                let _ = tx.send(Ok(Event::Scanned(pack, status)));
            })
            .map(Event::Checked)
            .ok_or_else(|| "Check stopped.".into())
        });
    }

    pub(super) fn checked(&self, results: State) {
        if self.status.borrow().is_empty()
            && let Some(reason) = results.plan.unavailable.as_deref()
        {
            self.note(reason);
        }
        self.setup.replace(results);
    }

    pub(super) fn packs(&self) {
        let state = self.setup.borrow();
        let plan = &state.plan;
        let checking = self.job.borrow().is_some() && !self.running_install();
        let active = state.queue.get(state.index);
        let (heading, description, detail, action, style, tip) = if let Some(pack) = active {
            (
                format!("Installing {} of {}", state.index + 1, state.queue.len()),
                pack.name(),
                "Completed packs stay installed.".into(),
                "Stop",
                Action,
                "Stop this installation and skip any remaining packs.",
            )
        } else if checking {
            (
                format!(
                    "Checking local models  ·  {} of {}",
                    state.results.len(),
                    downloads::packs().len()
                ),
                "Verifying files against this version of Glide.",
                String::new(),
                "Checking…",
                Disabled,
                "This check runs on your PC.",
            )
        } else if plan.packs.is_empty() {
            let ready = !state.results.is_empty() && plan.unavailable.is_none();
            (
                if ready {
                    "Recommended packs verified"
                } else {
                    "Local models"
                }
                .into(),
                plan.summary.as_str(),
                String::new(),
                "Check again",
                Action,
                "Check installed files against the versions included with Glide.",
            )
        } else {
            (
                "Recommended for this PC".into(),
                plan.summary.as_str(),
                costs(plan),
                if state.repair() {
                    "Set up & repair"
                } else {
                    "Set up Glide"
                },
                Primary,
                "Install the packs marked Setup. Meeting Assistant stays optional. Existing voice settings are preserved.",
            )
        };
        self.item(SETUP + 1000, [19, 58, 360, 22], &heading, Heading, "");
        self.item(SETUP + 1100, [19, 79, 360, 21], description, Note, "");
        self.item(SETUP + 1200, [19, 99, 360, 21], &detail, Note, "");
        self.item(SETUP, [386, 68, 144, 36], action, style, tip);
        for (index, &pack) in downloads::packs().iter().enumerate() {
            let top = 124 + index as i32 * 36;
            self.item(
                INSTALL + index + 1000,
                [19, top + 5, 192, 24],
                pack.name(),
                Caption,
                "",
            );
            self.item(
                INSTALL + index + 1100,
                [215, top + 5, 207, 24],
                &state.description(pack),
                Note,
                "",
            );
            if active.is_some() || checking {
                continue;
            }
            let (title, tip) = match state.status(pack) {
                None | Some(Status::Ready | Status::Unavailable | Status::BrokenRuntime) => {
                    continue;
                }
                Some(Status::Repair) => {
                    ("Repair", "Check and replace damaged files for this pack.")
                }
                Some(Status::Missing) => (
                    "Install",
                    match pack {
                        Pack::English => "Install Veya from the local Glide bundle.",
                        Pack::Multilingual => {
                            "Install from the Glide bundle. Includes Veya English if missing."
                        }
                        Pack::Meeting => {
                            "Install local speaker identification and Whisper Turbo. Recording stays off."
                        }
                        Pack::ReplyVoices => {
                            "Download English and Norwegian voices for spoken answers."
                        }
                        _ => "Download this speech model. Choose your preferred model in Voice.",
                    },
                ),
            };
            self.item(INSTALL + index, [428, top, 102, 29], title, Action, tip);
        }
    }

    pub(super) fn install(&self, id: usize) {
        if self.running_install() {
            if id == SETUP {
                self.stop_install();
            }
            return;
        }
        if self.job.borrow().is_some() {
            return;
        }
        let mut state = self.setup.borrow_mut();
        if id == SETUP {
            if state.plan.packs.is_empty() {
                drop(state);
                self.check_packs();
                self.refresh();
                return;
            }
            state.queue = state.plan.packs.clone();
        } else if let Some(&pack) = downloads::packs().get(id.wrapping_sub(INSTALL))
            && matches!(state.status(pack), Some(Status::Missing | Status::Repair))
        {
            state.queue = vec![pack];
        } else {
            return;
        }
        state.index = 0;
        drop(state);
        self.start_pack();
    }

    fn start_pack(&self) {
        self.setup.borrow_mut().percent = None;
        let pack = {
            let state = self.setup.borrow();
            state.queue[state.index]
        };
        let dir = self.dir.to_owned();
        self.start_job(
            Some(pack),
            "Preparing installation…",
            move |cancel, tx| {
                let mut last = None;
                downloads::install(pack, &dir, cancel, |text, percent| {
                    if percent.is_none()
                        || last.is_none_or(|t: std::time::Instant| t.elapsed().as_millis() >= 130)
                    {
                        let _ = tx.send(Ok(Event::Progress(text, percent)));
                        last = Some(std::time::Instant::now());
                    }
                })?;
                Ok(Event::Installed)
            },
        );
        if self.running_install() {
            self.refresh();
            self.focus(SETUP);
        } else {
            self.after_install();
        }
    }

    pub(super) fn continue_install(&self, stopped: bool) {
        let mut state = self.setup.borrow_mut();
        state.index += 1;
        if !stopped && state.index < state.queue.len() {
            drop(state);
            self.start_pack();
            return;
        }
        let receipt = if state.index < state.queue.len() {
            "Setup stopped. Completed packs kept.".to_owned()
        } else if state.index == 1 {
            format!("{} installed.", state.queue[0].name())
        } else {
            format!("{} packs installed.", state.index)
        };
        drop(state);
        self.note(&receipt);
        self.after_install();
    }

    pub(super) fn after_install(&self) {
        let receipt = self.status.borrow().clone();
        self.check_packs();
        if self.job.borrow().is_some() {
            self.note(&receipt);
        }
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Pack::*;
    use std::time::{Duration, Instant};

    fn pending() -> State {
        State {
            plan: Plan {
                packs: vec![Multilingual, WhisperTurbo, ReplyVoices],
                network_bytes: 1_024_000_000,
                local_bytes: 1_562_326_778,
                ..Default::default()
            },
            results: downloads::packs()
                .iter()
                .map(|&p| (p, Status::Missing))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn shared_components_count_once_and_are_never_silently_replaced() {
        let mut state = pending();
        assert_eq!(
            costs(&state.plan),
            "1.02 GB download  ·  1.56 GB from bundle"
        );
        assert!(state.included(English));
        assert!(!state.included(Meeting));
        assert_eq!(state.size(Multilingual), "1.56 GB incl. English");
        assert_eq!(state.size(Meeting), "1.03 GB incl. Turbo");
        for (pack, status) in &mut state.results {
            *status = match pack {
                English => Status::Repair,
                WhisperTurbo => Status::Unavailable,
                _ => Status::Ready,
            };
        }
        assert!(state.repair());
        assert_eq!(state.status(Multilingual), Some(Status::Repair));
        assert_eq!(state.size(Multilingual), English.size());
        assert_eq!(state.status(Meeting), Some(Status::Unavailable));
    }

    #[test]
    fn setup_can_stop_before_any_install_or_lease_release() {
        let mut profile = json!({"VoiceMode":"turbo-no","Spoken":false});
        let original = profile.clone();
        with_panel(&mut profile, Path::new("unused"), |ui| {
            ui.page.set(DOWNLOADS);
            ui.checked(pending());
            ui.refresh();
            ui.command(SETUP);
            assert!(ui.running_install());
            assert_eq!(
                ui.setup.borrow().queue,
                [Multilingual, WhisperTurbo, ReplyVoices]
            );
            ui.command(SETUP);
            ui.prepare_install(|_| panic!("stop must take priority"));
            let until = Instant::now() + Duration::from_secs(3);
            while ui.running_install() {
                assert!(Instant::now() < until);
                ui.poll();
                std::thread::yield_now();
            }
            assert!(ui.setup.borrow().queue.is_empty());
            assert_eq!(*ui.status.borrow(), "Installation cancelled.");
            Ok(true)
        })
        .unwrap();
        assert_eq!(profile, original);
    }

    #[test]
    fn completed_step_requires_a_new_gate_and_late_stop_skips_the_rest() {
        with_panel(&mut json!({}), Path::new("unused"), |ui| {
            let mut state = pending();
            state.queue = state.plan.packs.clone();
            ui.page.set(DOWNLOADS);
            ui.checked(state);
            ui.continue_install(false);
            assert!(ui.running_install());
            assert_eq!(ui.setup.borrow().index, 1);
            ui.stop_background();
            ui.continue_install(true);
            assert!(!ui.running_install());
            assert_eq!(*ui.status.borrow(), "Setup stopped. Completed packs kept.");
            Ok(false)
        })
        .unwrap();
    }

    #[test]
    fn stop_and_escape_skip_queued_packs_and_discard_stale_progress() {
        for escape in [false, true] {
            with_panel(&mut json!({}), Path::new("unused"), |ui| {
                let mut state = pending();
                state.queue = state.plan.packs.clone();
                ui.page.set(DOWNLOADS);
                ui.checked(state);
                let (started, active) = mpsc::channel();
                ui.start_job(Some(Multilingual), "", move |stop, tx| {
                    for n in 1..=100 {
                        tx.send(Ok(Event::Progress("stale".into(), Some(n))))
                            .unwrap();
                    }
                    started.send(()).unwrap();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !stop.load(Ordering::Acquire) {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err("Installation cancelled.".to_owned())
                });
                ui.prepare_install(|pack| assert_eq!(pack, Multilingual));
                active.recv_timeout(Duration::from_secs(3)).unwrap();
                if escape {
                    ui.cancel();
                } else {
                    ui.command(SETUP);
                }
                let until = Instant::now() + Duration::from_secs(1);
                while ui.running_install() {
                    assert!(Instant::now() < until);
                    ui.poll();
                    ui.prepare_install(|_| panic!("queued pack started after cancellation"));
                    std::thread::sleep(Duration::from_millis(15));
                }
                assert_eq!(ui.exit.get(), escape.then_some(false));
                if !escape {
                    assert_eq!(*ui.status.borrow(), "Installation cancelled.");
                    assert!(ui.setup.borrow().queue.is_empty());
                }
                Ok(false)
            })
            .unwrap();
        }
    }

    #[test]
    fn verify_complete_local_fixture_through_downloads() {
        let Some(dir) = std::env::var_os("GLIDE_TEST_ALL_PACKS_DIR") else {
            return;
        };
        let start = Instant::now();
        with_panel(&mut json!({}), Path::new(&dir), |ui| {
            ui.command(DOWNLOADS);
            while ui.job.borrow().is_some() {
                assert!(start.elapsed() < Duration::from_secs(90));
                ui.prepare_install(|_| panic!("a check cannot modify anything"));
                ui.poll();
                std::thread::sleep(Duration::from_millis(5));
            }
            let state = ui.setup.borrow();
            eprintln!(
                "Local Downloads check in {:?}: {:?}",
                start.elapsed(),
                state.results
            );
            assert_eq!(state.results.len(), downloads::packs().len());
            assert!(state.results.iter().all(|(_, s)| *s == Status::Ready));
            assert!(state.plan.packs.is_empty());
            assert_eq!(state.plan.unavailable, None);
            Ok(false)
        })
        .unwrap();
    }
}
