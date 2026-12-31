use super::*;

fn target() -> Target {
    Target {
        window: 41,
        pid: 72,
        process: "ms-teams".into(),
    }
}

#[test]
fn a_misheard_active_app_can_only_offer_a_draft_for_review() {
    for (text, process, expected) in [
        (
            "Skriv en melding til Kari Nilsen på Tiams «Passer det på torsdag?»",
            "ms-teams",
            "Skriv en melding til Kari Nilsen på Teams «Passer det på torsdag?»",
        ),
        (
            "Skriv en melding til Åse Lindvik på T-Ams. Kommer du i kveld?",
            "ms-teams",
            "Skriv en melding til Åse Lindvik på Teams. Kommer du i kveld?",
        ),
        (
            "Write to Robin on Mattermos: Hi, can we meet on Teans?",
            "mattermost",
            "Write to Robin on Mattermost: Hi, can we meet on Teans?",
        ),
    ] {
        assert!(intent::parse(text).is_err());
        assert_eq!(review_spoken_app(text, process).as_deref(), Some(expected));
        assert!(!intent::parse(expected).unwrap().send);
        assert!(review_spoken_app(text, "slack").is_none());
    }
    for text in [
        "Send til Åse Lindvik på T-Ams: Hei",
        "Send til Åse Lindvik på T-hams: Hei",
        "Send til Emil Solvik på T-Oms: Kommer du inn?",
        "Skriv til Emil Solvik på Toms: Hei",
        "Send a message to Alex on T hams: Hi",
        "Do not write to Alex on T hams: Hi",
        "Write to Alex and Bob on T-eams: Hi",
        "Write to Alex on T-eams: My password is private",
        "Write to Alex on T-eams and ask if he is free",
        "Write to Alex on Slack via T-eams: Hi",
        "Write to Alex on T-eams via Slack: Hi",
        "Write to Alex on T-hams: «Hi» and send",
        "Write to Alex on T-hams: /quit",
        "Write to Alex on Homes: Hi",
        "Write to Johan on Teams: Hi",
        "Write to Johan: Are you on Teans?",
        "Write to Johan on Slack: Hi",
        "Write to Johan on Teans: «Hi",
        "Tell Johan on Teans to do it",
    ] {
        assert!(review_spoken_app(text, "ms-teams").is_none(), "{text}");
    }
}

#[test]
fn spoken_product_repairs_are_bound_to_the_active_app_and_leave_literal_text_intact() {
    for (text, app, process, expected, person, body) in [
        (
            "Skriv til Emil Solvik på T-Oms «Kommer du inn?»",
            Channel::Teams,
            "ms-teams",
            "Skriv til Emil Solvik på Teams «Kommer du inn?»",
            "Emil Solvik",
            "Kommer du inn?",
        ),
        (
            "Skriv en melding til Åse Lindvik på T-hams «Kommer du i kveld?»",
            Channel::Teams,
            "ms-teams",
            "Skriv en melding til Åse Lindvik på Teams «Kommer du i kveld?»",
            "Åse Lindvik",
            "Kommer du i kveld?",
        ),
        (
            "Skriv til Åse Lindvik på Microsoft T hams: «Møtes vi  i T-hams?»",
            Channel::Teams,
            "ms-teams",
            "Skriv til Åse Lindvik på Microsoft Teams: «Møtes vi  i T-hams?»",
            "Åse Lindvik",
            "Møtes vi  i T-hams?",
        ),
        (
            "Please write to Zoë Marlen on T‑eams: “Can you meet on T‑eams?”",
            Channel::Teams,
            "ms-teams",
            "Please write to Zoë Marlen on Teams: “Can you meet on T‑eams?”",
            "Zoë Marlen",
            "Can you meet on T‑eams?",
        ),
        (
            "Kan du lage et utkast til en melding til Åse på T - hams: Hei!",
            Channel::Teams,
            "ms-teams",
            "Kan du lage et utkast til en melding til Åse på Teams: Hei!",
            "Åse",
            "Hei!",
        ),
        (
            "Prepare a draft message to Anne-Marie on Matter-most: Hi!",
            Channel::Mattermost,
            "mattermost",
            "Prepare a draft message to Anne-Marie on Mattermost: Hi!",
            "Anne-Marie",
            "Hi!",
        ),
    ] {
        assert!(matches(text), "{text}");
        assert!(intent::parse(text).is_err(), "{text}");
        assert_eq!(
            review_spoken_app(text, process).as_deref(),
            Some(expected),
            "{text}"
        );
        let req = intent::parse(expected).unwrap();
        assert_eq!(req.app, Some(app));
        assert_eq!(req.recipient, person);
        assert_eq!(req.body.as_deref(), Some(body));
        assert!(!req.send);
        for other in ["", "ms-teams", "slack", "mattermost", "battle.net"] {
            if other != process {
                assert!(
                    review_spoken_app(text, other).is_none(),
                    "{text} in {other}"
                );
            }
        }
    }
}

#[test]
fn a_mail_request_inside_a_draft_is_literal_text() {
    let text = "Open Teams and write to Alex: «Open Gmail and read my latest message.»";
    assert!(matches(text));
    let req = intent::parse(text).unwrap();
    assert_eq!(req.app, Some(Channel::Teams));
    assert_eq!(
        req.body.as_deref(),
        Some("Open Gmail and read my latest message.")
    );
    assert!(!req.send);
}

