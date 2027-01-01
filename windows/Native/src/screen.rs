//! Bounded, read-only observations. The executor independently resolves every action.
use regex::Regex;
use std::sync::{
    LazyLock, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{E_FAIL, ERROR_SUCCESS, HANDLE, HWND, RECT},
    Storage::Packaging::Appx::GetApplicationUserModelId,
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
    UI::{Accessibility::*, Input::KeyboardAndMouse::IsWindowEnabled, WindowsAndMessaging::*},
};
use windows::core::{Owned, PWSTR, Result as Read};

#[path = "../../Executor/src/outlook/view/date.rs"]
mod date;

type Element = IUIAutomationElement;

pub(crate) fn require(ok: bool) -> Read<()> {
    if ok { Ok(()) } else { Err(E_FAIL.into()) }
}

// A provider can hang even with a transaction timeout. A timed-out thread retains
// its permit until it actually returns, so repeated requests cannot pile up.
type ReadJob = Box<dyn FnOnce(&mut Option<Automation>) + Send>;
#[derive(Default)]
struct Reader {
    busy: AtomicBool,
    sender: Mutex<Option<mpsc::Sender<ReadJob>>>,
}

struct Permit<'a>(&'a Reader);

impl<'a> Permit<'a> {
    fn acquire(slots: &'a [Reader]) -> Option<Self> {
        slots
            .iter()
            .find(|slot| {
                slot.busy
                    .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            })
            .map(Self)
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

impl Reader {
    fn dispatch(&self, job: ReadJob) -> std::io::Result<()> {
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        let job = if let Some(current) = sender.as_ref() {
            match current.send(job) {
                Ok(()) => return Ok(()),
                // No worker received this job. Replace the disconnected channel.
                Err(mpsc::SendError(job)) => job,
            }
        } else {
            job
        };
        let (tx, rx) = mpsc::channel::<ReadJob>();
        std::thread::Builder::new()
            .name("Glide controls".into())
            .spawn(move || {
                let mut automation = None;
                job(&mut automation);
                loop {
                    let next = if automation.is_some() {
                        match rx.recv_timeout(Duration::from_secs(30)) {
                            Ok(job) => job,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                automation = None;
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else if let Ok(job) = rx.recv() {
                        job
                    } else {
                        break;
                    };
                    next(&mut automation);
                }
            })?;
        *sender = Some(tx);
        Ok(())
    }
}

// Retain the apartment and read-only client during a burst, never a root,
// control, window handle or observation. Drop the client before CoUninitialize.
struct Automation {
    client: IUIAutomation2,
    _apartment: Apartment,
}

impl Automation {
    fn new() -> Read<Self> {
        // SAFETY: Only a reader thread constructs and uses these interfaces.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let apartment = Apartment;
            let client: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            client.SetConnectionTimeout(500)?;
            client.SetTransactionTimeout(500)?;
            client.SetAutoSetFocus(false)?;
            Ok(Self {
                client,
                _apartment: apartment,
            })
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Constructed once after successful initialization on this thread.
        unsafe { CoUninitialize() }
    }
}

pub(crate) struct View {
    pub(crate) hwnd: HWND,
    pub(crate) pid: u32,
    pub(crate) deadline: Instant,
    pub(crate) client: IUIAutomation2,
    pub(crate) root: Element,
}

pub(crate) fn check(hwnd: HWND, pid: u32, deadline: Instant) -> Read<()> {
    let mut owner = 0;
    // SAFETY: Windows validates the handle and writes only the local process id.
    unsafe {
        require(
            Instant::now() < deadline
                && !hwnd.is_invalid()
                && pid != 0
                && GetForegroundWindow() == hwnd
                && GetWindowThreadProcessId(hwnd, Some(&mut owner)) != 0
                && owner == pid
                && IsWindowVisible(hwnd).as_bool()
                && IsWindowEnabled(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool(),
        )
    }
}

pub(crate) fn observe<T: Send + 'static>(
    window: isize,
    pid: u32,
    timeout: u64,
    read: impl FnOnce(&View) -> Read<T> + Send + 'static,
) -> Result<T, String> {
    static ACTIVE: LazyLock<[Reader; 2]> = LazyLock::new(Default::default);
    let permit =
        Permit::acquire(&*ACTIVE).ok_or("Windows is still reading the previous controls.")?;
    let deadline = Instant::now() + Duration::from_millis(timeout);
    let (tx, rx) = mpsc::sync_channel(1);
    let reader = permit.0;
    reader
        .dispatch(Box::new(move |cached| {
            let result = (|| {
                let hwnd = HWND(window as *mut _);
                check(hwnd, pid, deadline)?;
                if cached.is_none() {
                    *cached = Some(Automation::new()?);
                }
                let client = cached.as_ref().ok_or(E_FAIL)?.client.clone();
                check(hwnd, pid, deadline)?;
                // SAFETY: Resolve the foreground handle anew on this MTA, then
                // verify both the root and foreground identity before reading it.
                let view = unsafe {
                    let root = client.ElementFromHandle(hwnd)?;
                    require(
                        root.CurrentProcessId()? as u32 == pid
                            && root.CurrentNativeWindowHandle()? == hwnd,
                    )?;
                    View {
                        hwnd,
                        pid,
                        deadline,
                        client,
                        root,
                    }
                };
                check(hwnd, pid, deadline)?;
                let value = read(&view)?;
                check(hwnd, pid, deadline)?;
                Ok::<_, windows::core::Error>(value)
            })();
            drop(permit);
            let _ = tx.send(result.ok());
        }))
        .map_err(|_| "Could not start the Windows control reader.")?;
    let value = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| "Windows did not respond in time.")?
        .ok_or("I couldn’t verify a unique match in the active window.")?;
    check(HWND(window as *mut _), pid, deadline).map_err(|_| "The active window changed.")?;
    Ok(value)
}

const PRESSABLE: &[UIA_CONTROLTYPE_ID] = &[
    UIA_ButtonControlTypeId,
    UIA_HyperlinkControlTypeId,
    UIA_MenuItemControlTypeId,
    UIA_SplitButtonControlTypeId,
    UIA_ListItemControlTypeId,
];

pub(crate) fn valid_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 400
        && s.trim() == s
        && s.encode_utf16().count() <= 100
        && !s.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
}

pub(crate) fn direct_control(requested: &str, name: &str) -> bool {
    crate::plan::direct_press(requested) && valid_label(name) && matches_label(requested, name)
}

fn key_hint(suffix: &str) -> bool {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)\A\((?:(?:Ctrl|Shift|Alt|Win)[+-]){1,4}(?:[a-z0-9]|F(?:[1-9]|1[0-9]|2[0-4])|Enter|Space|Tab|Esc|Backspace|Delete|Up|Down|Left|Right)\)\z"
    ).unwrap()
    });
    KEY.is_match(suffix)
}

