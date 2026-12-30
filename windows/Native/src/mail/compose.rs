//! A pending draft belongs to this workflow, foreground and profile only.
//! Consume it before opening any website so an uncertain effect cannot replay.
use super::{CHANGED, Origin, Run, browser, catalog, navigation, polite, screen, valid_address};
use serde_json::json;
use std::{
    sync::{Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct Draft {
    to: String,
    body: String,
}
struct Pending {
    draft: Draft,
    origin: Origin,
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
    let inner = [('"', '"'), ('“', '”'), ('«', '»'), ('\'', '\'')]
        .iter()
        .find_map(|(a, b)| s.strip_prefix(*a)?.strip_suffix(*b))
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
        return Some(address(&m[1]).map_or(Next::Invalid,Next::Address));
    }
    if let Some(m)=re!(r"^(?:and |og )?(?:write|right|say|type|put|the (?:message|text|body) (?:is|should be|should say|says)|it should say|skriv|si|teksten er)[,:]? (.+)$").captures(text) {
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
    let mut open = false;
    let mut send = false;
    let draft = if let Some(mut previous) = previous {
        if previous.origin != run.origin
            || previous.profile != run.prefs.profile_key
            || previous.updated.elapsed() >= Duration::from_secs(180)
        {
            return Err(CHANGED.into());
        }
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
        let target = run.destination(&navigation::Plan::default())?;
        let url = target.compose(&draft.to, &draft.body);
        run.website(&url)?;
        if send && run.prefs.context && press_once(run, &url, &draft)? {
            return Ok(if run.no {
                "Trykket Send. Levering er ikke bekreftet."
            } else {
                "Pressed Send. Delivery is unverified."
            }
            .into());
        }
        return Ok(if run.no {
            "Åpner utkastet i nettleseren. Glide har ikke trykket Send. Kontroller konto og mottaker først."
        } else {
            "Opening the draft in your browser. Glide hasn’t pressed Send. Check the account and recipient first."
        }
        .into());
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
    run.check()?;
    *PENDING.lock().map_err(|_| CHANGED)? = Some(Pending {
        draft,
        updated: Instant::now(),
        origin: run.origin,
        profile: run.prefs.profile_key.clone(),
        no: run.no,
    });
    Ok(summary)
}

fn press_once(run: &mut Run<'_>, url: &str, draft: &Draft) -> Result<bool, String> {
    let deadline = Instant::now() + Duration::from_secs(7);
    let mut pinned = None;
    let unchanged = run.profile.guard();
    let expected = Some((url, draft.to.as_str(), draft.body.as_str()));
    while Instant::now() < deadline {
        if run.stop.load(Ordering::Acquire) || !unchanged() {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(180));
        let Some(t) = catalog::foreground() else {
            continue;
        };
        if pinned.as_ref().is_some_and(|p| p != &t) {
            return Ok(false);
        }
        if browser::evidence(&t, expected).is_none() {
            continue;
        }
        pinned = Some(t.clone());
        let Ok((label, bounds)) = screen::find_control(t.window, t.pid, "send") else {
            continue;
        };
        if !unchanged() || browser::evidence(&t, expected).is_none() {
            return Ok(false);
        }
        let receipt = run.helper.execute(
            json!({"preview":{"window":t.window,"pid":t.pid,"label":label,"bounds":bounds}}),
            run.stop,
        )?;
        let preview = receipt["seq"].as_u64().ok_or("Missing preview.")?;
        if browser::evidence(&t, expected).is_none() || !unchanged() {
            return Ok(false);
        }
        run.helper.execute(
            json!({"click":{"window":t.window,"pid":t.pid,"preview":preview}}),
            run.stop,
        )?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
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
