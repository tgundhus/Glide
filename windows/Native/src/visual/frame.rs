use super::{Attempt, BLOCKED, Budget, Failure, STALE};
use windows::Foundation::{PropertyType, PropertyValue, TypedEventHandler};
use windows::Graphics::{
    Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
    DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    Imaging::{
        BitmapAlphaMode, BitmapBufferAccessMode, BitmapEncoder, BitmapPixelFormat,
        BitmapPropertySet, BitmapTypedValue, SoftwareBitmap,
    },
};
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D::D3D_DRIVER_TYPE_HARDWARE,
        Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice},
        Dxgi::IDXGIDevice,
    },
    System::WinRT::{
        Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
        Graphics::Capture::IGraphicsCaptureItemInterop, IMemoryBufferByteAccess,
    },
};
use windows::core::{IInspectable, Interface, factory};

const MAX_JPEG: u64 = 2 * 1024 * 1024;
const BLANK: Failure = Failure("The window image was blank. Try windowed or borderless mode.");

fn dimensions(width: i32, height: i32) -> Attempt<()> {
    if (120..=8192).contains(&width)
        && (90..=8192).contains(&height)
        && width * height <= 33_554_432
    {
        Ok(())
    } else {
        Err(Failure("Resize the window and ask again."))
    }
}

fn device() -> Attempt<IDirect3DDevice> {
    let mut raw = None;
    // SAFETY: D3D creates an owned hardware device on the default adapter. No raw pointer escapes.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut raw),
            None,
            None,
        )?;
        let dxgi: IDXGIDevice = raw.ok_or(BLOCKED)?.cast()?;
        Ok(CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?)
    }
}

// Windows operations of several result types all implement IAsyncInfo. Avoid an
// unbounded join and cancel the OS operation when this request expires.
macro_rules! wait {
    ($budget:expr, $operation:expr) => {{
        let operation = $operation?;
        while operation.Status()?.0 == 0 {
            if let Err(reason) = $budget.check() {
                let _ = operation.Cancel();
                return Err(reason);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        $budget.check()?;
        operation.GetResults()?
    }};
}

// Explicitly close the session even when a subsequent operation fails or is cancelled.
struct Session(GraphicsCaptureSession);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

pub(super) fn read(
    window: HWND,
    budget: &Budget,
    preflight: impl Fn() -> Attempt<()>,
) -> Attempt<SoftwareBitmap> {
    if !GraphicsCaptureSession::IsSupported()? {
        return Err(BLOCKED);
    }
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: Only the caller's freshly verified HWND. There is no monitor or desktop path.
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(window)? };
    let size = item.Size()?;
    dimensions(size.Width, size.Height)?;
    let device = device()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )?;
    let outcome = (|| {
        let session = Session(pool.CreateCaptureSession(&item)?);
        session.0.SetIsCursorCaptureEnabled(false)?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let listener =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                let _ = tx.try_send(());
                Ok(())
            });
        pool.FrameArrived(&listener)?;
        budget.check()?;
        preflight()?;
        budget.check()?;
        session.0.StartCapture()?;
        while let Err(err) = rx.recv_timeout(std::time::Duration::from_millis(10)) {
            budget.check()?;
            if err == std::sync::mpsc::RecvTimeoutError::Disconnected {
                return Err(BLOCKED);
            }
        }
        budget.check()?;
        let frame = pool.TryGetNextFrame()?;
        if frame.ContentSize()? != size {
            return Err(STALE);
        }
        let image = wait!(
            budget,
            SoftwareBitmap::CreateCopyFromSurfaceAsync(&frame.Surface()?)
        );
        if image.PixelWidth()? != size.Width || image.PixelHeight()? != size.Height {
            return Err(STALE);
        }
        Ok(image)
    })();
    pool.Close()?;
    device.Close()?;
    outcome
}

