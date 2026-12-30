use super::*;
use windows_sys::Win32::{
    Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
    UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
};

impl Panel<'_> {
    pub(super) fn px(&self, n: i32) -> i32 {
        (n * self.dpi.get() + 48) / 96
    }

    pub(super) fn theme(&self) {
        let mut info = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: system calls receive properly sized buffers. Descendant
        // invalidation covers the controls as well as the background.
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

    fn color(&self, index: SYS_COLOR_INDEX, dark: u32) -> u32 {
        if self.contrast.get() {
            // SAFETY: indices are Windows system color constants.
            unsafe { GetSysColor(index) }
        } else {
            dark
        }
    }

    pub(super) fn layout(&self, area: RECT, center: bool) {
        let px = |n| self.px(n);
        // SAFETY: this panel owns the fonts and all controls. Old fonts
        // are selected only transiently during a synchronous paint.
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
            for previous in self.fonts.replace(fonts) {
                if !previous.is_null() {
                    DeleteObject(previous);
                }
            }
            let mut frame = RECT {
                right: px(WIDTH),
                bottom: px(HEIGHT),
                ..Default::default()
            };
            AdjustWindowRectExForDpi(
                &mut frame,
                STYLE,
                0,
                WS_EX_TOOLWINDOW,
                self.dpi.get() as u32,
            );
            let w = frame.right - frame.left;
            let h = frame.bottom - frame.top;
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
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            for &Row(item, top, ..) in ROWS {
                let (left, width) = match item {
                    More => (10, 210),
                    Cancel => (223, 75),
                    Save => (304, 76),
                    _ => (10, WIDTH - 20),
                };
                let height = if item.heading() {
                    28
                } else if item.command() {
                    32
                } else {
                    30
                };
                MoveWindow(
                    self.child(item),
                    px(left),
                    px(top),
                    px(width),
                    px(height),
                    0,
                );
            }
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ALLCHILDREN,
            );
        }
    }

    pub(super) fn background(&self) {
        // SAFETY: the paint DC is scoped to BeginPaint/EndPaint. DC_BRUSH
        // is a shared Windows stock brush.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut ps);
            let brush = GetStockObject(DC_BRUSH);
            SetDCBrushColor(dc, self.color(COLOR_WINDOW, 0x282524));
            FillRect(dc, &ps.rcPaint, brush);
            SetDCBrushColor(dc, self.color(COLOR_WINDOWTEXT, 0x474442));
            for top in [133, 265, 397] {
                let rule = RECT {
                    left: self.px(18),
                    right: self.px(WIDTH - 18),
                    top: self.px(top),
                    bottom: self.px(top) + 1,
                };
                FillRect(dc, &rule, brush);
            }
            EndPaint(self.hwnd, &ps);
        }
    }

    pub(super) fn draw(&self, hwnd: HWND, dc: HDC, &Row(item, _, title, _): &Row) {
        if dc.is_null() {
            return;
        }
        let px = |n| self.px(n);
        let mut rect = RECT::default();
        // SAFETY: hwnd and its paint DC are borrowed from the control callback.
        // The stock pen and brush are shared. No selected object escapes this DC.
        unsafe {
            let saved = SaveDC(dc);
            GetClientRect(hwnd, &mut rect);
            let (w, h) = (rect.right, rect.bottom);
            let brush = GetStockObject(DC_BRUSH);
            SelectObject(dc, brush);
            SelectObject(dc, GetStockObject(NULL_PEN));
            SetBkMode(dc, TRANSPARENT as i32);
            SetDCBrushColor(dc, self.color(COLOR_WINDOW, 0x282524));
            FillRect(dc, &rect, brush);
            let label = |s: &str, left, right, align, bold, color| {
                let mut bounds = RECT {
                    left,
                    right,
                    ..rect
                };
                let wide: Vec<_> = s.encode_utf16().collect();
                SelectObject(dc, self.fonts.get()[usize::from(bold)]);
                SetTextColor(dc, color);
                DrawTextW(
                    dc,
                    wide.as_ptr(),
                    wide.len() as i32,
                    &mut bounds,
                    align | DT_NOPREFIX | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            };
            let fill = |x, y, width, height, radius, color| {
                SetDCBrushColor(dc, color);
                RoundRect(dc, x, y, x + width, y + height, radius, radius);
            };
            let dim = self.color(COLOR_WINDOWTEXT, 0xcfc5bb);
            let text = self.color(COLOR_WINDOWTEXT, 0xfaf9f8);
            let accent = self.color(COLOR_HIGHLIGHT, 0xffbd97);
            let ink = self.color(COLOR_HIGHLIGHTTEXT, 0x351d0c);
            let disabled = IsWindowEnabled(hwnd) == 0;
            let focused = GetFocus() == hwnd;
            let hover = !disabled && (self.hover.get() == hwnd || focused);
            let down =
                !item.heading() && SendMessageW(hwnd, BM_GETSTATE, 0, 0) & BST_PUSHED as isize != 0;
            let mut fg = if disabled {
                self.color(COLOR_GRAYTEXT, 0xb9aea7)
            } else {
                text
            };
            if item.heading() {
                label(title, px(8), px(141), DT_LEFT, true, dim);
                label(self.detail(item), px(141), w - px(8), DT_RIGHT, false, dim);
            } else {
                if item == Save {
                    let bg = if down {
                        0xf0a072
                    } else if hover {
                        0xffcfb6
                    } else {
                        accent
                    };
                    fill(
                        0,
                        0,
                        w,
                        h,
                        px(14),
                        if self.contrast.get() { accent } else { bg },
                    );
                    fg = ink;
                } else if hover {
                    fill(
                        0,
                        0,
                        w,
                        h,
                        px(14),
                        self.color(COLOR_HIGHLIGHT, if down { 0x55504d } else { 0x403c39 }),
                    );
                    fg = self.color(COLOR_HIGHLIGHTTEXT, text);
                } else if item == More {
                    fg = self.color(COLOR_HOTLIGHT, 0xffc5a7);
                }
                if item.command() {
                    label(
                        if item == More {
                            "All settings & downloads"
                        } else {
                            title
                        },
                        px(8),
                        w - px(8),
                        if item == More { DT_LEFT } else { DT_CENTER },
                        true,
                        fg,
                    );
                } else if disabled {
                    label(item.paused_title(), px(8), w - px(8), DT_LEFT, false, fg);
                } else {
                    let on = self.checked(item);
                    let x = w - px(42);
                    let y = (h - px(18)) / 2;
                    let (track, thumb) = if self.contrast.get() {
                        (
                            fg,
                            GetSysColor(if hover { COLOR_HIGHLIGHT } else { COLOR_WINDOW }),
                        )
                    } else if on {
                        (accent, ink)
                    } else {
                        (0x766f69, text)
                    };
                    fill(x, y, px(34), px(18), px(18), track);
                    fill(
                        x + px(if on { 19 } else { 3 }),
                        y + px(3),
                        px(12),
                        px(12),
                        px(12),
                        thumb,
                    );
                    if item == Toggle {
                        label("Voice shortcut", px(8), x - px(80), DT_LEFT, false, fg);
                        label(
                            if on { "Toggle" } else { "Hold" },
                            x - px(80),
                            x - px(10),
                            DT_RIGHT,
                            true,
                            fg,
                        );
                    } else {
                        label(title, px(8), x - px(10), DT_LEFT, false, fg);
                    }
                }
                if focused {
                    let mut focus = rect;
                    InflateRect(&mut focus, -px(2), -px(2));
                    DrawFocusRect(dc, &focus);
                }
            }
            RestoreDC(dc, saved);
        }
    }
}
