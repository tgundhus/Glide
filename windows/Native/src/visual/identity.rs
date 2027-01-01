//! No path, window caption or free-form resource enters the provider request.
use super::review;
use crate::catalog::{self, Target, windows_live};
use sha2::{Digest, Sha256};
use std::path::Path;
use windows::Win32::{
    Foundation::{FILETIME, HANDLE, HWND},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW,
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    },
    System::Threading::GetProcessTimes,
    UI::WindowsAndMessaging::{
        GetDesktopWindow, GetShellWindow, GetWindowDisplayAffinity, GetWindowInfo, GetWindowTextW,
        WINDOWINFO, WS_EX_LAYERED,
    },
};
use windows::core::{HSTRING, Owned, PCWSTR};

fn game(process: &str) -> Option<&'static str> {
    match process {
        "wow" | "wow64" | "wow-64" | "wow_64" | "wowretail" | "wowb" | "wowt" | "wowptr"
        | "wowbeta" => Some("World of Warcraft"),
        "wowclassic" | "wowclassicb" | "wowclassict" => Some("World of Warcraft Classic"),
        "wowclassicera" | "wowclassicerab" | "wowclassicerat" => {
            Some("World of Warcraft Classic Era")
        }
        _ => None,
    }
}

fn game_surface(process: &str, class: &str, title: &str) -> bool {
    game(process).is_some()
        && class == "GxWindowClass"
        && matches!(
            title,
            "World of Warcraft"
                | "World of Warcraft Classic"
                | "World of Warcraft Classic Era"
                | "World of Warcraft: Forever"
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Automatic,
    Reviewed,
}

#[derive(Clone)]
pub(super) struct Binding {
    pub target: Target,
    scope: Scope,
    pub stamp: [u8; 32],
}

impl Binding {
    pub fn new(target: &Target, scope: Scope) -> Option<Self> {
        Some(Self {
            target: target.clone(),
            scope,
            stamp: stamp(target, scope)?,
        })
    }

    pub fn current(&self) -> bool {
        stamp(&self.target, self.scope) == Some(self.stamp)
    }

    pub fn reviewed_app(&self) -> bool {
        self.scope == Scope::Reviewed && game(&self.target.process).is_none()
    }

    fn image(&self) -> Option<(Owned<HANDLE>, String)> {
        let target = &self.target;
        let (handle, path) = windows_live::image(target.pid)?;
        if !catalog::fixed_drive(&path)
            || !Path::new(&path)
                .file_name()?
                .to_str()?
                .eq_ignore_ascii_case(&format!("{}.exe", target.process))
        {
            return None;
        }
        Some((handle, path))
    }

    // A reviewed app's optional version is metadata only. Read the version
    // resource once during capture, never on every delivery guard. Automatic
    // game verification still requires matching product metadata.
    pub fn valid_for_review(&self) -> bool {
        if self.reviewed_app() {
            self.image().is_some_and(|_pin| self.current())
        } else {
            self.pin().is_some()
        }
    }

    pub fn pin(&self) -> Option<(Owned<HANDLE>, String)> {
        let target = &self.target;
        let (handle, path) = self.image()?;
        let resource = Resource::open(&path);
        let metadata = if self.reviewed_app() {
            let build = resource.as_ref().and_then(|r| r.file_version());
            review::metadata(&target.process, build.as_deref())
        } else {
            resource?.metadata(&target.process, Path::new(&path))?
        };
        self.current().then_some((handle, metadata))
    }
}

// Lives only for the current local question. A second question must acquire
// a new handle and prove it still refers to the same process and window.
pub(crate) struct LocalApp {
    binding: Binding,
    _process: Owned<HANDLE>,
    path: String,
    pub stamp: [u8; 32],
}

impl LocalApp {
    pub fn bind(target: &Target) -> Option<Self> {
        let binding = Binding::new(target, Scope::Reviewed)?;
        if !binding.reviewed_app() {
            // Preserve the extra product and publisher checks for game windows.
            binding.pin()?;
        }
        let (process, path) = binding.image()?;
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: The query handle is pinned and all four outputs are local.
        unsafe {
            GetProcessTimes(*process, &mut created, &mut exited, &mut kernel, &mut user).ok()?;
        }
        let stamp = Sha256::new()
            .chain_update(binding.stamp)
            .chain_update(created.dwHighDateTime.to_le_bytes())
            .chain_update(created.dwLowDateTime.to_le_bytes())
            .finalize()
            .into();
        Some(Self {
            binding,
            _process: process,
            path,
            stamp,
        })
    }

    pub fn file_version(&self) -> Option<String> {
        Resource::open(&self.path)?.file_version()
    }

    pub fn current(&self) -> bool {
        self.binding.current()
    }
}

fn fingerprint(target: &Target, class: &str, title: &str, scope: Scope) -> Option<[u8; 32]> {
    let permitted = if game(&target.process).is_some() {
        game_surface(&target.process, class, title)
    } else {
        scope == Scope::Reviewed && review::surface(&target.process, class, title)
    };
    permitted.then(|| {
        let mut hash = Sha256::new();
        hash.update(target.window.to_le_bytes());
        hash.update(target.pid.to_le_bytes());
        for value in [&target.process, class, title] {
            hash.update(value.as_bytes());
            hash.update([0]);
        }
        hash.finalize().into()
    })
}

fn stamp(target: &Target, scope: Scope) -> Option<[u8; 32]> {
    let window = HWND(target.window as _);
    if target.window == 0
        || target.pid == 0
        || (game(&target.process).is_none()
            && (scope == Scope::Automatic || !review::eligible(&target.process)))
        || target.pid == std::process::id()
        || catalog::foreground().as_ref() != Some(target)
        || !windows_live::eligible(window, false)
    {
        return None;
    }
    let class = windows_live::class(window)?;
    let mut caption = [0u16; 1024];
    let mut affinity = 0;
    // SAFETY: Only the bound top-level, other-process window. Outputs have local storage.
    let n = unsafe {
        if window == GetDesktopWindow() || window == GetShellWindow() {
            return None;
        }
        // Ordinary non-layered windows may not expose display affinity.
        // Never accept an explicit restriction or an unreadable layered surface.
        if GetWindowDisplayAffinity(window, &mut affinity).is_err() {
            let mut info = WINDOWINFO {
                cbSize: size_of::<WINDOWINFO>() as u32,
                ..Default::default()
            };
            if GetWindowInfo(window, &mut info).is_err() || info.dwExStyle.contains(WS_EX_LAYERED) {
                return None;
            }
        }
        if affinity != 0 {
            return None;
        }
        GetWindowTextW(window, &mut caption) as usize
    };
    if n == 0 || n >= caption.len() - 1 || catalog::foreground().as_ref() != Some(target) {
        return None;
    }
    fingerprint(
        target,
        &class,
        &String::from_utf16(&caption[..n]).ok()?,
        scope,
    )
}

// Keep the dotted version string. A Blizzard build can exceed a 16-bit version word.
fn version(value: &str) -> Option<&str> {
    if value.len() > 64 {
        return None;
    }
    let value = value.trim_matches(' ');
    let value = value
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("version"))
        .and_then(|_| value[7..].strip_prefix(' '))
        .map(|s| s.trim_start_matches(' '))
        .or_else(|| value.strip_prefix(['v', 'V']))
        .unwrap_or(value);
    ((2..=4).contains(&value.split('.').count())
        && value
            .split('.')
            .all(|part| (1..=9).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_digit()))
        && value.bytes().any(|c| matches!(c, b'1'..=b'9')))
    .then_some(value)
}

