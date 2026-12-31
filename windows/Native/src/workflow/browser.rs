//! Evidence for a dependent step is local to this single shortcut. A successful
//! input receipt alone cannot establish which tab or document is now active.
use super::{Action, CHANGED, Target, cancelled, catalog, screen};
use crate::navigation::runtime_id;
use sha2::{Digest, Sha256};
use std::{
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::E_FAIL,
        System::Variant::{VT_BOOL, VT_R8},
        UI::Accessibility::*,
    },
    core::Result as Read,
};

const BEFORE: &str = "I couldn’t verify the starting tab and page. No shortcut was sent.";
const AFTER: &str =
    "Shortcut sent. I couldn’t verify the change, so I stopped before the next step.";

#[derive(Clone, Copy)]
enum Effect {
    Next,
    Previous,
    NewTab,
    Document,
    Scroll(bool),
    Zoom(bool),
}

impl Effect {
    fn for_key(key: &str) -> Option<Self> {
        Some(match key {
            "next_tab" => Self::Next,
            "previous_tab" => Self::Previous,
            "new_tab" => Self::NewTab,
            "back" | "forward" | "reload" => Self::Document,
            "scroll_down" => Self::Scroll(true),
            "scroll_up" => Self::Scroll(false),
            "zoom_in" => Self::Zoom(true),
            "zoom_out" => Self::Zoom(false),
            _ => return None,
        })
    }

    fn metric(self) -> Option<UIA_PROPERTY_ID> {
        match self {
            Self::Scroll(_) => Some(UIA_ScrollVerticalScrollPercentPropertyId),
            Self::Zoom(_) => Some(UIA_Transform2ZoomLevelPropertyId),
            _ => None,
        }
    }
}

#[derive(PartialEq)]
struct Snapshot {
    tabs: Vec<String>,
    selected: usize,
    document: Option<String>,
    metric: Option<f64>,
}

impl Snapshot {
    fn active_tab(&self) -> Option<&str> {
        let id = self.tabs.get(self.selected)?;
        (!id.is_empty()).then_some(id)
    }

    fn identity(&self) -> Option<[u8; 32]> {
        let mut digest = Sha256::new();
        for id in [self.active_tab()?, self.document.as_deref()?] {
            if id.is_empty() {
                return None;
            }
            digest.update((id.len() as u64).to_le_bytes());
            digest.update(id.as_bytes());
        }
        Some(digest.finalize().into())
    }

    fn confirms(&self, effect: Effect, after: &Self) -> bool {
        if self.document.is_none() || after.document.is_none() {
            return false;
        }
        let count = self.tabs.len();
        let changed_page = self.document != after.document;
        let same_tab = self.selected == after.selected;
        match effect {
            // Browsers can insert a tab next to its opener or at the end.
            Effect::NewTab => {
                changed_page
                    && after.tabs.len() == count + 1
                    && !self.tabs.contains(&after.tabs[after.selected])
                    && self.tabs[..after.selected] == after.tabs[..after.selected]
                    && self.tabs[after.selected..] == after.tabs[after.selected + 1..]
            }
            _ if self.tabs != after.tabs => false,
            Effect::Next => {
                changed_page && count > 1 && after.selected == (self.selected + 1) % count
            }
            Effect::Previous => {
                changed_page && count > 1 && after.selected == (self.selected + count - 1) % count
            }
            Effect::Document => same_tab && changed_page,
            Effect::Scroll(increase) | Effect::Zoom(increase) => {
                same_tab
                    && !changed_page
                    && self
                        .metric
                        .zip(after.metric)
                        .is_some_and(|(old, new)| if increase { new > old } else { new < old })
            }
        }
    }
}

// Keep runtime IDs inside the observation. Only the active tab and document
// identify the current context, regardless of other tabs opening or closing.
// Native tab strips may host a plain editor instead of a UIA document.
// Browser approvals always require both IDs. No labels or values are read.
pub(crate) fn tab_identity(target: &Target, browser: bool) -> Option<[u8; 32]> {
    screen::observe(target.window, target.pid, 700, move |view| {
        let snapshot = read_tabs(view, browser.then_some(Effect::Document))?;
        if browser {
            snapshot.identity().ok_or_else(|| E_FAIL.into())
        } else {
            let selected = snapshot.active_tab().ok_or(E_FAIL)?;
            Ok(Sha256::digest(selected.as_bytes()).into())
        }
    })
    .ok()
}

