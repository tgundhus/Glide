use super::{Apartment, App, Catalog, OUTLOOK, Source, TEAMS};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use windows::Win32::{
    Foundation::{HANDLE, HWND, LPARAM, PROPERTYKEY},
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    Storage::Packaging::Appx::{GetApplicationUserModelId, GetPackageFamilyName},
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW},
        Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
    UI::{
        Accessibility::*,
        Input::KeyboardAndMouse::IsWindowEnabled,
        Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow},
        WindowsAndMessaging::{
            EnumWindows, FindWindowExW, GA_ROOTOWNER, GetAncestor, GetClassNameW,
            GetForegroundWindow, GetWindowInfo, GetWindowThreadProcessId, IsIconic,
            IsWindowVisible, WINDOWINFO, WS_CHILD, WS_EX_TOOLWINDOW,
        },
    },
};
use windows::core::{BOOL, BSTR, GUID, Owned, PCWSTR, PWSTR, w};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub window: isize,
    pub pid: u32,
    pub process: String,
}

fn owner(window: HWND) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: The HWND is checked by Windows. The PID points to local storage.
    let tid = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    (tid != 0 && pid != 0).then_some(pid)
}

pub(crate) fn image(pid: u32) -> Option<(Owned<HANDLE>, String)> {
    let mut buffer = [0u16; 4096];
    let mut length = buffer.len() as u32;
    // SAFETY: The newly acquired query-only handle is owned here. The path fits
    // the supplied UTF-16 capacity or the query fails.
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
        .ok()?;
        Some((
            process,
            String::from_utf16(&buffer[..length as usize]).ok()?,
        ))
    }
}

fn target(window: HWND, pid: u32, path: &str) -> Option<Target> {
    let process = Path::new(path).file_stem()?.to_str()?.to_lowercase();
    (owner(window)? == pid).then_some(Target {
        window: window.0 as isize,
        pid,
        process,
    })
}

pub fn foreground() -> Option<Target> {
    // SAFETY: GetForegroundWindow returns an opaque borrowed handle.
    let window = unsafe { GetForegroundWindow() };
    let pid = owner(window)?;
    let (_pin, path) = image(pid)?;
    let current = target(window, pid, &path)?;
    // SAFETY: Do not attribute an observation to the next foreground window.
    (unsafe { GetForegroundWindow() } == window).then_some(current)
}

pub(crate) fn class(window: HWND) -> Option<String> {
    let mut name = [0u16; 256];
    // SAFETY: The projected slice carries its own length.
    let n = unsafe { GetClassNameW(window, &mut name) };
    (n > 0)
        .then(|| String::from_utf16(&name[..n as usize]).ok())
        .flatten()
}

fn shortcut_class(process: &str) -> Option<&'static str> {
    match process {
        "firefox" => Some("MozillaWindowClass"),
        "msedge" | "chrome" | "brave" | "opera" | "vivaldi" | "arc" => Some("Chrome_WidgetWin_1"),
        _ => None,
    }
}

pub fn browser(target: &Target) -> bool {
    let window = HWND(target.window as _);
    let Some(expected) = shortcut_class(&target.process) else {
        return false;
    };
    class(window).as_deref() == Some(expected)
        && eligible(window, false)
        && foreground().as_ref() == Some(target)
}

pub(crate) fn eligible(window: HWND, minimized: bool) -> bool {
    let mut info = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    let mut cloaked = 0u32;
    // SAFETY: Windows validates the handle. Outputs have the declared sizes.
    unsafe {
        IsWindowVisible(window).as_bool()
            && IsWindowEnabled(window).as_bool()
            && IsIconic(window).as_bool() == minimized
            && GetAncestor(window, GA_ROOTOWNER) == window
            && GetWindowInfo(window, &mut info).is_ok()
            && !info.dwStyle.contains(WS_CHILD)
            && !info.dwExStyle.contains(WS_EX_TOOLWINDOW)
            && DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4).is_ok()
            && cloaked == 0
    }
}

fn package(handle: HANDLE, app: bool) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut len = buffer.len() as u32;
    let out = Some(PWSTR(buffer.as_mut_ptr()));
    // SAFETY: The caller pins the process. The length includes the trailing NUL.
    unsafe {
        if app {
            GetApplicationUserModelId(handle, &mut len, out)
        } else {
            GetPackageFamilyName(handle, &mut len, out)
        }
    }
    .ok()
    .ok()?;
    String::from_utf16(buffer.get(..len as usize)?.strip_suffix(&[0])?).ok()
}

