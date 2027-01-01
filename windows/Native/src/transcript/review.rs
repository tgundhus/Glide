//! A named transcript is a separate opt-in export. Each account has its own
//! unchecked retention control. This window belongs to the meeting thread.
use super::Review;
use std::{
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::*,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::*,
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

const CLASS: PCWSTR = w!("Glide.Native.ReviewSpeakers");
const SAVE: usize = 10;
const CLOSE: usize = 11;
const EDIT: usize = 20;
const REMEMBER: usize = 30;
const WIDTH: i32 = 452;
const ROW: i32 = 68;
const STATUS: usize = 41;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Window {
    hwnd: HWND,
    font: HFONT,
    dpi: i32,
    dark: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: Owned by this thread. Release children before their shared font.
        unsafe {
            DestroyWindow(self.hwnd);
            DeleteObject(self.font);
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: Only integer notifications are stored. Paint messages supply
    // a device context valid for the duration of this callback.
    unsafe {
        match msg {
            WM_CLOSE => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, CLOSE as isize);
                return 0;
            }
            WM_COMMAND
                if wp >> 16 == BN_CLICKED as usize
                    && matches!(wp, SAVE | CLOSE)
                    && lp != 0
                    && GetDlgItem(hwnd, wp as i32) == lp as HWND =>
            {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, wp as isize);
                return 0;
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_ERASEBKGND
                if GetWindowLongPtrW(hwnd, 0) != 0 =>
            {
                let dc = wp as HDC;
                let color = if msg == WM_CTLCOLOREDIT {
                    0x202020
                } else {
                    0x302e2c
                };
                let brush = GetStockObject(DC_BRUSH);
                SetDCBrushColor(dc, color);
                if msg == WM_ERASEBKGND {
                    let mut rect = RECT::default();
                    GetClientRect(hwnd, &mut rect);
                    FillRect(dc, &rect, brush);
                    return 1;
                }
                SetTextColor(dc, 0xf3f3f3);
                SetBkColor(dc, color);
                return brush as isize;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

impl Window {
    fn open(height: i32, title: &str) -> Option<Self> {
        // SAFETY: Class strings are static. Handles and structures are local
        // to this UI thread, with one pointer-sized slot for the theme flag.
        unsafe {
            let module = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: module,
                lpszClassName: CLASS,
                cbWndExtra: size_of::<isize>() as i32,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return None;
            }
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor);
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(
                MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            ) == 0
            {
                return None;
            }
            let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                wide(title).as_ptr(),
                style,
                cursor.x,
                cursor.y,
                1,
                1,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let mut contrast = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as u32,
                ..Default::default()
            };
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&raw mut contrast).cast(),
                0,
            );
            let dark = contrast.dwFlags & HCF_HIGHCONTRASTON == 0;
            let dark_flag = i32::from(dark);
            SetWindowLongPtrW(hwnd, 0, dark_flag as isize);
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const dark_flag).cast(),
                size_of::<i32>() as u32,
            );
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let font = CreateFontW(
                -(14 * dpi / 96),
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
            let panel = Self {
                hwnd,
                font,
                dpi,
                dark,
            };
            let mut rect = RECT {
                right: WIDTH * dpi / 96,
                bottom: height * dpi / 96,
                ..Default::default()
            };
            if AdjustWindowRectExForDpi(&mut rect, style, 0, WS_EX_TOOLWINDOW, dpi as u32) == 0 {
                return None;
            }
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            let area = monitor.rcWork;
            SetWindowPos(
                hwnd,
                HWND_TOP,
                (area.left + area.right - w) / 2,
                (area.top + area.bottom - h) / 2,
                w,
                h,
                SWP_NOACTIVATE,
            );
            if SetTimer(hwnd, 1, 100, None) == 0 {
                return None;
            }
            Some(panel)
        }
    }

    fn item(
        &self,
        class: PCWSTR,
        id: usize,
        style: u32,
        rect: [i32; 4],
        label: &str,
    ) -> Option<HWND> {
        let [x, y, w, h] = rect.map(|n| n * self.dpi / 96);
        // SAFETY: Synchronous calls copy title and keep the font only until
        // the parent destroys the controls. Child IDs are unique.
        unsafe {
            let child = CreateWindowExW(
                0,
                class,
                wide(label).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w,
                h,
                self.hwnd,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            if child.is_null() {
                return None;
            }
            SendMessageW(child, WM_SETFONT, self.font as usize, 0);
            if self.dark {
                SetWindowTheme(child, w!("DarkMode_Explorer"), null());
            }
            Some(child)
        }
    }
}

pub fn review(review: Review, anonymous: Arc<AtomicBool>, no: bool, superseded: &AtomicBool) {
    if !anonymous.load(Ordering::Acquire) {
        let _ = show(&review, &anonymous, no, superseded);
    }
}

