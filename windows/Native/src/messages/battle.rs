//! Locate a unique visible detached Battle.net chat, including on another
//! monitor. Read only the header and control structure. Never descend into
//! the transcript or obtain editor text. The helper repeats all checks.
use super::{person, same_person};
use crate::{
    catalog::{
        Target,
        windows_live::{eligible, image},
    },
    client::trust,
};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IDispatch},
            Variant::VARIANT,
        },
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::{Interface, PCWSTR, w},
};
use windows_sys::Win32::UI::Controls::{
    STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN,
    STATE_SYSTEM_UNAVAILABLE,
};

const UNKNOWN: &str = "I couldn’t verify one Battle.net chat. Leave just that direct chat open and use the full name.";
const BUSY: &str = "Battle.net is still responding. Check the chat before continuing.";
type Match = (Target, String);

struct Node(IAccessible);
impl Node {
    fn checked(object: IAccessible, role: u32) -> Option<Self> {
        // SAFETY: Query only CHILDID_SELF. Returned variants own their values.
        let actual = unsafe { object.get_accRole(&0.into()) }.ok()?;
        let node = Self(object);
        let blocked = STATE_SYSTEM_UNAVAILABLE
            | STATE_SYSTEM_INVISIBLE
            | STATE_SYSTEM_OFFSCREEN
            | STATE_SYSTEM_PROTECTED;
        (u32::try_from(&actual).ok()? == role && node.state()? & blocked == 0).then_some(node)
    }
    fn state(&self) -> Option<u32> {
        // SAFETY: Query this node's state only.
        let value = unsafe { self.0.get_accState(&0.into()) }.ok()?;
        u32::try_from(&value).ok()
    }
    fn name(&self) -> Option<String> {
        // SAFETY: Only called for known header buttons.
        unsafe { self.0.get_accName(&0.into()) }
            .ok()
            .map(|s| s.to_string())
    }
    fn child(&self, index: i32, role: u32) -> Option<Self> {
        let mut output = [VARIANT::default()];
        let mut count = 0;
        // SAFETY: One initialized variant for a single zero-based child. Reject
        // child IDs and non-dispatch values instead of following raw pointers.
        unsafe { AccessibleChildren(&self.0, index, &mut output, &mut count) }.ok()?;
        if count != 1 {
            return None;
        }
        Self::checked(IDispatch::try_from(&output[0]).ok()?.cast().ok()?, role)
    }
    fn belongs(&self, host: HWND) -> Option<()> {
        let mut window = HWND::default();
        // SAFETY: The writable HWND is local, the interface lives in this MTA.
        unsafe { WindowFromAccessibleObject(&self.0, Some(&mut window)) }.ok()?;
        (window == host).then_some(())
    }
}

// The only optional pair is the game icon and status. Keep the full button
// sequence anchored to the header, never search through conversation children.
fn conversation_index(
    children: i32,
    mut control: impl FnMut(i32, u32, Option<&str>) -> Option<()>,
) -> Option<i32> {
    let first_action = match children {
        7 => 2,
        8.. => {
            control(2, ROLE_SYSTEM_GRAPHIC, None)?;
            control(3, ROLE_SYSTEM_STATICTEXT, None)?;
            4
        }
        _ => return None,
    };
    control(first_action, ROLE_SYSTEM_PUSHBUTTON, Some("Add People"))?;
    control(
        first_action + 1,
        ROLE_SYSTEM_PUSHBUTTON,
        Some("Open chat in a new window"),
    )?;
    control(
        first_action + 2,
        ROLE_SYSTEM_PUSHBUTTON,
        Some("Join Voice Chat"),
    )?;
    Some(first_action + 3)
}

fn name(host: HWND) -> Option<String> {
    let mut root = None::<IAccessible>;
    // SAFETY: The nullable COM output matches the requested IAccessible IID.
    unsafe {
        AccessibleObjectFromWindow(
            host,
            OBJID_CLIENT.0 as u32,
            &IAccessible::IID,
            (&raw mut root).cast(),
        )
    }
    .ok()?;
    let panel = Node::checked(root?, ROLE_SYSTEM_DOCUMENT)?
        .child(0, ROLE_SYSTEM_APPLICATION)?
        .child(0, ROLE_SYSTEM_APPLICATION)?;
    let person = panel.child(1, ROLE_SYSTEM_PUSHBUTTON)?;
    person.belongs(host)?;
    // SAFETY: Read only the number of top-level controls, never the transcript.
    let children = unsafe { panel.0.accChildCount() }.ok()?;
    let conversation = conversation_index(children, |index, role, expected| {
        let child = panel.child(index, role)?;
        if let Some(label) = expected
            && child.name()? != label
        {
            return None;
        }
        Some(())
    })?;
    let editor = panel
        .child(conversation, ROLE_SYSTEM_GROUPING)?
        .child(1, ROLE_SYSTEM_GROUPING)?
        .child(0, ROLE_SYSTEM_GROUPING)?
        .child(0, ROLE_SYSTEM_TEXT)?;
    editor.belongs(host)?;
    if editor.state()? & (STATE_SYSTEM_READONLY | STATE_SYSTEM_FOCUSABLE) != STATE_SYSTEM_FOCUSABLE
    {
        return None;
    }
    person.name()
}

fn owner(window: HWND) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: Windows validates this borrowed handle and fills a local u32.
    let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    (thread != 0 && pid != 0).then_some(pid)
}

