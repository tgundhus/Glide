//! Only active with app history enabled. The event thread never reads window
//! titles, browser content, chat controls, the clipboard, or input events.
use super::{GENERATION, Session};
use crate::catalog;
use std::{
    cell::Cell,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentThreadId,
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::{
            EVENT_SYSTEM_FOREGROUND, GetMessageW, KillTimer, MSG, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, SetTimer, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT,
            WM_TIMER,
        },
    },
};

pub(super) struct Watcher {
    tid: u32,
    stopped: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

#[derive(Clone, Copy, Default)]
struct Pending {
    timer: usize,
    window: isize,
    version: u64,
}

thread_local! {
    static PENDING: Cell<Pending> = Cell::default();
}

unsafe extern "system" fn changed(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND || hwnd.is_null() {
        return;
    }
    // SAFETY: OUTOFCONTEXT invokes this on the registering message thread.
    // Replace the last one-shot debounce timer, ignoring quick Alt-Tab hops.
    unsafe {
        let old = PENDING.get();
        if old.timer != 0 {
            KillTimer(null_mut(), old.timer);
        }
        PENDING.set(Pending {
            timer: SetTimer(null_mut(), 0, 500, None),
            window: hwnd as isize,
            version: GENERATION.load(Ordering::Acquire),
        });
    }
}

pub(super) fn start(session: Arc<Session>) -> Option<Watcher> {
    let (ready, startup) = mpsc::sync_channel(1);
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = stopped.clone();
    let worker = thread::Builder::new()
        .name("Glide app history".into())
        .spawn(move || {
            let mut msg = MSG::default();
            // SAFETY: create this thread's queue before announcing its id.
            // This non-injected hook and timer are owned by this thread.
            unsafe {
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                let hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    null_mut(),
                    Some(changed),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if hook.is_null() {
                    return;
                }
                if ready.send(GetCurrentThreadId()).is_ok() {
                    while !stop.load(Ordering::Acquire)
                        && GetMessageW(&mut msg, null_mut(), 0, 0) > 0
                    {
                        let item = PENDING.get();
                        if msg.message != WM_TIMER || item.timer == 0 || item.timer != msg.wParam {
                            continue;
                        }
                        KillTimer(null_mut(), item.timer);
                        PENDING.set(Pending::default());
                        if !stop.load(Ordering::Acquire)
                            && item.version == GENERATION.load(Ordering::Acquire)
                            && let Some(target) = catalog::foreground()
                            && target.window == item.window
                        {
                            session.app(item.version, &target);
                        }
                    }
                }
                UnhookWinEvent(hook);
                let timer = PENDING.get().timer;
                if timer != 0 {
                    KillTimer(null_mut(), timer);
                }
            }
        })
        .ok()?;
    Some(Watcher {
        tid: startup.recv().ok()?,
        stopped,
        worker: Some(worker),
    })
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            if !worker.is_finished() {
                // SAFETY: a data-free quit message is posted to the thread whose queue
                // was established before startup. The stopped bit also covers full queues.
                unsafe { PostThreadMessageW(self.tid, WM_QUIT, 0, 0) };
            }
            let _ = worker.join();
        }
    }
}
