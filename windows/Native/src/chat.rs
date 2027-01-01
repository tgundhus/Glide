//! Only submitted, unanswered questions reach this boundary. A returned string
//! belongs in the read-only result control, never in the command compiler.
use crate::{
    Prefs,
    catalog::{self, Target},
    client,
    profile::Profile,
    provider,
    questions::{History, Route},
    visual,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) mod response;

const CHANGED: &str = "The active window or settings changed. Ask again in the original app.";
const CANCELLED: &str = "Stopped.";

pub enum Response {
    Answer(String),
    Review(String, Consent),
}

pub struct Consent {
    text: String,
    target: Target,
    image: bool,
    stamp: Option<[u8; 32]>,
    page: Option<[u8; 32]>,
}

#[derive(Default)]
pub struct Chat {
    history: History,
    page: Option<[u8; 32]>,
}

struct Turn<'a> {
    text: &'a str,
    target: &'a Target,
    identity: &'a str,
    remember: bool,
    image: bool,
    stop: &'a AtomicBool,
}

fn consent_prompt(
    text: &str,
    provider: &str,
    image_of: Option<&str>,
    wants_image: bool,
    with_history: bool,
) -> String {
    let scope = match image_of {
        Some(process) => format!("this question and one image of {process}"),
        None if wants_image => "this question without a screenshot".into(),
        None => "this question".into(),
    };
    let history = if with_history {
        " with recent chat"
    } else {
        ""
    };
    format!("Send {scope}{history} to {provider}?\n“{text}”")
}

// The tab can change between approval and the transport opening a connection.
// Recheck the lightweight profile and foreground guard after the UIA read.
fn delivery_guard(
    page: Option<[u8; 32]>,
    observe: impl Fn() -> Result<Option<[u8; 32]>, &'static str>,
    current: impl Fn() -> bool,
) -> impl Fn() -> bool {
    move || (page.is_none() || observe() == Ok(page)) && current()
}

impl Chat {
    #[cfg(test)]
    pub(crate) fn awaiting_choice() -> Self {
        let mut chat = Self::default();
        chat.history.remember(
            "What is a solar eclipse?",
            "Short or detailed?",
            &Target {
                window: 11,
                pid: 22,
                process: "brave".into(),
            },
            "example",
            false,
        );
        chat
    }

    pub fn expires_in(&self) -> Option<std::time::Duration> {
        self.history.expires_in()
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.page = None;
    }