fn inspect(view: &screen::View, effect: Effect) -> Read<Snapshot> {
    let snapshot = read_tabs(view, Some(effect))?;
    screen::require(snapshot.document.is_some())?;
    Ok(snapshot)
}

fn read_tabs(view: &screen::View, effect: Option<Effect>) -> Read<Snapshot> {
    let mut tabs = Vec::new();
    let mut selected = None;
    let mut document = None;
    let mut metric = None;
    let mut stack = vec![(view.root.clone(), false, true)];
    let mut remaining = 384;
    // SAFETY: The bounded reader owns the UIA apartment. Only cached roles,
    // identities, visibility and selection/geometry are inspected. Never enter
    // a document, editor or password control, even when the page hosts tabs.
    unsafe {
        let all = view.client.CreateTrueCondition()?;
        let cache = view.client.CreateCacheRequest()?;
        for property in [
            UIA_ControlTypePropertyId,
            UIA_ProcessIdPropertyId,
            UIA_RuntimeIdPropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_BoundingRectanglePropertyId,
        ]
        .into_iter()
        .chain(effect.and_then(Effect::metric))
        {
            cache.AddProperty(property)?;
        }
        while let Some((item, renderer, root)) = stack.pop() {
            let mut page = renderer;
            if !root {
                if item.CachedIsPassword()?.as_bool() || item.CachedIsOffscreen()?.as_bool() {
                    continue;
                }
                let kind = item.CachedControlType()?;
                page |= item.CachedProcessId()? as u32 != view.pid;
                if kind == UIA_DocumentControlTypeId {
                    let Some(effect) = effect else { continue };
                    let bounds = item.CachedBoundingRectangle()?;
                    if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
                        continue;
                    }
                    screen::require(document.is_none())?;
                    document = Some(runtime_id(&item)?);
                    if let Some(property) = effect.metric() {
                        let value = item.GetCachedPropertyValueEx(property, true)?;
                        screen::require(value.vt() == VT_R8)?;
                        let number = f64::try_from(&value)?;
                        screen::require(
                            number.is_finite()
                                && match effect {
                                    Effect::Scroll(_) => (0.0..=100.0).contains(&number),
                                    _ => number > 0.0,
                                },
                        )?;
                        metric = Some(number);
                    }
                    continue;
                }
                if !page && kind == UIA_TabItemControlTypeId {
                    let id = runtime_id(&item)?;
                    screen::require(!tabs.contains(&id))?;
                    let state =
                        item.GetCachedPropertyValueEx(UIA_SelectionItemIsSelectedPropertyId, true)?;
                    screen::require(state.vt() == VT_BOOL)?;
                    if bool::try_from(&state)? {
                        screen::require(selected.replace(tabs.len()).is_none())?;
                    }
                    tabs.push(id);
                    continue;
                }
                let container = [
                    UIA_PaneControlTypeId,
                    UIA_GroupControlTypeId,
                    UIA_CustomControlTypeId,
                ]
                .contains(&kind)
                    || (!page
                        && [
                            UIA_TabControlTypeId,
                            UIA_ToolBarControlTypeId,
                            UIA_TitleBarControlTypeId,
                        ]
                        .contains(&kind));
                if !container {
                    continue;
                }
            }
            screen::check(view.hwnd, view.pid, view.deadline)?;
            let children = item.FindAllBuildCache(TreeScope_Children, &all, &cache)?;
            let count = children.Length()?;
            screen::require((0..=remaining).contains(&count))?;
            remaining -= count;
            // Visit grouped tabs in their UIA order, interleaved with direct tabs.
            for index in (0..count).rev() {
                stack.push((children.GetElement(index)?, page, false));
            }
        }
    }
    Ok(Snapshot {
        tabs,
        selected: selected.ok_or(E_FAIL)?,
        document,
        metric,
    })
}

