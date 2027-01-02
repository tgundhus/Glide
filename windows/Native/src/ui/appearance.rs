use super::*;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};

const BG: u32 = 0x282524;
const TEXT: u32 = 0xfaf9f8;
const DIVIDER: u32 = 0x474442;
const BLUE: u32 = 0xce6c3d;

// An unpackaged Win32 edit may have no v6 common-controls manifest. Keep its
// native input method, selection, caret and accessibility, and paint only the
// hint when no text is present. It is never part of the submitted text.
unsafe extern "system" fn hint_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: installed on our edit control. Its parent keeps all selected fonts
    // alive until teardown. No references are stored in the subclass callback.
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(hint_proc), id);
        }
        let result = DefSubclassProc(hwnd, msg, wp, lp);
        if msg == WM_PAINT && GetWindowTextLengthW(hwnd) == 0 {
            let dc = GetDC(hwnd);
            if !dc.is_null() {
                let saved = SaveDC(dc);
                let mut rect = RECT::default();
                GetClientRect(hwnd, &mut rect);
                rect.left = 3;
                SelectObject(dc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(
                    dc,
                    if high_contrast() {
                        GetSysColor(COLOR_WINDOWTEXT)
                    } else {
                        0xc4c0bb
                    },
                );
                DrawTextW(
                    dc,
                    w!("Ask Glide"),
                    -1,
                    &mut rect,
                    DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                RestoreDC(dc, saved);
                ReleaseDC(hwnd, dc);
            }
        }
        result
    }
}

fn high_contrast() -> bool {
    let mut info = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: the system writes at most cbSize bytes into info.
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            (&mut info as *mut HIGHCONTRASTW).cast(),
            0,
        );
    }
    info.dwFlags & HCF_HIGHCONTRASTON != 0
}

