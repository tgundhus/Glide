//! Click-through cursor companion. Windows owns the sprite after upload. Only its
//! position changes on a normal frame, independently of UI and inference work.
use std::{
    ptr::{null, null_mut},
    sync::{
        Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, POINT, SIZE},
        Graphics::{Dwm::DwmFlush, Gdi::*},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::w,
};

pub struct Pointer {
    stop: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

// A single destination supersedes an older request, including during a flight.
enum Aim {
    Off,
    Follow,
    Point(POINT, Instant),
}
static AIM: Mutex<Aim> = Mutex::new(Aim::Off);

pub fn point(x: i32, y: i32) {
    let mut aim = AIM.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(*aim, Aim::Off) {
        *aim = Aim::Point(POINT { x, y }, Instant::now() + Duration::from_millis(1200));
    }
}

fn destination(now: Instant) -> Option<POINT> {
    let mut aim = AIM.lock().unwrap_or_else(|e| e.into_inner());
    if let Aim::Point(location, until) = *aim {
        if now < until {
            return Some(location);
        }
        *aim = Aim::Follow;
    }
    None
}

pub fn start() -> Result<Pointer, String> {
    let mut aim = AIM.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(*aim, Aim::Off) {
        return Err("Glide pointer already running.".into());
    }
    let (stop, wake) = mpsc::channel();
    let (ready, result) = mpsc::sync_channel(1);
    let thread = thread::Builder::new()
        .name("Glide pointer".into())
        .spawn(move || match Overlay::create() {
            Ok(window) => {
                if ready.send(Ok(())).is_ok() {
                    window.follow(wake);
                }
            }
            Err(error) => {
                let _ = ready.send(Err(error));
            }
        })
        .map_err(|error| error.to_string())?;
    if let Err(error) = result
        .recv()
        .unwrap_or_else(|_| Err("Glide pointer stopped during startup.".into()))
    {
        let _ = thread.join();
        return Err(error);
    }
    *aim = Aim::Follow;
    Ok(Pointer {
        stop,
        thread: Some(thread),
    })
}

impl Drop for Pointer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        *AIM.lock().unwrap_or_else(|e| e.into_inner()) = Aim::Off;
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Point(f64, f64);

#[derive(Default)]
struct Edge {
    flipped: bool,
    due: Option<f64>,
}

impl Edge {
    fn update(&mut self, room: f64, limit: f64, now: f64, turn: &mut f64, gap: f64) -> bool {
        let near = room <= limit + if self.flipped { 22.0 } else { 0.0 };
        if near == self.flipped {
            self.due = None;
        } else {
            // Brief visits to the taskbar keep the normal lower-right offset.
            let due = *self
                .due
                .get_or_insert(if near { now + 2000.0 } else { now });
            if now >= due && (gap == 0.0 || now >= *turn) {
                self.flipped = near;
                self.due = None;
                *turn = now + gap;
            }
        }
        self.flipped
    }
}

#[derive(Default)]
struct Edges {
    right: Edge,
    bottom: Edge,
    turn: f64,
}

impl Edges {
    fn beside(&mut self, cursor: POINT, display: Display, now: f64, animate: bool) -> Point {
        let scale = display.scale;
        // Move one axis at a time so crossing a corner never covers the cursor.
        let gap = if animate { 120.0 } else { 0.0 };
        let above = self.bottom.update(
            (display.bottom - cursor.y) as f64 / scale,
            60.0,
            now,
            &mut self.turn,
            gap,
        );
        let left = self.right.update(
            (display.right - cursor.x) as f64 / scale,
            68.0,
            now,
            &mut self.turn,
            gap,
        );
        Point(
            cursor.x as f64 + if left { -36.0 } else { 36.0 } * scale,
            cursor.y as f64 + if above { -28.0 } else { 28.0 } * scale,
        )
    }
}

struct Motion {
    position: Point,
    target: Point,
}

impl Motion {
    fn new(target: Point) -> Self {
        Self {
            position: target,
            target,
        }
    }

