//! Read Teams sidebar names, visibility and composer IDs. The isolated helper
//! independently verifies the selected tab, renderer, full header, row and
//! editor, and checks the editor text before and after every write.
use super::{Barrier, Request, same_person};
use crate::{catalog::Target, screen};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::E_FAIL, UI::Accessibility::*};
use windows::core::Result as ComResult;

#[path = "../../../Executor/src/teams/status.rs"]
mod status;
#[path = "../../../Executor/src/teams/view.rs"]
mod view;

const MISSING: &str = "Open the Chat tab in Teams and scroll to the person's direct chat.";
const AMBIGUOUS: &str =
    "More than one Teams chat could match. Use the full name or open just that direct chat.";
const CHANGED: &str = "The Teams chat or account changed. Nothing was written.";
pub(super) const FULL_NAME: &str =
    "Use the full name to send, or bring the person's Teams chat to the front.";

// The visible sidebar is only a subset of the account. A first name may
// refer to the user's current DM, but cannot authorize switching chats to send.
pub(super) fn needs_current(req: &Request) -> bool {
    req.send && !req.recipient.contains(' ')
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    workspace: [u8; 32],
    scope: String,
    active: String,
    in_chat: bool,
    offscreen: Vec<String>,
    editor: Option<String>,
    rows: Vec<(String, String)>,
}

impl Snapshot {
    fn new(title: &str, rows: Vec<(String, String)>, editor: Option<String>) -> Option<Self> {
        let (org, account, chat) = view::parse(title)?;
        Some(Self {
            workspace: Sha256::digest(format!("{org} | {account}")).into(),
            scope: format!("{:X}", Sha256::digest(title.as_bytes())),
            active: chat.unwrap_or_default().to_owned(),
            in_chat: chat.is_some(),
            offscreen: Vec::new(),
            rows,
            editor,
        })
    }

    fn unique(&self, requested: &str) -> Result<Option<(&str, &str)>, String> {
        static ROW: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^menur[a-z0-9]{1,32}$").unwrap());
        static GROUP: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)(?:, | (?:og|and|&|\+) )\S").unwrap());
        let prefix = format!("{} ", super::name_key(requested));
        let mut selected = None;
        for (id, label) in &self.rows {
            let Some(rest) = label.strip_prefix("Chat ") else {
                continue;
            };
            if !ROW.is_match(id) || !super::name_key(rest).starts_with(&prefix) {
                continue;
            }
            let header = rest
                .strip_suffix(" Utkast")
                .or_else(|| rest.strip_suffix(" Draft"))
                .unwrap_or(rest);
            let candidate = header
                .match_indices(' ')
                .find_map(|(i, _)| status::presence(&header[i + 1..]).then_some(&header[..i]));
            if GROUP.is_match(candidate.unwrap_or(header)) {
                continue;
            }
            // Unknown status could be another match. Never rank it below a
            // known person or a previously selected first name.
            let name = candidate
                .filter(|name| super::person(name))
                .ok_or(AMBIGUOUS)?;
            if !same_person(name, requested) {
                continue;
            }
            if selected.replace((id.as_str(), name)).is_some() {
                return Err(AMBIGUOUS.into());
            }
        }
        Ok(selected)
    }
}

// Background spelling hints use the same identity rules as active commands,
// with an additional exact header-to-sidebar check. No editor is accessed.
pub(crate) fn verified_teams_header(
    title: &str,
    header: &str,
    rows: Vec<(String, String)>,
) -> bool {
    let Some(snapshot) = Snapshot::new(title, rows, None) else {
        return false;
    };
    let Ok(Some((id, person))) = snapshot.unique(&snapshot.active) else {
        return false;
    };
    if person != snapshot.active || !header.starts_with(&format!("{person} ")) {
        return false;
    }
    let expected = format!("Chat {header}");
    snapshot.rows.iter().any(|(key, label)| {
        let clean = label
            .strip_suffix(" Utkast")
            .or_else(|| label.strip_suffix(" Draft"))
            .unwrap_or(label);
        key == id && clean == expected
    })
}

