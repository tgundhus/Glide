use windows_sys::Win32::{Foundation::HWND, UI::Input::KeyboardAndMouse::*};

// Accept the same chords as the Windows settings recorder. In particular never
// reserve editing keys from another program if a preferences file is damaged.
pub(crate) fn parse(value: &str) -> Option<(u32, u32)> {
    let mut parts = value.split('+').map(str::trim);
    let key = parts.next_back()?.to_ascii_uppercase();
    let mut modifiers = 0;
    for name in parts {
        let flag = match name.to_ascii_uppercase().as_str() {
            "CTRL" => MOD_CONTROL,
            "SHIFT" => MOD_SHIFT,
            "ALT" => MOD_ALT,
            _ => return None,
        };
        if modifiers & flag != 0 {
            return None;
        }
        modifiers |= flag;
    }
    if modifiers & (MOD_CONTROL | MOD_ALT) == 0 {
        return None;
    }
    let single = modifiers.count_ones() == 1;
    let code = match key.as_bytes() {
        b"SPACE" if modifiers != MOD_ALT => VK_SPACE.into(),
        [c] if !single && c.is_ascii_alphanumeric() => u32::from(*c),
        [b'D', c] if !single && c.is_ascii_digit() => u32::from(*c),
        [b'F', ..] => {
            let n: u32 = key[1..].parse().ok()?;
            if !(1..=11).contains(&n) || (n == 4 && single) || format!("F{n}") != key {
                return None;
            }
            u32::from(VK_F1) + n - 1
        }
        _ => return None,
    };
    Some((modifiers, code))
}

pub(super) fn held((mods, key): (u32, u32)) -> bool {
    // SAFETY: only query the virtual keys of the registered push-to-talk chord.
    let down = |vk| unsafe { GetAsyncKeyState(vk) < 0 };
    down(key as i32)
        && [
            (MOD_CONTROL, VK_CONTROL),
            (MOD_SHIFT, VK_SHIFT),
            (MOD_ALT, VK_MENU),
        ]
        .into_iter()
        .all(|(flag, vk)| mods & flag == 0 || down(vk as i32))
}

pub(super) fn register(hwnd: HWND, bar: &str, voice: &str) -> (Option<String>, Option<String>) {
    assign(bar, voice, |id, mods, vk| {
        // SAFETY: hwnd belongs to the UI thread. Destroying it releases its registrations.
        unsafe { RegisterHotKey(hwnd, id, mods | MOD_NOREPEAT, vk) != 0 }
    })
}

fn assign(
    bar: &str,
    voice: &str,
    mut register: impl FnMut(i32, u32, u32) -> bool,
) -> (Option<String>, Option<String>) {
    let mut reserve = |id, name: &str| {
        let (mods, vk) = parse(name)?;
        register(id, mods, vk).then(|| name.to_owned())
    };
    // A conflict on one shortcut must not reassign the other action's
    // saved chord to it. Try both saved choices before either fallback.
    let bar = reserve(super::KEY_TYPE, bar);
    let voice = reserve(super::KEY_VOICE, voice);
    let bar = bar.or_else(|| {
        ["Ctrl + Space", "Ctrl + Alt + G"]
            .into_iter()
            .find_map(|name| reserve(super::KEY_TYPE, name))
    });
    let voice = voice.or_else(|| {
        [
            "Ctrl + Shift + Space",
            "Ctrl + Alt + Space",
            "Ctrl + Shift + G",
        ]
        .into_iter()
        .find_map(|name| reserve(super::KEY_VOICE, name))
    });
    (bar, voice)
}

pub(super) fn notice(
    bar: &str,
    bar_active: Option<&str>,
    voice: &str,
    voice_active: Option<&str>,
) -> Option<String> {
    let mut lines = Vec::new();
    for (action, saved, default, active) in [
        ("Command bar", bar, "Ctrl + Space", bar_active),
        ("Voice", voice, "Ctrl + Shift + Space", voice_active),
    ] {
        let wanted = if saved.trim().is_empty() {
            default
        } else {
            saved
        };
        match active {
            Some(key) if parse(wanted) == parse(key) => {}
            Some(key) => lines.push(format!("{action} shortcut unavailable. Use {key}.")),
            None => lines.push(format!("{action} shortcut unavailable.")),
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.push("Change shortcuts in Settings → All settings → Shortcuts.".into());
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bar_conflict_cannot_steal_the_saved_voice_chord() {
        for (saved, fallback) in [
            ("Ctrl+Space", "Ctrl + Alt + G"),
            ("Alt+Ctrl+G", "Ctrl + Space"),
        ] {
            let mut taken = vec![parse("Ctrl+Shift+Q").unwrap()];
            let (bar, voice) = assign("Ctrl+Shift+Q", saved, |_, mods, vk| {
                if taken.contains(&(mods, vk)) {
                    return false;
                }
                taken.push((mods, vk));
                true
            });
            assert_eq!(voice.as_deref(), Some(saved));
            assert_eq!(bar.as_deref(), Some(fallback));
            let warning = notice("Ctrl+Shift+Q", bar.as_deref(), saved, voice.as_deref()).unwrap();
            assert!(!warning.contains("Voice shortcut"));
        }
    }

    #[test]
    fn reports_each_conflict_with_the_registered_fallback_only() {
        assert_eq!(
            notice("", Some("Ctrl+Space"), "", Some("Ctrl+Shift+Space")),
            None
        );
        let both = notice("Ctrl+Alt+Q", Some("Ctrl+Space"), "Ctrl+Shift+V", None).unwrap();
        assert!(both.contains("Use Ctrl+Space."));
        assert!(both.contains("Voice shortcut unavailable."));
        assert!(!both.contains("Ctrl+Shift+V"));
        let voice = notice("", Some("Ctrl+Space"), "", Some("Ctrl+Shift+G")).unwrap();
        assert!(voice.contains("Ctrl+Shift+G"));
        assert!(!voice.contains("Command bar"));
    }

    #[test]
    fn accepts_saved_shortcuts_without_stealing_common_keys() {
        assert_eq!(
            parse(" Ctrl + SPACE "),
            Some((MOD_CONTROL, VK_SPACE as u32))
        );
        assert_eq!(
            parse("Ctrl+Shift+g"),
            Some((MOD_CONTROL | MOD_SHIFT, b'G' as u32))
        );
        assert_eq!(parse("Alt + F11"), Some((MOD_ALT, VK_F11 as u32)));
        assert_eq!(parse("Ctrl + Alt + D0"), parse("Ctrl+Alt+0"));
        for chord in [
            "",
            "alt+F4",
            "alt+space",
            "shift+g",
            "ctrl+c",
            "ctrl+ctrl+a",
            "F8",
            "ctrl+F12",
            "win+X",
            "ctrl + Alt + F01",
        ] {
            assert_eq!(parse(chord), None, "{chord}");
        }
    }
}
