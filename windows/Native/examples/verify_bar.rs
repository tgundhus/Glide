//! Exercise the packaged command bar on an idle desktop, without global input.
//! Pass Glide.exe and optionally --settings, --voices or --calculator. Calculator
//! stays open. The voice check uses pipes only and needs the installed reply pack.

use std::{
    env, io,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    ptr::null,
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::HWND,
        System::Threading::CREATE_NO_WINDOW,
        UI::{Input::KeyboardAndMouse::VK_RETURN, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const BAR: PCWSTR = w!("Glide.Native.CommandBar");
const SETTINGS: PCWSTR = w!("Glide.Native.QuickSettings");

fn find(class: PCWSTR) -> HWND {
    // SAFETY: The callers pass static NUL-terminated class names, no window title.
    unsafe { FindWindowW(class, null()) }
}

fn owner(hwnd: HWND, pid: u32) -> io::Result<u32> {
    let mut actual = 0;
    // SAFETY: Windows checks the opaque handle and writes one process ID.
    let tid = unsafe { GetWindowThreadProcessId(hwnd, &mut actual) };
    if tid == 0 || actual != pid {
        return Err(io::Error::other("Lost the test process's window"));
    }
    Ok(tid)
}

/// Only the process spawned for this run may be stopped, including on error.
struct Instance(Child);

impl Instance {
    fn poll<T>(&mut self, mut probe: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if let Some(status) = self.0.try_wait()? {
                return Err(io::Error::other(format!("Glide exited early ({status})")));
            }
            if let Some(value) = probe()? {
                return Ok(value);
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::other("Timed out waiting for Glide"))
    }

    fn finish(&mut self, seconds: u64) -> io::Result<()> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            if let Some(status) = self.0.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!("Glide exited with {status}")))
                };
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::other("Glide did not exit in time"))
    }

    fn window(&mut self, class: PCWSTR) -> io::Result<Window> {
        let pid = self.0.id();
        let hwnd = self.poll(|| {
            let hwnd = find(class);
            Ok((!hwnd.is_null()).then_some(hwnd))
        })?;
        owner(hwnd, pid)?;
        Ok(Window { hwnd, pid })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Window {
    hwnd: HWND,
    pid: u32,
}

impl Window {
    fn control(&self, app: &mut Instance, id: i32) -> io::Result<Self> {
        let hwnd = app.poll(|| {
            owner(self.hwnd, self.pid)?;
            // SAFETY: GetDlgItem takes a verified window and an integer control ID.
            let hwnd = unsafe { GetDlgItem(self.hwnd, id) };
            Ok((!hwnd.is_null()).then_some(hwnd))
        })?;
        owner(hwnd, self.pid)?;
        Ok(Self {
            hwnd,
            pid: self.pid,
        })
    }

    fn post(&self, message: u32, key: usize) -> io::Result<()> {
        owner(self.hwnd, self.pid)?;
        // SAFETY: Only WM_KEYDOWN or WM_CLOSE with integer parameters.
        if unsafe { PostMessageW(self.hwnd, message, key, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn text(&self, replacement: Option<&str>) -> io::Result<String> {
        let mut buffer = [0u16; 512];
        let (message, capacity) = match replacement {
            Some(value) => {
                for (slot, unit) in buffer.iter_mut().zip(value.encode_utf16()) {
                    *slot = unit;
                }
                if buffer[buffer.len() - 1] != 0 {
                    return Err(io::Error::other("Test command too long"));
                }
                (WM_SETTEXT, 0)
            }
            None => (WM_GETTEXT, buffer.len()),
        };
        owner(self.hwnd, self.pid)?;
        let mut count = 0;
        // SAFETY: Both system messages marshal the UTF-16 buffer across processes.
        // The buffer stays live for this synchronous, time-bounded call.
        let ok = unsafe {
            SendMessageTimeoutW(
                self.hwnd,
                message,
                capacity,
                buffer.as_mut_ptr() as isize,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                2_000,
                &mut count,
            )
        };
        if ok == 0 || count >= buffer.len() || (replacement.is_some() && count == 0) {
            return Err(io::Error::other("Command bar text operation failed"));
        }
        if replacement.is_some() {
            return self.text(None);
        }
        Ok(String::from_utf16_lossy(&buffer[..count]))
    }

    fn submit(&self, request: &str) -> io::Result<Instant> {
        if !self.text(None)?.is_empty() || self.text(Some(request))? != request {
            return Err(io::Error::other("Expected an empty writable input"));
        }
        let start = Instant::now();
        self.post(WM_KEYDOWN, VK_RETURN as usize)?;
        Ok(start)
    }
}

fn elapsed(label: &str, start: Instant) {
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    println!("{label}  {ms:.1} ms including polling");
}

fn check_bar(exe: &Path, settings: bool, calculator: bool) -> io::Result<()> {
    if !find(BAR).is_null() || !find(SETTINGS).is_null() {
        return Err(io::Error::other("Close Glide before testing"));
    }
    let mut app = Instance(
        Command::new(exe)
            .current_dir(exe.parent().unwrap())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?,
    );
    let bar = app.window(BAR)?;
    let edit = bar.control(&mut app, 90)?;
    let result = bar.control(&mut app, 91)?;
    if settings {
        let start = edit.submit("innstillinger")?;
        let dialog = app.window(SETTINGS)?;
        dialog.control(&mut app, 101)?;
        elapsed("Native settings", start);
        dialog.post(WM_CLOSE, 0)?;
        app.poll(|| {
            owner(edit.hwnd, edit.pid)?;
            // SAFETY: Read a scalar style value of the verified edit control.
            let style = unsafe { GetWindowLongW(edit.hwnd, GWL_STYLE) };
            Ok((find(SETTINGS).is_null()
                && style & ES_READONLY == 0
                && edit.text(None)?.is_empty())
            .then_some(()))
        })?;
    }
    let start = edit.submit("Vis Glide-status")?;
    app.poll(|| {
        let info = result.text(None)?;
        Ok((edit.text(None)?.is_empty()
            && info.starts_with(concat!("Glide ", env!("CARGO_PKG_VERSION")))
            && info.contains("Veya")
            && info.contains("Actions  ·  Ready")
            && info.contains("Provider setting"))
        .then_some(()))
    })?;
    elapsed("Local status", start);
    let mut ask = |request: &str, expected: &str| -> io::Result<()> {
        let start = edit.submit(request)?;
        app.poll(|| {
            Ok((edit.text(None)?.is_empty() && result.text(None)? == expected).then_some(()))
        })?;
        elapsed(request, start);
        Ok(())
    };
    if calculator {
        ask("Åpne kalkulator", "Calculator")?;
        let mut name = [0u16; 256];
        // SAFETY: Read only the foreground class name into a bounded output array.
        let len =
            unsafe { GetClassNameW(GetForegroundWindow(), name.as_mut_ptr(), name.len() as i32) };
        if !matches!(
            String::from_utf16_lossy(&name[..len as usize]).as_str(),
            "ApplicationFrameWindow" | "Windows.UI.Core.CoreWindow" | "CalcFrame"
        ) {
            return Err(io::Error::other(
                "Calculator did not come to the foreground",
            ));
        }
    }
    ask("Hva er 12 ganger 8?", "12 × 8 = 96")?;
    ask("What is 15 percent of 200?", "200 × 0.15 = 30")?;
    let tid = owner(bar.hwnd, app.0.id())?;
    // SAFETY: The bar belongs to the spawned process. WM_QUIT carries no pointers.
    if unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    app.finish(6)
}

const PHRASES: [(u8, &str); 4] = [
    (1, ""),
    (1, "Åpne nå, Åse. Er du klar?"),
    (2, "First: start; next, stop. Done? Yes!"),
    (1, "God morgen!"),
];

fn check_frames(mut output: impl Read) -> io::Result<()> {
    for (language, phrase) in PHRASES {
        let mut header = [0; 4];
        output.read_exact(&mut header)?;
        let length = u32::from_le_bytes(header) as usize;
        if !length.is_multiple_of(2)
            || length > 22_050 * 2 * 45
            || (length == 0) != phrase.is_empty()
        {
            return Err(io::Error::other("Invalid speech frame"));
        }
        if length != 0 {
            let mut bytes = vec![0; length];
            output.read_exact(&mut bytes)?;
            let samples = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(i16::from_le_bytes);
            let min = samples.clone().min().unwrap();
            let max = samples.max().unwrap();
            if length < 4410 || max.abs_diff(min) < 500 {
                return Err(io::Error::other("Empty or silent response"));
            }
            println!(
                "Voice {language} produced {:.2}s of speech",
                length as f64 / 44100.0
            );
        }
    }
    if output.read(&mut [0])? != 0 {
        return Err(io::Error::other("Unexpected speech frames"));
    }
    Ok(())
}

fn check_voices(exe: &Path) -> io::Result<()> {
    let mut worker = Instance(
        Command::new(exe)
            .arg("--reply-engine")
            .current_dir(exe.parent().unwrap())
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let output = worker.0.stdout.take().unwrap();
    let reader = thread::spawn(move || check_frames(output));
    let mut input = worker.0.stdin.take().unwrap();
    for (language, phrase) in PHRASES {
        input.write_all(&[language])?;
        input.write_all(&(phrase.len() as u32).to_le_bytes())?;
        input.write_all(phrase.as_bytes())?;
    }
    drop(input);
    worker.finish(30)?;
    reader
        .join()
        .map_err(|_| io::Error::other("Speech frame reader stopped"))?
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let path = args.next().ok_or_else(|| {
        io::Error::other("Usage: verify_bar Glide.exe [--settings] [--voices] [--calculator]")
    })?;
    let exe = Path::new(&path).canonicalize()?;
    let dir = exe
        .parent()
        .ok_or_else(|| io::Error::other("Expected a file"))?;
    if !exe.is_file()
        || !dir.join("runtime/glide-executor.exe").is_file()
        || dir.join("compat").exists()
        || dir.join("Glide.dll").exists()
    {
        return Err(io::Error::other("Pass the extracted native Glide.exe"));
    }
    let (mut settings, mut voices, mut calculator) = (false, false, false);
    for arg in args {
        match arg.to_str() {
            Some("--settings") => settings = true,
            Some("--voices") => voices = true,
            Some("--calculator") => calculator = true,
            _ => return Err(io::Error::other("Unexpected smoke test option")),
        }
    }
    check_bar(&exe, settings, calculator)?;
    if voices {
        check_voices(&exe)?;
    }
    Ok(())
}
