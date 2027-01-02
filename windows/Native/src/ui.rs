//! Native command bar. All HWNDs, handles and input state stay on this UI thread.
//! Worker calls go through channels. No model or desktop operations run in the message pump.
mod appearance;
mod draft;
mod scrollbar;
mod setup;
pub(crate) mod shortcut;
mod tray;

use crate::{Prefs, Reply, Request, voice::Progress};
use std::{
    cell::{Cell, RefCell},
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
    sync::atomic::{AtomicIsize, Ordering},
    sync::mpsc::{self, Receiver, Sender},
    time::Instant,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{
            LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount64,
            Threading::GetCurrentProcessId,
        },
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const CLASS: PCWSTR = w!("Glide.Native.CommandBar");
const TRAY: u32 = WM_APP + 1;
pub(crate) const OPEN: u32 = WM_APP + 2;
const RESPONSE: u32 = WM_APP + 3;

// A wake-up carries no message contents or pointers. Only the UI thread can
// receive the reply from its private Rust channel. Keep smoke windows detached.
static ACTIVE_PANEL: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone)]
pub struct ResponseTx(Sender<Reply>);

impl ResponseTx {
    pub fn new(tx: Sender<Reply>) -> Self {
        Self(tx)
    }

    pub fn send(&self, reply: Reply) -> Result<(), mpsc::SendError<Reply>> {
        self.0.send(reply)?;
        Self::wake();
        Ok(())
    }

    fn wake() {
        let hwnd = ACTIVE_PANEL.load(Ordering::Acquire) as HWND;
        if !hwnd.is_null() {
            // SAFETY: Windows checks the opaque handle and both message parameters
            // are zero. A wake already in flight can be discarded during teardown.
            unsafe {
                PostMessageW(hwnd, RESPONSE, 0, 0);
            }
        }
    }
}
const KEY_TYPE: i32 = 1;
const KEY_VOICE: i32 = 2;
const KEY_STOP: i32 = 3;
const MIC: usize = 101;
const RUN: usize = 102;
const SETTINGS: usize = 103;
const HIDE: usize = 104;
const WIDTH: i32 = 414;
const HEIGHT: i32 = 52;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mic {
    Idle,
    Starting,
    Listening,
    Paused,
    Stopping,
    Transcribing,
}

impl Mic {
    fn can_stop(self) -> bool {
        matches!(self, Self::Starting | Self::Listening | Self::Paused)
    }

    fn progress(self, event: Progress) -> Option<Self> {
        match (self, event) {
            (Self::Starting | Self::Paused, Progress::Listening) => Some(Self::Listening),
            (Self::Listening, Progress::Paused) => Some(Self::Paused),
            (Self::Listening | Self::Paused, Progress::Stopped) => Some(Self::Stopping),
            (Self::Stopping, Progress::Transcribing) => Some(Self::Transcribing),
            _ => None,
        }
    }

    fn label(self, hold: bool) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Starting => "Starting microphone…",
            Self::Listening if hold => "Listening… Release to finish.",
            Self::Listening => "Listening… Press the mic to finish.",
            Self::Paused => "Microphone paused.",
            Self::Stopping => "Finishing…",
            Self::Transcribing => "Transcribing…",
        }
    }
}

struct Panel {
    hwnd: HWND,
    edit: HWND,
    result: HWND,
    scroll: scrollbar::Rail,
    buttons: [HWND; 4],
    tips: Cell<HWND>,
    icon: HICON,
    mascot: RefCell<Option<crate::pointer::mascot::Image>>,
    dpi: Cell<i32>,
    fonts: Cell<[HFONT; 3]>,
    contrast: Cell<bool>,
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    busy: Cell<bool>,
    stop_release: Cell<Option<u32>>,
    presented: Cell<Option<u64>>,
    review: Cell<Option<Instant>>,
    voice_draft: RefCell<Option<draft::Transcript>>,
    escape: Cell<bool>,
    preserve_draft: Cell<bool>,
    shortcut_notice: RefCell<Option<String>>,
    setup_hint: RefCell<setup::Hint>,
    cancelling: Cell<bool>,
    origin: Cell<isize>,
    pid: Cell<u32>,
    moved: Cell<bool>,
    explorer_restart: u32,
    type_key: RefCell<Option<String>>,
    voice_label: RefCell<Option<String>>,
    voice_key: Cell<Option<(u32, u32)>>,
    voice_toggle: Cell<bool>,
    hold: Cell<bool>,
    mic: Cell<Mic>,
    voice_answer: RefCell<Option<String>>,
    suspended: Cell<bool>,
}

