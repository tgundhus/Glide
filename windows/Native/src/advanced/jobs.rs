use super::*;

pub(super) enum Event {
    Text(String),
    Progress(String),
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
        let event = match self
            .job
            .borrow()
            .as_ref()
            .map(|job| job.receiver.try_recv())
        {
            Some(Ok(event)) => event,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err("This task stopped unexpectedly.".to_owned())
            }
            _ => return,
        };
        if let Ok(Event::Progress(text)) = event {
            if !self.closing.get() {
                self.note(&text);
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
            Ok(Event::Text(text)) | Err(text) => self.note(&text),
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
            Ok(Event::Progress(_)) => {}
        }
        if installing {
            self.refresh();
        }
    }

    pub(super) fn packs(&self) {
        let active = self.job.borrow().as_ref().and_then(|j| j.pack);
        for (index, &pack) in downloads::packs().iter().enumerate() {
            let top = 60 + index as i32 * 45;
            let installed = downloads::installed(pack, self.dir);
            self.item(
                INSTALL + index + 1000,
                [20, top + 8, 219, 25],
                pack.name(),
                Caption,
                "",
            );
            self.item(
                INSTALL + index + 1100,
                [244, top + 8, 159, 25],
                if installed {
                    "Installed"
                } else {
                    pack.size_at(self.dir)
                },
                Note,
                "",
            );
            let (title, tip) = if active == Some(pack) {
                ("Stop", "Cancel this installation.")
            } else if installed {
                ("Repair", "Verify or reinstall this pack.")
            } else {
                (
                    "Install",
                    "Install this pack on this PC. Canceling settings does not remove installed files.",
                )
            };
            self.item(INSTALL + index, [410, top, 120, 34], title, Action, tip);
        }
    }

    pub(super) fn install(&self, id: usize) {
        let Some(&pack) = downloads::packs().get(id.wrapping_sub(INSTALL)) else {
            return;
        };
        if self.running_install() {
            let current = self.job.borrow().as_ref().and_then(|job| job.pack);
            if current == Some(pack) {
                self.stop_install();
            } else {
                self.note("Finish or stop the current installation first.");
            }
            return;
        }
        let dir = self.dir.to_owned();
        self.start_job(
            Some(pack),
            "Preparing installation…",
            move |cancel, tx| {
                let mut last = std::time::Instant::now();
                downloads::install(pack, &dir, cancel, |text| {
                    if last.elapsed() >= std::time::Duration::from_millis(130) {
                        let _ = tx.send(Ok(Event::Progress(text)));
                        last = std::time::Instant::now();
                    }
                })?;
                Ok(Event::Text(format!("{} installed.", pack.name())))
            },
        );
        self.refresh();
    }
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
