//! Cover only the result edit's scrollbar. Windows still owns its scroll model,
//! text, selection, keyboard, wheel and accessibility. Keep the full hit area.
use super::*;

#[derive(Default)]
pub(super) struct Rail {
    hwnd: HWND,
    hover: Cell<bool>,
    grab: Cell<Option<i32>>,
}

struct Thumb {
    top: i32,
    height: i32,
    travel: i32,
    last: i32,
    pos: i32,
}

impl Thumb {
    fn new(info: SCROLLINFO, height: i32, minimum: i32) -> Option<Self> {
        let count = info.nMax - info.nMin + 1;
        let page = info.nPage as i32;
        if page <= 0 || page >= count || height <= minimum {
            return None;
        }
        let last = count - page;
        let pos = (info.nPos - info.nMin).clamp(0, last);
        let size = ((height as i64 * page as i64 / count as i64) as i32).max(minimum);
        let travel = height - size;
        let top = (pos as i64 * travel as i64 + last as i64 / 2) / last as i64;
        Some(Self {
            top: top as i32,
            height: size,
            travel,
            last,
            pos,
        })
    }

    fn delta(&self, top: i32) -> isize {
        let target = top.clamp(0, self.travel) as i64 * self.last as i64;
        ((target + self.travel as i64 / 2) / self.travel as i64 - self.pos as i64) as isize
    }
}

impl Rail {
    pub(super) fn new(parent: HWND, instance: HINSTANCE) -> Self {
        // SAFETY: our hidden child has no tab stop and dies with the panel.
        // If setup fails, leave the edit's system scrollbar uncovered.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                null(),
                WS_CHILD | 0x100, // SS_NOTIFY
                0,
                0,
                0,
                0,
                parent,
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() || SetWindowSubclass(hwnd, Some(rail_proc), 1, 0) == 0 {
                return Self::default();
            }
            Self {
                hwnd,
                ..Self::default()
            }
        }
    }

    pub(super) fn refresh(&self) {
        if !self.hwnd.is_null() {
            // SAFETY: only invalidate this panel's scroll gutter.
            unsafe {
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
    }

    pub(super) fn layout(&self, panel: &Panel) {
        if self.hwnd.is_null() {
            return;
        }
        // SAFETY: the borderless edit and the rail are siblings. Use the actual
        // nonclient width at this DPI, including custom Windows scrollbar sizes.
        unsafe {
            self.grab.set(None);
            self.hover.set(false);
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
            let mut client = RECT::default();
            let mut outer = RECT::default();
            GetClientRect(panel.result, &mut client);
            GetWindowRect(panel.result, &mut outer);
            let width = outer.right - outer.left - client.right;
            if panel.contrast.get()
                || width <= 0
                || GetWindowLongW(panel.result, GWL_STYLE) as u32 & WS_VISIBLE == 0
            {
                ShowWindow(self.hwnd, SW_HIDE);
                return;
            }
            let mut origin = POINT {
                x: outer.right - width,
                y: outer.top,
            };
            ScreenToClient(panel.hwnd, &mut origin);
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                origin.x,
                origin.y,
                width,
                client.bottom,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            self.refresh();
        }
    }

    fn thumb(&self, panel: &Panel) -> Option<Thumb> {
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            ..Default::default()
        };
        let mut rect = RECT::default();
        // SAFETY: both outputs are local and the edit owns the scroll range.
        unsafe {
            GetScrollInfo(panel.result, SB_VERT, &mut info);
            GetClientRect(self.hwnd, &mut rect);
        }
        Thumb::new(info, rect.bottom, panel.px(22))
    }

    fn paint(&self, panel: &Panel, target: HDC) {
        // SAFETY: this DC is scoped to the child paint. Use the same brush and
        // background as the read-only edit, including when the text fits.
        unsafe {
            let mut rect = RECT::default();
            GetClientRect(self.hwnd, &mut rect);
            let buffer = crate::settings_ui::BufferedRow::new(target, &rect);
            let dc = buffer.dc;
            let saved = SaveDC(dc);
            FillRect(dc, &rect, panel.edit_color(dc) as HBRUSH);
            if let Some(thumb) = self.thumb(panel) {
                let (width, color) = if self.grab.get().is_some() {
                    (6, 0xe4bb91)
                } else if self.hover.get() {
                    (6, 0xb5aca6)
                } else {
                    (5, 0x89817c)
                };
                let width = panel.px(width).min(rect.right);
                rect.left = (rect.right - width) / 2;
                rect.right = rect.left + width;
                rect.top = thumb.top;
                rect.bottom = thumb.top + thumb.height;
                crate::settings_ui::rounded(dc, rect, width, color, GetBkColor(dc));
            }
            RestoreDC(dc, saved);
        }
    }
}

