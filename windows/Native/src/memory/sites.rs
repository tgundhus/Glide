//! Foreground browser chrome only. Do not traverse the document tree, inspect
//! tab titles, or remember any part of a URL other than its validated DNS host.
use crate::{
    catalog::{self, Target, windows_live::image},
    screen::{self, require},
};
use regex::Regex;
use std::{collections::VecDeque, path::PathBuf, sync::LazyLock};
use windows::{
    Win32::{
        Foundation::E_FAIL,
        System::Com::CoTaskMemFree,
        UI::{
            Accessibility::*,
            Shell::{
                FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, KF_FLAG_DONT_VERIFY,
                SHGetKnownFolderPath,
            },
        },
    },
    core::Result as Read,
};

static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)incognito|inkognito|private|privat|guest|gjest|tor window").unwrap()
});
static PROFILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:profile|profil|personal|personlig|work|arbeid|job|jobb|profile settings|profilinnstillinger)(?:\b|:)|\((?:profile|profil)\)$").unwrap()
});

pub(super) fn domain(host: &str) -> bool {
    static DNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$").unwrap()
    });
    host.len() <= 253
        && DNS.is_match(host)
        && !matches!(
            host.rsplit('.').next(),
            Some(
                "local"
                    | "localhost"
                    | "lan"
                    | "internal"
                    | "home"
                    | "arpa"
                    | "test"
                    | "example"
                    | "invalid"
                    | "onion"
                    | "corp"
                    | "localdomain"
                    | "intranet"
            )
        )
}

fn website(title: &str, profile: &str, address: &str) -> Option<String> {
    if title.is_empty()
        || title.len() > 1024
        || profile.len() > 384
        || !PROFILE.is_match(profile)
        || PRIVATE.is_match(title)
        || PRIVATE.is_match(profile)
        || address.len() > 4096
        || address
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '@'))
        || !address.get(..8)?.eq_ignore_ascii_case("https://")
    {
        return None;
    }
    let authority = address[8..].split(['/', '?', '#']).next()?;
    let host = authority
        .strip_suffix(":443")
        .unwrap_or(authority)
        .to_ascii_lowercase();
    domain(&host).then_some(host)
}

fn roots() -> Vec<PathBuf> {
    let mut dirs: Vec<_> = crate::veya::local_app_data().into_iter().collect();
    for id in [FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86] {
        // SAFETY: the known folder string is copied then freed with its allocator.
        unsafe {
            if let Ok(path) = SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY, None) {
                if let Ok(name) = path.to_string() {
                    dirs.push(PathBuf::from(name));
                }
                CoTaskMemFree(Some(path.0.cast()));
            }
        }
    }
    dirs
}

pub(super) fn observe(target: &Target) -> Option<String> {
    static ROOTS: LazyLock<Vec<PathBuf>> = LazyLock::new(roots);
    let relative = match target.process.as_str() {
        "chrome" => r"Google\Chrome\Application\chrome.exe",
        "msedge" => r"Microsoft\Edge\Application\msedge.exe",
        "brave" => r"BraveSoftware\Brave-Browser\Application\brave.exe",
        _ => return None,
    };
    if !catalog::browser(target) {
        return None;
    }
    let (_pin, exe) = image(target.pid)?;
    if !ROOTS.iter().any(|root| {
        root.join(relative)
            .to_str()
            .is_some_and(|p| p.eq_ignore_ascii_case(&exe))
    }) {
        return None;
    }
    screen::observe(target.window, target.pid, 450, read_domain)
        .ok()
        .flatten()
}

