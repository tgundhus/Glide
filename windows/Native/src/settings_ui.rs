//! Temporary, thread-local settings window. Save, All settings and Downloads
//! apply the controls to a copy. Persistence belongs to the controller.
mod paint;

use crate::Prefs;
pub(crate) use paint::{BufferedRow, rounded};
use std::{
    cell::Cell,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

pub enum Outcome {
    Cancel,
    Save(Prefs),
    More(Prefs),
    Downloads(Prefs),
}

pub(crate) const CLASS: PCWSTR = w!("Glide.Native.QuickSettings");
// SS_NOTIFY lets static labels receive mouse messages for their tooltips.
const SS_NOTIFY: u32 = 0x100;
const STYLE: u32 = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
const WIDTH: i32 = 392;
const HEIGHT: i32 = 446;

#[derive(Clone, Copy, PartialEq)]
enum Item {
    Bar,
    Follow,
    Context,
    Anonymous,
    Voice,
    Toggle,
    Review,
    Spoken,
    Provider,
    Auto,
    Recent,
    Share,
    More,
    Downloads,
    Cancel,
    Save,
}
use Item::*;

struct Row(Item, i32, &'static str, PCWSTR);

const ROWS: &[Row] = &[
    Row(
        Bar,
        8,
        "Command bar",
        w!("Saved shortcut. The tray menu shows the active shortcut. Change it in All settings."),
    ),
    Row(
        Follow,
        36,
        "Follow my cursor",
        w!("Keep Glide near the pointer."),
    ),
    Row(
        Context,
        66,
        "Recognize windows",
        w!("Read window controls locally to verify actions. Screenshot sharing is separate."),
    ),
    Row(
        Anonymous,
        96,
        "Anonymous mode",
        w!(
            "Pause saving and reusing names, activity and recent chat. Finding people may take longer. Saved data stays in place. Shared requests and recordings can still contain names."
        ),
    ),
    Row(
        Voice,
        140,
        "Voice",
        w!("Saved shortcut. The tray menu shows the active shortcut. Change it in All settings."),
    ),
    Row(
        Toggle,
        168,
        "Keep listening between commands",
        w!(
            "Press once to start listening and again to stop. Listening pauses during spoken replies and ends after two quiet minutes. Turn this off to hold the shortcut while speaking."
        ),
    ),
    Row(
        Review,
        198,
        "Show transcript first",
        w!(
            "Stop listening after one command so you can edit the transcript. Press Enter to run it."
        ),
    ),
    Row(
        Spoken,
        228,
        "Read answers aloud",
        w!("Read spoken answers in Norwegian or English. Install Reply voices in Downloads."),
    ),
    Row(
        Provider,
        272,
        "AI provider",
        w!("Connect or change your provider in All settings."),
    ),
    Row(
        Auto,
        300,
        "Ask automatically",
        w!(
            "Send eligible unanswered questions to your selected provider without asking first. Your screenshot settings still apply."
        ),
    ),
    Row(
        Recent,
        330,
        "Include recent chat in follow-ups",
        w!(
            "Share up to ten exchanges from the same window with the same provider for five minutes. Anonymous mode pauses this."
        ),
    ),
    Row(
        Share,
        360,
        "Share this window for visual questions",
        w!(
            "Share a single image of the active window with your selected provider for visual questions. Glide checks the window before sharing. Other screens stay private."
        ),
    ),
    Row(
        More,
        404,
        "All settings",
        w!("Save these changes and open all settings, including shortcuts and providers."),
    ),
    Row(
        Downloads,
        404,
        "Downloads",
        w!("Save these changes and open Downloads to manage local models and voices."),
    ),
    Row(Cancel, 404, "Cancel", w!("Discard changes (Esc)")),
    Row(Save, 404, "Save", w!("Save changes and close")),
];

impl Item {
    fn heading(self) -> bool {
        matches!(self, Bar | Voice | Provider)
    }

    fn command(self) -> bool {
        matches!(self, More | Downloads | Cancel | Save)
    }

    fn id(self) -> i32 {
        100 + self as i32
    }

    fn paused_title(self) -> &'static str {
        match self {
            Share => "Window sharing paused while recognition is off",
            Recent => "Recent chat paused in Anonymous mode",
            Spoken => "Install Reply voices in Downloads to hear answers",
            _ => "",
        }
    }
}

struct Panel<'a> {
    hwnd: HWND,
    prefs: &'a Prefs,
    replies_ready: bool,
    dpi: Cell<i32>,
    fonts: Cell<[HFONT; 2]>,
    contrast: Cell<bool>,
    hover: Cell<HWND>,
    exit: Cell<Option<Item>>,
}

