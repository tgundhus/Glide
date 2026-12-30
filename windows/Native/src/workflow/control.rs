//! A successful Invoke does not prove that the next view has loaded.
use super::{Action, Target, cancelled, screen};
use screen::Control;
use std::{
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};

const UNVERIFIED: &str = "I pressed the control but couldn’t verify the next one. I stopped here.";

pub(super) fn run(
    target: &Target,
    next: Option<&Action>,
    stop: &AtomicBool,
    send: impl FnOnce() -> Result<(), String>,
) -> Result<Option<Control>, String> {
    cancelled(stop)?;
    let (label, click) = match next {
        Some(Action::Click(label)) => (label, true),
        Some(Action::Point(label)) => (label, false),
        Some(Action::Browser(_) | Action::Note(_)) => {
            return Err("I can’t verify this step after a click.".into());
        }
        _ => return send().map(|()| None),
    };
    let observe =
        |timeout| screen::observe_control(target.window, target.pid, label, click, timeout);
    verified(stop, observe, send).map(Some)
}

fn verified(
    stop: &AtomicBool,
    mut observe: impl FnMut(u64) -> Result<Option<Control>, String>,
    send: impl FnOnce() -> Result<(), String>,
) -> Result<Control, String> {
    cancelled(stop)?;
    let before = observe(700)?;
    cancelled(stop)?;
    send()?;
    let deadline = Instant::now() + Duration::from_millis(1800);
    let mut previous: Option<Control> = None;
    let mut interval = 25;
    loop {
        cancelled(stop)?;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if remaining == 0 {
            return Err(UNVERIFIED.into());
        }
        let after = observe(remaining.min(500)).map_err(|_| UNVERIFIED)?;
        cancelled(stop)?;
        if Instant::now() >= deadline {
            return Err(UNVERIFIED.into());
        }
        // Neither a layout change nor a persistent control proves navigation.
        // Require the new element to settle before binding the next action.
        if let Some(current) = after.filter(|c| before.as_ref().is_none_or(|old| old.id != c.id)) {
            if let Some(last) = &previous {
                if last.id != current.id {
                    return Err(UNVERIFIED.into());
                }
                if last == &current {
                    return Ok(current);
                }
            }
            previous = Some(current);
            interval = 25;
        } else if previous.is_some() {
            return Err(UNVERIFIED.into());
        }
        thread::sleep(
            Duration::from_millis(interval).min(deadline.saturating_duration_since(Instant::now())),
        );
        interval = (interval * 2).min(100);
    }
}

// Recheck the proof after preview. The helper then compares its previewed
// element with the live element immediately before invoking it.
pub(super) fn recheck(
    target: &Target,
    label: &str,
    click: bool,
    expected: &Control,
) -> Result<(), String> {
    let now = screen::observe_control(target.window, target.pid, label, click, 500)?;
    if now.as_ref() != Some(expected) {
        return Err(UNVERIFIED.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn item(id: &str, left: i32) -> Control {
        Control {
            name: "Notifications".into(),
            id: id.into(),
            bounds: [left, 10, 50, 30],
        }
    }

    #[test]
    fn isolated_click_skips_observation_and_unverifiable_handoff_never_clicks() {
        let target = Target {
            window: 0,
            pid: 0,
            process: String::new(),
        };
        let stop = AtomicBool::new(false);
        let mut presses = 0;
        assert!(
            run(&target, None, &stop, || {
                presses += 1;
                Ok(())
            })
            .unwrap()
            .is_none()
        );
        assert_eq!(presses, 1);
        let scroll = Action::Browser("scroll_down".into());
        assert!(run(&target, Some(&scroll), &stop, || panic!("clicked")).is_err());
    }

    #[test]
    fn slow_transition_waits_for_a_new_stable_control_without_replaying_the_click() {
        let mut frames = [
            Some(item("old", 1)),
            Some(item("old", 1)),
            Some(item("old", 5)),
            None,
            Some(item("new", 7)),
            Some(item("new", 8)),
            Some(item("new", 8)),
        ]
        .into_iter();
        let mut presses = 0;
        let control = verified(
            &AtomicBool::new(false),
            |_| Ok(frames.next().unwrap()),
            || {
                presses += 1;
                Ok(())
            },
        )
        .unwrap();
        assert!(control == item("new", 8));
        assert_eq!(presses, 1);
        assert_eq!(frames.len(), 0);
    }

    #[test]
    fn missing_baseline_is_not_the_same_as_a_verified_absence() {
        let stop = AtomicBool::new(false);
        assert!(verified(&stop, |_| Err("ambiguous".into()), || panic!("clicked")).is_err());
        let mut frames = [None, Some(item("new", 1)), Some(item("new", 1))].into_iter();
        assert!(verified(&stop, |_| Ok(frames.next().unwrap()), || Ok(())).is_ok());
        assert_eq!(frames.len(), 0);
    }

    #[test]
    fn unchanged_or_unstable_destinations_never_authorize_the_next_click() {
        for sequence in [
            [
                Some(item("old", 1)),
                Some(item("old", 2)),
                Some(item("old", 2)),
            ],
            [None, Some(item("a", 2)), Some(item("b", 2))],
            [None, Some(item("a", 2)), None],
        ] {
            let mut frames = sequence.into_iter();
            let result = verified(
                &AtomicBool::new(false),
                |_| frames.next().ok_or_else(|| "unreadable".into()),
                || Ok(()),
            );
            assert_eq!(result.err().as_deref(), Some(UNVERIFIED));
        }
    }

    #[test]
    fn stop_during_baseline_or_dispatch_blocks_handoff() {
        let stop = AtomicBool::new(false);
        let result = verified(
            &stop,
            |_| {
                stop.store(true, Ordering::Release);
                Ok(None)
            },
            || panic!("clicked"),
        );
        assert_eq!(result.err().as_deref(), Some(super::super::CANCELLED));
        stop.store(false, Ordering::Release);
        let mut reads = 0;
        let result = verified(
            &stop,
            |_| {
                reads += 1;
                Ok(None)
            },
            || {
                stop.store(true, Ordering::Release);
                Ok(())
            },
        );
        assert_eq!(result.err().as_deref(), Some(super::super::CANCELLED));
        assert_eq!(reads, 1);
    }
}
