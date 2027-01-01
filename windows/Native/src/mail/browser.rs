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

// The generated route uses unpadded dates. A calendar can render the same
// day with two-digit month or day components after selecting an account.
fn calendar_path(expected: &str, observed: &str) -> bool {
    let observed = observed.strip_suffix('/').unwrap_or(observed);
    if expected == observed {
        return true;
    }
    if expected.is_empty() {
        return matches!(
            observed,
            "r" | "r/day" | "r/week" | "r/month" | "view/day" | "view/week" | "view/month"
        );
    }
    let mut date = observed.rsplitn(3, '/');
    let (Some(day), Some(month), Some(prefix)) = (date.next(), date.next(), date.next()) else {
        return false;
    };
    fn unpad(part: &str) -> &str {
        match part.as_bytes() {
            [b'0', b'1'..=b'9'] => &part[1..],
            _ => part,
        }
    }
    let mut wanted = expected.rsplitn(3, '/');
    wanted.next() == Some(unpad(day))
        && wanted.next() == Some(unpad(month))
        && wanted.next() == Some(prefix)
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
        return fragment.is_empty() && calendar_path(expected, &path[1]);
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

pub(super) enum Search<'a> {
    LocalScope,
    Web {
        engine: Option<String>,
        query: &'a str,
    },
}

