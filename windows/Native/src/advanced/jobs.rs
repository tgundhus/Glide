use super::*;

pub(super) enum Event {
    Text(String),
    Checked(setup::State),
    Installed,
    Progress(String, Option<u8>),
    Scanned(downloads::Pack, downloads::audit::Status),
    Accounts(Vec<(String, String)>),
    Favorite(Value),
}

pub(super) struct Job {
    receiver: mpsc::Receiver<Result<Event, String>>,
    cancel: Arc<AtomicBool>,
    pack: Option<downloads::Pack>,
    begin: Option<mpsc::Sender<()>>,
}

impl Panel<'_> {
    pub(super) fn prepare_install(&self, release: impl FnOnce(downloads::Pack)) {
        let pending = self
            .job
            .borrow_mut()
            .as_mut()
            .and_then(|job| Some((job.pack?, job.begin.take()?, job.cancel.clone())));
        if let Some((pack, begin, cancel)) = pending
            && !cancel.load(Ordering::Acquire)
        {
            release(pack);
            let _ = begin.send(());
        }
    }

    pub(super) fn running_install(&self) -> bool {
        self.job
            .borrow()
            .as_ref()
            .is_some_and(|job| job.pack.is_some())
    }

    pub(super) fn stop_background(&self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn stop_install(&self) {
        if let Some(job) = self.job.borrow().as_ref() {
            job.cancel.store(true, Ordering::Release);
        }
        self.note("Stopping installation…");
    }

    pub(super) fn start_job(
        &self,
        pack: Option<downloads::Pack>,
        status: &str,
        work: impl FnOnce(&AtomicBool, &mpsc::Sender<Result<Event, String>>) -> Result<Event, String>
        + Send
        + 'static,
    ) {
        if self.running_install() {
            return;
        }
        self.stop_background();
        let (tx, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        // Only an accepted install waits for the owning thread to release
        // leases. Dropping the panel or cancelling must never start a download.
        let (begin, ready) = pack.map(|_| mpsc::channel()).unzip();
        if std::thread::Builder::new()
            .name("glide-settings".into())
            .spawn(move || {
                if let Some(ready) = ready
                    && (ready.recv().is_err() || stop.load(Ordering::Acquire))
                {
                    let _ = tx.send(Err("Installation cancelled.".to_owned()));
                    return;
                }
                if stop.load(Ordering::Acquire) && pack.is_none() {
                    return;
                }
                let result = work(&stop, &tx);
                let _ = tx.send(result);
            })
            .is_err()
        {
            self.note("Windows couldn’t start this task.");
            return;
        }
        self.job.replace(Some(Job {
            receiver,
            cancel,
            pack,
            begin,
        }));
        self.note(status);
    }

    pub(super) fn poll(&self) {
        if !self.menu.borrow().is_empty() {
            return;
        }
        // Coalesce fast checks (especially a clean PC) into one layout.
        let mut changed = false;
        let stopping = self
            .job
            .borrow()
            .as_ref()
            .is_some_and(|j| j.cancel.load(Ordering::Acquire));
        let event = loop {
            match self
                .job
                .borrow()
                .as_ref()
                .map(|job| job.receiver.try_recv())
            {
                Some(Ok(Ok(Event::Scanned(pack, status)))) => {
                    self.setup.borrow_mut().results.push((pack, status));
                    changed = true;
                }
                // Do not hold Esc or Stop behind one timer tick per stale update.
                Some(Ok(Ok(Event::Progress(..)))) if stopping => continue,
                Some(Ok(event)) => break event,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    break Err("This task stopped unexpectedly.".to_owned());
                }
                _ => {
                    if changed {
                        self.refresh();
                    }
                    return;
                }
            }
        };
        if let Ok(Event::Progress(text, percent)) = event {
            if !self.closing.get() {
                self.setup.borrow_mut().percent = percent;
                self.note(&text);
                // SAFETY: only repaint the client area of this settings panel.
                unsafe {
                    InvalidateRect(self.hwnd, null(), 0);
                }
            }
            return;
        }
        let installing = self.running_install();
        self.job.take();
        if self.closing.get() {
            self.exit.set(Some(false));
            return;
        }
        match event {
            Ok(Event::Text(text)) => self.note(&text),
            Err(text) => {
                if !installing && self.page.get() == DOWNLOADS {
                    // Progress alone never establishes the install prerequisites.
                    self.setup.replace(setup::State::default());
                }
                self.note(&text);
            }
            Ok(Event::Checked(results)) => self.checked(results),
            Ok(Event::Installed) => {
                self.continue_install(stopping);
                return;
            }
            Ok(Event::Accounts(items)) => {
                if self.flag("AnonymousMode") {
                    return;
                }
                self.note(if items.is_empty() {
                    "No Outlook addresses found."
                } else {
                    "Choose an account, then select Add."
                });
                self.discovered.replace(items);
                self.refresh();
            }
            Ok(Event::Favorite(app)) => self.add_favorite(app),
            Ok(Event::Progress(..) | Event::Scanned(..)) => {}
        }
        if installing {
            self.after_install();
        } else if self.page.get() == DOWNLOADS {
            self.refresh();
        }
    }
}

