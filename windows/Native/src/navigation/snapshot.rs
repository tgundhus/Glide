//! Only filtered UIA control names, never Value, document text or window titles.
use super::{Effect, Node};
use crate::{
    catalog::Target,
    screen::{self, View, check, require},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write,
    time::Duration,
};
use windows::Win32::{
    Foundation::E_FAIL,
    System::{
        Ole::{
            SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetElemsize, SafeArrayGetLBound,
            SafeArrayGetUBound, SafeArrayGetVartype,
        },
        Variant::{VT_ARRAY, VT_BOOL, VT_I4},
    },
    UI::Accessibility::*,
};
use windows::core::Result as Read;

pub(super) fn safe_label(s: &str) -> bool {
    // Accept only the trailing dialog hint recognized by matches_label.
    // Keep the full label for review and executor identity checks.
    let name = s
        .strip_suffix('…')
        .or_else(|| s.strip_suffix("..."))
        .unwrap_or(s);
    screen::valid_label(s) && s.encode_utf16().count()<=64 && name.chars().any(char::is_alphabetic)
    && name.chars().all(|c|c.is_alphanumeric() || " -’'&+()".contains(c))
    && !re!(r"\b(?:accounts?|address|password|passcode|token|secret|credentials?|api key|credit card|e-?mail|konto|passord|e-?post|adresse|clipboard|private key|sk-[a-z])\b|\d{5}|[a-z0-9]{24}").is_match(s)
}

pub(crate) fn runtime_id(item: &IUIAutomationElement) -> Read<String> {
    // SAFETY: Borrow only the array arm of a checked VT_ARRAY | VT_I4 value.
    // Its owning VARIANT lives through the copy. Using the cache here avoids a
    // cross-process GetRuntimeId call for every control in every observation.
    unsafe {
        let property = item.GetCachedPropertyValueEx(UIA_RuntimeIdPropertyId, true)?;
        require(property.vt().0 == (VT_ARRAY.0 | VT_I4.0))?;
        let array = property.Anonymous.Anonymous.Anonymous.parray;
        require(
            !array.is_null()
                && SafeArrayGetDim(array) == 1
                && SafeArrayGetElemsize(array) == 4
                && SafeArrayGetVartype(array)? == VT_I4
                && SafeArrayGetLBound(array, 1)? == 0,
        )?;
        let last = SafeArrayGetUBound(array, 1)?;
        require((0..64).contains(&last))?;
        let mut id = String::with_capacity(32);
        for i in 0..=last {
            let mut value = 0i32;
            SafeArrayGetElement(array, &i, (&raw mut value).cast())?;
            if i != 0 {
                id.push('.');
            }
            write!(id, "{value}").map_err(|_| E_FAIL)?;
        }
        Ok(id)
    }
}

fn classify(
    item: &IUIAutomationElement,
    kind: UIA_CONTROLTYPE_ID,
) -> Read<Option<(&'static str, Effect, bool)>> {
    // SAFETY: All properties were requested in the cache, on this view's MTA.
    unsafe {
        if kind == UIA_EditControlTypeId {
            return Ok(item.CachedIsKeyboardFocusable()?.as_bool().then_some((
                "field",
                Effect::Focus,
                item.CachedHasKeyboardFocus()?.as_bool(),
            )));
        }
        if kind == UIA_TabItemControlTypeId {
            let selected =
                item.GetCachedPropertyValueEx(UIA_SelectionItemIsSelectedPropertyId, true)?;
            return if selected.vt() == VT_BOOL {
                Ok(Some(("tab", Effect::Select, bool::try_from(&selected)?)))
            } else {
                Ok(None)
            };
        }
        let role = if kind == UIA_ButtonControlTypeId {
            "button"
        } else if kind == UIA_MenuItemControlTypeId {
            "menu"
        } else if kind == UIA_TreeItemControlTypeId {
            "tree"
        } else if kind == UIA_ToolBarControlTypeId {
            "toolbar"
        } else if kind == UIA_ListItemControlTypeId {
            "item"
        } else if kind == UIA_HyperlinkControlTypeId {
            "link"
        } else {
            return Ok(None);
        };
        if !matches!(role, "item" | "link") {
            let state = item
                .GetCachedPropertyValueEx(UIA_ExpandCollapseExpandCollapseStatePropertyId, true)?;
            if state.vt() == VT_I4 {
                let value = i32::try_from(&state)?;
                if value == ExpandCollapseState_Collapsed.0 {
                    return Ok(Some((role, Effect::Expand, false)));
                }
                if value == ExpandCollapseState_Expanded.0 {
                    return Ok(Some((role, Effect::Collapse, false)));
                }
            }
        }
        Ok((!matches!(role, "tree" | "toolbar")).then_some((role, Effect::Press, false)))
    }
}