fn system_path(name: &str, windows: bool) -> String {
    let mut folder = [0u16; 1024];
    // SAFETY: The return value is checked before reading from the buffer.
    let n = unsafe {
        if windows {
            GetSystemWindowsDirectoryW(Some(&mut folder))
        } else {
            GetSystemDirectoryW(Some(&mut folder))
        }
    } as usize;
    if n == 0 || n >= folder.len() {
        return String::new();
    }
    format!(r"{}\{name}", String::from_utf16_lossy(&folder[..n]))
}

static EXPLORER: LazyLock<String> = LazyLock::new(|| system_path("explorer.exe", true));
static NOTEPAD: LazyLock<String> = LazyLock::new(|| system_path("notepad.exe", false));
static CALC: LazyLock<String> = LazyLock::new(|| system_path("calc.exe", false));
static FRAME: LazyLock<String> = LazyLock::new(|| system_path("ApplicationFrameHost.exe", false));

fn frame_id(window: HWND) -> Option<String> {
    const ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
        pid: 5,
    };
    let _apartment = Apartment::enter()?;
    // SAFETY: Only the app identity of a verified system frame is queried.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(window).ok()?;
        BSTR::try_from(&store.GetValue(&ID).ok()?)
            .ok()
            .map(|id| id.to_string())
    }
}

fn child_window(parent: HWND, kind: PCWSTR) -> Option<HWND> {
    // SAFETY: The only callers supply static, terminated class names.
    unsafe {
        let child = FindWindowExW(Some(parent), None, kind, PCWSTR::null()).ok()?;
        (IsWindowVisible(child).as_bool()
            && FindWindowExW(Some(parent), Some(child), kind, PCWSTR::null()).is_err())
        .then_some(child)
    }
}

fn calculator(window: HWND, minimized: bool) -> Option<bool> {
    const FAMILY: &str = "Microsoft.WindowsCalculator_8wekyb3d8bbwe";
    if minimized {
        return Some(frame_id(window)?.split_once('!')?.0 == FAMILY);
    }
    let child = child_window(window, w!("Windows.UI.Core.CoreWindow"))?;
    let pid = owner(child)?;
    let (handle, path) = image(pid)?;
    Some(package(*handle, false)? == FAMILY && is_calculator(&path) && owner(child)? == pid)
}

fn is_calculator(path: &str) -> bool {
    let file = path.rsplit('\\').next().unwrap_or_default();
    file.eq_ignore_ascii_case("CalculatorApp.exe") || file.eq_ignore_ascii_case("Calculator.exe")
}