// Only discard an actual key chord when ranking a visible label. Keep the
// complete UIA name for presentation and verification.
pub(crate) fn without_key_hint(name: &str) -> &str {
    if let Some(at) = name.rfind('(')
        && key_hint(&name[at..])
    {
        return name[..at].trim_end();
    }
    name
}

pub(crate) fn matches_label(requested: &str, name: &str) -> bool {
    name.to_lowercase()
        .strip_prefix(&requested.to_lowercase())
        .is_some_and(|rest| {
            let suffix = rest.trim_start();
            matches!(suffix, "" | "..." | "…") || key_hint(suffix)
        })
}

#[derive(PartialEq, Eq)]
pub(crate) struct Control {
    pub name: String,
    pub bounds: [i32; 4],
    pub id: String,
}

fn resolve(view: &View, label: &str, click: bool, identity: bool) -> Read<Option<Control>> {
    let client = &view.client;
    // SAFETY: All conditions, cache properties and COM interfaces are local to
    // this MTA. Only read a candidate's Name, never its Value or text pattern.
    unsafe {
        let mut roles =
            client.CreatePropertyCondition(UIA_ControlTypePropertyId, &PRESSABLE[0].0.into())?;
        for kind in &PRESSABLE[1..] {
            roles = client.CreateOrCondition(
                &roles,
                &client.CreatePropertyCondition(UIA_ControlTypePropertyId, &kind.0.into())?,
            )?;
        }
        let filter = client.CreateAndConditionFromNativeArray(&[
            Some(roles),
            Some(client.CreatePropertyCondition(UIA_IsControlElementPropertyId, &true.into())?),
            Some(client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?),
            Some(client.CreatePropertyConditionEx(
                UIA_NamePropertyId,
                &label.into(),
                PropertyConditionFlags(
                    PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
                ),
            )?),
        ])?;
        let cache = client.CreateCacheRequest()?;
        for property in [
            UIA_NamePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_ProcessIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_IsControlElementPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsPasswordPropertyId,
        ] {
            cache.AddProperty(property)?;
        }
        if identity {
            cache.AddProperty(UIA_RuntimeIdPropertyId)?;
        }
        if click {
            cache.AddPattern(UIA_InvokePatternId)?;
        }
        let controls = view
            .root
            .FindAllBuildCache(TreeScope_Descendants, &filter, &cache)?;
        let count = controls.Length()?;
        require((0..=128).contains(&count))?;
        let mut class = [0u16; 64];
        let n = GetClassNameW(view.hwnd, &mut class) as usize;
        let framed = class[..n]
            .iter()
            .copied()
            .eq("ApplicationFrameWindow".encode_utf16());
        let mut found = None;
        for i in 0..count {
            let item = controls.GetElement(i)?;
            let name = String::from_utf16(&item.CachedName()?).map_err(|_| E_FAIL)?;
            if !matches_label(label, &name) {
                continue;
            }
            let r = item.CachedBoundingRectangle()?;
            require(
                found.is_none()
                    && valid_label(&name)
                    && r.right > r.left
                    && r.bottom > r.top
                    && (framed || item.CachedProcessId()? as u32 == view.pid)
                    && PRESSABLE.contains(&item.CachedControlType()?)
                    && item.CachedIsControlElement()?.as_bool()
                    && item.CachedIsEnabled()?.as_bool()
                    && !item.CachedIsOffscreen()?.as_bool()
                    && !item.CachedIsPassword()?.as_bool(),
            )?;
            if click {
                let _: IUIAutomationInvokePattern = item.GetCachedPatternAs(UIA_InvokePatternId)?;
            }
            found = Some(Control {
                name,
                bounds: [r.left, r.top, r.right, r.bottom],
                id: if identity {
                    crate::navigation::runtime_id(&item)?
                } else {
                    String::new()
                },
            });
        }
        Ok(found)
    }
}

