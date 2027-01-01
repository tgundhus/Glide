use super::{Step::*, parse};

#[test]
fn only_recognized_navigation_buttons_can_skip_a_preview() {
    for text in [
        "Click Refund",
        "Click Place Bid",
        "Click Withdraw",
        "Klikk på Legg inn bud",
        "Klikk på Refunder",
        "Click Unblock",
        "Click Finalize transfer",
        "Press Redeem",
        "Click Custom action",
        "Click Search and delete",
        "Press Send_now",
    ] {
        assert!(parse(text).is_none(), "{text}");
        assert!(
            parse(&format!("Open Notepad then {text}")).is_none(),
            "{text}"
        );
        if !text.contains(" and ") {
            assert!(crate::navigation::parse(text).is_some(), "{text}");
        }
    }
    for name in ["Help", "Search", "Settings", "Nedlastinger", "Prosjektsøk"] {
        assert!(super::direct_press(name), "{name}");
        assert!(
            matches!(parse(&format!("Click {name}")).as_deref(), Some([Click(_)])),
            "{name}"
        );
    }
}

#[test]
fn the_dated_view_satisfies_a_repeated_calendar_destination() {
    for text in [
        "Open my calendar and show me today's meetings.",
        "Åpne kalenderen og vis meg dagens avtaler",
    ] {
        assert_eq!(parse(text), Some(vec![Calendar { today: true }]), "{text}");
    }
    assert_eq!(
        parse("Open my inbox and show me today's meetings."),
        Some(vec![Mail, Calendar { today: true }])
    );
}

#[test]
fn inbox_calendar_and_day_need_only_two_verified_views() {
    for text in [
        "Open my email, open my calendar and show me today's meetings",
        "Åpne innboksen, åpne kalenderen og vis meg dagens avtaler",
    ] {
        assert_eq!(
            parse(text),
            Some(vec![Mail, Calendar { today: true }]),
            "{text}"
        );
    }
    assert_eq!(
        parse("Open my calendar and tell me what appointments I have today"),
        Some(vec![Calendar { today: true }])
    );
    assert_eq!(
        parse("Check my calendar today and then open my calendar"),
        Some(vec![Calendar { today: true }, Calendar { today: false }])
    );
    assert!(parse("Open my email, open my calendar and invite everyone").is_none());
}

#[test]
fn browser_pairs_and_spoken_inbox_require_the_entire_command() {
    for text in [
        "neste fane og zoom inn",
        "neste fanne og zoom inn",
        "next tab and then zoom in",
        "neste fane, og så zoom inn",
    ] {
        assert_eq!(
            super::direct_plan(text),
            Some(vec![Browser("next_tab".into()), Browser("zoom_in".into())]),
            "{text}"
        );
    }
    for text in [
        "neste fane og send",
        "ikke neste fanne og zoom inn",
        "neste fanne og send",
        "next tab and zoom in and click",
        "åpne posten min",
        "åpne posten min og send",
        "ikke åpne posten min og sjekk kalenderen min i dag",
    ] {
        assert!(super::direct_plan(text).is_none(), "{text}");
    }
    for text in [
        "Sett fokus på søkefeltet",
        "Fokuser på søkeboksen",
        "Focus the product search field",
    ] {
        assert!(
            parse(text).is_none(),
            "app plan shadowed control request {text}"
        );
        assert!(crate::navigation::parse(text).is_some(), "{text}");
    }
}