    fn advance(&mut self, next: Point, elapsed_ms: f64, animate: bool) -> Point {
        if !animate {
            self.position = next;
        } else if elapsed_ms > 0.0 {
            // Exact first-order response to a linearly moving target. Keep a
            // 32 ms trail across refresh rates and cap jumps on delayed frames.
            let span = elapsed_ms.min(40.0) / 32.0;
            let blend = -(-span).exp_m1();
            let axis = |p: f64, old: f64, new: f64| {
                p + (old - p) * blend + (new - old) * (1.0 - blend / span)
            };
            self.position = Point(
                axis(self.position.0, self.target.0, next.0),
                axis(self.position.1, self.target.1, next.1),
            );
            if (next.0 - self.position.0).powi(2) + (next.1 - self.position.1).powi(2) < 0.04 {
                self.position = next;
            }
        }
        self.target = next;
        self.position
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Display {
    monitor: HMONITOR,
    right: i32,
    bottom: i32,
    scale: f64,
}

impl Display {
    fn read(monitor: HMONITOR) -> Option<Self> {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut x, mut y) = (96, 96);
        // SAFETY: The OS validates the monitor handle. All outputs are local,
        // properly sized buffers, also during monitor removal.
        unsafe {
            if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) < 0 {
                x = 96;
            }
        }
        Some(Self {
            monitor,
            right: info.rcMonitor.right,
            bottom: info.rcMonitor.bottom,
            scale: x.clamp(48, 768) as f64 / 96.0,
        })
    }
}

struct Overlay {
    window: HWND,
    sprite: Sprite,
    pixel: Option<(i32, i32)>,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Sprite {
    size: i32,
    left: bool,
    above: bool,
}

impl Sprite {
    fn new(scale: f64) -> Self {
        Self {
            size: (40.0 * scale).round() as i32,
            ..Self::default()
        }
    }

    fn aim(&mut self, cursor: POINT, display: Display) -> Point {
        let margin = 2.0 * display.scale;
        self.left = (display.right - cursor.x) as f64 <= self.size as f64 + margin;
        self.above = (display.bottom - cursor.y) as f64 <= self.size as f64 + margin;
        let offset = self.size as f64 / 2.0 + margin;
        Point(
            cursor.x as f64 + if self.left { -offset } else { offset },
            cursor.y as f64 + if self.above { -offset } else { offset },
        )
    }

    fn orient(self, pixels: &mut [u32]) {
        if self.above {
            pixels.reverse();
        }
        if self.left != self.above {
            for row in pixels.chunks_exact_mut(self.size as usize) {
                row.reverse();
            }
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        // SAFETY: This window is owned by and destroyed on the render thread.
        unsafe { DestroyWindow(self.window) };
    }
}

impl Overlay {
    fn create() -> Result<Self, String> {
        // SAFETY: This new thread owns only the companion. STATIC is a
        // system class with no application callbacks or lifetime parameters.
        let window = unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST,
                w!("STATIC"),
                null(),
                WS_POPUP,
                -32000,
                -32000,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if window.is_null() {
            return Err("Could not create the Glide pointer.".into());
        }
        let mut overlay = Self {
            window,
            sprite: Sprite::default(),
            pixel: None,
        };
        if !overlay.resize(Sprite::new(1.0)) {
            return Err("Could not draw the Glide pointer.".into());
        }
        Ok(overlay)
    }

    fn resize(&mut self, sprite: Sprite) -> bool {
        let size = sprite.size;
        // SAFETY: The icon and memory DC are private to this call. The bitmap
        // is top-down BGRA and cleared before DrawIconEx writes its alpha.
        // Restore the selected object before releasing all temporary handles.
        let uploaded = unsafe {
            let Some(frame) = icon_frame() else {
                return false;
            };
            // ICO frames are byte packed. The Win32 decoder requires DWORD alignment.
            let mut aligned = vec![0u32; frame.len().div_ceil(4)];
            std::ptr::copy_nonoverlapping(frame.as_ptr(), aligned.as_mut_ptr().cast(), frame.len());
            let icon = CreateIconFromResourceEx(
                aligned.as_ptr().cast(),
                frame.len() as u32,
                1,
                0x30000,
                size,
                size,
                0,
            );
            if icon.is_null() {
                return false;
            }
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                DestroyIcon(icon);
                return false;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size,
                    biHeight: -size,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let mut ok = false;
            if !bitmap.is_null() {
                let old = SelectObject(dc, bitmap);
                if !old.is_null() {
                    let buffer = bits.cast::<u32>();
                    let len = (size * size) as usize;
                    buffer.write_bytes(0, len);
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    let dimensions = SIZE { cx: size, cy: size };
                    if DrawIconEx(dc, 0, 0, icon, size, size, 0, null_mut(), DI_NORMAL) != 0
                        && GdiFlush() != 0
                    {
                        // GDI is flushed before direct access to this 32-bit DIB.
                        sprite.orient(std::slice::from_raw_parts_mut(buffer, len));
                        ok = UpdateLayeredWindow(
                            self.window,
                            null_mut(),
                            null(),
                            &dimensions,
                            dc,
                            &POINT::default(),
                            0,
                            &blend,
                            ULW_ALPHA,
                        ) != 0;
                    }
                    SelectObject(dc, old);
                }
                DeleteObject(bitmap);
            }
            DeleteDC(dc);
            DestroyIcon(icon);
            ok
        };
        if uploaded {
            self.sprite = sprite;
            self.pixel = None;
        }
        uploaded
    }