unsafe extern "system" fn rail_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: the parent installs its shared pointer before showing the rail
    // and removes it before child destruction. Capture never transfers focus.
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(rail_proc), id);
        }
        let data = GetWindowLongPtrW(GetParent(hwnd), GWLP_USERDATA) as *const Panel;
        let Some(panel) = data.as_ref() else {
            return DefSubclassProc(hwnd, msg, wp, lp);
        };
        let rail = &panel.scroll;
        let y = (lp >> 16) as i16 as i32;
        match msg {
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                rail.paint(panel, dc);
                EndPaint(hwnd, &ps);
            }
            WM_PRINTCLIENT => rail.paint(panel, wp as HDC),
            WM_MOUSEWHEEL => return SendMessageW(panel.result, msg, wp, lp),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                if let Some(thumb) = rail.thumb(panel) {
                    if (thumb.top..thumb.top + thumb.height).contains(&y) {
                        SetCapture(hwnd);
                        rail.grab
                            .set((GetCapture() == hwnd).then_some(y - thumb.top));
                        rail.refresh();
                    } else {
                        let page = if y < thumb.top {
                            SB_PAGEUP
                        } else {
                            SB_PAGEDOWN
                        };
                        SendMessageW(panel.result, EM_SCROLL, page as usize, 0);
                    }
                }
            }
            WM_MOUSEMOVE => {
                if !rail.hover.replace(true) {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut track);
                    rail.refresh();
                }
                if let Some(offset) = rail.grab.get()
                    && let Some(thumb) = rail.thumb(panel)
                {
                    SendMessageW(panel.result, EM_LINESCROLL, 0, thumb.delta(y - offset));
                }
            }
            WM_MOUSELEAVE => {
                rail.hover.set(false);
                rail.refresh();
            }
            WM_LBUTTONUP | WM_CANCELMODE | WM_CAPTURECHANGED => {
                rail.grab.set(None);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
                rail.refresh();
            }
            _ => return DefSubclassProc(hwnd, msg, wp, lp),
        }
        0
    }
}

#[test]
fn thumb_tracks_wrapped_lines_at_every_scale() {
    let mut info = SCROLLINFO {
        nMax: 50,
        nPage: 8,
        ..Default::default()
    };
    for dpi in [96, 120, 144, 192] {
        let px = |n| (n * dpi + 48) / 96;
        for pos in 0..=43 {
            info.nPos = pos;
            let thumb = Thumb::new(info, px(155), px(22)).unwrap();
            assert_eq!(thumb.delta(thumb.top), 0);
            assert_eq!(thumb.delta(-100), -pos as isize);
            assert_eq!(thumb.delta(px(300)), (43 - pos) as isize);
        }
    }
    info.nMax = 7;
    assert!(Thumb::new(info, 155, 22).is_none());
    info.nMax = 65_534;
    assert_eq!(Thumb::new(info, 155, 22).unwrap().height, 22);
}

#[cfg(test)]
pub(super) fn check_hidden(panel: &Panel) {
    panel.message(&"Line\n".repeat(50));
    let contrast = panel.contrast.replace(false);
    let rail = &panel.scroll;
    rail.layout(panel);
    // SAFETY: test the hidden controls without taking actual mouse capture.
    unsafe {
        assert_ne!(GetWindowLongW(rail.hwnd, GWL_STYLE) as u32 & WS_VISIBLE, 0);
        let start = rail.thumb(panel).unwrap();
        assert_eq!(start.top, 0);
        SendMessageW(panel.result, EM_SETSEL, 1, 3);
        let selected = SendMessageW(panel.result, EM_GETSEL, 0, 0);
        SendMessageW(
            rail.hwnd,
            WM_LBUTTONDOWN,
            0,
            (start.height as isize + 1) << 16,
        );
        assert!(rail.thumb(panel).unwrap().top > 0);
        rail.grab.set(Some(1));
        SendMessageW(
            rail.hwnd,
            WM_MOUSEMOVE,
            0,
            (start.travel as isize + 1) << 16,
        );
        SendMessageW(rail.hwnd, WM_LBUTTONUP, 0, 0);
        let last = rail.thumb(panel).unwrap();
        assert_eq!(last.top, last.travel);
        assert!(rail.grab.get().is_none());
        assert_eq!(SendMessageW(panel.result, EM_GETSEL, 0, 0), selected);
        panel.contrast.set(true);
        rail.layout(panel);
        assert_eq!(GetWindowLongW(rail.hwnd, GWL_STYLE) as u32 & WS_VISIBLE, 0);
        panel.contrast.set(contrast);
        panel.message("Short");
        assert!(rail.thumb(panel).is_none());
        panel.message("");
    }
}
