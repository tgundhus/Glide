//! The Apps tab owns these two subviews. Edits affect the private draft only.
use super::*;
use crate::aliases::{self, Name, Scope};

pub(super) const NAMES: usize = 120;
pub(super) const IMPORT: usize = 121;
const BACK: usize = 122;
const PICK: usize = 123;
const REMOVE: usize = 124;
const KIND: usize = 125;
const HEARD: usize = 126;
const SPELLING: usize = 127;
const APPLY: usize = 128;
const HELP: usize = 129;
pub(super) const PROMPT: usize = 130;
pub(super) const INPUT: usize = 131;
const COPY: usize = 132;
const REVIEW: usize = 133;
const RESET: usize = 134;

const REQUEST: &str = r#"Return only JSON with up to 8 entries I explicitly confirmed in this conversation. Use only my own Gmail or Outlook inboxes and preferred spellings for contacts or apps. Do not guess, use tools or include messages, IDs or secrets. Replace the examples and use [] for missing lists.
{"mailboxes":[{"provider":"Gmail","address":"me@example.com"}],"names":[{"scope":"contact","alias":"Jon","name":"John"},{"scope":"app","alias":"Note pad","name":"Notepad"}]}"#;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Closed,
    Import,
    Edit(Option<usize>, Scope),
}

pub(super) fn enter(id: usize) -> Option<usize> {
    match id {
        HEARD | SPELLING => Some(APPLY),
        PROMPT => Some(COPY),
        INPUT => Some(REVIEW),
        _ => None,
    }
}