#[derive(Default)]
struct Labels {
    counts: HashMap<String, (usize, usize)>,
    repeated: bool,
}

impl Labels {
    // Count before checking bounds or enabled state. A disabled duplicate
    // must still prevent a different field from appearing unique.
    fn record(&mut self, label: &str, effect: Effect) -> bool {
        let (total, fields) = self.counts.entry(label.to_lowercase()).or_default();
        *total += 1;
        self.repeated |= *total > 1;
        if effect == Effect::Focus {
            *fields += 1;
            *fields == 1
        } else {
            *total == 1
        }
    }

    fn finish(self, nodes: &mut Vec<Node>) {
        if self.repeated {
            nodes.retain_mut(|node| {
                let (total, fields) = self.counts[&node.label.to_lowercase()];
                if total == 1 {
                    return true;
                }
                node.focus_only = node.effect == Effect::Focus && fields == 1;
                node.focus_only
            });
        }
    }
}

fn inspect(view: &View, private_tabs: bool, private_lists: bool, content: bool) -> Read<Vec<Node>> {
    let c = &view.client;
    let mut queue = VecDeque::from([(view.root.clone(), false, false)]);
    let mut remaining = 384;
    let mut nodes = Vec::new();
    let mut labels = Labels::default();
    let mut ids = HashSet::new();
    // SAFETY: The foreground-bound, time-limited observation owns all COM objects.
    // Descend only through containers. Never enter editors or private tab trees.
    unsafe {
        let filter = c.CreateAndConditionFromNativeArray(&[
            Some(c.CreatePropertyCondition(UIA_ProcessIdPropertyId, &(view.pid as i32).into())?),
            Some(c.CreatePropertyCondition(UIA_IsControlElementPropertyId, &true.into())?),
            Some(c.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?),
            Some(c.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?),
        ])?;
        let cache = c.CreateCacheRequest()?;
        for id in [
            UIA_ControlTypePropertyId,
            UIA_RuntimeIdPropertyId,
            UIA_NamePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsKeyboardFocusablePropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
        ] {
            cache.AddProperty(id)?;
        }
        while let Some((parent, page, list)) = queue.pop_front() {
            check(view.hwnd, view.pid, view.deadline)?;
            let items = parent.FindAllBuildCache(TreeScope_Children, &filter, &cache)?;
            let count = items.Length()?;
            if list && count > 40 {
                continue;
            }
            require((0..=remaining).contains(&count))?;
            remaining -= count;
            for i in 0..count {
                let item = items.GetElement(i)?;
                let kind = item.CachedControlType()?;
                let document = kind == UIA_DocumentControlTypeId;
                let children = [
                    UIA_PaneControlTypeId,
                    UIA_GroupControlTypeId,
                    UIA_CustomControlTypeId,
                    UIA_MenuBarControlTypeId,
                    UIA_MenuControlTypeId,
                    UIA_ToolBarControlTypeId,
                    UIA_MenuItemControlTypeId,
                ]
                .contains(&kind);
                let tab = [
                    UIA_TabControlTypeId,
                    UIA_TabItemControlTypeId,
                    UIA_TreeControlTypeId,
                    UIA_TreeItemControlTypeId,
                ]
                .contains(&kind);
                let entries = kind == UIA_ListControlTypeId;
                if tab && private_tabs || list && kind != UIA_ListItemControlTypeId {
                    continue;
                }
                if children || tab || content && (document || entries && !private_lists) {
                    queue.push_back((item.clone(), page || document, entries));
                }
                if page
                    && ![
                        UIA_ButtonControlTypeId,
                        UIA_HyperlinkControlTypeId,
                        UIA_EditControlTypeId,
                    ]
                    .contains(&kind)
                {
                    continue;
                }
                if kind == UIA_ListItemControlTypeId && !list {
                    continue;
                }
                let Some((role, effect, done)) = classify(&item, kind)? else {
                    continue;
                };
                let label = String::from_utf16(&item.CachedName()?).map_err(|_| E_FAIL)?;
                if !safe_label(&label) {
                    continue;
                }
                if !labels.record(&label, effect) {
                    continue;
                }
                let r = item.CachedBoundingRectangle()?;
                if !item.CachedIsEnabled()?.as_bool() || r.right <= r.left || r.bottom <= r.top {
                    continue;
                }
                check(view.hwnd, view.pid, view.deadline)?;
                let id = runtime_id(&item)?;
                require(ids.insert(id.clone()))?;
                nodes.push(Node {
                    label,
                    role,
                    effect,
                    done,
                    focus_only: false,
                    id,
                    bounds: [r.left, r.top, r.right, r.bottom],
                });
            }
        }
    }
    labels.finish(&mut nodes);
    Ok(nodes)
}

