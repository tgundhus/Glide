use super::{Origin, Run, catalog, chrome, screen};
use crate::plan::{self, Step};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use windows::{Win32::UI::Accessibility::*, core::Result as Read};

fn toolbar(view: &screen::View) -> Read<(String, IUIAutomationElement)> {
    chrome::toolbar(&view.client, &view.root, view.pid, || {
        screen::check(view.hwnd, view.pid, view.deadline)
    })
}

fn host(target: &catalog::Target) -> Option<String> {
    if !catalog::browser(target) {
        return None;
    }
    let result = screen::observe(target.window, target.pid, 950, move |view| {
        let (url, _) = toolbar(view)?;
        let address = url.strip_prefix("https://").unwrap_or(&url);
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

fn account_label(label: &str, sender: &str, google: bool) -> bool {
    let prefix = if google {
        ["Google Account:", "Google-konto:"]
    } else {
        ["Account manager for ", "Kontoadministrator for "]
    };
    prefix.iter().any(|p| {
        label
            .strip_prefix(p)
            .is_some_and(|part| chrome::exact_sender(part, sender))
    })
}

// Only the service's account menu qualifies. Do not use a message title,
// recipient, search field or an address anywhere else in the page as evidence.
fn account(
    view: &screen::View,
    page: &IUIAutomationElement,
    sender: &str,
    google: bool,
) -> Read<()> {
    let a = &view.client;
    // SAFETY: This is a bounded observation on the active document in this MTA.
    unsafe {
        let scope = if google {
            let banners = page.FindAll(
                TreeScope_Descendants,
                &a.CreatePropertyCondition(UIA_AriaRolePropertyId, &"banner".into())?,
            )?;
            screen::require(banners.Length()? == 1)?;
            banners.GetElement(0)?
        } else {
            page.clone()
        };
        let identity = if google {
            a.CreateOrCondition(
                &a.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &UIA_ButtonControlTypeId.0.into(),
                )?,
                &a.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &UIA_HyperlinkControlTypeId.0.into(),
                )?,
            )?
        } else {
            a.CreatePropertyCondition(UIA_AutomationIdPropertyId, &"mectrl_main_trigger".into())?
        };
        let controls = scope.FindAll(
            TreeScope_Descendants,
            &a.CreateAndCondition(
                &identity,
                &a.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
            )?,
        )?;
        let n = controls.Length()?;
        screen::require((1..=48).contains(&n))?;
        let mut found = false;
        for i in 0..n {
            screen::check(view.hwnd, view.pid, view.deadline)?;
            let item = controls.GetElement(i)?;
            screen::require(!item.CurrentIsPassword()?.as_bool())?;
            let label = item.CurrentName()?.to_string();
            if google
                && !label.starts_with("Google Account:")
                && !label.starts_with("Google-konto:")
            {
                continue;
            }
            screen::require(!found && account_label(&label, sender, google))?;
            found = true;
        }
        screen::require(found)
    }
}

fn destination(expected: &str, observed: &str) -> bool {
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
    if let Some(calendar) = hint.strip_prefix("calendar/") {
        let expected = calendar.split('?').next().unwrap_or_default();
        let Some(path) = re!(r"\Acalendar/(?:(?:u/)?[0-9]{1,3}/)?(.*)\z").captures(path) else {
            return false;
        };
        return fragment.is_empty()
            && (path[1].trim_end_matches('/') == expected
                || expected.is_empty()
                    && matches!(
                        &path[1],
                        "r" | "r/"
                            | "r/day"
                            | "r/week"
                            | "r/month"
                            | "view/day"
                            | "view/week"
                            | "view/month"
                    ));
    }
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

fn document_id(view: &screen::View, page: &IUIAutomationElement) -> Read<String> {
    // SAFETY: Only cache the visible document's identity in this UIA apartment.
    unsafe {
        let cache = view.client.CreateCacheRequest()?;
        cache.AddProperty(UIA_RuntimeIdPropertyId)?;
        crate::navigation::runtime_id(&page.BuildUpdatedCache(&cache)?)
    }
}

fn default_inbox(expected: &str, address: &str) -> bool {
    matches!(
        expected,
        "https://mail.google.com/" | "https://outlook.office.com/mail/"
    ) && destination(expected, address)
}

struct Snapshot {
    address: String,
    document: Option<String>,
}

fn capture(run: &Run<'_>, inbox: Option<&str>) -> Option<Snapshot> {
    let t =
        catalog::foreground().filter(|t| (t.window, t.pid) == run.origin && catalog::browser(t))?;
    let inbox = inbox.map(str::to_owned);
    screen::observe(t.window, t.pid, 500, move |view| {
        let (address, page) = toolbar(view)?;
        let document = inbox
            .filter(|expected| default_inbox(expected, &address))
            .and_then(|_| document_id(view, &page).ok());
        Ok(Snapshot { address, document })
    })
    .ok()
}

pub(super) fn before(run: &Run<'_>) -> Option<String> {
    capture(run, None).map(|page| page.address)
}

#[derive(Clone, Copy)]
pub(super) enum View<'a> {
    Compose,
    Mailbox(Option<&'a str>),
    ReopenInbox(&'a str),
}

pub(super) fn open_mailbox(
    run: &mut Run<'_>,
    expected: &str,
    owner: Option<&str>,
) -> Result<Origin, String> {
    let prior = if owner.is_none() {
        capture(run, Some(expected))
    } else {
        None
    };
    let purpose = match prior.as_ref().and_then(|page| page.document.as_deref()) {
        Some(id) => View::ReopenInbox(id),
        None => View::Mailbox(owner),
    };
    run.website(expected)?;
    await_view(
        run,
        expected,
        purpose,
        prior.as_ref().map(|page| page.address.as_str()),
    )
}

fn transition(prior: Option<&str>, address: &str, same_window: bool) -> bool {
    !same_window
        || prior.is_some_and(|old| {
            old.strip_prefix("https://").unwrap_or(old)
                != address.strip_prefix("https://").unwrap_or(address)
        })
}

fn replaced_inbox(
    purpose: View<'_>,
    expected: &str,
    address: &str,
    document: Option<&str>,
) -> bool {
    matches!(purpose, View::ReopenInbox(old) if document.is_some_and(|id| id != old))
        && default_inbox(expected, address)
}

pub(super) fn await_view(
    run: &Run<'_>,
    expected: &str,
    purpose: View<'_>,
    prior: Option<&str>,
) -> Result<Origin, String> {
    let deadline = Instant::now() + Duration::from_secs(4);
    let unchanged = run.profile.guard();
    let mut pinned = None;
    while Instant::now() < deadline {
        if run.stop.load(Ordering::Acquire) {
            return Err("Stopped.".into());
        }
        if !unchanged() {
            return Err(super::CHANGED.into());
        }
        if let Some(target) = catalog::foreground() {
            let current = (target.window, target.pid);
            if pinned.is_some_and(|origin| origin != current) {
                break;
            }
            if catalog::browser(&target) {
                if current != run.origin {
                    pinned = Some(current);
                }
                let requested = expected.to_owned();
                let sender = match purpose {
                    View::Mailbox(Some(owner)) => Some(owner.to_owned()),
                    _ => None,
                };
                let compose = matches!(purpose, View::Compose);
                let reopen = matches!(purpose, View::ReopenInbox(_)) && current == run.origin;
                let ready = screen::observe(target.window, target.pid, 700, move |view| {
                    let (address, page) = toolbar(view)?;
                    if compose {
                        screen::require(chrome::composer(&requested, &address))?;
                    } else {
                        screen::require(destination(&requested, &address))?;
                    }
                    if let Some(sender) = sender.as_deref() {
                        let google = requested.starts_with("https://mail.google.com/")
                            || requested.starts_with("https://calendar.google.com/");
                        account(view, &page, sender, google)?;
                    }
                    // A browser can open a second tab at the identical inbox URL.
                    // Confirm the new document is still active after reading its ID.
                    let document = if reopen {
                        document_id(view, &page).ok()
                    } else {
                        None
                    };
                    if sender.is_some() || reopen {
                        let (url, live) = toolbar(view)?;
                        // SAFETY: Both documents were resolved in this observation.
                        let same = unsafe { view.client.CompareElements(&page, &live)? }.as_bool();
                        screen::require(address == url && same)?;
                    }
                    Ok((address, document))
                });
                if let Ok((url, document)) = ready
                    && (matches!(purpose, View::Mailbox(Some(_)))
                        || transition(prior, &url, current == run.origin)
                        || replaced_inbox(purpose, expected, &url, document.as_deref()))
                    && Instant::now() < deadline
                    && unchanged()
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
        "Jeg kunne ikke bekrefte kontoen og visningen i nettleseren. Jeg stoppet her."
    } else {
        "I couldn’t verify the account and view in your browser. I stopped here."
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
            .and_then(|t| host(&t))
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
    fn only_the_matching_account_menu_can_authorize_a_named_transition() {
        let requested = "work@example.org";
        assert!(account_label(
            "Google Account: Name (work@example.org)",
            requested,
            true
        ));
        assert!(account_label(
            "Google-konto: Name (WORK@example.org)",
            requested,
            true
        ));
        assert!(!account_label(
            "Google Account: Name (other@example.org)",
            requested,
            true
        ));
        assert!(!account_label(
            "Message to work@example.org",
            requested,
            true
        ));
        assert!(!account_label("Google Account: Name", requested, true));
        assert!(account_label(
            "Account manager for Name <work@example.org>",
            requested,
            false
        ));
        assert!(!account_label(
            "Account manager for Name <work@example.org>",
            requested,
            true
        ));
        let old = "mail.google.com/mail/u/1/#inbox";
        assert!(!transition(Some(old), old, true));
        assert!(!transition(None, old, true));
        assert!(transition(
            Some(old),
            "mail.google.com/mail/u/2/#inbox",
            true
        ));
        let today =
            "https://calendar.google.com/calendar/r/day/2026/1/4?authuser=work%40example.org";
        assert!(destination(
            today,
            "calendar.google.com/calendar/u/2/r/day/2026/1/4"
        ));
        assert!(!destination(
            today,
            "calendar.google.com/calendar/u/2/r/day/2026/1/5"
        ));
    }

    #[test]
    fn same_inbox_url_requires_a_new_document_before_calendar() {
        for (expected, address) in [
            (
                "https://mail.google.com/",
                "mail.google.com/mail/u/0/#inbox",
            ),
            (
                "https://outlook.office.com/mail/",
                "outlook.office.com/mail/0/inbox",
            ),
        ] {
            assert!(default_inbox(expected, address));
            assert!(!transition(Some(address), address, true));
            let prior = View::ReopenInbox("1.2");
            let changed = Some("1.3");
            assert!(replaced_inbox(prior, expected, address, changed));
            assert!(!replaced_inbox(prior, expected, address, Some("1.2")));
            assert!(!replaced_inbox(prior, expected, address, None));
            for purpose in [
                View::Compose,
                View::Mailbox(None),
                View::Mailbox(Some("a@example.org")),
            ] {
                assert!(!replaced_inbox(purpose, expected, address, changed));
            }
        }
    }

    #[test]
    fn document_change_does_not_replace_mailbox_or_account_proof() {
        let gmail = "https://mail.google.com/";
        for (expected, address) in [
            (gmail, "mail.google.com.example.org/mail/u/0/#inbox"),
            (gmail, "outlook.office.com/mail/0/inbox"),
            (gmail, "mail.google.com/mail/u/0/#inbox/thread"),
            (gmail, "mail.google.com/mail/u/0/?view=cm"),
            (
                "https://mail.google.com/mail/?authuser=a%40example.org",
                "mail.google.com/mail/u/0/#inbox",
            ),
            (
                "https://outlook.office.com/calendar/",
                "outlook.office.com/calendar/",
            ),
        ] {
            assert!(!replaced_inbox(
                View::ReopenInbox("1.2"),
                expected,
                address,
                Some("1.3")
            ));
        }
    }

    #[test]
    fn routes_allow_redirects_but_reject_conflicting_hints() {
        let gmail = "https://mail.google.com/mail/?authuser=me%40example.org";
        assert!(destination(gmail, "mail.google.com/mail/u/1/#inbox"));
        assert!(destination(gmail, gmail));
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
            assert!(!destination(gmail, invalid), "{invalid}");
        }
        let office = "https://outlook.office.com/mail/";
        assert!(destination(
            office,
            "https://outlook.office.com/mail/0/inbox"
        ));
        assert!(!destination(
            office,
            "https://outlook.live.com/mail/0/inbox"
        ));
        assert!(!destination(
            office,
            "https://outlook.office.com/mail/deeplink/compose"
        ));
        assert!(!destination(office, "https://outlook.office.com/calendar/"));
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