    fn place(&mut self, point: Point, sprite: Sprite) {
        if self.sprite != sprite {
            self.resize(sprite);
        }
        let half = self.sprite.size as f64 / 2.0;
        let pixel = (
            (point.0 - half).round() as i32,
            (point.1 - half).round() as i32,
        );
        if self.pixel == Some(pixel) {
            return;
        }
        // SAFETY: The window belongs to this thread. Do not activate it,
        // change the cursor or take mouse capture while following.
        if unsafe {
            SetWindowPos(
                self.window,
                HWND_TOPMOST,
                pixel.0,
                pixel.1,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER,
            )
        } != 0
        {
            self.pixel = Some(pixel);
        }
    }

    fn follow(mut self, stop: Receiver<()>) {
        let start = Instant::now();
        let mut last = start;
        let mut next_refresh = start;
        let mut animate = true;
        let mut display: Option<Display> = None;
        let mut motion = None;
        let mut edges = Edges::default();
        while matches!(stop.try_recv(), Err(TryRecvError::Empty)) {
            // SAFETY: Dispatch only queued messages on this dedicated thread.
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if matches!(msg.message, WM_CLOSE | WM_QUIT) {
                        return;
                    }
                    DispatchMessageW(&msg);
                }
            }

            let frame = Instant::now();
            let aim = destination(frame);
            let mut cursor = POINT::default();
            // SAFETY: Writable local point. No mouse hooks are installed.
            let current = if unsafe { GetCursorPos(&mut cursor) } != 0 {
                cursor = aim.unwrap_or(cursor);
                // SAFETY: Windows receives a physical screen point by value.
                let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
                if frame >= next_refresh || display.is_none_or(|d| d.monitor != monitor) {
                    next_refresh = frame + Duration::from_secs(1);
                    animate = animation_enabled();
                    Display::read(monitor)
                } else {
                    display
                }
            } else {
                None
            };

            if current != display {
                edges = Edges::default();
                display = current;
            }
            let Some(current) = current else {
                if self.pixel.take().is_some() {
                    // SAFETY: Only hide the thread's own overlay.
                    unsafe { ShowWindow(self.window, SW_HIDE) };
                }
                motion = None;
                if stop.recv_timeout(Duration::from_millis(100)).is_ok() {
                    break;
                }
                continue;
            };
            let now = (frame - start).as_secs_f64() * 1000.0;
            let mut sprite = Sprite::new(current.scale);
            let target = if aim.is_some() {
                edges = Edges::default();
                sprite.aim(cursor, current)
            } else {
                edges.beside(cursor, current, now, animate)
            };
            let trail = motion.get_or_insert_with(|| Motion::new(target));
            let moved = trail.target != target;
            let point = trail.advance(target, (frame - last).as_secs_f64() * 1000.0, animate);
            last = frame;
            self.place(point, sprite);

            // Sync to composition only while moving. When idle, keep checking
            // cursor position and edge dwell without forcing compositor frames.
            let delay = if moved || point != target {
                // SAFETY: DwmFlush has no inputs. Some remote sessions return
                // immediately. Limit the loop there to avoid a busy spin.
                unsafe { DwmFlush() };
                Duration::from_millis(4).saturating_sub(frame.elapsed())
            } else {
                Duration::from_millis(24)
            };
            if !delay.is_zero() && stop.recv_timeout(delay).is_ok() {
                break;
            }
        }
    }
}

fn animation_enabled() -> bool {
    let mut enabled = 1i32;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes a single Windows BOOL.
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0) };
    enabled != 0
}