fn verified(
    effect: Effect,
    stop: &AtomicBool,
    mut observe: impl FnMut(u64) -> Result<Option<Snapshot>, String>,
    send: impl FnOnce() -> Result<(), String>,
) -> Result<String, String> {
    cancelled(stop)?;
    let before = observe(700)?.ok_or(BEFORE)?;
    cancelled(stop)?;
    if matches!(effect, Effect::Next | Effect::Previous) && before.tabs.len() < 2 {
        return Err("I couldn’t verify another tab. No shortcut was sent.".into());
    }
    send()?;
    let deadline = Instant::now() + Duration::from_millis(1800);
    let mut previous = None;
    loop {
        cancelled(stop)?;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if remaining == 0 {
            return Err(AFTER.into());
        }
        let current = observe(remaining.min(500))?;
        cancelled(stop)?;
        if Instant::now() >= deadline {
            return Err(AFTER.into());
        }
        // Tab selection and the displayed document can update independently.
        // Require the same completed transition twice before handing off.
        if let Some(after) = current.as_ref() {
            if before.confirms(effect, after) {
                if previous.as_ref() == Some(after) {
                    return Ok("Browser change verified.".into());
                }
            } else if before.tabs[before.selected] != after.tabs[after.selected]
                && before.document != after.document
            {
                // A different destination is evidence to stop, even if the
                // user subsequently navigates to the expected tab by hand.
                return Err(AFTER.into());
            }
        }
        previous = current;
        thread::sleep(Duration::from_millis(25));
    }
}

