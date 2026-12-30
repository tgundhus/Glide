//! Native command bar. All HWNDs, handles and input state stay on this UI thread.
//! Worker calls go through channels. No model or desktop operations run in the message pump.
mod appearance;
pub(crate) mod shortcut;
mod tray;

use crate::{Prefs, Reply, Request};
use std::{
    cell::{Cell, RefCell},
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
    sync::atomic::{AtomicIsize, Ordering},
    sync::mpsc::{self, Receiver, Sender},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentProcessId},
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const CLASS: PCWSTR = w!("Glide.Native.CommandBar");
const TRAY: u32 = WM_APP + 1;
const OPEN: u32 = WM_APP + 2;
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
        let hwnd = ACTIVE_PANEL.load(Ordering::Acquire) as HWND;
        if !hwnd.is_null() {
            // SAFETY: Windows checks the opaque handle and both message parameters
            // are zero. A wake already in flight can be discarded during teardown.
            unsafe {
                PostMessageW(hwnd, RESPONSE, 0, 0);
            }
        }
        Ok(())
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

struct Panel {
    hwnd: HWND,
    edit: HWND,
    result: HWND,
    buttons: [HWND; 4],
    icon: HICON,
    dpi: Cell<i32>,
    fonts: Cell<[HFONT; 3]>,
    contrast: Cell<bool>,
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    busy: Cell<bool>,
    review: Cell<bool>,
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
    listening: Cell<bool>,
    suspended: Cell<bool>,
}

impl Panel {
    fn register(&self, prefs: &Prefs) {
        self.type_key.replace(shortcut::register(
            self.hwnd,
            KEY_TYPE,
            &[&prefs.type_shortcut, "Ctrl + Space", "Ctrl + Alt + G"],
        ));
        let voice = shortcut::register(
            self.hwnd,
            KEY_VOICE,
            &[
                &prefs.voice_shortcut,
                "Ctrl + Shift + Space",
                "Ctrl + Alt + Space",
                "Ctrl + Shift + G",
            ],
        );
        self.voice_key
            .set(voice.as_deref().and_then(shortcut::parse));
        self.voice_label.replace(voice);
        self.voice_toggle.set(prefs.voice_toggle);
    }

    fn unregister(&self) {
        // SAFETY: these IDs are reserved only on our own window.
        unsafe {
            for id in [KEY_TYPE, KEY_VOICE, KEY_STOP] {
                UnregisterHotKey(self.hwnd, id);
            }
        }
    }

    fn voice(&self, hotkey: bool) {
        if self.listening.replace(false) {
            self.hold.set(false);
            let _ = self.tx.send(Request::StopVoice);
        } else if !self.busy.get() && !self.suspended.get() {
            let hold = hotkey && !self.voice_toggle.get();
            self.hold.set(hold);
            self.listening.set(true);
            self.dispatch(Request::Voice {
                origin: self.origin.get(),
                pid: self.pid.get(),
                hold,
            });
        }
    }

