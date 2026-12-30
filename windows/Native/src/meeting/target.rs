//! Bind only to a verified native client with one visible pair of call controls.
//! Retain the process handle and the leave control's identity, never a title or label.
use crate::{catalog::windows_live, client::trust};
use regex::Regex;
use std::{
    mem::ManuallyDrop,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{E_FAIL, HANDLE, HWND, LPARAM, RECT, STILL_ACTIVE},
    Storage::Packaging::Appx::GetApplicationUserModelId,
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Threading::GetExitCodeProcess,
        Variant::{VARIANT, VT_ARRAY, VT_I4, VariantGetElementCount, VariantToInt32Array},
    },
    UI::{
        Accessibility::*,
        WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsIconic},
    },
};
use windows::core::{BOOL, PWSTR, Result as Read};

const LIMIT: Duration = Duration::from_millis(1800);
const TEAMS: &str = "MSTeams_8wekyb3d8bbwe!MSTeams";
const SLACK: &str = "com.tinyspeck.slackdesktop_8yrtsj140pw4g!Slack";

pub(super) struct Target {
    pub(super) window: isize,
    pub(super) pid: u32,
    pub(super) app: &'static str,
    pub(super) renderer: u32,
    leave: Vec<i32>,
    process: OwnedHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Binding {
    Verified,
    Missing,
    Changed,
}

fn binding(renderer: u32, leave: &[i32], observed: Option<(u32, Vec<i32>)>) -> Binding {
    match observed {
        Some((pid, id)) if pid == renderer && id == leave => Binding::Verified,
        Some(_) => Binding::Changed,
        None => Binding::Missing,
    }
}

fn owner(window: HWND) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: The OS validates the borrowed HWND, and writes a local process ID.
    let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    (thread != 0 && pid != 0 && pid != std::process::id()).then_some(pid)
}

// The status must come from the original pinned process, never a new lookup by PID.
fn still_owned(expected: u32, current: Option<u32>, status: Option<u32>) -> bool {
    current == Some(expected) && status == Some(STILL_ACTIVE.0 as u32)
}

fn package(process: HANDLE) -> Option<String> {
    let mut id = [0; 256];
    let mut n = id.len() as u32;
    // SAFETY: The process is pinned by the caller. The buffer includes space for the NUL.
    unsafe { GetApplicationUserModelId(process, &mut n, Some(PWSTR(id.as_mut_ptr()))) }
        .ok()
        .ok()?;
    String::from_utf16(id.get(..n as usize)?.strip_suffix(&[0])?).ok()
}

fn identify(
    file: &str,
    package: Option<&str>,
    mut signed: impl FnMut(&str) -> bool,
) -> Option<&'static str> {
    match file {
        "ms-teams.exe" if package == Some(TEAMS) => Some("Teams"),
        "teams.exe" if signed("Microsoft Corporation") => Some("Teams"),
        "zoom.exe"
            if signed("Zoom Communications, Inc.") || signed("Zoom Video Communications, Inc.") =>
        {
            Some("Zoom")
        }
        "slack.exe"
            if package == Some(SLACK)
                || signed("Slack Technologies, LLC")
                || signed("Slack Technologies, Inc.") =>
        {
            Some("Slack")
        }
        "discord.exe" if signed("Discord Inc.") || signed("Discord Inc") => Some("Discord"),
        "webex.exe" if signed("Cisco Systems, Inc.") => Some("Webex"),
        _ => None,
    }
}

fn preferred(origin: (isize, u32)) -> Result<Option<u32>, ()> {
    if origin == (0, 0) {
        return Ok(None);
    }
    if owner(HWND(origin.0 as _)) != Some(origin.1) {
        return Err(());
    }
    let (_handle, path) = windows_live::image(origin.1).ok_or(())?;
    let file = path.rsplit('\\').next().ok_or(())?.to_ascii_lowercase();
    match file.as_str() {
        "chrome.exe" | "msedge.exe" | "firefox.exe" | "brave.exe" | "opera.exe" | "vivaldi.exe"
        | "arc.exe" | "chromium.exe" | "zen.exe" | "librewolf.exe" | "waterfox.exe"
        | "torbrowser.exe" | "floorp.exe" | "duckduckgo.exe" => Err(()),
        "ms-teams.exe" | "teams.exe" | "zoom.exe" | "slack.exe" | "discord.exe" | "webex.exe" => {
            Ok(Some(origin.1))
        }
        _ => Ok(None),
    }
}