#[test]
fn explicit_drafts_with_a_chat_recipient_never_authorize_a_send() {
    for text in [
        "Lag et utkast til en melding til Åse på Teams: «Hei!»",
        "Skriv en kladd til en Teams-melding til Åse: «Hei!»",
        "Could you prepare a draft message to Åse on Teams: «Hei!»",
        "Write a draft of a Teams message to Åse: «Hei!»",
    ] {
        assert!(matches(text) && intent::addressed(text), "{text}");
        let req = intent::parse(text).unwrap();
        assert_eq!(req.app, Some(Channel::Teams));
        assert_eq!(req.recipient, "Åse");
        assert_eq!(req.body.as_deref(), Some("Hei!"));
        assert!(!req.send);
    }
    for text in [
        "Lag et utkast til en e-post til Åse på Teams: Hei!",
        "Prepare a draft of an email to Alex on Teams: Hi",
        "Write a draft message to Alex and Jo on Teams: Hi",
        "Do not prepare a draft message to Alex on Teams: Hi",
        "Prepare a draft message to Alex on Teams: “Hi” and send",
    ] {
        assert!(intent::parse(text).is_err(), "{text}");
    }
}

#[test]
fn bilingual_literal_request_keeps_the_original_words() {
    for (text, recipient, body, send, app) in [
        (
            "Write a message to Lars Christian, one of the people in Mattermost, and say, “What are you up to?”",
            "Lars Christian",
            "What are you up to?",
            false,
            Some(Channel::Mattermost),
        ),
        (
            "Open Mattermost, then find Lars Christian, send a message saying “Are you free?”",
            "Lars Christian",
            "Are you free?",
            true,
            Some(Channel::Mattermost),
        ),
        (
            "Skriv en melding til Håkon Østby, en av personene i Mattermost, og si: «Hva driver du med?»",
            "Håkon Østby",
            "Hva driver du med?",
            false,
            Some(Channel::Mattermost),
        ),
        (
            "Skriv til Johan på Teams: «Hei, hvordan går det?»",
            "Johan",
            "Hei, hvordan går det?",
            false,
            Some(Channel::Teams),
        ),
        (
            "Åpne Teams, send en melding til Johan - kommer du inn?",
            "Johan",
            "kommer du inn?",
            true,
            Some(Channel::Teams),
        ),
        (
            "åpne teams send en melding til johan kommer du inn?",
            "johan",
            "kommer du inn?",
            true,
            Some(Channel::Teams),
        ),
        (
            "Åpne Microsoft Teams og send melding til Johan Moen – kommer du inn?",
            "Johan Moen",
            "kommer du inn?",
            true,
            Some(Channel::Teams),
        ),
        (
            "Skriv til Ole-Johan på Teams: Hei  der!",
            "Ole-Johan",
            "Hei  der!",
            false,
            Some(Channel::Teams),
        ),
        (
            "Please send a direct message on Teams to Anne-Marie O’Neill saying “Can you come in?”",
            "Anne-Marie O’Neill",
            "Can you come in?",
            true,
            Some(Channel::Teams),
        ),
        (
            "Send Johan a message in Teams: Hi!",
            "Johan",
            "Hi!",
            true,
            Some(Channel::Teams),
        ),
        (
            "Please write a message to Lars Christian and say what are you up to?",
            "Lars Christian",
            "what are you up to?",
            false,
            None,
        ),
        (
            "Send to @example in Mattermost: Hello!",
            "@example",
            "Hello!",
            true,
            Some(Channel::Mattermost),
        ),
        (
            "In Teams, message Johan: Click Send and then open Notepad",
            "Johan",
            "Click Send and then open Notepad",
            false,
            Some(Channel::Teams),
        ),
        (
            "Send en melding til Åse på Battle.net: Hei!",
            "Åse",
            "Hei!",
            true,
            Some(Channel::Battle),
        ),
        (
            "Skriv til Anne-Marie på Discord: «Hei, hvordan går det?»",
            "Anne-Marie",
            "Hei, hvordan går det?",
            false,
            Some(Channel::Other),
        ),
    ] {
        assert!(matches(text), "{text}");
        let req = intent::parse(text).unwrap_or_else(|err| panic!("{text} {err}"));
        assert_eq!(req.recipient, recipient, "{text}");
        assert_eq!(req.body.as_deref(), Some(body), "{text}");
        assert_eq!(req.send, send, "{text}");
        assert_eq!(req.app, app, "{text}");
    }
    let req = intent::parse("Open the chat with Johan in Teams").unwrap();
    assert!(req.body.is_none() && !req.send && req.app == Some(Channel::Teams));
}

#[test]
fn spoken_addressing_preserves_destination_and_the_literal_body() {
    for (text, who, body, send, app) in [
        (
            "Glide, kan du være så snill å sende en Teams-melding til Johan Moen: «Kommer du inn?»",
            "Johan Moen",
            "Kommer du inn?",
            true,
            Channel::Teams,
        ),
        (
            "Okay, Glide, could you please write Lars Christian a message on Mattermost saying “What are you up to?”",
            "Lars Christian",
            "What are you up to?",
            false,
            Channel::Mattermost,
        ),
        (
            "I have Mattermost open. Write a message to Lars Christian and say, “What are you up to?”",
            "Lars Christian",
            "What are you up to?",
            false,
            Channel::Mattermost,
        ),
        (
            "Jeg har Mattermost åpent, skriv Lars Christian en melding: «Hei,  har du tid?»",
            "Lars Christian",
            "Hei,  har du tid?",
            false,
            Channel::Mattermost,
        ),
        (
            "Har du mulighet til å sende Johan Moen på Teams en melding: «Klokka 14:30?»",
            "Johan Moen",
            "Klokka 14:30?",
            true,
            Channel::Teams,
        ),
        (
            "I'd like you to send Sondre a Battle.net message: Have you got plans for Christmas?",
            "Sondre",
            "Have you got plans for Christmas?",
            true,
            Channel::Battle,
        ),
        (
            "Åpne Teams for meg, og så skriv Johan en melding: «Åpne Notisblokk og skriv Hei»",
            "Johan",
            "Åpne Notisblokk og skriv Hei",
            false,
            Channel::Teams,
        ),
    ] {
        assert!(matches(text), "{text}");
        let req = intent::parse(text).unwrap_or_else(|e| panic!("{text} {e}"));
        assert_eq!(req.recipient, who, "{text}");
        assert_eq!(req.body.as_deref(), Some(body), "{text}");
        assert_eq!(req.send, send, "{text}");
        assert_eq!(req.app, Some(app), "{text}");
    }
}