fn show(review: &Review, anonymous: &AtomicBool, no: bool, superseded: &AtomicBool) -> Option<()> {
    let tr = |en: &'static str, norwegian: &'static str| if no { norwegian } else { en };
    let rows = review.rows();
    if rows.is_empty() || rows.len() > 4 {
        return None;
    }
    let footer = 12 + ROW * rows.len() as i32;
    let panel = Window::open(
        footer + 102,
        &format!(
            "{} · {}",
            review.app(),
            tr("Review speaker names", "Sjekk talernavn")
        ),
    )?;
    let hwnd = panel.hwnd;
    for (index, row) in rows.iter().enumerate() {
        let i = row.number as usize;
        let y = 12 + index as i32 * ROW;
        let mut label = format!("{} {i}", tr("Speaker", "Taler"));
        if let Some(account) = &row.identity {
            label.push_str(&format!("  ·  {account}"));
            // Long account addresses must be inspectable before the user
            // opts into remembering an alias. Static labels can clip them.
            panel.item(
                w!("EDIT"),
                50 + i,
                WS_TABSTOP | (ES_READONLY | ES_AUTOHSCROLL) as u32,
                [16, y, 420, 20],
                &label,
            )?;
        } else {
            panel.item(w!("STATIC"), 50 + i, 0, [16, y, 420, 20], &label)?;
        }
        let input = panel.item(
            w!("EDIT"),
            EDIT + i,
            WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
            [16, y + 24, 226, 26],
            row.alias.as_deref().unwrap_or(&row.name),
        )?;
        // SAFETY: This is a live edit control. The limit is a count of UTF-16 units.
        unsafe {
            SendMessageW(input, EM_SETLIMITTEXT, 80, 0);
        }
        if row.identity.is_some() {
            let caption = if row.alias.is_some() {
                tr("Update for 90 days", "Oppdater i 90 dager")
            } else {
                tr("Remember for 90 days", "Husk i 90 dager")
            };
            panel.item(
                w!("BUTTON"),
                REMEMBER + i,
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                [252, y + 24, 188, 26],
                caption,
            )?;
        } else {
            panel.item(
                w!("STATIC"),
                60 + i,
                0,
                [252, y + 28, 188, 22],
                tr("This copy only", "Bare denne kopien"),
            )?;
        }
    }
    let status = panel.item(
        w!("STATIC"),
        STATUS,
        0,
        [16, footer, 420, 42],
        tr(
            "Leave a name blank to keep the number. The original transcript stays unchanged.",
            "La navnet stå tomt for å beholde nummeret. Originalen beholdes uendret.",
        ),
    )?;
    let close = panel.item(
        w!("BUTTON"),
        CLOSE,
        WS_TABSTOP,
        [170, footer + 48, 90, 32],
        tr("Skip", "Hopp over"),
    )?;
    let save = panel.item(
        w!("BUTTON"),
        SAVE,
        WS_TABSTOP,
        [270, footer + 48, 166, 32],
        tr("Save named copy", "Lagre kopi med navn"),
    )?;
    if anonymous.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: The message loop runs on the creating thread. The timer wakes
    // an idle dialog when privacy changes. Read only our own bounded edits.
    unsafe {
        if superseded.load(Ordering::Acquire) {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            SetFocus(GetDlgItem(hwnd, (EDIT + rows[0].number as usize) as i32));
        }
        let mut message = MSG::default();
        while !anonymous.load(Ordering::Acquire) && GetMessageW(&mut message, null_mut(), 0, 0) > 0
        {
            if message.message == WM_KEYDOWN {
                if message.wParam == VK_ESCAPE as usize {
                    break;
                }
                if message.wParam == VK_TAB as usize && IsDialogMessageW(hwnd, &message) != 0 {
                    continue;
                }
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
            match SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as usize {
                CLOSE => break,
                SAVE if !anonymous.load(Ordering::Acquire) && IsWindowEnabled(save) != 0 => {
                    let mut names = Vec::new();
                    for row in rows {
                        let i = row.number as usize;
                        let mut text = [0; 81];
                        let size = GetWindowTextW(
                            GetDlgItem(hwnd, (EDIT + i) as i32),
                            text.as_mut_ptr(),
                            text.len() as i32,
                        );
                        let name = String::from_utf16(&text[..size as usize]).ok()?;
                        let remember = row.identity.is_some()
                            && SendMessageW(
                                GetDlgItem(hwnd, (REMEMBER + i) as i32),
                                BM_GETCHECK,
                                0,
                                0,
                            ) == BST_CHECKED as isize;
                        names.push((row.number, name, remember));
                    }
                    match review.confirm(&names) {
                        Ok(true) => break,
                        Ok(false) => {
                            EnableWindow(save, 0);
                            SetWindowTextW(close, wide(tr("Close", "Lukk")).as_ptr());
                            SetWindowTextW(
                                status,
                                wide(tr(
                                    "Copy saved. Couldn’t remember the names.",
                                    "Kopi lagret. Kunne ikke huske navnene.",
                                ))
                                .as_ptr(),
                            );
                        }
                        Err(e) => {
                            let label = if !no {
                                e.as_str()
                            } else if e.starts_with("Use") {
                                "Bruk ulike navn med bokstaver."
                            } else {
                                "Kunne ikke lagre en ny kopi. Sjekk mappen."
                            };
                            SetWindowTextW(status, wide(label).as_ptr());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Some(())
}
