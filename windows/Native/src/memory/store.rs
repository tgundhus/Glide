//! Compatible with Clicky's RecentMemory v1. Persist only a DPAPI-protected
//! bounded JSON list, replace atomically, and never overwrite an unreadable file.
use super::{Item, LIMIT};
use crate::{synth::voices, veya};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU64, Ordering},
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

const PURPOSE: &[u8] = b"Glide.RecentMemory.v1";
const MAX: usize = 131072;
const APPS: &str = "app-usage.bin";
const RECENT: &str = "recent.bin";

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: each byte is exclusively borrowed initialized storage.
        unsafe { std::ptr::write_volatile(byte, 0) }
    }
}
fn dpapi(input: &[u8], protect: bool) -> Result<Vec<u8>, ()> {
    if input.is_empty() || input.len() > MAX {
        return Err(());
    }
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: both buffers live throughout the synchronous, current-user call.
    // DPAPI returns one LocalAlloc buffer, wiped before release.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &blob(input),
                null(),
                &blob(PURPOSE),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &blob(input),
                null_mut(),
                &blob(PURPOSE),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err(());
        }
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = (bytes.len() <= MAX).then(|| bytes.to_vec()).ok_or(());
        wipe(bytes);
        LocalFree(out.pbData.cast());
        copy
    }
}

fn path(apps: bool) -> Result<PathBuf, ()> {
    Ok(veya::local_app_data()
        .ok_or(())?
        .join("Clicky")
        .join(if apps { APPS } else { RECENT }))
}

fn parse(bytes: &[u8], apps: bool) -> Result<Vec<Item>, ()> {
    let items: Vec<Item> = serde_json::from_slice(bytes).map_err(|_| ())?;
    if items.len() > LIMIT || items.iter().any(|i| !i.valid() || (i.app == "app") != apps) {
        return Err(());
    }
    Ok(items)
}

pub(super) fn read(apps: bool) -> Result<Vec<Item>, ()> {
    let path = path(apps)?;
    if missing(&path) {
        return Ok(Vec::new());
    }
    let _pins = voices::pin_directory(path.parent().ok_or(())?)?;
    let (mut file, len) = voices::lease(&path, false)?;
    if !(1..=MAX as u64).contains(&len) {
        return Err(());
    }
    let mut encrypted = vec![0; len as usize];
    file.read_exact(&mut encrypted).map_err(|_| ())?;
    let mut plain = dpapi(&encrypted, false)?;
    let result = parse(&plain, apps);
    wipe(&mut plain);
    result
}

fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

fn remove(path: &Path) -> Result<(), ()> {
    if missing(path) {
        return Ok(());
    }
    let _pins = voices::pin_directory(path.parent().ok_or(())?)?;
    fs::remove_file(path).map_err(|_| ())
}

pub(super) fn clear() -> Result<(), ()> {
    let apps = remove(&path(true)?);
    apps.and(remove(&path(false)?))
}

pub(super) fn write(apps: bool, items: &[Item], permitted: impl Fn() -> bool) -> Result<(), ()> {
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    if !permitted() {
        return Err(());
    }
    let path = path(apps)?;
    if items.is_empty() {
        return remove(&path);
    }
    let mut plain = serde_json::to_vec(items).map_err(|_| ())?;
    let encrypted = dpapi(&plain, true);
    wipe(&mut plain);
    let encrypted = encrypted?;
    let parent = path.parent().ok_or(())?;
    // An opted-in profile necessarily already has a local Clicky folder.
    let _pins = voices::pin_directory(parent)?;
    let stage = parent.join(format!(
        ".recent-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&stage)
        .map_err(|_| ())?;
    let result = (|| {
        file.write_all(&encrypted)
            .and_then(|_| file.sync_all())
            .map_err(|_| ())?;
        drop(file);
        if !permitted() {
            return Err(());
        }
        fs::rename(&stage, &path).map_err(|_| ())
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn category_boundary_and_protection() {
        let row = Item::new("app", "", "Notepad", super::super::stamp::now());
        let bytes = serde_json::to_vec(&[row]).unwrap();
        assert!(parse(&bytes, false).is_err());
        let mut encrypted = dpapi(&bytes, true).unwrap();
        assert_ne!(encrypted, bytes);
        assert_eq!(dpapi(&encrypted, false).unwrap(), bytes);
        let last = encrypted.last_mut().unwrap();
        *last ^= 1;
        assert!(dpapi(&encrypted, false).is_err());
    }
}
