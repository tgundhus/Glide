//! One foreground frame per submitted visual question. Only verified games
//! may use the automatic path. A different app requires an explicit review.
//! Consent, provider selection and the final pre-send foreground check belong to the caller.
mod frame;
mod identity;
mod review;

use crate::catalog::Target;
pub(crate) use identity::LocalApp;
use identity::{Binding, Scope};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::HWND,
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    },
    UI::{
        Accessibility::{
            CUIAutomation8, IUIAutomation2, TreeScope_Descendants, UIA_IsPasswordPropertyId,
        },
        WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId, IsChild},
    },
};

#[derive(Debug, PartialEq, Eq)]
struct Failure(&'static str);
const STALE: Failure = Failure("Switch back to the original window and ask again.");
const BLOCKED: Failure = Failure("Glide couldn’t capture this window safely. Nothing was shared.");
const TIMEOUT: Failure = Failure("Window capture timed out. Nothing was shared.");
const CANCELLED: Failure = Failure("Window capture cancelled.");
type Attempt<T> = Result<T, Failure>;

impl From<windows::core::Error> for Failure {
    fn from(_: windows::core::Error) -> Self {
        BLOCKED
    }
}

struct Apartment;
impl Apartment {
    fn start() -> Attempt<Self> {
        // SAFETY: This worker initializes WinRT once and drops all objects before teardown.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Balances successful initialization on the worker thread.
        unsafe { RoUninitialize() }
    }
}

struct Budget {
    deadline: Instant,
    stopped: AtomicBool,
}
impl Budget {
    fn new() -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(3),
            stopped: AtomicBool::new(false),
        }
    }

    fn check(&self) -> Attempt<()> {
        if self.stopped.load(Ordering::Acquire) {
            Err(CANCELLED)
        } else if Instant::now() >= self.deadline {
            Err(TIMEOUT)
        } else {
            Ok(())
        }
    }
}

fn check_focus(binding: &Binding, client: &IUIAutomation2) -> Attempt<()> {
    if !binding.current() {
        return Err(STALE);
    }
    let target = &binding.target;
    let window = HWND(target.window as _);
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Read only ownership and password state on this thread's COM client.
    // Games require direct focus. A reviewed app may use a child window
    // within its own process. No text fields or document content are read.
    unsafe {
        let thread = GetWindowThreadProcessId(window, None);
        if thread == 0 {
            return Err(STALE);
        }
        GetGUIThreadInfo(thread, &mut info)?;
        if info.hwndActive != window {
            return Err(BLOCKED);
        }
        if info.hwndFocus != window {
            let mut owner = 0;
            if !binding.reviewed_app()
                || !IsChild(window, info.hwndFocus).as_bool()
                || GetWindowThreadProcessId(info.hwndFocus, Some(&mut owner)) == 0
                || owner != target.pid
            {
                return Err(BLOCKED);
            }
        }
        let focus = client.GetFocusedElement()?;
        if focus.CurrentProcessId()? as u32 != target.pid || focus.CurrentIsPassword()?.as_bool() {
            return Err(BLOCKED);
        }
        if binding.reviewed_app() {
            let root = client.ElementFromHandle(window)?;
            let password =
                client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &true.into())?;
            if root.CurrentProcessId()? as u32 != target.pid
                || root.CurrentIsPassword()?.as_bool()
                || root.FindAll(TreeScope_Descendants, &password)?.Length()? != 0
            {
                return Err(BLOCKED);
            }
        }
    }
    if !binding.current() {
        return Err(STALE);
    }
    Ok(())
}

