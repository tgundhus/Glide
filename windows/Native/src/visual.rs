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

fn prepare(
    binding: &Binding,
    budget: &Budget,
    page: Option<[u8; 32]>,
) -> Attempt<(String, Vec<u8>)> {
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
    let same_page = || page.is_none() || review_page(&binding.target) == Ok(page);
    let image = frame::read(HWND(binding.target.window as _), budget, || {
        check_focus(binding, &client)?;
        (same_page() && binding.current())
            .then_some(())
            .ok_or(STALE)
    })?;
    if !same_page() || !binding.current() {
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
    Binding::new(target, Scope::Reviewed).is_some_and(|b| b.valid_for_review())
}

// Session-local comparison only. Never log, persist or share this digest.
pub fn review_stamp(target: &Target) -> Option<[u8; 32]> {
    Some(Binding::new(target, Scope::Reviewed)?.stamp)
}

pub(crate) fn reviewed_browser(process: &str) -> bool {
    review::browser_class(process).is_some()
}

fn native_tabs(process: &str) -> bool {
    matches!(
        process,
        "notepad"
            | "notepad++"
            | "explorer"
            | "winword"
            | "excel"
            | "powerpnt"
            | "code"
            | "devenv"
            | "acrord32"
    )
}

pub(crate) fn tabbed_app(process: &str) -> bool {
    reviewed_browser(process) || native_tabs(process)
}

// Chromium hosts many desktop apps too. Known chat clients aren't browsers,
// and their windows are already excluded from screenshot review.
fn browser_host(process: &str, class: Option<&str>) -> bool {
    !matches!(
        process,
        "ms-teams"
            | "msteams"
            | "teams"
            | "slack"
            | "mattermost"
            | "discord"
            | "signal"
            | "telegram"
            | "whatsapp"
            | "olk"
            | "outlook"
    ) && class.is_none_or(|name| matches!(name, "Chrome_WidgetWin_1" | "MozillaWindowClass"))
}

pub(crate) fn tabbed_surface(target: &Target) -> bool {
    tabbed_app(&target.process)
        || browser_host(
            &target.process,
            crate::catalog::windows_live::class(HWND(target.window as _)).as_deref(),
        )
}

// A missing tab ID must never turn a tabbed origin into a window-only one.
fn local_tab(
    target: &Target,
    valid: impl Fn() -> bool,
    identify: impl FnOnce(bool) -> Option<[u8; 32]>,
) -> Result<Option<[u8; 32]>, &'static str> {
    if !tabbed_app(&target.process) {
        return Ok(None);
    }
    let changed = "I couldn’t verify the active tab.";
    if !valid() {
        return Err(changed);
    }
    let page = identify(reviewed_browser(&target.process)).ok_or(changed)?;
    valid().then_some(Some(page)).ok_or(changed)
}

fn matches_browser(target: &Target, front: Option<&Target>, class: &str) -> bool {
    front == Some(target) && review::browser_class(&target.process) == Some(class)
}

// Local draft continuity needs the active tab, including on an inbox that
// must never qualify for a screenshot. No caption or page text is read here.
pub(crate) fn local_origin(target: &Target) -> bool {
    use crate::catalog::{foreground, windows_live};
    let window = HWND(target.window as _);
    if !windows_live::eligible(window, false) {
        return false;
    }
    let front = foreground();
    if native_tabs(&target.process) {
        return front.as_ref() == Some(target);
    }
    windows_live::class(window).is_some_and(|class| matches_browser(target, front.as_ref(), &class))
}

pub(crate) fn local_page(target: &Target) -> Result<Option<[u8; 32]>, &'static str> {
    // Unknown browser processes cannot use the local mail path without
    // browser evidence. Never inspect their contents to guess their role.
    if !tabbed_app(&target.process) && tabbed_surface(target) {
        return Err("I couldn’t verify this browser.");
    }
    local_tab(
        target,
        || local_origin(target),
        |browser| crate::workflow::tab_identity(target, browser),
    )
}