pub(super) fn run(
    target: &Target,
    key: &str,
    next: Option<&Action>,
    stop: &AtomicBool,
    send: impl FnOnce() -> Result<(), String>,
) -> Result<String, String> {
    cancelled(stop)?;
    if !matches!(
        next,
        Some(Action::Browser(_) | Action::Click(_) | Action::Point(_) | Action::Note(_))
    ) {
        send()?;
        return Ok("Shortcut sent.".into());
    }
    let effect = Effect::for_key(key)
        .ok_or("Use this shortcut on its own. I can’t verify it in a sequence.")?;
    let observe = |timeout| {
        if !catalog::browser(target) {
            return Err(CHANGED.into());
        }
        let snapshot = screen::observe(target.window, target.pid, timeout, move |view| {
            inspect(view, effect)
        });
        if !catalog::browser(target) {
            return Err(CHANGED.into());
        }
        Ok(snapshot.ok())
    };
    verified(effect, stop, observe, send)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(tabs: &str, selected: usize, page: &str) -> Snapshot {
        Snapshot {
            tabs: tabs.chars().map(|id| id.to_string()).collect(),
            selected,
            document: Some(page.into()),
            metric: None,
        }
    }

    #[test]
    fn identity_follows_the_active_tab_and_document_only() {
        let active = snapshot("abc", 1, "one").identity().unwrap();
        assert_eq!(snapshot("bx", 0, "one").identity(), Some(active));
        assert_ne!(snapshot("abc", 0, "one").identity().unwrap(), active);
        assert_ne!(snapshot("abc", 1, "two").identity().unwrap(), active);
        assert!(snapshot("a", 1, "one").identity().is_none());
        assert!(snapshot("a", 0, "").identity().is_none());
    }

    #[test]
    fn a_native_tab_has_its_own_identity_but_cannot_prove_a_browser_document() {
        let mut first = snapshot("ab", 0, "same title");
        let mut second = snapshot("ab", 1, "same title");
        first.document = None;
        second.document = None;
        assert_eq!(first.active_tab(), Some("a"));
        assert_ne!(first.active_tab(), second.active_tab());
        assert!(first.identity().is_none());
        assert!(!first.confirms(Effect::Next, &second));
        second.selected = 2;
        assert!(second.active_tab().is_none());
        second.tabs.push(String::new());
        assert!(second.active_tab().is_none());
    }

    #[test]
    fn identity_delimits_the_two_runtime_ids() {
        let mut first = snapshot("1", 0, "23");
        let initial = first.identity().unwrap();
        first.tabs[0] = "12".into();
        first.document = Some("3".into());
        assert_ne!(first.identity().unwrap(), initial);
    }

    #[test]
    fn tabs_need_direction_identity_and_a_fresh_document() {
        let start = snapshot("abc", 0, "one");
        let next = snapshot("abc", 1, "two");
        assert!(start.confirms(Effect::Next, &next));
        assert!(start.confirms(Effect::Previous, &snapshot("abc", 2, "three")));
        assert!(!start.confirms(Effect::Previous, &next));
        assert!(!start.confirms(Effect::Next, &snapshot("abc", 1, "one")));
        assert!(!start.confirms(Effect::Next, &snapshot("axc", 1, "two")));
        assert!(!start.confirms(Effect::Document, &next));
        assert!(!start.confirms(Effect::Document, &start));
        assert!(start.confirms(Effect::Document, &snapshot("abc", 0, "two")));
        assert!(start.confirms(Effect::NewTab, &snapshot("axbc", 1, "two")));
        assert!(start.confirms(Effect::NewTab, &snapshot("abcx", 3, "two")));
        assert!(!start.confirms(Effect::NewTab, &snapshot("axbc", 2, "two")));
        assert!(!start.confirms(Effect::NewTab, &snapshot("axcb", 1, "two")));
    }

    #[test]
    fn zoom_and_scroll_require_direction_on_the_same_document() {
        let mut start = snapshot("abc", 0, "one");
        start.metric = Some(25.);
        let mut after = snapshot("abc", 0, "one");
        assert!(!start.confirms(Effect::Scroll(true), &after));
        after.metric = Some(30.);
        assert!(start.confirms(Effect::Scroll(true), &after));
        assert!(!start.confirms(Effect::Scroll(false), &after));
        assert!(start.confirms(Effect::Zoom(true), &after));
        after.document = Some("other".into());
        assert!(!start.confirms(Effect::Zoom(true), &after));
    }

    #[test]
    fn only_observations_repeat_until_the_destination_is_stable() {
        let mut observations = [
            Some(snapshot("abc", 0, "one")),
            Some(snapshot("abc", 1, "one")),
            None,
            Some(snapshot("abc", 1, "two")),
            Some(snapshot("abc", 1, "two")),
        ]
        .into_iter();
        let mut sends = 0;
        verified(
            Effect::Next,
            &AtomicBool::new(false),
            |_| Ok(observations.next().unwrap()),
            || {
                sends += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(sends, 1);
        assert_eq!(observations.len(), 0);
    }

    #[test]
    fn insufficient_evidence_or_cancellation_prevents_dispatch_or_handoff() {
        let stop = AtomicBool::new(false);
        let never_send = || -> Result<(), String> { panic!("unexpected input") };
        assert!(verified(Effect::Document, &stop, |_| Ok(None), never_send).is_err());
        assert!(
            verified(
                Effect::Next,
                &stop,
                |_| Ok(Some(snapshot("a", 0, "one"))),
                never_send
            )
            .is_err()
        );
        let mut wrong = [snapshot("abc", 0, "one"), snapshot("abc", 2, "three")].into_iter();
        assert_eq!(
            verified(Effect::Next, &stop, |_| Ok(wrong.next()), || Ok(())).unwrap_err(),
            AFTER
        );
        let mut reads = 0;
        let status = verified(
            Effect::Document,
            &stop,
            |_| {
                reads += 1;
                Ok(Some(snapshot("abc", 0, "one")))
            },
            || {
                stop.store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            },
        );
        assert_eq!(status.unwrap_err(), super::super::CANCELLED);
        assert_eq!(reads, 1);
    }

    #[test]
    fn isolated_input_uses_only_the_executor_receipt() {
        let target = Target {
            window: 0,
            pid: 0,
            process: String::new(),
        };
        let stop = AtomicBool::new(false);
        assert_eq!(
            run(&target, "next_tab", None, &stop, || Ok(())).unwrap(),
            "Shortcut sent."
        );
        let dependent = Action::Click("Help".into());
        assert!(
            run(&target, "find", Some(&dependent), &stop, || panic!(
                "unexpected input"
            ))
            .is_err()
        );
    }
}