// Read the largest 32-bit PNG frame embedded in the same ICO as the tray.
fn icon_frame() -> Option<&'static [u8]> {
    const BYTES: &[u8] = include_bytes!("../assets/Glide.ico");
    let count = u16::from_le_bytes(BYTES.get(4..6)?.try_into().ok()?) as usize;
    let entry = BYTES
        .get(6..6 + 16 * count)?
        .as_chunks::<16>()
        .0
        .iter()
        .filter(|row| row[6..8] == [32, 0])
        .max_by_key(|row| if row[0] == 0 { 256 } else { row[0] as u16 })?;
    let size = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
    let start = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
    BYTES.get(start..start.checked_add(size)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(scale: f64) -> Display {
        Display {
            monitor: null_mut(),
            right: 0,
            bottom: 0,
            scale,
        }
    }

    #[test]
    fn hidden_window_upload_preserves_click_through_and_no_activation() {
        let mut overlay = Overlay::create().expect("hidden pointer");
        let flags = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        for scale in [1.0, 1.5, 2.0] {
            let mut sprite = Sprite::new(scale);
            sprite.left = true;
            assert!(overlay.resize(sprite));
            let mut bounds = windows_sys::Win32::Foundation::RECT::default();
            // SAFETY: Query only the test's hidden window with live output storage.
            unsafe {
                assert_eq!(IsWindowVisible(overlay.window), 0);
                assert_eq!(
                    GetWindowLongW(overlay.window, GWL_EXSTYLE) as u32 & flags,
                    flags
                );
                assert_ne!(GetWindowRect(overlay.window, &mut bounds), 0);
            }
            assert_eq!(bounds.right - bounds.left, sprite.size);
            assert_eq!(bounds.bottom - bounds.top, sprite.size);
        }
    }

    #[test]
    fn trail_is_independent_of_monitor_refresh() {
        for hz in [30, 60, 90, 120, 144, 165, 240] {
            let dt = 1000.0 / hz as f64;
            let mut motion = Motion::new(Point(-1000.0, 80.0));
            for frame in 1..=hz {
                let old = motion.position;
                let goal = Point(-1000.0 + frame as f64 * dt, 80.0);
                let p = motion.advance(goal, dt, true);
                assert!(old.0 < p.0 && p.0 < goal.0 && p.1 == 80.0);
            }
            assert!((motion.position.0 + 32.0).abs() < 0.1);
            let stopped = Point(0.0, 80.0);
            for _ in 0..(180.0 / dt).ceil() as usize {
                motion.advance(stopped, dt, true);
            }
            assert_eq!(motion.position, stopped);
            let reversed = Point(-400.0, 80.0);
            let after_pause = motion.advance(reversed, 250.0, true);
            assert!(after_pause.0 < 0.0 && after_pause.0 > reversed.0);
            assert_eq!(motion.advance(reversed, 0.0, false), reversed);
        }
    }

    #[test]
    fn taskbar_dwell_resets_and_has_hysteresis() {
        let mut edges = Edges::default();
        let mut at = |y, now| {
            edges
                .beside(POINT { x: -400, y }, display(1.0), now, true)
                .1
        };
        assert_eq!(at(-12, 0.0), 16.0);
        at(-200, 1700.0);
        at(-12, 1800.0);
        assert_eq!(at(-12, 3799.0), 16.0);
        assert_eq!(at(-12, 3800.0), -40.0);
        assert_eq!(at(-81, 4000.0), -109.0);
        assert_eq!(at(-83, 4100.0), -55.0);
    }

    #[test]
    fn corner_does_not_pass_over_cursor() {
        let cursor = POINT { x: -1, y: -1 };
        for hz in [30, 60, 144, 240] {
            let mut edges = Edges::default();
            let mut motion = Motion::new(edges.beside(cursor, display(1.0), 0.0, true));
            let dt = 1000.0 / hz as f64;
            for frame in 0..hz / 2 {
                let next = edges.beside(cursor, display(1.0), 2000.0 + frame as f64 * dt, true);
                let p = motion.advance(next, dt, true);
                assert!((p.0 + 1.0).abs() >= 20.0 || (p.1 + 1.0).abs() >= 20.0);
            }
            assert_eq!(motion.position, Point(-37.0, -29.0));
        }
        let mut edges = Edges::default();
        assert_eq!(
            edges.beside(cursor, display(1.5), 0.0, false),
            Point(53.0, 41.0)
        );
        assert_eq!(
            edges.beside(cursor, display(1.5), 2000.0, false),
            Point(-55.0, -43.0)
        );
    }

    #[test]
    fn target_sprite_points_inwards_and_uses_glide_artwork() {
        assert!(icon_frame().unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        for (x, y, expected) in [
            (-50, -50, [1, 2, 3, 4]),
            (-1, -50, [2, 1, 4, 3]),
            (-50, -1, [3, 4, 1, 2]),
            (-1, -1, [4, 3, 2, 1]),
        ] {
            let mut sprite = Sprite {
                size: 2,
                ..Default::default()
            };
            let center = sprite.aim(POINT { x, y }, display(1.0));
            assert!(center.0 < -1.0 && center.1 < -1.0);
            let mut pixels = [1, 2, 3, 4];
            sprite.orient(&mut pixels);
            assert_eq!(pixels, expected);
        }
    }
}