// A page can replace a record in-place while retaining the same UIA IDs.
// Only keep a one-way stamp for the lifetime of the pending local click.
fn local_click_stamp(
    caption: impl Fn() -> Option<String>,
    read: impl FnOnce() -> Option<[u8; 32]>,
) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let before = caption()?;
    let page = read()?;
    if before.trim().is_empty() || caption()? != before {
        return None;
    }
    Some(
        Sha256::new()
            .chain_update(page)
            .chain_update(before.as_bytes())
            .finalize()
            .into(),
    )
}

pub(crate) fn local_click_page(target: &Target) -> Result<Option<[u8; 32]>, &'static str> {
    if !tabbed_app(&target.process) {
        return local_page(target);
    }
    local_tab(
        target,
        || local_origin(target),
        |browser| {
            local_click_stamp(
                || {
                    let mut title = [0u16; 1024];
                    // SAFETY: local_origin checks the foreground window before
                    // and after the read. Only the filled portion is decoded.
                    let n = unsafe {
                        windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(
                            HWND(target.window as _),
                            &mut title,
                        ) as usize
                    };
                    if n == 0 || n >= title.len() - 1 {
                        return None;
                    }
                    String::from_utf16(&title[..n]).ok()
                },
                || crate::workflow::tab_identity(target, browser),
            )
        },
    )
}

fn pinned_tab(
    native: bool,
    stamp: impl Fn() -> Option<[u8; 32]>,
    identify: impl FnOnce(bool) -> Option<[u8; 32]>,
) -> Option<[u8; 32]> {
    let before = stamp()?;
    let page = identify(!native)?;
    (stamp()? == before).then_some(page)
}

pub(crate) fn review_page(target: &Target) -> Result<Option<[u8; 32]>, &'static str> {
    if !tabbed_surface(target) {
        return Ok(None);
    }
    pinned_tab(
        native_tabs(&target.process),
        || review_stamp(target),
        |browser| crate::workflow::tab_identity(target, browser),
    )
    .map(Some)
    .ok_or("I couldn’t verify the active tab. Nothing was shared.")
}

pub fn capture(target: &Target, cancel: &AtomicBool) -> Result<(String, Vec<u8>), String> {
    capture_one(target, cancel, Scope::Automatic, None, None)
}

pub fn capture_reviewed(
    target: &Target,
    cancel: &AtomicBool,
    stamp: [u8; 32],
    page: Option<[u8; 32]>,
) -> Result<(String, Vec<u8>), String> {
    if tabbed_surface(target) != page.is_some() {
        return Err(STALE.0.into());
    }
    capture_one(target, cancel, Scope::Reviewed, Some(stamp), page)
}

