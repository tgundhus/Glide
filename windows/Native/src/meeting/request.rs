//! Recording and transcript requests stay local, including unsupported forms.
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, PartialEq)]
pub(super) enum Action {
    Start(Option<String>),
    Stop(Option<String>),
    Status,
    CancelText,
    Help,
}

pub(super) fn parse(text: &str) -> Option<(Action, bool)> {
    static TERMS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:record\w*|transcri\w*|ta\s+opp|tar\s+(?:du|glide)\s+(?:fortsatt\s+)?opp|(?:møte)?opptak\w*|transkri\w*)\b").unwrap()
    });
    if !TERMS.is_match(text) {
        return None;
    }
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:(?:(?:hey |hei )?glide|(?:can|could|would) you|(?:kan|vil|kunne) du|please|vennligst),? ){1,4}").unwrap()
    });
    static SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:,? please| for me| now| nå| for meg|,? takk)$").unwrap());
    static NO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:ta opp|tar (?:du|glide) (?:fortsatt )?opp|(?:møte)?opptak\w*|transkri\w*)\b",
        )
        .unwrap()
    });
    static STOP: LazyLock<Regex> = LazyLock::new(|| {
        // Capture only app qualifiers. Conflicting qualifiers must not stop
        // whichever call happens to own the microphone.
        let app = "(teams|zoom|slack|discord|webex)";
        Regex::new(&format!(concat!(
            r"^(?:stop (?:the |my |this |our )?(?:{app} )?(?:(?:meeting|call|huddle) )?recording",
            r"(?: (?:of )?(?:this |the |my |our )?(?:(?:current|ongoing) )?(?:{app} )?(?:meeting|call|huddle))?",
            r"|(?:stopp|avslutt)e? (?:{app}[- ])?(?:møte)?opptak(?:et)?",
            r"(?: (?:av |i |på )?(?:(?:dette|denne|mitt|min|vårt|vår) )?(?:{app}[- ])?(?:møte(?:t)?|samtale(?:n)?)(?: mitt| min| vårt)?)?",
            r"|(?:stoppe? å|slutte? å|slutte? med å) ta opp",
            r"(?: (?:(?:dette|denne|mitt|min|vårt|vår) )?(?:{app}[- ])?(?:møte(?:t)?|samtale(?:n)?)(?: mitt| min| vårt)?)?)",
            r"(?: (?:(?:on|in|på|i|av|of) )?{app})?$",
        ), app = app)).unwrap()
    });
    static STATUS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:(?:are you|is glide) (?:still )?recording(?: (?:my |the |this )?(?:meeting|call))?|tar (?:du|glide) (?:fortsatt )?opp(?: møtet| samtalen)?(?: fortsatt)?|opptaksstatus|recording status)$").unwrap()
    });
    static CANCEL_TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:(?:cancel|stop) (?:the )?(?:meeting )?transcription|stop transcribing",
            r"|(?:avbryte?|stoppe?) (?:transkribering(?:en|a)?|transkripsjon(?:en)?)",
            r"|(?:stoppe?|slutte?) å transkribere)$",
        ))
        .unwrap()
    });
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:do |don't |don’t |do not |ikke )?(?:starte? |stop |stoppe? |avslutte? )?",
            r"(?:record(?:ing)?|transcri\w*|ta opp|(?:møte)?opptak\w*|transkri\w*)\b",
            r"|^(?:do not |don't |don’t |ikke )?(?:stop|stoppe?|avslutte?|slutte?)\b.*\b(?:recording|(?:møte)?opptak\w*|ta opp)\b",
            r"|^(?:(?:show|open|summari[sz]e|read|vis|åpne|oppsummer|les)\b.*\b",
            r"|(?:send|share|del) (?:the |my |this )?(?:meeting |call |huddle )?)",
            r"(?:recordings?|transcripts?|transcription|(?:møte)?opptak\w*|transkri\w*)\b",
        ))
        .unwrap()
    });
    static START: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"^(?:(?:start )?(?:record(?:ing)?(?: and transcrib(?:e|ing))?|transcribe) (?:the |my |this |our )?",
        r"(?:(?:current|ongoing) )?(?:(?:(?P<en>teams|zoom|slack|discord|webex) )?(?:meeting|call)|(?P<huddle>(?:slack )?huddle))|start (?:a |the )?meeting recording|",
        r"(?:ta opp(?: og transkribere?)?|transkribere?|starte? opptak av) (?:dette )?(?:(?P<no>teams|zoom|slack|discord|webex)[- ])?(?:møtet|samtalen)(?: mitt| min| vårt)?|starte? møteopptak(?:et)?)",
        r"(?: (?:on|in|på|i) (?P<tail>teams|zoom|slack|discord|webex))?$"
    )).unwrap()
    });
    fn strip_courtesy(text: &str) -> &str {
        let text = PREFIX.find(text).map_or(text, |m| &text[m.end()..]);
        SUFFIX.find(text).map_or(text, |m| &text[..m.start()])
    }
    let text = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let text = text.trim_end_matches(['?', '.', '!']);
    let phrase = strip_courtesy(text);
    let no = NO.is_match(phrase);
    // Recognizers can punctuate the wake word and add two tails such as
    // “nå, takk”. Keep the original, stricter phrase for starting capture.
    let wake = crate::natural::without_wake(text);
    let control = if wake.len() < text.len() {
        strip_courtesy(wake)
    } else {
        phrase
    };
    let control = SUFFIX
        .find(control)
        .map_or(control, |m| &control[..m.start()]);
    let action = if let Some(m) = STOP.captures(control) {
        let mut scope = control.contains("huddle").then_some("slack");
        for app in m.iter().skip(1).flatten() {
            if scope.is_some_and(|s| s != app.as_str()) {
                return Some((Action::Help, no));
            }
            scope = Some(app.as_str());
        }
        Action::Stop(scope.map(str::to_owned))
    } else if STATUS.is_match(control) {
        Action::Status
    } else if CANCEL_TEXT.is_match(control) {
        Action::CancelText
    } else if let Some(m) = START.captures(phrase) {
        let app = m.name("en").or_else(|| m.name("no"));
        let tail = m.name("tail");
        if m.name("huddle").is_some() {
            if tail.is_some_and(|a| a.as_str() != "slack") {
                Action::Help
            } else {
                Action::Start(Some("slack".to_owned()))
            }
        } else if app.is_some() && tail.is_some() {
            Action::Help
        } else {
            Action::Start(app.or(tail).map(|a| a.as_str().to_owned()))
        }
    } else if PRIVATE.is_match(control) {
        Action::Help
    } else {
        return None;
    };
    Some((action, no))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn natural_stop_and_status_commands_keep_capture_and_transcription_distinct() {
        for stop in [
            "Stopp å ta opp møtet!",
            "Kan du slutte å ta opp nå?",
            "Avslutt opptaket av samtalen",
            "Stopp møteopptak",
        ] {
            assert_eq!(parse(stop), Some((Action::Stop(None), true)), "{stop}");
        }
        assert_eq!(
            parse("Tar du   fortsatt opp?"),
            Some((Action::Status, true))
        );
        assert_eq!(
            parse("Are you still recording?"),
            Some((Action::Status, false))
        );
        for (cancel, no) in [
            ("Kan du avbryte transkriberingen?", true),
            ("Stopp transkripsjonen", true),
            ("Slutt å transkribere", true),
            ("Cancel the meeting transcription", false),
            ("Stop transcribing", false),
        ] {
            assert_eq!(parse(cancel), Some((Action::CancelText, no)), "{cancel}");
        }
        for query in [
            "Oppsummer transkripsjonen fra møtet",
            "Del møteopptaket",
            "Show my transcript",
            "Send the recording to Sam",
        ] {
            assert!(matches!(parse(query), Some((Action::Help, _))), "{query}");
        }
    }

    #[test]
    fn punctuated_wake_words_keep_the_requested_operation_and_app() {
        for (text, no) in [
            ("Hey, Glide: stop recording on Teams", false),
            ("Hei, Glide! Stopp opptaket av Teams", true),
            ("Glide — kan du stoppe Teams-opptaket?", true),
        ] {
            assert_eq!(parse(text), Some((Action::Stop(Some("teams".into())), no)));
        }
        assert_eq!(
            parse("Hei, Glide! Tar du fortsatt opp?"),
            Some((Action::Status, true))
        );
        assert_eq!(
            parse("Hey, Glide: cancel the transcription"),
            Some((Action::CancelText, false))
        );
        for text in [
            "Hey, Glide: record my meeting",
            "Hei, Glide! Ta opp møtet",
            "Hey, Glide: stop recording the Slack huddle on Teams",
            "Hei, Glide! Ikke stopp opptaket",
            "Hey, Glide: don't stop recording",
            "Hey, Glide: stop recording then send it",
        ] {
            assert!(
                matches!(parse(text), None | Some((Action::Help, _))),
                "{text}"
            );
        }
    }

    #[test]
    fn paired_courtesy_tails_never_authorize_a_start_or_an_extra_step() {
        for (text, no) in [
            ("Stop recording now, please", false),
            ("Stop recording, please.", false),
            ("Stopp opptaket nå, takk", true),
        ] {
            assert_eq!(parse(text), Some((Action::Stop(None), no)), "{text}");
        }
        assert_eq!(
            parse("Kan du stoppe opptaket på Teams nå, takk?"),
            Some((Action::Stop(Some("teams".into())), true))
        );
        assert_eq!(
            parse("Are you still recording now, please?"),
            Some((Action::Status, false))
        );
        assert_eq!(
            parse("Stop transcribing now, please"),
            Some((Action::CancelText, false))
        );
        for text in [
            "Record my meeting now, please",
            "Ta opp møtet nå, takk",
            "Stop recording on Teams in Zoom now, please",
            "Stopp opptaket og del det nå, takk",
            "Don't stop transcribing now, please",
            "Write to Ida: stop recording now, please",
        ] {
            assert!(
                matches!(parse(text), None | Some((Action::Help, _))),
                "{text}"
            );
        }
    }

    #[test]
    fn stopping_preserves_the_call_scope_in_both_languages() {
        for (phrase, app, no) in [
            ("Stop recording my Teams meeting.", "teams", false),
            ("Stop recording Teams", "teams", false),
            ("Stop the recording of my Teams meeting", "teams", false),
            ("Stop the recording of the Slack huddle", "slack", false),
            ("Stopp opptaket Teams", "teams", true),
            ("Stopp opptaket av Teams", "teams", true),
            ("Slutt å ta opp Teams", "teams", true),
            ("Avslutt opptaket av mitt Teams-møte", "teams", true),
            ("Stopp opptaket i Teams-møtet", "teams", true),
            ("Stop the Zoom call recording", "zoom", false),
            ("Stop recording in Discord", "discord", false),
            ("Stop recording this huddle", "slack", false),
            ("Stopp Teams-opptaket", "teams", true),
            ("Kan du slutte å ta opp Teams-møtet mitt?", "teams", true),
            ("Avslutt opptaket av samtalen i Webex", "webex", true),
        ] {
            assert_eq!(
                parse(phrase),
                Some((Action::Stop(Some(app.into())), no)),
                "{phrase}"
            );
        }
        for phrase in [
            "Stop recording the Slack huddle on Teams",
            "Stop the recording of my Teams meeting on Zoom",
            "Ikke stopp opptaket av Teams",
            "Don't stop the recording of my Teams meeting",
            "Stopp opptaket av Teams-møtet på Zoom",
            "Don't stop recording in Slack",
            "Stop recording and send the transcript",
            "Write to Ida: stop recording my Teams meeting",
        ] {
            assert!(
                !matches!(parse(phrase), Some((Action::Stop(_), _))),
                "{phrase}"
            );
        }
    }

    #[test]
    fn only_explicit_single_call_requests_can_start() {
        assert_eq!(
            parse("Kan du ta opp Teams-møtet mitt?"),
            Some((Action::Start(Some("teams".into())), true))
        );
        assert_eq!(
            parse("Record my meeting"),
            Some((Action::Start(None), false))
        );
        assert_eq!(
            parse("Record the Slack huddle"),
            Some((Action::Start(Some("slack".into())), false))
        );
        assert_eq!(parse("Stopp opptaket"), Some((Action::Stop(None), true)));
        assert_eq!(parse("Are you recording?"), Some((Action::Status, false)));
        for text in [
            "Don't record this call",
            "Record the Slack huddle on Teams",
            "Ta opp Teams-møtet i Zoom",
            "Record my meeting then send it",
            "Summarize the meeting transcript",
        ] {
            assert!(matches!(parse(text), Some((Action::Help, _))));
        }
    }

    #[test]
    fn equivalent_english_and_norwegian_phrases_and_unrelated_dictation() {
        for text in [
            "Can you record my meeting?",
            "Glide, start recording this call.",
            "Record and transcribe my meeting",
            "Please record the current meeting for me.",
            "Transcribe this meeting",
            "Ta opp møtet",
            "Kan du ta opp møtet mitt?",
            "Transkriber møtet",
            "Start opptak av møtet",
            "Kan du starte opptak av møtet?",
            "Kunne du transkribere møtet?",
            "Please, can you record my meeting?",
        ] {
            assert!(
                matches!(parse(text), Some((Action::Start(None), _))),
                "{text}"
            );
        }
        for text in [
            "Stopp opptaket!",
            "Kan du stoppe opptaket?",
            "Kan du avslutte opptaket?",
        ] {
            assert_eq!(parse(text), Some((Action::Stop(None), true)));
        }
        for text in [
            "Open my email",
            "Check today's meetings",
            "Write to Sue: record my meeting",
            "How long is the world record?",
            "Click Recording settings",
            "Open Teams",
            "Write to Sam: here is the meeting transcript",
            "Send Sam a message: here is the meeting transcript",
        ] {
            assert_eq!(parse(text), None);
        }
    }
}