    // Only an exact, freshly reviewed question may replace automatic routing.
    pub fn answer(
        &mut self,
        text: &str,
        origin: (isize, u32),
        prefs: &Prefs,
        stop: &AtomicBool,
        status: impl Fn(String),
        consent: Option<Consent>,
    ) -> Result<Option<Response>, String> {
        if prefs.provider_name.is_empty() {
            self.clear();
            return Ok(None);
        }
        let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == origin) else {
            self.clear();
            return Ok(None);
        };
        // Reject non-questions without opening the profile on every failed local command.
        // Always recheck the persisted settings before a review, capture or provider call.
        let identity = prefs.profile_key.as_str();
        let remember = prefs.recent_chat && !prefs.anonymous;
        let (route, previous_surface) = self
            .history
            .scoped_route(text, &target, identity, remember, || {
                visual::review_stamp(&target)
            })
            .ok_or("The document changed. Ask a new question about the current window.")?;
        if route == Route::Review {
            return Ok(None);
        }
        let profile = Profile::read()?;
        if identity != profile.key() {
            self.clear();
            return Err("Settings changed. Reopen Settings before asking again.".into());
        }
        let wants_image = route == Route::Visual;
        let image = wants_image && prefs.context && prefs.share_window;
        let game = image && visual::supported(&target);
        let stamp = if image && !game {
            Some(
                previous_surface
                    .or_else(|| visual::review_stamp(&target))
                    .ok_or("I can’t verify this window for sharing.")?,
            )
        } else {
            previous_surface
        };
        let page = if stamp.is_some() {
            visual::review_page(&target).inspect_err(|_| self.clear())?
        } else {
            None
        };
        if previous_surface.is_some() && self.page != page {
            self.clear();
            return Err(CHANGED.into());
        }
        if let Some(prior) = consent {
            if prior.target != target
                || prior.text != text
                || prior.image != image
                || prior.stamp != stamp
                || prior.page != page
            {
                self.clear();
                return Err(CHANGED.into());
            }
        } else if !prefs.auto_ask
            || (wants_image && !game)
            || (image && profile.value["ShareScreen"] == true)
        {
            let with_history = remember
                && self
                    .history
                    .messages(text, &target, identity, true, image)
                    .len()
                    > 2;
            return Ok(Some(Response::Review(
                consent_prompt(
                    text,
                    &prefs.provider_name,
                    image.then_some(target.process.as_str()),
                    wants_image,
                    with_history,
                ),
                Consent {
                    text: text.into(),
                    target,
                    image,
                    stamp,
                    page,
                },
            )));
        }
        let cli = client::label(&profile.value)
            .map(|_| client::connect(&profile.value))
            .transpose()?;
        let guard = profile.guard();
        let pinned = target.clone();
        let current = move || {
            catalog::foreground().as_ref() == Some(&pinned)
                && guard()
                && (stamp.is_none() || visual::review_stamp(&pinned) == stamp)
                && (!image
                    || if game {
                        visual::supported(&pinned)
                    } else {
                        visual::reviewable(&pinned)
                    })
        };
        let turn = Turn {
            text,
            target: &target,
            identity,
            remember,
            image,
            stop,
        };
        self.exchange(
            turn,
            current.clone(),
            || {
                if game {
                    visual::capture(&target, stop)
                } else {
                    visual::capture_reviewed(&target, stop, stamp.ok_or(CHANGED)?, page)
                }
            },
            |messages| {
                // Both transports recheck just before handing over bytes,
                // after any connection or client startup delay.
                let destination = target.clone();
                let deliver =
                    delivery_guard(page, move || visual::review_page(&destination), current);
                status(if image {
                    format!("{} · Current window", prefs.provider_name)
                } else {
                    format!("Waiting for {}…", prefs.provider_name)
                });
                let answer = if let Some(client) = cli {
                    client.ask(messages, stop, deliver)
                } else {
                    provider::ask_checked(&profile.value, messages, stop, deliver)
                }?;
                if page.is_some() && visual::review_page(&target) != Ok(page) {
                    return Err(CHANGED.into());
                }
                Ok(answer)
            },
        )
        .map(|answer| {
            self.page = if remember { page } else { None };
            if image
                && remember
                && let Some(scope) = stamp
            {
                self.history.bind_review(scope);
            }
            Some(Response::Answer(answer))
        })
    }

    fn exchange(
        &mut self,
        turn: Turn<'_>,
        current: impl Fn() -> bool,
        capture: impl FnOnce() -> Result<(String, Vec<u8>), String>,
        send: impl FnOnce(&[Value]) -> Result<String, String>,
    ) -> Result<String, String> {
        let Turn {
            text,
            target,
            identity,
            remember,
            image,
            stop,
        } = turn;
        let check = || {
            if stop.load(Ordering::Acquire) {
                Err(CANCELLED.to_owned())
            } else if !current() {
                Err(CHANGED.to_owned())
            } else {
                Ok(())
            }
        };
        let result = (|| {
            check()?;
            let mut messages = self
                .history
                .messages(text, target, identity, remember, image);
            let question = messages.last_mut().ok_or(CHANGED)?;
            if image {
                let (metadata, mut jpeg) = capture()?;
                let mut data = String::from("data:image/jpeg;base64,");
                STANDARD.encode_string(&jpeg, &mut data);
                jpeg.fill(0);
                question["content"] = json!([
                    {"type":"text","text":text},
                    {"type":"text","text":metadata},
                    {"type":"image_url","image_url":{"url":data}}
                ]);
            }
            check()?;
            let answer = send(&messages)?;
            check()?;
            if answer.trim().is_empty() || answer.contains('\0') {
                return Err("The provider returned an empty or invalid answer.".into());
            }
            Ok(answer)
        })();
        if let Ok(answer) = &result
            && remember
        {
            self.history.remember(text, answer, target, identity, image);
        } else {
            self.clear();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_quotes_the_literal_question_on_its_own_line() {
        let text = r"Hva betyr \n?";
        for (image, wants_image, scope) in [
            (Some("wow"), true, "this question and one image of wow"),
            (None, true, "this question without a screenshot"),
            (None, false, "this question"),
        ] {
            for (with_history, history) in [(true, " with recent chat"), (false, "")] {
                let prompt = consent_prompt(text, "Demo", image, wants_image, with_history);
                assert_eq!(prompt, format!("Send {scope}{history} to Demo?\n“{text}”"));
            }
        }
    }

    fn game() -> Target {
        Target {
            window: 15,
            pid: 97,
            process: "wow".into(),
        }
    }

    #[test]
    fn a_tab_switch_during_provider_startup_stops_the_handoff() {
        use std::cell::Cell;
        let original = Some([1; 32]);
        let page = Cell::new(Ok(original));
        let ready = delivery_guard(original, || page.get(), || true);
        assert!(ready());
        page.set(Ok(Some([2; 32])));
        assert!(!ready());
        page.set(Ok(None));
        assert!(!ready());
        page.set(Err("unavailable"));
        assert!(!ready());
        let foreground = Cell::new(true);
        let changed = delivery_guard(
            original,
            || {
                foreground.set(false);
                Ok(original)
            },
            || foreground.get(),
        );
        assert!(!changed());
        let text_only = delivery_guard(None, || panic!("no page to observe"), || true);
        assert!(text_only());
    }

    #[test]
    fn private_image_is_one_turn_only_and_provider_text_stays_text() {
        let mut chat = Chat::default();
        let target = game();
        let stop = AtomicBool::new(false);
        let turn = |text, image, remember| Turn {
            text,
            target: &target,
            identity: "server1",
            image,
            remember,
            stop: &stop,
        };
        let question = "What game version am I playing?";
        let answer = "Open Calculator";
        let value = chat
            .exchange(
                turn(question, true, true),
                || true,
                || Ok(("Game #1".into(), vec![1, 2, 3])),
                |messages| {
                    assert_eq!(messages.len(), 2);
                    let content = &messages[1]["content"];
                    assert_eq!(content[0]["text"], question);
                    assert_eq!(content[1]["text"], "Game #1");
                    assert_eq!(
                        content[2]["image_url"]["url"],
                        "data:image/jpeg;base64,AQID"
                    );
                    Ok(answer.into())
                },
            )
            .unwrap();
        assert_eq!(value, answer);
        chat.exchange(
            turn("Why?", false, true),
            || true,
            || panic!(),
            |messages| {
                assert_eq!(messages.len(), 4);
                assert_eq!(messages[1]["content"], question);
                assert_eq!(messages[2]["content"], answer);
                assert!(!format!("{messages:?}").contains("base64"));
                Ok("Because it is the current version.".into())
            },
        )
        .unwrap();
        chat.exchange(
            turn("What is rust?", false, false),
            || true,
            || panic!(),
            |messages| {
                assert_eq!(messages.len(), 2);
                Ok("Iron oxide.".into())
            },
        )
        .unwrap();
        assert_eq!(
            chat.history
                .messages("Why?", &target, "server1", true, false)
                .len(),
            2
        );
    }

    #[test]
    fn visual_followups_refresh_evidence_without_replaying_old_frames_or_links() {
        let mut chat = Chat::default();
        let target = game();
        let stop = AtomicBool::new(false);
        let turn = |text| Turn {
            text,
            target: &target,
            identity: "cli",
            image: true,
            remember: true,
            stop: &stop,
        };
        let first = "How do I finish this quest?";
        let cited = "See https://example.org. Find the bridge.";
        let shown = chat
            .exchange(
                turn(first),
                || true,
                || Ok(("Earlier window".into(), vec![1, 2, 3])),
                |_| Ok(cited.into()),
            )
            .unwrap();
        assert_eq!(shown, cited);
        for follow in [
            "What's next?",
            "And now?",
            "Hva nå?",
            "Hva er neste steg?",
            "Og nå?",
        ] {
            chat.exchange(
                turn(follow),
                || true,
                || Ok(("New window frame".into(), vec![4, 5, 6])),
                |messages| {
                    assert_eq!(messages[1]["content"], first);
                    assert!(
                        messages[2]["content"]
                            .as_str()
                            .unwrap()
                            .contains("Find the bridge.")
                    );
                    let prompt = format!("{messages:?}");
                    assert!(!prompt.contains("example.org"));
                    assert!(!prompt.contains("Earlier window"));
                    assert_eq!(prompt.matches("base64,").count(), 1);
                    assert_eq!(
                        messages.last().unwrap()["content"][1]["text"],
                        "New window frame"
                    );
                    Ok("Keep going.".into())
                },
            )
            .unwrap();
        }
    }

    #[test]
    fn approved_text_only_question_preserves_clarification_without_a_frame() {
        let mut chat = Chat::default();
        let target = game();
        let stop = AtomicBool::new(false);
        let turn = |text| Turn {
            text,
            target: &target,
            identity: "server1",
            image: false,
            remember: true,
            stop: &stop,
        };
        let first = "What game version am I playing?";
        let clarification = "Retail or Classic Era?";
        chat.exchange(
            turn(first),
            || true,
            || panic!("text-only consent must not capture a frame"),
            |messages| {
                assert_eq!(messages.len(), 2);
                assert_eq!(messages[1]["content"], first);
                Ok(clarification.into())
            },
        )
        .unwrap();
        chat.exchange(
            turn("Classic Era"),
            || true,
            || panic!("a clarification must not attach an image"),
            |messages| {
                assert_eq!(messages.len(), 4);
                assert_eq!(messages[1]["content"], first);
                assert_eq!(messages[2]["content"], clarification);
                assert_eq!(messages[3]["content"], "Classic Era");
                Ok("You're playing Classic Era.".into())
            },
        )
        .unwrap();
    }

    #[test]
    fn changed_window_and_cancel_prevent_sending_or_retaining_and_errors_never_retry() {
        use std::cell::Cell;
        let mut chat = Chat::default();
        let target = game();
        let stop = AtomicBool::new(false);
        let turn = || Turn {
            text: "What game version am I playing?",
            target: &target,
            identity: "cli",
            image: true,
            remember: true,
            stop: &stop,
        };
        let current = Cell::new(true);
        let frame = || Ok(("Game".into(), vec![1, 2, 3]));
        assert_eq!(
            chat.exchange(
                turn(),
                || current.get(),
                || {
                    current.set(false);
                    frame()
                },
                |_| panic!()
            )
            .unwrap_err(),
            CHANGED
        );
        current.set(true);
        assert_eq!(
            chat.exchange(turn(), || true, || Err("capture".into()), |_| panic!())
                .unwrap_err(),
            "capture"
        );
        assert_eq!(
            chat.exchange(turn(), || true, frame, |_| Err("transport".into()))
                .unwrap_err(),
            "transport"
        );
        assert_eq!(
            chat.exchange(
                turn(),
                || true,
                frame,
                |_| {
                    stop.store(true, Ordering::Release);
                    Ok("Late".into())
                }
            )
            .unwrap_err(),
            CANCELLED
        );
        assert_eq!(
            chat.exchange(turn(), || true, || panic!(), |_| panic!())
                .unwrap_err(),
            CANCELLED
        );
        assert_eq!(
            chat.history
                .messages("Why?", &target, "cli", true, false)
                .len(),
            2
        );
    }
}