/// Only a successful search with no matching visible control means absence.
/// Ambiguity or an unreadable control must never count as a transition.
pub(crate) fn observe_control(
    window: isize,
    pid: u32,
    label: &str,
    click: bool,
    timeout: u64,
) -> Result<Option<Control>, String> {
    if !valid_label(label) {
        return Err("Name one visible control.".into());
    }
    let label = label.to_owned();
    observe(window, pid, timeout, move |view| {
        resolve(view, &label, click, true)
    })
}

/// Exact UIA name and [left, top, right, bottom] for the executor's preview.
pub fn find_control(window: isize, pid: u32, label: &str) -> Result<(String, [i32; 4]), String> {
    if !valid_label(label) {
        return Err("Name one visible control.".into());
    }
    let label = label.to_owned();
    observe(window, pid, 1100, move |view| {
        let control = resolve(view, &label, true, false)?.ok_or(E_FAIL)?;
        Ok((control.name, control.bounds))
    })
}

/// Visible [left, top, right, bottom] in virtual desktop coordinates, including negative origins.
pub(crate) fn find(window: isize, pid: u32, label: &str) -> Result<Control, String> {
    if !valid_label(label) {
        return Err("Name one visible control.".into());
    }
    let label = label.to_owned();
    observe(window, pid, 1100, move |view| {
        Ok(resolve(view, &label, false, true)?.ok_or(E_FAIL)?)
    })
}

