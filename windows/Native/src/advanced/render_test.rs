//! Opt-in client-area previews. Only the synthetic panel and its children
//! paint into this memory bitmap. No screen DC or window capture is used.
use super::*;

fn paint_controls(ui: &Panel<'_>, dc: HDC, bounds: RECT) {
    // SAFETY: the hidden panel and memory DC belong to this thread. Each
    // child gets its own clipped viewport for a synchronous paint only.
    unsafe {
        assert_eq!(IsWindowVisible(ui.hwnd), 0);
        let brush = ui.colors(dc, false) as HBRUSH;
        FillRect(dc, &bounds, brush);
        SetDCBrushColor(dc, 0x474442);
        for y in [50, 382] {
            let line = RECT {
                left: ui.px(15),
                right: ui.px(WIDTH - 15),
                top: ui.px(y),
                bottom: ui.px(y) + 1,
            };
            FillRect(dc, &line, brush);
        }
        ui.draw_progress(dc, brush);
        for (&id, control) in ui.controls.borrow().iter() {
            if !control.active {
                continue;
            }
            let child = ui.child(id);
            let mut r = RECT::default();
            assert_ne!(GetClientRect(child, &mut r), 0);
            let mut origin = POINT::default();
            MapWindowPoints(child, ui.hwnd, &mut origin, 1);
            assert!(
                origin.x >= 0 && origin.x + r.right <= bounds.right,
                "id {id}"
            );
            assert!(
                origin.y >= 0 && origin.y + r.bottom <= bounds.bottom,
                "id {id}"
            );
            let saved = SaveDC(dc);
            assert_ne!(saved, 0);
            SetViewportOrgEx(dc, origin.x, origin.y, null_mut());
            IntersectClipRect(dc, 0, 0, r.right, r.bottom);
            if GetWindowLongW(child, GWL_STYLE) & BS_TYPEMASK == BS_OWNERDRAW {
                ui.draw(&DRAWITEMSTRUCT {
                    CtlType: ODT_BUTTON,
                    CtlID: id as u32,
                    itemAction: ODA_DRAWENTIRE,
                    hwndItem: child,
                    hDC: dc,
                    rcItem: r,
                    ..Default::default()
                });
            } else {
                SendMessageW(
                    child,
                    WM_PRINTCLIENT,
                    dc as usize,
                    (PRF_CLIENT | PRF_ERASEBKGND) as isize,
                );
            }
            assert_ne!(RestoreDC(dc, saved), 0);
        }
    }
}

fn bitmap(ui: &Panel<'_>) -> Vec<u8> {
    let (w, h) = (ui.px(WIDTH), ui.px(HEIGHT));
    let size = (w * h * 4) as usize;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bytes = vec![0; 54];
    bytes[0..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&(54 + size as u32).to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&info.bmiHeader.biSize.to_le_bytes());
    bytes[18..22].copy_from_slice(&w.to_le_bytes());
    bytes[22..26].copy_from_slice(&(-h).to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&32u16.to_le_bytes());
    // SAFETY: a private top-down 32-bit DIB contains exactly four bytes per
    // pixel with no row padding. Flush GDI before copying the live buffer.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        assert!(!dc.is_null());
        let mut pixels = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0);
        assert!(!bitmap.is_null() && !pixels.is_null());
        let previous = SelectObject(dc, bitmap);
        assert!(!previous.is_null());
        pixels.cast::<u8>().write_bytes(0, size);
        paint_controls(
            ui,
            dc,
            RECT {
                right: w,
                bottom: h,
                ..Default::default()
            },
        );
        assert_ne!(GdiFlush(), 0);
        bytes.extend_from_slice(std::slice::from_raw_parts(pixels.cast::<u8>(), size));
        SelectObject(dc, previous);
        DeleteObject(bitmap);
        DeleteDC(dc);
    }
    bytes
}

fn render_downloads(dir: &Path, variant: &str, configure: impl Fn(&Panel<'_>)) {
    let mut profile = json!({"AnonymousMode":true});
    with_panel(&mut profile, &dir.join("fixture"), |ui| {
        ui.page.set(DOWNLOADS);
        assert_eq!(ui.page.get(), DOWNLOADS);
        let mut frame = RECT::default();
        // SAFETY: only read the placement of this test's hidden panel.
        assert_ne!(unsafe { GetWindowRect(ui.hwnd, &mut frame) }, 0);
        for (dpi, scale) in [(96, 100), (144, 150)] {
            ui.dpi.set(dpi);
            ui.layout(frame, false);
            configure(ui);
            assert_eq!(ui.dpi.get(), dpi);
            assert!(!ui.failure.get());
            assert!(ui.job.borrow().is_none());
            let file = dir.join(format!("{variant}-{scale}.bmp"));
            std::fs::write(file, bitmap(ui)).unwrap();
        }
        Ok(false)
    })
    .unwrap();
}

#[test]
fn preview_downloads() {
    let Some(path) = std::env::var_os("GLIDE_SETTINGS_PREVIEW_DIR").filter(|p| !p.is_empty())
    else {
        return;
    };
    let dir = Path::new(&path);
    std::fs::create_dir_all(dir).unwrap();
    use downloads::{Pack::*, audit::Status, recommend::Plan};
    let fixture = || setup::State {
        plan: Plan {
            packs: vec![Multilingual, WhisperTurbo, ReplyVoices],
            summary: "Auto language · Whisper Turbo · 6+ CPU threads".into(),
            local_bytes: 1_562_326_778,
            network_bytes: 1_024_000_000,
            ..Default::default()
        },
        results: downloads::packs()
            .iter()
            .map(|&p| (p, Status::Missing))
            .collect(),
        ..Default::default()
    };
    render_downloads(dir, "downloads", |ui| {
        ui.setup.replace(fixture());
        ui.refresh();
    });
    render_downloads(dir, "installing", |ui| {
        let mut state = fixture();
        state.queue = state.plan.packs.clone();
        state.index = 1;
        state.percent = Some(42);
        ui.setup.replace(state);
        ui.note("Whisper Large v3 Turbo · 42%");
        ui.refresh();
    });
    render_downloads(dir, "ready", |ui| {
        let mut state = fixture();
        state.plan.packs.clear();
        state.plan.summary = "Auto language · Whisper Turbo · installed".into();
        for (pack, status) in &mut state.results {
            if matches!(pack, English | Multilingual | WhisperTurbo | ReplyVoices) {
                *status = Status::Ready;
            }
        }
        ui.setup.replace(state);
        ui.refresh();
    });
}