fn snapshot(view: &screen::View) -> ComResult<Option<Snapshot>> {
    // SAFETY: screen::observe owns this MTA and verifies the live, foreground
    // root on either side. Bounded cached queries return no message content.
    unsafe {
        let client = &view.client;
        let root = &view.root;
        let title = root.CurrentName()?.to_string();
        let Some(mut snap) = Snapshot::new(&title, Vec::new(), None) else {
            return Ok(None);
        };
        if !snap.in_chat {
            return Ok(Some(snap));
        }
        // Search the exposed sidebar tree locally, including rows outside the
        // viewport. Never type into a search box or enumerate message bodies.
        let query = |kind: UIA_CONTROLTYPE_ID, labels: bool| {
            let mut conditions = vec![
                Some(client.CreatePropertyCondition(UIA_ControlTypePropertyId, &kind.0.into())?),
                Some(client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?),
                Some(client.CreatePropertyCondition(UIA_IsEnabledPropertyId, &true.into())?),
            ];
            if !labels {
                conditions.push(Some(
                    client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
                ));
            }
            let filter = client.CreateAndConditionFromNativeArray(&conditions)?;
            let cache = client.CreateCacheRequest()?;
            cache.AddProperty(UIA_AutomationIdPropertyId)?;
            if labels {
                cache.AddProperty(UIA_NamePropertyId)?;
                cache.AddProperty(UIA_IsOffscreenPropertyId)?;
            }
            root.FindAllBuildCache(TreeScope_Descendants, &filter, &cache)
        };
        let items = query(UIA_TreeItemControlTypeId, true)?;
        let count = items.Length()?;
        if !(0..=512).contains(&count) {
            return Err(E_FAIL.into());
        }
        for i in 0..count {
            let item = items.GetElement(i)?;
            let id = item.CachedAutomationId()?.to_string();
            if id.starts_with("menur") {
                if item.CachedIsOffscreen()?.as_bool() {
                    snap.offscreen.push(id.clone());
                }
                snap.rows.push((id, item.CachedName()?.to_string()));
            }
        }
        let edits = query(UIA_EditControlTypeId, false)?;
        let count = edits.Length()?;
        if !(0..=64).contains(&count) {
            return Err(E_FAIL.into());
        }
        for i in 0..count {
            let id = edits.GetElement(i)?.CachedAutomationId()?.to_string();
            if id.starts_with("new-message-") && snap.editor.replace(id).is_some() {
                return Err(E_FAIL.into());
            }
        }
        if root.CurrentName()? != title {
            return Err(E_FAIL.into());
        }
        Ok(Some(snap))
    }
}

pub(super) fn locate(
    target: &Target,
    req: &Request,
    dispatch: &mut impl FnMut(Value) -> Result<Value, String>,
    barrier: Barrier<'_>,
) -> Result<Value, String> {
    let deadline = Instant::now() + Duration::from_millis(3600);
    let mut first = true;
    let mut read = || {
        barrier.check()?;
        if !first {
            std::thread::sleep(
                Duration::from_millis(65).min(deadline.saturating_duration_since(Instant::now())),
            );
            barrier.check()?;
        }
        first = false;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        if remaining == 0 {
            return Err(MISSING.into());
        }
        screen::observe(
            target.window,
            target.pid,
            remaining.min(1400) as u64,
            snapshot,
        )
    };
    resolve(target, req, dispatch, &mut read)
}