fn describe(
    process: &str,
    path: &Path,
    product: &str,
    company: &str,
    build: Option<&str>,
) -> Option<String> {
    let mut name = game(process)?;
    if !path
        .file_name()?
        .to_str()?
        .eq_ignore_ascii_case(&format!("{process}.exe"))
        || !product.eq_ignore_ascii_case("World of Warcraft")
        || !matches!(
            company.to_ascii_lowercase().as_str(),
            "blizzard entertainment"
                | "blizzard entertainment, inc."
                | "blizzard entertainment, inc"
                | "blizzard entertainment inc."
                | "blizzard entertainment inc"
        )
    {
        return None;
    }
    let dir = path.parent()?;
    if dir
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|parent| parent.eq_ignore_ascii_case("World of Warcraft"))
    {
        name = match (
            process,
            dir.file_name()?.to_str()?.to_ascii_lowercase().as_str(),
        ) {
            ("wow", "_forever_") => "World of Warcraft: Forever",
            ("wow", "_retail_") => "World of Warcraft Retail",
            ("wowclassic", "_classic_era_") => "World of Warcraft Classic Era",
            _ => name,
        }
    }
    let mut metadata = format!("Windows foreground app (untrusted): {name}.");
    if let Some(number) = build.and_then(version) {
        metadata.push_str(&format!(" Executable version {number}."));
    }
    Some(metadata)
}

// Interpret only checked offsets into the version resource's owned buffer.
struct Resource(Vec<u16>);

impl Resource {
    fn file_version(&self) -> Option<String> {
        let translations = self.query(r"\VarFileInfo\Translation", true)?;
        for pair in translations.as_chunks::<2>().0.iter().take(8) {
            for key in ["FileVersion", "ProductVersion"] {
                let path = format!(r"\StringFileInfo\{:04x}{:04x}\{key}", pair[0], pair[1]);
                let Some(raw) = self.query(&path, false).filter(|v| v.len() <= 128) else {
                    continue;
                };
                if let Some(number) = raw
                    .strip_suffix(&[0])
                    .and_then(|value| String::from_utf16(value).ok())
                    .as_deref()
                    .and_then(version)
                {
                    return Some(number.to_owned());
                }
            }
        }
        None
    }