fn read_domain(view: &screen::View) -> Read<Option<String>> {
    let mut queue = VecDeque::from([(view.root.clone(), false)]);
    let mut budget = 192;
    let mut address = None;
    let mut profile = None;
    // SAFETY: screen::observe owns these UIA objects on a timed MTA. Only
    // verified visible browser-owned toolbar elements expose name or value.
    unsafe {
        let title = view.root.CurrentName()?.to_string();
        require(!title.is_empty() && title.len() <= 1024 && !PRIVATE.is_match(&title))?;
        let filter = view
            .client
            .CreatePropertyCondition(UIA_ProcessIdPropertyId, &(view.pid as i32).into())?;
        let cache = view.client.CreateCacheRequest()?;
        for prop in [
            UIA_ControlTypePropertyId,
            UIA_IsPasswordPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_ClassNamePropertyId,
            UIA_AutomationIdPropertyId,
        ] {
            cache.AddProperty(prop)?;
        }
        while let Some((node, in_bar)) = queue.pop_front() {
            screen::check(view.hwnd, view.pid, view.deadline)?;
            let children = node.FindAllBuildCache(TreeScope_Children, &filter, &cache)?;
            let n = children.Length()?;
            require((0..=budget).contains(&n))?;
            budget -= n;
            for i in 0..n {
                let element = children.GetElement(i)?;
                if element.CachedIsPassword()?.as_bool()
                    || element.CachedIsOffscreen()?.as_bool()
                    || !element.CachedIsEnabled()?.as_bool()
                {
                    continue;
                }
                let role = element.CachedControlType()?;
                let class = element.CachedClassName()?.to_string();
                let id = element.CachedAutomationId()?.to_string();
                if in_bar
                    && [UIA_EditControlTypeId, UIA_ComboBoxControlTypeId].contains(&role)
                    && (matches!(class.as_str(), "OmniboxViewViews" | "OmniboxView")
                        || matches!(id.as_str(), "addressEditBox" | "address-bar"))
                {
                    require(address.is_none())?;
                    address = Some(element);
                } else if role == UIA_ButtonControlTypeId
                    && (matches!(class.as_str(), "AvatarToolbarButton" | "ProfileButton")
                        || matches!(id.as_str(), "profile-button" | "ProfileButton"))
                {
                    require(profile.is_none())?;
                    profile = Some(element);
                } else if [
                    UIA_ToolBarControlTypeId,
                    UIA_PaneControlTypeId,
                    UIA_GroupControlTypeId,
                    UIA_CustomControlTypeId,
                    UIA_ComboBoxControlTypeId,
                ]
                .contains(&role)
                {
                    queue.push_back((element, in_bar || role == UIA_ToolBarControlTypeId));
                }
            }
        }
        screen::check(view.hwnd, view.pid, view.deadline)?;
        let address = address.ok_or(E_FAIL)?;
        let profile = profile.ok_or(E_FAIL)?;
        let label = profile.CurrentName()?.to_string();
        require(
            !PRIVATE.is_match(&label)
                && PROFILE.is_match(&label)
                && !address.CurrentHasKeyboardFocus()?.as_bool()
                && !address.CurrentIsPassword()?.as_bool()
                && !address.CurrentIsOffscreen()?.as_bool(),
        )?;
        let pattern: IUIAutomationValuePattern = address.GetCurrentPatternAs(UIA_ValuePatternId)?;
        let value = pattern.CurrentValue()?.to_string();
        require(
            !address.CurrentHasKeyboardFocus()?.as_bool()
                && !address.CurrentIsOffscreen()?.as_bool()
                && view.root.CurrentName()? == title
                && profile.CurrentName()? == label,
        )?;
        Ok(website(&title, &label, &value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn domain_only_and_private_windows() {
        assert_eq!(
            website(
                "News",
                "Work",
                "https://News.demo.org:443/read?item=1#title"
            )
            .as_deref(),
            Some("news.demo.org")
        );
        for url in [
            "https://127.0.0.1",
            "https://user@site.org",
            "https://site.local",
            "https://site.org:8443",
            "https://site.org\\wrong",
            "https://bad..org",
            "file:///x",
            "http://site.org",
        ] {
            assert!(website("News", "Work", url).is_none());
        }
        for (title, profile) in [
            ("InPrivate", "Work"),
            ("News", "Guest"),
            ("News", ""),
            ("Inkognito", "Personlig"),
        ] {
            assert!(website(title, profile, "https://site.org").is_none());
        }
    }
}
