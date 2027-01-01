//! Conversational English and Norwegian before the local routers. Only remove
//! known lead-ins to a complete intent. Never split speech inside a message,
//! turn a quoted example into a command or discard a negation.
use regex::Regex;
use std::sync::LazyLock;

macro_rules! re {
    ($($part:literal),+ $(,)?) => {{
        static PATTERN:LazyLock<Regex>=LazyLock::new(|| Regex::new(concat!("(?i)",$($part),+)).expect("fixed speech grammar"));
        &*PATTERN
    }};
}

fn plain(text: &str, limit: usize) -> bool {
    !text.is_empty()
        && text.encode_utf16().take(limit + 1).count() <= limit
        && !text.chars().any(char::is_control)
        && !re!(r"[\p{Cf}\p{Zl}\p{Zp}]").is_match(text)
}

pub fn thinking(text: &str) -> bool {
    plain(text,80) && re!(
        r"^(?:(?:h+m+|um+|uh+|er+m|ah+|oh|eh+|øh+|well|so|okay|ok|alright|right|",
        r"let me think|let['’]s see|let me see|i['’]m thinking|thanks|thank you|that['’]s all|that is all|that['’]s it|",
        r"hold on|hang on|one moment|one sec(?:ond)?|(?:just|give me) a (?:moment|sec|second)|where was i|what was it|",
        r"takk|tusen takk|det var alt|la meg tenke|la meg se|vent litt|et øyeblikk|skal vi se)(?:[ ,.!?…]+|$))+$"
    ).is_match(text.trim())
}

// Stop and dictation boundaries must understand every supported command
// lead-in, including punctuation inserted by the speech recognizer. Never
// use this more permissive stripping to authorize an affirmative command.
pub(crate) fn control_phrase(mut text: &str) -> &str {
    let wake = re!(
        r"^(?:(?:wait|vent|no|nei|actually|i mean|jeg mente)[ ,.:!…–—-]+)*(?:(?:hey|hei|hello)[ ,.:!…–—-]+)?glide[ ,.:!…–—-]+"
    );
    loop {
        let next = [
            courtesy(text),
            crate::messages::courtesy(text),
            wake.find(text).map_or(text, |m| &text[m.end()..]),
        ]
        .into_iter()
        .min_by_key(|tail| tail.len())
        .unwrap();
        if next.is_empty() || next.len() >= text.len() {
            return text;
        }
        text = next;
    }
}

// A following utterance supplies literal text, even when it sounds like a
// complete action or a short acknowledgement.
pub(crate) fn dictation_intro(text: &str) -> bool {
    let phrase = text
        .trim()
        .trim_end_matches([' ', '.', '!', '?', ',', '…', ':']);
    dictation_verb(control_phrase(phrase)).is_some()
}

fn dictation_verb(phrase: &str) -> Option<&'static str> {
    re!(
        r"^(?:(write(?: down)?|type|dictate|paste)(?: (?:this|the following)(?: text| message| note)?)?|",
        r"(?:skriv(?: ned)?|dikter|lim inn)(?: (?:dette|følgende|følgjande|denne (?:teksten|meldingen)|følgende (?:tekst|melding)))?)$"
    ).captures(phrase).map(|m| if m.get(1).is_some() { "Type" } else { "Skriv" })
}

pub(crate) fn without_wake(text: &str) -> &str {
    let wake = re!(r"^(?:(?:hey|hei|hello)[ ,.:!…–—-]+)?glide[ ,.:!…–—-]+");
    wake.find(text).map_or(text, |m| &text[m.end()..])
}

// Only strip affirmative lead-ins here. A stop or correction that happens
// to end with a dictation verb must not authorize writing into a field.
pub(crate) fn split_dictation(intro: &str, body: &str) -> Option<String> {
    let request = without_wake(intro.trim_end_matches([' ', ':']));
    let verb = dictation_verb(courtesy(request))?;
    // The note and list planners run before field insertion. Quoting is
    // required even if the field parser would also accept the raw words.
    let quoted = format!("{verb} «{body}»");
    crate::navigation::Request::writes_literal(&quoted, body).then_some(quoted)
}

