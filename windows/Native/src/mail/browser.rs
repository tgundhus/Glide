use super::{Origin, Run, catalog, screen};
use crate::plan::{self, Step};
use std::{
    collections::VecDeque,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use windows::{
    Win32::{Foundation::E_FAIL, UI::Accessibility::*},
    core::Result as Read,
};

// Only inspect browser chrome. Never descend into a page or read a search
// box, an editable password, a focused address or the user's browsing history.
fn toolbar(view: &screen::View) -> Read<(String, IUIAutomationElement)> {
    let mut queue = VecDeque::from([(view.root.clone(), false, false)]);
    let mut document = None;
    let mut address = None;
    let mut budget = 384;
    // SAFETY: All UIA objects belong to the same bounded observation apartment.
    // Iterate only checked array indices. The foreground is rechecked per branch.
    unsafe {
        let all = view.client.CreateTrueCondition()?;
        let cache = view.client.CreateCacheRequest()?;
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
            screen::check(view.hwnd, view.pid, view.deadline)?;
            let children = node.FindAllBuildCache(TreeScope_Children, &all, &cache)?;
            let count = children.Length()?;
            screen::require((0..=budget).contains(&count))?;
            budget -= count;
            for i in 0..count {
                let item = children.GetElement(i)?;
                if item.CachedIsOffscreen()?.as_bool() || item.CachedIsPassword()?.as_bool() {
                    continue;
                }
                let role = item.CachedControlType()?;
                let renderer = page || item.CachedProcessId()? as u32 != view.pid;
                if role == UIA_DocumentControlTypeId {
                    let bounds = item.CachedBoundingRectangle()?;
                    if bounds.right > bounds.left && bounds.bottom > bounds.top {
                        screen::require(document.is_none())?;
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
                    screen::require(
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
        screen::require(
            !address.CurrentIsPassword()?.as_bool()
                && !address.CurrentIsOffscreen()?.as_bool()
                && !address.CurrentHasKeyboardFocus()?.as_bool(),
        )?;
        let pattern: IUIAutomationValuePattern = address.GetCurrentPatternAs(UIA_ValuePatternId)?;
        let url = pattern.CurrentValue()?.to_string();
        screen::require(!address.CurrentHasKeyboardFocus()?.as_bool() && url.len() <= 4096)?;
        Ok((url, document.ok_or(E_FAIL)?))
    }
}

// The URL can remain unchanged after the user edits the fields. Require the
// live form to expose exactly one address and the original literal message.
fn unchanged_form(
    view: &screen::View,
    document: &IUIAutomationElement,
    to: &str,
    body: &str,
) -> Read<()> {
    let a = &view.client;
    // SAFETY: This runs only within the bounded UIA reader for the verified
    // foreground document. Do not read unknown fields or password values.
    unsafe {
        let fields = document.FindAll(
            TreeScope_Descendants,
            &a.CreateAndCondition(
                &a.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &UIA_EditControlTypeId.0.into(),
                )?,
                &a.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
            )?,
        )?;
        let count = fields.Length()?;
        screen::require((2..=12).contains(&count))?;
        let (mut confirmed_to, mut confirmed_body) = (false, false);
        for i in 0..count {
            screen::check(view.hwnd, view.pid, view.deadline)?;
            let edit = fields.GetElement(i)?;
            screen::require(
                !edit.CurrentIsPassword()?.as_bool() && edit.CurrentIsEnabled()?.as_bool(),
            )?;
            let expected = match edit
                .CurrentName()?
                .to_string()
                .trim_end_matches(':')
                .to_lowercase()
                .as_str()
            {
                "to" | "til" | "recipients" | "mottakere" if !confirmed_to => {
                    confirmed_to = true;
                    to
                }
                "message body" | "message" | "meldingstekst" | "melding" if !confirmed_body => {
                    confirmed_body = true;
                    body
                }
                "subject" | "emne" | "cc" | "bcc" | "kopi" | "blindkopi" => "",
                _ => return Err(E_FAIL.into()),
            };
            let value: IUIAutomationValuePattern = edit.GetCurrentPatternAs(UIA_ValuePatternId)?;
            screen::require(value.CurrentValue()? == expected)?;
        }
        screen::require(confirmed_to && confirmed_body)
    }
}

pub(super) fn evidence(
    target: &catalog::Target,
    expected: Option<(&str, &str, &str)>,
) -> Option<String> {
    if !catalog::browser(target) {
        return None;
    }
    let expected =
        expected.map(|(request, to, body)| (request.to_owned(), to.to_owned(), body.to_owned()));
    let result = screen::observe(target.window, target.pid, 950, move |view| {
        let (url, document) = toolbar(view)?;
        let address = url.strip_prefix("https://").unwrap_or(&url);
        if let Some((request, to, body)) = expected {
            // A different compose page on the same host is not the reviewed draft.
            screen::require(request.strip_prefix("https://") == Some(address))?;
            unchanged_form(view, &document, &to, &body)?;
        }
        screen::require(
            address.bytes().all(|b| b.is_ascii_graphic()) && !address.contains(['@', '\\']),
        )?;
        Ok(address
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase())
    })
    .ok()?;
    catalog::browser(target).then_some(result)
}

// This proves only that browser chrome shows the expected inbox service.
// Account hints can disappear during redirects. Never infer who signed in.
fn inbox(expected: &str, observed: &str) -> bool {
    let Some((host, hint)) = expected
        .strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    let address = observed.strip_prefix("https://").unwrap_or(observed);
    let Some((seen, rest)) = address.split_once('/') else {
        return false;
    };
    if !seen.eq_ignore_ascii_case(host) {
        return false;
    }
    let (path, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let path = if let Some((path, query)) = path.split_once('?') {
        if hint.split_once('?').map(|(_, q)| q) != Some(query) {
            return false;
        }
        path
    } else {
        path
    };
    match host {
        "mail.google.com" => {
            matches!(fragment, "" | "inbox") && re!(r"\Amail/(?:u/[0-9]{1,3}/)?\z").is_match(path)
        }
        "outlook.office.com" | "outlook.live.com" => {
            fragment.is_empty() && re!(r"\Amail/(?:[0-9]{1,3}/)?(?:inbox/?)?\z").is_match(path)
        }
        _ => false,
    }
}

pub(super) fn await_inbox(run: &Run<'_>, expected: &str) -> Result<Origin, String> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let unchanged = run.profile.guard();
    let mut pinned = None;
    while Instant::now() < deadline {
        if run.stop.load(Ordering::Acquire) {
            return Err("Stopped.".into());
        }
        if !unchanged() {
            break;
        }
        if let Some(target) = catalog::foreground() {
            let current = (target.window, target.pid);
            if pinned.is_some_and(|origin| origin != current) {
                break;
            }
            if catalog::browser(&target) {
                // The original browser may still have focus while Windows
                // activates a different default browser for the mail link.
                if current != run.origin {
                    pinned = Some(current);
                }
                let requested = expected.to_owned();
                let ready = screen::observe(target.window, target.pid, 500, move |view| {
                    let (address, _) = toolbar(view)?;
                    Ok(inbox(&requested, &address))
                });
                if matches!(ready, Ok(true))
                    && Instant::now() < deadline
                    && catalog::browser(&target)
                    && catalog::foreground().as_ref() == Some(&target)
                {
                    return Ok(current);
                }
            } else if current != run.origin {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(90));
    }
    Err(if run.no {
        "Jeg kunne ikke bekrefte innboksen i nettleseren. Kalenderen ble ikke åpnet."
    } else {
        "I couldn’t verify the inbox in your browser. I didn’t open the calendar."
    }
    .into())
}

pub(super) struct Search<'a> {
    engine: Option<String>,
    query: &'a str,
}

pub(super) fn search(s: &str) -> Option<Search<'_>> {
    if s.encode_utf16().count() > 300
        || !re!(r"^(?:search|søk|find|finn|look|play|spill|google) ").is_match(s)
    {
        return None;
    }
    for pattern in [
        re!(
            r"^(?:search|søk)(?: (?:on|in|with|på|i|med))? (?P<engine>google|bing|duckduckgo|duck duck go|youtube|wikipedia) (?:for|etter) (?P<query>.+)$"
        ),
        re!(
            r"^(?:search|søk)(?: (?:on|in|på|i))? (?P<web>the web|the internet|online|nettet|internett) (?:for|etter) (?P<query>.+)$"
        ),
        re!(
            r"^(?:search|look|søk|find|finn|play|spill)(?: me)?(?: up)?(?: (?:for|etter))?(?: some| noe)? (?P<query>.+) (?:on|in|with|på|i|med) (?P<engine>google|bing|duckduckgo|duck duck go|youtube|wikipedia)$"
        ),
        re!(r"^(?P<google>google) (?P<query>.+)$"),
        re!(r"^(?:search(?: for)?|look up|søk(?: etter)?) (?P<query>.+)$"),
    ] {
        let Some(m) = pattern.captures(s) else {
            continue;
        };
        let query = m.name("query")?.as_str().trim();
        if m.name("google").is_some() && re!(r"^(?:chrome|maps|drive|docs|sheets|slides|calendar|mail|photos|translate|meet|earth|play|kalender)$").is_match(query) {
            return None;
        }
        let engine = if m.name("web").is_some() || m.name("google").is_some() {
            Some("google".into())
        } else {
            m.name("engine")
                .map(|name| name.as_str().to_ascii_lowercase().replace(' ', ""))
        };
        return Some(Search { engine, query });
    }
    None
}

fn engine(host: &str) -> Option<&'static str> {
    let domain = host.strip_prefix("www.").unwrap_or(host);
    match domain {
        "google.com" | "google.no" | "google.se" | "google.dk" | "google.de" | "google.co.uk"
        | "google.fr" | "google.ca" | "google.com.au" => Some("google"),
        "bing.com" => Some("bing"),
        "duckduckgo.com" => Some("duckduckgo"),
        "youtube.com" | "m.youtube.com" => Some("youtube"),
        _ if re!(r"^[a-z]{2,3}\.wikipedia\.org$").is_match(host) && host.is_ascii() => {
            Some("wikipedia")
        }
        _ => None,
    }
}

fn location(search: Search<'_>, current: Option<&str>) -> Option<String> {
    let site = search.engine.as_deref().or_else(|| engine(current?))?;
    if re!(r"^(?:something|anything|the page|this page|noe|siden)$|\b(?:then|after that|deretter|og så)\b").is_match(search.query) { return None; }
    // Reuse the primary compiler's sensitive-query guard and percent encoding.
    let steps = plan::parse(&format!("Search {site} for {}", search.query))?;
    let [Step::Website(url)] = steps.as_slice() else {
        return None;
    };
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    if engine(host) != Some(site) {
        return None;
    }
    let domain = current.filter(|h| engine(h) == Some(site)).unwrap_or(host);
    Some(format!("https://{domain}/{path}"))
}

pub(super) fn open_search(run: &mut Run<'_>, search: Search<'_>) -> Result<String, String> {
    let host = if run.prefs.context && search.engine.is_none() {
        catalog::foreground()
            .filter(|t| (t.window, t.pid) == run.origin)
            .and_then(|t| evidence(&t, None))
    } else {
        None
    };
    let url = location(search, host.as_deref()).ok_or(if run.no {
        "Oppgi et søkested og ett offentlig søkeord."
    } else {
        "Name a search site and a public search term."
    })?;
    run.website(&url)?;
    Ok(if run.no {
        "Åpner søkeresultatene."
    } else {
        "Opening search results."
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_transition_requires_inbox_evidence_and_no_conflicting_account_hint() {
        let gmail = "https://mail.google.com/mail/?authuser=me%40example.org";
        assert!(inbox(gmail, "mail.google.com/mail/u/1/#inbox"));
        assert!(inbox(gmail, gmail));
        for invalid in [
            "http://mail.google.com/mail/u/0/#inbox",
            "https://mail.google.com.evil.example/mail/u/0/#inbox",
            "https://mail.google.com@evil.example/mail/u/0/#inbox",
            "https://mail.google.com/mail/u/1/#inbox/thread",
            "https://mail.google.com/mail/u/0/?view=cm",
            "https://mail.google.com/mail/?authuser=other%40example.org",
            "accounts.google.com/mail/",
            "mail.google.com/",
            "outlook.office.com/mail/inbox",
        ] {
            assert!(!inbox(gmail, invalid), "{invalid}");
        }
        let office = "https://outlook.office.com/mail/";
        assert!(inbox(office, "https://outlook.office.com/mail/0/inbox"));
        assert!(!inbox(office, "https://outlook.live.com/mail/0/inbox"));
        assert!(!inbox(
            office,
            "https://outlook.office.com/mail/deeplink/compose"
        ));
        assert!(!inbox(office, "https://outlook.office.com/calendar/"));
    }

    #[test]
    fn browser_search_never_uses_an_unrecognized_or_unrelated_host() {
        let address = |s, host| location(search(s)?, host);
        assert_eq!(
            address("Søk etter blå biler", Some("www.google.no")).as_deref(),
            Some("https://www.google.no/search?q=bl%C3%A5%20biler")
        );
        assert_eq!(
            address("Find cats on YouTube", None).as_deref(),
            Some("https://www.youtube.com/results?search_query=cats")
        );
        assert!(search("Google Calendar").is_none());
        for host in [
            None,
            Some("google.bad"),
            Some("google.com.example.net"),
            Some("youtube.com@attacker.com"),
        ] {
            assert!(address("search for dogs", host).is_none());
        }
        assert!(address("search for my email", Some("www.google.com")).is_none());
    }
}
