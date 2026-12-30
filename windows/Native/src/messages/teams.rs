//! Read only visible Teams sidebar names and composer IDs. The isolated helper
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

const MISSING: &str = "Open the Chat tab in Teams and scroll to the person's direct chat.";
const AMBIGUOUS: &str =
    "More than one Teams chat could match. Use the full name or open just that direct chat.";
const CHANGED: &str = "The Teams chat or account changed. Nothing was written.";

struct Snapshot {
    workspace: [u8; 32],
    scope: String,
    active: String,
    editor: Option<String>,
    rows: Vec<(String, String)>,
}

impl Snapshot {
    fn new(title: &str, rows: Vec<(String, String)>, editor: Option<String>) -> Option<Self> {
        let fields = title.split(" | ").collect::<Vec<_>>();
        let ["Chat", name, org, account, "Microsoft Teams"] = fields.as_slice() else {
            return None;
        };
        if org.trim().is_empty() || account.trim().is_empty() {
            return None;
        }
        Some(Self {
            workspace: Sha256::digest(format!("{org} | {account}")).into(),
            scope: format!("{:X}", Sha256::digest(title.as_bytes())),
            active: (*name).to_owned(),
            rows,
            editor,
        })
    }

    fn unique(&self, requested: &str) -> Result<(&str, &str), String> {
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
        selected.ok_or_else(|| MISSING.into())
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
    let Ok((id, person)) = snapshot.unique(&snapshot.active) else {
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
        let query = |kind: UIA_CONTROLTYPE_ID, labels: bool| {
            let filter = client.CreateAndConditionFromNativeArray(&[
                Some(client.CreatePropertyCondition(UIA_ControlTypePropertyId, &kind.0.into())?),
                Some(client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?),
                Some(client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?),
                Some(client.CreatePropertyCondition(UIA_IsEnabledPropertyId, &true.into())?),
            ])?;
            let cache = client.CreateCacheRequest()?;
            cache.AddProperty(UIA_AutomationIdPropertyId)?;
            if labels {
                cache.AddProperty(UIA_NamePropertyId)?;
            }
            root.FindAllBuildCache(TreeScope_Descendants, &filter, &cache)
        };
        let items = query(UIA_TreeItemControlTypeId, true)?;
        let count = items.Length()?;
        if !(0..=200).contains(&count) {
            return Err(E_FAIL.into());
        }
        let mut rows = Vec::new();
        for i in 0..count {
            let item = items.GetElement(i)?;
            let id = item.CachedAutomationId()?.to_string();
            if id.starts_with("menur") {
                rows.push((id, item.CachedName()?.to_string()));
            }
        }
        let edits = query(UIA_EditControlTypeId, false)?;
        let count = edits.Length()?;
        if !(0..=64).contains(&count) {
            return Err(E_FAIL.into());
        }
        let mut editor = None;
        for i in 0..count {
            let id = edits.GetElement(i)?.CachedAutomationId()?.to_string();
            if id.starts_with("new-message-") && editor.replace(id).is_some() {
                return Err(E_FAIL.into());
            }
        }
        if root.CurrentName()? != title {
            return Err(E_FAIL.into());
        }
        Ok(Snapshot::new(&title, rows, editor))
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
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        if remaining == 0 {
            return Err(MISSING.into());
        }
        if !first {
            std::thread::sleep(Duration::from_millis(65));
        }
        first = false;
        barrier.check()?;
        screen::observe(
            target.window,
            target.pid,
            remaining.min(1400) as u64,
            snapshot,
        )?
        .ok_or_else(|| MISSING.into())
    };
    resolve(target, &req.recipient, dispatch, &mut read)
}

fn resolve(
    target: &Target,
    requested: &str,
    dispatch: &mut impl FnMut(Value) -> Result<Value, String>,
    read: &mut impl FnMut() -> Result<Snapshot, String>,
) -> Result<Value, String> {
    let snap = read()?;
    let (row, name) = snap.unique(requested)?;
    if snap.active == name {
        return bound(target, &snap, name);
    }
    dispatch(
        json!({"teams_select":{"window":target.window,"pid":target.pid,"recipient":name,"row":row,"scope":snap.scope}}),
    )?;
    // Only observation is retried while Teams updates its window. The
    // original account, exact selected name and first-name uniqueness
    // must all survive the transition.
    loop {
        let next = read()?;
        if next.workspace != snap.workspace {
            return Err(CHANGED.into());
        }
        if next.active == name && next.editor.is_some() {
            if next.unique(requested)?.1 != name {
                return Err(CHANGED.into());
            }
            return bound(target, &next, name);
        }
    }
}

fn bound(target: &Target, snap: &Snapshot, name: &str) -> Result<Value, String> {
    let editor = snap
        .editor
        .as_deref()
        .ok_or("Open the Teams conversation and check that the message box is visible.")?;
    Ok(
        json!({"window":target.window,"pid":target.pid,"recipient":name,"scope":snap.scope,"editor":editor}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(snap.unique("JOHAN").unwrap(), ("menur0", "Johan Example"));
        assert_eq!(snap.unique("a\u{030a}se").unwrap().1, "Åse Nord");
        assert!(snap.unique("Joh").is_err());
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
        assert_eq!(snap.unique("Johan").unwrap(), ("menur0", "Johan Nord"));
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
        assert_eq!(english.unique("Johan Nord").unwrap().1, "Johan Nord");
    }

    #[test]
    fn selection_is_once_and_only_observations_are_retried() {
        let make = |active: &str| chat(active, "A", &["Chat Johan Example Tilgjengelig"]);
        let mut frames = [
            make("Other Person"),
            make("Other Person"),
            make("Johan Example"),
        ]
        .into_iter();
        let mut calls = vec![];
        let bound = resolve(
            &target(),
            "Johan",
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
        let already_open = resolve(&target(), "Johan", &mut |_| panic!(), &mut || {
            Ok(make("Johan Example"))
        })
        .unwrap();
        assert_eq!(bound, already_open);
    }

    #[test]
    fn a_changed_account_or_a_new_ambiguous_match_blocks_placement() {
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
                    "Johan",
                    &mut |action| {
                        assert!(action.get("teams_select").is_some());
                        calls += 1;
                        Ok(json!({"seq":1}))
                    },
                    &mut || Ok(frames.next().unwrap())
                )
                .is_err()
            );
            assert_eq!(calls, 1);
        }
    }
}