#[test]
fn mail_and_calendar_are_scoped_to_complete_requests() {
    for text in [
        "Open my email and check my calendar for today.",
        "Could you open my e-mail, then check my schedule today?",
        "I want to see my email, then check my calendar for today",
        "Open my email inbox, then tell me what meetings I have today.",
        "Open my mail and show me what’s on today’s agenda",
        "Open my mailbox and see if I have any appointments today",
        "Open my inbox and after that tell me if I have meetings on my calendar today",
        "Åpne e-posten min og sjekk kalenderen min i dag",
        "Åpne Inboxen og sjekk kalenderen min i dag.",
        "Åpne posten min og sjekk kalenderen min i dag.",
        "Åpne posten og vis meg dagens kalender.",
        "Kan du åpne innboksen min og så vise meg dagens kalender?",
        "Gå inn på e-postinnboksen min og sjekk hva som står på kalenderen min i dag",
        "Kan du åpne opp mailen min og vise meg hvilke møter jeg har i dag?",
        "Jeg vil se e-posten min og sjekke om jeg har noen avtaler i dag",
        "Gå til innboksen og etterpå se om jeg har møter i kalenderen min i dag",
    ] {
        assert_eq!(
            parse(text),
            Some(vec![Mail, Calendar { today: true }]),
            "{text}"
        );
    }
    for text in [
        "Open my mail",
        "Pull up my inbox, please.",
        "I need to check my mail",
        "Vis meg eposten min",
        "Åpne innboksa mi",
        "Åpne Inboxen min.",
        "Vis postkassa mi",
    ] {
        assert_eq!(parse(text), Some(vec![Mail]), "{text}");
    }
    for text in [
        "Go to calendar",
        "Åpne kalenderen min",
        "What's on my calendar?",
        "I want to see my calendar",
    ] {
        assert_eq!(parse(text), Some(vec![Calendar { today: false }]), "{text}");
    }
    for text in [
        "Do I have any meetings today?",
        "Hva har jeg i kalenderen i dag?",
        "Check my calendar for today",
        "What do I have planned for today?",
        "Tell me what's on my calendar today.",
        "Hvilke avtaler har jeg i dag?",
        "Vis meg hva jeg har på planen i dag",
    ] {
        assert_eq!(parse(text), Some(vec![Calendar { today: true }]), "{text}");
    }
    for text in [
        "Open Outlook and check my calendar",
        "Go to calendar in Teams",
        "Open Teams and go to calendar",
        "Open my calendar tomorrow",
        "Sjekk kalenderen min i morgen",
        "Open Gmail and check my calendar in Outlook",
        "Open my work e-mail",
        "Open my mail and check Peter's calendar",
        "Open my inbox for user@example.org",
        "If I have any meetings today, open my email",
        "Open my email and tell Alex what meetings I have today",
        "Open my email and tell me what's on my calendar today and click Send",
        "Open my email and show me what’s on my colleague’s agenda today",
        "Open my email and check my work calendar for today",
        "Open my mail and open my work schedule",
        "Åpne e-posten min og sjekk om jeg har noen møter i morgen",
        "Ikke åpne mailen min og sjekk kalenderen min i dag",
        "Åpne innboksen og sjekk hva som står på kalenderen til Ola i dag",
        "Open my email then click Archive",
        "Åpne innboksen og klikk Videresend",
        "Åpne Inboxen og les den siste meldingen.",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}

#[test]
fn common_mail_workflows_take_the_whole_local_path() {
    let today = Calendar { today: true };
    for phrase in [
        "Open my email and check my calendar for today",
        "Can you open my inbox, then tell me what my day looks like?",
        "Bring up my inbox and today's appointments",
        "Go to my e mail and tell me what’s on my agenda today",
        "Open my mail. What have I got on today?",
        "Open my email then my schedule for today",
        "Show me my inbox and check what's on my calendar today",
        "Åpne mailen min og sjekk kalenderen for i dag",
        "Kan du åpne e-posten min og så vise meg dagens avtaler?",
        "Vil du åpne e posten min og vise meg kalenderen min i dag?",
        "Gå inn på innboksen min og se hvordan dagen min ser ut",
        "Hent opp eposten min, deretter kalenderen min i dag",
    ] {
        let expected = Some(vec![Mail, today.clone()]);
        let exact = phrase.trim_end_matches(['?', '.']).to_lowercase();
        assert_eq!(super::quick_views(&exact), expected, "{phrase}");
        assert_eq!(
            super::parse_with_catalog(phrase, |_| panic!("unexpected app lookup")),
            expected,
            "{phrase}"
        );
    }
    for phrase in [
        "What does my day look like?",
        "How’s my day looking?",
        "What's my agenda for today?",
        "What have I got on today?",
        "Hvordan ser dagen min ut?",
        "Hva står på programmet i dag?",
        "Har jeg noe på agendaen i dag?",
        "Vis meg hvordan dagen min ser ut",
    ] {
        assert_eq!(parse(phrase), Some(vec![today.clone()]), "{phrase}");
    }
    for phrase in [
        "Read my email",
        "Open my inbox and read my latest message",
        "Open my inbox and show me unread messages",
        "Open my inbox then tell me what Alex wrote",
        "Åpne eposten min og vis meg siste melding",
        "Åpne eposten for Ola og sjekk kalenderen min",
        "Show me what my day looks like tomorrow",
        "What does my colleague's day look like?",
        "If my day looks clear open my inbox",
        "Can you not open my inbox and calendar?",
        "Åpne innboksen og slett alle e-poster",
        "Open my email and check my calendar today and forward it",
    ] {
        assert_eq!(parse(phrase), None, "{phrase}");
    }
}

#[test]
fn quick_routes_preserve_the_exact_browser_destination() {
    for phrase in ["Open VG.no in my browser", "Åpne VG.no i nettleseren"] {
        assert_eq!(parse(phrase), Some(vec![Website("https://vg.no/".into())]));
    }
    assert_eq!(
        parse("Open example.org/SomePath in my browser"),
        Some(vec![Website("https://example.org/SomePath".into())])
    );
    assert_eq!(
        parse("Next tab then zoom in"),
        Some(vec![Browser("next_tab".into()), Browser("zoom_in".into())])
    );
}

#[test]
fn quick_commands_never_consume_a_partial_workflow() {
    assert_eq!(super::quick("neste fane"), Some(Browser("next_tab".into())));
    assert_eq!(
        super::quick("open calculator"),
        Some(Launch("calculator".into()))
    );
    for phrase in [
        "open calculator then",
        "next tab then click send",
        "don't open calculator",
        "open my inbox",
    ] {
        assert_eq!(super::quick(phrase), None);
    }
    for phrase in [
        "Open Calculator then Notepad",
        "Åpne kalkulator og så notisblokk",
    ] {
        assert_eq!(
            parse(phrase),
            Some(vec![Launch("calculator".into()), Launch("notepad".into())])
        );
    }
    assert_eq!(
        parse("Open vg.no then nrk.no"),
        Some(vec![
            Website("https://vg.no/".into()),
            Website("https://nrk.no/".into())
        ])
    );
    assert!(parse("Open Calculator then something else").is_none());
}

#[test]
fn bilingual_common_actions_and_windows() {
    for (text, step) in [
        ("Open the calculator", Launch("calculator".into())),
        (
            "Could you please open up the calculator for me?",
            Launch("calculator".into()),
        ),
        (
            "Vennligst åpne Filutforskeren",
            Launch("file explorer".into()),
        ),
        (
            "Okay so, um, open Spotify for me please.",
            Launch("Spotify".into()),
        ),
        ("Jeg vil åpne Notisblokk", Launch("notepad".into())),
        (
            "Could you bring Outlook back up for me?",
            Focus("Outlook".into()),
        ),
        ("Bring the Edge window into focus", Focus("Edge".into())),
        ("Gå tilbake til Outlook", Focus("Outlook".into())),
        ("Go back to the previous page", Browser("back".into())),
        ("Kan du gå til neste fane?", Browser("next_tab".into())),
        ("Gå til forrige fanen.", Browser("previous_tab".into())),
        ("Gå til neste fanen.", Browser("next_tab".into())),
        (
            "Alright, zoom in a little, please.",
            Browser("zoom_in".into()),
        ),
        ("Click on the Downloads button", Click("Downloads".into())),
        ("Klikk Sport-lenken", Click("Sport".into())),
        ("Hvor er Innstillinger?", Point("Innstillinger".into())),
        ("Show me the Share button.", Point("Share".into())),
        ("Point to Messages", Point("Messages".into())),
        ("Show me the Messages button", Point("Messages".into())),
    ] {
        assert_eq!(parse(text), Some(vec![step]), "{text}");
    }
}

#[test]
fn no_six_step_limit_or_partial_plans() {
    assert_eq!(
        parse("Open Calculator, Notepad and Paint"),
        Some(vec![
            Launch("calculator".into()),
            Launch("notepad".into()),
            Launch("Paint".into())
        ])
    );
    assert_eq!(
        parse("Åpne Kalkulator og Notisblokk"),
        Some(vec![Launch("calculator".into()), Launch("notepad".into())])
    );
    assert_eq!(
        parse("Next tab then previous tab then next tab then previous tab then next tab then previous tab then zoom in").unwrap().len(), 7
    );
    for text in [
        "Open Calculator then",
        "Åpne Spotify eller Notisblokk",
        "Open Calculator and delete all my mail",
        "Open Calculator then something else",
        "Open Notepad then click Save",
        "Open Teams and send a message to Johan",
        "Kan du sende en melding til Sondre og spørre om han har noen planer for jul?",
        "Don't open Calculator",
        "Open Gmail, but not Chrome",
        "Open Calculator and why is the sky blue?",
        "What happens if I open Calculator?",
        "Press the Subscribe button",
        "Click it",
        "Trykk på OK",
        "Click Send",
        "Press Log out",
        "Click Delete",
        "Click Next then pay",
        "Open calc\u{202e}",
        "Open Calculator\nopen Notepad",
        "Write a note to Kari",
        "Skriv til Johan på Teams: «Hei, hvordan går det?»",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}

#[test]
fn dictation_stays_one_literal_line() {
    for (text, expected) in [
        (
            "Open Notepad then type “Open Teams, then click Send”",
            "Open Teams, then click Send",
        ),
        (
            "Skriv i Notisblokk «Åpne kalkulator og lukk den.»",
            "Åpne kalkulator og lukk den.",
        ),
        ("Open Notepad and write hello there!", "hello there!"),
        ("Write a note: Call  Kari, please.", "Call  Kari, please."),
        (
            "Lag en handleliste med melk, egg og brød",
            "Handleliste: melk, egg og brød",
        ),
        (
            "Make a shopping list with milk, eggs and bread",
            "Shopping list: milk, eggs and bread",
        ),
    ] {
        assert_eq!(
            parse(text),
            Some(vec![Launch("notepad".into()), Note(expected.into())]),
            "{text}"
        );
    }
    for text in [
        "Open Notepad and write “hello” then open Calculator",
        "Open Notepad and type hello and then click Send",
        "Open Notepad then type in Teams",
        "Write in Notepad “unfinished",
        "Type in Notepad «»",
        "Open Notepad and write a message to Kari",
        "Open Notepad and type hello\nenter",
        &format!("Skriv i Notisblokk {}", "😀".repeat(201)),
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}

#[test]
fn dictated_dotted_products_obey_the_same_app_scope_as_typed_names() {
    for phrase in [
        "Launch Battle dot net",
        "Start Battle punktum net",
        "Fire up Battle.net",
        "Open Battle dot net app",
        "Åpne Battle punktum net-appen",
    ] {
        assert_eq!(
            super::parse_with_catalog(phrase, |_| panic!("explicit app request")),
            Some(vec![Launch("Battle.net".into())]),
            "{phrase}"
        );
    }
    for phrase in [
        "Open paint dot net",
        "Bring up paint.net",
        "Pull up paint dot net",
        "Hent opp paint.net",
        "Åpne paint punktum net.",
    ] {
        let present = super::parse_with_catalog(phrase, |name| name == "paint.net");
        assert_eq!(present, Some(vec![Launch("paint.net".into())]), "{phrase}");
        assert_eq!(
            parse(phrase),
            Some(vec![Website("https://paint.net/".into())]),
            "{phrase}"
        );
    }
    for phrase in [
        "Visit paint dot net",
        "Open paint dot net in my browser",
        "Åpne paint punktum net i nettleseren",
        "Open https://paint.net",
    ] {
        assert_eq!(
            super::parse_with_catalog(phrase, |_| panic!("explicit web request")),
            Some(vec![Website("https://paint.net/".into())]),
            "{phrase}"
        );
    }
}

#[test]
fn focus_requires_an_indexed_dotted_product_and_never_opens_a_site() {
    for phrase in [
        "Switch to Battle.net",
        "Focus Battle dot net app",
        "Bring the Battle.net window into focus",
        "Bytt til Battle.net-appen",
        "Sett Battle punktum net i fokus",
    ] {
        assert_eq!(
            super::parse_with_catalog(phrase, |name| name == "Battle.net"),
            Some(vec![Focus("Battle.net".into())]),
            "{phrase}"
        );
        assert_eq!(parse(phrase), None, "{phrase}");
    }
    let workflow = "Open Calculator then switch to paint.net";
    assert_eq!(
        super::parse_with_catalog(workflow, |name| name == "paint.net"),
        Some(vec![Launch("calculator".into()), Focus("paint.net".into())])
    );
    assert_eq!(parse(workflow), None);
    for phrase in [
        "Focus https://paint.net",
        "Bytt til paint.net/fil",
        "Switch to paint.net in my browser",
        "Focus paint.net then send a message",
    ] {
        assert_eq!(
            super::parse_with_catalog(phrase, |_| true),
            None,
            "{phrase}"
        );
    }
}

#[test]
fn norwegian_app_descriptions_require_a_separator() {
    for label in ["Lappen", "Happen", "Butikkvinduet", "Treningsprogrammet"] {
        assert_eq!(
            parse(&format!("Åpne {label}")),
            Some(vec![Launch(label.into())])
        );
        assert_eq!(
            parse(&format!("Bytt til {label}")),
            Some(vec![Focus(label.into())])
        );
    }
    for phrase in ["Åpne Lappen-appen", "Åpne Lappen appen", "Open Lappen app"] {
        assert_eq!(parse(phrase), Some(vec![Launch("Lappen".into())]));
    }
    assert_eq!(
        parse("Bytt til Edge-vinduet"),
        Some(vec![Focus("Edge".into())])
    );
    assert_eq!(parse("Åpne Teamsappen"), Some(vec![Launch("Teams".into())]));
    assert_eq!(
        parse("Bytt til Edgevinduet"),
        Some(vec![Focus("Edge".into())])
    );
    assert_eq!(
        super::parse_with_catalog("Åpne Teamsappen", |label| label == "Teamsappen"),
        Some(vec![Launch("Teamsappen".into())])
    );
}

#[test]
fn websites_retain_path_case_and_validate_the_authority() {
    for text in [
        "open vg.no in my browser",
        "I want to read the news, open vg.no.",
        "Kan du åpne vg punktum no i nettleseren min?",
        "go to HTTPS://VG.NO:443",
    ] {
        assert_eq!(
            parse(text),
            Some(vec![Website("https://vg.no/".into())]),
            "{text}"
        );
    }
    assert_eq!(
        parse("Open http://example.org/SomePath?Part=ABC"),
        Some(vec![Website("http://example.org/SomePath?Part=ABC".into())])
    );
    assert_eq!(
        parse("Open vg.no, nrk.no and bbc.com in separate tabs."),
        Some(vec![
            Website("https://vg.no/".into()),
            Website("https://nrk.no/".into()),
            Website("https://bbc.com/".into())
        ])
    );
    for value in [
        "https://a.localhost/",
        "https://localhost/",
        "https://example.org:9000",
        "ftp://site.org",
        "site.org@x.org",
        "http://127.0.0.1/",
        "site.org/%0a",
        "site.org/%",
        "site.org/\\path",
        "file:///C:/Program.exe",
        "https://-test.org",
    ] {
        assert_eq!(parse(&format!("Open {value}")), None, "{value}");
    }
}

#[test]
fn named_search_is_exclusively_an_explicit_nonprivate_website_request() {
    assert_eq!(
        parse("Søk på Google etter oppskrift på vafler."),
        Some(vec![Website(
            "https://www.google.com/search?q=oppskrift%20p%C3%A5%20vafler".into()
        )])
    );
    assert_eq!(
        parse("Search YouTube for lo-fi music, please."),
        Some(vec![Website(
            "https://www.youtube.com/results?search_query=lo-fi%20music".into()
        )])
    );
    assert_eq!(
        parse("Search Bing for C++ & Rust"),
        Some(vec![Website(
            "https://www.bing.com/search?q=C%2B%2B%20%26%20Rust".into()
        )])
    );
    for text in [
        "Search for cats",
        "Søk etter Oslo",
        "Search Google for my last chat",
        "Search Google for my password",
        "Search Google for people@example.org",
        "Search Google for dogs and click Send",
        "Open Edge then search Bing for 12345678",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}

#[test]
fn site_lists_require_a_matching_count() {
    assert_eq!(
        parse("Open three tabs with vg.no, nrk.no and e24.no."),
        Some(vec![
            Website("https://vg.no/".into()),
            Website("https://nrk.no/".into()),
            Website("https://e24.no/".into())
        ])
    );
    assert_eq!(
        parse("Åpne to nye faner med vg.no og nrk.no."),
        Some(vec![
            Website("https://vg.no/".into()),
            Website("https://nrk.no/".into())
        ])
    );
    assert_eq!(
        parse("I want to read the news, openvg.no."),
        Some(vec![Website("https://vg.no/".into())])
    );
    for text in [
        "Open 3 tabs with vg.no and bbc.com.",
        "Åpne to faner med vg.no og klikk Send",
        "openai.com",
        "openrouter.ai",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}

#[test]
fn local_arithmetic_does_not_claim_calculator_was_used() {
    for (text, value) in [
        ("Hva er 12 ganger 8?", "12 × 8 = 96"),
        ("What is 15 percent of 200?", "200 × 0.15 = 30"),
        ("Hva er en delt på tre?", "1 ÷ 3 = 0.3333333333"),
        ("What is 0.1 plus 0.2?", "0.1 + 0.2 = 0.3"),
        ("Hva er 2,1 minus 3,1?", "2.1 − 3.1 = -1"),
    ] {
        assert_eq!(parse(text), Some(vec![Answer(value.into())]), "{text}");
    }
    for text in [
        "Calculate 1 + 2",
        "4 / 3",
        "2 - 0",
        "What is 1 divided by 0?",
        "How much is 5 times 2 plus 1?",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}