#[test]
fn chat_navigation_never_infers_a_message() {
    for text in [
        "Open Teams chat with Johan",
        "Go to my conversation with Johan in Teams",
        "Gå til samtalen med Johan inne på Teams",
        "Hei Glide, kan du åpne chatten med Johan i Teams?",
    ] {
        assert!(matches(text), "{text}");
        let req = intent::parse(text).unwrap();
        assert_eq!(req.app, Some(Channel::Teams));
        assert_eq!(req.recipient, "Johan");
        assert!(!req.send && req.body.is_none());
    }
}

#[test]
fn unsafe_or_unclear_requests_stay_local() {
    for text in [
        "In Teams, send a Mattermost message to Johan: Hi",
        "Skriv Lars Christian på Mattermost en Teams-melding: Hei!",
        "I have Slack open. Send a Teams message to Alex: Hi",
        "Send a Teams message to Alex and Bob: Hi",
        "Skriv Johan og Lars en melding: Hei",
        "Glide, ikke send Johan en melding: Hei!",
        "Could you send to Johan: Hi, scratch that",
        "Send til Johan: Hei, bare et utkast",
        "Send to Johan: Hi and text someone else",
        "Svar på meldingen fra Lars Christian: Hei!",
        "Kan du svare Johan på Teams: Kommer snart!",
        "Respond to Alex on Slack: See you later",
        "Could you write Johan a message: My password is secret",
        "Can you send a Teams message to Johan: /quit",
        "Do not write Lars Christian a message in Mattermost: Hi",
        "Skriv til Johan på Teams",
        "Send to Johan: /quit",
        "Send to @all: Hi!",
        "Send to Johan: @everyone",
        "Kan du sende melding til Sondre og spørre om han har noen planer for jul?",
        "Please send a direct message to Sondre and ask if he has any plans for Christmas?",
        "Send to Alex and ask what he wants for dinner",
        "Send til Alex og spør hva han ønsker seg",
        "Send a message to Alice and Bob: Hi",
        "Send to Alex: Hi, wait, don't send",
        "Teams, send to Alex: Hi then send a message to another user",
        "Send til Alex på Teams: Hei, vent, ikke send den",
        "On Slack, send a message to Alex via Discord: Hi",
        "In Teams, send to Johan: “Hello” and tell Mia “Bye”",
        "Åpne Teams, send til Johan: Hei\nJo",
        "Tell Johan: Hi!",
        "Send to Lars: Hi via Slack",
        "Send to Lars: Password is ABC",
        "Send to Lars: This is \u{202e}hidden",
        "Don't send a message to Robin: Hi!",
        "“Åpne Teams, send en melding til Johan - kommer du inn?”",
        "Send til Johan: Hei, avbryt",
    ] {
        assert!(matches(text), "{text}");
        assert!(intent::parse(text).is_err(), "{text}");
    }
    for text in [
        "Open Teams",
        "Åpne Teams",
        "Click Send",
        "Skriv i Notisblokk: Hei",
        "Tell me about Saturn",
        "Open my inbox and tell me what meetings I have today",
        "Hvordan skriver jeg til en fil?",
        "How do I write to a CSV file?",
        "Svar på dette spørsmålet",
        "What game am I playing?",
        "Spør ChatGPT om WoW",
        "Send an email to john@example.org: Hi",
    ] {
        assert!(!matches(text), "{text}");
    }
}

#[test]
fn an_address_cannot_be_shortened_by_a_greeting() {
    for (text, who, channel, body) in [
        (
            "Send to @anna.hi on Mattermost: Hello",
            "@anna.hi",
            Channel::Mattermost,
            "Hello",
        ),
        (
            "Send til @ola.hei på Mattermost: Hei!",
            "@ola.hei",
            Channel::Mattermost,
            "Hei!",
        ),
        (
            "Send to Alex How on Teams: Hello",
            "Alex How",
            Channel::Teams,
            "Hello",
        ),
        (
            "Send til Johan Hei på Teams – Hei",
            "Johan Hei",
            Channel::Teams,
            "Hei",
        ),
        (
            "Send to Alex How on Teams saying “Hi”",
            "Alex How",
            Channel::Teams,
            "Hi",
        ),
        (
            "Send to Alex on Teams say “Hi”",
            "Alex",
            Channel::Teams,
            "Hi",
        ),
        (
            "Send til Johan Moen på Teams. Hei, klokken 15:30?",
            "Johan Moen",
            Channel::Teams,
            "Hei, klokken 15:30?",
        ),
    ] {
        let req = intent::parse(text).unwrap_or_else(|e| panic!("{text} {e}"));
        assert_eq!(req.app, Some(channel), "{text}");
        assert_eq!(req.recipient, who, "{text}");
        assert_eq!(req.body.as_deref(), Some(body), "{text}");
        assert!(req.send);
    }
    for text in [
        "In Teams, send to Alex How on Mattermost: Hi",
        "Send to Alex How on Teams",
        "Send to Alex How: Hello",
        "Send to Alex Say on Teams: Hi",
        "Send til Johan Ask: «Hei!»",
        "Teams, send to Alex How «Hello»",
        "Send to Alex How on Teams via Mattermost: Hello",
        "Send til @anna.hei på Mattermost",
    ] {
        assert!(intent::parse(text).is_err(), "{text}");
    }
    let (result, actions) = simulate_teams("Send to Johan How on Teams: Hi", false);
    assert!(result.is_err() && actions.is_empty());
}