fn capture_one(
    target: &Target,
    cancel: &AtomicBool,
    scope: Scope,
    stamp: Option<[u8; 32]>,
    page: Option<[u8; 32]>,
) -> Result<(String, Vec<u8>), String> {
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.0.into());
    }
    let binding = Binding::new(target, scope)
        .filter(|binding| stamp.is_none_or(|expected| binding.stamp == expected))
        .ok_or(STALE.0)?;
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
                Ok(_permit) => prepare(&worker_binding, &worker_budget, page),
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
    fn every_reviewed_browser_requires_a_tab_and_document_even_on_first_use() {
        let mut target = Target {
            window: 1,
            pid: 2,
            process: "notepad".into(),
        };
        assert!(
            local_tab(
                &target,
                || true,
                |browser| {
                    assert!(!browser);
                    None
                }
            )
            .is_err()
        );
        assert_eq!(
            local_tab(&target, || true, |_| Some([1; 32])),
            Ok(Some([1; 32]))
        );
        let valid = std::cell::Cell::new(true);
        assert!(
            local_tab(
                &target,
                || valid.get(),
                |_| {
                    valid.set(false);
                    Some([1; 32])
                }
            )
            .is_err()
        );
        target.process = "calculator".into();
        assert_eq!(
            local_tab(&target, || false, |_| panic!("desktop app")),
            Ok(None)
        );
        for process in [
            "chrome",
            "brave",
            "msedge",
            "chromium",
            "opera",
            "vivaldi",
            "arc",
            "firefox",
            "librewolf",
            "waterfox",
            "zen",
            "floorp",
        ] {
            target.process = process.into();
            let class = review::browser_class(process).unwrap();
            assert!(review::surface(process, class, "Manual"));
            assert!(!review::surface(process, "wrong class", "Manual"));
            assert!(local_tab(&target, || true, |_| None).is_err(), "{process}");
            assert_eq!(
                local_tab(&target, || true, |browser| browser.then_some([1; 32])),
                Ok(Some([1; 32]))
            );
        }
    }

    #[test]
    fn native_and_unrecognized_tabbed_windows_cannot_rely_on_the_caption() {
        let title = || Some([7; 32]);
        for app in ["notepad", "notepad++", "code", "devenv", "acrord32"] {
            assert!(native_tabs(app));
            let read = |id| {
                pinned_tab(native_tabs(app), title, |browser| {
                    assert!(!browser);
                    id
                })
            };
            assert_eq!(read(None), None);
            assert_ne!(read(Some([1; 32])), read(Some([2; 32])));
        }
        for class in ["Chrome_WidgetWin_1", "MozillaWindowClass"] {
            assert!(browser_host("other", Some(class)));
            assert!(
                pinned_tab(false, title, |browser| {
                    assert!(browser);
                    None
                })
                .is_none()
            );
        }
        assert!(!browser_host("slack", Some("Chrome_WidgetWin_1")));
        assert!(!browser_host("calculator", Some("Calculator")));
        assert!(browser_host("other", None));
        let reads = std::cell::Cell::new(0);
        let changed = || Some([reads.replace(1); 32]);
        assert_eq!(pinned_tab(true, changed, |_| Some([1; 32])), None);
    }

    #[test]
    fn same_tab_record_changes_invalidate_pending_local_presses() {
        let stamp = |title: &str, page: u8| {
            local_click_stamp(|| Some(title.to_owned()), || Some([page; 32]))
        };
        let original = stamp("Inbox - A", 1);
        assert!(original.is_some());
        assert_eq!(original, stamp("Inbox - A", 1));
        assert_ne!(original, stamp("Inbox - B", 1));
        assert_ne!(original, stamp("Inbox - A", 2));
        let reads = std::cell::Cell::new(0);
        assert!(
            local_click_stamp(|| Some(reads.replace(1).to_string()), || Some([1; 32])).is_none()
        );
        assert!(local_click_stamp(|| None, || panic!("no caption")).is_none());
        assert!(local_click_stamp(|| Some("A".into()), || None).is_none());
    }

    #[test]
    fn local_mail_page_checks_do_not_grant_screenshot_permission() {
        let target = Target {
            window: 1,
            pid: 2,
            process: "chrome".into(),
        };
        let class = "Chrome_WidgetWin_1";
        assert!(matches_browser(&target, Some(&target), class));
        assert!(!matches_browser(&target, None, class));
        assert!(!matches_browser(
            &target,
            Some(&target),
            "MozillaWindowClass"
        ));
        let other = Target {
            window: 3,
            ..target.clone()
        };
        assert!(!matches_browser(&target, Some(&other), class));
        let unknown = Target {
            process: "notepad".into(),
            ..target.clone()
        };
        assert!(!matches_browser(&unknown, Some(&unknown), class));
        assert!(local_page(&unknown).is_err());
        for title in ["Gmail", "Inbox - Outlook", "Innboks"] {
            assert!(!review::surface(&target.process, class, title));
        }
    }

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
            capture_reviewed(&target, &AtomicBool::new(false), [1; 32], None).unwrap_err(),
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