fn prepare(binding: &Binding, budget: &Budget) -> Attempt<(String, Vec<u8>)> {
    budget.check()?;
    let _apartment = Apartment::start()?;
    let (_process, metadata) = binding.pin().ok_or(BLOCKED)?;
    // SAFETY: The MTA is initialized and owns this client until all checks finish.
    let client: IUIAutomation2 = unsafe {
        let client: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        client.SetConnectionTimeout(500)?;
        client.SetTransactionTimeout(500)?;
        client.SetAutoSetFocus(false)?;
        client
    };
    budget.check()?;
    let image = frame::read(HWND(binding.target.window as _), budget, || {
        check_focus(binding, &client)
    })?;
    if !binding.current() {
        return Err(STALE);
    }
    let mut jpeg = frame::encode(&image, budget)?;
    if let Err(error) = budget
        .check()
        .and_then(|_| check_focus(binding, &client))
        .and_then(|_| budget.check())
    {
        jpeg.fill(0);
        return Err(error);
    }
    Ok((metadata, jpeg))
}

pub fn supported(target: &Target) -> bool {
    Binding::new(target, Scope::Automatic)
        .and_then(|b| b.pin())
        .is_some()
}

pub fn reviewable(target: &Target) -> bool {
    Binding::new(target, Scope::Reviewed)
        .and_then(|b| b.pin())
        .is_some()
}

// Session-local comparison only. Never log, persist or share this digest.
pub fn review_stamp(target: &Target) -> Option<[u8; 32]> {
    Some(Binding::new(target, Scope::Reviewed)?.stamp)
}

pub fn capture(target: &Target, cancel: &AtomicBool) -> Result<(String, Vec<u8>), String> {
    capture_one(target, cancel, Scope::Automatic)
}

pub fn capture_reviewed(target: &Target, cancel: &AtomicBool) -> Result<(String, Vec<u8>), String> {
    capture_one(target, cancel, Scope::Reviewed)
}

fn capture_one(
    target: &Target,
    cancel: &AtomicBool,
    scope: Scope,
) -> Result<(String, Vec<u8>), String> {
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.0.into());
    }
    let binding = Binding::new(target, scope).ok_or(STALE.0)?;
    // UI Automation and graphics drivers can hang. Keep the permit in the worker
    // even after a deadline, so another request cannot queue behind a stuck call.
    static ACTIVE: Mutex<()> = Mutex::new(());
    let budget = Arc::new(Budget::new());
    let worker_budget = budget.clone();
    let worker_binding = binding.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("glide-window-frame".into())
        .spawn(move || {
            let result = match ACTIVE.try_lock() {
                Ok(_permit) => prepare(&worker_binding, &worker_budget),
                Err(_) => Err(Failure("Another image is still being prepared.")),
            };
            if let Err(mpsc::SendError(Ok((_, mut bytes)))) = tx.send(result) {
                bytes.fill(0);
            }
        })
        .map_err(|_| BLOCKED.0.to_owned())?;
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= budget.deadline {
            budget.stopped.store(true, Ordering::Release);
            return Err(if cancel.load(Ordering::Acquire) {
                CANCELLED
            } else {
                TIMEOUT
            }
            .0
            .into());
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok((metadata, mut jpeg))) => {
                let failure = if cancel.load(Ordering::Acquire) {
                    CANCELLED
                } else if !binding.current() {
                    STALE
                } else if Instant::now() >= budget.deadline {
                    TIMEOUT
                } else {
                    return Ok((metadata, jpeg));
                };
                jpeg.fill(0);
                return Err(failure.0.into());
            }
            Ok(Err(error)) => return Err(error.0.into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(BLOCKED.0.into()),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_requests_and_non_game_targets_never_attempt_capture() {
        let target = Target {
            window: 0,
            pid: 0,
            process: "msedge".to_owned(),
        };
        assert!(!supported(&target));
        assert!(!reviewable(&target));
        assert!(review_stamp(&target).is_none());
        assert_eq!(
            capture_reviewed(&target, &AtomicBool::new(false)).unwrap_err(),
            STALE.0
        );
        assert_eq!(
            capture(&target, &AtomicBool::new(true)).unwrap_err(),
            CANCELLED.0
        );
        assert_eq!(
            capture(&target, &AtomicBool::new(false)).unwrap_err(),
            STALE.0
        );
    }
}
