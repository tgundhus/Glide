//! The consent prompt and the recording stop control have no dependency on the command bar.
use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::ShellExecuteW,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

const CLASS: PCWSTR = w!("Glide.Native.Meeting");
const CANCEL: usize = 2;
const RECORD: usize = 101;
const NAMES: usize = 102;
const STOP: usize = 103;
const LIGHT: usize = 104;
const OPEN_FOLDER: usize = 105;
const BG: u32 = 0x282524;
const TEXT: u32 = 0xfaf9f8;
const RED: u32 = 0x8585ff;
const LIMIT: Duration = Duration::from_secs(60);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn draw_button(item: &DRAWITEMSTRUCT) {
    let dc = item.hDC;
    let mut area = item.rcItem;
    let active = item.itemState & (ODS_HOTLIGHT | ODS_SELECTED | ODS_FOCUS) != 0;
    let (fill, text) = match item.CtlID as usize {
        STOP => (if active { 0x524367 } else { 0x3c3243 }, RED),
        RECORD | OPEN_FOLDER => (if active { 0xea9254 } else { 0xce6c3d }, TEXT),
        _ => (if active { 0x524e4c } else { 0x403d3b }, TEXT),
    };
    // SAFETY: The parent owns this control and Windows loans the DC for this callback.
    // Restore its stock objects and font before returning.
    unsafe {
        let saved = SaveDC(dc);
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(dc, BG);
        FillRect(dc, &area, brush);
        SelectObject(dc, brush);
        SelectObject(dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(dc, fill);
        let radius = (area.bottom - area.top) / 2;
        RoundRect(
            dc,
            area.left,
            area.top,
            area.right,
            area.bottom,
            radius,
            radius,
        );
        let mut label = [0u16; 96];
        let length = GetWindowTextW(item.hwndItem, label.as_mut_ptr(), label.len() as i32);
        SelectObject(dc, SendMessageW(item.hwndItem, WM_GETFONT, 0, 0) as HFONT);
        SetTextColor(dc, text);
        SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(
            dc,
            label.as_ptr(),
            length,
            &mut area,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
        if item.itemState & ODS_FOCUS != 0 {
            DrawFocusRect(dc, &area);
        }
        RestoreDC(dc, saved);
    }
}

unsafe extern "system" fn events(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: All controls belong to this UI thread. The only borrowed pointer is
    // Windows' synchronous WM_DRAWITEM payload. User data stores an integer, never a pointer.
    unsafe {
        match msg {
            WM_COMMAND
                if wp >> 16 == BN_CLICKED as usize
                    && lp != 0
                    && matches!(wp, CANCEL | RECORD | NAMES | STOP | OPEN_FOLDER)
                    && GetDlgItem(hwnd, wp as i32) == lp as HWND =>
            {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, wp as isize);
            }
            WM_CLOSE | WM_ENDSESSION => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, CANCEL as isize);
            }
            WM_DRAWITEM if lp != 0 => {
                draw_button(&*(lp as *const DRAWITEMSTRUCT));
                return 1;
            }
            WM_CTLCOLORSTATIC => {
                let dc = wp as HDC;
                SetTextColor(
                    dc,
                    if GetDlgCtrlID(lp as HWND) == LIGHT as i32 {
                        RED
                    } else {
                        TEXT
                    },
                );
                SetBkColor(dc, BG);
                SetDCBrushColor(dc, BG);
                return GetStockObject(DC_BRUSH) as isize;
            }
            WM_ERASEBKGND => {
                let mut area = RECT::default();
                GetClientRect(hwnd, &mut area);
                SetDCBrushColor(wp as HDC, BG);
                FillRect(wp as HDC, &area, GetStockObject(DC_BRUSH));
                return 1;
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    0
}

enum View {
    Consent,
    Recording,
    Progress,
    Finished,
}

impl View {
    // Reserve the upper-right strip for the active call. A prior transcript
    // must never cover Stop and trip the two-second visibility watchdog.
    fn top(&self) -> i32 {
        match self {
            Self::Recording => 16,
            Self::Progress => 72,
            Self::Finished => 128,
            Self::Consent => 0,
        }
    }
}

struct Panel {
    hwnd: HWND,
    font: HFONT,
    dpi: i32,
}

impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: Children stop using the font when their parent is destroyed.
        unsafe {
            DestroyWindow(self.hwnd);
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
        }
    }
}

impl Panel {
    fn new(view: View) -> Option<Self> {
        Self::at(view, None)
    }

