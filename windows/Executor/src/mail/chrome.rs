//! Scoped browser chrome used by both the shell and the isolated mail writer.
use std::collections::VecDeque;
use windows::{
    Win32::{Foundation::E_FAIL, UI::Accessibility::*},
    core::Result as Read,
};

fn require(ok: bool) -> Read<()> {
    if ok { Ok(()) } else { Err(E_FAIL.into()) }
}

// Only inspect browser chrome. Never descend into a page or read a search
// box, an editable password, a focused address or the user's browsing history.
pub(crate) fn toolbar(
    client: &IUIAutomation2,
    root: &IUIAutomationElement,
    pid: u32,
    check: impl Fn() -> Read<()>,
) -> Read<(String, IUIAutomationElement)> {
    let mut queue = VecDeque::from([(root.clone(), false, false)]);
    let mut document = None;
    let mut address = None;
    let mut budget = 384;
    // SAFETY: All UIA objects belong to the same bounded observation apartment.
    // Iterate only checked array indices. The foreground is rechecked per branch.
    unsafe {
        let all = client.CreateTrueCondition()?;
        let cache = client.CreateCacheRequest()?;
        for id in [
            UIA_ControlTypePropertyId,
            UIA_ProcessIdPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_BoundingRectanglePropertyId,
        ] {
            cache.AddProperty(id)?;
        }
        while let Some((node, bar, page)) = queue.pop_front() {
            check()?;
            let children = node.FindAllBuildCache(TreeScope_Children, &all, &cache)?;
            let count = children.Length()?;
            require((0..=budget).contains(&count))?;
            budget -= count;
            for i in 0..count {
                let item = children.GetElement(i)?;
                if item.CachedIsOffscreen()?.as_bool() || item.CachedIsPassword()?.as_bool() {
                    continue;
                }
                let role = item.CachedControlType()?;
                let renderer = page || item.CachedProcessId()? as u32 != pid;
                if role == UIA_DocumentControlTypeId {
                    let bounds = item.CachedBoundingRectangle()?;
                    if bounds.right > bounds.left && bounds.bottom > bounds.top {
                        require(document.is_none())?;
                        document = Some(item);
                    }
                    continue;
                }
                if !renderer
                    && bar
                    && [UIA_ComboBoxControlTypeId, UIA_EditControlTypeId].contains(&role)
                    && (matches!(
                        item.CurrentClassName()?.to_string().as_str(),
                        "OmniboxViewViews" | "OmniboxView"
                    ) || matches!(
                        item.CurrentAutomationId()?.to_string().as_str(),
                        "urlbar-input" | "addressEditBox" | "address-bar"
                    ) || matches!(
                        item.CurrentName()?.to_string().as_str(),
                        "Address and search bar"
                            | "Search or enter web address"
                            | "Adresse- og søkefelt"
                            | "Adresse- og søkelinje"
                    ))
                {
                    let bounds = item.CachedBoundingRectangle()?;
                    require(
                        address.is_none()
                            && item.CurrentIsEnabled()?.as_bool()
                            && bounds.right > bounds.left
                            && bounds.bottom > bounds.top,
                    )?;
                    address = Some(item);
                    continue;
                }
                if [
                    UIA_PaneControlTypeId,
                    UIA_GroupControlTypeId,
                    UIA_CustomControlTypeId,
                ]
                .contains(&role)
                    || (!renderer
                        && [
                            UIA_ToolBarControlTypeId,
                            UIA_TabControlTypeId,
                            UIA_ComboBoxControlTypeId,
                        ]
                        .contains(&role))
                {
                    queue.push_back((item, bar || role == UIA_ToolBarControlTypeId, renderer));
                }
            }
        }
        let address = address.ok_or(E_FAIL)?;
        require(
            !address.CurrentIsPassword()?.as_bool()
                && !address.CurrentIsOffscreen()?.as_bool()
                && !address.CurrentHasKeyboardFocus()?.as_bool(),
        )?;
        let pattern: IUIAutomationValuePattern = address.GetCurrentPatternAs(UIA_ValuePatternId)?;
        let url = pattern.CurrentValue()?.to_string();
        require(!address.CurrentHasKeyboardFocus()?.as_bool() && url.len() <= 4096)?;
        Ok((url, document.ok_or(E_FAIL)?))
    }
}

