//! Navigate only through the mini-calendar in the verified Outlook WebView.
//! A highlighted week or a nearby appointment column cannot establish a date.
use super::{Element, View, Window, changed, date, wait_for};
use crate::Failure;
use windows::Win32::{Foundation::E_FAIL, UI::Accessibility::*};
use windows::core::Result as ComResult;

struct Calendar {
    month: Element,
    grid: Element,
    today: Element,
    picker: String,
    command: String,
    range: String,
}

impl Calendar {
    fn selected(&self, local: date::Date, tomorrow: bool) -> bool {
        date::selected(local, tomorrow, &self.picker, &self.command) == Some(true)
    }

    fn verified(&self, local: date::Date, tomorrow: bool) -> bool {
        date::locate(local, tomorrow, &self.picker, &self.command, &self.range).is_some()
    }
}

#[derive(Clone, Copy)]
enum Control {
    Today,
    Day(date::Date),
    NextMonth(date::Date),
}

impl Control {
    fn matches(self, class: &str, name: &str, command: &str) -> bool {
        let has = |token| class.split_ascii_whitespace().any(|part| part == token);
        let norwegian = command.starts_with("Gå til i dag ");
        match self {
            Self::Today => name == command,
            Self::Day(wanted) => {
                if !has("fui-CalendarDayGrid__dayButton") {
                    return false;
                }
                // Fluent UI labels the embedded button “day, month, year”.
                // It can append a localized accessibility marker for marked days.
                let (year, _, day) = wanted;
                let month = date::month(wanted, norwegian);
                let label = format!("{day}, {month}, {year}");
                name == date::label(wanted, norwegian)
                    || name.eq_ignore_ascii_case(&label)
                    || name.rsplit_once(", ").is_some_and(|(date, marker)| {
                        date.eq_ignore_ascii_case(&label)
                            && (1..=48).contains(&marker.len())
                            && marker.chars().all(|c| c.is_alphabetic() || c == ' ')
                    })
            }
            Self::NextMonth(wanted) => {
                if wanted.2 != 1 || !has("fui-CalendarDay__headerIconButton") {
                    return false;
                }
                let prefixes = if norwegian {
                    ["Neste måned", "Gå til neste måned"]
                } else {
                    ["Next month", "Go to next month"]
                };
                let month = date::month(wanted, norwegian);
                prefixes
                    .iter()
                    .any(|p| name.eq_ignore_ascii_case(&format!("{p} {month}")))
            }
        }
    }
}

