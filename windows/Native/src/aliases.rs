//! User-approved, local recognizer vocabulary. No target lookup, transcript
//! substitution or action execution. Only preferred spellings reach speech.
use crate::mail;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ptr::{null, null_mut};
use unicode_normalization::UnicodeNormalization;
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

const KEY: &str = "EncryptedSpeechHints";
const PURPOSE: &[u8] = b"Glide.SpeechHints.v1";
const MAX: usize = 128;
const INVALID: &str = "Check the JSON format and use only the fields in the prompt.";
const UNREADABLE: &str = "Couldn’t open saved spellings. No changes made.";
const PAUSED: &str = "Turn off Anonymous mode to manage names and inboxes.";
const CONFLICT: &str = "That spelling already has a different match. Edit it first.";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Contact,
    App,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Contact => "Contact",
            Self::App => "App",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Name {
    pub scope: Scope,
    pub alias: String,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mailbox {
    provider: String,
    address: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    #[serde(default)]
    mailboxes: Vec<Mailbox>,
    #[serde(default)]
    names: Vec<Name>,
}

fn enabled(profile: &Value) -> Result<()> {
    if !profile.is_object()
        || profile
            .get("AnonymousMode")
            .is_some_and(|v| v.as_bool() != Some(false))
    {
        return Err(PAUSED);
    }
    Ok(())
}

// If the user switched modes after reviewing entries, keep existing private
// data unchanged. A generic destination can still be set while anonymous.
pub(crate) fn respect_anonymity(original: &Value, draft: &mut Value) {
    if enabled(draft).is_ok() {
        return;
    }
    for key in [KEY, "Mail", "MailDefault"] {
        if key == "MailDefault"
            && matches!(
                draft[key].as_str(),
                Some("" | "Google" | "Outlook" | "OutlookWeb")
            )
        {
            continue;
        }
        if let Some(saved) = original.get(key) {
            draft[key] = saved.clone();
        } else if let Some(values) = draft.as_object_mut() {
            values.remove(key);
        }
    }
}

fn normalized(word: &str) -> String {
    word.nfkc().flat_map(char::to_lowercase).collect()
}

// Speech prompts must stay short and noun-like. Reject instructions, URLs,
// e-mail addresses, line breaks, bidi controls and other invisible characters.
fn valid(text: &str) -> bool {
    let mut words = 0;
    (2..=48).contains(&text.encode_utf16().count())
        && text.split(' ').all(|word| {
            words += 1;
            words <= 5
                && word.chars().any(char::is_alphabetic)
                && word.chars().all(|c| {
                    c.is_alphabetic() || c.is_ascii_digit() || matches!(c, '-' | '\'' | '’')
                })
                && !matches!(
                    normalized(word).as_str(),
                    "open"
                        | "launch"
                        | "start"
                        | "send"
                        | "write"
                        | "click"
                        | "delete"
                        | "press"
                        | "run"
                        | "close"
                        | "call"
                        | "message"
                        | "type"
                        | "paste"
                        | "ignore"
                        | "password"
                        | "token"
                        | "åpne"
                        | "opne"
                        | "skriv"
                        | "klikk"
                        | "slett"
                        | "trykk"
                        | "kjør"
                        | "lukk"
                        | "ring"
                        | "melding"
                        | "passord"
                )
        })
}

fn add(names: &mut Vec<Name>, item: Name) -> Result<bool> {
    if !valid(&item.name) || !valid(&item.alias) {
        return Err("Use short names without commands, links or account details.");
    }
    let key = normalized(&item.alias);
    for saved in names.iter() {
        if key == normalized(&saved.alias) {
            return if item.name == saved.name && item.scope == saved.scope {
                Ok(false)
            } else {
                Err(CONFLICT)
            };
        }
    }
    if names.len() >= MAX {
        return Err("Remove a spelling before adding another. The limit is 128.");
    }
    names.push(item);
    Ok(true)
}

fn dpapi(input: &[u8], protect: bool) -> Result<Vec<u8>> {
    if input.is_empty() || input.len() > 65536 {
        return Err(UNREADABLE);
    }
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI borrows the input and purpose only during the synchronous
    // operation. Wipe and free its LocalAlloc result before returning.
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
            return Err(UNREADABLE);
        }
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = bytes.to_vec();
        for b in bytes {
            std::ptr::write_volatile(b, 0);
        }
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

pub(crate) fn saved(profile: &Value) -> Result<Vec<Name>> {
    enabled(profile)?;
    let Some(data) = profile.get(KEY) else {
        return Ok(Vec::new());
    };
    let encoded = data
        .as_str()
        .filter(|s| s.len() <= 90_000)
        .ok_or(UNREADABLE)?;
    let sealed = STANDARD.decode(encoded).map_err(|_| UNREADABLE)?;
    let mut plain = dpapi(&sealed, false)?;
    let decoded = serde_json::from_slice::<Vec<Name>>(&plain);
    plain.fill(0);
    let names = decoded.map_err(|_| UNREADABLE)?;
    let mut seen = std::collections::HashSet::new();
    if names.len() > MAX
        || names.iter().any(|item| {
            !valid(&item.name) || !valid(&item.alias) || !seen.insert(normalized(&item.alias))
        })
    {
        return Err(UNREADABLE);
    }
    Ok(names)
}

pub(crate) fn spellings(profile: &Value) -> Vec<String> {
    if profile
        .get("Context")
        .is_some_and(|v| v.as_bool() != Some(true))
    {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::new();
    saved(profile)
        .unwrap_or_default()
        .into_iter()
        .rev()
        .filter_map(|item| seen.insert(normalized(&item.name)).then_some(item.name))
        .collect()
}

fn store(profile: &mut Value, names: &[Name]) -> Result<()> {
    if names.is_empty() {
        profile.as_object_mut().ok_or(INVALID)?.remove(KEY);
    } else {
        let mut plain = serde_json::to_vec(names).map_err(|_| INVALID)?;
        let encrypted = dpapi(&plain, true);
        plain.fill(0);
        profile[KEY] = Value::String(STANDARD.encode(encrypted?));
    }
    Ok(())
}

pub(crate) fn edit(profile: &mut Value, index: Option<usize>, item: Option<Name>) -> Result<()> {
    let mut names = saved(profile)?;
    if let Some(i) = index {
        if i >= names.len() {
            return Err("Select a saved spelling first.");
        }
        names.remove(i);
    }
    if let Some(item) = item
        && !add(&mut names, item)?
    {
        return Err("That spelling is already saved.");
    }
    store(profile, &names)
}

// A preview has no effects. Only explicit approval can merge the two owned
// fields into the panel's private draft. The panel's Save commits the draft.
pub(crate) struct Preview {
    pub text: String,
    changes: Vec<(&'static str, Value)>,
}

impl Preview {
    pub fn stage(self, draft: &mut Value) -> Result<()> {
        enabled(draft)?;
        for (key, value) in self.changes {
            draft[key] = value;
        }
        Ok(())
    }
}

pub(crate) fn review(profile: &Value, input: &str) -> Result<Preview> {
    enabled(profile)?;
    if input.encode_utf16().count() > 4096 {
        return Err("Paste up to 4,096 characters at a time.");
    }
    // Serde structs also accept positional arrays. Require explicit field
    // names, then decode the original input to reject duplicate fields.
    let shape: Value = serde_json::from_str(input).map_err(|_| INVALID)?;
    if !shape.is_object()
        || ["names", "mailboxes"].iter().any(|&key| {
            shape.get(key).is_some_and(|v| {
                !v.as_array()
                    .is_some_and(|rows| rows.iter().all(Value::is_object))
            })
        })
    {
        return Err(INVALID);
    }
    let import: Import = serde_json::from_str(input).map_err(|_| INVALID)?;
    if import.mailboxes.len() + import.names.len() > 8 {
        return Err("Review up to eight suggestions at a time.");
    }
    let mut preview = Preview {
        text: String::new(),
        changes: Vec::new(),
    };
    if !import.mailboxes.is_empty() {
        let mut mailboxes = match profile.get("Mail") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(list)) => list.clone(),
            _ => return Err("Check your saved inboxes first."),
        };
        let count = mailboxes.len();
        for item in import.mailboxes {
            let Mailbox { provider, address } = item;
            if !matches!(provider.as_str(), "Gmail" | "Outlook") || !mail::valid_address(&address) {
                return Err("Use Gmail or Outlook and one valid address per inbox.");
            }
            if let Some(existing) = mailboxes.iter().find(|v| {
                v["Address"]
                    .as_str()
                    .is_some_and(|value| value.eq_ignore_ascii_case(&address))
            }) {
                if existing["Provider"] != provider {
                    return Err("That address has a different provider. Check the inbox first.");
                }
                continue;
            }
            if mailboxes.len() >= 256 {
                return Err("Remove a saved inbox before adding another.");
            }
            preview.text.push_str(&format!("{provider}  {address}\n"));
            mailboxes.push(json!({"Provider":provider, "Address":address}));
        }
        if mailboxes.len() != count {
            preview.changes.push(("Mail", Value::Array(mailboxes)));
        }
    }
    if !import.names.is_empty() {
        let mut names = saved(profile)?;
        let count = names.len();
        for item in import.names {
            let label = format!("{}  {} → {}\n", item.scope.label(), item.alias, item.name);
            if add(&mut names, item)? {
                preview.text.push_str(&label);
            }
        }
        if names.len() != count {
            let mut patch = json!({});
            store(&mut patch, &names)?;
            preview.changes.push((KEY, patch[KEY].take()));
        }
    }
    if preview.changes.is_empty() {
        return Err("No new inboxes or spellings to add.");
    }
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "mailboxes":[{"provider":"Gmail","address":"a@example.org"}],
        "names":[{"scope":"contact","alias":"Asa","name":"Åsa Lund"}]
    }"#;

    #[test]
    fn reviewed_import_is_private_atomic_and_idempotent() {
        let mut draft = json!({"Future":true,"MailDefault":"Google","Mail":[]});
        let before = draft.clone();
        let preview = review(&draft, SAMPLE).unwrap();
        assert!(preview.text.contains("a@example.org"));
        assert!(preview.text.contains("Asa → Åsa Lund"));
        assert_eq!(draft, before);
        preview.stage(&mut draft).unwrap();
        assert_eq!(draft["Future"], true);
        assert_eq!(draft["MailDefault"], "Google");
        assert_eq!(draft["Mail"][0]["Provider"], "Gmail");
        assert_eq!(draft["Mail"][0]["Address"], "a@example.org");
        assert!(!draft.to_string().contains("Åsa"));
        assert_eq!(spellings(&draft), ["Åsa Lund"]);
        assert!(review(&draft, SAMPLE).is_err());
        assert!(review(&draft, &SAMPLE.replace("Åsa Lund", "Ada Lund")).is_err());
        let updated = Name {
            scope: Scope::Contact,
            alias: "Asa".into(),
            name: "Åsa Svensson".into(),
        };
        edit(&mut draft, Some(0), Some(updated)).unwrap();
        assert_eq!(spellings(&draft), ["Åsa Svensson"]);
        edit(&mut draft, Some(0), None).unwrap();
        assert!(draft.get(KEY).is_none());
    }

    #[test]
    fn private_mode_prevents_staging_and_reuse_and_preserves_prior_entries() {
        let mut profile = json!({"Mail":[{"Provider":"Outlook","Address":"old@example.org"}]});
        review(&profile, SAMPLE)
            .unwrap()
            .stage(&mut profile)
            .unwrap();
        let mut draft = profile.clone();
        let extra = &SAMPLE
            .replace("a@example.org", "b@example.org")
            .replace("Asa", "Other");
        let pending = review(&draft, extra).unwrap();
        edit(&mut draft, Some(0), None).unwrap();
        draft["Mail"] = json!([]);
        draft["AnonymousMode"] = true.into();
        assert!(pending.stage(&mut draft).is_err());
        assert!(review(&draft, SAMPLE).is_err());
        assert!(edit(&mut draft, Some(0), None).is_err());
        respect_anonymity(&profile, &mut draft);
        assert_eq!(draft["Mail"], profile["Mail"]);
        assert_eq!(draft[KEY], profile[KEY]);
        assert!(spellings(&draft).is_empty());
        draft["AnonymousMode"] = false.into();
        draft["Context"] = false.into();
        assert!(spellings(&draft).is_empty());
        draft["Context"] = true.into();
        draft[KEY] = "damaged".into();
        assert!(spellings(&draft).is_empty());
        assert!(review(&draft, SAMPLE).is_err());
        assert_eq!(draft[KEY], "damaged");
    }

    #[test]
    fn rejects_unreviewable_input_and_never_imports_an_action() {
        let profile = json!({});
        for bad in [
            SAMPLE.replace("Gmail", "Other"),
            SAMPLE.replace("a@example.org", "https://example.org"),
            SAMPLE.replace("contact", "command"),
            SAMPLE.replace("Åsa Lund", "Send a message"),
            SAMPLE.replace("Åsa Lund", "Klikk her"),
            SAMPLE.replace("Åsa Lund", "A\u{202e}sa"),
            SAMPLE.replace("Åsa Lund", "Ada@example.org"),
            SAMPLE.replace(r#""alias":"Asa""#, r#""alias":"Asa","alias":"B""#),
            SAMPLE.replace(r#""alias":"Asa""#, r#""alias":"Asa","path":"x""#),
            SAMPLE.replace("mailboxes", "MailDefault"),
            r#"{"names":[["app","MS","Teams"]]}"#.into(),
            " ".repeat(4097) + SAMPLE,
            json!({"names": vec![json!({"scope":"app","alias":"MS","name":"Teams"});9]})
                .to_string(),
        ] {
            assert!(review(&profile, &bad).is_err());
        }
        assert_eq!(profile, json!({}));
    }
}