// Only date controls supply labels. Event buttons contribute geometry, never names,
// values, addresses or descriptions. Missing evidence must not imply a free day.
#[derive(Debug, PartialEq, Eq)]
struct Day {
    index: usize,
    count: usize,
}

pub(crate) fn current_date() -> (u16, u16, u16) {
    date::local()
}

fn locate(
    local: date::Date,
    tomorrow: bool,
    picker: &str,
    command: &str,
    range: &str,
) -> Option<Day> {
    let (index, count) = date::locate(local, tomorrow, picker, command, range)?;
    Some(Day { index, count })
}

fn height(r: RECT) -> i64 {
    i64::from(r.bottom) - i64::from(r.top)
}

fn intersects(a: RECT, b: RECT) -> bool {
    a.top.max(b.top) < a.bottom.min(b.bottom) && a.left.max(b.left) < a.right.min(b.right)
}

#[derive(Default)]
struct Summary {
    previous_right: Option<i32>,
    entries: usize,
    calendars: usize,
}

impl Summary {
    fn add(&mut self, viewport: RECT, column: RECT, blocks: &[RECT]) -> Read<()> {
        require(
            intersects(column, viewport)
                && height(column) >= height(viewport)
                && self.previous_right.is_none_or(|x| column.left >= x)
                && column.left >= viewport.left.saturating_sub(1)
                && column.right <= viewport.right.saturating_add(1),
        )?;
        let visible = RECT {
            left: viewport.left.max(column.left),
            top: viewport.top.max(column.top),
            right: viewport.right.min(column.right),
            bottom: viewport.bottom.min(column.bottom),
        };
        require(blocks.iter().all(|b| intersects(*b, visible)))?;
        self.previous_right = Some(column.right);
        self.calendars += 1;
        self.entries += blocks.len();
        Ok(())
    }

    fn lines(&self, norwegian: bool, tomorrow: bool) -> Read<Vec<String>> {
        require(self.entries > 0)?;
        if norwegian {
            let when = if tomorrow { "I morgen" } else { "I dag" };
            let unit = if self.entries == 1 {
                "tidsblokk"
            } else {
                "tidsblokker"
            };
            let scope = if self.calendars == 1 {
                "én kalender.".into()
            } else {
                format!(
                    "{} kalendere. Samme avtale kan vises flere ganger.",
                    self.calendars
                )
            };
            return Ok(vec![format!(
                "{when} ser jeg {} {unit} i {scope}",
                self.entries
            )]);
        }
        let unit = if self.entries == 1 {
            "timed entry"
        } else {
            "timed entries"
        };
        let scope = if self.calendars == 1 {
            "one calendar.".into()
        } else {
            format!(
                "{} calendars. Entries may repeat across calendars.",
                self.calendars
            )
        };
        let when = if tomorrow { "Tomorrow" } else { "Today" };
        Ok(vec![format!(
            "{when} I can see {} {unit} in {scope}",
            self.entries
        )])
    }
}

fn process(pid: u32) -> Read<(Owned<HANDLE>, String)> {
    // SAFETY: The process handle is query-only. The image buffer is sized in UTF-16 code units.
    unsafe {
        let handle = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
        let mut data = [0u16; 1024];
        let mut n = data.len() as u32;
        QueryFullProcessImageNameW(
            *handle,
            PROCESS_NAME_WIN32,
            PWSTR(data.as_mut_ptr()),
            &mut n,
        )?;
        let image = String::from_utf16(&data[..n as usize]).map_err(|_| E_FAIL)?;
        Ok((handle, image))
    }
}