fn windows() -> Result<Vec<HWND>, ()> {
    unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
        // SAFETY: EnumWindows uses the exact stack vector passed below, synchronously.
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        if list.len() == 4096 {
            return BOOL(0);
        }
        list.push(window);
        BOOL(1)
    }
    let mut list = Vec::new();
    // SAFETY: The vector outlives all nonconcurrent callbacks.
    unsafe { EnumWindows(Some(collect), LPARAM((&raw mut list) as isize)) }.map_err(|_| ())?;
    Ok(list)
}

fn automation() -> Read<IUIAutomation2> {
    // SAFETY: The caller owns an MTA for this operation. No UIA objects leave the thread.
    unsafe {
        let client: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        client.SetAutoSetFocus(false)?;
        client.SetConnectionTimeout(500)?;
        client.SetTransactionTimeout(500)?;
        Ok(client)
    }
}

impl Target {
    pub(super) fn find(origin: (isize, u32)) -> Result<Self, ()> {
        let deadline = Instant::now() + LIMIT;
        let preferred = preferred(origin)?;
        let client = automation().map_err(|_| ())?;
        let mut candidate = None;
        let mut inspected = 0;
        for window in windows()? {
            if Instant::now() >= deadline {
                return Err(());
            }
            if !windows_live::eligible(window, false) {
                continue;
            }
            let Some(pid) = owner(window) else { continue };
            let Some((process, path)) = windows_live::image(pid) else {
                continue;
            };
            let file = path.rsplit('\\').next().ok_or(())?.to_ascii_lowercase();
            let package = match file.as_str() {
                "ms-teams.exe" | "slack.exe" => package(*process),
                _ => None,
            };
            // Keep the verified executable and its ancestors leased until inspection finishes.
            let mut lease = None;
            let app = identify(&file, package.as_deref(), |publisher| {
                lease = trust::pinned(Path::new(&path), publisher);
                lease.is_some()
            });
            let Some(app) = app else { continue };
            inspected += 1;
            if inspected > 12 || Instant::now() >= deadline || owner(window) != Some(pid) {
                return Err(());
            }
            let Some((renderer, leave)) =
                inspect(&client, window, pid, app, false).map_err(|_| ())?
            else {
                continue;
            };
            if candidate.is_some() || preferred.is_some_and(|id| id != pid) {
                return Err(());
            }
            // SAFETY: Transfer the single owned query handle to the thread-safe std wrapper.
            // This pins the process object (including its PID) until recording ends.
            let process = unsafe { OwnedHandle::from_raw_handle((**ManuallyDrop::new(process)).0) };
            candidate = Some(Self {
                window: window.0 as isize,
                pid,
                app,
                renderer,
                leave,
                process,
            });
        }
        let call = candidate.ok_or(())?;
        if Instant::now() >= deadline || !call.bound(false) {
            return Err(());
        }
        Ok(call)
    }

    pub(super) fn owns_window(&self) -> bool {
        let window = HWND(self.window as _);
        let mut status = 0;
        // SAFETY: The process handle is query-only and stays owned by self.
        let read = unsafe { GetExitCodeProcess(HANDLE(self.process.as_raw_handle()), &mut status) };
        still_owned(self.pid, owner(window), read.ok().map(|_| status))
    }

    fn bound(&self, minimized: bool) -> bool {
        self.owns_window() && windows_live::eligible(HWND(self.window as _), minimized)
    }

    // Check every open meeting client again immediately before opening the audio streams.
    pub(super) fn verify_unique(&self, origin: (isize, u32)) -> bool {
        Self::find(origin).is_ok_and(|fresh| {
            self.window == fresh.window
                && self.pid == fresh.pid
                && self.app == fresh.app
                && self.renderer == fresh.renderer
                && self.leave == fresh.leave
                && self.bound(false)
        })
    }