impl App {
    // This only rules out impossible plans. The live window and the executor
    // independently check the actual process and window class at dispatch.
    pub(crate) fn supports_browser_shortcuts(&self) -> bool {
        let file = match &self.source {
            Source::Builtin(_) => return false,
            Source::Favorite(path) => path,
            Source::Installed(entry) if entry.package.is_empty() => &entry.target,
            // Packaged entries have no executable path in the Start index.
            Source::Installed(_) => {
                let name = self.name.to_ascii_lowercase();
                return matches!(
                    name.as_str(),
                    "microsoft edge" | "google chrome" | "mozilla firefox"
                ) || shortcut_class(&name).is_some();
            }
        };
        Path::new(file)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| shortcut_class(&stem.to_ascii_lowercase()).is_some())
    }

    fn inspect(&self, window: HWND, minimized: bool) -> Option<Target> {
        if !eligible(window, minimized) {
            return None;
        }
        let pid = owner(window)?;
        if pid == std::process::id() {
            return None;
        }
        let (pin, path) = image(pid)?;
        let class = class(window)?;
        let frame = class == "ApplicationFrameWindow" && path.eq_ignore_ascii_case(&FRAME);
        let matches = match &self.source {
            Source::Builtin("file explorer") => {
                matches!(class.as_str(), "CabinetWClass" | "ExploreWClass")
                    && path.eq_ignore_ascii_case(&EXPLORER)
            }
            Source::Builtin("calculator") if frame => calculator(window, minimized)?,
            Source::Builtin("calculator") => {
                path.eq_ignore_ascii_case(&CALC)
                    || (is_calculator(&path)
                        && package(*pin, false)? == "Microsoft.WindowsCalculator_8wekyb3d8bbwe")
            }
            Source::Builtin("notepad") => {
                path.eq_ignore_ascii_case(&NOTEPAD)
                    || (path.to_ascii_lowercase().ends_with(r"\notepad.exe")
                        && package(*pin, false)? == "Microsoft.WindowsNotepad_8wekyb3d8bbwe")
            }
            Source::Builtin(_) => false,
            Source::Favorite(expected) => path.eq_ignore_ascii_case(expected),
            Source::Installed(e) if e.package.is_empty() => path.eq_ignore_ascii_case(&e.target),
            Source::Installed(e) if frame && !matches!(e.id.as_str(), TEAMS | OUTLOOK) => {
                frame_id(window)? == e.id
            }
            Source::Installed(e) => {
                let file = path.rsplit('\\').next()?;
                if package(*pin, false)? != e.package || package(*pin, true)? != e.id {
                    return None;
                }
                match e.id.as_str() {
                    OUTLOOK => {
                        class == "Outlook Host"
                            && file.eq_ignore_ascii_case("olk.exe")
                            && outlook_rail(window, pid, minimized)
                    }
                    TEAMS => file.eq_ignore_ascii_case("ms-teams.exe"),
                    _ => true,
                }
            }
        };
        if !matches {
            return None;
        }
        target(window, pid, &path)
    }

    pub fn matches(&self, target: &Target) -> bool {
        let window = HWND(target.window as _);
        // SAFETY: Require the target to retain focus throughout observation.
        unsafe {
            GetForegroundWindow() == window
                && self.inspect(window, false).as_ref() == Some(target)
                && GetForegroundWindow() == window
        }
    }
}

// The opt-in history observer sees an immutable copy of Start display names
// and their exact image/app IDs. Duplicate targets never become hints.
#[derive(Default)]
pub(crate) struct MemoryIndex {
    entries: std::collections::HashMap<String, Option<Arc<str>>>,
    labels: std::collections::HashSet<Arc<str>>,
}

impl MemoryIndex {
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.labels.contains(name)
    }

    pub(crate) fn restricted(name: &str) -> bool {
        super::items::restricted(name)
    }

    pub(crate) fn display_name(&self, target: &Target) -> Option<String> {
        if target.pid == std::process::id()
            || foreground().as_ref() != Some(target)
            || !eligible(HWND(target.window as _), false)
        {
            return None;
        }
        let (handle, path) = image(target.pid)?;
        let mut family = [0u16; 128];
        let mut n = family.len() as u32;
        // SAFETY: handle pins the foreground process. n is a count of UTF-16 units.
        let status =
            unsafe { GetPackageFamilyName(*handle, &mut n, Some(PWSTR(family.as_mut_ptr()))) };
        let key = match status.0 {
            15700 => path.to_lowercase(), // APPMODEL_ERROR_NO_PACKAGE
            0 => {
                let family =
                    String::from_utf16(family.get(..n as usize)?.strip_suffix(&[0])?).ok()?;
                let id = package(*handle, true)?;
                if id.split_once('!')?.0 != family {
                    return None;
                }
                id
            }
            _ => return None,
        };
        let label = self.entries.get(&key)?.as_ref()?;
        (foreground().as_ref() == Some(target)).then(|| label.to_string())
    }
}

impl Catalog {
    pub(crate) fn memory_index(&self) -> MemoryIndex {
        let mut index = MemoryIndex::default();
        for app in self.apps.values() {
            let key = if app.package.is_empty() {
                app.target.to_lowercase()
            } else {
                app.id.clone()
            };
            index
                .entries
                .entry(key)
                .and_modify(|name| *name = None)
                .or_insert_with(|| Some(Arc::from(app.name.as_str())));
        }
        // Build once after rejecting shared targets. The speech decoder
        // checks up to 128 history entries during each utterance.
        index
            .labels
            .extend(index.entries.values().flatten().cloned());
        index
    }

    pub fn running(&self, app: &App) -> Option<Target> {
        self.locate(app, false)
    }

    // Only a single newly visible candidate may be brought forward after launch.
    pub fn unique_visible(&self, app: &App) -> Option<Target> {
        self.locate(app, true)
    }

