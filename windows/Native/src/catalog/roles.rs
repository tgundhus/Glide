use super::{App, Catalog, OUTLOOK, TEAMS, unique};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::HSTRING;

enum DefaultApp {
    None,
    Builtin(&'static str),
    Association(&'static str),
}

pub(super) struct Role {
    pub id: &'static str,
    pub description: &'static str,
    aliases: &'static [&'static str],
    apps: &'static [&'static str],
    default: DefaultApp,
}

// Preserve the evaluated AppRoles.All order even as installations change.
pub(super) const ALL: &[Role] = &[
    Role {
        id: "browser",
        description: "web browser, internet, websites, surfing the web",
        aliases: &[
            "browser",
            "web browser",
            "internet browser",
            "webbrowser",
            "nettleserapp",
            "internet",
            "internett",
            "nettleser",
            "nettleseren",
            "nettlesar",
            "nettlesaren",
        ],
        apps: &[
            "Microsoft Edge",
            "Edge",
            "Google Chrome",
            "Chrome",
            "Firefox",
            "Mozilla Firefox",
            "Brave",
            "Opera",
            "Vivaldi",
            "Arc",
        ],
        default: DefaultApp::Association("https"),
    },
    Role {
        id: "mail",
        description: "email, inbox, mail app",
        aliases: &[
            "mail",
            "email",
            "e-mail",
            "e-post",
            "epost",
            "mailen",
            "eposten",
            "e-posten",
            "inbox",
            "mailbox",
            "innboks",
            "innboksen",
            "inboxen",
            "innboksa",
        ],
        apps: &[
            "Outlook",
            "Outlook (new)",
            "Outlook (classic)",
            OUTLOOK,
            "Mail",
            "Thunderbird",
        ],
        default: DefaultApp::Association("mailto"),
    },
    Role {
        id: "calendar",
        description: "calendar, schedule, agenda, appointments",
        aliases: &[
            "calendar",
            "kalender",
            "kalenderen",
            "kalendaren",
            "agenda",
            "timeplan",
        ],
        apps: &[
            "Outlook",
            "Outlook (new)",
            "Outlook (classic)",
            OUTLOOK,
            "Calendar",
        ],
        default: DefaultApp::None,
    },
    Role {
        id: "music",
        description: "music player, songs, tunes, audio, playlists",
        aliases: &[
            "music",
            "musikk",
            "musikken",
            "music player",
            "audio player",
            "musikkavspiller",
            "musikkavspilleren",
            "musikkspiller",
            "musikkspilleren",
            "musikkspelar",
            "musikkspelaren",
        ],
        apps: &[
            "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify",
            "Spotify",
            "Apple Music",
            "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic",
            "Media Player",
            "iTunes",
        ],
        default: DefaultApp::None,
    },
    Role {
        id: "video",
        description: "video player, movies, films, watching clips",
        aliases: &[
            "video",
            "videos",
            "videoer",
            "videoar",
            "video player",
            "movie player",
            "videospiller",
            "videospilleren",
            "videoavspiller",
            "videoavspilleren",
            "videospelar",
            "film",
            "filmer",
        ],
        apps: &[
            "Media Player",
            "VLC media player",
            "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic",
        ],
        default: DefaultApp::Association(".mp4"),
    },
    Role {
        id: "photos",
        description: "photos, pictures, images, gallery",
        aliases: &[
            "photos",
            "photo",
            "pictures",
            "images",
            "photo viewer",
            "image viewer",
            "picture viewer",
            "bilder",
            "bildene",
            "bilete",
            "bileta",
            "bildeviser",
            "bildeviseren",
            "biletvisar",
            "biletvisaren",
        ],
        apps: &[
            "Photos",
            "Microsoft.Windows.Photos_8wekyb3d8bbwe!App",
            "Microsoft.OneDrive.Photos_8wekyb3d8bbwe!OneDrive.App",
        ],
        default: DefaultApp::Association(".jpg"),
    },
    Role {
        id: "files",
        description: "file manager, folders, my documents folder",
        aliases: &[
            "files",
            "file explorer",
            "file manager",
            "file browser",
            "explorer",
            "filer",
            "filene",
            "filutforsker",
            "filutforskeren",
            "filutforskar",
            "filutforskaren",
            "filbehandler",
            "filbehandleren",
            "filbehandlar",
            "filbehandlaren",
        ],
        apps: &["File Explorer"],
        default: DefaultApp::Builtin("file explorer"),
    },
    Role {
        id: "notes",
        description: "notes, note taking, jotting things down",
        aliases: &[
            "notes",
            "note",
            "note taking",
            "note-taking",
            "notater",
            "notatene",
            "notatbok",
            "notatboka",
        ],
        apps: &[
            "OneNote",
            "Sticky Notes",
            "Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App",
            "Obsidian",
            "Notion",
        ],
        default: DefaultApp::None,
    },
    Role {
        id: "text_editor",
        description: "plain text editor, notepad",
        aliases: &[
            "text editor",
            "plain text editor",
            "notepad",
            "teksteditor",
            "teksteditoren",
            "tekstredigerer",
            "tekstredigereren",
            "notisblokk",
            "notisblokken",
            "notisblokka",
        ],
        apps: &["Notepad"],
        default: DefaultApp::Builtin("notepad"),
    },
    Role {
        id: "calculator",
        description: "calculator, arithmetic, math",
        aliases: &[
            "calculator",
            "calc",
            "kalkulator",
            "kalkulatoren",
            "regnemaskin",
            "regnemaskinen",
            "reknemaskin",
            "reknemaskina",
        ],
        apps: &["Calculator"],
        default: DefaultApp::Builtin("calculator"),
    },
    Role {
        id: "documents",
        description: "word processor, writing documents and letters",
        aliases: &[
            "documents",
            "document",
            "dokumenter",
            "dokumentet",
            "word processor",
            "word processing",
            "ordbehandler",
            "ordbehandleren",
            "tekstbehandler",
            "tekstbehandleren",
            "tekstbehandlar",
            "tekstbehandlaren",
        ],
        apps: &["Word"],
        default: DefaultApp::None,
    },
    Role {
        id: "spreadsheets",
        description: "spreadsheet program, tables, budgets",
        aliases: &[
            "spreadsheets",
            "spreadsheet",
            "spreadsheet editor",
            "regneark",
            "regnearket",
            "rekneark",
            "reknearket",
            "sheets",
        ],
        apps: &["Excel"],
        default: DefaultApp::None,
    },
    Role {
        id: "presentations",
        description: "presentation slides, slideshow",
        aliases: &[
            "presentations",
            "presentation",
            "presentasjon",
            "presentasjonen",
            "presentasjoner",
            "presentasjonar",
            "slides",
            "slideshow",
            "slide editor",
            "slide presentations",
            "lysbilder",
        ],
        apps: &["PowerPoint"],
        default: DefaultApp::None,
    },
    Role {
        id: "chat",
        description: "chat app, instant messages, messaging",
        aliases: &[
            "chat",
            "chats",
            "chatten",
            "messages",
            "meldinger",
            "meldingar",
            "meldingane",
        ],
        apps: &[
            "Microsoft Teams",
            TEAMS,
            "Slack",
            "com.tinyspeck.slackdesktop_8yrtsj140pw4g!Slack",
            "Mattermost",
            "Discord",
            "WhatsApp",
        ],
        default: DefaultApp::None,
    },
    Role {
        id: "meetings",
        description: "video meetings, video calls, conferencing",
        aliases: &[
            "meetings",
            "meeting",
            "møte",
            "møter",
            "møtet",
            "videomøte",
            "videomøter",
        ],
        apps: &["Microsoft Teams", TEAMS, "Zoom", "Zoom Workplace"],
        default: DefaultApp::None,
    },
    Role {
        id: "code_editor",
        description: "code editor, programming, writing code, IDE",
        aliases: &[
            "code editor",
            "source code editor",
            "code",
            "ide",
            "kodeeditor",
            "kodeeditoren",
            "koderedigerer",
            "koderedigereren",
        ],
        apps: &["Visual Studio Code", "Cursor", "Visual Studio 2022"],
        default: DefaultApp::None,
    },
    Role {
        id: "pdf_reader",
        description: "PDF reader, PDF viewer",
        aliases: &[
            "pdf reader",
            "pdfs",
            "pdf files",
            "pdf",
            "pdf viewer",
            "pdf-leser",
            "pdf-leseren",
            "pdf leser",
            "pdf leseren",
            "pdf-filer",
            "pdf filer",
        ],
        apps: &["Adobe Acrobat", "Microsoft Edge"],
        default: DefaultApp::Association(".pdf"),
    },
    Role {
        id: "settings",
        description: "system settings, preferences, control panel",
        aliases: &[
            "settings",
            "setting",
            "system settings",
            "windows settings",
            "innstillinger",
            "systeminnstillinger",
            "systeminnstillingene",
            "windows-innstillinger",
            "innstillingene",
            "innstillingar",
            "innstillingane",
        ],
        apps: &[
            "Settings",
            "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
        ],
        default: DefaultApp::None,
    },
];