    fn at(view: View, anchor: Option<isize>) -> Option<Self> {
        let passive = !matches!(view, View::Consent);
        // SAFETY: Only static class data and terminated strings are passed to Windows.
        // The new popup has no owner so hiding the bar cannot hide the stop control.
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(events),
                hInstance: instance,
                lpszClassName: CLASS,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                style: CS_DROPSHADOW,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return None;
            }
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let window = match anchor {
                Some(call) => call as HWND,
                None => GetForegroundWindow(),
            };
            if GetMonitorInfoW(
                MonitorFromWindow(window, MONITOR_DEFAULTTOPRIMARY),
                &mut monitor,
            ) == 0
            {
                return None;
            }
            let bounds = monitor.rcWork;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | if passive { WS_EX_NOACTIVATE } else { 0 },
                CLASS,
                w!("Glide Meeting Assistant"),
                WS_POPUP | WS_CLIPCHILDREN,
                bounds.left,
                bounds.top,
                1,
                1,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let dpi = GetDpiForWindow(hwnd).clamp(96, 768) as i32;
            let mut panel = Self {
                hwnd,
                font: null_mut(),
                dpi,
            };
            let (width, height) = match view {
                View::Consent => (panel.px(436), panel.px(206)),
                View::Recording | View::Progress => (panel.px(292), panel.px(48)),
                View::Finished => (panel.px(400), panel.px(154)),
            };
            let (left, top) = if passive {
                (
                    bounds.right - width - panel.px(16),
                    bounds.top + panel.px(view.top()),
                )
            } else {
                (
                    (bounds.left + bounds.right - width) / 2,
                    (bounds.top + bounds.bottom - height) / 2,
                )
            };
            if left < bounds.left
                || top < bounds.top
                || left + width > bounds.right
                || top + height > bounds.bottom
                || SetWindowPos(hwnd, HWND_TOPMOST, left, top, width, height, SWP_NOACTIVATE) == 0
            {
                return None;
            }
            let clip = CreateRoundRectRgn(0, 0, width + 1, height + 1, panel.px(24), panel.px(24));
            if !clip.is_null() && SetWindowRgn(hwnd, clip, 1) == 0 {
                DeleteObject(clip);
            }
            panel.font = CreateFontW(
                -panel.px(15),
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                OUT_DEFAULT_PRECIS.into(),
                CLIP_DEFAULT_PRECIS.into(),
                CLEARTYPE_QUALITY.into(),
                0,
                w!("Segoe UI"),
            );
            if panel.font.is_null() || SetTimer(hwnd, 1, 100, None) == 0 {
                return None;
            }
            Some(panel)
        }
    }

    fn px(&self, logical: i32) -> i32 {
        (logical * self.dpi + 48) / 96
    }

    fn child(&self, id: usize, label: &str, [x, y, width, height]: [i32; 4]) -> Option<HWND> {
        let (class, style) = match id {
            CANCEL | RECORD | NAMES | STOP | OPEN_FOLDER => {
                (w!("BUTTON"), WS_TABSTOP | BS_OWNERDRAW as u32)
            }
            _ => (w!("STATIC"), 0),
        };
        // SAFETY: The parent and font outlive the child. CreateWindowExW copies the label.
        unsafe {
            let child = CreateWindowExW(
                0,
                class,
                wide(&label.replace('&', "&&")).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                self.px(x),
                self.px(y),
                self.px(width),
                self.px(height),
                self.hwnd,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            if child.is_null() {
                return None;
            }
            SendMessageW(child, WM_SETFONT, self.font as usize, 1);
            Some(child)
        }
    }

    fn show(&self, focus: Option<HWND>) {
        // SAFETY: The confirmation may activate. The always-visible recording bar never takes focus.
        unsafe {
            ShowWindow(
                self.hwnd,
                if focus.is_some() {
                    SW_SHOW
                } else {
                    SW_SHOWNOACTIVATE
                },
            );
            if let Some(button) = focus {
                SetForegroundWindow(self.hwnd);
                SetFocus(button);
            }
            UpdateWindow(self.hwnd);
        }
    }

    fn visible(&self, button: HWND) -> bool {
        let mut rect = RECT::default();
        let mut cloaked = 0u32;
        // SAFETY: Both handles belong to this thread. Windows fills the sized local buffers.
        unsafe {
            IsWindowVisible(self.hwnd) != 0
                && IsWindowVisible(button) != 0
                && IsWindowEnabled(self.hwnd) != 0
                && IsWindowEnabled(button) != 0
                && IsIconic(self.hwnd) == 0
                && GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0
                && DwmGetWindowAttribute(
                    self.hwnd,
                    DWMWA_CLOAKED as u32,
                    (&raw mut cloaked).cast(),
                    4,
                ) == 0
                && cloaked == 0
                && GetWindowRect(button, &mut rect) != 0
                && !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_null()
        }
    }

    fn prompt(&self, button: HWND, stop: &AtomicBool, deadline: Instant) -> Option<usize> {
        loop {
            let id = self.next()?;
            if stop.load(Ordering::Acquire) || Instant::now() >= deadline || !self.visible(button) {
                return None;
            }
            if id != 0 {
                return Some(id);
            }
        }
    }

    fn next(&self) -> Option<usize> {
        let mut msg = MSG::default();
        // SAFETY: The timer wakes this thread even while there is no user input.
        // No messages contain Rust-owned pointers or cross-thread handles.
        unsafe {
            if GetMessageW(&mut msg, null_mut(), 0, 0) <= 0 {
                return None;
            }
            if msg.message == WM_KEYDOWN {
                match msg.wParam as u16 {
                    VK_ESCAPE => return None,
                    VK_RETURN if IsChild(self.hwnd, msg.hwnd) != 0 => {
                        if msg.lParam & (1 << 30) == 0 {
                            SendMessageW(msg.hwnd, BM_CLICK, 0, 0);
                        }
                    }
                    VK_TAB if IsDialogMessageW(self.hwnd, &msg) != 0 => {}
                    _ => {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            } else {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Some(GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as usize)
        }
    }
}

fn choice(id: usize, names: bool) -> Option<bool> {
    match id {
        RECORD => Some(false),
        NAMES if names => Some(true),
        _ => None,
    }
}

pub(super) fn consent(
    app: &'static str,
    no: bool,
    transcript: bool,
    offer_names: bool,
    stop: &AtomicBool,
) -> Option<bool> {
    if stop.load(Ordering::Acquire) {
        return None;
    }
    let opened = Instant::now();
    let names = transcript && offer_names;
    let panel = Panel::new(View::Consent)?;
    let title = if no {
        format!("Ta opp {app} og mikrofonen?")
    } else {
        format!("Record {app} and your microphone?")
    };
    let warning = if no {
        "Spør alle først. Glide tar opp mikrofonen selv når du har dempet den i appen."
    } else {
        "Ask everyone first. Glide records your microphone even when you’re muted in the app."
    };
    let detail = match (no, transcript, names) {
        (true, false, _) => "Kun lyd. Opptaket lagres på denne PC-en.",
        (false, false, _) => "Audio only. The recording stays on this PC.",
        (true, true, true) => {
            "Vis deltakerlisten for lokale navneforslag. Lyd og tekst lagres på denne PC-en."
        }
        (false, true, true) => {
            "Show the participant list for local name suggestions. Audio and transcripts stay on this PC."
        }
        (true, true, false) => "Lyd og tekst lagres på denne PC-en.",
        (false, true, false) => "Audio and transcripts stay on this PC.",
    };
    panel.child(10, &title, [18, 15, 400, 24])?;
    panel.child(11, warning, [18, 47, 400, 46])?;
    panel.child(12, detail, [18, 96, 400, 46])?;
    let cancel = panel.child(
        CANCEL,
        if no { "Avbryt" } else { "Cancel" },
        [18, 154, 84, 36],
    )?;
    if names {
        panel.child(
            NAMES,
            if no {
                "Ta opp med navn"
            } else {
                "Record with names"
            },
            [112, 154, 164, 36],
        )?;
    }
    let record = panel.child(
        RECORD,
        match (no, names) {
            (true, true) => "Kun nummer",
            (false, true) => "Numbers only",
            (true, false) => "Ta opp",
            (false, false) => "Record",
        },
        [286, 154, 132, 36],
    )?;
    panel.show(Some(cancel));
    choice(panel.prompt(record, stop, opened + LIMIT)?, names)
}

fn finished_prompt(no: bool, status: &str, quit: &AtomicBool) -> Option<Panel> {
    let deadline = Instant::now() + Duration::from_secs(45);
    let panel = Panel::new(View::Finished)?;
    panel.child(10, status, [16, 14, 368, 86])?;
    panel.child(CANCEL, if no { "Lukk" } else { "Close" }, [16, 104, 92, 36])?;
    let open = panel.child(
        OPEN_FOLDER,
        if no { "Åpne mappe" } else { "Open folder" },
        [240, 104, 144, 36],
    )?;
    panel.show(None);
    (panel.prompt(open, quit, deadline)? == OPEN_FOLDER).then_some(panel)
}

pub(super) fn finished(folder: &Path, no: bool, status: &str, quit: &AtomicBool) {
    if quit.load(Ordering::Acquire) {
        return;
    }
    let Some(panel) = finished_prompt(no, status, quit) else {
        return;
    };
    if !folder.is_absolute() || !folder.is_dir() || quit.load(Ordering::Acquire) {
        return;
    }
    let path: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The capture worker keeps this verified directory leased. The
    // explicit click opens only that directory, without parameters or status text.
    unsafe {
        ShellExecuteW(
            panel.hwnd,
            w!("open"),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
}

struct State {
    stop: Arc<AtomicBool>,
    started: OnceLock<Instant>,
    epoch: Instant,
    pulse: AtomicU64,
}

impl State {
    fn millis(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
}

fn elapsed(seconds: u64) -> String {
    if seconds < 3600 {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    } else {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

fn reachable(button: HWND) -> bool {
    let mut rect = RECT::default();
    // SAFETY: The control is owned by this thread. No other window contents are read.
    unsafe {
        GetWindowRect(button, &mut rect) != 0
            && WindowFromPoint(POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            }) == button
    }
}

fn run(
    app: &str,
    window: isize,
    no: bool,
    state: &State,
    ready: mpsc::SyncSender<()>,
) -> Option<()> {
    // SAFETY: Dedicated UI thread. Its DPI setting ends when the thread exits.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let panel = Panel::at(View::Recording, Some(window))?;
    panel.child(LIGHT, "●", [15, 13, 18, 24])?;
    panel.child(11, app, [35, 13, 86, 24])?;
    let clock = panel.child(
        12,
        if no { "Starter…" } else { "Starting…" },
        [124, 13, 80, 24],
    )?;
    let button = panel.child(
        STOP,
        if no { "■  Stopp" } else { "■  Stop" },
        [209, 7, 76, 34],
    )?;
    panel.show(None);
    if !panel.visible(button) || !reachable(button) || state.stop.load(Ordering::Acquire) {
        return None;
    }
    state.pulse.store(state.millis(), Ordering::Release);
    ready.send(()).ok()?;
    let mut last = None;
    while !state.stop.load(Ordering::Acquire) && panel.next()? == 0 && panel.visible(button) {
        if let Some(started) = state.started.get() {
            let seconds = started.elapsed().as_secs();
            if last != Some(seconds) {
                // SAFETY: This thread owns the static control, which copies the elapsed text.
                if unsafe { SetWindowTextW(clock, wide(&elapsed(seconds)).as_ptr()) } == 0 {
                    return None;
                }
                last = Some(seconds);
            }
        }
        // A short-lived overlay may pass over the control. Do not renew the
        // watchdog while another window obstructs the user's stop action.
        if reachable(button) {
            state.pulse.store(state.millis(), Ordering::Release);
        }
    }
    Some(())
}

pub(super) struct Indicator {
    state: Arc<State>,
    done: mpsc::Receiver<()>,
}

impl Indicator {
    pub(super) fn open(
        app: &'static str,
        window: isize,
        no: bool,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, ()> {
        let state = Arc::new(State {
            stop,
            started: OnceLock::new(),
            epoch: Instant::now(),
            pulse: AtomicU64::new(0),
        });
        let worker = state.clone();
        let (ready, shown) = mpsc::sync_channel(1);
        let (closed, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("glide-meeting-stop".into())
            .spawn(move || {
                let _ = run(app, window, no, &worker, ready);
                worker.stop.store(true, Ordering::Release);
                let _ = closed.send(());
            })
            .map_err(|_| ())?;
        let indicator = Self { state, done };
        shown.recv_timeout(Duration::from_secs(2)).map_err(|_| ())?;
        indicator.healthy().then_some(indicator).ok_or(())
    }

    pub(super) fn started(&self, started: Instant) {
        let _ = self.state.started.set(started);
    }

    pub(super) fn healthy(&self) -> bool {
        !self.state.stop.load(Ordering::Acquire)
            && self
                .state
                .millis()
                .saturating_sub(self.state.pulse.load(Ordering::Acquire))
                < 2000
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        let _ = self.done.recv_timeout(Duration::from_millis(400));
    }
}

// The worker owns the files. Closing its progress display after completion must
// not cancel the transcript, even if a button event was already queued.
const CLOSED: u8 = u8::MAX;

pub(super) struct Progress {
    value: Arc<AtomicU8>,
    done: mpsc::Receiver<()>,
}

impl Progress {
    pub(super) fn open(no: bool, cancel: Arc<AtomicBool>) -> Option<Self> {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let value = Arc::new(AtomicU8::new(0));
        let worker = value.clone();
        let (closed, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("glide-transcript-progress".into())
            .spawn(move || {
                let _ = progress_panel(no, &worker, &cancel);
                let _ = closed.send(());
            })
            .ok()?;
        Some(Self { value, done })
    }

    pub(super) fn percent(&self, p: u8) {
        self.value.fetch_max(p.min(100), Ordering::Release);
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        self.value.store(CLOSED, Ordering::Release);
        let _ = self.done.recv_timeout(Duration::from_millis(250));
    }
}

fn cancel_progress(value: &AtomicU8, cancel: &AtomicBool) {
    if value.swap(CLOSED, Ordering::AcqRel) != CLOSED {
        cancel.store(true, Ordering::Release);
    }
}

fn progress_panel(no: bool, value: &AtomicU8, cancel: &AtomicBool) -> Option<()> {
    // SAFETY: Dedicated UI thread with the same coordinate system as the recording control.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let panel = Panel::new(View::Progress)?;
    let label = if no { "Transkriberer" } else { "Transcribing" };
    let status = panel.child(10, label, [15, 13, 182, 24])?;
    let button = panel.child(
        CANCEL,
        if no { "Avbryt" } else { "Cancel" },
        [194, 7, 91, 34],
    )?;
    let mut last = None;
    while !cancel.load(Ordering::Acquire) {
        let current = value.load(Ordering::Acquire);
        if current == CLOSED {
            break;
        }
        if last != Some(current) {
            let text = wide(&format!("{label}  {current}%"));
            // SAFETY: The thread owns this static control, which copies the label.
            if unsafe { SetWindowTextW(status, text.as_ptr()) } == 0 {
                return None;
            }
            if last.is_none() {
                panel.show(None);
            }
            last = Some(current);
        }
        if panel.next()? == CANCEL {
            cancel_progress(value, cancel);
            break;
        }
        if !panel.visible(button) {
            break;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_stop_keeps_its_own_strip_during_previous_postprocessing() {
        assert!(View::Recording.top() + 48 < View::Progress.top());
        assert!(View::Progress.top() + 48 < View::Finished.top());
    }

    #[test]
    fn progress_is_bounded_and_only_explicit_cancellation_stops_transcription() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let value = Arc::new(AtomicU8::new(0));
        let (closed, done) = mpsc::channel();
        let progress = Progress {
            value: value.clone(),
            done,
        };
        progress.percent(75);
        progress.percent(71);
        assert_eq!(value.load(Ordering::Acquire), 75);
        progress.percent(255);
        assert_eq!(value.load(Ordering::Acquire), 100);
        drop(closed);
        drop(progress);
        cancel_progress(&value, &cancelled);
        assert!(!cancelled.load(Ordering::Acquire));
        cancel_progress(&AtomicU8::new(25), &cancelled);
        assert!(cancelled.load(Ordering::Acquire));
        assert!(Progress::open(false, cancelled).is_none());
    }

    #[test]
    fn names_require_the_explicit_button_and_an_offer() {
        assert_eq!(choice(NAMES, true), Some(true));
        assert_eq!(choice(NAMES, false), None);
        assert_eq!(choice(RECORD, true), Some(false));
        assert_eq!(choice(CANCEL, true), None);
        assert_eq!(choice(0, false), None);
        assert_eq!(choice(OPEN_FOLDER, true), None);
        finished(Path::new("."), true, "Ferdig", &AtomicBool::new(true));
        assert_eq!(
            consent("Teams", false, true, true, &AtomicBool::new(true)),
            None
        );
    }

    #[test]
    fn timer_keeps_hours_and_fails_closed_when_the_ui_stalls() {
        assert_eq!(elapsed(65), "01:05");
        assert_eq!(elapsed(3_661), "1:01:01");
        let (_tx, done) = mpsc::channel();
        let indicator = Indicator {
            state: Arc::new(State {
                stop: Arc::new(AtomicBool::new(false)),
                started: OnceLock::new(),
                epoch: Instant::now() - Duration::from_secs(4),
                pulse: AtomicU64::new(0),
            }),
            done,
        };
        assert!(!indicator.healthy());
        indicator
            .state
            .pulse
            .store(indicator.state.millis(), Ordering::Release);
        assert!(indicator.healthy());
        indicator.state.stop.store(true, Ordering::Release);
        assert!(!indicator.healthy());
        drop(_tx);
    }
}
