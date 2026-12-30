//! Explicit settings action only. Return hints for review, never credentials,
//! messages, send permissions or an assertion that the account is signed in.
use super::valid_address;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::System::Registry::*,
    core::{HSTRING, Owned, PWSTR},
};

#[derive(Deserialize)]
struct Settings {
    #[serde(rename = "AccountLocalBackup")]
    backup: Backup,
}
#[derive(Deserialize)]
struct Backup {
    #[serde(rename = "Json")]
    json: String,
}
#[derive(Deserialize)]
struct Payload {
    accounts: Vec<Account>,
}
#[derive(Deserialize)]
struct Account {
    #[serde(rename = "emailAddress")]
    email: Option<String>,
}

fn addresses(bytes: &[u8]) -> Option<Vec<String>> {
    if !(1..=1_048_576).contains(&bytes.len()) {
        return None;
    }
    let outer: Settings =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).ok()?;
    let mut nested = outer.backup.json.into_bytes();
    let payload: Option<Payload> = serde_json::from_slice(&nested).ok();
    nested.fill(0);
    Some(
        payload?
            .accounts
            .into_iter()
            .filter_map(|item| item.email)
            .filter(|a| valid_address(a))
            .collect(),
    )
}

fn subkeys(path: &str, max: u32, stop: &AtomicBool) -> Vec<String> {
    let mut key = HKEY::default();
    let mut result = Vec::new();
    // SAFETY: Read-only HKCU key with automatic close. RegEnumKeyExW receives
    // a UTF-16 buffer and its capacity in code units on each iteration.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(path),
            None,
            KEY_ENUMERATE_SUB_KEYS,
            &mut key,
        )
        .is_err()
        {
            return result;
        }
        let key = Owned::new(key);
        for i in 0..max {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            if stop.load(Ordering::Acquire)
                || RegEnumKeyExW(
                    *key,
                    i,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
                .is_err()
            {
                break;
            }
            if let Ok(name) = String::from_utf16(&buf[..len as usize])
                && !name.contains(['\\', '\0'])
            {
                result.push(name);
            }
        }
    }
    result
}

fn field(path: &str, name: &str) -> Option<String> {
    let mut data = [0u16; 256];
    let mut size = size_of_val(&data) as u32;
    // SAFETY: Only the two fixed address fields are read. The byte capacity
    // includes room for the terminator of a REG_SZ value.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(path),
            &HSTRING::from(name),
            RRF_RT_REG_SZ | RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    if !size.is_multiple_of(2) {
        return None;
    }
    let address = String::from_utf16(data.get(..size as usize / 2)?).ok()?;
    let address = address.trim_end_matches('\0');
    valid_address(address).then(|| address.to_owned())
}

fn hint(address: String) -> (String, String) {
    let provider = if matches!(
        address
            .split_once('@')
            .map(|(_, d)| d.to_ascii_lowercase())
            .as_deref(),
        Some("gmail.com" | "googlemail.com")
    ) {
        "Gmail"
    } else {
        "Outlook"
    };
    (provider.into(), address)
}

pub fn discover(stop: &AtomicBool) -> Vec<(String, String)> {
    let mut known = BTreeMap::new();
    if !stop.load(Ordering::Acquire)
        && let Some(root) = crate::veya::local_app_data()
        && let Some(mut bytes) =
            crate::client::trust::snapshot(&root.join(r"Microsoft\Olk\UserSettings.json"))
    {
        let accounts = addresses(&bytes);
        bytes.fill(0);
        for address in accounts.into_iter().flatten() {
            known.entry(address.to_ascii_lowercase()).or_insert(address);
            if known.len() >= 128 {
                break;
            }
        }
    }
    for version in ["16.0", "15.0"] {
        if stop.load(Ordering::Acquire) {
            return Vec::new();
        }
        let root = format!(r"Software\Microsoft\Office\{version}\Outlook\Profiles");
        for profile in subkeys(&root, 32, stop) {
            let accounts = format!(r"{root}\{profile}\9375CFF0413111d3B88A00104B2A6676");
            for entry in subkeys(&accounts, 64, stop) {
                if stop.load(Ordering::Acquire) {
                    return Vec::new();
                }
                if entry.len() != 8 || !entry.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let path = format!(r"{accounts}\{entry}");
                if let Some(address) = ["Email", "SMTP Address"]
                    .iter()
                    .find_map(|name| field(&path, name))
                {
                    known.entry(address.to_ascii_lowercase()).or_insert(address);
                }
            }
        }
    }
    if stop.load(Ordering::Acquire) {
        return Vec::new();
    }
    known.into_values().take(128).map(hint).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_outlook_account_fields_produce_hints() {
        let payload = serde_json::json!({"accounts":[
            {"emailAddress":"Work@example.com","alias":"wrong@example.com"},
            {"alias":"ignored@example.com"},
            {"emailAddress":"one@example.com;two@example.com"},
            {"emailAddress":"demo@gmail.com"}
        ]});
        let mut data = serde_json::json!({"AccountLocalBackup":{"Json":payload.to_string()},"emailAddress":"unrelated@example.com"}).to_string();
        let found = addresses(data.as_bytes())
            .unwrap()
            .into_iter()
            .map(hint)
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                ("Outlook".into(), "Work@example.com".into()),
                ("Gmail".into(), "demo@gmail.com".into())
            ]
        );
        data.pop();
        assert!(addresses(data.as_bytes()).is_none());
        assert!(addresses(&vec![b' '; 1_048_577]).is_none());
    }
}
