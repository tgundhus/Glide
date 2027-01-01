//! Full native settings. Edits stay in this modal window until Save.
//! Explicit installs, account sign-in and clearing remembered names are actions.
mod apps;
mod jobs;
mod providers;
#[cfg(test)]
mod render_test;
mod setup;
mod vocabulary;
mod widgets;

use crate::{Prefs, client, downloads, mail, provider, ui::shortcut};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::Path,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use widgets::Style::*;
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};

pub(crate) const CLASS: *const u16 = w!("Glide.Native.Settings");
const STYLE: u32 = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
const WIDTH: i32 = 548;
const HEIGHT: i32 = 454;
const TABS: [&str; 6] = [
    "Provider",
    "Shortcuts",
    "Voice",
    "Apps",
    "Privacy",
    "Downloads",
];
const PROVIDER: usize = 1;
const SHORTCUTS: usize = 2;
const VOICE: usize = 3;
const APPS: usize = 4;
const PRIVACY: usize = 5;
const DOWNLOADS: usize = 6;
const SAVE: usize = 7;
const CANCEL: usize = 8;
const STATUS: usize = 9;
const TYPE_KEY: usize = 20;
const VOICE_KEY: usize = 21;
const RESET_KEYS: usize = 22;
const ENGINE: usize = 24;
const LANGUAGE: usize = 25;
const GET_VOICE: usize = 26;
const CLEAR_NAMES: usize = 27;
const CLEAR_HISTORY: usize = 28;
const FIRST_BOOL: usize = 30;
const SETUP: usize = 199;
const INSTALL: usize = 200;
const FLAGS: &[(&str, &str, &str)] = &[
    (
        "VoiceToggle",
        "Toggle recording",
        "Press once to start and again to finish. Turn off to hold the shortcut while speaking.",
    ),
    (
        "ReviewVoice",
        "Show transcript first",
        "Check or edit your words before pressing Enter.",
    ),
    (
        "Spoken",
        "Read answers aloud",
        "Play answers to voice questions with installed voices.",
    ),
    (
        "AnonymousMode",
        "Anonymous mode",
        "Pause saving and reusing names, recent chat and activity. Existing data stays saved. Recordings and shared requests may still include names.",
    ),
    (
        "Context",
        "Recognize windows",
        "Use local window controls to verify actions. Turning this off pauses screenshot sharing.",
    ),
    (
        "AutoAsk",
        "Ask automatically",
        "Send eligible unanswered questions to your selected provider without asking each time.",
    ),
    (
        "RecentChat",
        "Include recent chat in follow-ups",
        "Share up to ten exchanges in this window with the same provider for five minutes.",
    ),
    (
        "ShareWindow",
        "Share this window for visual questions",
        "Send a screenshot of the active window for visual questions. Only that window is included.",
    ),
    (
        "RememberApps",
        "Remember apps I use",
        "Save app names as you switch windows, even when Glide is hidden. Whisper can use them for spelling. Encrypted on this PC for 30 days.",
    ),
    (
        "RememberRecent",
        "Remember people and sites",
        "Save names and domains during Glide interactions. Whisper can use names in the same chat workspace. Encrypted on this PC for 30 days.",
    ),
    (
        "Follow",
        "Follow my cursor",
        "Keep the pointer companion near the cursor.",
    ),
    (
        "AutoDraft",
        "Place verified drafts automatically",
        "Insert your words in a verified conversation. Sending still requires an explicit send request.",
    ),
];

