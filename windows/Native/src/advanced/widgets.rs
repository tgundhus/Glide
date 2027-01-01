//! Standard edit and button controls keep IME, password masking, keyboard
//! navigation and accessible names. The dark palette is optional in high contrast.
use super::*;
use windows_sys::Win32::{
    Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
    UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
};

#[derive(Clone, Copy)]
pub(super) enum Style {
    Tab(bool),
    Action,
    Disabled,
    Heading,
    Primary,
    Choice,
    Toggle(Option<bool>),
    Note,
    Caption,
    Field(usize, bool),
}

pub(super) struct Control {
    pub(super) active: bool,
    style: Style,
    title: String,
    tip: Vec<u16>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub(super) fn tips(hwnd: HWND, instance: HINSTANCE) -> HWND {
    // SAFETY: a tooltip window is owned by its parent on this thread.
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES,
        });
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            TOOLTIPS_CLASSW,
            null(),
            WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
            0,
            0,
            0,
            0,
            hwnd,
            null_mut(),
            instance,
            null(),
        )
    }
}

impl Panel<'_> {
    pub(super) fn child(&self, id: usize) -> HWND {
        // SAFETY: all child controls have distinct IDs in this panel.
        unsafe { GetDlgItem(self.hwnd, id as i32) }
    }

    pub(super) fn set_text(&self, id: usize, text: &str) {
        let handle = self.child(id);
        if !handle.is_null() {
            // SAFETY: the control copies the NUL-terminated label synchronously.
            unsafe {
                SetWindowTextW(handle, wide(text).as_ptr());
            }
        }
    }

    pub(super) fn text(&self, id: usize) -> String {
        let handle = self.child(id);
        if handle.is_null()
            || matches!(
                self.controls.borrow().get(&id).map(|v| v.style),
                Some(Field(_, true))
            )
        {
            return String::new();
        }
        // SAFETY: the limit includes room for the NUL. Secrets never use this accessor.
        unsafe {
            let limit = if id == vocabulary::INPUT { 4097 } else { 4096 };
            let mut data = vec![0; GetWindowTextLengthW(handle).clamp(0, limit) as usize + 1];
            let n = GetWindowTextW(handle, data.as_mut_ptr(), data.len() as i32);
            let raw = String::from_utf16_lossy(&data[..n as usize]);
            if id == vocabulary::INPUT {
                raw
            } else {
                raw.trim().into()
            }
        }
    }

    pub(super) fn is_edit(&self, id: usize) -> bool {
        self.controls
            .borrow()
            .get(&id)
            .is_some_and(|c| matches!(c.style, Field(..)))
    }

    pub(super) fn note(&self, text: &str) {
        *self.status.borrow_mut() = text.into();
        self.set_text(STATUS, text);
    }

    pub(super) fn caption(&self, id: usize, top: i32, text: &str) {
        self.item(id + 1000, [20, top + 8, 149, 26], text, Caption, "");
    }

    pub(super) fn item(
        &self,
        id: usize,
        [x, y, w, h]: [i32; 4],
        text: &str,
        style: Style,
        tip: &str,
    ) {
        let mut hwnd = self.child(id);
        let creation = hwnd.is_null();
        let name = match style {
            Toggle(state) => format!(
                "{text}, {}",
                match state {
                    Some(true) => "On",
                    Some(false) => "Off",
                    None => "Paused",
                }
            ),
            _ => text.to_owned(),
        };
        // SAFETY: all handles are owned by this modal window. Tooltip text
        // lives in the controls map until the tooltip is updated or destroyed.
        unsafe {
            if creation {
                let (class, flags) = match style {
                    Note | Caption | Heading => (w!("STATIC"), 0),
                    Field(_, false) if matches!(id, vocabulary::PROMPT | vocabulary::INPUT) => (
                        w!("EDIT"),
                        WS_TABSTOP
                            | WS_VSCROLL
                            | ES_MULTILINE as u32
                            | ES_AUTOVSCROLL as u32
                            | if id == vocabulary::PROMPT {
                                ES_READONLY as u32
                            } else {
                                0
                            },
                    ),
                    Field(_, secret) => (
                        w!("EDIT"),
                        WS_TABSTOP
                            | ES_AUTOHSCROLL as u32
                            | if secret { ES_PASSWORD as u32 } else { 0 },
                    ),
                    _ => (w!("BUTTON"), WS_TABSTOP | BS_OWNERDRAW as u32),
                };
                hwnd = CreateWindowExW(
                    0,
                    class,
                    wide(&name).as_ptr(),
                    WS_CHILD | flags,
                    0,
                    0,
                    0,
                    0,
                    self.hwnd,
                    id as HMENU,
                    GetModuleHandleW(null()),
                    null(),
                );
                if hwnd.is_null() {
                    self.failure.set(true);
                    return;
                }
                if let Field(limit, _) = style {
                    SendMessageW(hwnd, EM_SETLIMITTEXT, limit, 0);
                }
            } else if !matches!(style, Field(..)) {
                self.set_text(id, &name);
            }
            let mut control = Control {
                active: true,
                style,
                title: text.into(),
                tip: wide(tip),
            };
            if !self.tips.is_null() && !tip.is_empty() {
                let info = TTTOOLINFOW {
                    cbSize: size_of::<TTTOOLINFOW>() as u32,
                    uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                    hwnd: self.hwnd,
                    uId: hwnd as usize,
                    lpszText: control.tip.as_mut_ptr(),
                    ..Default::default()
                };
                SendMessageW(
                    self.tips,
                    if creation {
                        TTM_ADDTOOLW
                    } else {
                        TTM_UPDATETIPTEXTW
                    },
                    0,
                    (&info as *const _) as isize,
                );
            }
            self.controls.borrow_mut().insert(id, control);
            EnableWindow(hwnd, i32::from(!matches!(style, Toggle(None) | Disabled)));
            SendMessageW(
                hwnd,
                WM_SETFONT,
                self.fonts.get()[usize::from(matches!(style, Heading))] as usize,
                0,
            );
            SetWindowPos(
                hwnd,
                HWND_BOTTOM,
                self.px(x),
                self.px(y),
                self.px(w),
                self.px(h),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            InvalidateRect(hwnd, null(), 0);
        }
    }

    pub(super) fn finish_layout(&self) {
        let hidden = self
            .controls
            .borrow()
            .iter()
            .filter_map(|(id, v)| (!v.active).then_some(*id))
            .collect::<Vec<_>>();
        // SAFETY: hiding controls never discards unsaved field values.
        unsafe {
            for id in hidden {
                ShowWindow(self.child(id), SW_HIDE);
            }
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    pub(super) fn select<S: AsRef<str>>(&self, anchor: usize, options: &[S]) -> Option<usize> {
        if options.is_empty() || !self.menu.borrow().is_empty() {
            return None;
        }
        let labels: Vec<_> = options.iter().map(|s| s.as_ref().to_string()).collect();
        *self.menu.borrow_mut() = labels.clone();
        // SAFETY: TrackPopupMenu is synchronous. Only numeric item IDs are
        // passed to Windows for owner drawing. The panel owns the backing labels.
        let choice = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                self.menu.borrow_mut().clear();
                return None;
            }
            for (i, name) in labels.iter().enumerate() {
                if self.contrast.get() {
                    AppendMenuW(
                        menu,
                        MF_STRING,
                        i + 1,
                        wide(&name.replace('&', "&&")).as_ptr(),
                    );
                } else {
                    AppendMenuW(menu, MF_OWNERDRAW, i + 1, null());
                }
            }
            let mut rect = RECT::default();
            GetWindowRect(self.child(anchor), &mut rect);
            let id = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                rect.left,
                rect.bottom,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(menu);
            id as usize
        };
        self.menu.borrow_mut().clear();
        choice.checked_sub(1).filter(|&i| i < options.len())
    }

    pub(super) fn confirm(&self, question: &str) -> bool {
        // SAFETY: parented and synchronous. Default to leaving saved data intact.
        unsafe {
            MessageBoxW(
                self.hwnd,
                wide(question).as_ptr(),
                w!("Glide settings"),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
            ) == IDYES
        }
    }

    pub(super) fn px(&self, n: i32) -> i32 {
        (n * self.dpi.get() + 48) / 96
    }

    pub(super) fn theme(&self) {
        let mut info = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: Windows receives exact buffer lengths for both scalar settings.
        unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                info.cbSize,
                (&mut info as *mut HIGHCONTRASTW).cast(),
                0,
            );
            self.contrast.set(info.dwFlags & HCF_HIGHCONTRASTON != 0);
            let dark = i32::from(!self.contrast.get());
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&dark as *const i32).cast(),
                size_of::<i32>() as u32,
            );
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ALLCHILDREN,
            );
        }
    }

    pub(super) fn layout(&self, area: RECT, center: bool) {
        let px = |n| self.px(n);
        // SAFETY: child fonts are replaced before the previous GDI objects are
        // released. Positioning never activates or displays a hidden panel.
        unsafe {
            let fonts = [FW_NORMAL, FW_SEMIBOLD].map(|weight| {
                CreateFontW(
                    -px(14),
                    0,
                    0,
                    0,
                    weight as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.into(),
                    OUT_DEFAULT_PRECIS.into(),
                    CLIP_DEFAULT_PRECIS.into(),
                    CLEARTYPE_QUALITY.into(),
                    0,
                    w!("Segoe UI"),
                )
            });
            let previous = self.fonts.replace(fonts);
            let mut frame = RECT {
                right: px(WIDTH),
                bottom: px(HEIGHT),
                ..Default::default()
            };
            AdjustWindowRectExForDpi(&mut frame, STYLE, 0, WS_EX_APPWINDOW, self.dpi.get() as u32);
            let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
            let (x, y) = if center {
                (
                    area.left + (area.right - area.left - w).max(0) / 2,
                    area.top + (area.bottom - area.top - h).max(0) / 2,
                )
            } else {
                (area.left, area.top)
            };
            SetWindowPos(
                self.hwnd,
                null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if !self.tips.is_null() {
                SendMessageW(self.tips, TTM_SETMAXTIPWIDTH, 0, px(340) as isize);
            }
            self.refresh();
            for (&id, control) in self.controls.borrow().iter() {
                let font = fonts[usize::from(matches!(control.style, Heading))];
                SendMessageW(self.child(id), WM_SETFONT, font as usize, 0);
            }
            for font in previous {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
        }
    }

    fn color(&self, system: SYS_COLOR_INDEX, dark: u32) -> u32 {
        if self.contrast.get() {
            // SAFETY: all indices are documented Windows system colors.
            unsafe { GetSysColor(system) }
        } else {
            dark
        }
    }

    pub(super) fn colors(&self, dc: HDC, edit: bool) -> LRESULT {
        // SAFETY: the parent receives the child's paint DC synchronously.
        unsafe {
            SetTextColor(
                dc,
                self.color(COLOR_WINDOWTEXT, if edit { 0xfaf9f8 } else { 0xd8d1cc }),
            );
            let bg = self.color(COLOR_WINDOW, if edit { 0x393634 } else { 0x282524 });
            SetBkColor(dc, bg);
            SetDCBrushColor(dc, bg);
            GetStockObject(DC_BRUSH) as LRESULT
        }
    }

    pub(super) fn draw_progress(&self, dc: HDC, brush: HBRUSH) {
        if self.page.get() != DOWNLOADS {
            return;
        }
        let Some(percent) = self.setup.borrow().percent else {
            return;
        };
        // SAFETY: both handles belong to the current paint. The bar mirrors
        // the current archive or download, whose percentage is also text.
        unsafe {
            let mut bar = RECT {
                left: self.px(19),
                top: self.px(423),
                right: self.px(529),
                bottom: self.px(428),
            };
            SetDCBrushColor(dc, self.color(COLOR_WINDOWTEXT, 0x54504c));
            FillRect(dc, &bar, brush);
            bar.right = bar.left + (bar.right - bar.left) * i32::from(percent) / 100;
            SetDCBrushColor(dc, self.color(COLOR_HIGHLIGHT, 0xffbd97));
            FillRect(dc, &bar, brush);
        }
    }

    pub(super) fn paint(&self) {
        // SAFETY: the parent clips its children. Draw the rounded edit
        // surrounds and dividers only in the invalid region.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut ps);
            let brush = self.colors(dc, false) as HBRUSH;
            FillRect(dc, &ps.rcPaint, brush);
            SetDCBrushColor(dc, self.color(COLOR_WINDOWTEXT, 0x474442));
            for y in [50, 382] {
                FillRect(
                    dc,
                    &RECT {
                        left: self.px(15),
                        top: self.px(y),
                        right: self.px(WIDTH - 15),
                        bottom: self.px(y) + 1,
                    },
                    brush,
                );
            }
            self.draw_progress(dc, brush);
            SelectObject(dc, brush);
            SelectObject(dc, GetStockObject(NULL_PEN));
            for (&id, control) in self.controls.borrow().iter() {
                if control.active && matches!(control.style, Field(..)) {
                    let child = self.child(id);
                    let mut r = RECT::default();
                    GetWindowRect(child, &mut r);
                    MapWindowPoints(null_mut(), self.hwnd, (&mut r as *mut RECT).cast(), 2);
                    InflateRect(&mut r, self.px(9), self.px(7));
                    SetDCBrushColor(
                        dc,
                        self.color(
                            COLOR_WINDOWTEXT,
                            if GetFocus() == child {
                                0xffb592
                            } else {
                                0x54504c
                            },
                        ),
                    );
                    RoundRect(
                        dc,
                        r.left,
                        r.top,
                        r.right,
                        r.bottom,
                        self.px(14),
                        self.px(14),
                    );
                    InflateRect(&mut r, -1, -1);
                    SetDCBrushColor(dc, self.color(COLOR_WINDOW, 0x393634));
                    RoundRect(
                        dc,
                        r.left,
                        r.top,
                        r.right,
                        r.bottom,
                        self.px(12),
                        self.px(12),
                    );
                }
            }
            EndPaint(self.hwnd, &ps);
        }
    }

    pub(super) fn draw(&self, row: &DRAWITEMSTRUCT) {
        let menu = row.CtlType == ODT_MENU;
        let Some((style, title)) = (if menu {
            self.menu
                .borrow()
                .get((row.itemID as usize).wrapping_sub(1))
                .cloned()
                .map(|name| (Action, name))
        } else {
            self.controls
                .borrow()
                .get(&(row.CtlID as usize))
                .map(|v| (v.style, v.title.clone()))
        }) else {
            return;
        };
        let r = row.rcItem;
        let dc = row.hDC;
        let px = |n| self.px(n);
        let hot = row.itemState & (ODS_HOTLIGHT | ODS_SELECTED | ODS_FOCUS) != 0;
        let on = matches!(style, Primary | Tab(true));
        let dim = matches!(style, Toggle(None) | Disabled);
        let fg = if on {
            self.color(COLOR_HIGHLIGHTTEXT, 0x2c1a0f)
        } else if dim {
            self.color(COLOR_GRAYTEXT, 0xbbb1a8)
        } else if hot {
            self.color(COLOR_HIGHLIGHTTEXT, 0xfaf9f8)
        } else {
            self.color(COLOR_WINDOWTEXT, 0xfaf9f8)
        };
        // SAFETY: owner-draw DC and coordinates are valid only during this
        // callback. RestoreDC releases stock brush, pen and font selections.
        unsafe {
            let saved = SaveDC(dc);
            let brush = self.colors(dc, false) as HBRUSH;
            FillRect(dc, &r, brush);
            SelectObject(dc, brush);
            SelectObject(dc, GetStockObject(NULL_PEN));
            if hot || on || (!menu && matches!(style, Choice | Action)) {
                let bg = if on {
                    self.color(COLOR_HIGHLIGHT, 0xffbd97)
                } else if hot {
                    self.color(COLOR_HIGHLIGHT, 0x544e49)
                } else {
                    self.color(COLOR_WINDOW, 0x403c39)
                };
                SetDCBrushColor(dc, bg);
                RoundRect(dc, r.left, r.top, r.right, r.bottom, px(14), px(14));
            }
            SetBkMode(dc, TRANSPARENT as i32);
            let label = |s: &str, left: i32, right: i32, align, color, bold: bool| {
                SelectObject(dc, self.fonts.get()[usize::from(bold)]);
                SetTextColor(dc, color);
                let units: Vec<_> = s.encode_utf16().collect();
                DrawTextW(
                    dc,
                    units.as_ptr(),
                    units.len() as i32,
                    &mut RECT { left, right, ..r },
                    align | DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER | DT_END_ELLIPSIS,
                );
            };
            let left = matches!(style, Toggle(_) | Choice) || menu;
            let suffix = match style {
                Toggle(Some(true)) => "On",
                Toggle(Some(false)) => "Off",
                Toggle(None) => "Paused",
                Choice => "⌄",
                _ => "",
            };
            let padding = match style {
                Toggle(_) => 64,
                Choice => 30,
                _ => 6,
            };
            label(
                &title,
                r.left + px(6),
                r.right - px(padding),
                if left { DT_LEFT } else { DT_CENTER },
                fg,
                on,
            );
            if !suffix.is_empty() {
                let color = if matches!(style, Toggle(Some(true))) {
                    self.color(COLOR_WINDOWTEXT, 0xffc6aa)
                } else {
                    fg
                };
                label(
                    suffix,
                    r.right - px(63),
                    r.right - px(10),
                    DT_RIGHT,
                    color,
                    true,
                );
            }
            if row.itemState & ODS_FOCUS != 0 {
                let mut focus = r;
                InflateRect(&mut focus, -px(2), -px(2));
                DrawFocusRect(dc, &focus);
            }
            RestoreDC(dc, saved);
        }
    }
}
