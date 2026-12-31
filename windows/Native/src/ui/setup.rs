//! A one-time invitation. Only an explicit click or Enter can open Downloads.
use super::{Panel, ResponseTx};
use std::{
    fs,
    io::ErrorKind,
    path::Path,
    sync::mpsc::{self, Receiver},
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW;

#[derive(Default)]
pub(super) enum Hint {
    #[default]
    Off,
    Checking(Receiver<()>),
    Visible,
}

// Keep the marker separate from the profile fingerprint used by live requests.
// An unreadable profile is not a first launch. Never replace an existing file.
fn first_use(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join("glide.json")).is_err_and(|e| e.kind() == ErrorKind::NotFound)
        && fs::create_dir_all(dir).is_ok()
        && fs::File::create_new(dir.join(".glide-setup-shown")).is_ok()
}

impl Panel {
    pub(super) fn check_setup_hint(&self) {
        let (send, rx) = mpsc::channel();
        self.setup_hint.replace(Hint::Checking(rx));
        let _ = std::thread::Builder::new()
            .name("Glide first launch".into())
            .spawn(move || {
                if let Some(root) = crate::veya::local_app_data()
                    && first_use(&root.join("Clicky"))
                    && send.send(()).is_ok()
                {
                    ResponseTx::wake();
                }
            });
    }

    pub(super) fn setup_visible(&self) -> bool {
        matches!(*self.setup_hint.borrow(), Hint::Visible)
    }

    pub(super) fn poll_setup_hint(&self) {
        let ready = match &*self.setup_hint.borrow() {
            Hint::Checking(rx) => rx.try_recv(),
            _ => return,
        };
        if matches!(ready, Err(mpsc::TryRecvError::Empty)) {
            return;
        }
        self.setup_hint.take();
        // SAFETY: check only the input on this UI thread before changing the arrow.
        let empty = unsafe { GetWindowTextLengthW(self.edit) == 0 };
        if ready.is_ok()
            && empty
            && !self.busy.get()
            && !self.suspended.get()
            && self.review.get().is_none()
        {
            self.setup_hint.replace(Hint::Visible);
            self.display_result("Set up voice and Veya. Click ↑ or press Enter.");
        }
    }
}

#[test]
fn only_a_new_profile_gets_one_invitation() {
    let dir = std::env::temp_dir().join(format!("glide-first-use-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let profile = dir.join("glide.json");
    fs::write(&profile, b"invalid").unwrap();
    assert!(!first_use(&dir));
    assert_eq!(fs::read(&profile).unwrap(), b"invalid");
    fs::remove_file(&profile).unwrap();
    assert!(first_use(&dir));
    assert!(!first_use(&dir));
    assert!(!profile.exists());
    fs::remove_file(dir.join(".glide-setup-shown")).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[cfg(test)]
pub(super) fn check_hidden_hint(panel: &Panel) {
    use super::*;

    let ready = || {
        let (tx, rx) = mpsc::channel();
        panel.setup_hint.replace(Hint::Checking(rx));
        tx.send(()).unwrap();
    };
    let arrow = |label: &str, visible: bool| {
        let mut text = [0; 64];
        // SAFETY: query the hidden test button's accessible name and own style.
        unsafe {
            let run = panel.buttons[1];
            let n = GetWindowTextW(run, text.as_mut_ptr(), text.len() as i32);
            assert_eq!(String::from_utf16_lossy(&text[..n as usize]), label);
            assert_eq!(
                GetWindowLongW(run, GWL_STYLE) as u32 & WS_VISIBLE != 0,
                visible
            );
        }
    };
    let enter = || {
        assert!(panel.key(&MSG {
            hwnd: panel.edit,
            message: WM_KEYDOWN,
            wParam: VK_RETURN as usize,
            ..Default::default()
        }));
    };
    ready();
    enter();
    panel.poll_setup_hint();
    arrow("Set up voice and Veya", true);
    // SAFETY: all changes are confined to the hidden smoke window.
    unsafe {
        assert_eq!(IsWindowVisible(panel.hwnd), 0);
        assert_eq!(GetWindowTextLengthW(panel.edit), 0);
        assert!(GetWindowTextLengthW(panel.result) > 0);
        assert!(!panel.busy.get() && !panel.escape.get());
        SetWindowTextW(panel.edit, w!("Open Calculator"));
        arrow("Run", true);
        assert_eq!(GetWindowTextLengthW(panel.result), 0);
        SetWindowTextW(panel.edit, w!(""));
        enter();
        arrow("Run", false);
        ready();
        SetWindowTextW(panel.edit, w!("Draft"));
        panel.poll_setup_hint();
        assert_eq!(GetWindowTextLengthW(panel.edit), 5);
        assert_eq!(GetWindowTextLengthW(panel.result), 0);
        SetWindowTextW(panel.edit, w!(""));
        ready();
        panel.message("Notice");
        panel.poll_setup_hint();
        assert_eq!(GetWindowTextLengthW(panel.result), 6);
        panel.message("");
    }
    ready();
    panel.review.set(Some(std::time::Instant::now()));
    panel.poll_setup_hint();
    assert!(!panel.setup_visible());
    panel.clear_review();
    ready();
    panel.poll_setup_hint();
    panel.command(HIDE);
    enter();
    arrow("Run", false);
    assert!(!panel.busy.get());
    for keyboard in [true, false] {
        ready();
        panel.poll_setup_hint();
        arrow("Set up voice and Veya", true);
        // Simulate an existing Escape registration so no global key is acquired.
        panel.escape.set(true);
        if keyboard {
            enter();
        } else {
            // SAFETY: click only this hidden panel's own native control.
            unsafe { SendMessageW(panel.buttons[1], BM_CLICK, 0, 0) };
        }
        assert!(panel.busy.get() && !panel.setup_visible());
        arrow("Stop", true);
        panel.reply(Reply::Hide);
        enter();
        arrow("Run", false);
        assert!(!panel.busy.get() && !panel.escape.get());
    }
}