impl Panel<'_> {
    fn child(&self, item: Item) -> HWND {
        // SAFETY: the window is owned by this thread and item IDs are unique.
        unsafe { GetDlgItem(self.hwnd, item.id()) }
    }

    fn checked(&self, item: Item) -> bool {
        // SAFETY: checkboxes are standard button controls on this thread.
        unsafe { SendMessageW(self.child(item), BM_GETCHECK, 0, 0) == BST_CHECKED as isize }
    }

    fn outcome(&self) -> Outcome {
        let apply = match self.exit.get() {
            Some(Save) => Outcome::Save,
            Some(More) => Outcome::More,
            Some(Downloads) => Outcome::Downloads,
            _ => return Outcome::Cancel,
        };
        let mut p = self.prefs.clone();
        p.follow = self.checked(Follow);
        p.context = self.checked(Context);
        p.anonymous = self.checked(Anonymous);
        p.voice_toggle = self.checked(Toggle);
        p.review_voice = self.checked(Review);
        p.spoken = self.checked(Spoken);
        p.auto_ask = self.checked(Auto);
        // Disabling a control pauses its effect without changing the saved choice.
        p.recent_chat = self.checked(Recent);
        p.share_window = self.checked(Share);
        apply(p)
    }

    fn availability(&self) {
        for &Row(item, _, title, _) in ROWS {
            let paused = match item {
                Recent => self.checked(Anonymous),
                Share => !self.checked(Context),
                Spoken => !self.replies_ready,
                _ => continue,
            };
            let control = self.child(item);
            // SAFETY: the panel owns the controls and Windows copies the label synchronously.
            unsafe {
                if (IsWindowEnabled(control) == 0) == paused {
                    continue;
                }
                let label = if paused { item.paused_title() } else { title };
                let name: Vec<_> = label.encode_utf16().chain([0]).collect();
                EnableWindow(control, i32::from(!paused));
                SetWindowTextW(control, name.as_ptr());
                InvalidateRect(control, null(), 0);
            }
        }
    }

    fn detail(&self, item: Item) -> &str {
        let p = self.prefs;
        match item {
            Bar if p.type_shortcut.trim().is_empty() => "Ctrl + Space",
            Bar => &p.type_shortcut,
            Voice if p.voice_shortcut.trim().is_empty() => "Ctrl + Shift + Space",
            Voice => &p.voice_shortcut,
            Provider if p.provider_name.trim().is_empty() => "None selected",
            Provider => &p.provider_name,
            _ => "",
        }
    }

    fn controls(&self, instance: HINSTANCE) -> Result<(), String> {
        // SAFETY: controls and tooltips are children/owned windows, destroyed with
        // the panel. The subclass stores only a row index. Hint strings are static.
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            });
            let tips = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                null(),
                WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                self.hwnd,
                null_mut(),
                instance,
                null(),
            );
            if !tips.is_null() {
                SendMessageW(tips, TTM_SETMAXTIPWIDTH, 0, self.px(310) as isize);
            }
            for (i, &Row(item, _, title, tip)) in ROWS.iter().enumerate() {
                let (class, style, name) = if item.heading() {
                    (
                        w!("STATIC"),
                        SS_NOTIFY,
                        format!("{title}, {}", self.detail(item)),
                    )
                } else {
                    let style = if item.command() {
                        BS_PUSHBUTTON
                    } else {
                        BS_AUTOCHECKBOX
                    };
                    (w!("BUTTON"), WS_TABSTOP | style as u32, title.to_owned())
                };
                let name: Vec<_> = name.encode_utf16().chain([0]).collect();
                let child = CreateWindowExW(
                    0,
                    class,
                    name.as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    0,
                    0,
                    0,
                    0,
                    self.hwnd,
                    item.id() as HMENU,
                    instance,
                    null(),
                );
                if child.is_null() || SetWindowSubclass(child, Some(row_proc), i, 0) == 0 {
                    return Err("Glide couldn’t create the settings controls.".into());
                }
                if !tips.is_null() {
                    let info = TTTOOLINFOW {
                        cbSize: size_of::<TTTOOLINFOW>() as u32,
                        uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                        hwnd: self.hwnd,
                        uId: child as usize,
                        lpszText: tip.cast_mut(),
                        ..Default::default()
                    };
                    SendMessageW(
                        tips,
                        TTM_ADDTOOLW,
                        0,
                        (&info as *const TTTOOLINFOW) as isize,
                    );
                }
            }
            let p = self.prefs;
            for (item, checked) in [
                (Follow, p.follow),
                (Context, p.context),
                (Anonymous, p.anonymous),
                (Toggle, p.voice_toggle),
                (Review, p.review_voice),
                (Spoken, p.spoken),
                (Auto, p.auto_ask),
                (Recent, p.recent_chat),
                (Share, p.share_window),
            ] {
                SendMessageW(self.child(item), BM_SETCHECK, usize::from(checked), 0);
            }
            self.availability();
            Ok(())
        }
    }

    fn run(&self) -> Result<Outcome, String> {
        let mut msg = MSG::default();
        // SAFETY: only this explicit open activates the window. Pump on the
        // creating thread. The tray can restore this window without starting a request.
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
            SetFocus(self.child(Follow));
            while self.exit.get().is_none() {
                match GetMessageW(&mut msg, null_mut(), 0, 0) {
                    -1 => return Err("Glide couldn’t read settings events.".into()),
                    0 => return Ok(Outcome::Cancel),
                    _ => {}
                }
                if msg.message == WM_KEYDOWN {
                    match msg.wParam as u16 {
                        VK_ESCAPE => return Ok(Outcome::Cancel),
                        VK_RETURN if IsChild(self.hwnd, msg.hwnd) != 0 => {
                            if msg.lParam & (1 << 30) == 0 {
                                SendMessageW(msg.hwnd, BM_CLICK, 0, 0);
                            }
                            continue;
                        }
                        VK_TAB if IsDialogMessageW(self.hwnd, &msg) != 0 => continue,
                        _ => {}
                    }
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(self.outcome())
    }
}

unsafe extern "system" fn row_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    index: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: the parent installs this callback on its own controls with a
    // constant row index. No raw panel references survive a callback.
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(row_proc), index);
        }
        let data = GetWindowLongPtrW(GetParent(hwnd), GWLP_USERDATA) as *const Panel;
        if let Some(panel) = data.as_ref() {
            match msg {
                WM_ERASEBKGND => return 1,
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut ps);
                    panel.draw(hwnd, dc, &ROWS[index]);
                    EndPaint(hwnd, &ps);
                    return 0;
                }
                WM_PRINTCLIENT => {
                    panel.draw(hwnd, wp as HDC, &ROWS[index]);
                    return 0;
                }
                WM_MOUSEMOVE if panel.hover.replace(hwnd) != hwnd => {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut track);
                    InvalidateRect(hwnd, null(), 0);
                }
                WM_MOUSELEAVE => {
                    if panel.hover.get() == hwnd {
                        panel.hover.set(null_mut());
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
                WM_SETFOCUS | WM_KILLFOCUS | BM_SETSTATE | BM_SETCHECK => {
                    InvalidateRect(hwnd, null(), 0);
                }
                _ => {}
            }
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: with_panel registers a shared reference only during this window's
    // lifetime, on the same thread. Windows supplies the suggested DPI rectangle.
    unsafe {
        let data = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Panel;
        let Some(panel) = data.as_ref() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_COMMAND if wp >> 16 == BN_CLICKED as usize && lp != 0 => {
                if let Some(Row(item, ..)) = ROWS
                    .iter()
                    .find(|r| r.0.id() == (wp & 0xffff) as i32 && panel.child(r.0) == lp as HWND)
                {
                    if item.command() {
                        panel.exit.set(Some(*item));
                    } else if matches!(*item, Anonymous | Context) {
                        panel.availability();
                    }
                }
            }
            crate::ui::OPEN => {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            WM_CLOSE | WM_DESTROY => panel.exit.set(Some(Cancel)),
            WM_ERASEBKGND => return 1,
            WM_PAINT => panel.background(),
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => panel.theme(),
            WM_DPICHANGED if lp != 0 => {
                let frame = *(lp as *const RECT);
                panel.dpi.set((wp & 0xffff) as i32);
                panel.layout(frame, false);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    0
}

fn with_panel<T>(
    prefs: &Prefs,
    replies_ready: bool,
    f: impl FnOnce(&Panel) -> Result<T, String>,
) -> Result<T, String> {
    // SAFETY: the class and procedure have process lifetime. The hidden window
    // and its child controls are destroyed before the stack-bound panel expires.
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
            return Err("Glide couldn’t register settings.".into());
        }
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        );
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
            return Err("Glide couldn’t open settings.".into());
        }
        let panel = Panel {
            hwnd,
            prefs,
            replies_ready,
            dpi: Cell::new(GetDpiForWindow(hwnd).max(96) as i32),
            fonts: Cell::new([null_mut(); 2]),
            contrast: Cell::new(false),
            hover: Cell::new(null_mut()),
            exit: Cell::new(None),
        };
        let data = (&panel as *const Panel) as isize;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, data);
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != data {
            return Err("Glide couldn’t initialize settings.".into());
        }
        panel.theme();
        panel.controls(instance)?;
        panel.layout(monitor.rcWork, true);
        f(&panel)
    }
}

