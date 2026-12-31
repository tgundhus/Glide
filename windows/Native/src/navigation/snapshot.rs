//! Only filtered UIA control names, never Value, document text or window titles.
use super::{Effect, Node};
use crate::{
    catalog::Target,
    screen::{self, View, check, require},
};
use std::{
    collections::{HashSet, VecDeque},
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

fn inspect(view: &View, private_tabs: bool, private_lists: bool, content: bool) -> Read<Vec<Node>> {
    let c = &view.client;
    let mut queue = VecDeque::from([(view.root.clone(), false, false)]);
    let mut remaining = 384;
    let mut nodes = Vec::new();
    let mut names = HashSet::new();
    let mut repeated = HashSet::new();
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
                if !names.insert(label.to_lowercase()) {
                    repeated.insert(label.to_lowercase());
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
                    id,
                    bounds: [r.left, r.top, r.right, r.bottom],
                });
            }
        }
    }
    if !repeated.is_empty() {
        nodes.retain(|node| !repeated.contains(&node.label.to_lowercase()));
    }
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
    use crate::visual::tabbed_app;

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
