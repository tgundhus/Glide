//! Preserve the existing encrypted format. The only persistent record is an
//! individually confirmed alias bound to app, explicit address and roster name.
use super::{
    check, publish,
    roster::{address, valid_name},
};
use crate::{synth::voices, veya};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Mutex, atomic::AtomicBool},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

const PURPOSE: &[u8] = b"Glide.SpeakerMemory.v1";
const FILE: &str = "speaker-names.bin";
const LIFETIME: u64 = 90 * 86400;
const LIMIT: usize = 128;
static GATE: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Entry {
    account: String,
    roster: String,
    name: String,
    confirmed: u64,
}

fn digest(s: &str) -> String {
    format!("{:X}", Sha256::digest(s.to_uppercase().as_bytes()))
}

fn keys(app: &str, id: &str, name: &str) -> Option<(String, String)> {
    (matches!(app, "Teams" | "Slack" | "Zoom" | "Webex" | "Discord")
        && address(id)
        && valid_name(name))
    .then(|| (digest(&format!("{app}\0{id}")), digest(name)))
}

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: Each byte is uniquely borrowed, initialized storage.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

fn dpapi(input: &[u8], protect: bool) -> Result<Vec<u8>, ()> {
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: Both input buffers remain valid during the synchronous call.
    // DPAPI returns LocalAlloc storage which we wipe and release exactly once.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &blob(input),
                null(),
                &blob(PURPOSE),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &blob(input),
                null_mut(),
                &blob(PURPOSE),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(());
        }
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let copy = bytes.to_vec();
        wipe(bytes);
        LocalFree(output.pbData.cast());
        Ok(copy)
    }
}

pub(super) fn folder() -> Result<PathBuf, ()> {
    Ok(veya::local_app_data().ok_or(())?.join("Clicky"))
}

fn validate(bytes: &[u8]) -> Result<Vec<Entry>, ()> {
    let entries: Vec<Entry> = serde_json::from_slice(bytes).map_err(|_| ())?;
    let hash = |s: &str| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
    };
    let mut accounts = HashSet::new();
    if entries.len() > LIMIT
        || entries.iter().any(|e| {
            !hash(&e.account)
                || !hash(&e.roster)
                || !valid_name(&e.name)
                || !accounts.insert(e.account.as_str())
        })
    {
        return Err(());
    }
    Ok(entries)
}

fn read(path: &Path) -> Result<Vec<Entry>, ()> {
    if fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        return Ok(Vec::new());
    }
    let (mut file, len) = voices::lease(path, false)?;
    if !(1..=131072).contains(&len) {
        return Err(());
    }
    let mut encrypted = vec![0; len as usize];
    file.read_exact(&mut encrypted).map_err(|_| ())?;
    let mut bytes = dpapi(&encrypted, false)?;
    let entries = validate(&bytes);
    wipe(&mut bytes);
    entries
}

pub(super) fn clear() -> Result<(), ()> {
    let _guard = GATE.lock().map_err(|_| ())?;
    let parent = folder()?;
    if fs::symlink_metadata(&parent).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        return Ok(());
    }
    let _pins = voices::pin_directory(&parent)?;
    match fs::remove_file(parent.join(FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        _ => Err(()),
    }
}

pub(super) struct Aliases(Vec<Entry>);

impl Aliases {
    pub fn find(&self, app: &str, id: &str, roster: &str) -> Option<String> {
        let (account, roster) = keys(app, id, roster)?;
        self.0
            .iter()
            .find(|e| e.account == account && e.roster == roster)
            .map(|e| e.name.clone())
    }
}

fn recent(entries: &mut Vec<Entry>, now: u64) {
    entries.retain(|e| e.confirmed <= now && now - e.confirmed < LIFETIME);
}

pub(super) fn access(
    parent: &Path,
    app: &str,
    confirmations: &[(&str, &str, &str)],
    cancel: &AtomicBool,
) -> Result<Aliases, ()> {
    let _guard = GATE.lock().map_err(|_| ())?;
    check(cancel)?;
    let _pins = voices::pin_directory(parent)?;
    let path = parent.join(FILE);
    let mut entries = read(&path)?;
    let before = entries.len();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?
        .as_secs();
    recent(&mut entries, now);
    for &(id, roster, name) in confirmations {
        let (account, roster) = keys(app, id, roster).ok_or(())?;
        if !valid_name(name) {
            return Err(());
        }
        entries.retain(|e| e.account != account);
        entries.insert(
            0,
            Entry {
                account,
                roster,
                name: name.into(),
                confirmed: now,
            },
        );
    }
    entries.truncate(LIMIT);
    check(cancel)?;
    if before != entries.len() || !confirmations.is_empty() {
        if entries.is_empty() {
            fs::remove_file(path).map_err(|_| ())?;
        } else {
            let mut bytes = serde_json::to_vec(&entries).map_err(|_| ())?;
            let encrypted = dpapi(&bytes, true);
            wipe(&mut bytes);
            let encrypted = encrypted?;
            publish(parent, FILE, true, cancel, |out| {
                out.write_all(&encrypted).map_err(|_| ())
            })?;
        }
    }
    check(cancel)?;
    Ok(Aliases(entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reuse_needs_a_fresh_match_and_expires_after_ninety_days() {
        let (account, roster) = keys("Teams", "test@example.org", "Zoë").unwrap();
        let mut aliases = Aliases(vec![Entry {
            account,
            roster,
            name: "Zoe".into(),
            confirmed: 100,
        }]);
        assert_eq!(
            aliases.find("Teams", "TEST@example.org", "ZOË").as_deref(),
            Some("Zoe")
        );
        assert!(aliases.find("Slack", "test@example.org", "Zoë").is_none());
        assert!(aliases.find("Teams", "test@example.org", "Other").is_none());
        assert!(aliases.find("Teams", "test", "Zoë").is_none());
        recent(&mut aliases.0, LIFETIME + 100);
        assert!(aliases.0.is_empty());
    }
    #[test]
    fn cache_schema_and_current_user_protection_round_trip() {
        let (account, roster) = keys("Slack", "demo@example.org", "Alex").unwrap();
        let data = serde_json::to_vec(&vec![Entry {
            account,
            roster,
            name: "Synthetic Alias".into(),
            confirmed: 42,
        }])
        .unwrap();
        let protected = dpapi(&data, true).unwrap();
        assert!(!protected.windows(15).any(|s| s == b"Synthetic Alias"));
        let restored = dpapi(&protected, false).unwrap();
        assert_eq!(validate(&restored).unwrap()[0].name, "Synthetic Alias");
        assert!(validate(br#"[{"Voice":"forbidden"}]"#).is_err());
    }
}