impl Panel {
    fn register(&self, prefs: &Prefs) {
        let (bar, voice) =
            shortcut::register(self.hwnd, &prefs.type_shortcut, &prefs.voice_shortcut);
        self.type_key.replace(bar);
        self.voice_key
            .set(voice.as_deref().and_then(shortcut::parse));
        self.voice_label.replace(voice);
        self.voice_toggle.set(prefs.voice_toggle);
        self.shortcut_notice.replace(shortcut::notice(
            &prefs.type_shortcut,
            self.type_key.borrow().as_deref(),
            &prefs.voice_shortcut,
            self.voice_label.borrow().as_deref(),
        ));
    }

    fn unregister(&self) {
        self.escape.set(false);
        // SAFETY: these IDs are reserved only on our own window.
        unsafe {
            for id in [KEY_TYPE, KEY_VOICE, KEY_STOP] {
                UnregisterHotKey(self.hwnd, id);
            }
        }
    }

    fn voice_status(&self) {
        let label = self.mic.get().label(self.hold.get());
        let text = self
            .voice_answer
            .borrow()
            .as_ref()
            .map_or_else(|| label.to_owned(), |answer| format!("{answer}\n{label}"));
        self.message(&text);
        // SAFETY: preserve the user's active application during speech.
        unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
    }

    fn reset_mic(&self) {
        self.mic.set(Mic::Idle);
        self.voice_answer.take();
        self.hold.set(false);
    }

    fn voice(&self, hotkey: bool) {
        if self.mic.get().can_stop() {
            // Invalidate any readiness notification queued before key-up.
            self.mic.set(Mic::Stopping);
            self.hold.set(false);
            let _ = self.tx.send(Request::StopVoice);
            self.update_interrupts();
            self.voice_status();
        } else if !self.busy.get() && !self.suspended.get() {
            let hold = hotkey && !self.voice_toggle.get();
            self.hold.set(hold);
            self.mic.set(Mic::Starting);
            self.dispatch(Request::Voice {
                origin: self.origin.get(),
                pid: self.pid.get(),
                hold,
            });
            if self.mic.get() == Mic::Starting {
                self.voice_status();
            }
        }
    }

    fn remember(&self) {
        // SAFETY: only take a snapshot of the current foreground HWND.
        self.remember_window(unsafe { GetForegroundWindow() });
    }

    fn remember_window(&self, window: HWND) {
        // SAFETY: the target is an opaque window handle. The executor must revalidate it.
        unsafe {
            if window != self.hwnd {
                let mut pid = 0;
                GetWindowThreadProcessId(window, &mut pid);
                self.pid.set(pid);
                self.origin.set(if pid > 0 && pid != GetCurrentProcessId() {
                    window as isize
                } else {
                    0
                });
            }
        }
    }

    fn show(&self) {
        if self.suspended.get() {
            // Settings runs on its own thread. Ask the active panel to restore
            // itself, including when the user launches Glide a second time.
            // SAFETY: only post a pointer-free wake-up to our own windows.
            unsafe {
                for class in [crate::advanced::CLASS, crate::settings_ui::CLASS] {
                    let settings = FindWindowW(class, null());
                    let mut pid = 0;
                    if !settings.is_null()
                        && GetWindowThreadProcessId(settings, &mut pid) != 0
                        && pid == GetCurrentProcessId()
                    {
                        PostMessageW(settings, OPEN, 0, 0);
                        break;
                    }
                }
            }
            return;
        }
        self.remember();
        // SAFETY: only explicit user gestures call this path. Replies use SW_SHOWNOACTIVATE.
        unsafe {
            if IsWindowVisible(self.hwnd) == 0 && !self.moved.get() {
                self.place();
            }
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
            SetFocus(self.edit);
            SendMessageW(self.edit, EM_SETSEL, 0, -1);
        }
    }

