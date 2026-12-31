//! A pending draft belongs to this workflow, foreground and profile only.
//! Consume it before opening any website so an uncertain effect cannot replay.
use super::{CHANGED, Origin, Run, browser, navigation, polite, valid_address};
use serde_json::json;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct Draft {
    to: String,
    body: String,
}
type Page = Option<[u8; 32]>;

struct Pending {
    draft: Draft,
    origin: Origin,
    page: Page,
    profile: String,
    updated: Instant,
    no: bool,
}
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

pub fn clear() {
    if let Ok(mut pending) = PENDING.lock() {
        pending.take();
    }
}

pub(super) fn spoken_name(s: &str) -> String {
    s.trim()
        .trim_end_matches(['.', ',', '!', '?'])
        .to_lowercase()
        .replace(" at ", "@")
        .replace(" alfakrøll ", "@")
        .replace(" krøllalfa ", "@")
        .replace(" punktum ", ".")
        .replace(" dot ", ".")
        .replace(" plus ", "+")
        .replace(" pluss ", "+")
        .replace(" underscore ", "_")
        .replace(" understrek ", "_")
        .replace(" dash ", "-")
        .replace(" hyphen ", "-")
        .replace(" bindestrek ", "-")
}

fn address(s: &str) -> Option<String> {
    let name = spoken_name(s);
    valid_address(&name).then_some(name)
}