fn outlook(view: &View) -> Read<Owned<HANDLE>> {
    let (host, path) = process(view.pid)?;
    let mut id = [0u16; 256];
    let mut n = id.len() as u32;
    // SAFETY: The app id includes its terminating NUL. The pinned handle lasts through this read.
    unsafe {
        require(
            path.rsplit('\\')
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case("olk.exe"))
                && GetApplicationUserModelId(*host, &mut n, Some(PWSTR(id.as_mut_ptr())))
                    == ERROR_SUCCESS
                && n > 1
                && id[..n as usize - 1].iter().copied().eq(
                    "Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows"
                        .encode_utf16(),
                )
                && view.root.CurrentClassName()? == "Outlook Host",
        )?;
    }
    Ok(host)
}

fn sole(list: IUIAutomationElementArray) -> Read<Element> {
    // SAFETY: The only requested index is within the checked count.
    unsafe {
        require(list.Length()? == 1)?;
        list.GetElement(0)
    }
}

fn ancestor(
    walker: &IUIAutomationTreeWalker,
    element: &Element,
    pid: i32,
    id: &str,
) -> Read<Element> {
    let mut parent = element.clone();
    // SAFETY: The raw walker and its returned elements remain in the same apartment.
    unsafe {
        for _ in 0..12 {
            parent = walker.GetParentElement(&parent)?;
            require(parent.CurrentProcessId()? == pid)?;
            if parent.CurrentAutomationId()? == id {
                return Ok(parent);
            }
        }
    }
    Err(E_FAIL.into())
}

fn count(view: &View, scroll: &Element, pid: i32, viewport: RECT, day: Day) -> Read<Summary> {
    require(height(viewport) > 0 && viewport.right > viewport.left)?;
    let a = &view.client;
    let mut summary = Summary::default();
    // SAFETY: UIA queries return COM-owned elements on this thread. Read process
    // and geometry in one round trip per column, never event labels or contents.
    unsafe {
        let walker = a.RawViewWalker()?;
        let raw = a.RawViewCondition()?;
        let layout = a.CreateCacheRequest()?;
        layout.SetTreeFilter(&raw)?;
        layout.AddProperty(UIA_ProcessIdPropertyId)?;
        layout.AddProperty(UIA_BoundingRectanglePropertyId)?;
        let visible = a.CreateAndCondition(
            &a.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_ButtonControlTypeId.0.into(),
            )?,
            &a.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
        )?;
        let calendars = scroll.FindAll(TreeScope_Children, &raw)?;
        let total = calendars.Length()?;
        require((1..=12).contains(&total))?;
        for idx in 0..total {
            check(view.hwnd, view.pid, view.deadline)?;
            let calendar = calendars.GetElement(idx)?;
            require(calendar.CurrentProcessId()? == pid)?;
            let body = sole(calendar.FindAll(TreeScope_Children, &raw)?)?;
            require(body.CurrentProcessId()? == pid)?;
            let children = body.FindAllBuildCache(TreeScope_Children, &raw, &layout)?;
            let size = children.Length()?;
            require((1..=48).contains(&size))?;
            let mut slots = Vec::new();
            for i in 0..size {
                let slot = children.GetElement(i)?;
                let rect = slot.CachedBoundingRectangle()?;
                if height(rect) >= height(viewport) {
                    require(slot.CachedProcessId()? == pid && rect.left < rect.right)?;
                    slots.push((slot, rect));
                }
            }
            require(
                slots.len() == day.count
                    && slots
                        .windows(2)
                        .all(|pair| pair[0].1.right <= pair[1].1.left.saturating_add(1)),
            )?;
            let (column, bounds) = &slots[day.index];
            if !intersects(*bounds, viewport) {
                continue;
            }
            let inside = walker.GetFirstChildElement(column)?;
            let content = walker.GetFirstChildElement(&inside)?;
            require(
                inside.CurrentProcessId()? == pid
                    && content.CurrentProcessId()? == pid
                    && content
                        .CurrentClassName()?
                        .to_string()
                        .split_whitespace()
                        .any(|c| c == "templateColumnContent"),
            )?;
            let elements = content.FindAllBuildCache(TreeScope_Descendants, &visible, &layout)?;
            let n = elements.Length()?;
            require((0..=128).contains(&n))?;
            let mut blocks = Vec::new();
            for i in 0..n {
                check(view.hwnd, view.pid, view.deadline)?;
                let block = elements.GetElement(i)?;
                let parent = walker.GetParentElement(&block)?;
                require(
                    block.CachedProcessId()? == pid
                        && parent.CurrentProcessId()? == pid
                        && parent
                            .CurrentClassName()?
                            .to_string()
                            .split_whitespace()
                            .any(|c| c == "calendar-SelectionStyles-resizeBoxParent"),
                )?;
                blocks.push(block.CachedBoundingRectangle()?);
            }
            require(column.CurrentBoundingRectangle()? == *bounds)?;
            summary.add(viewport, *bounds, &blocks)?;
        }
    }
    Ok(summary)
}