#[test]
fn spoken_surnames_and_service_suffixes_cannot_target_a_shorter_chat() {
    for suffix in [
        " on Teams",
        ", on Teams",
        ",on Microsoft Teams",
        ", one of the people on Teams",
        ", en av personene på Teams",
        " inne på Teams",
    ] {
        for (start, expected) in [
            ("Alex Lee", "Alex Lee How"),
            ("Johan Moen", "Johan Moen How"),
        ] {
            let text = format!("Send to {start} How{suffix}: Hello");
            let req = intent::parse(&text).unwrap_or_else(|e| panic!("{text} {e}"));
            assert_eq!(req.app, Some(Channel::Teams), "{text}");
            assert_eq!(req.recipient, expected, "{text}");
            assert_eq!(req.body.as_deref(), Some("Hello"), "{text}");
            let (result, actions) = simulate_teams(&text, false);
            assert!(result.is_err() && actions.is_empty(), "{text}");
        }
    }
    for text in [
        "Send til Johan Moen – på Teams: Hei",
        "Send to Alex Lee–Jones on Teams: Hello",
        "Send to Alex Lee—Jones: Hi",
        "Send to Alex Lee - Jones – Hi",
        "Send til Johan Moen - via Slack Hei",
        "Send to Johan Moen How，on Teams: Hi",
        "Send to Johan Moen How; on Teams: Hi",
        "Send to Johan Moen How on\u{a0}Teams: Hi",
        "Send til Johan Moen Hei (på Teams): Hei",
        "Send til Johan Moen Hei：Hei",
        "Send to Johan Moen How 'Hello'",
        "Send to Johan Moen How saying Hello",
        "Send to Johan Moen How, on Teams via Mattermost: Hi",
        "Send to Johan Moen How, one of the people on Teams",
        "Send to Johan Moen How and Alex Lee on Teams: Hi",
        "In Mattermost, send to Johan Moen How, on Teams: Hi",
    ] {
        assert!(intent::parse(text).is_err(), "{text}");
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
    }
    for text in [
        "Send til Johan Moen på Teams – Hei kl. 15:30",
        "Send til Johan Moen på Teams – «Hei kl. 15:30»",
    ] {
        let req = intent::parse(text).unwrap();
        assert_eq!(req.body.as_deref(), Some("Hei kl. 15:30"));
        assert_eq!(req.app, Some(Channel::Teams));
    }
    let text = "Send to Johan Moen on Teams and say “Hi, are you on Teams?”";
    let req = intent::parse(text).unwrap();
    assert_eq!(req.body.as_deref(), Some("Hi, are you on Teams?"));
}

#[test]
fn single_quoted_service_mentions_stay_in_the_bound_message() {
    for (text, body) in [
        (
            "Send to Johan Moen on Teams say 'Are you on Teams?'",
            "Are you on Teams?",
        ),
        (
            "Send til Johan Moen på Teams si 'Er du på Slack?'",
            "Er du på Slack?",
        ),
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0]["teams_draft"]["body"], body);
        assert_eq!(actions[0]["teams_draft"], actions[1]["teams_send"]);
    }
    for name in ["Alex How O'Connor", "Alex How O’Connor"] {
        let text = format!("Send to {name} on Teams: Hello");
        let request = intent::parse(&text).unwrap();
        assert_eq!(request.recipient, name);
        assert_eq!(request.app, Some(Channel::Teams));
    }
    for text in [
        "Send to Johan Moen on Teams say 'Are you on Slack?",
        "Send to Johan Moen on Teams say 'Hello' on Slack",
        "Send to Johan Moen How 'Hello'",
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
    }
}