struct Panel<'a> {
    hwnd: HWND,
    dir: &'a Path,
    draft: RefCell<Value>,
    page: Cell<usize>,
    exit: Cell<Option<bool>>,
    dpi: Cell<i32>,
    contrast: Cell<bool>,
    fonts: Cell<[HFONT; 2]>,
    tips: HWND,
    controls: RefCell<BTreeMap<usize, widgets::Control>>,
    menu: RefCell<Vec<String>>,
    capture: Cell<Option<usize>>,
    failure: Cell<bool>,
    status: RefCell<String>,
    job: RefCell<Option<jobs::Job>>,
    setup: RefCell<setup::State>,
    closing: Cell<bool>,
    provider: Cell<providers::Source>,
    gateway_models: RefCell<BTreeMap<&'static str, String>>,
    local_models: RefCell<BTreeMap<String, String>>,
    edited: Cell<bool>,
    initializing: Cell<bool>,
    mailbox: Cell<usize>,
    favorite: Cell<usize>,
    discovered: RefCell<Vec<(String, String)>>,
    service: Cell<usize>,
    editor: Cell<vocabulary::Page>,
}

impl Panel<'_> {
    fn value(&self, key: &str) -> String {
        self.draft.borrow()[key].as_str().unwrap_or_default().into()
    }

    fn flag(&self, key: &str) -> bool {
        let p = self.draft.borrow();
        if let Some(saved) = p[key].as_bool() {
            return saved;
        }
        let defaults = Prefs::from_settings(Some(&p));
        match key {
            "Follow" => defaults.follow,
            "Context" => defaults.context,
            "Spoken" => defaults.spoken,
            "AutoAsk" => defaults.auto_ask,
            "ShareWindow" => defaults.share_window,
            "RecentChat" => defaults.recent_chat,
            "ReviewVoice" => defaults.review_voice,
            "AnonymousMode" => defaults.anonymous,
            "AutoDraft" => defaults.auto_draft,
            _ => false,
        }
    }

    fn paused(&self, key: &str) -> bool {
        match key {
            "RememberApps" | "RememberRecent" => {
                self.flag("AnonymousMode") || !self.flag("Context")
            }
            "RecentChat" => self.flag("AnonymousMode"),
            "ShareWindow" => !self.flag("Context"),
            _ => false,
        }
    }

    fn flags(&self, range: std::ops::Range<usize>, top: i32) {
        for (row, i) in range.enumerate() {
            let (key, label, tip) = FLAGS[i];
            let state = if self.paused(key) {
                None
            } else {
                Some(self.flag(key))
            };
            self.item(
                FIRST_BOOL + i,
                [14, top + row as i32 * 35, 520, 34],
                label,
                Toggle(state),
                tip,
            );
        }
    }

    fn refresh(&self) {
        self.initializing.set(true);
        for widget in self.controls.borrow_mut().values_mut() {
            widget.active = false;
        }
        let mut left = 10;
        for (i, label) in TABS.iter().enumerate() {
            let width = [89, 94, 70, 66, 89, 120][i];
            self.item(
                i + 1,
                [left, 8, width, 34],
                label,
                Tab(self.page.get() == i + 1),
                "",
            );
            left += width;
        }
        match self.page.get() {
            PROVIDER => self.providers(),
            SHORTCUTS => self.shortcuts(),
            VOICE => self.voice(),
            APPS => self.apps(),
            PRIVACY => {
                self.flags(3..10, 57);
                self.flags(11..12, 302);
                self.item(
                    CLEAR_NAMES,
                    [15, 342, 242, 34],
                    "Clear confirmed speaker names",
                    Action,
                    "Erase only saved meeting speaker names from this PC.",
                );
                self.item(
                    CLEAR_HISTORY,
                    [267, 342, 255, 34],
                    "Clear local history",
                    Action,
                    "Erase saved app names, people and website domains from this PC.",
                );
            }
            DOWNLOADS => self.packs(),
            _ => {}
        }
        if self.page.get() == DOWNLOADS && !self.setup.borrow().queue.is_empty() {
            self.item(STATUS, [19, 394, 510, 25], &self.status.borrow(), Note, "");
        } else {
            self.item(STATUS, [17, 392, 328, 50], &self.status.borrow(), Note, "");
            self.item(
                CANCEL,
                [354, 402, 80, 34],
                "Cancel",
                Action,
                "Discard unsaved settings (Esc)",
            );
            if self.editor.get() == vocabulary::Page::Closed {
                self.item(
                    SAVE,
                    [444, 402, 86, 34],
                    "Save",
                    if self.page.get() == DOWNLOADS && !self.setup.borrow().plan.packs.is_empty() {
                        Action
                    } else {
                        Primary
                    },
                    "Apply changes and close",
                );
            }
        }
        self.finish_layout();
        self.initializing.set(false);
    }

    fn focus(&self, id: usize) {
        // SAFETY: focus stays inside the explicitly opened modal window.
        unsafe {
            if IsWindowVisible(self.hwnd) != 0 && GetForegroundWindow() == self.hwnd {
                SetFocus(self.child(id));
            }
        }
    }

    fn change_page(&self, page: usize) {
        self.capture.set(None);
        if self.running_install() {
            if page != DOWNLOADS {
                self.note("Finish or stop the installation first.");
            }
            return;
        }
        self.stop_background();
        self.close_editor();
        self.page.set(page);
        self.note("");
        if page == DOWNLOADS {
            self.check_packs();
        }
        self.refresh();
        self.focus(page);
        if page == PROVIDER {
            self.check_provider(false);
        }
    }

    fn shortcuts(&self) {
        for (id, key, default, top, label) in [
            (
                TYPE_KEY,
                "TypeShortcut",
                "Ctrl + Space",
                68,
                "Open command bar",
            ),
            (
                VOICE_KEY,
                "VoiceShortcut",
                "Ctrl + Shift + Space",
                118,
                "Talk to Glide",
            ),
        ] {
            self.caption(id, top, label);
            let value = self.value(key);
            let display = if self.capture.get() == Some(id) {
                "Press a shortcut…"
            } else if value.is_empty() {
                default
            } else {
                &value
            };
            self.item(
                id,
                [236, top, 294, 36],
                display,
                Action,
                "Click, then press the complete key combination. Esc cancels.",
            );
        }
        self.flags(0..1, 173);
        self.flags(10..11, 208);
        self.item(
            RESET_KEYS,
            [17, 273, 166, 34],
            "Restore shortcuts",
            Action,
            "Use the default keyboard shortcuts.",
        );
        self.item(302,[20,320,506,46],"Choose a shortcut and press the keys together. For letters and numbers use two modifiers, such as Ctrl + Shift + G.",Note,"");
    }

    fn record(&self, id: usize, vk: u16) {
        if vk == VK_ESCAPE {
            self.capture.set(None);
            self.note("");
            self.refresh();
            return;
        }
        if matches!(vk, VK_CONTROL | VK_MENU | VK_SHIFT | VK_LWIN | VK_RWIN) {
            return;
        }
        // SAFETY: read only the modifier state for the key the user is recording.
        let held = |key: u16| unsafe { GetKeyState(key as i32) < 0 };
        let mut keys = Vec::new();
        for (key, label) in [(VK_CONTROL, "Ctrl"), (VK_SHIFT, "Shift"), (VK_MENU, "Alt")] {
            if held(key) {
                keys.push(label.to_owned());
            }
        }
        let key = match vk {
            VK_SPACE => "Space".to_owned(),
            VK_F1..=VK_F11 => format!("F{}", vk - VK_F1 + 1),
            48..=57 | 65..=90 => (vk as u8 as char).to_string(),
            _ => String::new(),
        };
        keys.push(key);
        let name = keys.join(" + ");
        let Some((mods, key)) = shortcut::parse(&name).filter(|_| !held(VK_LWIN) && !held(VK_RWIN))
        else {
            self.note(
                "Use Ctrl or Alt with Space, a function key, or another modifier and a letter.",
            );
            return;
        };
        let (setting, other, default) = if id == TYPE_KEY {
            ("TypeShortcut", "VoiceShortcut", "Ctrl + Shift + Space")
        } else {
            ("VoiceShortcut", "TypeShortcut", "Ctrl + Space")
        };
        let other = self.value(other);
        if shortcut::parse(if other.is_empty() { default } else { &other }) == Some((mods, key)) {
            self.note("Choose a different shortcut for each action.");
            return;
        }
        // SAFETY: the bar is suspended. Reserve briefly to detect conflicts and
        // release before the application resumes its normal registrations.
        unsafe {
            if RegisterHotKey(self.hwnd, 1, mods | MOD_NOREPEAT, key) == 0 {
                self.note("That shortcut is already in use. Try another.");
                return;
            }
            UnregisterHotKey(self.hwnd, 1);
        }
        self.draft.borrow_mut()[setting] = json!(name);
        self.capture.set(None);
        self.note("");
        self.refresh();
    }

    fn voice(&self) {
        let mode = self.value("VoiceMode");
        let model = match mode.as_str() {
            "" => "Best installed",
            "fast" => "Vosk · English",
            m if m.starts_with("turbo-") => "Whisper Turbo",
            _ => "Whisper Small",
        };
        self.caption(ENGINE, 66, "Speech recognition");
        self.item(
            ENGINE,
            [211, 66, 318, 35],
            model,
            Choice,
            "Select a local model. Install missing models in Downloads.",
        );
        self.caption(LANGUAGE, 112, "Spoken language");
        let language = match mode.as_str() {
            "en" | "turbo-en" | "fast" => "English",
            "no" | "turbo-no" => "Norwegian",
            _ => "Automatic",
        };
        self.item(
            LANGUAGE,
            [211, 112, 318, 35],
            language,
            Choice,
            "Whisper supports automatic language detection.",
        );
        self.flags(1..3, 171);
        self.item(
            GET_VOICE,
            [17, 273, 210, 34],
            "Download speech models",
            Action,
            "Manage recognition and reply voices.",
        );
        let pack = match mode.as_str() {
            "" => None,
            "fast" => Some(downloads::Pack::Vosk),
            m if m.starts_with("turbo-") => Some(downloads::Pack::WhisperTurbo),
            _ => Some(downloads::Pack::WhisperSmall),
        };
        if let Some(missing) = pack.filter(|p| !downloads::installed(*p, self.dir)) {
            self.item(
                303,
                [20, 324, 500, 44],
                &format!("Install {} to use this speech setting.", missing.name()),
                Note,
                "",
            );
        }
    }

    fn choose_voice(&self, id: usize) {
        let previous = self.value("VoiceMode");
        let lang = previous.trim_start_matches("turbo-");
        let lang = if matches!(lang, "no" | "en") {
            lang
        } else {
            "auto"
        };
        let mode = if id == ENGINE {
            match self.select(
                id,
                &[
                    "Best installed",
                    "Whisper Turbo",
                    "Whisper Small",
                    "Vosk · English",
                ],
            ) {
                Some(0) => Value::Null,
                Some(1) => json!(format!("turbo-{lang}")),
                Some(2) => json!(lang),
                Some(3) => json!("fast"),
                _ => return,
            }
        } else {
            let Some(i) = self.select(id, &["Automatic", "English", "Norwegian"]) else {
                return;
            };
            if previous == "fast" && i == 1 {
                return;
            }
            if previous.is_empty() && i == 0 {
                return;
            }
            let lang = ["auto", "en", "no"][i];
            let turbo = previous.starts_with("turbo-")
                || ((previous.is_empty() || previous == "fast")
                    && downloads::installed(downloads::Pack::WhisperTurbo, self.dir));
            if turbo {
                json!(format!("turbo-{lang}"))
            } else {
                json!(lang)
            }
        };
        self.draft.borrow_mut()["VoiceMode"] = mode;
        self.refresh();
    }

    fn command(&self, id: usize) {
        if self.initializing.get() || self.closing.get() {
            return;
        }
        if self.capture.take().is_some() {
            self.refresh();
        }
        match id {
            PROVIDER..=DOWNLOADS => self.change_page(id),
            CANCEL => self.cancel(),
            SAVE if self.editor.get() != vocabulary::Page::Closed => {}
            SAVE => {
                if self.running_install() {
                    self.note("Finish or stop installation before saving.");
                    return;
                }
                match self.save_provider() {
                    Ok(()) => self.exit.set(Some(true)),
                    Err(err) => {
                        if self.page.get() != PROVIDER {
                            self.stop_background();
                            self.page.set(PROVIDER);
                            self.refresh();
                            self.focus(PROVIDER);
                        }
                        self.note(&err);
                    }
                }
            }
            TYPE_KEY | VOICE_KEY => {
                self.capture.set(Some(id));
                self.refresh();
            }
            RESET_KEYS => {
                let mut p = self.draft.borrow_mut();
                p["TypeShortcut"] = json!("");
                p["VoiceShortcut"] = json!("");
                drop(p);
                self.note("");
                self.refresh();
            }
            ENGINE | LANGUAGE => self.choose_voice(id),
            GET_VOICE => self.change_page(DOWNLOADS),
            CLEAR_NAMES => {
                if self.confirm("Clear saved speaker names from this PC? This cannot be undone.") {
                    self.note(
                        &crate::transcript::clear_names()
                            .err()
                            .unwrap_or_else(|| "Saved speaker names cleared.".into()),
                    );
                }
            }
            CLEAR_HISTORY => {
                if self.confirm("Clear Glide’s saved app, people and site history from this PC? This cannot be undone.") {
                    self.note(
                        &crate::memory::Memory::clear_saved()
                            .err()
                            .unwrap_or_else(|| "Local history cleared.".into()),
                    );
                }
            }
            n if (FIRST_BOOL..FIRST_BOOL + FLAGS.len()).contains(&n) => {
                let key = FLAGS[n - FIRST_BOOL].0;
                if !self.paused(key) {
                    let value = !self.flag(key);
                    self.draft.borrow_mut()[key] = json!(value);
                    if key == "AnonymousMode" && value {
                        self.close_editor();
                        self.discovered.borrow_mut().clear();
                        self.set_text(apps::ADDRESS, "");
                        self.mailbox.set(0);
                    }
                    self.refresh();
                }
            }
            _ if self.page.get() == PROVIDER => self.provider_command(id),
            _ if self.page.get() == APPS => self.app_command(id),
            _ if self.page.get() == DOWNLOADS => self.install(id),
            _ => {}
        }
    }

    fn cancel(&self) {
        self.closing.set(true);
        if self.running_install() {
            self.stop_install();
        } else {
            self.exit.set(Some(false));
        }
    }

    fn run(&self, mut before_install: impl FnMut(downloads::Pack)) -> Result<bool, String> {
        // SAFETY: this explicit settings window owns the message queue on this
        // thread. The timer polls worker results, never the user's desktop.
        unsafe {
            if SetTimer(self.hwnd, 1, 90, None) == 0 {
                return Err("Couldn’t start settings.".into());
            }
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
            self.focus(self.page.get());
            if self.page.get() == PROVIDER {
                self.check_provider(false);
            }
            let mut msg = MSG::default();
            while self.exit.get().is_none() && !self.failure.get() {
                // Keep the controller borrow on this stack, outside Win32 callbacks.
                self.prepare_install(&mut before_install);
                match GetMessageW(&mut msg, null_mut(), 0, 0) {
                    -1 => return Err("Couldn’t read settings events.".into()),
                    0 => return Ok(false),
                    _ => {}
                }
                if matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    let vk = msg.wParam as u16;
                    if let Some(id) = self.capture.get() {
                        if msg.lParam & (1 << 30) == 0 {
                            self.record(id, vk);
                        }
                        continue;
                    }
                    match vk {
                        VK_ESCAPE => {
                            self.cancel();
                            continue;
                        }
                        VK_TAB if IsDialogMessageW(self.hwnd, &msg) != 0 => continue,
                        VK_RETURN if IsChild(self.hwnd, msg.hwnd) != 0 => {
                            if msg.lParam & (1 << 30) == 0 {
                                let id = GetDlgCtrlID(msg.hwnd) as usize;
                                if id == apps::ADDRESS {
                                    self.command(apps::ADD_MAIL);
                                } else if let Some(action) = vocabulary::enter(id) {
                                    self.command(action);
                                } else if self.is_edit(id) {
                                    self.command(SAVE);
                                } else {
                                    SendMessageW(msg.hwnd, BM_CLICK, 0, 0);
                                }
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if self.failure.get() {
                Err("Couldn’t display all settings controls.".into())
            } else {
                Ok(self.exit.get() == Some(true))
            }
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: only with_panel binds the stack reference on this thread, and
    // removes it before the window is destroyed. Windows owns callback inputs.
    unsafe {
        let Some(panel) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Panel).as_ref() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            crate::ui::OPEN => {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            WM_CLOSE => panel.cancel(),
            WM_DESTROY => panel.exit.set(Some(false)),
            WM_TIMER if wp == 1 => panel.poll(),
            WM_COMMAND if lp != 0 => {
                let id = wp & 0xffff;
                if panel.child(id) == lp as HWND {
                    let active = panel.controls.borrow().get(&id).is_some_and(|c| c.active);
                    if wp >> 16 == BN_CLICKED as usize && active {
                        panel.command(id);
                    } else if wp >> 16 == EN_CHANGE as usize && !panel.initializing.get() {
                        panel.edited_field(id);
                    } else if matches!((wp >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            WM_PAINT => panel.paint(),
            WM_ERASEBKGND => return 1,
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                return panel.colors(wp as HDC, msg == WM_CTLCOLOREDIT);
            }
            WM_DRAWITEM if lp != 0 => {
                panel.draw(&*(lp as *const DRAWITEMSTRUCT));
                return 1;
            }
            WM_MEASUREITEM if wp == 0 && lp != 0 => {
                let item = &mut *(lp as *mut MEASUREITEMSTRUCT);
                item.itemHeight = panel.px(34) as u32;
                item.itemWidth = panel.px(320) as u32;
                return 1;
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => panel.theme(),
            WM_DPICHANGED if lp != 0 => {
                panel.dpi.set((wp & 0xffff) as i32);
                panel.layout(*(lp as *const RECT), false);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    0
}

fn with_panel(
    profile: &mut Value,
    dir: &Path,
    run: impl FnOnce(&Panel) -> Result<bool, String>,
) -> Result<bool, String> {
    if !profile.is_object() {
        return Err("Glide couldn’t read your settings.".into());
    }
    // SAFETY: the class lives for the process. The stack-bound panel is used
    // only after binding and its Drop handler releases Windows resources.
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err("Couldn’t initialize Glide settings.".into());
        }
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS,
            w!("Glide settings"),
            STYLE,
            point.x,
            point.y,
            1,
            1,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err("Couldn’t open Glide settings.".into());
        }
        let panel = Panel {
            hwnd,
            dir,
            draft: RefCell::new(profile.clone()),
            page: Cell::new(PROVIDER),
            exit: Cell::new(None),
            dpi: Cell::new(GetDpiForWindow(hwnd).max(96) as i32),
            contrast: Cell::new(false),
            fonts: Cell::new([null_mut(); 2]),
            tips: widgets::tips(hwnd, instance),
            controls: RefCell::new(BTreeMap::new()),
            menu: RefCell::new(vec![]),
            capture: Cell::new(None),
            failure: Cell::new(false),
            status: RefCell::new(String::new()),
            job: RefCell::new(None),
            setup: RefCell::default(),
            closing: Cell::new(false),
            provider: Cell::new(providers::Source::read(profile)),
            gateway_models: RefCell::default(),
            local_models: RefCell::default(),
            edited: Cell::new(false),
            initializing: Cell::new(true),
            mailbox: Cell::new(0),
            favorite: Cell::new(0),
            discovered: RefCell::new(vec![]),
            service: Cell::new(0),
            editor: Cell::new(vocabulary::Page::Closed),
        };
        let data = (&panel as *const Panel) as isize;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, data);
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != data {
            return Err("Couldn’t bind Glide settings.".into());
        }
        panel.theme();
        panel.layout(info.rcWork, true);
        if panel.failure.get() {
            return Err("Couldn’t display Glide settings.".into());
        }
        let save = run(&panel)?;
        if save {
            let mut draft = panel.draft.take();
            crate::aliases::respect_anonymity(profile, &mut draft);
            *profile = draft;
        }
        Ok(save)
    }
}

impl Drop for Panel<'_> {
    fn drop(&mut self) {
        self.stop_background();
        // SAFETY: callbacks can no longer reach this object after clearing
        // GWLP_USERDATA. DestroyWindow releases tooltip and child handles.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
            for font in self.fonts.get() {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
        }
    }
}

pub fn show(
    profile: &mut Value,
    dir: &Path,
    downloads: bool,
    before_install: impl FnMut(downloads::Pack),
) -> Result<bool, String> {
    with_panel(profile, dir, |panel| {
        if downloads {
            panel.change_page(DOWNLOADS);
        }
        panel.run(before_install)
    })
}

#[test]
fn hidden_tabs_have_unique_controls_and_cancel_drops_edits() {
    let original = json!({"AnonymousMode":false,"Context":true,"RecentChat":true,"ShareWindow":true,
        "VoiceShortcut":"Ctrl + Shift + G","Unknown":123,"AutoDraft":false});
    let mut p = original.clone();
    for commit in [false, true] {
        let result = with_panel(&mut p, Path::new(""), |ui| {
            for page in [SHORTCUTS, VOICE, APPS, PRIVACY, DOWNLOADS, PROVIDER] {
                ui.command(page);
                let mut seen = std::collections::HashSet::new();
                // SAFETY: only inspect our own hidden, unregistered controls.
                unsafe {
                    assert_eq!(IsWindowVisible(ui.hwnd), 0);
                    let mut child = GetWindow(ui.hwnd, GW_CHILD);
                    while !child.is_null() {
                        let id = GetDlgCtrlID(child) as usize;
                        assert!(seen.insert(id));
                        assert!(ui.controls.borrow().contains_key(&id));
                        assert_eq!(child, ui.child(id));
                        child = GetWindow(child, GW_HWNDNEXT);
                    }
                }
                assert_eq!(seen.len(), ui.controls.borrow().len());
                assert!(!ui.failure.get());
            }
            ui.command(PRIVACY);
            assert!(!ui.flag("RememberApps") && !ui.flag("RememberRecent"));
            ui.command(FIRST_BOOL + 8);
            ui.command(FIRST_BOOL + 4);
            assert!(ui.paused("RememberApps") && ui.paused("RememberRecent"));
            for i in [3, 6, 7, 8, 9, 11] {
                ui.command(FIRST_BOOL + i);
            }
            assert!(ui.flag("RememberApps") && !ui.flag("RememberRecent"));
            assert!(ui.paused("RecentChat") && ui.paused("ShareWindow"));
            assert!(ui.flag("RecentChat") && ui.flag("ShareWindow") && ui.flag("AutoDraft"));
            ui.command(SHORTCUTS);
            ui.command(RESET_KEYS);
            ui.command(if commit { SAVE } else { CANCEL });
            Ok(ui.exit.get() == Some(true))
        })
        .unwrap();
        assert_eq!(result, commit);
        if !commit {
            assert_eq!(p, original);
        }
    }
    assert_eq!(p["Unknown"], 123);
    assert_eq!(p["VoiceShortcut"], "");
    assert_eq!(p["AutoDraft"], true);
    assert!(p.get("AutoAsk").is_none());
}