fn agenda(view: &View, tomorrow: bool) -> Read<Vec<String>> {
    let _host = outlook(view)?;
    let a = &view.client;
    let date = current_date();
    // SAFETY: Read metadata only from the pinned Outlook host. Require the same
    // calendar module, renderer, visible date range and toggle on both sides of the count.
    unsafe {
        let role = |kind: UIA_CONTROLTYPE_ID| {
            a.CreatePropertyCondition(UIA_ControlTypePropertyId, &kind.0.into())
        };
        let buttons = role(UIA_ButtonControlTypeId)?;
        let calendar = sole(view.root.FindAll(
            TreeScope_Descendants,
            &a.CreateAndCondition(
                &buttons,
                &a.CreatePropertyCondition(
                    UIA_AutomationIdPropertyId,
                    &"8cbeb86f-83e1-43b5-aaba-cd3514322f0b".into(),
                )?,
            )?,
        )?)?;
        let pid = calendar.CurrentProcessId()?;
        require(
            pid > 0
                && pid as u32 != view.pid
                && calendar.CurrentFrameworkId()? == "Chrome"
                && !calendar.CurrentIsOffscreen()?.as_bool(),
        )?;
        let (_renderer, path) = process(pid as u32)?;
        static WEBVIEW: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)\A[a-z]:\\Program Files(?: \(x86\))?\\Microsoft\\EdgeWebView\\Application\\[0-9]+(?:\.[0-9]+){3}\\msedgewebview2\.exe\z"
        ).unwrap()
        });
        require(WEBVIEW.is_match(&path))?;
        let toggle: IUIAutomationTogglePattern =
            calendar.GetCurrentPatternAs(UIA_TogglePatternId)?;
        require(toggle.CurrentToggleState()? == ToggleState_On)?;
        check(view.hwnd, view.pid, view.deadline)?;
        let grid = sole(
            view.root
                .FindAll(TreeScope_Descendants, &role(UIA_DataGridControlTypeId)?)?,
        )?;
        let bars = view
            .root
            .FindAll(TreeScope_Descendants, &role(UIA_ToolBarControlTypeId)?)?;
        let n = bars.Length()?;
        require((1..=24).contains(&n))?;
        let mut bar = None;
        for i in 0..n {
            let item = bars.GetElement(i)?;
            if item
                .CurrentClassName()?
                .to_string()
                .starts_with("fui-Toolbar ")
            {
                require(bar.is_none())?;
                bar = Some(item);
            }
        }
        let toolbar = bar.ok_or(E_FAIL)?;
        require(
            grid.CurrentProcessId()? == pid
                && toolbar.CurrentProcessId()? == pid
                && grid
                    .CurrentClassName()?
                    .to_string()
                    .starts_with("fui-CalendarDayGrid__table ")
                && !grid.CurrentIsOffscreen()?.as_bool()
                && !toolbar.CurrentIsOffscreen()?.as_bool(),
        )?;
        let walker = a.RawViewWalker()?;
        let pane = ancestor(&walker, &grid, pid, "leftPaneScrollContainer")?;
        let module = ancestor(&walker, &pane, pid, "MainModule")?;
        require(
            a.CompareElements(&module, &ancestor(&walker, &toolbar, pid, "MainModule")?)?
                .as_bool(),
        )?;
        let nav = toolbar.FindAll(TreeScope_Children, &buttons)?;
        require(nav.Length()? == 4)?;
        let first = nav.GetElement(0)?;
        let last = nav.GetElement(3)?;
        require(
            first.CurrentProcessId()? == pid
                && last.CurrentProcessId()? == pid
                && !first.CurrentIsOffscreen()?.as_bool()
                && !last.CurrentIsOffscreen()?.as_bool(),
        )?;
        let today = first.CurrentName()?;
        let command = today.to_string();
        let norwegian = command.starts_with("Gå til i dag ");
        require(norwegian || command.starts_with("Go to today "))?;
        let picker = grid.CurrentName()?;
        let range = last.CurrentName()?;
        // The selected date, OS clock and toolbar span must all agree.
        let day = locate(
            date,
            tomorrow,
            &picker.to_string(),
            &command,
            &range.to_string(),
        )
        .ok_or(E_FAIL)?;
        let parent = walker.GetParentElement(&toolbar)?;
        require(parent.CurrentProcessId()? == pid)?;
        let scroll = sole(parent.FindAll(
            TreeScope_Descendants,
            &a.CreateAndCondition(
                &role(UIA_GroupControlTypeId)?,
                &a.CreatePropertyCondition(UIA_IsScrollPatternAvailablePropertyId, &true.into())?,
            )?,
        )?)?;
        require(scroll.CurrentProcessId()? == pid && !scroll.CurrentIsOffscreen()?.as_bool())?;
        let viewport = scroll.CurrentBoundingRectangle()?;
        let summary = count(view, &scroll, pid, viewport, day)?;
        require(
            grid.CurrentName()? == picker
                && first.CurrentName()? == today
                && last.CurrentName()? == range
                && current_date() == date
                && scroll.CurrentBoundingRectangle()? == viewport
                && toggle.CurrentToggleState()? == ToggleState_On,
        )?;
        summary.lines(norwegian, tomorrow)
    }
}