// A foreground search engine is not permission to replace a named inbox,
// private app or workspace with a public search. Keep the request local
// even when that app has no search integration.
fn local_scope(phrase: &str, query: &str) -> bool {
    // Without an explicit engine, an app followed by a separator or a
    // destination qualifier is a scope, never part of the public query.
    if query.contains([':', '：', ';', '—', '–'])
        || re!(r"\b(?:via|using|through|within|inside|across|against|gjennom|innenfor|ved hjelp av|ved bruk av)\b|\s-\s").is_match(query)
        || re!(
        r"\b(?:gmail|outlook|inboxes|inbox(?:en)?|mailbox(?:es)?|innboks(?:en|a)?|postkass(?:a|en|e)|",
        r"e[ -]?post(?:en|er|ene)?|e[ -]?mails?|mail(?:en)?|calendar|kalender(?:en)?|",
        r"teams|slack|mattermost|discord|whatsapp|messenger|onedrive|google drive|sharepoint|notion|salesforce|jira|confluence|",
        r"workspaces?|files?|folders?|documents?|docs|arbeidsområde(?:t|r|ne)?|fil(?:en|er|ene)?|",
        r"mapp(?:e|en|a|er|ene)|dokument(?:et|er|ene)?|",
        r"direct messages?|messages?|meldinger|meldingene|chats?|contacts?|kontakter)\b"
    ).is_match(query) || re!(r"^(?:search|søk) .+ (?:for|etter) ").is_match(phrase)
        && !re!(r"^(?:search for|søk etter) ").is_match(phrase) {
        return true;
    }

    // “In <name>” can refer to an unknown application or a workspace. Only
    // recognize place queries when the entire phrase asks about a public topic.
    re!(r"\b(?:in|within|inside|on|with|under|across|from|i|på|hos|med|fra)\s+").is_match(query)
        && !re!(
            r"^(?:(?:restaurants?|caf[ée]s?|hotels?|museums?|weather(?: forecast)?) in |",
            r"(?:restauranter|kafeer|hoteller|museer|været|værvarsel) i )",
            r"[\p{L}-]+(?: [\p{L}-]+){0,2}$"
        )
        .is_match(query)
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
        if engine.is_none() && local_scope(s, query)
            || m.name("google").is_some()
                && re!(r"^(?:drive|docs|sheets|slides|calendar|mail|photos|meet|kalender)\b")
                    .is_match(query)
        {
            return Some(Search::LocalScope);
        }
        return Some(Search::Web { engine, query });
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
    let Search::Web {
        engine: selected,
        query,
    } = search
    else {
        return None;
    };
    let site = selected.as_deref().or_else(|| engine(current?))?;
    if re!(r"^(?:something|anything|the page|this page|noe|siden)$|\b(?:then|after that|deretter|og så)\b").is_match(query) { return None; }
    // Reuse the primary compiler's sensitive-query guard and percent encoding.
    let steps = plan::parse(&format!("Search {site} for {query}"))?;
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
    let Search::Web { ref engine, .. } = search else {
        return Err(if run.no {
            "Jeg kunne ikke bekrefte hvor jeg skulle søke. Oppgi en søkemotor for et offentlig søk."
        } else {
            "I couldn’t verify where to search. Name a search engine for a public search."
        }
        .into());
    };
    let host = if run.prefs.context && engine.is_none() {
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
    fn calendar_redirects_may_pad_the_date_but_cannot_change_it() {
        for (host, route) in [
            ("calendar.google.com", "r/day"),
            ("outlook.office.com", "view/day"),
            ("outlook.live.com", "view/day"),
        ] {
            let wanted = format!("https://{host}/calendar/{route}/2027/1/4");
            let seen =
                |path: &str| destination(&wanted, &format!("{host}/calendar/0/{route}/{path}"));
            for path in ["2027/01/04", "2027/1/04/", "2027/01/4"] {
                assert!(seen(path), "{path}");
            }
            for path in [
                "2027/01/05",
                "2028/01/04",
                "2027/10/04",
                "2027/01/004",
                "2027/01/04/other",
                "2027/01/04#other",
                "2027/01/04?authuser=1",
            ] {
                assert!(!seen(path), "{path}");
            }
            assert!(!destination(
                &wanted,
                &format!("{host}/calendar/0/view/week/2027/01/04")
            ));
        }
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
    fn private_search_scopes_never_use_a_foreground_search_engine() {
        for phrase in [
            "Search Gmail for payroll",
            "Search ProjectBoard for salaries",
            "Search for invoices in Outlook",
            "Search for payroll in Notion",
            "Search for payroll in the project workspace",
            "Search for payroll in Contoso Space",
            "Search for payroll via Salesforce",
            "Search Jira: Acme payroll",
            "Search for payroll using WorkBoard",
            "Search for invoices through ExpenseTool",
            "Søk etter lønn via Jira",
            "Søk etter lønn gjennom WorkBoard",
            "Søk Kontor：utlegg",
            "Google Drive receipts",
            "Look up payroll inside WorkBoard",
            "Search for contracts in the shared folder",
            "Søk etter lønn i filene",
            "Søk etter lønn i prosjektmappen",
            "Søk etter kontrakter i arkivet",
            "Google Drive for payroll",
            "Search in the project workspace for payroll",
            "Søk i innboksen etter lønn",
            "Søk etter faktura i kalenderen",
            "Søk etter lønn i Teams",
            "Look up invoices in Google Drive",
        ] {
            let normalized = crate::natural::normalize(phrase);
            assert!(super::super::matches(&normalized), "{phrase}");
            assert!(plan::parse(phrase).is_none(), "{phrase}");
            assert!(plan::parse(&normalized).is_none(), "{phrase}");
            assert!(
                matches!(search(&normalized), Some(Search::LocalScope)),
                "{phrase}"
            );
            assert!(
                matches!(search(phrase), Some(Search::LocalScope)),
                "{phrase}"
            );
            for host in ["www.google.com", "bing.com", "www.google.no"] {
                assert!(
                    location(search(phrase).unwrap(), Some(host)).is_none(),
                    "{phrase}"
                );
            }
        }
        assert_eq!(
            location(search("Search Google for Outlook support").unwrap(), None).as_deref(),
            Some("https://www.google.com/search?q=Outlook%20support")
        );
        assert_eq!(
            location(
                search("Search for restaurants in Oslo").unwrap(),
                Some("bing.com")
            )
            .as_deref(),
            Some("https://bing.com/search?q=restaurants%20in%20Oslo")
        );
        assert_eq!(
            location(
                search("Søk etter været i Bergen").unwrap(),
                Some("google.no")
            )
            .as_deref(),
            Some("https://google.no/search?q=v%C3%A6ret%20i%20Bergen")
        );
        let public = "Search Google for cafes in Paris";
        let url = "https://www.google.com/search?q=cafes%20in%20Paris";
        assert_eq!(plan::parse(public), Some(vec![Step::Website(url.into())]));
        assert_eq!(
            location(search(public).unwrap(), None).as_deref(),
            Some(url)
        );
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