    fn hide(&self) {
        // SAFETY: only restore the window if the user has not already switched away.
        unsafe {
            let target = self.origin.get() as HWND;
            let mut pid = 0;
            if GetForegroundWindow() == self.hwnd
                && !target.is_null()
                && IsWindowVisible(target) != 0
                && GetWindowThreadProcessId(target, &mut pid) != 0
                && pid == self.pid.get()
            {
                SetForegroundWindow(target);
            }
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn update_interrupts(&self) -> bool {
        let pending = self.busy.get() || self.review.get().is_some();
        let capture = pending && !self.cancelling.get() && !self.suspended.get();
        // SAFETY: only the UI thread owns the hotkey and the timer. Poll
        // while cancelling too, so a lost wake-up cannot leave the bar busy.
        unsafe {
            if capture && !self.escape.get() {
                self.escape
                    .set(RegisterHotKey(self.hwnd, KEY_STOP, MOD_NOREPEAT, VK_ESCAPE as u32) != 0);
            } else if !capture && self.escape.replace(false) {
                UnregisterHotKey(self.hwnd, KEY_STOP);
            }
            if pending {
                SetTimer(self.hwnd, 1, if self.hold.get() { 16 } else { 250 }, None) != 0
            } else {
                KillTimer(self.hwnd, 1);
                true
            }
        }
    }

    fn busy(&self, working: bool) {
        if self.busy.replace(working) == working {
            return;
        }
        // SAFETY: all controls and registrations have this panel's lifetime.
        unsafe {
            SendMessageW(self.edit, EM_SETREADONLY, working as usize, 0);
            self.layout_input(true);
            InvalidateRect(self.buttons[1], null(), 0);
        }
        self.update_interrupts();
    }

    fn clear_review(&self) -> bool {
        if self.review.take().is_none() {
            return false;
        }
        self.update_interrupts();
        self.layout_input(true);
        true
    }

    fn expire_review(&self, now: Instant) -> bool {
        if self.review.get().is_some_and(|until| now >= until) {
            self.clear_review();
            let _ = self.tx.send(Request::StopReply);
            self.message("Preview expired. Ask again.");
            return true;
        }
        false
    }

    fn dismiss(&self) {
        self.presented.set(None);
        self.voice_draft.take();
        self.clear_review();
        self.reset_mic();
        if self.busy.get() && !self.cancelling.replace(true) {
            self.update_interrupts();
            let _ = self.tx.send(Request::Cancel);
        }
        let _ = self.tx.send(Request::StopReply);
        self.hide();
        self.message("");
        // SAFETY: the text belongs to this panel and is discarded on dismissal.
        unsafe { SetWindowTextW(self.edit, w!("")) };
    }

    fn submit(&self) {
        if self.busy.get() || self.suspended.get() {
            return;
        }
        let mut buffer = [0u16; 4098];
        // SAFETY: the edit limit is 4097 UTF-16 units, plus a terminating null.
        let len = unsafe { GetWindowTextW(self.edit, buffer.as_mut_ptr(), buffer.len() as i32) };
        if len <= 0 {
            if len == 0 && self.review.get().is_none() && self.setup_visible() {
                self.dispatch(Request::Setup);
            }
            return;
        }
        if len > 4096 {
            self.message("Use up to 4,096 characters.");
            return;
        }
        let Ok(text) = String::from_utf16(&buffer[..len as usize]) else {
            self.message("The last character is incomplete.");
            return;
        };
        if !text.trim().is_empty()
            && let Some(request) = self.draft_request(text)
        {
            self.dispatch(request);
        }
    }

    fn dispatch(&self, request: Request) {
        if self.busy.get() || self.suspended.get() {
            return;
        }
        self.presented.set(None);
        self.clear_review();
        self.hide();
        let settings = matches!(request, Request::Settings | Request::Setup);
        // SAFETY: leave the original draft in the hidden, read-only edit
        // while settings are open. It must never trigger a submission.
        let preserve = settings && unsafe { GetWindowTextLengthW(self.edit) > 0 };
        self.preserve_draft.set(preserve);
        if !preserve {
            self.voice_draft.take();
        }
        if !settings
            && !matches!(
                request,
                Request::Submit { .. } | Request::ReviewedVoice { .. }
            )
        {
            // SAFETY: a voice session cannot reuse a previous draft.
            unsafe {
                SetWindowTextW(self.edit, w!(""));
            }
        }
        self.message("");
        self.busy(true);
        if self.tx.send(request).is_err() {
            self.reply(Reply::Done(
                "Glide stopped responding. Restart Glide.".into(),
            ));
        }
    }

    fn reply(&self, reply: Reply) {
        match reply {
            Reply::Suspend(ack) => {
                self.suspended.set(true);
                self.reset_mic();
                self.unregister();
                self.hide();
                self.tray(NIM_MODIFY);
                let _ = ack.send(());
                return;
            }
            Reply::Resume(prefs) => {
                self.unregister();
                self.register(&prefs);
                self.suspended.set(false);
                self.tray(NIM_MODIFY);
                self.message("");
                // The controller sends a terminal reply separately. Keep the request
                // busy and preserve cancellations until that reply has arrived.
                return;
            }
            Reply::Microphone(event) => {
                if let Some(next) = self.mic.get().progress(event) {
                    self.mic.set(next);
                    self.voice_status();
                }
                return;
            }
            Reply::VoiceAnswer(text) => {
                if matches!(self.mic.get(), Mic::Listening | Mic::Paused) {
                    self.voice_answer.replace(Some(text));
                    self.voice_status();
                }
                return;
            }
            _ => {}
        }
        let finished = !matches!(reply, Reply::Status(_));
        let cancelled = self.cancelling.get();
        let restore = finished && self.preserve_draft.take() && !cancelled;
        if finished {
            if !restore {
                self.voice_draft.take();
            }
            self.clear_review();
            self.busy(false);
            self.cancelling.set(false);
            self.reset_mic();
            if !restore {
                // SAFETY: Enter cannot repeat a completed command or submit a reply.
                unsafe {
                    SetWindowTextW(self.edit, w!(""));
                }
            }
        }
        if cancelled || matches!(reply, Reply::Hide) {
            if finished {
                let notice = self.shortcut_notice.take();
                if !cancelled && (restore || notice.is_some()) {
                    self.message(notice.as_deref().unwrap_or_default());
                    // SAFETY: settings may have closed while another app had focus.
                    unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                } else {
                    self.message("");
                    self.hide();
                }
            }
        } else if let Reply::ReviewNavigation(text, until) = reply {
            self.review.set(Some(until));
            if !self.update_interrupts() {
                self.clear_review();
                let _ = self.tx.send(Request::StopReply);
                self.message("Couldn't start the preview. Ask again.");
            } else if !self.expire_review(Instant::now()) {
                let cancel = if self.escape.get() { "Esc" } else { "×" };
                self.message(&format!(
                    "{text}\nChoose ✓ to continue or {cancel} to cancel."
                ));
            }
            // SAFETY: The same native run button becomes a single-use review control.
            unsafe {
                if self.review.get().is_some() {
                    self.layout_input(true);
                }
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.presented.set(Some(GetTickCount64()));
            }
        } else if let draft @ (Reply::Suggest(_) | Reply::VoiceReview(..)) = reply {
            self.stage_draft(draft);
            // SAFETY: a suggestion cannot interrupt the user's current typing.
            unsafe {
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.presented.set(Some(GetTickCount64()));
            }
        } else if let Reply::Done(text) | Reply::Status(text) = reply {
            self.voice_answer.take();
            self.message(&text);
            // SAFETY: receiving a reply must never take keyboard focus from the destination.
            unsafe {
                if IsWindowVisible(self.hwnd) == 0 {
                    ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                }
            }
        }
    }

    fn poll(&self) {
        self.expire_review(Instant::now());
        if self.hold.get() && !self.voice_key.get().is_some_and(shortcut::held) {
            self.voice(false);
        }
        for _ in 0..16 {
            match self.rx.try_recv() {
                Ok(reply) => self.reply(reply),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.reply(Reply::Done(
                        "Glide stopped responding. Restart Glide.".into(),
                    ));
                    break;
                }
            }
        }
        self.poll_setup_hint();
    }

    fn command(&self, id: usize) {
        match id {
            MIC => self.voice(false),
            RUN if self.stop_release.take().is_some() || self.busy.get() => self.dismiss(),
            RUN if self.review.get().is_some() => {
                // A button click can beat WM_TIMER after sleep or a queued drag.
                if !self.expire_review(Instant::now()) {
                    self.dispatch(Request::Approve {
                        origin: self.origin.get(),
                        pid: self.pid.get(),
                    });
                }
            }
            RUN => self.submit(),
            SETTINGS => self.dispatch(Request::Settings),
            HIDE => self.dismiss(),
            _ => {}
        }
    }

    fn key(&self, msg: &MSG) -> bool {
        // Windows dispatches posted responses ahead of queued input. A
        // press still waiting in the queue cannot approve a newer result.
        let stale = || {
            self.presented.get().is_some_and(|shown| {
                // SAFETY: MSG.time uses the low 32 bits of the uptime clock.
                let now = unsafe { GetTickCount64() };
                u64::from((now as u32).wrapping_sub(msg.time)) >= now.saturating_sub(shown)
            })
        };
        if msg.message == WM_KEYDOWN && msg.wParam == VK_RETURN as usize && stale() {
            return true;
        }
        // The native button reports BN_CLICKED on release. A response can
        // turn Stop into Continue or Run while the user is pressing it.
        // Never treat that gesture as approval of the newly arrived result.
        if msg.hwnd == self.buttons[1] {
            match msg.message {
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                    self.stop_release
                        .set((self.busy.get() || stale()).then_some(WM_LBUTTONUP));
                }
                WM_KEYDOWN if msg.lParam & (1 << 30) == 0 => match msg.wParam as u16 {
                    VK_SPACE => self
                        .stop_release
                        .set((self.busy.get() || stale()).then_some(WM_KEYUP)),
                    VK_RETURN => self.stop_release.set(None),
                    _ => {}
                },
                _ => {}
            }
        }
        if msg.message != WM_KEYDOWN {
            return false;
        }
        // SAFETY: key messages are read from the current thread's queue. The native
        // edit still handles IME composition, text selection and clipboard operations.
        unsafe {
            let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
            match msg.wParam as u16 {
                VK_ESCAPE => self.dismiss(),
                VK_RETURN if msg.lParam & (1 << 30) != 0 => {}
                VK_RETURN if msg.hwnd == self.edit => self.submit(),
                VK_RETURN if msg.hwnd == self.result && self.setup_visible() => self.submit(),
                VK_RETURN if self.buttons.contains(&msg.hwnd) => {
                    SendMessageW(msg.hwnd, BM_CLICK, 0, 0);
                }
                VK_A if ctrl && (msg.hwnd == self.edit || msg.hwnd == self.result) => {
                    SendMessageW(msg.hwnd, EM_SETSEL, 0, -1);
                }
                VK_OEM_COMMA if ctrl => self.dispatch(Request::Settings),
                _ => return false,
            }
        }
        true
    }

