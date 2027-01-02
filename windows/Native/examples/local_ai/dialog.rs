//! Standalone settings for the local answer server. The caller owns persistence.
use crate::Config;
use std::ptr::null_mut;
use windows_sys::{
    Win32::{
        Foundation::HWND,
        UI::{
            Controls::{BST_CHECKED, CheckRadioButton, IsDlgButtonChecked},
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const AUTO: i32 = 101;
const CUDA: i32 = 102;
const CPU: i32 = 103;
const GPU: i32 = 104;
const RESERVE: i32 = 105;
const THREADS: i32 = 106;

// Standard DLGTEMPLATE in font-relative dialog units. Native dialog management
// supplies keyboard navigation, default/cancel actions, scaling and system colors.
fn template(config: &Config) -> Vec<u32> {
    const BUTTON: u16 = 0x80;
    const EDIT: u16 = 0x81;
    const LABEL: u16 = 0x82;
    let style =
        WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_SETFONT | DS_CENTER | DS_MODALFRAME) as u32;
    let mut words = vec![style as u16, (style >> 16) as u16, 0, 0, 0];
    words.extend([0, 0, 306, 166, 0, 0]); // Bounds, default menu and dialog class.
    words.extend("Glide — Local AI hardware\0".encode_utf16());
    words.push(9);
    words.extend("Segoe UI\0".encode_utf16());
    let mut add = |class: u16, id: i32, flags: u32, rect: [u16; 4], text: &str| {
        words[4] += 1; // cdit
        if !words.len().is_multiple_of(2) {
            words.push(0);
        }
        let style = WS_VISIBLE | WS_CHILD | flags;
        words.extend([style as u16, (style >> 16) as u16, 0, 0]);
        words.extend(rect);
        words.extend([id as u16, 0xffff, class]);
        words.extend(text.encode_utf16());
        words.extend([0, 0]); // Terminator, then zero creation data bytes.
    };

    let radio = BS_AUTORADIOBUTTON as u32;
    let first = radio | WS_GROUP | WS_TABSTOP;
    add(BUTTON, AUTO, first, [12, 10, 88, 12], "&Automatic");
    add(BUTTON, CUDA, radio, [110, 10, 86, 12], "&CUDA only");
    add(BUTTON, CPU, radio, [208, 10, 86, 12], "C&PU only");
    let help = "At launch, CUDA needs 4,608 MiB of free VRAM plus the reserve. \
                Only Automatic can fall back to CPU with 8 GiB of free RAM. Veya stays on CPU.";
    add(LABEL, -1, WS_GROUP, [12, 29, 282, 30], help);
    let edit = WS_BORDER | WS_TABSTOP | (ES_NUMBER | ES_AUTOHSCROLL) as u32;
    let gpu = config.gpu_index.map(|n| n.to_string()).unwrap_or_default();
    let threads = config.threads.map(|n| n.to_string()).unwrap_or_default();
    let reserve = config.reserve_mib.to_string();
    let pick = "Blank picks the GPU with the most free VRAM.";
    let count = "1 to 256, or blank for automatic";
    for (id, y, label, value, hint) in [
        (GPU, 61, "&GPU index", gpu, pick),
        (
            RESERVE,
            82,
            "VRAM &reserve (MiB)",
            reserve,
            "0 to 65,536 MiB",
        ),
        (THREADS, 103, "CPU &threads", threads, count),
    ] {
        add(LABEL, -1, 0, [12, y + 2, 78, 12], label);
        add(EDIT, id, edit, [92, y, 47, 15], &value);
        add(LABEL, -1, 0, [148, y + 2, 146, 19], hint);
    }
    let next = "Applies on the next local AI launch.";
    add(LABEL, -1, 0, [12, 139, 158, 18], next);
    let save = WS_TABSTOP | BS_DEFPUSHBUTTON as u32;
    add(BUTTON, IDOK, save, [182, 135, 54, 18], "&Save");
    add(BUTTON, IDCANCEL, WS_TABSTOP, [240, 135, 54, 18], "Cancel");

    // Both the template and each DLGITEMTEMPLATE require DWORD alignment.
    words.push(0);
    words
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u32::from(pair[0]) | u32::from(pair[1]) << 16)
        .collect()
}

fn read(hwnd: HWND) -> Result<Config, (i32, &'static str)> {
    let number = |id, max: u32, error| {
        let mut buf = [0; 16];
        // SAFETY: The buffer holds the requested number of UTF-16 code units.
        let n = unsafe { GetDlgItemTextW(hwnd, id, buf.as_mut_ptr(), buf.len() as i32) } as usize;
        if n == 0 && id != RESERVE {
            return Ok(None);
        }
        let value = String::from_utf16_lossy(&buf[..n]).parse::<u32>();
        match value {
            Ok(x) if n < buf.len() - 1 && x <= max && (id != THREADS || x > 0) => Ok(Some(x)),
            _ => Err((id, error)),
        }
    };
    // SAFETY: These IDs belong to the radio group on this dialog.
    let mode = unsafe {
        if IsDlgButtonChecked(hwnd, CUDA) == BST_CHECKED {
            "cuda"
        } else if IsDlgButtonChecked(hwnd, CPU) == BST_CHECKED {
            "cpu"
        } else {
            "auto"
        }
    };
    Ok(Config {
        mode: mode.into(),
        gpu_index: number(
            GPU,
            u32::MAX,
            "Enter a nonnegative GPU index or leave it blank.",
        )?,
        reserve_mib: number(RESERVE, 65536, "Enter a reserve from 0 to 65,536 MiB.")?
            .unwrap_or_default(),
        threads: number(
            THREADS,
            256,
            "Enter 1 to 256 CPU threads or leave it blank.",
        )?
        .map(|n| n as usize),
    })
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    // SAFETY: edit owns the draft for the entire modal call. No references to it
    // span a nested message loop. All controls and strings are used synchronously.
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp);
                let selected = match (*(lp as *const Config)).mode.as_str() {
                    "cpu" => CPU,
                    "cuda" => CUDA,
                    _ => AUTO,
                };
                CheckRadioButton(hwnd, AUTO, CPU, selected);
                SetFocus(GetDlgItem(hwnd, selected));
                return 0;
            }
            WM_COMMAND if wp as u16 as i32 == IDOK => match read(hwnd) {
                Ok(updated) => {
                    let draft = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Config;
                    *draft = updated;
                    EndDialog(hwnd, IDOK as isize);
                }
                Err((id, reason)) => {
                    let text: Vec<_> = reason.encode_utf16().chain([0]).collect();
                    MessageBoxW(hwnd, text.as_ptr(), w!("Local AI hardware"), MB_ICONWARNING);
                    SetFocus(GetDlgItem(hwnd, id));
                }
            },
            WM_COMMAND if wp as u16 as i32 == IDCANCEL => {
                EndDialog(hwnd, IDCANCEL as isize);
            }
            _ => return 0,
        }
    }
    1
}

pub fn edit(config: &Config) -> Result<Option<Config>, String> {
    let layout = template(config);
    let mut draft = config.clone();
    // SAFETY: The aligned template and private draft live until the dialog exits.
    // Restore the thread's previous DPI context before returning to the caller.
    unsafe {
        let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let result = DialogBoxIndirectParamW(
            null_mut(),
            layout.as_ptr().cast(),
            null_mut(),
            Some(dialog),
            std::ptr::from_mut(&mut draft) as isize,
        );
        let error = std::io::Error::last_os_error();
        if !old.is_null() {
            SetThreadDpiAwarenessContext(old);
        }
        match result as i32 {
            IDOK => Ok(Some(draft)),
            IDCANCEL => Ok(None),
            _ => Err(format!("Could not open local AI settings: {error}")),
        }
    }
}