impl Role {
    // A Windows association is a default for a task, not an override for
    // an explicitly named app such as Photos (or its localized name).
    // Keep reserved builtins and ambiguous descriptions like "word
    // processor" on the guarded role path.
    pub(super) fn allows_literal(&self, query: &str) -> bool {
        match self.default {
            DefaultApp::Builtin(_) => false,
            DefaultApp::Association(_) => query == subject(query),
            DefaultApp::None => query == self.id,
        }
    }

    pub fn bind(
        &self,
        catalog: &Catalog,
        handler: &impl Fn(&str) -> Result<Option<String>, ()>,
    ) -> Option<App> {
        match self.default {
            DefaultApp::Builtin(name) => return Some(App::builtin(name)),
            DefaultApp::Association(key) => {
                if let Some(identity) = handler(key).ok()? {
                    // Windows supplies a hint only. Send the original unmodified Start
                    // entry, never the command, path or arguments in the association.
                    let preferred = catalog.packaged(&identity).or_else(|| {
                        unique(catalog.apps.values().filter(|e| {
                            e.package.is_empty() && e.target.eq_ignore_ascii_case(&identity)
                        }))
                    });
                    // A configured but unverified handler is not permission
                    // to choose a different candidate from the Start menu.
                    return preferred.map(App::installed);
                }
            }
            DefaultApp::None => {}
        }
        // A filtered or unreadable candidate cannot make another app unique.
        if (!catalog.duplicates.is_empty() || !catalog.unavailable.is_empty())
            && self.apps.iter().any(|name| {
                let key = name.to_lowercase();
                catalog.duplicates.contains(&key) || catalog.unavailable.contains(&key)
            })
        {
            return None;
        }
        let named = self
            .apps
            .iter()
            .filter(|name| !name.contains('!'))
            .filter_map(|name| catalog.apps.get(&name.to_lowercase()));
        // Preserve every label for a matching package until the final
        // uniqueness check. An ambiguous package is not an absent one.
        let packaged = self
            .apps
            .iter()
            .filter(|id| id.contains('!'))
            .flat_map(|id| {
                catalog
                    .apps
                    .values()
                    .filter(move |entry| !entry.package.is_empty() && entry.id == *id)
            });
        unique(named.chain(packaged)).map(App::installed)
    }
}

