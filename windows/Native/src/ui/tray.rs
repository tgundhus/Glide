use super::*;

const SHOW: usize = 201;
const TALK: usize = 202;
const PREFS: usize = 203;
const EXIT: usize = 204;
const STATUS: usize = 205;

impl Panel {
    pub(super) fn tray(&self, action: NOTIFY_ICON_MESSAGE) {
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        let hint = if self.suspended.get() {
            "Glide settings".to_owned()
        } else {
            self.type_key
                .borrow()
                .as_ref()
                .map_or_else(|| "Glide".to_owned(), |key| format!("Glide · {key}"))
        };
        for (out, unit) in icon.szTip.iter_mut().zip(hint.encode_utf16().take(127)) {
            *out = unit;
        }
        // SAFETY: hwnd and icon are owned by the application until NIM_DELETE.
        unsafe {
            Shell_NotifyIconW(action, &icon);
        }
    }

    pub(super) fn menu_text(&self, id: usize) -> String {
        match id {
            SHOW => self.type_key.borrow().as_ref().map_or_else(
                || "Open Glide".to_owned(),
                |key| format!("Open Glide    {key}"),
            ),
            TALK if self.mic.get().can_stop() => "Stop listening".to_owned(),
            TALK => self
                .voice_label
                .borrow()
                .as_ref()
                .map_or_else(|| "Talk".to_owned(), |key| format!("Talk    {key}")),
            STATUS => "Glide status".to_owned(),
            PREFS => "Settings".to_owned(),
            EXIT => "Quit Glide".to_owned(),
            _ => String::new(),
        }
    }

    pub(super) fn menu(&self) {
        if self.suspended.get() {
            self.show();
            return;
        }
        self.remember();
        // SAFETY: TrackPopupMenu runs on the owner thread. Windows copies string
        // items and owner-drawn entries contain IDs only. No user text is retained.
        let id = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            for id in [SHOW, TALK, STATUS, PREFS, EXIT] {
                let flags = if id == STATUS
                    && (self.busy.get()
                        || self.review.get().is_some()
                        || GetWindowTextLengthW(self.edit) > 0)
                {
                    MF_GRAYED
                } else {
                    0
                };
                if self.contrast.get() {
                    AppendMenuW(
                        menu,
                        MF_STRING | flags,
                        id,
                        wide(&self.menu_text(id)).as_ptr(),
                    );
                } else {
                    AppendMenuW(menu, MF_OWNERDRAW | flags, id, null());
                }
            }
            let mut point = POINT::default();
            GetCursorPos(&mut point);
            SetForegroundWindow(self.hwnd);
            let id = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                self.hwnd,
                null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            id as usize
        };
        match id {
            SHOW => self.show(),
            TALK => self.voice(false),
            STATUS => self.dispatch(Request::Status),
            PREFS => self.dispatch(Request::Settings),
            EXIT => {
                // SAFETY: exits the message loop on the creating thread.
                unsafe {
                    PostQuitMessage(0);
                }
            }
            _ => {}
        }
    }
}