impl Panel<'_> {
    pub(super) fn close_editor(&self) {
        if self.editor.replace(Page::Closed) != Page::Closed {
            for id in [HEARD, SPELLING, INPUT] {
                self.set_text(id, "");
            }
        }
    }

    pub(super) fn vocabulary(&self) {
        self.item(
            BACK,
            [444, 402, 86, 34],
            "Back",
            Action,
            "Return to Apps without applying these fields.",
        );
        match self.editor.get() {
            Page::Closed => {}
            Page::Import => {
                self.caption(PROMPT, 59, "Optional prompt");
                self.item(
                    COPY,
                    [391, 59, 139, 34],
                    "Copy prompt",
                    Action,
                    "Copy a generic request for an assistant. Glide sends nothing.",
                );
                self.item(
                    PROMPT,
                    [29, 112, 492, 72],
                    REQUEST,
                    Field(1024, false),
                    "Ask an assistant you trust, or prepare your own JSON.",
                );
                self.caption(INPUT, 199, "Paste JSON");
                self.item(INPUT, [29, 246, 492, 65], "", Field(4097, false),
                    "Paste up to eight entries. Extra fields and conflicting spellings are rejected.");
                self.item(
                    REVIEW,
                    [350, 336, 180, 34],
                    "Review entries",
                    Primary,
                    "See all new names and inboxes before adding them.",
                );
            }
            Page::Edit(index, scope) => {
                self.item(
                    PICK,
                    [20, 66, 242, 34],
                    "Edit a saved spelling",
                    Choice,
                    "Select a spelling to change or remove.",
                );
                if index.is_some() {
                    self.item(
                        RESET,
                        [275, 66, 132, 34],
                        "New spelling",
                        Action,
                        "Clear the fields to add another spelling.",
                    );
                    self.item(
                        REMOVE,
                        [419, 66, 111, 34],
                        "Remove",
                        Action,
                        "Remove the selected spelling when you save.",
                    );
                }
                self.caption(KIND, 119, "For");
                self.item(
                    KIND,
                    [190, 119, 340, 34],
                    scope.label(),
                    Choice,
                    "Choose Contact or App.",
                );
                self.caption(HEARD, 168, "What Glide heard");
                self.item(
                    HEARD,
                    [199, 176, 322, 19],
                    "",
                    Field(49, false),
                    "A nickname or misheard name.",
                );
                self.caption(SPELLING, 216, "Preferred spelling");
                self.item(
                    SPELLING,
                    [199, 224, 322, 19],
                    "",
                    Field(49, false),
                    "The spelling to suggest to local speech recognition.",
                );
                self.item(HELP, [20, 271, 510, 54],
                    "Whisper uses preferred spellings as hints. Glide still verifies the app or recipient.",
                    Note, "");
                self.item(
                    APPLY,
                    [359, 336, 171, 34],
                    if index.is_some() {
                        "Update spelling"
                    } else {
                        "Add spelling"
                    },
                    Primary,
                    "Review your changes in Apps, then choose Save.",
                );
            }
        }
    }

    fn finish_editor(&self, message: &str) {
        self.close_editor();
        self.note(message);
        self.refresh();
        self.focus(if message.is_empty() { NAMES } else { SAVE });
    }

    pub(super) fn vocabulary_command(&self, id: usize) {
        if self.flag("AnonymousMode") {
            return;
        }
        match id {
            NAMES | IMPORT | RESET => {
                self.stop_background();
                self.close_editor();
                self.editor.set(if id == IMPORT {
                    Page::Import
                } else {
                    Page::Edit(None, Scope::Contact)
                });
                self.note("");
                self.refresh();
                self.focus(if id == IMPORT { INPUT } else { HEARD });
            }
            BACK => self.finish_editor(""),
            COPY if self.editor.get() == Page::Import => {
                // SAFETY: the selected text is the static prompt in our own
                // read-only control. No private data enters the clipboard.
                unsafe {
                    let prompt = self.child(PROMPT);
                    SendMessageW(prompt, EM_SETSEL, 0, -1);
                    SendMessageW(prompt, WM_COPY, 0, 0);
                }
                self.note("Paste the prompt into an assistant you trust.");
            }
            REVIEW if self.editor.get() == Page::Import => {
                let proposal = aliases::review(&self.draft.borrow(), &self.text(INPUT));
                match proposal {
                    Err(reason) => self.note(reason),
                    Ok(preview) => {
                        if !self.confirm(&format!(
                            "Add these entries to Apps?\n\n{}\nChoose Save to keep them or Cancel to discard changes.", preview.text
                        )) {
                            return;
                        }
                        let result = preview.stage(&mut self.draft.borrow_mut());
                        match result {
                            Ok(()) => self.finish_editor("Save to keep the approved entries."),
                            Err(reason) => self.note(reason),
                        }
                    }
                }
            }
            _ => {
                let Page::Edit(index, scope) = self.editor.get() else {
                    return;
                };
                match id {
                    PICK => {
                        let names = match aliases::saved(&self.draft.borrow()) {
                            Ok(names) if !names.is_empty() => names,
                            Ok(_) => return self.note("No spellings saved yet."),
                            Err(reason) => return self.note(reason),
                        };
                        let labels = names
                            .iter()
                            .map(|n| format!("{} → {}", n.alias, n.name))
                            .collect::<Vec<_>>();
                        if let Some(i) = self.select(id, &labels) {
                            self.editor.set(Page::Edit(Some(i), names[i].scope));
                            self.set_text(HEARD, &names[i].alias);
                            self.set_text(SPELLING, &names[i].name);
                            self.note("");
                            self.refresh();
                            self.focus(SPELLING);
                        }
                    }
                    KIND => {
                        if let Some(i) =
                            self.select(id, &[Scope::Contact.label(), Scope::App.label()])
                        {
                            self.editor.set(Page::Edit(
                                index,
                                if i == 0 { Scope::Contact } else { Scope::App },
                            ));
                            self.refresh();
                        }
                    }
                    APPLY | REMOVE => {
                        let item = (id == APPLY).then(|| Name {
                            scope,
                            alias: self.text(HEARD),
                            name: self.text(SPELLING),
                        });
                        let result = aliases::edit(&mut self.draft.borrow_mut(), index, item);
                        match result {
                            Ok(()) => self.finish_editor("Save to keep spelling changes."),
                            Err(reason) => self.note(reason),
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_stages_only_explicit_changes_and_clears_unsaved_text() {
        for commit in [false, true] {
            let mut profile = json!({"Unrelated": 42});
            with_panel(&mut profile, Path::new(""), |ui| {
                ui.command(APPS);
                ui.command(IMPORT);
                let input = "{\r\n  \"names\": []\r\n}";
                ui.set_text(INPUT, input);
                assert!(ui.text(INPUT).contains("names"));
                ui.command(SAVE);
                assert!(ui.exit.get().is_none());
                ui.command(BACK);
                assert!(ui.text(INPUT).is_empty());
                ui.command(NAMES);
                ui.set_text(HEARD, "Ase");
                ui.set_text(SPELLING, "Åse");
                ui.command(APPLY);
                assert!(ui.text(HEARD).is_empty());
                assert!(ui.text(SPELLING).is_empty());
                assert_eq!(aliases::spellings(&ui.draft.borrow()), ["Åse"]);
                ui.command(if commit { SAVE } else { CANCEL });
                Ok(ui.exit.get() == Some(true))
            })
            .unwrap();
            assert_eq!(profile["Unrelated"], 42);
            assert_eq!(aliases::spellings(&profile).len(), usize::from(commit));
        }
    }
}
