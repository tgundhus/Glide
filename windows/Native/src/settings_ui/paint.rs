use super::*;
use windows_sys::Win32::{
    Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
    UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
};

// Paint at the monitor's native resolution so GDI can hint the glyphs.
// The caller's DC remains usable if Windows cannot allocate a buffer.
pub(crate) struct BufferedRow {
    pub(crate) dc: HDC,
    buffer: isize,
}

impl BufferedRow {
    pub(crate) fn new(target: HDC, rect: &RECT) -> Self {
        let mut dc = null_mut();
        // SAFETY: both DCs are local to this synchronous paint callback.
        let buffer =
            unsafe { BeginBufferedPaint(target, rect, BPBF_COMPATIBLEBITMAP, null(), &mut dc) };
        Self {
            dc: if buffer == 0 { target } else { dc },
            buffer,
        }
    }
}

impl Drop for BufferedRow {
    fn drop(&mut self) {
        if self.buffer != 0 {
            // SAFETY: this is the only owner of the successful paint operation.
            unsafe { EndBufferedPaint(self.buffer, 1) };
        }
    }
}

fn blend(bg: u32, fg: u32, coverage: f32) -> u32 {
    let alpha = (coverage * 255.0).round() as u32;
    let channel = |shift: u32| {
        let a = (bg >> shift) & 255;
        let b = (fg >> shift) & 255;
        ((a * (255 - alpha) + b * alpha + 127) / 255) << shift
    };
    channel(0) | channel(8) | channel(16)
}

// The only fractional pixels are at the four corners. Mirror one quadrant
// over the solid backing color, including when DPI gives an odd diameter.
pub(crate) fn rounded(dc: HDC, rect: RECT, diameter: i32, color: u32, background: u32) {
    let d = diameter
        .min(rect.right - rect.left)
        .min(rect.bottom - rect.top);
    let radius = d as f32 * 0.5;
    // SAFETY: callers supply a borrowed paint DC. The stock brush is shared
    // and the DC clips the corner pixels to the current update region.
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
        for y in 0..d / 2 {
            let dy = radius - y as f32 - 0.5;
            for x in 0..d / 2 {
                let dx = radius - x as f32 - 0.5;
                let coverage = radius + 0.5 - (dx * dx + dy * dy).sqrt();
                if coverage >= 1.0 {
                    break;
                }
                let shade = blend(background, color, coverage.max(0.0));
                for row in [rect.top + y, rect.bottom - 1 - y] {
                    SetPixelV(dc, rect.left + x, row, shade);
                    SetPixelV(dc, rect.right - 1 - x, row, shade);
                }
            }
        }
    }
}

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
            AdjustWindowRectExForDpi(&mut frame, STYLE, 0, WS_EX_APPWINDOW, self.dpi.get() as u32);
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
                    More => (10, 99),
                    Downloads => (115, 102),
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
        // The stock brush is shared. No selected object escapes this DC.
        unsafe {
            GetClientRect(hwnd, &mut rect);
            let row = BufferedRow::new(dc, &rect);
            let dc = row.dc;
            let saved = SaveDC(dc);
            let (w, h) = (rect.right, rect.bottom);
            let brush = GetStockObject(DC_BRUSH);
            SetBkMode(dc, TRANSPARENT as i32);
            let mut background = self.color(COLOR_WINDOW, 0x282524);
            SetDCBrushColor(dc, background);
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
                    let fill = if self.contrast.get() { accent } else { bg };
                    rounded(dc, rect, px(14), fill, background);
                    fg = ink;
                } else if hover {
                    let fill = self.color(COLOR_HIGHLIGHT, if down { 0x55504d } else { 0x403c39 });
                    rounded(dc, rect, px(14), fill, background);
                    background = fill;
                    fg = self.color(COLOR_HIGHLIGHTTEXT, text);
                } else if matches!(item, More | Downloads) {
                    fg = self.color(COLOR_HOTLIGHT, 0xffc5a7);
                }
                if item.command() {
                    label(title, px(8), w - px(8), DT_CENTER, true, fg);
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
                    let mut bounds = RECT {
                        left: x,
                        top: y,
                        right: x + px(34),
                        bottom: y + px(18),
                    };
                    rounded(dc, bounds, px(18), track, background);
                    InflateRect(&mut bounds, -px(3), -px(3));
                    let diameter = bounds.bottom - bounds.top;
                    if on {
                        bounds.left = bounds.right - diameter;
                    } else {
                        bounds.right = bounds.left + diameter;
                    }
                    rounded(dc, bounds, diameter, thumb, track);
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

#[test]
fn buttons_and_switches_have_symmetric_smoothed_edges_at_each_scale() {
    with_panel(&Prefs::from_settings(None), true, |panel| {
        panel.contrast.set(false);
        // SAFETY: our hidden window supplies only the display format. The
        // controls draw into a private bitmap without reading screen pixels.
        unsafe {
            let format = GetDC(panel.hwnd);
            let dc = CreateCompatibleDC(format);
            let bitmap = CreateCompatibleBitmap(format, WIDTH * 2, 64);
            ReleaseDC(panel.hwnd, format);
            assert!(!dc.is_null() && !bitmap.is_null());
            let old = SelectObject(dc, bitmap);
            let mut frame = RECT::default();
            GetWindowRect(panel.hwnd, &mut frame);
            for dpi in [96, 120, 144, 168, 192] {
                panel.dpi.set(dpi);
                panel.layout(frame, false);
                let px = |n| panel.px(n);
                let edge = |x, y, width, diameter, bg, fg| {
                    let mut blended = false;
                    for i in 0..diameter / 2 {
                        let color = GetPixel(dc, x + i, y);
                        assert_eq!(color, GetPixel(dc, x + width - 1 - i, y));
                        blended |= color != bg && color != fg;
                    }
                    assert!(blended, "aliased {diameter}px edge at {dpi} DPI");
                };
                let draw = |item| {
                    SendMessageW(
                        panel.child(item),
                        WM_PRINTCLIENT,
                        dc as usize,
                        PRF_CLIENT as isize,
                    );
                };
                draw(Save);
                edge(0, 0, px(76), px(14), 0x282524, 0xffbd97);
                for on in [false, true] {
                    SendMessageW(panel.child(Follow), BM_SETCHECK, usize::from(on), 0);
                    draw(Follow);
                    let x = px(WIDTH - 20) - px(42);
                    let y = (px(30) - px(18)) / 2;
                    let track = if on { 0xffbd97 } else { 0x766f69 };
                    let thumb = if on { 0x351d0c } else { 0xfaf9f8 };
                    edge(x, y, px(34), px(18), 0x282524, track);
                    let d = px(18) - 2 * px(3);
                    let left = x + if on { px(34) - px(3) - d } else { px(3) };
                    edge(left, y + px(3), d, d, track, thumb);
                    assert_eq!(GetPixel(dc, left + d / 2, y + px(18) / 2), thumb);
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
        Ok(())
    })
    .unwrap();
}