impl Window<'_> {
    fn calendar_date(&self, local: date::Date) -> ComResult<Calendar> {
        let app = self.main()?;
        let picker = self.group(&app, "Jump to date selection-region")?;
        let month = self.child(&picker, UIA_GroupControlTypeId, None)?;
        let grid = self.child(&month, UIA_DataGridControlTypeId, None)?;
        let toolbar = self.child(&app, UIA_ToolBarControlTypeId, None)?;
        // SAFETY: Elements belong to the pinned WebView and this COM apartment.
        // Only the mini-calendar and its sibling toolbar provide date evidence.
        unsafe {
            if !grid
                .CurrentClassName()?
                .to_string()
                .starts_with("fui-CalendarDayGrid__table ")
                || !toolbar
                    .CurrentClassName()?
                    .to_string()
                    .starts_with("fui-Toolbar ")
                || grid.CurrentIsOffscreen()?.as_bool()
                || toolbar.CurrentIsOffscreen()?.as_bool()
            {
                return Err(E_FAIL.into());
            }
            let buttons = self.client.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_ButtonControlTypeId.0.into(),
            )?;
            let items = toolbar.FindAll(TreeScope_Children, &buttons)?;
            if items.Length()? != 4 {
                return Err(E_FAIL.into());
            }
            let today = items.GetElement(0)?;
            let last = items.GetElement(3)?;
            for button in [&today, &last] {
                if button.CurrentProcessId()? as u32 != self.pid
                    || !button.CurrentIsControlElement()?.as_bool()
                    || button.CurrentIsOffscreen()?.as_bool()
                {
                    return Err(E_FAIL.into());
                }
            }
            let picker = grid.CurrentName()?.to_string();
            let command = today.CurrentName()?.to_string();
            let range = last.CurrentName()?.to_string();
            date::selected(local, false, &picker, &command).ok_or(E_FAIL)?;
            Ok(Calendar {
                month,
                grid,
                today,
                picker,
                command,
                range,
            })
        }
    }

    fn find_date_button(
        &self,
        calendar: &Calendar,
        control: Control,
    ) -> ComResult<Option<Element>> {
        let root = match control {
            Control::Day(_) => &calendar.grid,
            Control::NextMonth(_) => &calendar.month,
            Control::Today => return Ok(Some(calendar.today.clone())),
        };
        // SAFETY: Cache the visible button metadata in one UIA call restricted
        // to the verified date picker. No event or message controls are visited.
        unsafe {
            let condition = self.client.CreateAndCondition(
                &self.client.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &UIA_ButtonControlTypeId.0.into(),
                )?,
                &self
                    .client
                    .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
            )?;
            let cache = self.client.CreateCacheRequest()?;
            cache.AddProperty(UIA_ClassNamePropertyId)?;
            cache.AddProperty(UIA_NamePropertyId)?;
            let items = root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache)?;
            let count = items.Length()?;
            if !(0..=64).contains(&count) {
                return Err(E_FAIL.into());
            }
            let mut result = None;
            for index in 0..count {
                let item = items.GetElement(index)?;
                if !control.matches(
                    &item.CachedClassName()?.to_string(),
                    &item.CachedName()?.to_string(),
                    &calendar.command,
                ) {
                    continue;
                }
                if result.replace(item).is_some() {
                    return Err(E_FAIL.into());
                }
            }
            Ok(result)
        }
    }

    fn invoke_date_button(
        &self,
        local: date::Date,
        calendar: &Calendar,
        control: Control,
        button: &Element,
    ) -> Result<(), Failure> {
        if self.rail().map_err(changed)?.current()? != View::Calendar {
            return Err(Failure::Changed);
        }
        // SAFETY: Recheck live role, process, date and accessibility properties
        // after the cached lookup. Only an exact, enabled date may be invoked.
        let invoke: IUIAutomationInvokePattern = unsafe {
            if button.CurrentProcessId().map_err(changed)? as u32 != self.pid
                || button.CurrentControlType().map_err(changed)? != UIA_ButtonControlTypeId
                || !button.CurrentIsControlElement().map_err(changed)?.as_bool()
                || !button.CurrentIsEnabled().map_err(changed)?.as_bool()
                || button.CurrentIsOffscreen().map_err(changed)?.as_bool()
                || calendar.grid.CurrentName().map_err(changed)? != calendar.picker.as_str()
                || calendar.today.CurrentName().map_err(changed)? != calendar.command.as_str()
                || !control.matches(
                    &button.CurrentClassName().map_err(changed)?.to_string(),
                    &button.CurrentName().map_err(changed)?.to_string(),
                    &calendar.command,
                )
            {
                return Err(Failure::Changed);
            }
            button
                .GetCurrentPatternAs(UIA_InvokePatternId)
                .map_err(changed)?
        };
        self.validate(true)?;
        if date::local() != local {
            return Err(Failure::Changed);
        }
        // SAFETY: One Invoke on the live, verified control. Subsequent retries
        // only observe the date controls, even when the result is uncertain.
        unsafe { invoke.Invoke() }.map_err(changed)
    }

    pub(super) fn check_date(&self, local: date::Date, tomorrow: bool) -> Result<(), Failure> {
        let calendar = self.calendar_date(local).map_err(changed)?;
        if date::local() != local || !calendar.verified(local, tomorrow) {
            return Err(Failure::Changed);
        }
        Ok(())
    }

    fn select_tomorrow(&self, local: date::Date, mut calendar: Calendar) -> Result<(), Failure> {
        let wanted = date::target(local, true).ok_or(Failure::Changed)?;
        let day = Control::Day(wanted);
        let mut cell = self.find_date_button(&calendar, day).map_err(changed)?;
        if cell.is_none() && !calendar.selected(local, false) {
            // A different month is open. Re-anchor once, then locate the
            // exact calendar date again in the freshly rendered grid.
            self.invoke_date_button(local, &calendar, Control::Today, &calendar.today)?;
            calendar = wait_for(self.target, || {
                let current = self.calendar_date(local).ok()?;
                current.selected(local, false).then_some(current)
            })?;
            cell = self.find_date_button(&calendar, day).map_err(changed)?;
        }
        if cell.is_none() && wanted.2 == 1 {
            // The last row can end on the last day of the month. Advance
            // the mini-calendar itself, never the main view by a whole week.
            let next = Control::NextMonth(wanted);
            let button = self
                .find_date_button(&calendar, next)
                .map_err(changed)?
                .ok_or(Failure::Changed)?;
            self.invoke_date_button(local, &calendar, next, &button)?;
            (calendar, cell) = wait_for(self.target, || {
                let current = self.calendar_date(local).ok()?;
                let cell = self.find_date_button(&current, day).ok()??;
                Some((current, Some(cell)))
            })?;
        }
        if !calendar.selected(local, true) {
            self.invoke_date_button(local, &calendar, day, &cell.ok_or(Failure::Changed)?)?;
        }
        Ok(())
    }

    pub(super) fn navigate_date(&self, local: date::Date, tomorrow: bool) -> Result<(), Failure> {
        let calendar = wait_for(self.target, || self.calendar_date(local).ok())?;
        if !calendar.verified(local, tomorrow) {
            if !calendar.selected(local, tomorrow) {
                if tomorrow {
                    self.select_tomorrow(local, calendar)?;
                } else {
                    self.invoke_date_button(local, &calendar, Control::Today, &calendar.today)?;
                }
            }
            wait_for(self.target, || self.check_date(local, tomorrow).ok())?;
        }
        if self.rail().map_err(changed)?.current()? != View::Calendar || date::local() != local {
            return Err(Failure::Changed);
        }
        self.validate(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_requires_an_exact_date_in_a_fluent_picker_button() {
        let day = Control::Day((2027, 1, 1));
        let class = "fui-CalendarDayGrid__dayButton anotherClass";
        let command = "Go to today December 31, 2026";
        assert!(day.matches(class, "1, January, 2027", command));
        assert!(day.matches(class, "1, January, 2027, marked", command));
        assert!(day.matches(class, "January 1, 2027", command));
        assert!(day.matches(class, "1, januar, 2027", "Gå til i dag 31. desember 2026"));
        for wrong in [
            "1",
            "1, January, 2026",
            "11, January, 2027",
            "1, January, 2027, 2",
        ] {
            assert!(!day.matches(class, wrong, command));
        }
        assert!(!day.matches("fui-CalendarDayGrid__dayCell", "1, January, 2027", command));
    }

    #[test]
    fn month_navigation_is_limited_to_a_matching_first_day() {
        let next = Control::NextMonth((2027, 1, 1));
        let class = "fui-CalendarDay__headerIconButton";
        let en = "Go to today December 31, 2026";
        assert!(next.matches(class, "Go to next month January", en));
        assert!(next.matches(
            class,
            "Neste måned januar",
            "Gå til i dag 31. desember 2026"
        ));
        assert!(!next.matches(class, "Previous month January", en));
        assert!(!next.matches(class, "Next month February", en));
        assert!(!Control::NextMonth((2027, 1, 2)).matches(class, "Next month January", en));
    }
}