    fn pump(&self) -> Result<(), String> {
        let mut msg = MSG::default();
        // SAFETY: GetMessageW writes one MSG. DispatchMessageW synchronously calls
        // wnd_proc while the panel and all fields are still live.
        unsafe {
            loop {
                match GetMessageW(&mut msg, null_mut(), 0, 0) {
                    -1 => return Err("Glide could not read Windows events.".into()),
                    0 => return Ok(()),
                    _ if self.key(&msg) => {}
                    _ if msg.message == WM_KEYDOWN
                        && msg.wParam == VK_TAB as usize
                        && IsDialogMessageW(self.hwnd, &msg) != 0 => {}
                    _ => {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                        // A drag outside the button or a focus change can
                        // release a press without a click notification.
                        if self.stop_release.get() == Some(msg.message)
                            && (msg.message != WM_KEYUP || msg.wParam == VK_SPACE as usize)
                        {
                            self.stop_release.set(None);
                        }
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the creating thread installs one shared Panel reference after construction,
    // removes it before teardown and never hands out a mutable reference. Message-specific
    // pointers are borrowed only during the synchronous Windows callback.
    unsafe {
        let data = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Panel;
        let Some(panel) = data.as_ref() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_COMMAND if wp >> 16 == EN_VSCROLL as usize && lp as HWND == panel.result => {
                panel.scroll.refresh();
            }
            WM_COMMAND if wp >> 16 == EN_CHANGE as usize && lp as HWND == panel.edit => {
                let edited_voice = panel.voice_draft.take().is_some();
                if matches!(panel.setup_hint.take(), setup::Hint::Visible) || edited_voice {
                    panel.message("");
                }
                if panel.clear_review() {
                    let _ = panel.tx.send(Request::StopReply);
                    panel.message("");
                }
                panel.layout_input(false);
            }
            WM_COMMAND
                if wp >> 16 == BN_CLICKED as usize && panel.buttons.contains(&(lp as HWND)) =>
            {
                panel.command(wp & 0xffff);
            }
            WM_CLOSE => panel.dismiss(),
            WM_MOUSEACTIVATE => {
                panel.remember();
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_ACTIVATE if wp & 0xffff == WA_ACTIVE as usize && lp != 0 => {
                // Alt+Tab does not send WM_MOUSEACTIVATE. Remember the previous
                // active window before a reviewed command can be accepted.
                if panel.voice_draft.borrow().is_some() {
                    panel.remember_window(lp as HWND);
                }
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_SETFOCUS => {
                SetFocus(panel.edit);
            }
            WM_HOTKEY => match wp as i32 {
                KEY_TYPE if GetForegroundWindow() == hwnd => panel.dismiss(),
                KEY_TYPE => panel.show(),
                KEY_VOICE => {
                    panel.remember();
                    panel.voice(true);
                }
                KEY_STOP if panel.escape.get() => panel.dismiss(),
                _ => {}
            },
            WM_TIMER if wp == 1 => panel.poll(),
            RESPONSE => panel.poll(),
            WM_PAINT => panel.paint(),
            WM_ERASEBKGND => return 1,
            WM_DRAWITEM if lp != 0 => {
                panel.draw_item(&*(lp as *const DRAWITEMSTRUCT));
                return 1;
            }
            WM_MEASUREITEM if lp != 0 && wp == 0 => {
                let item = &mut *(lp as *mut MEASUREITEMSTRUCT);
                item.itemWidth = panel.px(238) as u32;
                item.itemHeight = panel.px(34) as u32;
                return 1;
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => return panel.edit_color(wp as HDC),
            WM_DPICHANGED if lp != 0 => {
                let suggested = &*(lp as *const RECT);
                panel.dpi.set((wp & 0xffff) as i32);
                panel.fonts();
                panel.layout(suggested.left, suggested.top);
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => panel.theme(),
            WM_LBUTTONDOWN => {
                // Only unused background and the compact mascot start a drag.
                ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
            }
            WM_EXITSIZEMOVE => panel.moved.set(true),
            WM_CONTEXTMENU => panel.menu(),
            OPEN => panel.show(),
            TRAY => match lp as u32 {
                WM_LBUTTONUP | NIN_SELECT => panel.show(),
                WM_RBUTTONUP => panel.menu(),
                _ => {}
            },
            _ if msg != 0 && msg == panel.explorer_restart => panel.tray(NIM_ADD),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    0
}

fn load_icon() -> HICON {
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.parent()?.join("Glide.ico")));
    if let Some(path) = path {
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: load a local icon using an absolute path, retaining ownership until teardown.
        let icon = unsafe {
            LoadImageW(
                null_mut(),
                name.as_ptr(),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            )
        };
        if !icon.is_null() {
            return icon;
        }
    }
    // SAFETY: return an owned copy of the shared system fallback.
    unsafe { CopyIcon(LoadIconW(null_mut(), IDI_APPLICATION)) }
}

struct Window {
    hwnd: HWND,
    instance: HINSTANCE,
    icon: HICON,
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: this is the creating thread. Detach state before destroying children.
        unsafe {
            if !self.hwnd.is_null() {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            UnregisterClassW(CLASS, self.instance);
            DestroyIcon(self.icon);
        }
    }
}

fn window(tx: Sender<Request>, rx: Receiver<Reply>, prefs: Option<Prefs>) -> Result<(), String> {
    // SAFETY: all windows and owned resources live on this thread. Each Win32 string
    // is null terminated; child creation, setup and teardown are synchronous.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(null());
        let mut window = Window {
            hwnd: null_mut(),
            instance,
            icon: load_icon(),
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: window.icon,
            style: CS_DROPSHADOW,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err("Glide could not register its command bar.".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            CLASS,
            w!("Glide"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            WIDTH,
            HEIGHT,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        window.hwnd = hwnd;
        if hwnd.is_null() {
            return Err("Glide could not create its command bar.".into());
        }
        let child = |class, title, flags, id| {
            CreateWindowExW(
                0,
                class,
                title,
                WS_CHILD | WS_TABSTOP | flags,
                0,
                0,
                1,
                1,
                hwnd,
                id as HMENU,
                instance,
                null(),
            )
        };
        let edit = child(w!("EDIT"), w!(""), WS_VISIBLE | ES_AUTOHSCROLL as u32, 90);
        let result = child(
            w!("EDIT"),
            w!(""),
            (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32 | WS_VSCROLL | WS_CLIPSIBLINGS,
            91,
        );
        let buttons = [w!("Talk"), w!("Run"), w!("Settings"), w!("Hide")];
        let buttons = std::array::from_fn(|i| {
            child(
                w!("BUTTON"),
                buttons[i],
                WS_VISIBLE | BS_OWNERDRAW as u32,
                MIC + i,
            )
        });
        if edit.is_null() || result.is_null() || buttons.iter().any(|h: &HWND| h.is_null()) {
            return Err("Glide could not create the input controls.".into());
        }
        SendMessageW(edit, EM_SETLIMITTEXT, 4097, 0);
        let panel = Box::new(Panel {
            hwnd,
            edit,
            result,
            scroll: scrollbar::Rail::new(hwnd, instance),
            buttons,
            tips: Cell::new(null_mut()),
            icon: window.icon,
            mascot: RefCell::default(),
            dpi: Cell::new(GetDpiForWindow(hwnd).max(96) as i32),
            fonts: Cell::new([null_mut(); 3]),
            contrast: Cell::new(false),
            tx,
            rx,
            busy: Cell::new(false),
            stop_release: Cell::new(None),
            presented: Cell::new(None),
            review: Cell::new(None),
            voice_draft: RefCell::default(),
            escape: Cell::new(false),
            preserve_draft: Cell::new(false),
            shortcut_notice: RefCell::new(None),
            setup_hint: RefCell::default(),
            cancelling: Cell::new(false),
            origin: Cell::new(0),
            pid: Cell::new(0),
            moved: Cell::new(false),
            explorer_restart: RegisterWindowMessageW(w!("TaskbarCreated")),
            type_key: RefCell::new(None),
            voice_label: RefCell::new(None),
            voice_key: Cell::new(None),
            voice_toggle: Cell::new(false),
            mic: Cell::new(Mic::Idle),
            voice_answer: RefCell::new(None),
            hold: Cell::new(false),
            suspended: Cell::new(false),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*panel as *const Panel) as isize);
        panel.hints(instance);
        panel.theme();
        panel.fonts();
        panel.layout(0, 0);
        let outcome = if let Some(prefs) = prefs {
            ACTIVE_PANEL.store(hwnd as isize, Ordering::Release);
            panel.register(&prefs);
            panel.tray(NIM_ADD);
            panel.place();
            panel.remember();
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            if let Some(notice) = panel.shortcut_notice.take() {
                panel.message(&notice);
            } else if prefs.profile_key.is_empty() {
                panel.check_setup_hint();
            }
            panel.poll();
            let r = panel.pump();
            ACTIVE_PANEL.store(0, Ordering::Release);
            panel.tray(NIM_DELETE);
            let _ = panel.tx.send(Request::Quit);
            r
        } else {
            // Exercise the hidden native controls without global hotkeys, tray, capture or actions.
            SetWindowTextW(edit, w!("Åpne kalenderen"));
            panel.message("Test\r\nDisplay");
            let ok = IsWindowVisible(hwnd) == 0
                && GetWindowTextLengthW(edit) == 15
                && SendMessageW(result, EM_GETLINECOUNT, 0, 0) >= 2
                && GetWindowLongW(buttons[1], GWL_STYLE) as u32 & WS_VISIBLE != 0;
            SetWindowTextW(edit, w!(""));
            let ok = ok && GetWindowLongW(buttons[1], GWL_STYLE) as u32 & WS_VISIBLE == 0;
            #[cfg(test)]
            setup::check_hidden_hint(&panel);
            #[cfg(test)]
            draft::check_hidden_voice(&panel);
            #[cfg(test)]
            check_hidden_reviews(&panel);
            #[cfg(test)]
            scrollbar::check_hidden(&panel);
            if ok {
                Ok(())
            } else {
                Err("Glide command bar check failed.".into())
            }
        };
        panel.unregister();
        drop(window);
        for font in panel.fonts.get() {
            DeleteObject(font);
        }
        outcome
    }
}

pub fn run(tx: Sender<Request>, rx: Receiver<Reply>, prefs: Prefs) -> Result<(), String> {
    window(tx, rx, Some(prefs))
}

pub fn smoke() -> Result<(), String> {
    let (tx, _requests) = mpsc::channel();
    window(tx, mpsc::channel().1, None)
}

#[cfg(test)]
#[test]
fn hold_reports_real_capture_then_transcription_without_reviving_after_release() {
    assert!(Mic::Starting.can_stop());
    assert!(!Mic::Starting.label(true).contains("Listening"));
    let recording = Mic::Starting.progress(Progress::Listening).unwrap();
    assert!(recording.label(true).contains("Release"));
    // The UI processes key-up before draining queued worker notifications.
    let released = Mic::Stopping;
    assert!(!released.can_stop());
    assert_eq!(released.progress(Progress::Listening), None);
    let decoding = released.progress(Progress::Transcribing).unwrap();
    assert_eq!(decoding.label(false), "Transcribing…");
    assert_eq!(decoding.progress(Progress::Listening), None);
    assert_eq!(Mic::Idle.progress(Progress::Transcribing), None);
}

#[cfg(test)]
#[test]
fn toggle_can_pause_and_resume_until_stopped_or_cancelled() {
    let recording = Mic::Starting.progress(Progress::Listening).unwrap();
    assert!(!recording.label(false).contains("Release"));
    let paused = recording.progress(Progress::Paused).unwrap();
    assert!(paused.can_stop());
    assert_eq!(paused.progress(Progress::Listening), Some(recording));
    for live in [recording, paused] {
        let stopped = live.progress(Progress::Stopped).unwrap();
        assert!(!stopped.can_stop());
        for late in [Progress::Listening, Progress::Paused] {
            assert_eq!(stopped.progress(late), None);
            assert_eq!(Mic::Idle.progress(late), None);
        }
    }
}

#[cfg(test)]
fn check_hidden_reviews(panel: &Panel) {
    use std::time::Duration;

    // Exercise the actual button, edit and Escape handlers without acquiring
    // a global hotkey or running the app's controller.
    let arm = |until| {
        panel.review.set(Some(until));
        panel.layout_input(true);
    };
    let closed = || {
        assert!(panel.review.get().is_none());
        assert!(!panel.escape.get());
        assert!(!panel.busy.get());
        // SAFETY: the hidden panel owns both controls.
        unsafe {
            assert_eq!(IsWindowVisible(panel.hwnd), 0);
            assert_eq!(
                GetWindowLongW(panel.buttons[1], GWL_STYLE) as u32 & WS_VISIBLE,
                0
            );
        }
    };
    let now = Instant::now();
    panel.stage_draft(Reply::Suggest("Open Calendar".into()));
    // SAFETY: simulate a key queued one tick before the draft appeared.
    let shown = unsafe { GetTickCount64() };
    panel.presented.set(Some(shown));
    let mut key = MSG {
        hwnd: panel.edit,
        message: WM_KEYDOWN,
        wParam: VK_RETURN as usize,
        time: (shown as u32).wrapping_sub(1),
        ..Default::default()
    };
    assert!(panel.key(&key));
    assert!(!panel.busy.get());
    key.hwnd = panel.buttons[1];
    key.message = WM_LBUTTONDOWN;
    assert!(!panel.key(&key));
    assert_eq!(panel.stop_release.get(), Some(WM_LBUTTONUP));
    panel.command(RUN);
    closed();
    for keyboard in [false, true] {
        panel.busy.set(true);
        assert!(!panel.key(&MSG {
            hwnd: panel.buttons[1],
            message: if keyboard { WM_KEYDOWN } else { WM_LBUTTONDOWN },
            wParam: if keyboard { VK_SPACE as usize } else { 0 },
            ..Default::default()
        }));
        // A worker completion replaces Stop before the native button sends
        // its release notification. A held Space may auto-repeat meanwhile.
        panel.busy.set(false);
        if keyboard {
            panel.stage_draft(Reply::Suggest("Open Calendar".into()));
            assert!(!panel.key(&MSG {
                hwnd: panel.buttons[1],
                message: WM_KEYDOWN,
                wParam: VK_SPACE as usize,
                lParam: 1 << 30,
                ..Default::default()
            }));
        } else {
            arm(now + Duration::from_secs(60));
        }
        assert!(panel.stop_release.get().is_some());
        panel.command(RUN);
        assert!(panel.stop_release.get().is_none());
        closed();
    }
    arm(now);
    panel.command(RUN);
    closed();
    arm(now + Duration::from_secs(28));
    assert!(!panel.expire_review(now));
    assert!(panel.expire_review(now + Duration::from_secs(28)));
    closed();
    arm(now + Duration::from_secs(60));
    // Simulate a successful hotkey registration on the hidden window only.
    panel.escape.set(true);
    // SAFETY: no real keyboard events are sent. The message targets this thread's HWND.
    unsafe { SendMessageW(panel.hwnd, WM_HOTKEY, KEY_STOP as usize, 0) };
    closed();
    arm(now + Duration::from_secs(60));
    // SAFETY: the standard edit sends EN_CHANGE synchronously to our window.
    unsafe {
        SetWindowTextW(panel.edit, w!("Replacement"));
        assert!(panel.review.get().is_none());
        SetWindowTextW(panel.edit, w!(""));
    }
    closed();
}

#[cfg(test)]
#[test]
fn hidden_controls_cancel_stale_reviews_and_can_be_released_twice() {
    for _ in 0..2 {
        let (tx, requests) = mpsc::channel();
        window(tx, mpsc::channel().1, None).unwrap();
        // Dismiss, then exactly one setup action each for Enter and click.
        assert!(matches!(requests.try_recv(), Ok(Request::StopReply)));
        assert!(matches!(requests.try_recv(), Ok(Request::Setup)));
        assert!(matches!(requests.try_recv(), Ok(Request::Setup)));
        assert!(matches!(
            requests.try_recv(),
            Ok(Request::ReviewedVoice {
                text,
                origin: 41,
                pid: 7,
                language: Some(crate::synth::Language::Norwegian),
            }) if text == "Hva er klokken?"
        ));
        assert!(matches!(
            requests.try_recv(),
            Ok(Request::Submit { text, .. }) if text == "Typed next"
        ));
        assert!(matches!(requests.try_recv(), Ok(Request::StopReply)));
        for _ in 0..7 {
            assert!(matches!(requests.try_recv(), Ok(Request::StopReply)));
        }
        assert!(requests.try_recv().is_err());
    }
}