#[test]
fn failed_or_disconnected_checks_cannot_verify_or_offer_partial_results() {
    use downloads::{Pack, audit::Status};

    with_panel(&mut json!({}), Path::new("unused"), |ui| {
        ui.page.set(DOWNLOADS);
        for disconnect in [false, true] {
            let (tx, receiver) = mpsc::channel();
            ui.job.replace(Some(Job {
                receiver,
                cancel: Arc::new(AtomicBool::new(false)),
                pack: None,
                begin: None,
            }));
            tx.send(Ok(Event::Scanned(Pack::English, Status::Missing)))
                .unwrap();
            ui.poll();
            assert_eq!(ui.setup.borrow().results.len(), 1);
            if !disconnect {
                tx.send(Err("Check stopped.".into())).unwrap();
            }
            drop(tx);
            ui.poll();
            assert!(ui.job.borrow().is_none());
            assert_eq!(ui.text(SETUP + 1000), "Local models");
            assert_eq!(ui.text(SETUP), "Check again");
            assert!(!ui.status.borrow().is_empty());
            assert!(ui.setup.borrow().results.is_empty());
            for index in 0..downloads::packs().len() {
                assert!(
                    !ui.controls
                        .borrow()
                        .get(&(INSTALL + index))
                        .is_some_and(|c| c.active)
                );
            }
        }
        Ok(false)
    })
    .unwrap();
}

#[test]
fn only_an_accepted_install_releases_its_leases_before_work_starts() {
    use downloads::Pack;
    use std::time::Duration;

    with_panel(&mut json!({}), Path::new(""), |ui| {
        ui.command(DOWNLOADS);
        ui.prepare_install(|_| panic!("opening Downloads must keep both engines warm"));
        let (started, signal) = mpsc::channel();
        ui.start_job(Some(Pack::Multilingual), "", move |_, _| {
            let _ = started.send(());
            Ok(Event::Text("Done".into()))
        });
        ui.prepare_install(|pack| {
            assert_eq!(pack, Pack::Multilingual);
            assert!(matches!(signal.try_recv(), Err(mpsc::TryRecvError::Empty)));
        });
        signal.recv_timeout(Duration::from_secs(2)).unwrap();
        ui.prepare_install(|_| panic!("leases already released"));
        ui.stop_background();

        let (started, signal) = mpsc::channel();
        ui.start_job(Some(Pack::ReplyVoices), "", move |_, _| {
            let _ = started.send(());
            Ok(Event::Text("Unexpected".into()))
        });
        ui.stop_install();
        ui.prepare_install(|_| panic!("cancelled before dispatch"));
        assert_eq!(
            signal.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        Ok(false)
    })
    .unwrap();
}