pub(crate) fn navigation_intro(text: &str) -> bool {
    let phrase = text.trim_end_matches([' ', '.', '!', '?', ',', '…', ':']);
    re!(
        r"^(?:open|launch|start|go to|take me to|switch to|search for|look up|navigate to|",
        r"åpne|gå til|søk etter|bytt til)$"
    )
    .is_match(courtesy(phrase))
}

// Used only while listening for another fragment. A short complete command,
// an answer to a pending prompt and a finished quotation must never be joined.
pub fn incomplete(text: &str) -> bool {
    if !plain(text, 80) {
        return false;
    }
    let phrase = text
        .trim()
        .trim_end_matches([' ', '.', '!', '?', ',', '…', ':']);
    if re!(r#"^(?:yes|yeah|no|nei|ja|stop|stopp|cancel|avbryt|never mind|glem det)\b|[”»"]$"#)
        .is_match(phrase)
    {
        return false;
    }
    if dictation_intro(phrase) || navigation_intro(phrase) {
        return true;
    }
    let stripped = courtesy(phrase);
    let phrase = if stripped.is_empty() {
        phrase
    } else {
        stripped
    };
    if re!(r"^(?:i want to|i['’]d like to|jeg vil|jeg ønsker å)$",
        r"|(?:^| )(?:take a note|a note|note to self|et notat|notat til meg selv|list with|liste med|",
        r"what is|how much is|hva er|(?:and|then) (?:open|write|type)|(?:og|så) (?:åpne|skriv))$"
    ).is_match(phrase){return true;}
    if literal(phrase) || re!(r"^(?:press|click|trykk|klikk|point to|pek på)\b").is_match(phrase) {
        return false;
    }
    re!(
        r" (?:and|then|and then) (?:check|show me|look at)$| (?:og|så|deretter) (?:sjekk(?:e)?|vis(?:e)? meg|se på)$|",
        r"(?:^| )(?:to|for|and|the|a|an|my|with|then|from|by|of|og|til|deretter|med|etter|",
        r"times|plus|minus|divided by|multiplied by|ganger|pluss|delt på|calculate|regn ut)$"
    )
    .is_match(phrase)
}

fn literal(text: &str) -> bool {
    re!(
        r#"[“”"«»]|\b(?:messages?|dm|tell|say|saying|says|write|type|draft|compose|reply|note|send|dictate|paste|copy|jot|append|"#,
        r"skriv(?:e)?|si til|melding(?:en)?|beskjed|svar|notat|kopier|lim inn|dikter|send(?:e)?|fortsett med)\b"
    ).is_match(text)
}

fn courtesy(text: &str) -> &str {
    let prefix = re!(
        r"^(?:(?:(?:hey |hei )?glide|okay|ok|all right|alright|right|well|so|now|just|um+|uh+|h+m+|er+m|eh+|øh+|oh|",
        r"please|go ahead and|vennligst|nå|ok da|greit|and then|and now|and also|then|and|also|after that|og så|og deretter|deretter|og|så)[,.! ]+)*",
        r"(?:(?:can|could|would|will) you |(?:kan|kunne|vil) du |vær så snill (?:å )?|",
        r"i (?:want|need|wish|would like|have) (?:you )?to |i['’]d like (?:you )?to |i wanna |jeg vil |jeg ønsker å |jeg må )?",
        r"(?:(?:please|vennligst),? )?"
    );
    &text[prefix.find(text).map_or(0, |m| m.end())..]
}

fn lead(text: &str) -> &str {
    // Closed list of reasons from real speech. Never discard arbitrary text
    // before a comma, e.g. a condition, a person's name or an earlier step.
    if let Some(prefix)=re!(
        r"^(?:i (?:want|need|would like) to read (?:the )?(?:news|newspaper)|",
        r"i['’]d like to check something|i['’]m done here|i think i need some music|it['’]s time to relax|",
        r"let['’]s (?:look something up|get some work done)|jeg vil lese (?:nyhetene|nyheter|avisen|avisa)|",
        r"jeg er ferdig her|la oss søke etter noe)[,.;:!]+ *(?:(?:so|så|then) )?"
    ).find(text) {
        let rest=courtesy(&text[prefix.end()..]);
        if !re!(r"\b(?:it|that|this|them|those|these|there|one|den|det|dem|disse|dit|der)\b").is_match(rest)
            && re!(r"^(?:open|launch|go to|go back to|search|look up|google|switch to|check|find|åpne|gå til|gå tilbake til|søk|bytt til|sjekk|finn)\b|^(?:open|åpne)vg\.no\b").is_match(rest) {
            return rest;
        }
    }
    courtesy(text)
}

// Match the explicit destination before removing it from the submitted text.
// A named request must never become a message or fall through to another provider.
pub fn provider_question(text: &str, selected: &str) -> Result<Option<String>, String> {
    if !re!(r"\b(?:ask|spør(?:re)?)\b").is_match(text) {
        return Ok(None);
    }
    let request = lead(text.trim()).trim_end_matches(['.', '!', '?', ' ']);
    let Some(prefix) = re!(
        r"^(ask|spør(?:re)?) +(claude|chat ?gpt|gpt|codex|gemini|openai|openrouter|ollama|lm studio|the ai|the assistant|ai|assistenten)\b"
    ).captures(request) else {
        return Ok(None);
    };
    let provider = match prefix[2].to_ascii_lowercase().as_str() {
        "chatgpt" | "chat gpt" | "gpt" | "codex" => "ChatGPT",
        "claude" => "Claude",
        "gemini" => "Gemini",
        "openai" => "OpenAI",
        "openrouter" => "OpenRouter",
        "ollama" => "Ollama",
        "lm studio" => "LM Studio",
        _ => selected,
    };
    if provider.is_empty() {
        return Err("Choose a provider in Settings to ask a question.".into());
    }
    if provider != selected {
        return Err(format!(
            "Select {provider} in Settings first. Nothing was shared."
        ));
    }
    let rest = &request[prefix.get(0).unwrap().end()..];
    if plain(text, 600)
        && let Some(question) = explicit_question(rest, !prefix[1].eq_ignore_ascii_case("ask"))
    {
        return Ok(Some(question));
    }
    Err("Ask a single question without private details or actions.".into())
}

fn explicit_question(rest: &str, norwegian: bool) -> Option<String> {
    let question = re!(r"^(?: +(to tell me|to explain|about|om))?[, :]+(.+)$").captures(rest)?;
    let body = question[2].trim();
    if body.len()<4 || body.contains([';',':','!','?','@']) ||
        re!(
            r"\b(?:send|message|dm|call|reply|email|password|passord|secret|token|open|launch|switch|click|press|paste|write|delete|",
            r"pay|buy|install|record|then|sende|melding|ring|skriv|åpne|klikk|trykk|slett|betal|kjøp|deretter)\b"
        ).is_match(body) {return None;}
    let explain = if norwegian { "Forklar" } else { "Explain" };
    if re!(r"^(?:where is|where['’]s|hvor er)\b").is_match(body) {
        return Some(format!("{explain} {body}?"));
    }
    if re!(
        r"^(?:what|who|whose|which|when|where|why|how|is|are|does|do|can|explain|describe|",
        r"hva|hvem|hvilke[nrt]?|hvor|hvorfor|når|hvordan|er|kan|forklar|beskriv)\b"
    )
    .is_match(body)
    {
        return Some(format!("{body}?"));
    }
    question
        .get(1)
        .filter(|m| !m.as_str().eq_ignore_ascii_case("to tell me"))
        .map(|_| format!("{explain} {body}"))
}

// Match the envelope only. The existing note parser validates and consumes
// the unchanged body, including any commas and apparent command separators.
fn note_alias(text: &str) -> Option<String> {
    if let Some(parts)=re!(
        r"^(?:add|put|legg til|sett) (.+?) (?:to|on|in|på|i|til) (?:a|an|the|my|en|ei|min|mi) (?:new |ny )?",
        r"(shopping list|grocery list|to-?do list|packing list|handleliste|huskeliste|pakkeliste)(?: in notepad| i notisblokk)?[.!?]?$"
    ).captures(text) {
        if re!(r"^(?:me|him|her|us|them|meg|oss|henne|ham)$|\b(?:then|deretter|and then|og så)\b").is_match(&parts[1]) {return None;}
        let label=&parts[2];
        let words=&parts[1];
        let verb=if label.to_lowercase().ends_with("liste") {"Lag en"} else {"Make a"};
        // A quote within an item is part of its text, not another instruction.
        if words.contains('"') && !words.contains(['“','”','«','»']) {
            return Some(format!("{verb} {label}: “{words}”"));
        }
        return Some(format!("{verb} {label}: {words}"));
    }
    if let Some(parts)=re!(
        r"^(?:make a note of|add (?:a |one )?(?:quick )?note|noter(?: ned)?|skriv ned(?: et notat om)?)[ :,]+(.+)$"
    ).captures(text) {
        let body=&parts[1];
        if !re!(r"^(?:to|for|in|on|til|i|på|a message|en melding|an email|en e-post)\b").is_match(body){
            return Some(format!("Take a note: {body}"));
        }
    }
    None
}

fn calendar(text: &str) -> Option<String> {
    let m=re!(
        r"^(?:(?:show me |check )?(?:what(?:['’]s| is| do i have| have i got) (?:on|in) (?:my |the )?(?:schedule|calendar|agenda)|",
        r"what does my (?:day|schedule|calendar) look like|what (?:am i doing|do i have|have i got)|",
        r"do i have (?:anything|any (?:plans|meetings|appointments))|are there (?:any )?(?:meetings|appointments))|",
        r"(?:vis meg )?(?:har jeg (?:noe|noen (?:møter|avtaler))|hva (?:skal jeg|har jeg|står (?:i|på) kalenderen(?: min)?)))",
        r"(?: planned| scheduled)?(?: for)? (today|tomorrow|i dag|idag|i morgen|imorgen)$"
    ).captures(text)?;
    Some(
        match m[1].to_ascii_lowercase().as_str() {
            "tomorrow" => "Check my calendar for tomorrow",
            "today" => "Check my calendar for today",
            "i morgen" | "imorgen" => "Sjekk kalenderen min i morgen",
            _ => "Sjekk kalenderen min i dag",
        }
        .into(),
    )
}

fn alias(phrase: &str) -> Option<String> {
    // A misheard search field would otherwise be treated as an app name.
    // Keep the correction within a complete focus request.
    if re!(r"^(?:sett fokus på|fokuser(?: på)?) søkefølget$").is_match(phrase) {
        return Some("Sett fokus på søkefeltet".into());
    }
    if let Some(view) = calendar(phrase) {
        return Some(view);
    }
    if re!(r"^(?:show me|open|find|see|vis meg|åpne|finn) (?:my files|mine filer|filene mine)$")
        .is_match(phrase)
    {
        return Some("Open File Explorer".into());
    }
    if re!(r"^(?:(?:listen to|play|hear|put on) (?:some |a little )?music|(?:hør på|høre på|spill|spille|sett på) (?:litt )?musikk)$").is_match(phrase) {
        return Some("Open music player".into());
    }
    if let Some(m)=re!(
        r"^(?:(?:let['’]s |let me )?(?:see|check(?: out)?|look at|have a look at|take a look at|show me|read|visit|browse)",
        r"(?: what(?:['’]s| is) (?:going on|happening|new|up))?(?: at| on| over at)?|hop over to|se på|sjekk ut|ta meg til) ",
        r"([a-z0-9-]+(?:\.[a-z0-9-]+)*\.[a-z]{2,24})$"
    ).captures(phrase) {
        // Keep explicit web intent even if the Start catalog has a
        // same-named product (for example, “Visit paint.net”).
        return Some(format!("Visit {}",&m[1]));
    }
    if let Some(m)=re!(
        r"^(?:get back to|take me back to|back to|bring forward|hent frem|ta fram|tilbake til) (.+)$|",
        r"^(?:take|bring|put|get|pull|move|set) (.+?) (?:in to focus|back in focus|back into focus|up front|in front|on (?:my|the) screen)$"
    ).captures(phrase) {
        let name=m.get(1).or_else(||m.get(2))?.as_str();
        if !name.contains([',',';'])&&!re!(r"\b(?:and|then|og|deretter|tab|page|fane|siden|felt|field|control)\b").is_match(name){
            return Some(format!("Switch to {name}"));
        }
    }
    if let Some(m) = re!(
        r"^(?:click|press|tap|hit|select|choose)(?: on)? (?:the )?([\p{L}\p{N}][\p{L}\p{N} ]*) tab$"
    )
    .captures(phrase)
    {
        return Some(format!("Go to the {} tab", &m[1]));
    }
    None
}

pub fn normalize(text: &str) -> String {
    // Leave the common two-word launches on the planner's exact path.
    if let Some((verb, app)) = text.split_once(' ')
        && !app.contains(' ')
        && (verb.eq_ignore_ascii_case("open") || verb == "åpne" || verb == "Åpne")
    {
        return text.into();
    }
    if !plain(text, 600) {
        return text.into();
    }
    let request = lead(text.trim());
    if re!(r"^(?:(?:open|give me|i need) (?:something|somewhere|a place) to (?:write|type)(?: in| on)?|åpne noe å skrive i)[.!?]*$").is_match(request){
        return "Open Notepad".into();
    }
    if let Some(note) = note_alias(request) {
        return note;
    }
    if literal(text)||re!(
        r"(?:^|[ ,;])no\b|\b(?:not|never|don['’]?t|won['’]?t|unless|without|instead|except|if|but|or|ignore|",
        r"nei|ikke|ikkje|aldri|uten|hvis|dersom|eller|men|unntatt|ignorer)\b"
    ).is_match(text) {return text.into();}
    let phrase = request.trim_end_matches(['.', '!', '?', ' ']);
    let tail=re!(
        r"(?:,? (?:please|for me|real quick|quickly|right now|thanks|thank you|takk|for meg|er du snill))+$"
    ).find(phrase);
    let core = tail.map_or(phrase, |m| &phrase[..m.start()]);
    if let Some(value) = alias(core) {
        return value;
    }
    // The planner already validates every individual app, URL, tab count and
    // step. Normalize just the joiners it does not know, never a raw URL path.
    if re!(r"^(?:open|launch|start|visit|åpne|gå til|besøk) ").is_match(core)
        && !core.contains(['@', '/', '\\', ':', '?', '#', '&', '='])
    {
        let tail =
            re!(r" (?:in (?:their own|separate browser|different browser) tabs|i hver sin fane)$");
        let cleaned = tail.replace(core, " in separate tabs");
        let ordered = re!(r" (?:and after that|og etterpå) ").replace_all(&cleaned, " then ");
        let joined = re!(r" (?:og også|samt) ").replace_all(&ordered, " and ");
        if joined != core {
            return joined.into_owned();
        }
    }
    if re!(
        r"^(?:open|launch|go to|go back|switch|search|google|look up|find|bring|pull up|show|check|focus|scroll|zoom|",
        r"click|press|tap|hit|point|select|next tab|previous tab|new tab|refresh|reload|openvg\.no|",
        r"åpne|gå til|gå tilbake|bytt|søk|finn|vis|sjekk|klikk|trykk|rull|pek|neste fane|forrige fane|åpnevg\.no)\b"
    ).is_match(core) && (request!=text.trim()||tail.is_some()) {
        return core.into();
    }
    text.into()
}

// An unnamed news outlet is a choice, never an implicit browser launch.
// The caller presents these domains locally and opens only the selected one.
pub fn news(text: &str) -> Option<&'static [&'static str]> {
    if !plain(text, 120) {
        return None;
    }
    let stripped = courtesy(text.trim()).trim_end_matches(['.', '!', '?', ' ']);
    if re!(
        r"^(?:let me |let['’]s |time to )?(?:read|see|check|open|show me|show|get|catch up on|look at) ",
        r"(?:the |some |today['’]s |the latest )?(?:news|newspapers?|paper|headlines)$"
    ).is_match(stripped){
        Some(&["bbc.com","reuters.com","apnews.com"])
    }else if re!(
        r"^(?:la meg |la oss )?(?:lese|les|se|sjekk|åpne|vis meg|vis) ",
        r"(?:dagens |siste )?(?:nyheter|nyhetene|avis|avisa|avisen|overskriftene)$"
    ).is_match(stripped){
        Some(&["vg.no","nrk.no","aftenposten.no"])
    }else {None}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Step, parse};

    #[test]
    fn a_misheard_search_field_is_never_an_app_or_a_message_edit() {
        let phrase = normalize("Sett fokus på søkefølget.");
        assert!(parse(&phrase).is_none());
        assert!(crate::navigation::parse(&phrase).is_some());
        for text in [
            "Ikke sett fokus på søkefølget.",
            "Skriv til Ada: Sett fokus på søkefølget.",
            "Sett fokus på søkefølget og slett.",
            "Åpne søkefølget",
        ] {
            assert_eq!(normalize(text), text);
        }
    }

    #[test]
    fn asides_and_mid_sentence_pauses_are_distinct() {
        for phrase in [
            "Hmm, let me think.",
            "Um, okay.",
            "Hold on.",
            "Uh... well, let's see.",
            "La meg tenke.",
            "Vent litt.",
            "Thanks, that’s all.",
        ] {
            assert!(thinking(phrase), "{phrase}");
        }
        for phrase in [
            "Okay, open Outlook",
            "Stop",
            "Cancel",
            "Yes",
            "No",
            "Back",
            "Home",
            "Wait for the Save button",
            "Hmm, open vg.no",
            "Vent litt og åpne Word",
        ] {
            assert!(!thinking(phrase), "{phrase}");
        }
        for phrase in [
            "Open the",
            "Can you open…",
            "Search for",
            "I want to",
            "Go to.",
            "Switch to",
            "Åpne",
            "Søk etter",
            "Open Calculator and",
            "Open my email and check",
            "Åpne mailen min og så sjekk",
            "What is 250 minus",
            "Take a note,",
            "Make a shopping list with",
            "Lag en handleliste med",
        ] {
            assert!(incomplete(phrase), "{phrase}");
        }
        for phrase in [
            "Zoom in",
            "Log in",
            "What is the time",
            "Click Open",
            "Write “milk and”",
            "Send it",
            "Open Outlook",
            "Open my email and check my calendar for today",
            "Åpne innboksen min og så sjekk dagens kalender",
            "Write a note: open my email and check",
            "Open Notepad and write cheese",
            "Åpne Word",
            "Go to vg.no",
            "Yes I want to send",
        ] {
            assert!(!incomplete(phrase), "{phrase}");
        }
    }

    #[test]
    fn a_browser_request_never_becomes_an_installed_app_during_normalization() {
        use crate::workflow::{Action, compile};
        let apps = crate::catalog::synthetic_apps(&["Paint.NET"]);
        let prefs = crate::Prefs::from_settings(None);
        for request in [
            "Visit paint.net",
            "Please browse Paint.NET.",
            "Besøk paint.net",
            "Åpne paint punktum net i nettleseren",
            "Open https://paint.net",
        ] {
            assert!(
                matches!(compile(&normalize(request), &apps, &prefs).as_deref(),
                    Some([Action::Site(url)]) if url == "https://paint.net/"),
                "{request}"
            );
        }
        for request in ["Open paint.net", "Hent opp paint punktum net"] {
            assert!(
                matches!(compile(&normalize(request), &apps, &prefs).as_deref(),
                    Some([Action::App(app, None)]) if app.name == "Paint.NET"),
                "{request}"
            );
        }
    }

    #[test]
    fn natural_aliases_keep_routing_local() {
        for (spoken, canonical) in [
            ("And find my calendar.", "find my calendar"),
            (
                "Let's look something up, search Google for the weather in Oslo.",
                "search Google for the weather in Oslo",
            ),
            ("I want to read the news. Open nrk.no.", "Open nrk.no"),
            ("Jeg vil lese nyheter, åpne vg.no.", "åpne vg.no"),
            (
                "Let's see what's going on at github.com.",
                "Visit github.com",
            ),
            (
                "Show me what's on my schedule for tomorrow.",
                "Check my calendar for tomorrow",
            ),
            (
                "What does my day look like tomorrow?",
                "Check my calendar for tomorrow",
            ),
            (
                "Har jeg noen møter i morgen?",
                "Sjekk kalenderen min i morgen",
            ),
            ("Jeg vil høre på litt musikk.", "Open music player"),
            ("Give me a place to write.", "Open Notepad"),
            ("Hent frem Outlook-vinduet.", "Switch to Outlook-vinduet"),
        ] {
            assert_eq!(normalize(spoken), canonical, "{spoken}");
        }
        assert_eq!(news("Jeg vil lese avisen.").unwrap()[0], "vg.no");
        assert_eq!(
            news("Let's catch up on the headlines.").unwrap()[0],
            "bbc.com"
        );
        assert!(news("I want to read the news, open vg.no.").is_none());
    }

    #[test]
    fn explicit_provider_cannot_fall_back_to_another_connection() {
        for (request, name, expected) in [
            (
                "Ask Claude how tall Mount Everest is.",
                "Claude",
                "how tall Mount Everest is?",
            ),
            (
                "Spør ChatGPT hvem som skrev Hamlet.",
                "ChatGPT",
                "hvem som skrev Hamlet?",
            ),
            (
                "Kan du spørre Gemini om Saturn?",
                "Gemini",
                "Forklar Saturn",
            ),
            (
                "Could you ask Codex: what is Rust?",
                "ChatGPT",
                "what is Rust?",
            ),
            ("Ask OpenAI about Saturn.", "OpenAI", "Explain Saturn"),
        ] {
            assert_eq!(
                provider_question(request, name).unwrap().as_deref(),
                Some(expected)
            );
            for other in ["", "ChatGPT", "Claude", "OpenAI", "Local server"] {
                if other != name {
                    assert!(provider_question(request, other).is_err(), "{request}");
                }
            }
        }
        assert!(provider_question("Ask Claude to send a message", "Claude").is_err());
        assert_eq!(
            provider_question("Ask Alex if he can join", "Claude"),
            Ok(None)
        );
        assert_eq!(
            provider_question("Ask the AI what is Rust?", "Local server")
                .unwrap()
                .as_deref(),
            Some("what is Rust?")
        );
    }

    #[test]
    fn app_and_site_lists_still_use_the_full_planner() {
        assert_eq!(
            parse(&normalize("Åpne Notisblokk samt Paint.")),
            Some(vec![
                Step::Launch("notepad".into()),
                Step::Launch("Paint".into())
            ])
        );
        assert_eq!(
            parse(&normalize("Åpne vg.no og nrk.no i hver sin fane.")),
            Some(vec![
                Step::Website("https://vg.no/".into()),
                Step::Website("https://nrk.no/".into())
            ])
        );
        for unsafe_text in [
            "Open three tabs with vg.no and nrk.no",
            "Open Notepad and after that delete everything",
            "Åpne Spotify og slett alt",
        ] {
            assert!(parse(&normalize(unsafe_text)).is_none(), "{unsafe_text}");
        }
    }

    #[test]
    fn added_items_and_note_bodies_remain_literal() {
        for (spoken, expected) in [
            (
                "Add milk, eggs and bread to a shopping list in Notepad.",
                "Shopping list: milk, eggs and bread",
            ),
            (
                "Legg til melk, egg og brød på en handleliste.",
                "Handleliste: melk, egg og brød",
            ),
            (
                "Add milk and \"oat\" cookies to my shopping list",
                "Shopping list: milk and \"oat\" cookies",
            ),
            ("Make a note of Call  Kari, please.", "Call  Kari, please."),
        ] {
            assert_eq!(
                parse(&normalize(spoken)),
                Some(vec![
                    Step::Launch("notepad".into()),
                    Step::Note(expected.into())
                ]),
                "{spoken}"
            );
        }
        for spoken in [
            "Tell Kari I will be late for me please.",
            "Message Kari saying open vg.no, please",
            "Okay, write how are you",
            "Open notepad and type okay now open vg.no for me",
            "Skriv til Johan på Teams: «Hei, hvordan går det?»",
            "Write a note to Kari",
            "I want to read the news, open it",
            "Don't open the browser, open Spotify",
            "Ask Claude to open Spotify",
            "Ask Claude what to send Johan",
            "Open Word\nOpen Paint",
            "next tab",
            "Go back to the previous page.",
            "openai.com",
        ] {
            assert_eq!(normalize(spoken), spoken, "{spoken}");
        }
    }
}
