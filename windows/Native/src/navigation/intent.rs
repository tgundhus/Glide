use super::Effect;
use crate::{plan, screen};
use std::collections::VecDeque;

#[derive(Debug, PartialEq)]
pub(super) enum Intent {
    Write {
        label: String,
        text: String,
        append: bool,
    },
    Press(String),
    PressLocated,
    List,
    Navigate(VecDeque<Goal>),
}

#[derive(Debug, PartialEq)]
pub(super) struct Goal {
    pub text: String,
    pub subject: String,
    pub effect: Option<Effect>,
}

pub(super) fn plain(text: &str) -> bool {
    !text.is_empty()
        && text == text.trim()
        && text.encode_utf16().count() <= 400
        && !text.starts_with('/')
        && !re!(r"[\p{Cc}\p{Cf}\x{2028}\x{2029}\x{fffc}]").is_match(text)
}

fn field(input: &str) -> Option<Intent> {
    let caps = re!(
        r"^(?:(add|append|also write|also type|continue with|legg til|skriv også|fortsett med)|write|type|paste|skriv|lim inn) +(?:in |inn )?(.+?)",
        r"(?: (?:in|into|inn i|i) (?:(?:the|this|that|my) )?(?:here|her|(?:text )?(?:field|box)|text ?box|tekstfeltet|feltet|",
        r"([\p{L}][\p{L} -]{0,40}?) ?(?:field|box|text ?box|bar|input|-?feltet|-?boksen)))?$"
    ).captures(input)?;
    let append = caps.get(1).is_some();
    let raw = caps.get(2)?.as_str().trim();
    let quoted = [('"', '"'), ('“', '”'), ('«', '»')]
        .into_iter()
        .find_map(|(l, r)| raw.strip_prefix(l)?.strip_suffix(r));
    let body = quoted.unwrap_or(raw);
    if !plain(body) || quoted.is_none() && (
        re!(r#"^(?:to|til|an?|en|et|ei|me|him|her|them|us|it|this|that|down|up|back|something|noe|notepad|notisblokk|note|notat|message|melding|email|e-post|reply|svar|my|min|mitt)\b|["“”«»]"#).is_match(body)
        || re!(r"\b(?:and|og|then|deretter|så|to|til) (?:click|press|send|delete|open|klikk|trykk|slett|åpne|the list|listen)\b|\b(?:on teams|på teams|in slack|i slack|på slack|in mattermost|i mattermost)\b").is_match(body)
    ) { return None; }
    let label = caps.get(3).map_or("", |m| m.as_str().trim());
    Some(Intent::Write {
        label: if label.to_lowercase() == "søke" {
            "søk"
        } else {
            label
        }
        .into(),
        text: body.into(),
        append,
    })
}

impl super::Request {
    // A split dictation may never turn a suffix in the text into a
    // destination field or an append instruction.
    pub(crate) fn writes_literal(command: &str, expected: &str) -> bool {
        matches!(parse(command), Some(Intent::Write { label, text, append: false })
            if label.is_empty() && text == expected)
    }

    pub(crate) fn different_writes(first: &str, second: &str) -> bool {
        let written =
            |phrase: &str| parse(phrase).filter(|intent| matches!(intent, Intent::Write { .. }));
        written(first) != written(second)
    }
}

fn goal(text: &str, explicit: bool) -> Option<Goal> {
    if re!(r"^expand on\b").is_match(text) {
        return None;
    }
    let parts = re!(
        r"^(?:(focus(?: on)?|(?:place|move|put|position) (?:the |my )?(?:cursor|caret) (?:in|on)|fokuser(?: på)?|sett fokus på|(?:sett|flytt) markøren i)|",
        r"(select|choose|switch to|velg|bytt til)|",
        r"(expand|reveal|utvid)|",
        r"(collapse|fold|hide|skjul|lukk)|",
        r"(find|locate|where (?:is|can i find)|point (?:to|at)|show me|highlight|finn|hvor er|pek på|vis meg)|",
        r"(open|navigate to|go to|take me to|åpne|gå til)) (?:the )?(.+?)",
        r"(?:[ -](button|link|field|tab|box|menu|panel|knapp(?:en)?|fane(?:n)?|felt(?:et)?|meny(?:en)?))?$"
    ).captures(text)?;
    let subject = parts[7].trim();
    if !screen::valid_label(subject) || plan::review(subject)
        || re!(r"\b(?:and|then|og|deretter|på skjermen|instead|eller|or|but|men|avoid|except|without|unless|not|don['’]?t|if|aldri|uten|hvis|ikke|i stedet|my|mine|min|mitt|to|til|teams|slack|e-?mail|e-?post|kalender|calendar|møte|inbox|melding|message|reply|chat|dm|mottaker|password|passord|secret|token|clipboard|copy|paste|type|write|skriv|lim inn|say|tell|svar|run|kjør)\b|[^\p{L}\p{N} ’'&+()-]").is_match(subject)
    {return None}
    if parts.get(6).is_some() && !explicit && parts.get(8).is_none() {
        return None;
    }
    let effect = if parts.get(1).is_some() {
        Some(Effect::Focus)
    } else if parts.get(2).is_some() {
        Some(Effect::Select)
    } else if parts.get(3).is_some() {
        Some(Effect::Expand)
    } else if parts.get(4).is_some() {
        Some(Effect::Collapse)
    } else if parts.get(5).is_some() {
        Some(Effect::Point)
    } else {
        None
    };
    let goal = Goal {
        text: text.to_string(),
        subject: subject.to_string(),
        effect,
    };
    // Keep cross-app phrases out of screen navigation. Only an explicit
    // focus or point may use a known search scope as part of the label.
    if re!(r"\b(?:in|i)\b").is_match(subject)
        && !(matches!(effect, Some(Effect::Focus | Effect::Point))
            && re!(r"^(?:search in (?:the |all )?|søk i (?:alle )?)\p{L}+$").is_match(subject)
            && super::choice::scoped_search(&goal))
    {
        return None;
    }
    Some(goal)
}

pub(super) fn parse(text: &str) -> Option<Intent> {
    if text.encode_utf16().count() > 600 || text.chars().any(char::is_control) {
        return None;
    }
    let text = text.trim().trim_end_matches(['.', '!', ' ']);
    let courtesy =
        re!(r"^(?:(?:can|could|will|would) you |kan du )?(?:please |vennligst )?").find(text)?;
    let body = text[courtesy.end()..].trim_end_matches(['?', ' ']);
    if re!(r"^(?:show (?:the |me )?(?:available |visible )?(?:buttons|controls)|what can i click|explore (?:this |the )?window|vis (?:meg )?(?:knapper|kontroller)|hva kan jeg klikke på|utforsk vinduet)$").is_match(body) {
        return Some(Intent::List);
    }
    if let Some(entry) = field(if courtesy.end() > 0 { body } else { text }) {
        return Some(entry);
    }
    if re!(r"^(?:(?:click|press|tap)(?: on)? (?:it|that)|(?:klikk|trykk)(?: på)? (?:den|det))$")
        .is_match(body)
    {
        return Some(Intent::PressLocated);
    }
    if re!(
        r"^send (?:it|this|that|the (?:e-?mail|mail|message)|den|e-?posten|meldingen)(?: now| nå)?$"
    )
    .is_match(body)
    {
        return Some(Intent::Press("Send".into()));
    }
    if let Some(m) = re!(r"^(?:click|press|push|tap|hit|trykk|klikk)(?: on| på)? (?:the )?(.+?)(?:[ -]?(?:button|knappen)| (?:menu item|link))?$").captures(body) {
        let name = m[1].trim();
        if screen::valid_label(name) && !re!(r"^(?:it|that|this|den|det|denne|dette)$|\b(?:then|and|og|deretter|så|instead|eller|or|not|ikke|password|passord|secret|token)\b|[,:;]").is_match(name) {
            return Some(Intent::Press(name.into()));
        }
        return None;
    }
    let prefix = re!(r"^(?:plan:|plan on screen\b|planlegg:|planlegg på skjermen\b) *").find(body);
    let task = &body[prefix.map_or(0, |m| m.end())..];
    let goals = re!(r"(?:[,;] *| +)(?:(?:and |og )?(?:then|deretter|så)|and|og) +|; +")
        .split(task)
        .map(|part| goal(part.trim(), prefix.is_some()))
        .collect::<Option<VecDeque<_>>>()?;
    if goals
        .iter()
        .rev()
        .skip(1)
        .any(|g| g.effect == Some(Effect::Point))
    {
        return None;
    }
    Some(Intent::Navigate(goals))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_stays_literal_and_never_becomes_a_step() {
        for (phrase, field, body) in [
            ("Write hello world.", "", "hello world"),
            ("type cute cats in the search box", "search", "cute cats"),
            (
                "Paste thank you so much into the subject field.",
                "subject",
                "thank you so much",
            ),
            (
                "Can you write see you at five in the text box?",
                "",
                "see you at five",
            ),
            (
                "Write \"how are you?\" in the message body field",
                "message body",
                "how are you?",
            ),
            ("Skriv hei på deg i søkefeltet", "søk", "hei på deg"),
            ("write I am in the box seat", "", "I am in the box seat"),
            ("type «Click Send!»", "", "Click Send!"),
        ] {
            assert_eq!(
                parse(phrase),
                Some(Intent::Write {
                    label: field.into(),
                    text: body.into(),
                    append: false
                }),
                "{phrase}"
            );
        }
        for other in [
            "Write to Kari",
            "Write an email",
            "Write that down",
            "Write",
            "Type",
            "Open vg.no",
            "Paste",
            "Write /command",
            "Write hello and send",
            "Skriv til Johan på Teams",
            "Write one\u{202e}two",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    #[test]
    fn whole_plans_and_risky_controls() {
        for phrase in ["Click it", "Trykk på den", "Press that"] {
            assert_eq!(parse(phrase), Some(Intent::PressLocated));
        }
        for (phrase, name) in [
            ("click Send", "Send"),
            ("trykk på Slett-knappen", "Slett"),
            ("press the Subscribe button", "Subscribe"),
            ("Send it", "Send"),
        ] {
            assert_eq!(parse(phrase), Some(Intent::Press(name.into())));
        }
        for other in [
            "Open Notepad",
            "Send Kari a message",
            "Open my email",
            "go to calendar",
            "what am I looking at",
            "click send and delete",
            "Expand on this",
            "expand Details then delete",
            "Plan: open Teams",
            "focus Password field",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
        let Some(Intent::Navigate(goals)) = parse("Expand Details, then focus the Search field")
        else {
            panic!()
        };
        assert_eq!(goals[0].effect, Some(Effect::Expand));
        assert_eq!(goals[1].subject, "Search");
        assert_eq!(goals[1].effect, Some(Effect::Focus));
    }
}
