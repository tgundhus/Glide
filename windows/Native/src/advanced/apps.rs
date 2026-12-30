use super::*;
use windows_sys::Win32::UI::Controls::Dialogs::*;

const ADD_APP: usize = 100;
const REMOVE_APP: usize = 101;
const FAVORITES: usize = 102;
const DESTINATION: usize = 103;
const SAVED: usize = 104;
const REMOVE_MAIL: usize = 105;
const SERVICE: usize = 106;
pub(super) const ADDRESS: usize = 107;
pub(super) const ADD_MAIL: usize = 108;
const SEARCH: usize = 109;
const ACCOUNT: usize = 110;
const INFO: usize = 111;
const SERVICES: [&str; 2] = ["Gmail", "Outlook"];

impl Panel<'_> {
    fn favorites(&self) -> Vec<String> {
        self.draft.borrow()["Favorites"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|app| app["Name"].as_str().unwrap_or("Unknown app").into())
            .collect()
    }

    fn addresses(&self) -> Vec<(String, String)> {
        if self.flag("AnonymousMode") {
            return Vec::new();
        }
        self.draft.borrow()["Mail"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| {
                let provider = v["Provider"].as_str().unwrap_or("");
                let address = v["Address"].as_str().unwrap_or("");
                (
                    mail::key(provider, address),
                    format!("{provider}  {address}"),
                )
            })
            .collect()
    }

    fn destinations(&self) -> Vec<(String, String)> {
        let mut choices = vec![
            ("".into(), "Automatic".into()),
            ("Outlook".into(), "Outlook for Windows".into()),
            ("Google".into(), "Gmail and Google Calendar".into()),
            ("OutlookWeb".into(), "Outlook on the web".into()),
        ];
        choices.extend(self.addresses());
        choices
    }

    pub(super) fn apps(&self) {
        if self.editor.get() != vocabulary::Page::Closed {
            self.vocabulary();
            return;
        }
        let favorites = self.favorites();
        self.item(ADD_APP,[20,65,134,34],"Add app…",Action,"Choose a trusted local executable missing from Start. Glide checks its fingerprint before use.");
        if let Some(name) = favorites.get(self.favorite.get()) {
            self.item(
                FAVORITES,
                [166, 65, 258, 34],
                name,
                Choice,
                "Select a saved app.",
            );
            self.item(
                REMOVE_APP,
                [434, 65, 96, 34],
                "Remove",
                Action,
                "Remove this shortcut. The app stays installed.",
            );
        } else {
            self.item(
                INFO,
                [166, 72, 360, 36],
                "Glide also finds apps in Start automatically.",
                Note,
                "",
            );
        }
        let key = self.value("MailDefault");
        let destinations = self.destinations();
        let destination = destinations
            .iter()
            .find(|d| d.0 == key)
            .unwrap_or(&destinations[0]);
        self.caption(DESTINATION, 123, "Mail and calendar");
        self.item(
            DESTINATION,
            [180, 123, 350, 34],
            &destination.1,
            Choice,
            "Choose where Glide opens your inbox and calendar.",
        );
        if self.flag("AnonymousMode") {
            self.item(
                112,
                [20, 184, 500, 46],
                "Anonymous mode pauses saved inboxes, account discovery and spelling hints.",
                Note,
                "",
            );
            return;
        }
        if let Some((_, name)) = self.addresses().get(self.mailbox.get()) {
            self.item(
                SAVED,
                [20, 174, 400, 34],
                name,
                Choice,
                "Choose an approved email address.",
            );
            self.item(
                REMOVE_MAIL,
                [434, 174, 96, 34],
                "Remove",
                Action,
                "Remove this saved address.",
            );
        }
        self.item(
            SERVICE,
            [20, 226, 127, 34],
            SERVICES[self.service.get()],
            Choice,
            "Select Gmail or Outlook.",
        );
        self.item(
            ADDRESS,
            [168, 234, 257, 19],
            "",
            Field(254, false),
            "Enter your email address.",
        );
        self.item(
            ADD_MAIL,
            [447, 226, 83, 34],
            "Add",
            Action,
            "Add this inbox to your approved addresses on this PC.",
        );
        self.item(
            SEARCH,
            [20, 279, 200, 34],
            "Find Outlook accounts",
            Action,
            "Look for local Outlook accounts. Choose an address before adding it.",
        );
        let count = self.discovered.borrow().len();
        if count > 0 {
            self.item(
                ACCOUNT,
                [233, 279, 297, 34],
                &format!("Choose an account ({count})"),
                Choice,
                "Select an address to review before adding it.",
            );
        }
        self.item(
            vocabulary::NAMES,
            [20, 334, 200, 34],
            "Spelling hints",
            Action,
            "Teach local speech recognition how to spell a name or app.",
        );
        self.item(
            vocabulary::IMPORT,
            [233, 334, 297, 34],
            "Import names and inboxes",
            Action,
            "Review suggestions from another assistant. Only approved items are saved.",
        );
    }

    pub(super) fn app_command(&self, id: usize) {
        if self.flag("AnonymousMode") && (SAVED..=ACCOUNT).contains(&id) {
            return;
        }
        match id {
            ADD_APP => {
                let Some(path) = pick(self.hwnd) else {
                    return;
                };
                self.start_job(None, "Checking the selected app…", move |_, _| {
                    crate::catalog::favorite(&path).map(jobs::Event::Favorite)
                });
            }
            FAVORITES => {
                if let Some(i) = self.select(id, &self.favorites()) {
                    self.favorite.set(i);
                    self.refresh();
                }
            }
            REMOVE_APP => self.remove("Favorites", self.favorite.replace(0)),
            DESTINATION => {
                let choices = self.destinations();
                let labels = choices.iter().map(|v| &v.1).collect::<Vec<_>>();
                if let Some(index) = self.select(id, &labels) {
                    self.draft.borrow_mut()["MailDefault"] = json!(choices[index].0);
                    self.refresh();
                }
            }
            SAVED => {
                let labels = self
                    .addresses()
                    .into_iter()
                    .map(|v| v.1)
                    .collect::<Vec<_>>();
                if let Some(index) = self.select(id, &labels) {
                    self.mailbox.set(index);
                    self.refresh();
                }
            }
            REMOVE_MAIL => {
                let i = self.mailbox.replace(0);
                if self
                    .addresses()
                    .get(i)
                    .is_some_and(|v| v.0 == self.value("MailDefault"))
                {
                    self.draft.borrow_mut()["MailDefault"] = json!("");
                }
                self.remove("Mail", i);
            }
            SERVICE => {
                if let Some(i) = self.select(id, &SERVICES) {
                    self.service.set(i);
                    self.refresh();
                }
            }
            ADD_MAIL => {
                let address = self.text(ADDRESS);
                if !mail::valid_address(&address) {
                    self.note("Enter one valid email address.");
                    return;
                }
                let provider = SERVICES[self.service.get()];
                let key = mail::key(provider, &address);
                let entries = self.addresses();
                if entries.iter().any(|v| v.0 == key) {
                    self.note("That address is already saved.");
                    return;
                }
                if self.append("Mail", json!({"Provider":provider,"Address":address})) {
                    self.mailbox.set(entries.len());
                    self.set_text(ADDRESS, "");
                    self.note("Save to keep this inbox.");
                    self.refresh();
                }
            }
            SEARCH => self.start_job(None, "Looking for Outlook accounts…", |cancel, _| {
                Ok(jobs::Event::Accounts(mail::discover(cancel)))
            }),
            ACCOUNT => {
                let rows = self.discovered.borrow().clone();
                let labels = rows.iter().map(|v| &v.1).collect::<Vec<_>>();
                if let Some(i) = self.select(id, &labels) {
                    let (provider, address) = &rows[i];
                    self.service.set(usize::from(provider != "Gmail"));
                    self.set_text(ADDRESS, address);
                    self.refresh();
                }
            }
            _ if !self.flag("AnonymousMode") => self.vocabulary_command(id),
            _ => {}
        }
    }

    fn append(&self, key: &str, item: Value) -> bool {
        let mut p = self.draft.borrow_mut();
        if p[key].is_null() {
            p[key] = json!([]);
        }
        if let Some(array) = p[key].as_array_mut().filter(|items| items.len() < 256) {
            array.push(item);
            true
        } else {
            drop(p);
            self.note("Check the saved list before adding another entry.");
            false
        }
    }

    fn remove(&self, key: &str, index: usize) {
        if let Some(array) = self.draft.borrow_mut()[key]
            .as_array_mut()
            .filter(|v| index < v.len())
        {
            array.remove(index);
        }
        self.note("Save to keep this change.");
        self.refresh();
    }

    pub(super) fn add_favorite(&self, app: Value) {
        let Some(name) = app["Name"].as_str() else {
            return;
        };
        let entries = self.favorites();
        if entries
            .iter()
            .any(|v| v.to_lowercase() == name.to_lowercase())
        {
            self.note("Remove the saved app with this name before replacing it.");
            return;
        }
        if self.append("Favorites", app) {
            self.favorite.set(entries.len());
            self.note("Save to add this app.");
            self.refresh();
        }
    }
}

fn pick(hwnd: HWND) -> Option<String> {
    let mut path = vec![0u16; 32768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: w!("Windows apps\0*.exe\0"),
        lpstrTitle: w!("Choose a trusted app"),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_DONTADDTORECENT
            | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: the modal file picker writes only to our sized buffer. The
    // catalog validates the chosen path and hashes the file without running it.
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        return None;
    }
    String::from_utf16(&path[..path.iter().position(|u| *u == 0)?]).ok()
}
