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

pub(super) fn register(hwnd: HWND, id: i32, choices: &[&str]) -> Option<String> {
    for name in choices {
        if let Some((mods, vk)) = parse(name) {
            // SAFETY: hwnd belongs to the UI thread. Destroying it releases its registrations.
            if unsafe { RegisterHotKey(hwnd, id, mods | MOD_NOREPEAT, vk) } != 0 {
                return Some((*name).to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