pub fn read_agenda(window: isize, pid: u32) -> Result<Vec<String>, String> {
    observe(window, pid, 1000, |view| agenda(view, false))
}

pub fn read_tomorrow(window: isize, pid: u32) -> Result<Vec<String>, String> {
    observe(window, pid, 1000, |view| agenda(view, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_navigation_allows_only_a_matching_label_with_a_shortcut_or_ellipsis() {
        for found in ["Search (Ctrl+F)", "SEARCH…", "Search...", "Search"] {
            assert!(direct_control("Search", found));
        }
        assert!(direct_control("Søk", "Søk (Ctrl+Shift+F)"));
        for other in [
            "Search and delete",
            "Search (all accounts)",
            "Search (Ctrl+F) Save",
            "Settings",
            "Search\n",
        ] {
            assert!(!direct_control("Search", other));
        }
        assert!(!direct_control("Send", "Send (Ctrl+Enter)"));
    }

    #[test]
    fn only_a_plain_label_and_an_actual_shortcut_hint_match() {
        for name in [
            "Send",
            "Send (Ctrl-Enter)",
            "SEND...",
            "send…",
            "Send (Ctrl+Shift+S)",
        ] {
            assert!(matches_label("send", name));
        }
        for name in [
            "Send feedback",
            "Send (to everyone)",
            "Send - Delete",
            "Resend",
            "Sender",
        ] {
            assert!(!matches_label("send", name));
        }
        assert!(matches_label("søk", "SØK…"));
        for name in ["", " x", "x ", "x\nx", "a\u{202e}b", &"😀".repeat(51)] {
            assert!(!valid_label(name));
        }
    }

    #[test]
    fn reads_reuse_an_apartment_without_retaining_a_window() {
        let reader = Reader::default();
        let mut first = None;
        for i in 0..2 {
            let (tx, rx) = mpsc::sync_channel(1);
            reader
                .dispatch(Box::new(move |state| {
                    assert_eq!(state.is_some(), i > 0);
                    if state.is_none() {
                        *state = Some(Automation::new().unwrap());
                    }
                    tx.send(std::thread::current().id()).unwrap();
                }))
                .unwrap();
            let id = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(first.get_or_insert(id), &id);
        }
    }

    #[test]
    fn no_third_reader_until_an_existing_reader_returns() {
        let slots: [Reader; 2] = Default::default();
        let a = Permit::acquire(&slots).unwrap();
        let _b = Permit::acquire(&slots).unwrap();
        assert!(Permit::acquire(&slots).is_none());
        drop(a);
        assert!(Permit::acquire(&slots).is_some());
    }

    #[test]
    fn all_date_evidence_must_agree_with_today() {
        let date = (2026, 12, 17);
        let picker =
            "2026 December, Selected date December 17, 2026, Today's date December 17, 2026";
        let today = "Go to today December 17, 2026";
        let range = "2026, December 14–18, Jump to a specific date or date range.";
        assert_eq!(
            locate(date, false, picker, today, range),
            Some(Day { index: 3, count: 5 })
        );
        assert_eq!(
            locate(date, false, picker, today, &range.replace("14–18", "17")),
            Some(Day { index: 0, count: 1 })
        );
        assert!(locate((2026, 12, 18), false, picker, today, range).is_none());
        assert!(locate(date, false, &picker.replacen("17", "16", 1), today, range).is_none());
        assert!(locate(date, false, picker, &today.replace("17", "16"), range).is_none());
        for bad in [
            "11–22", "18–19", "17–16", "17–32", "0–17", "–17", "17,18", "17-18",
        ] {
            assert!(locate(date, false, picker, today, &range.replace("14–18", bad)).is_none());
        }
    }

    #[test]
    fn norwegian_date_range_requires_the_month_and_both_dates_to_match() {
        let date = (2026, 12, 17);
        let picker = "desember 2026, Valgt dato 17. desember 2026, Dagens dato 17. desember 2026";
        let today = "Gå til i dag 17. desember 2026";
        let range = "2026, 14.–18. desember, Gå til en bestemt dato eller et datointervall.";
        assert_eq!(
            locate(date, false, picker, today, range),
            Some(Day { index: 3, count: 5 })
        );
        assert!(
            locate(
                date,
                false,
                picker,
                today,
                &range.replace("desember", "oktober")
            )
            .is_none()
        );
        assert!(locate(date, false, picker, &today.replace("17.", "16."), range).is_none());
        assert!(locate(date, false, &picker.replacen("17.", "16.", 1), today, range).is_none());
    }

    #[test]
    fn never_interpret_occlusion_or_no_blocks_as_a_free_day() {
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let viewport = rect(20, 30, 320, 150);
        let column = rect(30, -60, 110, 340);
        let mut summary = Summary::default();
        assert!(summary.lines(false, false).is_err());
        assert!(
            summary
                .add(viewport, column, &[rect(40, -30, 70, -20)])
                .is_err()
        );
        assert!(
            summary
                .add(viewport, rect(300, -60, 380, 340), &[])
                .is_err()
        );
        summary
            .add(
                viewport,
                column,
                &[rect(40, 20, 70, 40), rect(40, 75, 70, 125)],
            )
            .unwrap();
        assert!(summary.add(viewport, column, &[]).is_err());
        summary
            .add(viewport, rect(125, -60, 205, 340), &[])
            .unwrap();
        assert_eq!(
            summary.lines(false, false).unwrap(),
            [
                "Today I can see 2 timed entries in 2 calendars. Entries may repeat across calendars."
            ]
        );
        assert_eq!(
            summary.lines(true, false).unwrap(),
            ["I dag ser jeg 2 tidsblokker i 2 kalendere. Samme avtale kan vises flere ganger."]
        );
        assert!(summary.lines(true, true).unwrap()[0].starts_with("I morgen "));
        assert!(summary.lines(false, true).unwrap()[0].starts_with("Tomorrow "));
    }
}
