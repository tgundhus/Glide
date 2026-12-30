// Shared read-only AppsFolder adapter. The launcher still re-reads the complete
// entry, rejects duplicate names and validates the physical target at dispatch.
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::LazyLock;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VT_BSTR, VT_EMPTY, VT_LPWSTR, VT_NULL};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT,
    PropertiesSystem::PSGetPropertyKeyFromName, SHGetKnownFolderItem, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::core::{BSTR, Interface, PCWSTR, w};

#[derive(Debug)]
pub(crate) enum ReadError {
    Changed,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) id: String,
    pub(crate) package: String,
    pub(crate) target: String,
    pub(crate) arguments: String,
}

// The UI's filtered Start index is only a search aid.
const CHROMIUM_SHORTCUTS: [&str; 4] = ["msedge.exe", "chrome.exe", "brave.exe", "vivaldi.exe"];

pub(crate) fn restricted(name: &str) -> bool {
    static RESTRICTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)uninstall|unins\d|remove|setup|installer|updater|repair|administrat|terminal|powershell|shell|prompt|",
            r"script|regedit|taskmgr|task manager|windows tools|computer management|control panel|event viewer|",
            r"device manager|task scheduler|registry editor|conemu|mintty|alacritty|wezterm|windows security|",
            r"\b(admin|cmd|pwsh|bash|wsl|sudo|runas|python\w*|node|ruby|perl|reg|mmc|mshta|msiexec|rundll32|",
            r"regsvr32|conhost|diskpart|shutdown|install|update|reset|cleanup|ubuntu|debian|wt|services|bcdedit|",
            r"control|netsh|msconfig|schtasks|sc|csc|msbuild|dotnet|javaw?|wslhost|cmder|zsh|sh)\b"
        ))
        .expect("fixed application exclusion pattern")
    });
    RESTRICTED.is_match(name)
}

impl Entry {
    pub(crate) fn allowed(&self) -> bool {
        if self.name.is_empty()
            || self.name.encode_utf16().count() > 100
            || self.name.trim() != self.name
            || self
                .name
                .contains(['\\', '/', ':', '"', '|', '&', ';', '<', '>'])
            || self.id.is_empty()
            || self.name.contains(char::is_control)
            || self.id.contains(char::is_control)
            || restricted(&self.name)
            || restricted(&self.id)
        {
            return false;
        }
        if !self.package.is_empty() {
            let Some((family, application)) = self.id.split_once('!') else {
                return false;
            };
            let id_character = |byte: u8| byte.is_ascii_alphanumeric() || b"-.".contains(&byte);
            return family == self.package
                && !application.is_empty()
                && family
                    .bytes()
                    .all(|byte| byte == b'_' || id_character(byte))
                && application.bytes().all(id_character)
                && self.target.is_empty()
                && self.arguments.is_empty();
        }

        // launch::executable independently checks the drive, physical path and file handle.
        let target = Path::new(&self.target);
        target.is_absolute()
            && target
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
            && target
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| !restricted(stem))
            && (self.arguments.is_empty()
                || (target.file_name().is_some_and(|name| {
                    CHROMIUM_SHORTCUTS
                        .iter()
                        .any(|known| name.eq_ignore_ascii_case(known))
                }) && self.arguments == "--source-shortcut-location=start-menu"))
    }

    pub(crate) fn read(item: &IShellItem) -> Result<Self, ReadError> {
        let details: IShellItem2 = item.cast().map_err(|_| ReadError::Changed)?;
        let property = |name: PCWSTR| -> Result<String, ReadError> {
            let mut key = Default::default();
            // SAFETY: The only inputs are static, terminated property names below.
            unsafe { PSGetPropertyKeyFromName(name, &mut key) }.map_err(|_| ReadError::Failed)?;
            // SAFETY: The property key and item are live on the same COM thread.
            let value = unsafe { details.GetProperty(&key) }.map_err(|_| ReadError::Changed)?;
            match value.vt() {
                VT_EMPTY | VT_NULL => Ok(String::new()),
                VT_BSTR | VT_LPWSTR => {
                    let text = BSTR::try_from(&value).map_err(|_| ReadError::Changed)?;
                    String::try_from(text).map_err(|_| ReadError::Changed)
                }
                _ => Err(ReadError::Changed),
            }
        };
        Ok(Self {
            name: display_name(item, SIGDN_NORMALDISPLAY)?.trim().to_owned(),
            id: display_name(item, SIGDN_DESKTOPABSOLUTEPARSING)?,
            package: property(w!("System.AppUserModel.PackageFamilyName"))?,
            target: property(w!("System.Link.TargetParsingPath"))?,
            arguments: property(w!("System.Link.Arguments"))?,
        })
    }
}

pub(crate) fn display_name(item: &IShellItem, format: SIGDN) -> Result<String, ReadError> {
    // SAFETY: GetDisplayName returns an owned, NUL-terminated COM allocation. Copy
    // before releasing it exactly once, even when decoding the UTF-16 fails.
    unsafe {
        let name = item
            .GetDisplayName(format)
            .map_err(|_| ReadError::Changed)?;
        if name.is_null() {
            return Err(ReadError::Changed);
        }
        let result = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        result.map_err(|_| ReadError::Changed)
    }
}

pub(crate) fn start_items() -> windows::core::Result<IEnumShellItems> {
    // SAFETY: Use the Windows AppsFolder namespace on the initialized COM thread.
    // Never parse a caller-controlled path, identifier, or URI as a shell item.
    unsafe {
        let root: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        root.BindToHandler(None, &BHID_EnumItems)
    }
}

pub(crate) fn next_item(items: &IEnumShellItems) -> Result<Option<IShellItem>, ReadError> {
    let mut item = None;
    // SAFETY: Exactly one writable slot is provided, so the count output is optional.
    unsafe { items.Next(std::slice::from_mut(&mut item), None) }.map_err(|_| ReadError::Changed)?;
    Ok(item)
}