pub(super) fn subject(query: &str) -> &str {
    let without_prefix = [
        "my ", "the ", "a ", "an ", "our ", "min ", "mi ", "mitt ", "mine ", "den ", "det ", "en ",
        "ei ", "et ", "eit ",
    ]
    .iter()
    .find_map(|p| query.strip_prefix(p))
    .unwrap_or(query);
    let without_owner = [" min", " mi", " mitt", " mine"]
        .iter()
        .find_map(|s| without_prefix.strip_suffix(s))
        .unwrap_or(without_prefix);
    [
        " app",
        " application",
        " program",
        " appen",
        "-appen",
        " programmet",
    ]
    .iter()
    .find_map(|s| without_owner.strip_suffix(s))
    .unwrap_or(without_owner)
}

pub(super) fn named(query: &str) -> Option<&'static Role> {
    // Shared by exact lookup and each token in a Veya purpose request.
    // Duplicate vocabulary across roles must never depend on insertion order.
    static NAMES: LazyLock<HashMap<&str, Option<&Role>>> = LazyLock::new(|| {
        let mut names = HashMap::new();
        for role in ALL {
            for key in std::iter::once(role.id).chain(role.aliases.iter().copied()) {
                let found = names.entry(key).or_insert(Some(role));
                if found.is_some_and(|previous| previous.id != role.id) {
                    *found = None;
                }
            }
        }
        names
    });
    NAMES.get(subject(query)).copied().flatten()
}

