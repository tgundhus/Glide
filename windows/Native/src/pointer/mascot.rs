//! One premultiplied image for the layered pointer and the command bar.
use super::Sprite;
use std::{
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, SIZE},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::*,
};

const SIDE: usize = 128;
const BLEND: BLENDFUNCTION = BLENDFUNCTION {
    BlendOp: AC_SRC_OVER as u8,
    BlendFlags: 0,
    SourceConstantAlpha: 255,
    AlphaFormat: AC_SRC_ALPHA as u8,
};

// Integrate the source pixels covered by each destination pixel. Above native
// size, a one-source-pixel footprint gives linear interpolation. Double units
// let us represent pixel centers exactly, even at fractional monitor scales.
fn resample(source: &[u32], pixels: &mut [u32], size: usize) {
    let step = 2 * size;
    let radius = SIDE.max(size);
    let spans: Vec<_> = (0..size)
        .map(|x| {
            let center = (2 * x + 1) * SIDE;
            (
                center.saturating_sub(radius),
                (center + radius).min(SIDE * step),
            )
        })
        .collect();
    for (row, &(top, bottom)) in pixels.chunks_exact_mut(size).zip(&spans) {
        for (pixel, &(left, right)) in row.iter_mut().zip(&spans) {
            let mut sum = [0u32; 4];
            for y in top / step..bottom.div_ceil(step) {
                let h = bottom.min((y + 1) * step) - top.max(y * step);
                for x in left / step..right.div_ceil(step) {
                    let w = right.min((x + 1) * step) - left.max(x * step);
                    for (total, channel) in sum.iter_mut().zip(source[y * SIDE + x].to_le_bytes()) {
                        *total += u32::from(channel) * (w * h) as u32;
                    }
                }
            }
            let area = ((right - left) * (bottom - top)) as u32;
            *pixel = u32::from_le_bytes(sum.map(|v| ((v + area / 2) / area) as u8));
        }
    }
}

pub(crate) struct Image {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    size: i32,
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: Each private DC stays on its owning thread. Restore the
        // original selection before deleting its bitmap and the DC.
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

impl Image {
    fn blank(size: i32) -> Option<(Self, *mut u32)> {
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
        // SAFETY: A square top-down BGRA DIB has no row padding. The returned
        // pixel pointer belongs to the bitmap and is only used during setup.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            if old.is_null() {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return None;
            }
            bits.write_bytes(0, (size * size * 4) as usize);
            Some((
                Self {
                    dc,
                    bitmap,
                    old,
                    size,
                },
                bits.cast(),
            ))
        }
    }

    fn decode() -> Option<Vec<u32>> {
        const PNG: &[u8] = include_bytes!("../../assets/Glide.png");
        let size = SIDE as i32;
        let (image, pixels) = Self::blank(size)?;
        // The Win32 icon decoder requires DWORD alignment.
        let mut aligned = vec![0u32; PNG.len().div_ceil(4)];
        // SAFETY: The buffer spans the complete embedded image. The icon and DC
        // are local. GDI finishes writing before we read the initialized DIB.
        unsafe {
            std::ptr::copy_nonoverlapping(PNG.as_ptr(), aligned.as_mut_ptr().cast(), PNG.len());
            let icon = CreateIconFromResourceEx(
                aligned.as_ptr().cast(),
                PNG.len() as u32,
                1,
                0x30000,
                size,
                size,
                0,
            );
            if icon.is_null() {
                return None;
            }
            let ok = DrawIconEx(image.dc, 0, 0, icon, size, size, 0, null_mut(), DI_NORMAL) != 0
                && GdiFlush() != 0;
            DestroyIcon(icon);
            ok.then(|| std::slice::from_raw_parts(pixels, SIDE * SIDE).to_vec())
        }
    }

    pub(super) fn new(sprite: Sprite) -> Option<Self> {
        static MASTER: OnceLock<Option<Vec<u32>>> = OnceLock::new();
        let source = MASTER.get_or_init(Self::decode).as_deref()?;
        let size = sprite.size;
        if !(1..=512).contains(&size) {
            return None;
        }
        let (image, bits) = Self::blank(size)?;
        // SAFETY: The new DIB is zeroed and uniquely held. No GDI drawing
        // occurs while the CPU fills its pixels.
        let pixels = unsafe { std::slice::from_raw_parts_mut(bits, (size * size) as usize) };
        resample(source, pixels, size as usize);
        sprite.orient(pixels);
        Some(image)
    }

    pub(super) fn upload(&self, window: HWND) -> bool {
        let dimensions = SIZE {
            cx: self.size,
            cy: self.size,
        };
        // SAFETY: Called on the owning thread with a live layered window and
        // matching premultiplied source bitmap. Windows copies the surface.
        unsafe {
            UpdateLayeredWindow(
                window,
                null_mut(),
                null(),
                &dimensions,
                self.dc,
                &POINT::default(),
                0,
                &BLEND,
                ULW_ALPHA,
            ) != 0
        }
    }

    pub(crate) fn paint(cache: &mut Option<Self>, dc: HDC, x: i32, y: i32, size: i32) -> bool {
        if cache.as_ref().is_none_or(|image| image.size != size) {
            *cache = Self::new(Sprite {
                size,
                ..Default::default()
            });
        }
        let Some(image) = cache else {
            return false;
        };
        // SAFETY: Both DCs are owned by the command bar thread. The source
        // pixels are already at monitor resolution, so GDI only composites.
        unsafe { AlphaBlend(dc, x, y, size, size, image.dc, 0, 0, size, size, BLEND) != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_and_fractional_scales_preserve_alpha_and_face() {
        let master = Image::decode().unwrap();
        let mut native = vec![0; SIDE * SIDE];
        resample(&master, &mut native, SIDE);
        assert_eq!(native, master);
        for size in [30, 38, 40, 45, 50, 60, 80, 160, 320] {
            let mut pixels = vec![0; size * size];
            resample(&master, &mut pixels, size);
            assert_eq!(pixels[0], 0);
            assert!(pixels.iter().all(|p| {
                let [b, g, r, a] = p.to_le_bytes();
                b.max(g).max(r) <= a
            }));
            let edges = pixels
                .iter()
                .filter(|&&p| (1..255).contains(&(p >> 24)))
                .count();
            assert!(edges > 2 * size);
            // A dark eye on either side of the uninterrupted blue bridge.
            let row = &pixels[(size * 61 / SIDE) * size..];
            assert!((row[45 * size / SIDE] & 255) < 120);
            assert!((row[80 * size / SIDE] & 255) < 120);
            assert!((row[62 * size / SIDE] & 255) > 220);
        }
    }
}