// Browser hints route the empty editor. They are never evidence of the active sender.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) enum Service {
    Google,
    Office,
    Live,
}

impl Service {
    pub(crate) fn compose(self, sender: &str) -> String {
        let mut hint = String::new();
        for byte in sender.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                hint.push(byte as char);
            } else {
                use std::fmt::Write;
                write!(hint, "%{byte:02X}").unwrap();
            }
        }
        match self {
            Self::Google => format!("https://mail.google.com/mail/?view=cm&fs=1&authuser={hint}"),
            Self::Live => {
                format!("https://outlook.live.com/mail/deeplink/compose?login_hint={hint}")
            }
            Self::Office => {
                format!("https://outlook.office.com/mail/deeplink/compose?login_hint={hint}")
            }
        }
    }
}

// A provider may replace the account hint with a browser-local numeric slot.
// Never derive sender identity from the slot. The executor also requires From.
pub(crate) fn composer(request: &str, url: &str) -> bool {
    let Some((service, expected)) = request
        .strip_prefix("https://")
        .and_then(|s| s.split_once("/mail/"))
    else {
        return false;
    };
    let Some((host, rest)) = url
        .strip_prefix("https://")
        .unwrap_or(url)
        .split_once("/mail/")
    else {
        return false;
    };
    if host != service {
        return false;
    }
    if rest == expected {
        return true;
    }
    let Some((slot, route)) = rest.strip_prefix("u/").unwrap_or(rest).split_once('/') else {
        return false;
    };
    if slot.is_empty() || slot.len() > 3 || !slot.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match service {
        "mail.google.com" => {
            rest.starts_with("u/") && (route == expected || route == "?view=cm&fs=1")
        }
        "outlook.live.com" | "outlook.office.com" => {
            !rest.starts_with("u/") && (route == expected || route == "deeplink/compose")
        }
        _ => false,
    }
}

pub(crate) fn exact_sender(label: &str, sender: &str) -> bool {
    let label = label.trim();
    if let Some(before) = label.strip_suffix('>').or_else(|| label.strip_suffix(')')) {
        let open = if label.ends_with('>') { '<' } else { '(' };
        return before.rsplit_once(open).is_some_and(|(display, email)| {
            !display.contains(['@', '<', '>']) && email.eq_ignore_ascii_case(sender)
        });
    }
    label.eq_ignore_ascii_case(sender)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_empty_compose_routes_are_eligible() {
        let sender = "work@example.org";
        let url = Service::Office.compose(sender);
        assert!(composer(&url, &url));
        assert!(composer(&url, "outlook.office.com/mail/1/deeplink/compose"));
        for wrong in [
            "https://outlook.live.com/mail/1/deeplink/compose",
            "http://outlook.office.com/mail/1/deeplink/compose",
            "outlook.office.com/mail/1/deeplink/compose?to=extra",
            "outlook.office.com/mail/deeplink/compose?login_hint=wrong%40example.org",
        ] {
            assert!(!composer(&url, wrong));
        }
        let gmail = Service::Google.compose(sender);
        assert!(composer(&gmail, "mail.google.com/mail/u/2/?view=cm&fs=1"));
        assert!(!composer(&gmail, "mail.google.com/mail/u/2/#inbox"));
        assert!(!composer(
            &gmail,
            "mail.google.com/mail/u/2/?view=cm&fs=1&bcc=another"
        ));
    }

    #[test]
    fn sender_is_one_exact_address() {
        let owner = "person@example.org";
        for value in [
            owner,
            "Name <PERSON@example.org>",
            "Name (person@example.org)",
        ] {
            assert!(exact_sender(value, owner));
        }
        for value in [
            "",
            "Name",
            "notperson@example.org",
            "person@example.org.org",
            "other@example.org (person@example.org)",
            "person@example.org,other@example.org",
        ] {
            assert!(!exact_sender(value, owner));
        }
    }
}