    // While recording, look only at the pinned call. A minimized toolbar may be offscreen.
    pub(super) fn check(&self) -> Binding {
        let deadline = Instant::now() + LIMIT;
        let window = HWND(self.window as _);
        // SAFETY: IsIconic validates the borrowed HWND. Ownership is checked before and after UIA.
        let minimized = unsafe { IsIconic(window).as_bool() };
        if !self.bound(minimized) {
            return Binding::Missing;
        }
        let observed = automation()
            .and_then(|client| inspect(&client, window, self.pid, self.app, minimized))
            .ok()
            .flatten();
        match binding(self.renderer, &self.leave, observed) {
            Binding::Verified if Instant::now() >= deadline || !self.bound(minimized) => {
                Binding::Missing
            }
            state => state,
        }
    }

    pub(super) fn valid(&self) -> bool {
        self.check() == Binding::Verified
    }
}

#[derive(Clone, Copy)]
enum Role {
    Mic,
    Leave,
}

fn role(app: &str, text: &str) -> Option<Role> {
    static CHORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:\s*\(|,?\s+)(?:(?:ctrl|alt|shift|skift)\s*\+\s*){1,3}(?:[\p{L}\d]|space|spacebar|mellomrom)\)?\z").unwrap()
    });
    if text.is_empty() || text.encode_utf16().count() > 90 {
        return None;
    }
    let folded = text.trim().to_lowercase();
    match CHORD.replace(&folded, "").trim_end() {
        "leave" | "leave meeting" | "leave call" | "leave huddle" | "hang up" | "end call"
        | "end meeting" | "disconnect" | "forlat" | "forlat møte" | "forlat møtet"
        | "forlat samtalen" | "legg på" | "avslutt samtale" | "avslutt samtalen"
        | "avslutt møte" | "avslutt møtet" | "koble fra" => Some(Role::Leave),
        "end" if app == "Zoom" => Some(Role::Leave),
        "mute"
        | "unmute"
        | "mute mic"
        | "unmute mic"
        | "mute microphone"
        | "unmute microphone"
        | "mute my audio"
        | "unmute my audio"
        | "demp"
        | "opphev demping"
        | "slå av lyden"
        | "slå på lyden"
        | "slå av mikrofonen"
        | "slå på mikrofonen"
        | "demp mikrofonen"
        | "slå av mikrofon"
        | "slå på mikrofon"
        | "demp mikrofon"
        | "opphev demping av mikrofon" => Some(Role::Mic),
        _ => None,
    }
}

#[derive(Default)]
struct Buttons {
    mic: Option<(u32, Vec<i32>)>,
    leave: Option<(u32, Vec<i32>)>,
}

impl Buttons {
    fn add(&mut self, role: Role, renderer: i32, runtime_id: Vec<i32>) -> Read<()> {
        if renderer <= 0 || !(1..=64).contains(&runtime_id.len()) {
            return Err(E_FAIL.into());
        }
        let renderer = renderer as u32;
        match role {
            Role::Mic if self.mic.is_none() => self.mic = Some((renderer, runtime_id)),
            Role::Leave if self.leave.is_none() => self.leave = Some((renderer, runtime_id)),
            _ => return Err(E_FAIL.into()),
        }
        Ok(())
    }

    fn pair(self) -> Option<(u32, Vec<i32>)> {
        let (renderer, mic) = self.mic?;
        self.leave
            .filter(|(pid, id)| *pid == renderer && *id != mic)
    }
}

fn runtime_id(value: &VARIANT) -> Read<Vec<i32>> {
    if value.vt().0 != (VT_ARRAY.0 | VT_I4.0) {
        return Err(E_FAIL.into());
    }
    // SAFETY: The checked integer array remains live throughout the bounded copy.
    unsafe {
        let len = VariantGetElementCount(value);
        if !(1..=64).contains(&len) {
            return Err(E_FAIL.into());
        }
        let mut id = vec![0; len as usize];
        let mut copied = 0;
        VariantToInt32Array(value, &mut id, &mut copied)?;
        if copied != len {
            return Err(E_FAIL.into());
        }
        Ok(id)
    }
}