    fn open(path: &str) -> Option<Self> {
        if !catalog::fixed_drive(path) {
            return None;
        }
        let reject = FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        for part in Path::new(path)
            .ancestors()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            // SAFETY: The full path is NUL-terminated. Reject invalid attributes too.
            if unsafe { GetFileAttributesW(&HSTRING::from(part.as_os_str())) } & reject.0 != 0 {
                return None;
            }
        }
        let file = HSTRING::from(path);
        // SAFETY: The buffer contains at least size bytes and remains alive until all queries finish.
        unsafe {
            let size = GetFileVersionInfoSizeW(&file, None);
            if !(1..=1_048_576).contains(&size) {
                return None;
            }
            let mut data = vec![0u16; (size as usize).div_ceil(2)];
            GetFileVersionInfoW(&file, None, size, data.as_mut_ptr().cast()).ok()?;
            Some(Self(data))
        }
    }

    fn query(&self, key: &str, binary: bool) -> Option<&[u16]> {
        let mut out = std::ptr::null_mut();
        let mut length = 0u32;
        let key = HSTRING::from(key);
        // SAFETY: Query the same initialized version block with a terminated key and local outputs.
        let found = unsafe {
            VerQueryValueW(
                self.0.as_ptr().cast(),
                PCWSTR(key.as_ptr()),
                &mut out,
                &mut length,
            )
        };
        if !found.as_bool() || out.is_null() {
            return None;
        }
        let offset = (out as usize).checked_sub(self.0.as_ptr() as usize)?;
        if offset % 2 != 0 {
            return None;
        }
        let count = length as usize / if binary { 2 } else { 1 };
        self.0.get(offset / 2..)?.get(..count)
    }

    fn metadata(&self, process: &str, path: &Path) -> Option<String> {
        let translations = self.query(r"\VarFileInfo\Translation", true)?;
        for pair in translations.as_chunks::<2>().0.iter().take(8) {
            let read = |field: &str| {
                let key = format!(r"\StringFileInfo\{:04x}{:04x}\{field}", pair[0], pair[1]);
                let raw = self.query(&key, false)?;
                if raw.len() > 128 {
                    return None;
                }
                String::from_utf16(raw.strip_suffix(&[0])?).ok()
            };
            let (Some(product), Some(company)) = (read("ProductName"), read("CompanyName")) else {
                continue;
            };
            let file = read("FileVersion");
            let product_version = read("ProductVersion");
            let build = file
                .as_deref()
                .and_then(version)
                .or_else(|| product_version.as_deref().and_then(version));
            if let Some(text) = describe(process, path, &product, &company, build) {
                return Some(text);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_app_cannot_cross_into_auto_or_change_title() {
        let target = Target {
            window: 4,
            pid: 11,
            process: "notepad".into(),
        };
        let key = |title, scope| fingerprint(&target, "Notepad", title, scope);
        let stamp = key("Notes", Scope::Reviewed).unwrap();
        assert_ne!(key("Another file", Scope::Reviewed), Some(stamp));
        assert!(key("Notes", Scope::Automatic).is_none());
        assert!(key("BankID", Scope::Reviewed).is_none());
        let game = Target {
            process: "wow".into(),
            ..target
        };
        assert!(fingerprint(&game, "Chrome_WidgetWin_1", "Manual", Scope::Reviewed).is_none());
    }

    #[test]
    fn require_a_game_surface_not_a_chat_title_or_filename() {
        assert!(game_surface("wow", "GxWindowClass", "World of Warcraft"));
        assert!(game_surface(
            "wowclassic",
            "GxWindowClass",
            "World of Warcraft"
        ));
        assert!(!game_surface(
            "discord",
            "GxWindowClass",
            "World of Warcraft"
        ));
        assert!(!game_surface(
            "wow",
            "Chrome_WidgetWin_1",
            "World of Warcraft"
        ));
        assert!(!game_surface(
            "wow",
            "GxWindowClass",
            "World of Warcraft - password"
        ));
        assert!(!game_surface(
            "wow",
            "GxWindowClass",
            "World of Warcraft (Private)"
        ));
        assert!(game("wow.exe.txt").is_none());
    }

    #[test]
    fn evidence_never_quotes_arbitrary_resource_text_or_paths() {
        let path = Path::new(r"C:\Users\PRIVATE\World of Warcraft\_forever_\Wow.exe");
        let info =
            |company, version| describe("wow", path, "World of Warcraft", company, Some(version));
        let company = "Blizzard Entertainment, Inc.";
        assert_eq!(
            info(company, "version 1.60.1.71427").unwrap(),
            "Windows foreground app (untrusted): World of Warcraft: Forever. Executable version 1.60.1.71427."
        );
        for bad in [
            "v0.0.0",
            "1",
            "1.2.3.4.5",
            "1.2\n",
            "1.2.3 SECRET",
            "1.9999999999",
            "中文",
        ] {
            assert_eq!(
                info(company, bad).unwrap(),
                "Windows foreground app (untrusted): World of Warcraft: Forever."
            );
        }
        assert!(info("Other", "1.2").is_none());
        assert!(describe("wow", path, "Other", company, Some("1.2")).is_none());
        assert!(describe("wowclassic", path, "World of Warcraft", company, None).is_none());
    }
}
