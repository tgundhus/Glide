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

    fn page(&self) -> Option<Page> {
        Some(Page {
            tab: Sha256::digest(self.active_tab()?.as_bytes()).into(),
            identity: self.identity()?,
        })
    }

    fn target_tab(&self, effect: Effect, after: &Self) -> bool {
        let count = self.tabs.len();
        match effect {
            // Browsers can insert a tab next to its opener or at the end.
            Effect::NewTab => {
                after.tabs.len() == count + 1
                    && !self.tabs.contains(&after.tabs[after.selected])
                    && self.tabs[..after.selected] == after.tabs[..after.selected]
                    && self.tabs[after.selected..] == after.tabs[after.selected + 1..]
            }
            _ if self.tabs != after.tabs => false,
            Effect::Next => count > 1 && after.selected == (self.selected + 1) % count,
            Effect::Previous => count > 1 && after.selected == (self.selected + count - 1) % count,
            _ => self.selected == after.selected,
        }
    }

    fn confirms(&self, effect: Effect, after: &Self) -> bool {
        if self.document.is_none() || after.document.is_none() || !self.target_tab(effect, after) {
            return false;
        }
        match effect {
            Effect::Scroll(increase) | Effect::Zoom(increase) => {
                self.document == after.document
                    && self
                        .metric
                        .zip(after.metric)
                        .is_some_and(|(old, new)| if increase { new > old } else { new < old })
            }
            _ => self.document != after.document,
        }
    }

    fn contradicts(&self, effect: Effect, after: &Self, confirmed: Option<&Self>) -> bool {
        if confirmed.is_some_and(|first| first.active_tab() != after.active_tab()) {
            return true;
        }
        // Tab selection and the displayed document can update independently.
        // Only the source and the intended destination can explain that lag.
        if self.active_tab() != after.active_tab() && !self.target_tab(effect, after) {
            return true;
        }
        match effect {
            Effect::Scroll(_) | Effect::Zoom(_) => self.document != after.document,
            _ => confirmed.is_some() && self.document == after.document,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Page {
    tab: [u8; 32],
    identity: [u8; 32],
}

// Reading tab identity for a UIA click does not require permission to
// issue browser shortcuts. Verify the foreground and window class twice.
fn observed_page(
    process: &str,
    current: impl Fn() -> bool,
    read: impl FnOnce() -> Option<Page>,
) -> Option<Page> {
    if !crate::visual::reviewed_browser(process) || !current() {
        return None;
    }
    let page = read()?;
    current().then_some(page)
}

fn current_page(target: &Target) -> Option<Page> {
    observed_page(
        &target.process,
        || crate::visual::local_origin(target),
        || {
            screen::observe(target.window, target.pid, 700, |view| {
                inspect(view, Effect::Document)?
                    .page()
                    .ok_or_else(|| E_FAIL.into())
            })
            .ok()
        },
    )
}

pub(super) fn click_origin(
    previous: Option<Page>,
    target: &Target,
    next: Option<&Action>,
) -> Result<Option<Page>, String> {
    if previous.is_none()
        && matches!(next, Some(Action::Click(_) | Action::Point(_)))
        && crate::visual::reviewed_browser(&target.process)
    {
        return current_page(target).map(Some).ok_or_else(|| BEFORE.into());
    }
    Ok(previous)
}

// A click can legitimately replace the document in the original tab.
// Only carry a new page forward after verifying both it and the next control.
fn continued_page(
    previous: Option<Page>,
    read: impl FnOnce() -> Option<Page>,
) -> Result<Option<Page>, String> {
    let Some(origin) = previous else {
        return Ok(None);
    };
    read()
        .filter(|page| page.tab == origin.tab)
        .map(Some)
        .ok_or_else(|| CHANGED.into())
}

pub(super) fn after_click(previous: Option<Page>, target: &Target) -> Result<Option<Page>, String> {
    continued_page(previous, || current_page(target))
}

fn check_page(expected: Option<Page>, read: impl FnOnce() -> Option<Page>) -> Result<(), String> {
    if let Some(page) = expected
        && read() != Some(page)
    {
        return Err(CHANGED.into());
    }
    Ok(())
}

// The HWND can remain unchanged when a user switches tabs or a page navigates
// during a lookup. Recheck at dispatch, not just when the previous step ends.
pub(super) fn recheck(
    expected: Option<Page>,
    target: &Target,
    stop: &AtomicBool,
) -> Result<(), String> {
    cancelled(stop)?;
    check_page(expected, || current_page(target))?;
    cancelled(stop)
}

fn verified(
    expected: Option<Page>,
    effect: Effect,
    stop: &AtomicBool,
    mut observe: impl FnMut(u64) -> Result<Option<Snapshot>, String>,
    send: impl FnOnce() -> Result<(), String>,
) -> Result<Page, String> {
    cancelled(stop)?;
    let before = observe(700)?.ok_or(BEFORE)?;
    // Reuse the next shortcut's baseline to avoid a second UIA scan.
    check_page(expected, || before.page())?;
    cancelled(stop)?;
    if matches!(effect, Effect::Next | Effect::Previous) && before.tabs.len() < 2 {
        return Err("I couldn’t verify another tab. No shortcut was sent.".into());
    }
    if let Effect::Scroll(down) = effect
        && before.metric == Some(if down { 100.0 } else { 0.0 })
    {
        let edge = if down { "bottom" } else { "top" };
        return Err(format!(
            "Already at the {edge} of the page. No shortcut was sent."
        ));
    }
    send()?;
    let deadline = Instant::now() + Duration::from_millis(1800);
    let mut confirmed: Option<Snapshot> = None;
    let mut consecutive = false;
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
        // Missing observations interrupt the pair, but cannot erase evidence
        // that the shortcut already reached its destination.
        let adjacent = consecutive;
        consecutive = false;
        if let Some(after) = current {
            if before.contradicts(effect, &after, confirmed.as_ref()) {
                return Err(AFTER.into());
            }
            if before.confirms(effect, &after) {
                if adjacent && confirmed.as_ref() == Some(&after) {
                    return after.page().ok_or_else(|| AFTER.into());
                }
                confirmed = Some(after);
                consecutive = true;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
}

pub(super) fn requires_proof(next: Option<&Action>) -> bool {
    matches!(
        next,
        Some(Action::Browser(_) | Action::Click(_) | Action::Point(_) | Action::Note(_))
    )
}

pub(super) fn verifiable(key: &str) -> bool {
    Effect::for_key(key).is_some()
}

pub(super) fn run(
    target: &Target,
    key: &str,
    next: Option<&Action>,
    expected: Option<Page>,
    stop: &AtomicBool,
    send: impl FnOnce() -> Result<(), String>,
) -> Result<Option<Page>, String> {
    cancelled(stop)?;
    if !requires_proof(next) {
        recheck(expected, target, stop)?;
        send()?;
        return Ok(None);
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
    verified(expected, effect, stop, observe, send).map(Some)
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
    fn ui_automation_observes_browser_variants_without_enabling_shortcuts() {
        let page = snapshot("ab", 1, "current").page();
        assert!(page.is_some());
        for process in ["chromium", "librewolf", "waterfox", "zen", "floorp"] {
            assert_eq!(observed_page(process, || true, || page), page);
            let live = std::cell::Cell::new(true);
            assert_eq!(
                observed_page(process, || live.replace(false), || page),
                None
            );
            assert_eq!(
                observed_page(process, || false, || panic!("wrong origin")),
                None
            );
        }
        assert_eq!(
            observed_page("unknown", || true, || panic!("unknown app")),
            None
        );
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
            Some(snapshot("abc", 0, "one")),
            Some(snapshot("abc", 1, "one")),
            None,
            Some(snapshot("abc", 1, "two")),
            None,
            Some(snapshot("abc", 1, "two")),
            Some(snapshot("abc", 1, "two")),
        ]
        .into_iter();
        let mut sends = 0;
        verified(
            None,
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

    fn stops_before_recovery<const N: usize>(effect: Effect, observations: [Option<Snapshot>; N]) {
        let mut observations = observations.into_iter();
        let mut sends = 0;
        let result = verified(
            None,
            effect,
            &AtomicBool::new(false),
            |_| Ok(observations.next().unwrap()),
            || {
                sends += 1;
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err(), AFTER);
        assert_eq!(sends, 1);
        assert_eq!(observations.len(), 2);
    }

    #[test]
    fn an_unexpected_tab_stops_handoff_even_with_the_old_document() {
        stops_before_recovery(
            Effect::Next,
            [
                Some(snapshot("abc", 0, "one")),
                Some(snapshot("abc", 2, "one")),
                Some(snapshot("abc", 1, "two")),
                Some(snapshot("abc", 1, "two")),
            ],
        );
    }

    #[test]
    fn a_return_to_the_source_stops_handoff_even_after_a_missing_observation() {
        for (effect, selected) in [(Effect::Next, 1), (Effect::Document, 0)] {
            stops_before_recovery(
                effect,
                [
                    Some(snapshot("abc", 0, "one")),
                    Some(snapshot("abc", selected, "two")),
                    None,
                    Some(snapshot("abc", 0, "one")),
                    Some(snapshot("abc", selected, "two")),
                    Some(snapshot("abc", selected, "two")),
                ],
            );
        }
    }

    fn measured(page: &str, metric: f64) -> Snapshot {
        Snapshot {
            metric: Some(metric),
            ..snapshot("abc", 0, page)
        }
    }

    #[test]
    fn a_page_change_during_zoom_or_scroll_stops_handoff() {
        for effect in [Effect::Scroll(true), Effect::Zoom(true)] {
            stops_before_recovery(
                effect,
                [
                    Some(measured("one", 10.)),
                    Some(measured("other", 20.)),
                    Some(measured("one", 20.)),
                    Some(measured("one", 20.)),
                ],
            );
        }
    }

    #[test]
    fn scrolling_past_a_page_edge_skips_input_and_polling() {
        for (down, edge, name) in [(true, 100., "bottom"), (false, 0., "top")] {
            let mut reads = 0;
            let mut sends = 0;
            let result = verified(
                None,
                Effect::Scroll(down),
                &AtomicBool::new(false),
                |_| {
                    reads += 1;
                    Ok(Some(measured("one", edge)))
                },
                || {
                    sends += 1;
                    Ok(())
                },
            );
            assert_eq!((reads, sends), (1, 0));
            assert!(result.unwrap_err().contains(name));
            let mut valid = [
                measured("one", edge),
                measured("one", 50.),
                measured("one", 50.),
            ]
            .into_iter();
            verified(
                None,
                Effect::Scroll(!down),
                &AtomicBool::new(false),
                |_| Ok(valid.next()),
                || Ok(()),
            )
            .unwrap();
        }
    }

    #[test]
    fn insufficient_evidence_or_cancellation_prevents_dispatch_or_handoff() {
        let stop = AtomicBool::new(false);
        let never_send = || -> Result<(), String> { panic!("unexpected input") };
        assert!(verified(None, Effect::Document, &stop, |_| Ok(None), never_send).is_err());
        assert!(
            verified(
                None,
                Effect::Next,
                &stop,
                |_| Ok(Some(snapshot("a", 0, "one"))),
                never_send
            )
            .is_err()
        );
        let mut wrong = [snapshot("abc", 0, "one"), snapshot("abc", 2, "three")].into_iter();
        assert_eq!(
            verified(None, Effect::Next, &stop, |_| Ok(wrong.next()), || Ok(())).unwrap_err(),
            AFTER
        );
        let mut reads = 0;
        let status = verified(
            None,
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
    fn a_dependent_click_can_change_document_but_cannot_jump_to_another_tab() {
        let origin = snapshot("abc", 1, "one").page();
        let next = snapshot("bca", 0, "two").page();
        let other = snapshot("abc", 2, "two").page();
        assert_eq!(continued_page(origin, || next).unwrap(), next);
        assert_eq!(continued_page(origin, || other).unwrap_err(), CHANGED);
        assert!(continued_page(origin, || None).is_err());
        assert_eq!(
            continued_page(None, || panic!("non-browser")).unwrap(),
            None
        );
        assert!(check_page(next, || origin).is_err());
    }

    #[test]
    fn verified_destination_survives_until_dependent_dispatch() {
        let stop = AtomicBool::new(false);
        let mut transitions = [
            snapshot("abc", 0, "one"),
            snapshot("abc", 1, "two"),
            snapshot("abc", 1, "two"),
        ]
        .into_iter();
        let page = verified(
            None,
            Effect::Next,
            &stop,
            |_| Ok(transitions.next()),
            || Ok(()),
        )
        .unwrap();
        assert_eq!(Some(page), snapshot("abc", 1, "two").page());
        for current in [snapshot("abc", 2, "two"), snapshot("abc", 1, "other")] {
            let current = current.page();
            assert_eq!(check_page(Some(page), || current).unwrap_err(), CHANGED);
        }
        assert!(check_page(Some(page), || None).is_err());
        assert!(check_page(Some(page), || Some(page)).is_ok());
        assert!(check_page(None, || panic!("unexpected page scan")).is_ok());
        let mut sends = 0;
        let change = verified(
            Some(page),
            Effect::Next,
            &stop,
            |_| Ok(Some(snapshot("abc", 0, "one"))),
            || {
                sends += 1;
                Ok(())
            },
        );
        assert_eq!(change.unwrap_err(), CHANGED);
        assert_eq!(sends, 0);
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
            run(&target, "next_tab", None, None, &stop, || Ok(())).unwrap(),
            None
        );
        let dependent = Action::Click("Help".into());
        assert!(
            run(&target, "find", Some(&dependent), None, &stop, || panic!(
                "unexpected input"
            ))
            .is_err()
        );
    }
}