fn overlaps(area: RECT, r: RECT) -> bool {
    area.left.max(r.left) < area.right.min(r.right)
        && area.top.max(r.top) < area.bottom.min(r.bottom)
}

fn inspect(
    client: &IUIAutomation2,
    window: HWND,
    pid: u32,
    app: &str,
    minimized: bool,
) -> Read<Option<(u32, Vec<i32>)>> {
    // SAFETY: COM objects are confined to this MTA. The filtered cache contains only
    // button properties. Runtime IDs are copied from checked integer-array variants.
    unsafe {
        let root = client.ElementFromHandle(window)?;
        if root.CurrentProcessId()? as u32 != pid || root.CurrentNativeWindowHandle()? != window {
            return Err(E_FAIL.into());
        }
        let area = root.CurrentBoundingRectangle()?;
        let mut conditions = vec![
            Some(client.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_ButtonControlTypeId.0.into(),
            )?),
            Some(client.CreatePropertyCondition(UIA_IsEnabledPropertyId, &true.into())?),
            Some(client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?),
        ];
        if !minimized {
            conditions.push(Some(
                client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
            ));
        }
        let filter = client.CreateAndConditionFromNativeArray(&conditions)?;
        let cache = client.CreateCacheRequest()?;
        cache.SetAutomationElementMode(AutomationElementMode_None)?;
        for property in [
            UIA_NamePropertyId,
            UIA_ProcessIdPropertyId,
            UIA_RuntimeIdPropertyId,
            UIA_BoundingRectanglePropertyId,
        ] {
            cache.AddProperty(property)?;
        }
        let items = root.FindAllBuildCache(TreeScope_Descendants, &filter, &cache)?;
        let count = items.Length()?;
        if !(0..=256).contains(&count) {
            return Err(E_FAIL.into());
        }
        let mut buttons = Buttons::default();
        for index in 0..count {
            let button = items.GetElement(index)?;
            if !minimized && !overlaps(area, button.CachedBoundingRectangle()?) {
                continue;
            }
            let name = button.CachedName()?;
            if name.len() > 90 {
                continue;
            }
            let Some(role) = role(app, &String::from_utf16(&name).map_err(|_| E_FAIL)?) else {
                continue;
            };
            let value = button.GetCachedPropertyValueEx(UIA_RuntimeIdPropertyId, true)?;
            buttons.add(role, button.CachedProcessId()?, runtime_id(&value)?)?;
        }
        if owner(window) != Some(pid) || !windows_live::eligible(window, minimized) {
            return Err(E_FAIL.into());
        }
        Ok(buttons.pair())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Variant::InitVariantFromInt32Array;

    #[test]
    fn a_different_call_is_not_a_temporary_toolbar_redraw() {
        let check = |pair| binding(45, &[1, 2], pair);
        assert_eq!(check(None), Binding::Missing);
        assert_eq!(check(Some((45, vec![1, 2]))), Binding::Verified);
        assert_eq!(check(Some((46, vec![1, 2]))), Binding::Changed);
        assert_eq!(check(Some((45, vec![1, 3]))), Binding::Changed);
    }

    #[test]
    fn process_exit_or_window_reassignment_ends_the_binding() {
        let alive = Some(STILL_ACTIVE.0 as u32);
        assert!(still_owned(42, Some(42), alive));
        assert!(!still_owned(42, Some(42), Some(0)));
        assert!(!still_owned(42, Some(43), alive));
        assert!(!still_owned(42, None, alive));
        assert!(!still_owned(42, Some(42), None));
    }

    #[test]
    fn process_identity_needs_exact_package_or_expected_signer() {
        assert_eq!(
            identify("ms-teams.exe", Some(TEAMS), |_| false),
            Some("Teams")
        );
        assert_eq!(identify("slack.exe", Some(SLACK), |_| false), Some("Slack"));
        assert_eq!(
            identify("slack.exe", None, |s| s == "Slack Technologies, LLC"),
            Some("Slack")
        );
        assert_eq!(
            identify("zoom.exe", None, |s| s == "Zoom Video Communications, Inc."),
            Some("Zoom")
        );
        assert!(identify("ms-teams.exe", Some(SLACK), |_| true).is_none());
        assert!(identify("slack.exe", Some(TEAMS), |_| false).is_none());
        assert!(identify("discord.exe", None, |_| false).is_none());
        for name in ["chrome.exe", "msedgewebview2.exe", "slack.exe.txt"] {
            assert!(identify(name, Some(TEAMS), |_| true).is_none());
        }
    }

    fn bind(app: &str, controls: &[(i32, &str, i32)]) -> Read<Option<(u32, Vec<i32>)>> {
        let mut buttons = Buttons::default();
        for &(pid, name, id) in controls {
            if let Some(r) = role(app, name) {
                buttons.add(r, pid, vec![id])?
            }
        }
        Ok(buttons.pair())
    }

    #[test]
    fn stable_leave_control_survives_a_microphone_toggle_or_language_change() {
        let en = bind(
            "Teams",
            &[
                (45, "Leave (Ctrl+Shift+H)", 1),
                (45, "Unmute mic (Ctrl+Shift+M)", 2),
            ],
        )
        .unwrap();
        assert_eq!(en, Some((45, vec![1])));
        assert_eq!(
            en,
            bind(
                "Teams",
                &[
                    (45, "Forlat møtet", 1),
                    (45, "Slå av lyden (Ctrl + Skift + M)", 3)
                ]
            )
            .unwrap()
        );
        assert_eq!(
            en,
            bind(
                "Teams",
                &[
                    (45, "Legg på Ctrl + Skift + H", 1),
                    (45, "Slå på mikrofon", 4)
                ]
            )
            .unwrap()
        );
        assert_ne!(
            en,
            bind("Teams", &[(45, "Leave", 8), (45, "Mute", 2)]).unwrap()
        );
        assert_ne!(
            en,
            bind("Teams", &[(46, "Leave", 1), (46, "Mute", 2)]).unwrap()
        );
        assert!(
            bind("Slack", &[(45, "Leave huddle", 1), (45, "Mute", 2)])
                .unwrap()
                .is_some()
        );
        assert!(
            bind(
                "Zoom",
                &[(45, "End (Alt+Q)", 1), (45, "Mute my audio, Alt+A", 2)]
            )
            .unwrap()
            .is_some()
        );
    }

    #[test]
    fn unrelated_missing_split_and_duplicate_controls_fail_closed() {
        for (leave, mic) in [
            ("End", "Mute"),
            ("Leave channel", "Mute"),
            ("Join now", "Mute"),
            ("Disconnect", "Mute notifications"),
            ("Hang up", "Mute (Ctrl+notifications)"),
        ] {
            assert!(
                bind("Teams", &[(45, leave, 1), (45, mic, 2)])
                    .unwrap()
                    .is_none()
            );
        }
        assert!(bind("Teams", &[(45, "Leave", 1)]).unwrap().is_none());
        assert!(
            bind("Teams", &[(45, "Leave", 1), (46, "Mute", 2)])
                .unwrap()
                .is_none()
        );
        assert!(
            bind("Teams", &[(45, "Leave", 1), (45, "Mute", 1)])
                .unwrap()
                .is_none()
        );
        for duplicate in ["Mute", "Hang up"] {
            assert!(
                bind(
                    "Teams",
                    &[(45, "Leave", 1), (45, "Mute", 2), (45, duplicate, 3)]
                )
                .is_err()
            );
        }
    }

    #[test]
    fn only_bounded_integer_arrays_are_control_identities() {
        // SAFETY: These synthetic arrays are copied by the variant constructor.
        unsafe {
            let expected = [42, -9, 18];
            let value = InitVariantFromInt32Array(&expected).unwrap();
            assert_eq!(runtime_id(&value).unwrap(), expected);
            assert!(runtime_id(&InitVariantFromInt32Array(&[2; 65]).unwrap()).is_err());
        }
        assert!(runtime_id(&42.into()).is_err());
        assert!(runtime_id(&"42".into()).is_err());
    }
}