    fn remember(&self) {
        // SAFETY: the target is an opaque window handle. The executor must revalidate it.
        unsafe {
            let window = GetForegroundWindow();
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

    fn busy(&self, working: bool) {
        if self.busy.replace(working) == working {
            return;
        }
        // SAFETY: all controls and registrations have this panel's lifetime.
        unsafe {
            SendMessageW(self.edit, EM_SETREADONLY, working as usize, 0);
            let run = self.buttons[1];
            SetWindowTextW(run, if working { w!("Stop") } else { w!("Run") });
            self.layout_input(false);
            InvalidateRect(run, null(), 0);
            if working {
                RegisterHotKey(self.hwnd, KEY_STOP, MOD_NOREPEAT, VK_ESCAPE as u32);
                // Notifications are event driven. Only hold-to-talk needs frequent
                // sampling. The slower timer recovers a full Windows event queue.
                SetTimer(self.hwnd, 1, if self.hold.get() { 16 } else { 250 }, None);
            } else {
                UnregisterHotKey(self.hwnd, KEY_STOP);
                KillTimer(self.hwnd, 1);
            }
        }
    }

    fn dismiss(&self) {
        self.review.set(false);
        self.hold.set(false);
        self.listening.set(false);
        if self.busy.get() && !self.cancelling.replace(true) {
            let _ = self.tx.send(Request::Cancel);
        }
        let _ = self.tx.send(Request::StopReply);
        self.hide();
        self.message("");
        // SAFETY: the text belongs to this panel and is discarded on dismissal.
        unsafe { SetWindowTextW(self.edit, w!("")) };
    }

    fn submit(&self) {
        if self.busy.get() {
            return;
        }
        let mut buffer = [0u16; 4098];
        // SAFETY: the edit limit is 4097 UTF-16 units, plus a terminating null.
        let len = unsafe { GetWindowTextW(self.edit, buffer.as_mut_ptr(), buffer.len() as i32) };
        if len <= 0 {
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
        if !text.trim().is_empty() {
            self.dispatch(Request::Submit {
                text,
                origin: self.origin.get(),
                pid: self.pid.get(),
            });
        }
    }

    fn dispatch(&self, request: Request) {
        if self.busy.get() || self.suspended.get() {
            return;
        }
        self.review.set(false);
        self.hide();
        if !matches!(request, Request::Submit { .. }) {
            // SAFETY: a voice or settings session cannot reuse a previous draft.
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
                self.listening.set(false);
                self.hold.set(false);
                self.unregister();
                self.hide();
                self.tray(NIM_DELETE);
                let _ = ack.send(());
                return;
            }
            Reply::Resume(prefs) => {
                self.unregister();
                self.register(&prefs);
                self.suspended.set(false);
                self.tray(NIM_ADD);
                self.message("");
                // The controller sends a terminal reply separately. Keep the request
                // busy and preserve cancellations until that reply has arrived.
                // SAFETY: this UI thread owns both the edit and the registration.
                unsafe {
                    SetWindowTextW(self.edit, w!(""));
                    RegisterHotKey(self.hwnd, KEY_STOP, MOD_NOREPEAT, VK_ESCAPE as u32);
                }
                return;
            }
            Reply::Listening => {
                if self.listening.get() && !self.cancelling.get() {
                    self.message(if self.hold.get() {
                        "Listening… Release to finish."
                    } else {
                        "Listening… Press the mic to finish."
                    });
                    // SAFETY: preserve the user's active application while listening.
                    unsafe {
                        ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                    }
                }
                return;
            }
            _ => {}
        }
        let finished = !matches!(reply, Reply::Status(_));
        let cancelled = self.cancelling.get();
        if finished {
            self.busy(false);
            self.cancelling.set(false);
            self.listening.set(false);
            self.hold.set(false);
            // SAFETY: Enter cannot repeat a completed command or submit a reply.
            unsafe {
                SetWindowTextW(self.edit, w!(""));
            }
        }
        if cancelled || matches!(reply, Reply::Hide) {
            if finished {
                self.message("");
                self.hide();
            }
        } else if let Reply::ReviewNavigation(text) = reply {
            self.review.set(true);
            self.message(&format!("{text}\nChoose ✓ to continue or Esc to cancel."));
            // SAFETY: The same native run button becomes a single-use review control.
            unsafe {
                SetWindowTextW(self.buttons[1], w!("Continue"));
                self.layout_input(true);
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        } else if let Reply::Suggest(text) = reply {
            // A suggestion is an editable draft, never an invocation.
            if !text.contains('\0') && text.encode_utf16().count() <= 4096 {
                // SAFETY: the suggestion is null-terminated and copied synchronously.
                unsafe {
                    SetWindowTextW(self.edit, wide(&text).as_ptr());
                }
                self.message("Review this suggestion, then press Enter to run.");
                // SAFETY: a suggestion cannot interrupt the user's current typing.
                unsafe {
                    ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                }
            }
        } else if let Reply::Done(text) | Reply::Status(text) = reply {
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
    }

    fn command(&self, id: usize) {
        match id {
            MIC => self.voice(false),
            RUN if self.busy.get() => self.dismiss(),
            RUN if self.review.get() => self.dispatch(Request::Approve {
                origin: self.origin.get(),
                pid: self.pid.get(),
            }),
            RUN => self.submit(),
            SETTINGS => self.dispatch(Request::Settings),
            HIDE => self.dismiss(),
            _ => {}
        }
    }

    fn key(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        // SAFETY: key messages are read from the current thread's queue. The native
        // edit still handles IME composition, text selection and clipboard operations.
        unsafe {
            let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
            match msg.wParam as u16 {
                VK_ESCAPE => self.dismiss(),
                VK_RETURN if msg.hwnd == self.edit => self.submit(),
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
            WM_COMMAND if wp >> 16 == EN_CHANGE as usize && lp as HWND == panel.edit => {
                if panel.review.replace(false) {
                    SetWindowTextW(panel.buttons[1], w!("Run"));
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
                KEY_STOP if panel.busy.get() => panel.dismiss(),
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
            _ if msg != 0 && msg == panel.explorer_restart && !panel.suspended.get() => {
                panel.tray(NIM_ADD)
            }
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
            (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32 | WS_VSCROLL,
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
            buttons,
            icon: window.icon,
            dpi: Cell::new(GetDpiForWindow(hwnd).max(96) as i32),
            fonts: Cell::new([null_mut(); 3]),
            contrast: Cell::new(false),
            tx,
            rx,
            busy: Cell::new(false),
            review: Cell::new(false),
            cancelling: Cell::new(false),
            origin: Cell::new(0),
            pid: Cell::new(0),
            moved: Cell::new(false),
            explorer_restart: RegisterWindowMessageW(w!("TaskbarCreated")),
            type_key: RefCell::new(None),
            voice_label: RefCell::new(None),
            voice_key: Cell::new(None),
            voice_toggle: Cell::new(false),
            listening: Cell::new(false),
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
            if panel.type_key.borrow().is_none() {
                panel.message("The keyboard shortcut is in use. Open Settings to change it.");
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
    window(mpsc::channel().0, mpsc::channel().1, None)
}

#[cfg(test)]
#[test]
fn native_controls_can_be_created_and_released_twice() {
    smoke().unwrap();
    smoke().unwrap();
}