fn renderer(window: HWND, pid: u32) -> Option<HWND> {
    let class = w!("Chrome_RenderWidgetHostHWND");
    // SAFETY: Use the direct child of the pinned window. Both handles are
    // borrowed and checked for membership before accessing any controls.
    unsafe {
        let host = FindWindowExW(Some(window), None, class, PCWSTR::null()).ok()?;
        (owner(host) == Some(pid)
            && IsWindowVisible(host).as_bool()
            && FindWindowExW(Some(window), Some(host), class, PCWSTR::null()).is_err())
        .then_some(host)
    }
}

fn unique(requested: &str, candidates: Vec<Match>) -> Result<Option<Match>, String> {
    let mut selected = None;
    for (target, display) in candidates {
        if !same_person(&display, requested) {
            continue;
        }
        if !person(&display) || selected.replace((target, display)).is_some() {
            return Err(UNKNOWN.into());
        }
    }
    Ok(selected)
}

fn inspect(requested: &str, deadline: Instant) -> Result<Option<Match>, String> {
    let mut prior = None;
    let mut candidates = Vec::new();
    for _ in 0..32 {
        if Instant::now() >= deadline {
            return Err(BUSY.into());
        }
        // SAFETY: NULL parent means desktop children only. Static literals
        // match the verified detached chat class and caption exactly.
        let Ok(window) = (unsafe {
            FindWindowExW(
                None,
                prior,
                w!("Chrome_WidgetWin_0"),
                w!("Battle.net - Chats and Groups"),
            )
        }) else {
            return unique(requested, candidates);
        };
        prior = Some(window);
        if !eligible(window, false) {
            continue;
        }
        let pid = owner(window).ok_or(UNKNOWN)?;
        let (_process, path) = image(pid).ok_or(UNKNOWN)?;
        let path = Path::new(&path);
        if !path
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("Battle.net.exe"))
        {
            continue;
        }
        let _publisher = trust::pinned(path, "Blizzard Entertainment, Inc.").ok_or(UNKNOWN)?;
        if Instant::now() >= deadline {
            return Err(BUSY.into());
        }
        let host = renderer(window, pid).ok_or(UNKNOWN)?;
        let display = name(host).ok_or(UNKNOWN)?;
        if owner(window) != Some(pid)
            || renderer(window, pid) != Some(host)
            || !eligible(window, false)
        {
            return Err(UNKNOWN.into());
        }
        candidates.push((
            Target {
                window: window.0 as isize,
                pid,
                process: "battle.net".into(),
            },
            display,
        ));
    }
    Err(UNKNOWN.into())
}

pub(super) fn find(requested: &str, stop: &AtomicBool) -> Result<Option<Match>, String> {
    // A blocked MSAA provider must retain its slot until COM actually returns.
    static BUSY_READING: AtomicBool = AtomicBool::new(false);
    if BUSY_READING.swap(true, Ordering::AcqRel) {
        return Err(BUSY.into());
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            BUSY_READING.store(false, Ordering::Release)
        }
    }
    let guard = Guard;
    let deadline = Instant::now() + Duration::from_millis(1400);
    let (tx, rx) = mpsc::sync_channel(1);
    let request = requested.to_owned();
    std::thread::Builder::new()
        .name("glide-chat-reader".into())
        .spawn(move || {
            let _guard = guard;
            // SAFETY: Fresh worker MTA. No COM object crosses the channel.
            if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                return;
            }
            let result = inspect(&request, deadline);
            // SAFETY: This balances the successful initialization on this worker.
            unsafe { CoUninitialize() };
            let _ = tx.send(result);
        })
        .map_err(|_| BUSY)?;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("Stopped.".into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(BUSY.into());
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(35))) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(UNKNOWN.into()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_header_layouts_require_the_exact_controls_in_order() {
        let controls = [
            (ROLE_SYSTEM_GRAPHIC, None),
            (ROLE_SYSTEM_STATICTEXT, None),
            (ROLE_SYSTEM_PUSHBUTTON, Some("Add People")),
            (ROLE_SYSTEM_PUSHBUTTON, Some("Open chat in a new window")),
            (ROLE_SYSTEM_PUSHBUTTON, Some("Join Voice Chat")),
        ];
        for (count, start) in [(9, 0), (7, 2)] {
            let layout = &controls[start..];
            let inspect = |reject| {
                conversation_index(count, |index, role, expected| {
                    (index != reject && layout.get(index as usize - 2) == Some(&(role, expected)))
                        .then_some(())
                })
            };
            assert_eq!(inspect(-1), Some(count - 2));
            for rejected in 2..count - 2 {
                assert!(inspect(rejected).is_none());
            }
        }
        assert!(conversation_index(6, |_, _, _| Some(())).is_none());
    }

    #[test]
    fn surname_is_required_and_duplicate_detached_chats_never_ranked() {
        let item = |window, name: &str| {
            (
                Target {
                    window,
                    pid: 20,
                    process: "battle.net".into(),
                },
                name.to_owned(),
            )
        };
        assert!(unique("Sondre", vec![item(1, "Sondre")]).is_err());
        assert!(
            unique(
                "Sondre",
                vec![item(1, "Sondre Example"), item(2, "Sondre Test")]
            )
            .is_err()
        );
        assert!(
            unique(
                "Sondre",
                vec![item(1, "Sondre Example"), item(2, "Sondre Example")]
            )
            .is_err()
        );
        let selected = unique(
            "Sondre",
            vec![item(1, "Sondresen Example"), item(2, "Sondre Example")],
        )
        .unwrap()
        .unwrap();
        assert_eq!(selected, item(2, "Sondre Example"));
    }
}