fn body(s: &str) -> Option<String> {
    let s = s.trim();
    // Dictation may punctuate the command outside the closing quote.
    // Keep all punctuation inside a pair or in unquoted text.
    let quoted = s.strip_suffix(['.', '!', '?']).unwrap_or(s);
    let inner = [('"', '"'), ('“', '”'), ('«', '»'), ('\'', '\''), ('‘', '’')]
        .iter()
        .find_map(|(a, b)| quoted.strip_prefix(*a)?.strip_suffix(*b))
        .unwrap_or(s);
    if inner.trim().is_empty()
        || inner.encode_utf16().count() > 1000
        || re!(r#"[\p{Cc}\p{Cf}\x{2028}\x{2029}"\\]"#).is_match(inner)
    {
        return None;
    }
    Some(inner.into())
}

pub(super) fn starts(s: &str) -> bool {
    re!(
        r"^(?:send|write|compose|draft|start|create|make|skriv|skrive|sende|lag|lage)",
        r"(?: (?:a|an|en|et|ei))?(?: new| ny| nytt)? (?:e-?mail|mail|e-?post)\b"
    )
    .is_match(s)
}

fn start(s: &str) -> Option<Draft> {
    // Preserve the original text, including sentence punctuation in the body.
    let raw = super::without_lead(s);
    let m=re!(r"^(?:send|write|compose|draft|start|create|make|skriv|skrive|sende|lag|lage)",
        r"(?: (?:a|an|en|et|ei))?(?: new| ny| nytt)? (?:e-?mail|mail|e-?post)",
        r"(?: (?:to|til) (.+?))?(?:(?: saying| that says| som sier|:|,? and (?:write|say)|,? og skriv) (.+))?[.!?]?$").captures(raw)?;
    let to = match m.get(1) {
        Some(value) => address(value.as_str())?,
        None => String::new(),
    };
    let body = match m.get(2) {
        Some(value) => body(value.as_str())?,
        None => String::new(),
    };
    Some(Draft { to, body })
}

#[derive(PartialEq, Debug)]
enum Next {
    Cancel,
    Send,
    Open,
    Address(String),
    Body(String),
    Invalid,
}

fn next(text: &str) -> Option<Next> {
    let s = text.trim().trim_end_matches(['.', '!', '?', ' ']);
    if re!(r"^(?:cancel|never mind|forget it|discard(?: it| the (?:e-?mail|mail))?|don't send(?: it)?|avbryt|glem det|ikke send(?: den)?)$").is_match(s) {
        return Some(Next::Cancel);
    }
    if re!(r"^(?:(?:yes|yeah|yep|ja)[, ]*(?:(?:i am|i'm|jeg er) (?:sure|sikker)[, ]*)?)?",
        r"(?:i want to |please |go ahead and |jeg vil )?(?:send|sende)(?: it| the (?:e-?mail|mail)| den)?(?: now| nå)?$").is_match(s) {
        return Some(Next::Send);
    }
    if re!(r"^(?:open (?:the )?draft|show (?:the )?draft|åpne utkast(?:et)?|vis utkast(?:et)?)$")
        .is_match(s)
    {
        return Some(Next::Open);
    }
    if let Some(m)=re!(r"^(?:and |og )?(?:send (?:it |this |that |the (?:e-?mail|mail) )?to|to|the recipient is|recipient is|recipient|address it to|it(?:'s| is) for|",
        r"send (?:den |det )?til|til|mottaker(?:en)? er) (.+)$").captures(s) {
        return match address(&m[1]) {
            Some(to) => Some(Next::Address(to)),
            None if crate::messages::addressed(text) => None,
            None => Some(Next::Invalid),
        };
    }
    if let Some(m)=re!(r"^(?:and |og )?(?:write|right|say|type|put|the (?:message|text|body) (?:is|should be|should say|says)|it should say|skriv|si|teksten er)[,:]? (.+)$").captures(text) {
        // Check the command envelope only. A quoted email body can itself
        // contain a complete instruction addressed to someone else.
        if !m[1].trim_start().starts_with(['"', '“', '«', '\'', '‘'])
            && crate::messages::addressed(text)
        {
            return None;
        }
        return Some(body(&m[1]).map_or(Next::Invalid,Next::Body));
    }
    None
}

pub fn expires_in() -> Option<Duration> {
    let pending = PENDING.lock().ok()?;
    Some(Duration::from_secs(180).saturating_sub(pending.as_ref()?.updated.elapsed()))
}

pub fn continuing(text: &str) -> bool {
    let Ok(mut pending) = PENDING.lock() else {
        return false;
    };
    continue_draft(&mut pending, text)
}

fn continue_draft(pending: &mut Option<Pending>, text: &str) -> bool {
    let Some(previous) = pending.as_ref() else {
        return false;
    };
    if previous.updated.elapsed() >= Duration::from_secs(180)
        || starts(polite(text))
        || next(text).is_none()
    {
        pending.take();
        return false;
    }
    true
}

// Browser and editor tabs can change without changing either HWND or PID.
fn current_page(run: &Run<'_>) -> Result<Page, &'static str> {
    let target = crate::catalog::foreground()
        .filter(|t| (t.window, t.pid) == run.origin)
        .ok_or(CHANGED)?;
    if !run.prefs.context && crate::visual::tabbed_surface(&target) {
        return Err(CHANGED);
    }
    crate::visual::local_page(&target).map_err(|_| CHANGED)
}

fn verify_origin(
    previous: Option<&Pending>,
    origin: Origin,
    profile: &str,
    current: Result<Page, &'static str>,
) -> Result<Page, &'static str> {
    let page = current?;
    if previous.is_some_and(|p| {
        p.origin != origin
            || p.profile != profile
            || p.page != page
            || p.updated.elapsed() >= Duration::from_secs(180)
    }) {
        return Err(CHANGED);
    }
    Ok(page)
}

pub(super) fn handle(run: &mut Run<'_>, text: &str) -> Result<String, String> {
    let previous = PENDING.lock().map_err(|_| CHANGED)?.take();
    let invalid = if run.no {
        "Bruk én e-postadresse og én linje med tekst."
    } else {
        "Use one email address and a single line of text."
    };
    if text.encode_utf16().count() > 1200 {
        return Err(invalid.into());
    }
    // Take the pending item before observing UIA. A failed check consumes
    // the continuation and must not let a bare “send” fall through.
    let page = verify_origin(
        previous.as_ref(),
        run.origin,
        &run.prefs.profile_key,
        current_page(run),
    )?;
    let mut open = false;
    let mut send = false;
    let draft = if let Some(mut previous) = previous {
        run.no |= previous.no;
        match next(text).ok_or(invalid)? {
            Next::Cancel => {
                return Ok(if run.no {
                    "Utkastet er forkastet."
                } else {
                    "Draft discarded."
                }
                .into());
            }
            Next::Send => send = true,
            Next::Open => open = true,
            Next::Address(a) => previous.draft.to = a,
            Next::Body(b) => previous.draft.body = b,
            Next::Invalid => return Err(invalid.into()),
        }
        previous.draft
    } else {
        start(text).ok_or(invalid)?
    };
    let complete = !draft.to.is_empty() && !draft.body.is_empty();
    if complete && (open || send) {
        return finish(run, draft, send, page);
    }
    let prompt = match (run.no, draft.body.is_empty(), draft.to.is_empty()) {
        (true, true, _) => "Si «skriv» og teksten.",
        (false, true, _) => "Say “write” and the text.",
        (true, _, true) => "Si «send til» og adressen.",
        (false, _, true) => "Say “send to” and the address.",
        (true, _, _) => "Si «åpne utkast», «ja, send» eller «avbryt».",
        _ => "Say “open draft”, “yes, send” or “cancel”.",
    };
    let mut summary = String::new();
    if !draft.to.is_empty() {
        summary.push_str(&format!("{}\n", draft.to));
    }
    if !draft.body.is_empty() {
        summary.push_str(&format!("“{}”\n", draft.body));
    }
    summary.push_str(prompt);
    keep(run, draft, page)?;
    Ok(summary)
}

fn keep(run: &Run<'_>, draft: Draft, page: Page) -> Result<(), String> {
    run.check()?;
    *PENDING.lock().map_err(|_| CHANGED)? = Some(Pending {
        draft,
        updated: Instant::now(),
        origin: run.origin,
        page,
        profile: run.prefs.profile_key.clone(),
        no: run.no,
    });
    Ok(())
}

fn finish(run: &mut Run<'_>, draft: Draft, send: bool, page: Page) -> Result<String, String> {
    let local = |reason: &str| format!("{reason}\n{}\n“{}”", draft.to, draft.body);
    let unavailable = if run.no {
        "Utkastet er her i Glide. Velg en lagret nettkonto og slå på vindusgjenkjenning for å bruke e-post."
    } else {
        "Your draft is here in Glide. Choose a saved web mailbox and enable window recognition to use email."
    };
    let Some((service, sender)) = run
        .destination(&navigation::Plan::default())
        .ok()
        .and_then(|target| {
            target
                .sender()
                .map(|(service, sender)| (service, sender.to_owned()))
        })
        .filter(|_| run.prefs.context)
    else {
        let summary = local(unavailable);
        keep(run, draft, page)?;
        return Ok(summary);
    };
    let url = service.compose(&sender);
    let before = browser::before(run);
    // Reading the toolbar may have waited for another document to load.
    if current_page(run)? != page {
        return Err(CHANGED.into());
    }
    // No draft text leaves this process until the empty compose page is open.
    // The helper must independently verify From and both empty editors before writing.
    if run.website(&url).is_err() {
        if current_page(run)? != page {
            return Err(CHANGED.into());
        }
        let summary = local(if run.no {
            "Kunne ikke åpne e-postvinduet. Utkastet er her i Glide."
        } else {
            "I couldn’t open the compose window. Your draft is here in Glide."
        });
        keep(run, draft, page)?;
        return Ok(summary);
    }
    let origin = browser::await_view(run, &url, browser::View::Compose, before.as_deref());
    let Ok((window, pid)) = origin else {
        if run.stop.load(std::sync::atomic::Ordering::Acquire) || !(run.profile.guard())() {
            return Err(CHANGED.into());
        }
        return Ok(local(if run.no {
            "Fant ikke et bekreftet e-postvindu. Ingenting ble sendt."
        } else {
            "I couldn’t verify the compose window. Nothing was sent."
        }));
    };
    run.origin = (window, pid);
    run.check()?;
    let receipt = run.helper.execute(
        json!({"mail_draft":{
            "window":window,"pid":pid,"service":service,"sender":sender,
            "recipient":draft.to,"body":draft.body,"for_send":send
        }}),
        run.stop,
    );
    let Ok(receipt) = receipt else {
        run.check()?;
        return Ok(local(if run.no {
            "Kunne ikke bekrefte avsender og utkast. Sjekk e-postvinduet. Ingenting ble sendt."
        } else {
            "I couldn’t verify the sender and draft. Check the compose window. Nothing was sent."
        }));
    };
    if !send {
        return Ok(if run.no {
            "Utkastet er klart. Ingenting ble sendt."
        } else {
            "Draft ready. Nothing was sent."
        }
        .into());
    }
    run.check()?;
    let draft_id = receipt["seq"].as_u64().ok_or(CHANGED)?;
    run.helper
        .execute(
            json!({"mail_send":{"window":window,"pid":pid,"draft":draft_id}}),
            run.stop,
        )
        .map_err(|_| {
            if run.no {
                "Sjekk utkast og sendte e-poster før du prøver igjen."
            } else {
                "Check Drafts and Sent before trying again."
            }
        })?;
    Ok(if run.no {
        "Trykket Send. Levering er ikke bekreftet."
    } else {
        "Pressed Send. Delivery is unverified."
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_continuations_require_the_original_tab_or_page() {
        let origin = (9, 3);
        let tab = Some([1; 32]);
        let other = Some([2; 32]);
        for text in [
            "Send it",
            "Ja, send",
            "Open draft",
            "Write hello",
            "To bob@example.org",
        ] {
            for evidence in [Ok(other), Ok(None), Err(CHANGED)] {
                let mut pending = Some(Pending {
                    draft: start("Write an email to alice@example.org: Hi").unwrap(),
                    origin,
                    page: tab,
                    profile: "saved".into(),
                    updated: Instant::now(),
                    no: false,
                });
                assert!(continue_draft(&mut pending, text));
                let previous = pending.take();
                assert_eq!(
                    verify_origin(previous.as_ref(), origin, "saved", evidence),
                    Err(CHANGED)
                );
                assert!(!continue_draft(&mut pending, "Send it"));
                assert!(start("Send it").is_none());
            }
        }
        assert_eq!(
            verify_origin(None, origin, "saved", Err(CHANGED)),
            Err(CHANGED)
        );
        for page in [tab, None] {
            let draft = Pending {
                draft: Draft::default(),
                origin,
                page,
                profile: "saved".into(),
                updated: Instant::now(),
                no: false,
            };
            assert_eq!(
                verify_origin(Some(&draft), origin, "saved", Ok(page)),
                Ok(page)
            );
            assert!(verify_origin(Some(&draft), origin, "other", Ok(page)).is_err());
            assert!(verify_origin(Some(&draft), (10, 3), "saved", Ok(page)).is_err());
        }
    }

    #[test]
    fn new_chat_destination_retires_the_email_before_routing() {
        for text in [
            "And write to Johan on Teams: Hi",
            "Og skriv til Johan på Teams: Hei",
            "And send to Johan on Teams: Hi",
            "Og send til Johan på Teams: Hei",
            "Write to Johan on Teams: Hi",
            "Skriv til Johan på Teams: Hei",
            "Write a message to Lars Christian in Mattermost: Hi",
            "Skriv en melding til Håkon Østby i Mattermost: Hei",
            "Send to Johan on Teams: Hi",
            "Send til Johan på Teams: Hei",
        ] {
            let mut pending = Some(Pending {
                draft: start("Draft an email to alex@example.org").unwrap(),
                origin: (1, 2),
                page: None,
                profile: String::new(),
                updated: Instant::now(),
                no: false,
            });
            assert!(crate::messages::matches(text), "{text}");
            assert!(!continue_draft(&mut pending, text), "{text}");
            assert!(pending.is_none(), "{text}");
            assert!(!continue_draft(&mut pending, "yes, send"));
        }
    }

    #[test]
    fn address_and_literal_draft_followups_stay_in_email() {
        for text in [
            "send to alex@example.org",
            "send til alex alfakrøll example punktum org",
        ] {
            assert_eq!(next(text), Some(Next::Address("alex@example.org".into())));
        }
        for (text, expected) in [
            ("write hello", "hello"),
            ("And write hello", "hello"),
            ("Og skriv hei", "hei"),
            (
                "And write “Write to Johan on Teams: Hi”",
                "Write to Johan on Teams: Hi",
            ),
            (
                "Og skriv «Skriv til Johan på Teams: Hei»",
                "Skriv til Johan på Teams: Hei",
            ),
            ("skriv Hei, Johan!", "Hei, Johan!"),
            ("Write Please read the message", "Please read the message"),
            (
                "write “Write to Johan on Teams: Hi”",
                "Write to Johan on Teams: Hi",
            ),
            (
                "skriv «Skriv til Johan på Teams: Hei»",
                "Skriv til Johan på Teams: Hei",
            ),
            (
                "The body is Write to Johan on Teams: Hi",
                "Write to Johan on Teams: Hi",
            ),
        ] {
            assert_eq!(next(text), Some(Next::Body(expected.into())), "{text}");
        }
    }

    #[test]
    fn punctuation_after_quoted_mail_is_outside_the_initial_or_followup_body() {
        for (input, expected) in [
            (r#""Hi"."#, "Hi"),
            ("«Hei».", "Hei"),
            ("«Kommer du?»!", "Kommer du?"),
            ("“Yes!”?", "Yes!"),
            ("‘Hello.’.", "Hello."),
            ("'Great!'.", "Great!"),
            ("Hei!", "Hei!"),
        ] {
            let draft = start(&format!("Draft an email to alex@example.org: {input}")).unwrap();
            assert_eq!(draft.to, "alex@example.org");
            assert_eq!(draft.body, expected, "{input}");
            for verb in ["write", "skriv"] {
                let text = format!("{verb} {input}");
                assert_eq!(next(&text), Some(Next::Body(expected.into())), "{text}");
            }
        }
        assert_eq!(next(r#"write "Hi" and send."#), Some(Next::Invalid));
        assert_eq!(next("skriv «»."), Some(Next::Invalid));
    }

    #[test]
    fn preserves_literal_mail_and_requires_explicit_confirmation() {
        let draft =
            start("Kan du skrive en e-post til ola alfakrøll example punktum no: «Er du her?»")
                .unwrap();
        assert_eq!(draft.to, "ola@example.no");
        assert_eq!(draft.body, "Er du her?");
        assert_eq!(next("write See you!"), Some(Next::Body("See you!".into())));
        assert_eq!(next("ja, send"), Some(Next::Send));
        assert_eq!(next("don't send"), Some(Next::Cancel));
        assert_eq!(next("open draft"), Some(Next::Open));
        assert!(next("yes").is_none());
        assert!(next("yes, send and delete it").is_none());
        for s in [
            "write an email to a@a.io and b@b.io: hi",
            "send mail to bob at example dot net then ask: hi",
            "send email to john: hey",
            "don't send an email",
        ] {
            assert!(start(s).is_none());
        }
    }
}