fn resolve(
    target: &Target,
    req: &Request,
    dispatch: &mut impl FnMut(Value) -> Result<Value, String>,
    read: &mut impl FnMut() -> Result<Option<Snapshot>, String>,
) -> Result<Value, String> {
    let mut workspace = None;
    let mut selected: Option<String> = None;
    let mut tab_source = None;
    let mut in_chat = false;
    let mut revealed: Option<String> = None;
    let mut pinned: Option<(String, String)> = None;
    let mut current_scope = None;
    let mut misses = 0;
    let mut previous_miss = None;
    // Only read() can be retried. Its single deadline covers the shell,
    // partially loaded sidebar, selection transition and missing composer.
    loop {
        let Some(snap) = read()? else {
            if needs_current(req) {
                return Err(FULL_NAME.into());
            }
            continue;
        };
        if *workspace.get_or_insert(snap.workspace) != snap.workspace
            || current_scope
                .as_ref()
                .is_some_and(|scope| scope != &snap.scope)
        {
            return Err(CHANGED.into());
        }
        if !snap.in_chat {
            if needs_current(req) {
                return Err(FULL_NAME.into());
            }
            if in_chat
                || tab_source
                    .as_ref()
                    .is_some_and(|scope| scope != &snap.scope)
            {
                return Err(CHANGED.into());
            }
            if tab_source.is_none() {
                dispatch(json!({"teams_chat_tab":{
                    "window":target.window, "pid":target.pid, "scope":snap.scope
                }}))?;
                tab_source = Some(snap.scope);
            }
            continue;
        }
        in_chat = true;
        if selected.as_ref().is_some_and(|source| {
            snap.scope != *source && pinned.as_ref().is_none_or(|(_, name)| snap.active != *name)
        }) || selected.is_none() && revealed.as_ref().is_some_and(|scope| *scope != snap.scope)
        {
            return Err(CHANGED.into());
        }
        let requested = if needs_current(req) {
            if !super::person(&snap.active) || !same_person(&snap.active, &req.recipient) {
                return Err(FULL_NAME.into());
            }
            current_scope.get_or_insert_with(|| snap.scope.clone());
            &snap.active
        } else {
            &req.recipient
        };
        let Some((row, name)) = snap.unique(requested)? else {
            // A populated, stable chat with no match should not spend the
            // entire cold-start budget repeatedly scanning the same list.
            if selected.is_none()
                && revealed.is_none()
                && snap.editor.is_some()
                && !snap.rows.is_empty()
            {
                misses = if previous_miss.as_ref() == Some(&snap) {
                    misses + 1
                } else {
                    1
                };
                previous_miss = Some(snap);
                if misses == 4 {
                    return Err(MISSING.into());
                }
            }
            continue;
        };
        // A same-name replacement during reveal, selection or editor load
        // cannot inherit the original direct chat's destination.
        let (id, prior) = pinned.get_or_insert_with(|| (row.to_owned(), name.to_owned()));
        if id != row || prior != name {
            return Err(CHANGED.into());
        }
        if snap.offscreen.iter().any(|id| id == row) {
            if revealed.is_none() && selected.is_none() {
                dispatch(json!({"teams_reveal":{
                    "window":target.window,"pid":target.pid,"recipient":name,"row":row,"scope":snap.scope
                }}))?;
                revealed = Some(snap.scope);
            }
            continue;
        }
        if snap.active == name {
            if let Some(editor) = &snap.editor {
                return Ok(
                    json!({"window":target.window,"pid":target.pid,"recipient":name,"row":row,
                    "scope":snap.scope,"editor":editor}),
                );
            }
            current_scope = Some(snap.scope);
        } else if selected.is_none() {
            if current_scope.is_some() {
                return Err(CHANGED.into());
            }
            dispatch(
                json!({"teams_select":{"window":target.window,"pid":target.pid,"recipient":name,"row":row,"scope":snap.scope}}),
            )?;
            selected = Some(snap.scope);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{direct, intent};
    fn chat(active: &str, account: &str, rows: &[&str]) -> Snapshot {
        let title = format!("Chat | {active} | Organization | {account} | Microsoft Teams");
        let rows = rows
            .iter()
            .enumerate()
            .map(|(i, label)| (format!("menur{i}"), label.to_string()))
            .collect();
        Snapshot::new(&title, rows, Some("new-message-test".into())).unwrap()
    }
    fn target() -> Target {
        Target {
            window: 11,
            pid: 22,
            process: "ms-teams".into(),
        }
    }

    fn calendar() -> Snapshot {
        Snapshot::new(
            "Kalender | Organization | A | Microsoft Teams",
            vec![],
            None,
        )
        .unwrap()
    }

    fn hidden() -> Snapshot {
        let mut snap = chat("Another Person", "A", &["Chat Johan Example Borte"]);
        snap.offscreen.push("menur0".into());
        snap
    }

    #[test]
    fn calendar_opens_chat_once_then_reveals_and_selects_the_exact_row() {
        let req = intent::parse("Skriv til Johan på Teams: «Hei!»").unwrap();
        let row = "Chat Johan Example Borte";
        let mut frames = [
            calendar(),
            calendar(),
            hidden(),
            hidden(),
            chat("Another Person", "A", &[row]),
            chat("Another Person", "A", &[row]),
            chat("Johan Example", "A", &[row]),
        ]
        .into_iter();
        let mut calls = Vec::new();
        let bound = resolve(
            &target(),
            &req,
            &mut |action| {
                calls.push(action);
                Ok(json!({"seq":1}))
            },
            &mut || Ok(frames.next()),
        )
        .unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0]["teams_chat_tab"]["scope"], calendar().scope);
        assert_eq!(calls[1]["teams_reveal"]["recipient"], "Johan Example");
        assert_eq!(calls[1]["teams_reveal"]["row"], "menur0");
        assert_eq!(calls[1]["teams_reveal"], calls[2]["teams_select"]);
        assert!(
            calls
                .iter()
                .all(|action| !action.to_string().contains("Hei"))
        );
        assert_eq!(bound["recipient"], "Johan Example");
        assert_eq!(bound["row"], calls[2]["teams_select"]["row"]);
    }

    #[test]
    fn a_same_name_replacement_cannot_inherit_a_pending_teams_destination() {
        let req = intent::parse("Send to Johan Example in Teams: Hi").unwrap();
        let row = "Chat Johan Example Available";
        for active in ["Another Person", "Johan Example"] {
            let mut first = chat(active, "A", &[row]);
            if active == "Johan Example" {
                first.editor = None;
            }
            let replacement = chat("Johan Example", "A", &["Chat Another Person Away", row]);
            let mut frames = [first, replacement].into_iter();
            let mut actions = 0;
            let result = resolve(
                &target(),
                &req,
                &mut |action| {
                    assert_eq!(action["teams_select"]["row"], "menur0");
                    actions += 1;
                    Ok(json!({"seq": 1}))
                },
                &mut || Ok(Some(frames.next().unwrap())),
            );
            assert_eq!(result, Err(CHANGED.into()));
            assert_eq!(actions, usize::from(active != "Johan Example"));
        }
    }

    #[test]
    fn offscreen_names_participate_in_ambiguity_before_navigation() {
        let req = intent::parse("Write to Johan in Teams: Hello").unwrap();
        let mut snap = hidden();
        snap.rows
            .push(("menur1".into(), "Chat Johan Other Available".into()));
        let mut frame = Some(snap);
        assert_eq!(
            resolve(&target(), &req, &mut |_| panic!(), &mut || Ok(frame.take())),
            Err(AMBIGUOUS.into())
        );
    }

    #[test]
    fn first_name_send_never_opens_a_different_view() {
        let req = intent::parse("Send til Johan på Teams: Hei").unwrap();
        assert_eq!(
            resolve(&target(), &req, &mut |_| panic!(), &mut || Ok(Some(
                calendar()
            ))),
            Err(FULL_NAME.into())
        );
    }

    #[test]
    fn account_or_row_change_after_reveal_aborts_before_selection() {
        let req = intent::parse("Write to Johan in Teams: Hello").unwrap();
        let mut remounted = chat("Another Person", "A", &["Chat Johan Example Borte"]);
        remounted.rows[0].0 = "menur1".into();
        for (first, changed) in [
            (
                calendar(),
                chat("Another Person", "B", &["Chat Johan Example Borte"]),
            ),
            (
                hidden(),
                chat("Another Person", "B", &["Chat Johan Example Borte"]),
            ),
            (
                hidden(),
                chat("Another Person", "A", &["Chat Johan Other Borte"]),
            ),
            (hidden(), remounted),
        ] {
            let mut frames = [first, changed].into_iter();
            let mut actions = 0;
            let result = resolve(
                &target(),
                &req,
                &mut |_| {
                    actions += 1;
                    Ok(json!({"seq":1}))
                },
                &mut || Ok(Some(frames.next().unwrap())),
            );
            assert_eq!(result, Err(CHANGED.into()));
            assert_eq!(actions, 1);
        }
    }

    #[test]
    fn stable_missing_contact_stops_early_and_uncertain_navigation_is_not_retried() {
        let req = intent::parse("Write to Johan in Teams: Hello").unwrap();
        let mut reads = 0;
        let missing = resolve(&target(), &req, &mut |_| panic!(), &mut || {
            reads += 1;
            assert!(reads <= 4);
            Ok(Some(chat(
                "Another Person",
                "A",
                &["Chat Another Person Available"],
            )))
        });
        assert_eq!(missing, Err(MISSING.into()));
        for snap in [calendar(), hidden()] {
            let mut frame = Some(snap);
            let mut calls = 0;
            let result = resolve(
                &target(),
                &req,
                &mut |_| {
                    calls += 1;
                    Err("uncertain".into())
                },
                &mut || Ok(Some(frame.take().unwrap())),
            );
            assert_eq!(calls, 1);
            assert_eq!(result, Err("uncertain".into()));
        }
    }

    #[test]
    fn visible_direct_people_are_matched_without_guessing() {
        let snap = chat(
            "Other Person",
            "A",
            &[
                "Chat Johan Example Borte Utkast",
                "Chat Johan Example og Kari Nord Borte",
                "Chat Johanna Example Away",
                "Chat Johan-Erik Example Away",
                "Chat Åse Nord Available Draft",
            ],
        );
        assert_eq!(
            snap.unique("JOHAN").unwrap(),
            Some(("menur0", "Johan Example"))
        );
        assert_eq!(
            snap.unique("a\u{030a}se").unwrap(),
            Some(("menur4", "Åse Nord"))
        );
        assert_eq!(snap.unique("Joh").unwrap(), None);
        for second in [
            "Chat Johan Other Busy",
            "Chat Johan Example Unknown",
            "Chat Johan Other Unknown",
            "Chat Johan Example Busy",
        ] {
            let extra = chat(
                "Johan Example",
                "A",
                &["Chat Johan Example Available", second],
            );
            assert!(extra.unique("Johan").is_err());
        }
        assert!(Snapshot::new("Chat | Name | Unknown", vec![], None).is_none());
    }

    #[test]
    fn external_badges_are_status_only_and_duplicate_names_still_block() {
        let row = "Chat Johan Nord Ekstern og ukjent Frakoblet Utkast";
        let other = "Chat Johan Nord og Kari Sør Ekstern og ukjent Tilgjengelig";
        let snap = chat("Other Person", "A", &[row, other]);
        assert_eq!(
            snap.unique("Johan").unwrap(),
            Some(("menur0", "Johan Nord"))
        );
        assert!(
            chat("Other Person", "A", &[row, "Chat Johan Nord Available"])
                .unique("Johan")
                .is_err()
        );
        let english = chat(
            "Other Person",
            "A",
            &["Chat Johan Nord External and unknown Away"],
        );
        assert_eq!(
            english.unique("Johan Nord").unwrap(),
            Some(("menur0", "Johan Nord"))
        );
    }

    #[test]
    fn selection_is_once_and_only_observations_are_retried() {
        let make = |active: &str| chat(active, "A", &["Chat Johan Example Tilgjengelig"]);
        let req = intent::parse("Skriv til Johan på Teams: «Hei, hvordan går det?»").unwrap();
        let mut loading = make("Johan Example");
        loading.editor = None;
        let mut frames = [
            None,
            Some(chat("Other Person", "A", &[])),
            Some(make("Other Person")),
            Some(make("Other Person")),
            Some(loading),
            Some(make("Johan Example")),
        ]
        .into_iter();
        let mut calls = vec![];
        let bound = resolve(
            &target(),
            &req,
            &mut |action| {
                calls.push(action);
                Ok(json!({"seq":1}))
            },
            &mut || Ok(frames.next().unwrap()),
        )
        .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["teams_select"]["row"], "menur0");
        assert_eq!(bound["recipient"], "Johan Example");
        assert_eq!(bound["editor"], "new-message-test");
        assert_ne!(bound["scope"], calls[0]["teams_select"]["scope"]);
        let already_open = resolve(&target(), &req, &mut |_| panic!(), &mut || {
            Ok(Some(make("Johan Example")))
        })
        .unwrap();
        assert_eq!(bound, already_open);
        direct(&req, bound, true, &mut |action| {
            calls.push(action);
            Ok(json!({"seq":2}))
        })
        .unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1]["teams_draft"]["recipient"], "Johan Example");
        assert_eq!(
            calls[1]["teams_draft"]["row"],
            calls[0]["teams_select"]["row"]
        );
        assert_eq!(calls[1]["teams_draft"]["body"], "Hei, hvordan går det?");
    }

    #[test]
    fn first_name_send_requires_the_current_chat_even_with_one_visible_row() {
        let req = intent::parse("Send til Johan på Teams: «Hei!»").unwrap();
        assert!(needs_current(&req));
        let visible = "Chat Johan Example Available";
        for first in [None, Some(chat("Another Person", "A", &[visible]))] {
            let mut frames = [first].into_iter();
            assert_eq!(
                resolve(&target(), &req, &mut |_| panic!(), &mut || Ok(frames
                    .next()
                    .unwrap())),
                Err(FULL_NAME.into())
            );
        }
        // A second Johan is not a reason to redirect from the verified DM.
        let mut loading = chat("Johan Example", "A", &[visible]);
        loading.editor = None;
        let ready = chat("Johan Example", "A", &[visible, "Chat Johan West Away"]);
        let mut frames = [loading, ready].into_iter();
        let bound = resolve(&target(), &req, &mut |_| panic!(), &mut || {
            Ok(Some(frames.next().unwrap()))
        })
        .unwrap();
        assert_eq!(bound["recipient"], "Johan Example");
    }

    #[test]
    fn loading_pins_the_account_and_current_chat_before_the_editor_appears() {
        let req = intent::parse("Send to Johan in Teams: Hi").unwrap();
        for switched in [
            chat("Johan Example", "B", &["Chat Johan Example Available"]),
            chat("Johan West", "A", &["Chat Johan West Available"]),
        ] {
            let loading = chat("Johan Example", "A", &[]);
            let mut frames = [loading, switched].into_iter();
            assert_eq!(
                resolve(&target(), &req, &mut |_| panic!(), &mut || Ok(Some(
                    frames.next().unwrap()
                ))),
                Err(CHANGED.into())
            );
        }
    }

    #[test]
    fn cold_open_preserves_existing_draft_and_only_checks_the_chat() {
        let req = intent::parse("Open the chat with Johan Example in Teams").unwrap();
        let make = || chat("Johan Example", "A", &["Chat Johan Example Borte Utkast"]);
        let mut loading = make();
        loading.editor = None;
        let mut frames = [None, Some(loading), Some(make())].into_iter();
        let bound = resolve(&target(), &req, &mut |_| panic!(), &mut || {
            Ok(frames.next().unwrap())
        })
        .unwrap();
        let mut calls = Vec::new();
        direct(&req, bound, true, &mut |action| {
            calls.push(action);
            Ok(json!({"seq":1}))
        })
        .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["teams_check"]["recipient"], "Johan Example");
        assert_eq!(calls[0]["teams_check"]["row"], "menur0");
        assert!(calls[0]["teams_check"].get("body").is_none());
    }

    #[test]
    fn observation_stops_on_deadline_or_uncertain_selection() {
        let req = intent::parse("Send to Johan Example in Teams: Hello").unwrap();
        assert!(!needs_current(&req));
        let mut frames = [Ok(None), Err(MISSING.into())].into_iter();
        assert_eq!(
            resolve(&target(), &req, &mut |_| panic!(), &mut || frames
                .next()
                .unwrap()),
            Err(MISSING.into())
        );
        let ready = chat("Another Person", "A", &["Chat Johan Example Available"]);
        let mut frames = [ready].into_iter();
        let mut calls = 0;
        let err = resolve(
            &target(),
            &req,
            &mut |_| {
                calls += 1;
                Err("uncertain".into())
            },
            &mut || Ok(Some(frames.next().unwrap())),
        );
        assert_eq!(err, Err("uncertain".into()));
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_changed_account_or_a_new_ambiguous_match_blocks_placement() {
        let req = intent::parse("Skriv til Johan på Teams: Hei").unwrap();
        for second in [
            chat("Johan Example", "B", &["Chat Johan Example Away"]),
            chat(
                "Johan Example",
                "A",
                &["Chat Johan Example Away", "Chat Johan Other Busy"],
            ),
        ] {
            let mut frames = [
                chat("Other Person", "A", &["Chat Johan Example Away"]),
                second,
            ]
            .into_iter();
            let mut calls = 0;
            assert!(
                resolve(
                    &target(),
                    &req,
                    &mut |action| {
                        assert!(action.get("teams_select").is_some());
                        calls += 1;
                        Ok(json!({"seq":1}))
                    },
                    &mut || Ok(Some(frames.next().unwrap()))
                )
                .is_err()
            );
            assert_eq!(calls, 1);
        }
    }
}