fn check_image(image: &SoftwareBitmap) -> Attempt<()> {
    let width = image.PixelWidth()?;
    let height = image.PixelHeight()?;
    dimensions(width, height)?;
    if image.BitmapPixelFormat()? != BitmapPixelFormat::Bgra8 {
        return Err(BLOCKED);
    }
    let lock = image.LockBuffer(BitmapBufferAccessMode::Read)?;
    let plane = lock.GetPlaneDescription(0)?;
    let reference = lock.CreateReference()?;
    let access = reference.cast::<IMemoryBufferByteAccess>()?;
    let mut data = std::ptr::null_mut();
    let mut capacity = 0;
    // SAFETY: The read lock and reference outlive all pixel reads.
    unsafe { access.GetBuffer(&mut data, &mut capacity)? };
    if data.is_null()
        || plane.StartIndex < 0
        || plane.Stride < width * 4
        || i64::from(plane.StartIndex) + i64::from(plane.Stride) * i64::from(height)
            > i64::from(capacity)
    {
        return Err(BLOCKED);
    }
    let alpha = image.BitmapAlphaMode()? != BitmapAlphaMode::Ignore;
    let mut first = None;
    let mut visible = 0;
    let mut varied = false;
    // Sample the interior. A title bar over black protected content is not a usable image.
    for y in (height / 8..height * 7 / 8).step_by((height as usize / 96).max(1)) {
        for x in (width / 16..width * 15 / 16).step_by((width as usize / 128).max(1)) {
            let offset =
                plane.StartIndex as usize + y as usize * plane.Stride as usize + x as usize * 4;
            // SAFETY: Only initialized BGRA pixels, never stride padding. Bounds checked above.
            let [b, g, r, a] = unsafe { data.add(offset).cast::<[u8; 4]>().read() };
            if alpha && a == 0 {
                continue;
            }
            let [b0, g0, r0] = *first.get_or_insert([b, g, r]);
            visible += usize::from(b.max(g).max(r) > 16);
            varied |= b.abs_diff(b0).max(g.abs_diff(g0)).max(r.abs_diff(r0)) >= 12;
            if varied && visible >= 8 {
                return Ok(());
            }
        }
    }
    Err(BLANK)
}

pub(super) fn encode(image: &SoftwareBitmap, budget: &Budget) -> Attempt<Vec<u8>> {
    budget.check()?;
    check_image(image)?;
    let (width, height) = (image.PixelWidth()? as f64, image.PixelHeight()? as f64);
    for (edge, quality) in [(2560., 0.90), (1920., 0.78), (1280., 0.72)] {
        budget.check()?;
        let scale = (edge / width.max(height)).min(1.);
        let stream = InMemoryRandomAccessStream::new()?;
        let options = BitmapPropertySet::new()?;
        let value =
            BitmapTypedValue::Create(&PropertyValue::CreateSingle(quality)?, PropertyType::Single)?;
        options.Insert(&"ImageQuality".into(), &value)?;
        let encoder = wait!(
            budget,
            BitmapEncoder::CreateWithEncodingOptionsAsync(
                BitmapEncoder::JpegEncoderId()?,
                &stream,
                &options
            )
        );
        encoder.SetSoftwareBitmap(image)?;
        let transform = encoder.BitmapTransform()?;
        transform.SetScaledWidth((width * scale).round() as u32)?;
        transform.SetScaledHeight((height * scale).round() as u32)?;
        wait!(budget, encoder.FlushAsync());
        let size = stream.Size()?;
        if !(5..=MAX_JPEG).contains(&size) {
            continue;
        }
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        if wait!(budget, reader.LoadAsync(size as u32)) as u64 != size {
            return Err(BLOCKED);
        }
        let mut jpeg = vec![0; size as usize];
        if reader.ReadBytes(&mut jpeg).is_err()
            || !jpeg.starts_with(&[0xff, 0xd8, 0xff])
            || !jpeg.ends_with(&[0xff, 0xd9])
        {
            jpeg.fill(0);
            return Err(BLOCKED);
        }
        return Ok(jpeg);
    }
    Err(BLOCKED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Storage::Streams::DataWriter;

    #[test]
    fn bounded_single_window_dimensions() {
        assert!(dimensions(3840, 2160).is_ok());
        for (w, h) in [(119, 90), (120, 89), (8192, 8192), (i32::MAX, 120)] {
            assert!(dimensions(w, h).is_err());
        }
    }

    #[test]
    fn encode_synthetic_pixels_without_accessing_the_screen() -> Attempt<()> {
        let _apartment = super::super::Apartment::start()?;
        let budget = Budget::new();
        let mut pixels = vec![255u8; 3000 * 300 * 4];
        let bitmap = |pixels: &[u8]| {
            let writer = DataWriter::new()?;
            writer.WriteBytes(pixels)?;
            SoftwareBitmap::CreateCopyFromBuffer(
                &writer.DetachBuffer()?,
                BitmapPixelFormat::Bgra8,
                3000,
                300,
            )
        };
        assert_eq!(encode(&bitmap(&pixels)?, &budget).unwrap_err(), BLANK);
        for pixel in pixels.as_chunks_mut::<4>().0.iter_mut().take(3000 * 150) {
            pixel[..3].fill(0)
        }
        let jpeg = encode(&bitmap(&pixels)?, &budget)?;
        assert!(jpeg.starts_with(&[0xff, 0xd8, 0xff]) && jpeg.ends_with(&[0xff, 0xd9]));
        assert!(jpeg.len() as u64 <= MAX_JPEG);
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0)?)?;
        writer.WriteBytes(&jpeg)?;
        assert_eq!(wait!(budget, writer.StoreAsync()) as usize, jpeg.len());
        let decoder = wait!(budget, BitmapDecoder::CreateAsync(&stream));
        assert_eq!((decoder.PixelWidth()?, decoder.PixelHeight()?), (2560, 256));
        Ok(())
    }
}