// Only a complete, generic launch request qualifies. Consume every word.
// The verb describes a capability of the app, never a second operation.
pub(super) fn description(text: &str) -> Option<(&'static str, &str, &str)> {
    let (launch, request) = text.split_once(' ')?;
    if !matches!(launch, "open" | "launch" | "start" | "åpne" | "opne") {
        return None;
    }
    let (head, rest) = request.split_once(' ')?;
    let (kind, rest) = if matches!(head, "a" | "an" | "et" | "en" | "ei" | "eit") {
        rest.split_once(' ')?
    } else {
        (head, rest)
    };
    if !matches!(
        kind,
        "something"
            | "somewhere"
            | "tool"
            | "app"
            | "application"
            | "program"
            | "noe"
            | "noko"
            | "verktøy"
            | "verktøyet"
    ) {
        return None;
    }
    let task = ["for å ", "til å ", "for ", "to ", "å "]
        .iter()
        .find_map(|prefix| rest.strip_prefix(prefix))?;
    let (verb, object) = task.split_once(' ')?;
    let object = match verb {
        "listen" | "listening" => object.strip_prefix("to ")?,
        "lytte" => object.strip_prefix("til ")?,
        "se" | "sjå" => object.strip_prefix("på ").unwrap_or(object),
        _ => object,
    };
    let role = match object {
        "web" | "the web" | "nettet" => "browser",
        "songs" | "sanger" => "music",
        "movies" | "films" => "video",
        "text" | "plain text" | "tekst" | "ren tekst" => "text_editor",
        "source code" | "kode" | "kildekode" => "code_editor",
        "folders" | "mapper" => "files",
        "calculations" | "math" | "regnestykker" | "utregninger" => "calculator",
        _ => named(object)?.id,
    };
    let create = matches!(
        verb,
        "create" | "creating" | "make" | "making" | "lage" | "laga" | "opprette"
    );
    let edit = matches!(verb, "edit" | "editing" | "redigere" | "redigera");
    let write = matches!(verb, "write" | "writing" | "skrive" | "skriva");
    let view = matches!(verb, "view" | "viewing" | "se" | "sjå" | "vise");
    let matched = match role {
        "documents" => create || edit || write,
        "spreadsheets" | "presentations" => create || edit,
        "text_editor" | "code_editor" => write || edit,
        "notes" => write || matches!(verb, "take" | "taking" | "ta"),
        "music" => matches!(
            verb,
            "play" | "playing" | "listen" | "listening" | "spille" | "spele" | "lytte"
        ),
        "video" => {
            view || matches!(
                verb,
                "watch" | "watching" | "play" | "playing" | "spille" | "spele"
            )
        }
        "photos" => view || matches!(verb, "browse" | "browsing"),
        "pdf_reader" => view || matches!(verb, "read" | "reading" | "lese" | "lesa"),
        "browser" => matches!(verb, "browse" | "browsing" | "surf" | "surfing" | "surfe"),
        "files" => {
            view || matches!(
                verb,
                "browse" | "browsing" | "manage" | "managing" | "organisere"
            )
        }
        "calculator" => matches!(verb, "do" | "doing" | "perform" | "performing" | "løse"),
        _ => false,
    };
    matched.then_some((role, task, object))
}

