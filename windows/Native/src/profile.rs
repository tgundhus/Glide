//! Shared settings. Only the quick controls may change here. Keep provider
//! credentials, account definitions and other panel-owned fields opaque.
use crate::{Prefs, veya};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const LIMIT: usize = 1024 * 1024;
const INVALID: &str = "Glide couldn't read your settings. No changes were saved.";
const WRITE: &str = "Couldn't save settings. Check the free space and try again.";
const STALE: &str = "Settings changed. Open settings again to review them.";

pub struct Profile {
    pub value: Value,
    path: PathBuf,
    version: Option<sha2::digest::Output<Sha256>>,
}

impl Profile {
    pub fn read() -> Result<Self, String> {
        let root = veya::local_app_data().ok_or(INVALID)?;
        Self::at(root.join("Clicky/glide.json"))
    }

    fn at(path: PathBuf) -> Result<Self, String> {
        let bytes = read_file(&path)?;
        let value = match &bytes {
            None => json!({}),
            Some(data) => {
                serde_json::from_slice::<Value>(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data))
                    .ok()
                    .filter(Value::is_object)
                    .ok_or(INVALID)?
            }
        };
        for key in [
            "AnonymousMode",
            "Context",
            "ReviewVoice",
            "VoiceToggle",
            "Spoken",
            "AutoDraft",
            "AutoAsk",
            "ShareWindow",
            "ShareScreen",
            "RecentChat",
            "Follow",
        ] {
            if value.get(key).is_some_and(|v| !v.is_boolean()) {
                return Err(INVALID.into());
            }
        }
        let version = bytes.map(Sha256::digest);
        Ok(Self {
            value,
            path,
            version,
        })
    }

    pub fn key(&self) -> String {
        self.version
            .map_or_else(String::new, |digest| format!("{digest:x}"))
    }

    pub fn guard(&self) -> impl Fn() -> bool + Clone + Send + use<> {
        // A transport may outlive cancellation. Never move the rest of the profile
        // (mailboxes, vocabulary, provider credentials) into its network thread.
        let version = self.version;
        let path = self.path.clone();
        move || read_file(&path).is_ok_and(|bytes| bytes.map(Sha256::digest) == version)
    }

    pub fn save(mut self, prefs: &Prefs) -> Result<(), String> {
        let original = Prefs::from_settings(Some(&self.value));
        let mut changed = false;
        for (key, before, after) in [
            ("Follow", original.follow, prefs.follow),
            ("Context", original.context, prefs.context),
            ("AnonymousMode", original.anonymous, prefs.anonymous),
            ("VoiceToggle", original.voice_toggle, prefs.voice_toggle),
            ("ReviewVoice", original.review_voice, prefs.review_voice),
            ("Spoken", original.spoken, prefs.spoken),
            ("ShareWindow", original.share_window, prefs.share_window),
            ("AutoAsk", original.auto_ask, prefs.auto_ask),
            ("RecentChat", original.recent_chat, prefs.recent_chat),
        ] {
            if before != after {
                self.value[key] = Value::Bool(after);
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        self.commit()
    }

    pub(crate) fn commit(self) -> Result<(), String> {
        if !self.value.is_object() {
            return Err(INVALID.into());
        }
        let body = serde_json::to_vec(&self.value).map_err(|_| WRITE)?;
        if body.len() > LIMIT {
            return Err(WRITE.into());
        }
        let parent = self.path.parent().ok_or(WRITE)?;
        fs::create_dir_all(parent).map_err(|_| WRITE)?;
        let pending = parent.join(format!(".glide-{}.tmp", std::process::id()));
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&pending)
            .map_err(|_| WRITE)?;
        let unchanged = self.guard();
        let result = (|| -> Result<(), String> {
            out.write_all(&body)
                .and_then(|_| out.sync_all())
                .map_err(|_| WRITE)?;
            drop(out);
            if !unchanged() {
                return Err(STALE.into());
            }
            fs::rename(&pending, &self.path).map_err(|_| WRITE.into())
        })();
        if result.is_err() {
            let _ = fs::remove_file(pending);
        }
        result
    }
}

fn read_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        _ => return Err(INVALID.into()),
    };
    let info = file.metadata().map_err(|_| INVALID)?;
    if !info.is_file()
        || info.len() > LIMIT as u64
        || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(INVALID.into());
    }
    let mut data = Vec::with_capacity(info.len() as usize);
    file.take(LIMIT as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| INVALID)?;
    if data.len() > LIMIT {
        return Err(INVALID.into());
    }
    Ok(Some(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_automatic_draft_settings_cannot_enable_chat_writes() {
        let folder = std::env::temp_dir().join(format!("glide-draft-prefs-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let path = folder.join("glide.json");
        for value in [json!("false"), json!(null), json!(0), json!({})] {
            let input = json!({"AutoDraft":value}).to_string();
            fs::write(&path, &input).unwrap();
            assert!(Profile::at(path.clone()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), input);
        }
        for enabled in [false, true] {
            fs::write(&path, json!({"AutoDraft":enabled}).to_string()).unwrap();
            let profile = Profile::at(path.clone()).unwrap();
            assert_eq!(
                Prefs::from_settings(Some(&profile.value)).auto_draft,
                enabled
            );
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(folder).unwrap();
    }

    #[test]
    fn shared_profile_preserves_unrelated_keys_and_refuses_stale_writes() {
        let folder = std::env::temp_dir().join(format!("glide-prefs-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let path = folder.join("glide.json");
        let load = || Profile::at(path.clone());
        let fresh = load().unwrap();
        let mut prefs = Prefs::from_settings(Some(&fresh.value));
        fresh.save(&prefs).unwrap();
        assert!(!path.exists());
        let mut input =
            json!({"EncryptedToken":"unchanged","RecentChat":true,"Future":{"list":[1,"ø"]}});
        input["VoiceMode"] = "turbo-no".into();
        fs::write(&path, format!("\u{feff}{input}")).unwrap();
        let stale = load().unwrap();
        assert_eq!(stale.value["VoiceMode"], "turbo-no");
        prefs.anonymous = true;
        load().unwrap().save(&prefs).unwrap();
        input["AnonymousMode"] = true.into();
        assert_eq!(load().unwrap().value, input);
        prefs.follow = false;
        assert_eq!(stale.save(&prefs).unwrap_err(), STALE);
        assert_eq!(load().unwrap().value, input);
        for broken in [
            "{",
            "[]",
            r#"{"AutoAsk":"false"}"#,
            r#"{"ShareWindow":null}"#,
        ] {
            fs::write(&path, broken).unwrap();
            assert!(load().is_err());
        }
        fs::write(&path, vec![b' '; LIMIT + 1]).unwrap();
        assert!(load().is_err());
        fs::remove_file(path).unwrap();
        fs::remove_dir(folder).unwrap();
    }
}
