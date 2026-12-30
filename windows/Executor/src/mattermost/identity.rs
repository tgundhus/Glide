//! Shared grammar for Mattermost sidebar and preview identities.
use regex::Regex;
use std::sync::LazyLock;

pub(crate) fn username(name: &str) -> bool {
    name.len() <= 64
        && !["all", "channel", "here", "everyone"]
            .iter()
            .any(|team| name.eq_ignore_ascii_case(team))
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

// Only the foreground app's own sidebar may supply a DM destination.
// The link stays local. Only a validated workspace and handle can enter a preview.
pub(crate) fn direct_username(url: &str) -> Option<&str> {
    static DIRECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\Ahttps://(?:[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)*",
            r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?/",
            r"[a-z0-9][a-z0-9_-]{0,63}/messages/@([a-z0-9][a-z0-9._-]{0,63})\z"
        ))
        .expect("fixed direct message route")
    });
    let handle = DIRECT.captures(url)?.get(1)?.as_str();
    username(handle).then_some(handle)
}