// Preserve catalog order and expose only related alternatives to Veya. The
// evidence must come from the user's words, never from observed window text.
pub(super) fn purpose(mut lower: &str) -> Result<Option<&'static str>, ()> {
    let mut hint = None;
    // Match the longest catalog alias before considering individual words.
    // "file browser" is a file manager and "PDF files" is one purpose.
    while !lower.is_empty() {
        let mut end = lower.find(' ').unwrap_or(lower.len());
        let mut found = named(&lower[..end]);
        for boundary in lower
            .match_indices(' ')
            .map(|(i, _)| i)
            .chain(std::iter::once(lower.len()))
            .skip(1)
            .take(2)
        {
            if let Some(role) = named(&lower[..boundary]) {
                end = boundary;
                found = Some(role);
            }
        }
        if let Some(role) = found {
            if hint.is_some_and(|id| id != role.id) {
                return Err(());
            }
            hint = Some(role.id);
        }
        lower = lower[end..].trim_start();
    }
    Ok(hint)
}

pub(super) fn related(id: &str) -> &'static [&'static str] {
    const GROUPS: &[&[&str]] = &[
        // File content, including slides with photos, music or video, shares
        // one comparison group within Veya's single-pass option limit.
        &[
            "music",
            "video",
            "photos",
            "documents",
            "spreadsheets",
            "presentations",
        ],
        &["notes", "text_editor", "code_editor"],
        &["mail", "calendar", "chat", "meetings"],
        &["files", "browser", "pdf_reader"],
    ];
    GROUPS
        .iter()
        .copied()
        .find(|group| group.contains(&id))
        .unwrap_or_default()
}

pub(super) fn known_app(name: &str) -> bool {
    // Query text has already been folded once by the caller.
    static KNOWN: LazyLock<HashSet<String>> = LazyLock::new(|| {
        ALL.iter()
            .flat_map(|role| role.apps)
            .filter(|candidate| !candidate.contains('!'))
            .map(|candidate| candidate.to_lowercase())
            .collect()
    });
    KNOWN.contains(name)
}

fn read(root: HKEY, path: &str, name: &str) -> Result<Option<String>, ()> {
    let mut data = [0u16; 4096];
    let mut size = size_of_val(&data) as u32;
    // SAFETY: Both UTF-16 strings are terminated; size is the buffer capacity in bytes.
    let result = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(path),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if matches!(result, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    result.ok().map_err(|_| ())?;
    let data = data
        .get(..size as usize / 2)
        .and_then(|v| v.strip_suffix(&[0]))
        .ok_or(())?;
    if data.contains(&0) || data.is_empty() {
        return Err(());
    }
    String::from_utf16(data).map(Some).map_err(|_| ())
}

// Only a missing UserChoice allows a fallback to a unique role candidate.
pub(super) fn default_handler(key: &str) -> Result<Option<String>, ()> {
    let path = if key.starts_with('.') {
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{key}\UserChoice")
    } else {
        format!(r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{key}\UserChoice")
    };
    let Some(id) = read(HKEY_CURRENT_USER, &path, "ProgId")? else {
        return Ok(None);
    };
    if id.len() > 200 || id.contains(['\\', '/']) || id.contains(char::is_control) {
        return Err(());
    }
    if let Some(app) = read(
        HKEY_CLASSES_ROOT,
        &format!(r"{id}\Application"),
        "AppUserModelID",
    )? {
        return Ok(Some(app));
    }
    let command = read(HKEY_CLASSES_ROOT, &format!(r"{id}\shell\open\command"), "")?.ok_or(())?;
    let command = command.trim();
    let path = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"').ok_or(())?.0
    } else {
        &command[..command.to_ascii_lowercase().find(".exe").ok_or(())? + 4]
    };
    Ok(Some(path.to_owned()))
}