impl Panel {
    pub(super) fn hints(&self, instance: HINSTANCE) {
        // SAFETY: tooltips are owned by the panel and all hint strings are static.
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            });
            SetWindowSubclass(self.edit, Some(hint_proc), 1, 0);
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
            if tips.is_null() {
                return;
            }
            self.tips.set(tips);
            let labels = [
                w!("Talk or finish recording"),
                w!("Run"),
                w!("Settings (Ctrl + ,)"),
                w!("Hide (Esc)"),
            ];
            for (button, text) in self.buttons.into_iter().zip(labels) {
                let info = TTTOOLINFOW {
                    cbSize: size_of::<TTTOOLINFOW>() as u32,
                    uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                    hwnd: self.hwnd,
                    uId: button as usize,
                    lpszText: text.cast_mut(),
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
    }

    pub(super) fn px(&self, size: i32) -> i32 {
        (size * self.dpi.get() + 48) / 96
    }

    fn color(&self, system: SYS_COLOR_INDEX, dark: u32) -> u32 {
        if self.contrast.get() {
            // SAFETY: system color indices are documented Win32 constants.
            unsafe { GetSysColor(system) }
        } else {
            dark
        }
    }

    pub(super) fn theme(&self) {
        // SAFETY: these buffers have the precise sizes expected by Windows. DWM
        // attributes are optional. The region also clips layered popup corners.
        unsafe {
            let contrast = high_contrast();
            self.contrast.set(contrast);
            self.scroll.layout(self);
            let dark = i32::from(!contrast);
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&dark as *const i32).cast(),
                size_of::<i32>() as u32,
            );
            SetLayeredWindowAttributes(self.hwnd, 0, if contrast { 255 } else { 241 }, LWA_ALPHA);
            InvalidateRect(self.hwnd, null(), 1);
            for child in [self.edit, self.result].into_iter().chain(self.buttons) {
                InvalidateRect(child, null(), 1);
            }
        }
    }

    pub(super) fn fonts(&self) {
        // SAFETY: all font handles belong to the panel. Old fonts are released
        // only after the edit controls have switched to their replacements.
        unsafe {
            let font = |height, face| {
                CreateFontW(
                    -self.px(height),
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
                    face,
                )
            };
            let fonts = [
                font(15, w!("Segoe UI")),
                font(14, w!("Segoe UI")),
                font(16, w!("Segoe Fluent Icons")),
            ];
            let previous = self.fonts.replace(fonts);
            SendMessageW(self.edit, WM_SETFONT, fonts[0] as usize, 1);
            SendMessageW(self.result, WM_SETFONT, fonts[1] as usize, 1);
            for item in previous {
                if !item.is_null() {
                    DeleteObject(item);
                }
            }
        }
    }

    pub(super) fn place(&self) {
        // SAFETY: Windows fills our stack output buffers. Positioning never activates the panel.
        unsafe {
            let mut point = POINT::default();
            GetCursorPos(&mut point);
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                let work = info.rcWork;
                let center = (work.left + work.right) / 2;
                let old_dpi = self.dpi.get();
                self.layout(center - self.px(WIDTH) / 2, work.top + self.px(14));
                if old_dpi != self.dpi.get() {
                    self.layout(center - self.px(WIDTH) / 2, work.top + self.px(14));
                }
            }
        }
    }

    pub(super) fn layout_input(&self, force: bool) {
        let px = |n| self.px(n);
        // SAFETY: all controls are children of the same panel. Check the button's own
        // style even when the entire bar is hidden between requests.
        unsafe {
            let run = self.buttons[1];
            let setup = self.setup_visible();
            let needed = self.busy.get()
                || self.review.get().is_some()
                || setup
                || GetWindowTextLengthW(self.edit) > 0;
            let visible = GetWindowLongW(run, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            if !force && needed == visible {
                return;
            }
            let action = if self.busy.get() {
                w!("Stop")
            } else if self.review.get().is_some() {
                w!("Continue")
            } else if setup {
                w!("Set up voice and Veya")
            } else {
                w!("Run")
            };
            SetWindowTextW(run, action);
            if !self.tips.get().is_null() {
                let info = TTTOOLINFOW {
                    cbSize: size_of::<TTTOOLINFOW>() as u32,
                    uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                    hwnd: self.hwnd,
                    uId: run as usize,
                    lpszText: action.cast_mut(),
                    ..Default::default()
                };
                SendMessageW(
                    self.tips.get(),
                    TTM_UPDATETIPTEXTW,
                    0,
                    (&info as *const _) as isize,
                );
            }
            let extra = if needed { 0 } else { 36 };
            ShowWindow(run, if needed { SW_SHOWNOACTIVATE } else { SW_HIDE });
            MoveWindow(
                self.edit,
                px(50),
                px(16),
                px(WIDTH - 205 + extra),
                px(22),
                1,
            );
            for (i, button) in self.buttons.iter().enumerate() {
                MoveWindow(
                    *button,
                    px(WIDTH - 150 + if i == 0 { extra } else { i as i32 * 36 }),
                    px(9),
                    px(34),
                    px(34),
                    1,
                );
            }
        }
    }

    pub(super) fn layout(&self, x: i32, y: i32) {
        self.layout_input(true);
        let px = |n| self.px(n);
        // SAFETY: move existing child HWNDs in client coordinates. Ownership of a
        // region passes to Windows only when SetWindowRgn succeeds.
        unsafe {
            let expanded = GetWindowTextLengthW(self.result) > 0;
            let mut height = HEIGHT;
            if expanded {
                let width = px(WIDTH - 32);
                MoveWindow(self.result, px(16), px(HEIGHT + 9), width, px(24), 0);
                let lines = (SendMessageW(self.result, EM_GETLINECOUNT, 0, 0) as i32).clamp(1, 8);
                let text_height = lines * 19 + 3;
                MoveWindow(
                    self.result,
                    px(16),
                    px(HEIGHT + 9),
                    width,
                    px(text_height),
                    1,
                );
                height += text_height + 20;
            }
            ShowWindow(
                self.result,
                if expanded { SW_SHOWNOACTIVATE } else { SW_HIDE },
            );
            self.scroll.layout(self);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let mut top = y;
            let mut left = x;
            let monitor = MonitorFromPoint(
                POINT {
                    x: x + px(WIDTH) / 2,
                    y,
                },
                MONITOR_DEFAULTTONEAREST,
            );
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                top = y.min(info.rcWork.bottom - px(height)).max(info.rcWork.top);
                left = x.min(info.rcWork.right - px(WIDTH)).max(info.rcWork.left);
            }
            let dpi = self.dpi.get();
            SetWindowPos(
                self.hwnd,
                null_mut(),
                left,
                top,
                px(WIDTH),
                px(height),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            // A synchronous WM_DPICHANGED may have performed the final layout.
            if dpi == self.dpi.get() {
                let clip = CreateRoundRectRgn(0, 0, px(WIDTH) + 1, px(height) + 1, px(29), px(29));
                if !clip.is_null() && SetWindowRgn(self.hwnd, clip, 1) == 0 {
                    DeleteObject(clip);
                }
            }
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    pub(super) fn message(&self, text: &str) {
        // Replies, dismissals and new requests supersede even a late startup hint.
        self.setup_hint.take();
        self.display_result(text);
    }

    pub(super) fn display_result(&self, text: &str) {
        let content = wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
        // SAFETY: text stays valid for SetWindowTextW. Keep the draft and result
        // separate so a model response can be selected but never submitted as a command.
        unsafe {
            if text.is_empty() && GetWindowTextLengthW(self.result) == 0 {
                return;
            }
            SetWindowTextW(self.result, content.as_ptr());
            let mut rect = RECT::default();
            GetWindowRect(self.hwnd, &mut rect);
            self.layout(rect.left, rect.top);
        }
    }

    pub(super) fn edit_color(&self, dc: HDC) -> isize {
        // SAFETY: this is Windows' current control DC, and DC_BRUSH is a shared stock object.
        unsafe {
            SetTextColor(dc, self.color(COLOR_WINDOWTEXT, TEXT));
            let bg = self.color(COLOR_WINDOW, BG);
            SetBkColor(dc, bg);
            SetDCBrushColor(dc, bg);
            GetStockObject(DC_BRUSH) as isize
        }
    }

    pub(super) fn paint(&self) {
        // SAFETY: the paint DC is scoped by BeginPaint and EndPaint.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut ps);
            let brush = self.edit_color(dc) as HBRUSH;
            FillRect(dc, &ps.rcPaint, brush);
            let (x, y, size) = (self.px(10), self.px(11), self.px(30));
            if !crate::pointer::mascot::Image::paint(&mut self.mascot.borrow_mut(), dc, x, y, size)
            {
                DrawIconEx(dc, x, y, self.icon, size, size, 0, null_mut(), DI_NORMAL);
            }
            if GetWindowTextLengthW(self.result) > 0 {
                let mut line = RECT {
                    left: self.px(16),
                    top: self.px(HEIGHT - 1),
                    right: self.px(WIDTH - 16),
                    bottom: self.px(HEIGHT),
                };
                SetDCBrushColor(dc, self.color(COLOR_WINDOWTEXT, DIVIDER));
                FillRect(dc, &line, brush);
                if self.busy.get() {
                    line.right = self.px(92);
                    SetDCBrushColor(dc, self.color(COLOR_HIGHLIGHT, BLUE));
                    FillRect(dc, &line, brush);
                }
            }
            EndPaint(self.hwnd, &ps);
        }
    }

    pub(super) fn draw_item(&self, item: &DRAWITEMSTRUCT) {
        let menu = item.CtlType == ODT_MENU;
        let id = if menu { item.itemID } else { item.CtlID } as usize;
        let down = item.itemState & ODS_SELECTED != 0;
        let active = down || item.itemState & (ODS_HOTLIGHT | ODS_FOCUS) != 0;
        let run = !menu && id == RUN && !self.busy.get();
        let label = if menu {
            self.menu_text(id)
        } else {
            match id {
                MIC => "\u{e720}",
                RUN if self.busy.get() => "\u{e71a}",
                RUN if self.review.get().is_some() => "\u{e73e}",
                RUN => "\u{e74a}",
                SETTINGS => "\u{e712}",
                HIDE => "\u{e711}",
                _ => "",
            }
            .to_owned()
        };
        let mut rect = item.rcItem;
        let dc = item.hDC;
        let font = self.fonts.get()[if menu { 1 } else { 2 }];
        // SAFETY: owner-draw objects stay valid for this callback. RestoreDC
        // releases our selections before Windows resumes drawing the control.
        unsafe {
            let saved = SaveDC(dc);
            let brush = self.edit_color(dc) as HBRUSH;
            FillRect(dc, &rect, brush);
            if active || run {
                let bg = match (run, down, active) {
                    (true, true, _) => 0xa95530,
                    (true, false, true) => 0xec8352,
                    (true, ..) => BLUE,
                    (false, true, _) => 0x5b5550,
                    _ => 0x45413e,
                };
                SetDCBrushColor(dc, self.color(COLOR_HIGHLIGHT, bg));
                SetTextColor(dc, self.color(COLOR_HIGHLIGHTTEXT, TEXT));
                SelectObject(dc, brush);
                SelectObject(dc, GetStockObject(NULL_PEN));
                RoundRect(
                    dc,
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    self.px(15),
                    self.px(15),
                );
            }
            if menu && item.itemState & (ODS_DISABLED | ODS_GRAYED) != 0 {
                SetTextColor(dc, self.color(COLOR_GRAYTEXT, 0x969390));
            }
            if !menu && id == RUN && self.busy.get() {
                SetTextColor(dc, self.color(COLOR_WINDOWTEXT, 0x8484ff));
            }
            SetBkMode(dc, TRANSPARENT as i32);
            SelectObject(dc, font);
            if menu {
                rect.left += self.px(12);
                rect.right -= self.px(8);
            }
            let align = if menu { DT_LEFT } else { DT_CENTER };
            DrawTextW(
                dc,
                wide(&label).as_ptr(),
                -1,
                &mut rect,
                DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | align,
            );
            if item.itemState & ODS_FOCUS != 0 {
                DrawFocusRect(dc, &rect);
            }
            RestoreDC(dc, saved);
        }
    }
}