#[test]
fn an_explicit_greeting_boundary_keeps_later_speech_cues_literal() {
    for (text, body) in [
        (
            "Send a Teams message to Johan Moen, Hi, please say hello to everyone.",
            "Hi, please say hello to everyone.",
        ),
        (
            "Send en Teams-melding til Johan Moen, Hei, si hei til alle.",
            "Hei, si hei til alle.",
        ),
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
    for text in [
        "Send a Teams message to Johan Moen How saying Hello",
        "Send a Teams message to Johan Moen, Hi, please say hello, also to Alex Smith",
        "Send en Teams-melding til Johan Moen, Hei, si hei, også til Kari Nordmann",
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
    }
}

#[test]
fn a_spoken_correction_after_a_greeting_or_contraction_stops_dispatch() {
    for (address, body) in [
        (
            "Send a Teams message to Johan Moen, ",
            "Hi, actually ask Alex Smith to join now.",
        ),
        (
            "Send a Teams message to Johan Moen. ",
            "Hi, actually say goodbye.",
        ),
        (
            "Send a Teams message to Johan Moen, ",
            "Hi, say goodbye, actually.",
        ),
        (
            "Send a Teams message to Johan Moen ",
            "How’s 3 pm, actually make it 4 pm?",
        ),
        (
            "Send to Johan Moen on Teams: ",
            "Hi, actually, make it 4 pm.",
        ),
        (
            "Send to Johan Moen on Teams: ",
            "Hi, make it 4 pm, actually.",
        ),
        (
            "Send to Johan Moen on Teams: ",
            "I can make it at 3. Actually, make it 4.",
        ),
        (
            "Send to Johan Moen on Teams: ",
            "See you at 3, make that 4.",
        ),
        (
            "Send en Teams-melding til Johan Moen, ",
            "Hei, spør heller Kari Nordmann om hun kommer.",
        ),
        (
            "Send en Teams-melding til Johan Moen. ",
            "Hei, egentlig, si at jeg blir hjemme.",
        ),
        (
            "Send en Teams-melding til Johan Moen, ",
            "Hei, si heller ha det.",
        ),
    ] {
        let text = format!("{address}{body}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
        assert!(intent::suggest(&text, Some(Channel::Teams), |_| panic!()).is_none());
        let quoted = format!("Send to Johan Moen on Teams: «{body}»");
        let (result, actions) = simulate_teams(&quoted, false);
        assert!(result.is_ok(), "{quoted}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
    for body in [
        "I can actually make it after all.",
        "Actually I can make it today.",
        "We can actually make that meeting.",
    ] {
        let text = format!("Send to Johan Moen on Teams: {body}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
}

#[test]
fn contracted_questions_do_not_split_at_the_apostrophe() {
    for body in ["How's it going?", "What’s up?"] {
        let text = format!("Send a Teams message to Johan Moen {body}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
    for tail in [
        "How, meet me outside",
        "How 'Hello'",
        "How’s",
        "What’s, hello?",
    ] {
        let text = format!("Send a Teams message to Johan Moen {tail}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
    }
}

#[test]
fn a_lone_spoken_surname_cannot_be_sent_to_a_shorter_contact() {
    for text in [
        "Send a Teams message to Johan Moen How",
        "Send a Teams message to Johan  Moen How.",
        "Send en Teams-melding til Johan Moen Hei",
        "Send til Johan Moen Hei!",
    ] {
        assert!(matches(text), "{text}");
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
        assert!(intent::suggest(text, Some(Channel::Teams), |_| panic!()).is_none());
    }
    for (text, body) in [
        (
            "Send a Teams message to Johan Moen How are you?",
            "How are you?",
        ),
        (
            "Send en Teams-melding til Johan Moen Hvordan går det?",
            "Hvordan går det?",
        ),
        ("Send a Teams message to Johan Moen, Hi", "Hi"),
        ("Send til Johan Moen på Teams Hei!", "Hei!"),
        ("Send til Johan Moen: Hei", "Hei"),
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
}

#[test]
fn a_second_greeting_cannot_detach_the_last_word_of_a_recipient() {
    for text in [
        "Send a Teams message to Johan Moen How, Hello",
        "Send a Teams message to Johan Moen How, meet me outside",
        "Send a Teams message to Johan Moen How,Hello",
        "Send en Teams-melding til Johan Moen Hei, ses i kveld",
        "Send til Johan Moen Hei … vi ses",
        "Send en Teams-melding til Johan Moen Hei, hvordan går det?",
        "Send to Johan Moen How Hello",
        "Send til Johan Moen Hei hvordan går det?",
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
        assert!(intent::suggest(text, Some(Channel::Teams), |_| panic!()).is_none());
    }
    for (text, body) in [
        (
            "Send a Teams message to Johan Moen, Hi, how are you?",
            "Hi, how are you?",
        ),
        (
            "Send til Johan Moen på Teams Hei, hvordan går det?",
            "Hei, hvordan går det?",
        ),
        (
            "Send til Johan Moen: Hei, hvordan går det?",
            "Hei, hvordan går det?",
        ),
        ("Send til Johan Moen Hva kan du gjøre?", "Hva kan du gjøre?"),
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
}

#[test]
fn later_recipient_instructions_cannot_be_delivered_to_the_first_contact() {
    for body in [
        "Hi, also to Alex Smith",
        "Hi, actually, to Alex Smith",
        "Hi, cc Alex Smith",
        "Hi. Copy Alex Smith as well.",
        "Hi. Also: to Alex Smith",
        "Hi. Actually. To Alex Smith",
        "Hei. Også. Til Kari Nordmann",
        "Hi, to Alex Smith as well.",
        "Hi, also on Slack please",
        "Hei, også til Kari Nordmann",
        "Hei, egentlig til Kari Nordmann",
        "Hei, kopi til Kari Nordmann",
        "Hei. Også: til Kari Nordmann",
        "Hei. Kopier Kari Nordmann også.",
        "Hei, til Kari Nordmann også.",
        "Hei, og på Mattermost takk",
    ] {
        let text = format!("Send to Johan Moen on Teams: {body}");
        assert!(matches(&text) && intent::addressed(&text), "{text}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
        assert!(intent::suggest(&text, Some(Channel::Teams), |_| panic!()).is_none());

        let quoted = format!("Send to Johan Moen on Teams: «{body}»");
        let (result, actions) = simulate_teams(&quoted, false);
        assert!(result.is_ok(), "{quoted}");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
}

#[test]
fn spoken_recipient_edits_stop_before_opening_the_original_chat() {
    for body in [
        "Hi, change the recipient to Alex Smith",
        "Hi, switch recipients to Alex Smith",
        "Hi, correction: Alex Smith",
        "Hi, correction, Alex Smith",
        "Hi, correction Alex Smith",
        "Hi correction Alex Smith",
        "Hi, change it to Alex Smith",
        "Hi, make that Alex Smith",
        "Hei, bytt mottaker til Kari",
        "Hei. Endre mottakeren til Kari.",
        "Hei, rettelse: Kari Nordmann",
        "Hei rettelse Kari Nordmann",
        "Hei, endre det til Kari Nordmann",
    ] {
        let text = format!("Send to Johan Moen on Teams: {body}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
        assert!(intent::suggest(&text, Some(Channel::Teams), |_| panic!()).is_none());

        let quoted = format!("Send to Johan Moen on Teams: «{body}»");
        let (result, actions) = simulate_teams(&quoted, false);
        assert!(result.is_ok(), "{quoted}");
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
    for text in [
        "Send a Teams message to Johan Moen, Hi, change the recipient to Alex Smith",
        "Send en Teams-melding til Johan Moen, Hei, bytt mottaker til Kari",
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
    }
    for body in [
        "We can make that meeting.",
        "The correction looks good.",
        "I can change it to green for you.",
        "The recipient is here.",
    ] {
        let text = format!("Send to Johan Moen on Teams: {body}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
}

#[test]
fn norwegian_frequency_and_duration_are_not_extra_recipients() {
    for body in [
        "Vi møtes av og til.",
        "Det tar en time og to minutter.",
        "Av og til er det fint å gå en tur.",
        "Vi er der om en time og to minutter.",
    ] {
        let text = format!("Send til Johan Moen på Teams: {body}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions[1]["teams_send"]["body"], body);
    }
    for body in [
        "Hei, og til Kari",
        "Hei, og to Alex",
        "Hei, av og til Kari",
        "Hei, av og til: Kari",
        "Vi møtes av og til, og til Kari",
        "Vi drar om en time og to minutter, også til Kari",
    ] {
        let text = format!("Send til Johan Moen på Teams: {body}");
        let (result, actions) = simulate_teams(&text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
    }
}

#[test]
fn unquoted_send_corrections_cannot_become_message_text() {
    for text in [
        "Send to Johan Moen on Teams: Hi, disregard that.",
        "Send to Johan Moen on Teams: Hi, scratch this.",
        "Send to Johan Moen on Teams: Hi, I've changed my mind.",
        "Send til Johan Moen på Teams: Hei, jeg ombestemte meg.",
        "Send til Johan Moen på Teams: Hei, trekk det tilbake.",
        "Send til Johan Moen på Teams: Hei, jeg har ombestemt meg.",
        "Send to Johan Moen on Teams: Hi, I meant Alex Smith",
        "Send to Johan Moen on Teams: Hi I  mean Alex Smith",
        "Send to Johan Moen on Teams: Hi, wrong recipient!",
        "Send til Johan Moen på Teams: Hei, jeg mente Alex Smith",
        "Send til Johan Moen på Teams: Hei jeg mener Alex Smith",
        "Send til Johan Moen på Teams: Hei! Feil mottaker.",
        "Send to Johan Moen on Teams: Hi, save it as a draft",
        "Send to Johan Moen on Teams: Hi. Draft only!",
        "Send to Johan Moen on Teams: Hi, actually make it a draft",
        "Send til Johan Moen på Teams: Hei, bare lagre som utkast",
        "Send til Johan Moen på Teams: Hei, la den stå som en kladd",
        "Send to Johan Moen on Teams: Hi, nevermind.",
        "Send to Johan Moen on Teams: Hi, forget it.",
        "Send til Johan Moen på Teams: Hei, dropp det.",
        "Send til Johan Moen på Teams: Hei, la være!",
        "Send til Johan Moen på Teams: Hei, ikkje send likevel!",
        "Send to Johan Moen on Teams: “Hi”, I meant Alex Smith",
        "Send til Johan Moen på Teams: «Hei», bare lagre som utkast",
    ] {
        assert!(matches(text), "{text}");
        assert!(intent::parse(text).is_err(), "{text}");
        assert!(intent::suggest(text, Some(Channel::Teams), |_| panic!()).is_none());
    }
}

#[test]
fn new_chat_prefixes_are_distinct_from_plain_mail_continuations() {
    for text in [
        "And write to Johan on Teams: Hi",
        "Og skriv til Johan på Teams: Hi",
    ] {
        assert!(matches(text) && intent::addressed(text));
        let req = intent::parse(text).unwrap();
        assert_eq!(req.app, Some(Channel::Teams));
        assert_eq!(req.recipient, "Johan");
        assert_eq!(req.body.as_deref(), Some("Hi"));
        assert!(!req.send);
    }
    for text in [
        "Write a message to Johan",
        "Skriv en melding til Johan",
        "Write to Johan and Alex on Teams: Hi",
        "Skriv til Johan på Teams: «Hei",
        "Write Johan a message on Teams: Hi",
    ] {
        assert!(intent::addressed(text), "{text}");
    }
    for text in [
        "write hello",
        "Write Please read the message",
        "send it",
        "send to alex at example dot org",
        "write «Write to Johan on Teams: Hi»",
    ] {
        assert!(!intent::addressed(text), "{text}");
    }
}

#[test]
fn conflicting_send_requests_stop_before_the_chat_is_touched() {
    for text in [
        "Send til Johan Moen på Teams: Hei, men først i morgen.",
        "Send til Johan Moen på Teams: Hei, men bare om en time.",
        "Send to Johan Moen on Teams: Hi, but only in 20 minutes.",
        "Send til Johan Moen på Teams: Hei, men om en time.",
        "Send til Johan Moen på Teams: Hei, men klokken 15.",
        "Send to Johan Moen on Teams: Hello, but in 20 minutes.",
        "Send to Johan Moen on Teams: Hello, but at 3 pm.",
        "Send to Johan Moen on Teams: Hi, schedule the delivery for 3 pm.",
        "Send to Johan Moen on Teams: Hi, schedule it for 3 pm.",
        "Send to Johan Moen on Teams: Hi, but only once I say so.",
        "Send to Johan Moen on Teams: Hi, only after lunch.",
        "Send til Johan Moen på Teams: Hei, men bare når jeg ber om det.",
        "Send til Johan Moen på Teams: Hei, tidsinnstill den til fredag.",
        "Send til Johan Moen på Teams: Hei, kun etter lunsj.",
        "Send to Johan Moen on Teams: Hi, let me approve it first.",
        "Send til Johan Moen på Teams: Hei, kun forhåndsvisning.",
        "Send to Johan Moen on Teams: Hi, show me a preview.",
        "Send to Johan Moen on Teams: Hi, review only.",
        "Send to Johan Moen on Teams: Hi, for review.",
        "Send til Johan Moen på Teams: Hei, til gjennomgang.",
        "Send to Johan Moen on Teams: Hi, hold this.",
        "Send to Johan Moen on Teams: Hi, let me read it first.",
        "Send to Johan Moen on Teams: Hi, pending my approval.",
        "Send til Johan Moen på Teams: Hei, jeg må godkjenne den.",
        "Send til Johan Moen på Teams: Hei, vis meg teksten først.",
        "Send til Johan Moen på Teams: Hei, la meg lese gjennom.",
        "Og send til Johan Moen på Teams: Hei, avvent bekreftelse.",
        "And send to Johan Moen on Teams: Hi, let me review this.",
        "Send til Johan Moen på Teams: Hei, bare lag et utkast.",
        "Send to Johan Moen on Teams: Hi, leave it unsent.",
        "Send to Johan Moen on Teams: Hi, save for later.",
        "Send to Johan Moen on Teams: Hi, but skip sending.",
        "Send to Johan Moen on Teams: Hi, actually just write a draft.",
        "Send to Johan Moen on Teams: Hi, keep it in drafts for now.",
        "Send to Johan Moen on Teams: Hi, put this in the drafts.",
        "Send to Johan Moen on Teams: Hi, UNSENT please!",
        "Send to Johan Moen on Teams: Hi but hold it until tomorrow.",
        "Send to Johan Moen on Teams: Hi, draft only.",
        "Send til Johan Moen på Teams: Hei, ikke send.",
        "Send til Johan Moen på Teams: Hei, la den stå usendt.",
        "Send til Johan Moen på Teams: Hei behold den som kladd",
        "Send til Johan Moen på Teams: Hei, lagre den til senere.",
        "Send til Johan Moen på Teams: Hei, kun forbered teksten som utkast.",
        "Send til Johan Moen på Teams: Hei så lenge, uten å sende.",
        "Send til Johan Moen på Teams og spør om han er ledig, men bare lag et utkast",
        "Send to Johan Moen on Teams and ask if he is free, but leave it unsent",
        "Send to Johan Moen: Hi, leave it unsent",
    ] {
        assert!(matches(text) && intent::addressed(text), "{text}");
        for active in [None, Some(Channel::Teams)] {
            assert!(
                intent::suggest(text, active, |_| panic!()).is_none(),
                "{text}"
            );
        }
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_err() && actions.is_empty(), "{text}");
    }
}

fn simulate_teams(text: &str, fail_draft: bool) -> (Result<String, String>, Vec<Value>) {
    let mut actions = Vec::new();
    let result = intent::parse(text).map_err(String::from).and_then(|req| {
        let chat = json!({"window":41,"pid":72,"recipient":"Johan Moen",
                          "editor":"new-message-1","scope":"opaque","row":"menur1"});
        direct(&req, chat, true, &mut |action| {
            let fail = fail_draft && action.get("teams_draft").is_some();
            actions.push(action);
            if fail {
                Err("draft failed".into())
            } else {
                Ok(json!({"seq":actions.len()}))
            }
        })
    });
    (result, actions)
}

#[test]
fn clear_send_requires_one_successful_draft_of_the_literal_words() {
    for (text, expected, send) in [
        (
            "Send til Johan Moen på Teams: Kommer du inn?",
            "Kommer du inn?",
            true,
        ),
        (
            "Send to Johan Moen on Teams: See you later!",
            "See you later!",
            true,
        ),
        (
            "Send to Johan Moen on Teams: “Hi, leave it unsent.”",
            "Hi, leave it unsent.",
            true,
        ),
        (
            "Send til Johan Moen på Teams: «Hei, bare lag et utkast.»",
            "Hei, bare lag et utkast.",
            true,
        ),
        ("Write to Johan Moen on Teams: Hi", "Hi", false),
        ("Skriv til Johan Moen på Teams: Hei", "Hei", false),
    ] {
        let (result, actions) = simulate_teams(text, false);
        assert!(result.is_ok(), "{text}");
        assert_eq!(actions.len(), if send { 2 } else { 1 });
        let draft = &actions[0]["teams_draft"];
        assert_eq!(draft["body"], expected);
        if send {
            assert_eq!(draft, &actions[1]["teams_send"]);
        }
        let (result, failed) = simulate_teams(text, true);
        assert!(result.is_err());
        assert_eq!(failed.as_slice(), &actions[..1]);
    }
}

#[test]
fn explicit_quotes_and_ordinary_draft_references_preserve_literal_text() {
    for (input, expected) in [
        (
            "“Hi, let me approve it first.”",
            "Hi, let me approve it first.",
        ),
        ("«Hei, kun forhåndsvisning.»", "Hei, kun forhåndsvisning."),
        (
            "“I meant Alex Smith. Forget it.”",
            "I meant Alex Smith. Forget it.",
        ),
        ("«Hei, bare lagre som utkast»", "Hei, bare lagre som utkast"),
        (
            "The draft is ready for review.",
            "The draft is ready for review.",
        ),
        ("Utkastet er klart.", "Utkastet er klart."),
        ("“Schedule it for 3 pm.”", "Schedule it for 3 pm."),
        ("“Hi, disregard that.”", "Hi, disregard that."),
        ("«Hei, jeg ombestemte meg.»", "Hei, jeg ombestemte meg."),
        ("«Bare når jeg ber om det.»", "Bare når jeg ber om det."),
        ("The schedule is ready.", "The schedule is ready."),
        (
            "The cancellation is confirmed.",
            "The cancellation is confirmed.",
        ),
    ] {
        let text = format!("Send to Johan Moen on Teams: {input}");
        let req = intent::parse(&text).unwrap();
        assert_eq!(req.app, Some(Channel::Teams));
        assert_eq!(req.recipient, "Johan Moen");
        assert!(req.send);
        assert_eq!(req.body.as_deref(), Some(expected));
    }
}

#[test]
fn indirect_speech_needs_an_editable_literal_and_a_fresh_submission() {
    let text = "Kan du sende melding til Sondre og spørre om han har noen planer for jul?";
    assert!(intent::parse(text).is_err());
    let edit = intent::suggest(text, None, |short| {
        assert_eq!(short, "Sondre");
        Some("Sondre Example".into())
    })
    .unwrap();
    assert_eq!(
        edit,
        "Battle.net, send til Sondre Example: «Har du noen planer for jul?»"
    );
    assert!(intent::suggest(&edit, None, |_| panic!()).is_none());
    let reviewed = intent::parse(&edit).unwrap();
    assert_eq!(reviewed.app, Some(Channel::Battle));
    assert_eq!(reviewed.recipient, "Sondre Example");
    assert_eq!(
        reviewed.body.as_deref(),
        Some("Har du noen planer for jul?")
    );
    assert!(reviewed.send);
    assert!(intent::suggest(text, None, |_| Some("Sondresen Example".into())).is_none());
    assert!(intent::suggest(text, None, |_| None).is_none());
    let variant = "Glide, kan du sende en melding til Sondre på Battle.net der du spør om han har noen planer for jul?";
    assert!(matches(variant));
    assert!(intent::parse(variant).is_err());
    assert_eq!(
        intent::suggest(variant, None, |_| panic!()).unwrap(),
        "Battle.net, send til Sondre: «Har du noen planer for jul?»",
    );
}

#[test]
fn review_keeps_the_channel_and_never_upgrades_a_draft_to_send() {
    let ask = "Ask Alex on Teams whether he has time tomorrow?";
    let edit = intent::suggest(ask, Some(Channel::Mattermost), |_| panic!()).unwrap();
    assert_eq!(edit, "Teams, write to Alex: «Do you have time tomorrow?»");
    assert!(!intent::parse(&edit).unwrap().send);
    let ask = "Skriv til Alex og spør ham om han er ledig i kveld?";
    let edit = intent::suggest(ask, Some(Channel::Mattermost), |_| panic!()).unwrap();
    assert_eq!(edit, "Mattermost, skriv til Alex: «Er du ledig i kveld?»");
    let missing = "Open Mattermost, then find Lars Christian, send a message.";
    let empty = intent::suggest(missing, None, |_| panic!()).unwrap();
    assert_eq!(empty, "Mattermost, send to Lars Christian: ");
    assert!(intent::parse(&empty).is_err());
    assert!(intent::suggest(&empty, None, |_| panic!()).is_none());
    for text in [
        "Send to Alex and ask him if he has my password",
        "Send to Alex and ask him if he can join and then delete it",
        "Send to Alex and Pat and ask if they are free",
        "Send melding til Alex og spør ham om han har sett henne",
        "Send melding til Alex og spør ham om han ikke har tid",
        "Send to Alex in Slack and ask if he has plans",
    ] {
        assert!(intent::parse(text).is_err(), "{text}");
        assert!(
            intent::suggest(text, Some(Channel::Teams), |_| panic!()).is_none(),
            "{text}"
        );
    }
}

#[test]
fn verified_draft_and_send_use_the_same_bound_payload_exactly_once() {
    for teams in [true, false] {
        for send in [true, false] {
            let mut req = intent::parse("Write to Johan: Hi!").unwrap();
            req.send = send;
            let mut chat = json!({"window":41,"pid":72,"recipient":"Johan Example"});
            if teams {
                chat["row"] = json!("menur1");
                chat["editor"] = json!("new-message-1");
                chat["scope"] = json!("opaque");
            }
            let mut actions = Vec::new();
            direct(&req, chat, teams, &mut |value| {
                actions.push(value);
                Ok(json!({"seq":1}))
            })
            .unwrap();
            let channel = if teams { "teams" } else { "battle" };
            let draft = &actions[0][format!("{channel}_draft")];
            assert_eq!(draft["body"], "Hi!");
            assert_eq!(draft["recipient"], "Johan Example");
            assert_eq!(actions.len(), if send { 2 } else { 1 });
            if send {
                assert_eq!(*draft, actions[1][format!("{channel}_send")]);
            }
        }
    }
}

#[test]
fn no_retry_after_a_failure_and_no_send_after_a_failed_draft() {
    let req = intent::parse("Send to Johan: Hei!").unwrap();
    let chat = json!({"window":41,"pid":72,"recipient":"Johan Example"});
    for fail in 1..=2 {
        let mut calls = 0;
        let result = direct(&req, chat.clone(), true, &mut |_| {
            calls += 1;
            if calls == fail {
                Err("uncertain".into())
            } else {
                Ok(json!({"seq":1}))
            }
        });
        assert!(result.is_err());
        assert_eq!(calls, fail);
    }
    assert!(
        direct(
            &req,
            json!({"recipient":"Johanna Example"}),
            true,
            &mut |_| panic!()
        )
        .is_err()
    );
}

#[test]
fn mattermost_consumes_the_original_preview_and_verifies_the_handle() {
    let req = intent::parse("Send to @alex in Mattermost: Hi!").unwrap();
    let mut actions = Vec::new();
    mattermost(&req, &target(), &mut |action| {
        actions.push(action);
        Ok(json!({"seq":actions.len(),"identity":"https://example.test/team\n@alex"}))
    })
    .unwrap();
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[1]["mattermost_place"]["for_send"], true);
    assert_eq!(actions[1]["mattermost_place"]["preview"], 1);
    assert_eq!(actions[2]["mattermost_send"]["preview"], 1);
    let mut attempts = 0;
    assert!(
        mattermost(&req, &target(), &mut |_| {
            attempts += 1;
            Ok(json!({"seq":4,"identity":"https://example.test/team\n@bob"}))
        })
        .is_err()
    );
    assert_eq!(attempts, 1);
}

#[test]
fn invalid_mattermost_preview_cannot_authorize_place_or_send() {
    let req = intent::parse("Send to Jamie Doe in Mattermost: Hello").unwrap();
    for identity in [
        "http://example.test/team\n@alex",
        "https://example.test/team/channels/general\n@alex",
        "https://example.test/team\n@alex\n@bob",
        "https://example.test/team\n@everyone",
        "https://example.test/team\n@alex?redirect=1",
    ] {
        let mut calls = 0;
        assert!(
            mattermost(&req, &target(), &mut |action| {
                calls += 1;
                assert!(action.get("mattermost_prepare").is_some());
                Ok(json!({"seq": 1, "identity": identity}))
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }
}
