use crate::{Failure, check_deadline};
use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    AO_NOERRORUI, ApplicationActivationManager, IApplicationActivationManager, SIGDN_NORMALDISPLAY,
};
use windows::core::{HSTRING, PCWSTR};

#[path = "start_items.rs"]
mod items;
pub(crate) use items::{Entry, restricted};
use items::{ReadError, display_name, next_item, start_items};

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Changed => Failure::Changed,
            ReadError::Failed => Failure::Failed,
        }
    }
}

pub(crate) fn resolve(expected: &Entry, expires: u64) -> Result<Entry, Failure> {
    check_deadline(expires)?;
    if !expected.allowed() {
        return Err(Failure::Denied);
    }

    let items = start_items().map_err(|_| Failure::Failed)?;
    let wanted: Vec<u16> = expected.name.encode_utf16().collect();
    let mut selected = None;
    while let Some(item) = next_item(&items)? {
        check_deadline(expires)?;
        let name: Vec<u16> = display_name(&item, SIGDN_NORMALDISPLAY)?
            .trim()
            .encode_utf16()
            .collect();
        // SAFETY: Both UTF-16 slices live through the length-delimited comparison.
        let comparison = unsafe { CompareStringOrdinal(&wanted, &name, true) };
        if comparison.0 == 0 {
            return Err(Failure::Changed);
        }
        if comparison == CSTR_EQUAL {
            if selected.is_some() {
                return Err(Failure::Changed);
            }
            selected = Some(item);
        }
    }
    let current = Entry::read(&selected.ok_or(Failure::Changed)?)?;
    if &current != expected {
        return Err(Failure::Changed);
    }
    check_deadline(expires)?;
    Ok(current)
}

pub(crate) fn launch(entry: Entry, expires: u64) -> Result<(), Failure> {
    let current = resolve(&entry, expires)?;
    if current.package.is_empty() {
        // Even the one permitted Edge metadata flag is never passed as an argument.
        return crate::launch::executable(&current.target, None, expires);
    }

    let id = HSTRING::from(&current.id);
    // SAFETY: COM is initialized and the manager is only used on this thread.
    let manager: IApplicationActivationManager =
        unsafe { CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| Failure::Failed)?;
    check_deadline(expires)?;
    // SAFETY: The verified AppsFolder ID lives through the call and contains no NUL.
    // This activates a package with no argument, file, protocol or shell verb.
    unsafe { manager.ActivateApplication(&id, PCWSTR::null(), AO_NOERRORUI) }
        .map(|_| ())
        .map_err(|_| Failure::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    fn sample() -> Entry {
        Entry {
            name: "Example".into(),
            id: "Example.Reader".into(),
            package: String::new(),
            target: r"C:\Apps\Reader.exe".into(),
            arguments: String::new(),
        }
    }

    #[test]
    fn denies_unreviewed_arguments_and_restricted_targets() {
        let mut entry = sample();
        assert!(entry.allowed());
        for value in [
            "Installer",
            "PowerShell 7",
            "cmd",
            "Foo & Bar",
            "Example\0",
            "Task Manager",
        ] {
            let mut invalid = sample();
            invalid.name = value.into();
            assert!(!invalid.allowed());
        }
        for value in [
            "",
            "Example.Console\0",
            "Microsoft.WindowsTerminal_abc!App",
            "Example.wsl",
        ] {
            let mut invalid = sample();
            invalid.id = value.into();
            assert!(!invalid.allowed());
        }
        for target in [
            r"C:\Apps\pwsh.exe",
            r"C:\Apps\unins000.exe",
            r"C:\Apps\Test.cmd",
            "reader.exe",
        ] {
            let mut invalid = sample();
            invalid.target = target.into();
            assert!(!invalid.allowed());
        }
        entry.arguments = "--source-shortcut-location=start-menu".into();
        assert!(!entry.allowed());
        entry.target = r"C:\Apps\msedge.exe".into();
        assert!(entry.allowed());
        entry.target = r"C:\Apps\brave.exe".into();
        assert!(entry.allowed());
        entry.target = r"C:\Apps\notepad.exe".into();
        assert!(!entry.allowed());
        entry.target = r"C:\Apps\msedge.exe".into();
        entry.arguments.push_str(" https://example.com");
        assert!(!entry.allowed());
        assert!(matches!(resolve(&sample(), 0), Err(Failure::Expired)));
        assert!(matches!(
            resolve(&entry, crate::now() + 5000),
            Err(Failure::Denied)
        ));
    }

    #[test]
    fn package_must_match_exact_identity_and_have_no_secondary_target() {
        let mut entry = Entry {
            id: "Example.Reader_abc!App".into(),
            package: "Example.Reader_abc".into(),
            ..sample()
        };
        assert!(!entry.allowed());
        entry.target.clear();
        assert!(entry.allowed());
        for value in [
            "Other_abc!App",
            "Example.Reader_abc!",
            "Example.Reader_abc!App!Other",
            "Example.Reader_abc!App\0Other",
            "Example.Reader_abc!App /open",
        ] {
            entry.id = value.into();
            assert!(!entry.allowed());
        }
    }

    #[test]
    #[ignore = "Reads the current Windows Start catalog. Does not launch anything."]
    fn resolves_live_apps_without_launching() {
        // SAFETY: This worker thread initializes and releases its own COM apartment.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        {
            let items = start_items().unwrap();
            let mut names = std::collections::HashMap::new();
            while let Some(item) = next_item(&items).unwrap() {
                let name = display_name(&item, SIGDN_NORMALDISPLAY).unwrap();
                names
                    .entry(name.trim().to_uppercase())
                    .and_modify(|existing| *existing = None)
                    .or_insert(Some(item));
            }
            let mut examples = [None, None];
            for item in names.into_values().flatten() {
                if let Ok(entry) = Entry::read(&item)
                    && entry.allowed()
                {
                    examples[usize::from(!entry.package.is_empty())].get_or_insert(entry);
                }
            }
            assert!(examples.iter().any(Option::is_some));
            for mut entry in examples.into_iter().flatten() {
                let started = std::time::Instant::now();
                assert!(resolve(&entry, crate::now() + 5000).is_ok());
                eprintln!("Verified Start entry in {:?}", started.elapsed());
                entry.id.push('x');
                assert!(matches!(
                    resolve(&entry, crate::now() + 5000),
                    Err(Failure::Changed)
                ));
            }
        }
        // SAFETY: All COM interfaces have dropped.
        unsafe { CoUninitialize() };
    }
}