    fn windows() -> Option<Vec<HWND>> {
        unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
            // SAFETY: EnumWindows calls synchronously with this exact caller-owned vector.
            unsafe { (&mut *(data.0 as *mut Vec<HWND>)).push(window) };
            BOOL(1)
        }
        let mut windows: Vec<HWND> = Vec::new();
        // SAFETY: The vector outlives all callbacks and is never aliased by another thread.
        unsafe {
            EnumWindows(Some(collect), LPARAM((&raw mut windows) as isize)).ok()?;
        }
        Some(windows)
    }

    // A chat named without an account cannot inherit the first workspace in Z order.
    pub(crate) fn unique_running(&self, app: &App) -> Result<Option<Target>, String> {
        let windows = Self::windows().ok_or("Couldn’t check the open chat windows.")?;
        let mut candidates = windows.into_iter().filter_map(|window| {
            app.inspect(window, false)
                .or_else(|| app.inspect(window, true))
        });
        let first = candidates.next();
        if candidates.next().is_some() {
            return Err(format!(
                "Switch to the {} window you want to use.",
                app.name
            ));
        }
        Ok(first)
    }

    fn locate(&self, app: &App, unique_visible: bool) -> Option<Target> {
        let windows = Self::windows()?;
        if unique_visible {
            let mut matches = windows.into_iter().filter_map(|w| app.inspect(w, false));
            let candidate = matches.next()?;
            return matches.next().is_none().then_some(candidate);
        }
        // EnumWindows supplies Z-order. Prefer a visible window, then a minimized one.
        for minimized in [false, true] {
            for &window in &windows {
                if let Some(target) = app.inspect(window, minimized) {
                    return Some(target);
                }
            }
        }
        None
    }
}

// Pop-outs belong to the same package and process as Outlook's main window.
// Match only the renderer and direct app-rail ancestry, never mail or titles.
fn outlook_rail(window: HWND, pid: u32, minimized: bool) -> bool {
    let inspect = || -> Option<bool> {
        let widget = child_window(window, w!("Chrome_WidgetWin_0"))?;
        let edge = child_window(widget, w!("Chrome_WidgetWin_1"))?;
        let render = child_window(edge, w!("Chrome_RenderWidgetHostHWND"))?;
        let renderer = owner(render)?;
        if owner(widget)? != pid || renderer == pid || owner(edge)? != renderer {
            return None;
        }
        let _apartment = Apartment::enter()?;
        // SAFETY: The automation client and all elements live only on this thread.
        // Queries are bounded to direct children in the validated renderer.
        unsafe {
            let client: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            client.SetConnectionTimeout(500).ok()?;
            client.SetTransactionTimeout(500).ok()?;
            client.SetAutoSetFocus(false).ok()?;
            let mut element = client.ElementFromHandle(render).ok()?;
            if element.CurrentProcessId().ok()? as u32 != renderer
                || element.CurrentNativeWindowHandle().ok()? != render
            {
                return None;
            }
            for (role, key) in [
                (UIA_PaneControlTypeId, None),
                (
                    UIA_GroupControlTypeId,
                    Some((UIA_AutomationIdPropertyId, "app")),
                ),
                (
                    UIA_GroupControlTypeId,
                    Some((UIA_NamePropertyId, "left-rail-appbar")),
                ),
            ] {
                let mut condition = client
                    .CreatePropertyCondition(UIA_ControlTypePropertyId, &role.0.into())
                    .ok()?;
                if let Some((prop, value)) = key {
                    let second = client.CreatePropertyCondition(prop, &value.into()).ok()?;
                    condition = client.CreateAndCondition(&condition, &second).ok()?;
                }
                let matches = element.FindAll(TreeScope_Children, &condition).ok()?;
                if matches.Length().ok()? != 1 {
                    return None;
                }
                element = matches.GetElement(0).ok()?;
                if element.CurrentProcessId().ok()? as u32 != renderer {
                    return None;
                }
            }
            // A minimized main window may still expose its offscreen rail.
            // App::matches requires it to be onscreen after restoration.
            Some(
                (minimized || !element.CurrentIsOffscreen().ok()?.as_bool())
                    && owner(render)? == renderer,
            )
        }
    };
    inspect() == Some(true)
}