pub(super) fn read(target: &Target, content: bool) -> Result<Vec<Node>, String> {
    read_with_limit(target, content, Duration::from_millis(1700))
}

pub(super) fn read_with_limit(
    target: &Target,
    content: bool,
    remaining: Duration,
) -> Result<Vec<Node>, String> {
    let timeout = remaining.as_millis().min(1700) as u64;
    if timeout == 0 {
        return Err(super::EXPIRED.into());
    }
    let tabs = crate::visual::tabbed_surface(target);
    let lists = matches!(
        target.process.as_str(),
        "explorer" | "outlook" | "olk" | "hxoutlook" | "thunderbird"
    );
    screen::observe(target.window, target.pid, timeout, move |view| {
        inspect(view, tabs, lists, content)
    })
}

#[cfg(test)]
mod tests {
    use super::super::{choice, intent::Goal};
    use super::{Effect, Labels, Node};
    use crate::visual::tabbed_app;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn mixed_role_names_survive_observation_for_exact_focus_only() {
        let observe = |effects: &[Effect]| {
            let mut names = Labels::default();
            let mut nodes = Vec::new();
            for (i, &effect) in effects.iter().enumerate() {
                let label = if effect == Effect::Focus {
                    "Search"
                } else {
                    "SEARCH"
                };
                if names.record(label, effect) {
                    nodes.push(Node {
                        effect,
                        label: label.into(),
                        role: if effect == Effect::Focus {
                            "field"
                        } else {
                            "button"
                        },
                        id: i.to_string(),
                        bounds: [0, 0, 20, 20],
                        done: false,
                        focus_only: false,
                    });
                }
            }
            names.finish(&mut nodes);
            nodes
        };
        for effects in [
            [Effect::Focus, Effect::Press],
            [Effect::Press, Effect::Focus],
        ] {
            let nodes = observe(&effects);
            assert_eq!(nodes.len(), 1);
            assert!(nodes[0].focus_only);
            assert_eq!(nodes[0].effect, Effect::Focus);
            let mut goal = Goal {
                text: "Focus Search".into(),
                subject: "Search".into(),
                effect: Some(Effect::Focus),
            };
            assert_eq!(
                choice::exact(&goal, &nodes).unwrap().as_ref(),
                nodes.first()
            );
            for effect in [None, Some(Effect::Press), Some(Effect::Point)] {
                goal.effect = effect;
                assert!(choice::exact(&goal, &nodes).is_err());
                assert!(!choice::reaches(&goal, &nodes[0]));
            }
            goal.effect = Some(Effect::Focus);
            goal.subject = "Søk".into();
            assert!(
                choice::local(
                    &goal,
                    &nodes,
                    &HashSet::new(),
                    || panic!("ambiguous translation"),
                    None,
                    &AtomicBool::new(false)
                )
                .is_none()
            );
        }
        assert!(observe(&[Effect::Focus, Effect::Press, Effect::Focus]).is_empty());
        assert!(observe(&[Effect::Press, Effect::Press]).is_empty());
        assert!(!observe(&[Effect::Focus])[0].focus_only);
    }

    #[test]
    fn private_tabs_do_not_depend_on_shortcut_support() {
        for app in [
            "msedge",
            "chrome",
            "chromium",
            "firefox",
            "waterfox",
            "librewolf",
            "zen",
            "floorp",
            "notepad",
            "explorer",
        ] {
            assert!(tabbed_app(app), "{app}");
        }
        assert!(!tabbed_app("calculator"));
    }
}
