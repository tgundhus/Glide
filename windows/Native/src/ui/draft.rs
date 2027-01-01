//! A reviewed transcript belongs to one edit and one originating window.
use super::{Panel, Reply, Request, SetWindowTextW, wide};
use crate::synth::Language;

pub(super) struct Transcript {
    text: String,
    language: Option<Language>,
    target: (isize, u32),
}

impl Panel {
    pub(super) fn stage_draft(&self, draft: Reply) {
        let (text, voice) = match draft {
            Reply::VoiceReview(text, language, target) => (text, Some((language, target))),
            Reply::Suggest(text) => (text, None),
            _ => return,
        };
        self.voice_draft.take();
        if text.trim().is_empty() || text.contains('\0') || text.encode_utf16().count() > 4096 {
            self.message("I couldn’t show the complete draft. Try again.");
            return;
        }
        // SAFETY: the native edit copies this terminated buffer. Attach the
        // metadata only after its synchronous EN_CHANGE has cleared old state.
        if unsafe { SetWindowTextW(self.edit, wide(&text).as_ptr()) } == 0 {
            self.message("I couldn’t show the draft. Try again.");
            return;
        }
        if let Some((language, target)) = voice {
            self.voice_draft.replace(Some(Transcript {
                text,
                language,
                target,
            }));
            self.message("Check the transcript, then press Enter to run.");
        } else {
            self.message("Review this suggestion, then press Enter to run.");
        }
    }

    pub(super) fn draft_request(&self, text: String) -> Option<Request> {
        let (origin, pid) = (self.origin.get(), self.pid.get());
        let Some(draft) = self.voice_draft.take() else {
            return Some(Request::Submit { text, origin, pid });
        };
        // Do not silently downgrade a mismatched transcript to a typed
        // command. Repeated Enter must remain blocked in a different window.
        if draft.text != text || origin == 0 || pid == 0 || draft.target != (origin, pid) {
            self.voice_draft.replace(Some(draft));
            self.message("The target changed. Switch back or edit the draft.");
            return None;
        }
        Some(Request::ReviewedVoice {
            text,
            origin,
            pid,
            language: draft.language,
        })
    }
}

#[cfg(test)]
pub(super) fn check_hidden_voice(panel: &Panel) {
    use super::RUN;

    let question = "Hva er klokken?";
    let review = || {
        panel.stage_draft(Reply::VoiceReview(
            question.into(),
            Some(Language::Norwegian),
            (41, 7),
        ));
    };
    let edit = |text: &str| {
        // SAFETY: this test uses only the hidden window's own standard edit.
        unsafe { assert_ne!(SetWindowTextW(panel.edit, wide(text).as_ptr()), 0) };
    };
    panel.origin.set(41);
    panel.pid.set(7);
    review();
    for (window, pid) in [(42, 7), (41, 8), (0, 0)] {
        panel.origin.set(window);
        panel.pid.set(pid);
        assert!(panel.draft_request(question.into()).is_none());
        assert!(panel.draft_request(question.into()).is_none());
    }
    panel.origin.set(41);
    panel.pid.set(7);
    // Simulate an existing Escape registration, and send only to the
    // test channel. No controller, worker or provider receives these events.
    panel.escape.set(true);
    panel.command(RUN);
    panel.submit();
    assert!(panel.busy.get() && panel.voice_draft.borrow().is_none());
    panel.reply(Reply::Hide);
    edit("Typed next");
    panel.escape.set(true);
    panel.submit();
    panel.reply(Reply::Hide);
    review();
    edit("Changed");
    edit(question);
    assert!(matches!(
        panel.draft_request(question.into()),
        Some(Request::Submit { .. })
    ));
    review();
    panel.stage_draft(Reply::Suggest(question.into()));
    assert!(matches!(
        panel.draft_request(question.into()),
        Some(Request::Submit { .. })
    ));
    review();
    panel.dismiss();
    assert!(panel.voice_draft.borrow().is_none());
    panel.origin.set(0);
    panel.pid.set(0);
}