impl Drop for Panel<'_> {
    fn drop(&mut self) {
        // SAFETY: called on the creating thread. Disconnect the callback before
        // destroying controls and only then release the owned fonts.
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

pub fn show(prefs: &Prefs, dir: &std::path::Path) -> Result<Outcome, String> {
    let replies_ready = crate::downloads::installed(crate::downloads::Pack::ReplyVoices, dir);
    with_panel(prefs, replies_ready, |p| p.run())
}

pub fn smoke() -> Result<(), String> {
    let prefs = Prefs::from_settings(None);
    with_panel(&prefs, true, |panel| {
        if panel.checked(Anonymous) && !panel.checked(Auto) && !panel.checked(Share) {
            Ok(())
        } else {
            Err("Glide couldn't initialize the privacy controls.".into())
        }
    })
}

#[test]
fn missing_reply_pack_pauses_playback_without_forgetting_the_preference() {
    let prefs = Prefs {
        spoken: true,
        ..Prefs::from_settings(None)
    };
    with_panel(&prefs, false, |panel| {
        // SAFETY: query a hidden control owned by this test thread.
        assert_eq!(unsafe { IsWindowEnabled(panel.child(Spoken)) }, 0);
        panel.exit.set(Some(Save));
        assert!(matches!(panel.outcome(), Outcome::Save(p) if p.spoken));
        Ok(())
    })
    .unwrap();
}

#[test]
fn settings_navigation_has_distinct_keyboard_buttons_with_full_labels() {
    with_panel(&Prefs::from_settings(None), true, |panel| {
        // SAFETY: inspect only this test's hidden buttons and measure their
        // labels in a memory DC. No physical input or focus changes.
        unsafe {
            let mut frame = RECT::default();
            assert_ne!(GetWindowRect(panel.hwnd, &mut frame), 0);
            for dpi in [96, 120, 144, 168, 192] {
                panel.dpi.set(dpi);
                panel.layout(frame, false);
                let dc = CreateCompatibleDC(null_mut());
                assert!(!dc.is_null());
                let previous = SelectObject(dc, panel.fonts.get()[1]);
                let mut right = None;
                for (item, label) in [
                    (More, "All settings"),
                    (Downloads, "Downloads"),
                    (Cancel, "Cancel"),
                    (Save, "Save"),
                ] {
                    let child = panel.child(item);
                    assert_ne!(GetWindowLongW(child, GWL_STYLE) as u32 & WS_TABSTOP, 0);
                    let code = SendMessageW(child, WM_GETDLGCODE, 0, 0) as u32;
                    assert_ne!(code & DLGC_UNDEFPUSHBUTTON, 0);
                    let mut text = [0; 40];
                    let n = GetWindowTextW(child, text.as_mut_ptr(), text.len() as i32);
                    assert_eq!(String::from_utf16_lossy(&text[..n as usize]), label);
                    let mut bounds = RECT::default();
                    assert_ne!(GetWindowRect(child, &mut bounds), 0);
                    assert!(right.is_none_or(|edge| edge < bounds.left));
                    right = Some(bounds.right);
                    let mut size = SIZE::default();
                    assert_ne!(GetTextExtentPoint32W(dc, text.as_ptr(), n, &mut size), 0);
                    assert!(
                        size.cx + 2 * panel.px(8) <= bounds.right - bounds.left,
                        "{label} at {dpi} DPI"
                    );
                }
                SelectObject(dc, previous);
                DeleteDC(dc);
            }
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn hidden_settings_keep_changes_local_until_saved() {
    let p = Prefs {
        type_shortcut: "Ctrl + Space".into(),
        voice_shortcut: "Ctrl + Shift + G".into(),
        provider_name: "Example".into(),
        anonymous: false,
        voice_toggle: false,
        context: true,
        desktop_mail: true,
        follow: true,
        review_voice: false,
        auto_ask: false,
        recent_chat: true,
        spoken: false,
        share_window: false,
        ..Prefs::from_settings(None)
    };
    for command in [Cancel, Save, More, Downloads] {
        let opens_settings = matches!(command, More | Downloads);
        let result = with_panel(&p, true, |panel| {
            // SAFETY: use only our hidden, unregistered controls. No message loop,
            // physical input, disk or provider access is needed.
            unsafe {
                assert_eq!(IsWindowVisible(panel.hwnd), 0);
                let click = |item| {
                    SendMessageW(panel.child(item), BM_CLICK, 0, 0);
                };
                assert_eq!(panel.detail(Voice), p.voice_shortcut);
                assert_eq!(panel.detail(Provider), p.provider_name);
                click(Anonymous);
                assert_eq!(IsWindowEnabled(panel.child(Recent)), 0);
                assert!(panel.checked(Recent));
                click(Anonymous);
                assert_ne!(IsWindowEnabled(panel.child(Recent)), 0);
                assert!(!panel.checked(Share));
                if opens_settings {
                    click(Share);
                }
                click(Context);
                assert_eq!(IsWindowEnabled(panel.child(Share)), 0);
                assert_eq!(panel.checked(Share), opens_settings);
                click(Context);
                assert_ne!(IsWindowEnabled(panel.child(Share)), 0);
                for item in [Follow, Context, Toggle, Review, Spoken, Anonymous, command] {
                    click(item);
                }
                assert!(panel.exit.get() == Some(command));
                assert_eq!(IsWindowVisible(panel.hwnd), 0);
            }
            Ok(panel.outcome())
        })
        .unwrap();
        let saved = match (command, result) {
            (Cancel, Outcome::Cancel) => continue,
            (More, Outcome::More(saved))
            | (Downloads, Outcome::Downloads(saved))
            | (Save, Outcome::Save(saved)) => saved,
            _ => panic!("wrong settings outcome"),
        };
        assert!(saved.anonymous && saved.recent_chat && saved.voice_toggle && saved.review_voice);
        assert!(!saved.follow && !saved.context && !saved.auto_ask && saved.spoken);
        assert_eq!(saved.share_window, opens_settings);
        assert!(saved.desktop_mail && saved.provider_name == p.provider_name);
    }
    assert!(!p.anonymous && !p.voice_toggle && !p.review_voice && p.follow && p.context);
    assert!(!p.spoken && !p.share_window);
}
