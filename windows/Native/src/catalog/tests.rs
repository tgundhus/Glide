use super::*;

fn desktop(name: &str, path: &str) -> Entry {
    Entry {
        name: name.to_owned(),
        id: format!("Example.{name}"),
        target: path.to_owned(),
        arguments: String::new(),
        package: String::new(),
    }
}

pub(crate) fn synthetic_apps(names: &[&str]) -> Catalog {
    Catalog::index(
        names
            .iter()
            .map(|name| desktop(name, r"C:\Fixture\app.exe"))
            .collect(),
        |_| None,
    )
}

#[test]
fn shortcut_plans_use_the_executable_instead_of_the_start_label() {
    let apps = Catalog::index(
        vec![
            desktop("Work Browser", r"C:\Fixture\MSedge.EXE"),
            desktop("Brave", r"C:\Fixture\editor.exe"),
        ],
        |_| None,
    );
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    let compile = |text| crate::workflow::compile(text, &apps, &prefs);
    assert!(compile("Open Work Browser then next tab").is_some());
    assert!(compile("Open Brave").is_some());
    assert!(compile("Open Brave then next tab").is_none());
    assert!(compile("Open Brave then open Work Browser then next tab").is_some());
    assert!(compile("Open Work Browser then open Calculator then next tab").is_none());
}

#[test]
fn fast_lookup_requires_an_exact_unambiguous_start_entry() {
    let mut catalog = Catalog::index(
        vec![
            desktop("paint.net", r"C:\Fixture\paint.exe"),
            desktop("Microsoft Edge", r"C:\Fixture\msedge.exe"),
            desktop("Duplicate.app", r"C:\Fixture\first.exe"),
            desktop("duplicate.app", r"C:\Fixture\second.exe"),
        ],
        |_| None,
    );
    assert!(catalog.exact_installed("PAINT.NET"));
    for name in ["Edge", "browser", "duplicate.app", "notepad", "unknown.app"] {
        assert!(!catalog.exact_installed(name), "{name}");
    }
    catalog.import(&json!({"Favorites":[
        {"Name":"paint.net", "Path":r"C:\Other\paint.net.exe", "Fingerprint":"A".repeat(64)}
    ]}));
    assert!(!catalog.exact_installed("paint.net"));
}

fn package(name: &str, id: &str) -> Entry {
    Entry {
        name: name.to_owned(),
        id: id.to_owned(),
        package: id.split_once('!').unwrap().0.to_owned(),
        target: String::new(),
        arguments: String::new(),
    }
}

#[test]
fn dotted_product_names_respect_explicit_web_intent_and_ambiguity() {
    use crate::workflow::{Action, compile};
    let paint = desktop("paint.net", r"C:\Apps\paintdotnet.exe");
    let catalog = Catalog::index(
        vec![
            desktop("Battle.net", r"C:\Apps\Battle.net.exe"),
            paint.clone(),
        ],
        |_| None,
    );
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    for command in [
        "Launch Battle.net",
        "Open paint.net",
        "Åpne paint.net-appen",
    ] {
        assert!(
            matches!(
                compile(command, &catalog, &prefs).as_deref(),
                Some([Action::App(..)])
            ),
            "{command}"
        );
    }
    for command in [
        "Open paint.net in my browser",
        "Open https://battle.net",
        "Open vg.no",
        "Visit paint.net",
    ] {
        assert!(
            matches!(
                compile(command, &catalog, &prefs).as_deref(),
                Some([Action::Site(_)])
            ),
            "{command}"
        );
    }
    let duplicate = Catalog::index(vec![paint.clone(), paint], |_| None);
    assert!(compile("Open paint.net", &duplicate, &prefs).is_none());
}

#[test]
fn unavailable_start_labels_never_become_web_navigation_or_model_guesses() {
    use crate::workflow::{Action, compile};
    let blocked = |label| {
        let mut entry = desktop(label, r"C:\Apps\editor.exe");
        entry.arguments = "--open-profile".into();
        entry
    };
    let mut catalog = Catalog::index(vec![blocked("Paint.NET"), blocked("Draftpad")], |_| None);
    // A label obtained before the shell failed to read the remaining metadata.
    catalog.unavailable.insert("missing.app".into());
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    assert_eq!(catalog.indexed_count(), 0);
    for text in ["Open paint.net", "Åpne PAINT.NET", "Open missing.app"] {
        assert!(compile(text, &catalog, &prefs).is_none(), "{text}");
    }
    for text in ["Visit paint.net", "Open https://paint.net", "Open vg.no"] {
        assert!(
            matches!(
                compile(text, &catalog, &prefs).as_deref(),
                Some([Action::Site(_)])
            ),
            "{text}"
        );
    }
    assert!(!catalog.may_rank_role("Open the Draftpad app"));
    assert!(!catalog.may_rank_role("Open a program for writing in Draftpad"));
    catalog.replace_apps(Catalog::builtins());
    assert!(!catalog.has_direct_name("Paint.NET"));
}

#[test]
fn memory_labels_require_unique_desktop_targets_and_package_ids() {
    let catalog = Catalog::index(
        vec![
            desktop("Unique", r"C:\Apps\one.exe"),
            desktop("Shared", r"C:\Apps\shared.exe"),
            desktop("Other", r"C:\APPS\SHARED.EXE"),
            package("Teams", TEAMS),
            package("Teams Two", TEAMS),
            package("Outlook", OUTLOOK),
        ],
        |_| None,
    );
    let index = catalog.memory_index();
    for label in ["Unique", "Outlook"] {
        assert!(index.contains(label), "{label}");
    }
    for label in ["Shared", "Other", "Teams", "Teams Two", "Missing", "unique"] {
        assert!(!index.contains(label), "{label}");
    }
}

#[test]
fn chat_verification_uses_the_installed_identity() {
    let catalog = Catalog::index(
        vec![
            package("Microsoft Teams", TEAMS),
            desktop("Mattermost", r"C:\Program Files\Mattermost\Mattermost.exe"),
        ],
        |_| None,
    );
    for (name, teams) in [("Teams", true), ("Mattermost", false)] {
        let app = catalog.resolve(name).unwrap();
        assert!(crate::messages::verified_install(&app, teams));
        assert!(!crate::messages::verified_install(&app, !teams));
    }
}

#[test]
fn roles_require_an_unambiguous_installed_identity() {
    let team = package("Microsoft Teams", TEAMS);
    let mail = package("Outlook (ny)", OUTLOOK);
    let catalog = Catalog::index(vec![team.clone(), mail.clone()], |_| None);
    for query in [
        "mail",
        "My Email",
        "e-posten min",
        "min kalender",
        "innboks",
        "innboksa mi",
        "kalendaren min",
        "calendar",
    ] {
        assert_eq!(catalog.resolve(query).unwrap().name, mail.name);
    }
    assert_eq!(catalog.outlook().unwrap().name, mail.name);
    for query in [
        "chat",
        "teams",
        "møter",
        "meldinger",
        "meldingane",
        "microsoft teams",
    ] {
        assert_eq!(catalog.resolve(query).unwrap().name, team.name);
    }
    let more = Catalog::index(vec![team, desktop("Slack", r"C:\Apps\slack.exe")], |_| None);
    assert!(more.resolve("chat").is_none());
    assert_eq!(more.resolve("Teams").unwrap().name, "Microsoft Teams");
    assert!(more.resolve("Send to Teams").is_none());
}

#[test]
fn default_is_a_hint_to_retrieve_an_exact_catalog_entry() {
    let edge = desktop("Microsoft Edge", r"C:\Apps\msedge.exe");
    let chrome = desktop("Google Chrome", r"C:\Apps\chrome.exe");
    let catalog = Catalog::index(vec![edge.clone(), chrome.clone()], |key| {
        (key == "https").then(|| r"C:\Apps\CHROME.EXE".to_owned())
    });
    assert_eq!(
        catalog.resolve("nettleseren").unwrap().name,
        "Google Chrome"
    );
    assert_eq!(catalog.resolve("Edge").unwrap().name, "Microsoft Edge");
    let catalog = Catalog::index(vec![edge, chrome], |_| Some(r"C:\Other\chrome.exe".into()));
    assert!(catalog.resolve("browser").is_none());
    assert!(catalog.resolve("Google").is_none());
}

#[test]
fn named_app_wins_over_an_unrelated_association_without_rebinding_a_role() {
    let photos = desktop("Photos", r"C:\Apps\photos.exe");
    let paint = desktop("Paint", r"C:\Apps\paint.exe");
    let handler = |key: &str| (key == ".jpg").then(|| paint.target.clone());
    let catalog = Catalog::index(vec![photos.clone(), paint.clone()], handler);
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    assert!(matches!(
        crate::workflow::compile("Open Photos", &catalog, &prefs).as_deref(),
        Some([crate::workflow::Action::App(app, None)]) if app.installed_entry() == Some(&photos)
    ));
    assert!(catalog.bound_role("photos").is_none());
    assert!(
        catalog
            .described_role("Open a program for viewing photos")
            .is_none()
    );
    assert!(!catalog.role_options.iter().any(|(id, _)| id == "photos"));

    let localized = desktop("Bilder", r"C:\Apps\photos.exe");
    let catalog = Catalog::index(vec![localized.clone(), paint.clone()], handler);
    assert_eq!(
        catalog.resolve("Bilder").unwrap().installed_entry(),
        Some(&localized)
    );
    assert_eq!(
        catalog.resolve("photo viewer").unwrap().installed_entry(),
        Some(&paint)
    );
    assert!(catalog.resolve("bildene mine").is_some());

    let duplicate = Catalog::index(vec![photos.clone(), photos, paint.clone()], handler);
    assert!(duplicate.resolve("Photos").is_none());
}

#[test]
fn late_favorite_cannot_become_the_destination_of_a_cached_role() {
    let mut catalog = Catalog::index(vec![desktop("OneNote", r"C:\Apps\onenote.exe")], |_| None);
    assert_eq!(catalog.bound_role("notes").unwrap().name, "OneNote");
    let favorite =
        json!({"Name":"Notes", "Path":r"C:\Apps\Notes.exe", "Fingerprint":"A".repeat(64)});
    catalog.import(&json!({"Favorites":[favorite]}));
    assert!(matches!(
        catalog.resolve("Notes").unwrap().source,
        Source::Favorite(_)
    ));
    assert!(catalog.bound_role("notes").is_none());
    assert!(
        catalog
            .described_role("Open something for taking notes")
            .is_none()
    );
    catalog.import(&json!({"Favorites":[favorite, favorite]}));
    assert!(catalog.resolve("Notes").is_none());
    catalog.import(&json!({}));
    assert_eq!(catalog.bound_role("notes").unwrap().name, "OneNote");
}

#[test]
fn ranking_lists_follow_favorite_edits_and_background_scans() {
    let snapshot = || synthetic_apps(&["OneNote", "Excel"]);
    let mut catalog = snapshot();
    let original = catalog.role_options.clone();
    let original_groups = catalog.shortlists.clone();
    let is_offered = |catalog: &Catalog| {
        catalog
            .role_options
            .iter()
            .chain(catalog.shortlists.values().flatten())
            .any(|(id, _)| id == "notes")
    };
    assert!(is_offered(&catalog));
    let favorite = json!({"Name":"Notes","Path":r"C:\Apps\Notes.exe","Fingerprint":"B".repeat(64)});
    for entries in [json!([favorite]), json!([favorite, favorite])] {
        catalog.import(&json!({"Favorites":entries}));
        assert!(!is_offered(&catalog));
        catalog.replace_apps(snapshot());
        assert!(!is_offered(&catalog));
        assert!(catalog.bound_role("notes").is_none());
        catalog.import(&Value::Null);
        assert_eq!(catalog.role_options, original);
        assert_eq!(catalog.shortlists, original_groups);
    }
}

#[test]
fn unverified_default_does_not_make_the_only_other_browser_the_default() {
    let edge = desktop("Microsoft Edge", r"C:\Apps\msedge.exe");
    for handler in [Err(()), Ok(Some(r"C:\Other\firefox.exe".to_owned()))] {
        let catalog =
            Catalog::index_snapshot(vec![edge.clone()], HashSet::new(), HashSet::new(), |_| {
                handler.clone()
            });
        assert!(catalog.resolve("my browser").is_none());
        assert!(catalog.resolve("nettleseren").is_none());
        assert!(
            catalog
                .described_role("Open a program to browse the web")
                .is_none()
        );
        assert!(!catalog.role_options.iter().any(|(id, _)| id == "browser"));
        assert_eq!(catalog.resolve("Edge").unwrap().name, edge.name);
    }
    let catalog = Catalog::index(vec![edge.clone()], |_| None);
    assert_eq!(catalog.resolve("my browser").unwrap().name, edge.name);
}

#[test]
fn alternate_browser_names_participate_in_ambiguity_checks() {
    let firefox = desktop("Mozilla Firefox", r"C:\Apps\firefox.exe");
    let edge = desktop("Edge", r"C:\Apps\msedge.exe");
    let single = Catalog::index(vec![firefox.clone()], |_| None);
    assert_eq!(single.resolve("nettleseren").unwrap().name, firefox.name);
    let both = Catalog::index(vec![firefox, edge], |_| None);
    assert!(both.resolve("browser").is_none());
    assert_eq!(both.resolve("Firefox").unwrap().name, "Mozilla Firefox");
}

#[test]
fn blocked_or_ambiguous_app_cannot_launch() {
    let wrong = desktop("Microsoft Edge", r"C:\Apps\notepad.exe");
    let mut custom = desktop("Chat", r"C:\Apps\start.exe");
    custom.arguments = "--arbitrary".into();
    let entries = vec![
        desktop("Editor", r"C:\Apps\one.exe"),
        desktop("EDITOR", r"C:\Apps\two.exe"),
        desktop("Terminal", r"C:\Apps\ok.exe"),
        wrong,
        custom,
    ];
    let catalog = Catalog::index(entries, |_| None);
    for query in [
        "editor",
        "Terminal",
        "Edge",
        "Microsoft Edge",
        "Chat",
        "cmd",
        "notepad --run",
    ] {
        assert!(catalog.resolve(query).is_none(), "{query}");
    }
}

#[test]
fn duplicate_aliases_and_role_candidates_do_not_disappear_into_fallbacks() {
    let catalog = Catalog::index(
        vec![
            package("Microsoft Teams", TEAMS),
            desktop("Slack", r"C:\Apps\slack.exe"),
            desktop("SLACK", r"C:\Other\slack.exe"),
        ],
        |_| None,
    );
    assert!(catalog.resolve("chat").is_none());
    assert!(!catalog.role_options.iter().any(|(id, _)| id == "chat"));
    assert_eq!(catalog.resolve("Teams").unwrap().name, "Microsoft Teams");

    // The shell can report a duplicate display name before the second
    // shortcut's target can be read. Its absence must not unlock an alias.
    let catalog = Catalog::index_snapshot(
        vec![package("Microsoft Teams", TEAMS)],
        HashSet::from(["teams".into()]),
        HashSet::new(),
        |_| Ok(None),
    );
    assert!(catalog.resolve("Teams").is_none());
    assert!(catalog.resolve("Microsoft Teams").is_some());
}

#[test]
fn blocked_start_labels_cannot_redirect_aliases_or_make_other_apps_unique() {
    let mut blocked = desktop("Chrome", r"C:\Apps\chrome.exe");
    blocked.arguments = "--profile-directory=Work".into();
    let chrome = desktop("Google Chrome", r"C:\Browser\chrome.exe");
    let catalog = Catalog::index_snapshot(
        vec![
            blocked,
            chrome.clone(),
            package("Microsoft Teams", TEAMS),
            desktop("Spotify", r"C:\Apps\spotify.exe"),
        ],
        HashSet::new(),
        HashSet::from(["slack".into(), "music".into(), "calculator".into()]),
        |_| Ok(None),
    );
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    for request in [
        "Open Chrome",
        "Åpne nettleseren",
        "Open a program to browse the web",
        "Open chat",
        "Åpne musikk",
        "Open Calculator then open Chrome",
    ] {
        assert!(
            crate::workflow::compile(request, &catalog, &prefs).is_none(),
            "{request}"
        );
    }
    assert!(
        !catalog
            .role_options
            .iter()
            .any(|(id, _)| matches!(id.as_str(), "browser" | "chat" | "music"))
    );
    assert!(catalog.resolve("Calculator").is_some());
    assert_eq!(
        catalog.resolve("Google Chrome").unwrap().installed_entry(),
        Some(&chrome)
    );
    assert_eq!(catalog.resolve("Teams").unwrap().name, "Microsoft Teams");
}

#[test]
fn ambiguous_package_ids_cannot_make_an_alternative_the_only_chat_app() {
    let first = package("Teams Work", TEAMS);
    let second = package("Teams Personal", TEAMS);
    let slack = desktop("Slack", r"C:\Apps\slack.exe");
    let catalog = Catalog::index(vec![first, second, slack], |_| None);
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    assert!(catalog.resolve("teams").is_none());
    assert!(catalog.resolve("chat").is_none());
    assert!(catalog.bound_role("chat").is_none());
    assert!(crate::workflow::compile("Open chat", &catalog, &prefs).is_none());
    assert_eq!(catalog.resolve("Slack").unwrap().name, "Slack");
}

#[test]
fn literal_requests_never_fall_through_to_other_model_options() {
    let catalog = Catalog::index(
        vec![
            desktop("Microsoft Edge", r"C:\Apps\msedge.exe"),
            desktop("Google Chrome", r"C:\Apps\chrome.exe"),
            desktop("Photos", r"C:\Apps\photos.exe"),
            desktop("Editor", r"C:\Apps\editor.exe"),
            desktop("Editor", r"C:\Other\editor.exe"),
        ],
        |_| None,
    );
    assert!(catalog.resolve("browser").is_none());
    for request in [
        "Open a browser app",
        "Åpne en nettleser app",
        "Open the Editor app",
        "Open a Chrome app",
        "Open the Slack app",
        "Open a Slack  app",
        "Åpne Teams app",
        "Open the music player",
        "Åpne en bildeviser app",
    ] {
        for ending in ["", ".", "!", "?", "?!"] {
            let text = format!("{request}{ending}");
            assert!(!catalog.may_rank_role(&text), "{text}");
        }
    }
    for request in [
        "Open a tool for reading books",
        "Åpne et program for å redigere bilder",
    ] {
        assert!(catalog.may_rank_role(request), "{request}");
    }
}

#[test]
fn ordinary_bilingual_names_compile_without_a_worker() {
    let catalog = Catalog::index(vec![desktop("Word", r"C:\Office\winword.exe")], |_| None);
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    for (query, target) in [
        ("Open the file manager", "File Explorer"),
        ("Åpne filbehandleren min", "File Explorer"),
        ("Åpne tekstbehandleren", "Word"),
        ("Open the text editor", "Notepad"),
        ("Åpne teksteditoren", "Notepad"),
    ] {
        let steps = crate::workflow::compile(query, &catalog, &prefs).unwrap();
        assert!(
            matches!(&steps[..], [crate::workflow::Action::App(app, None)] if app.name == target),
            "{query}"
        );
    }
}

#[test]
fn exact_protocol_and_role_order() {
    let catalog = Catalog::index(vec![package("Samtaler", TEAMS)], |_| None);
    assert_eq!(
        catalog
            .role_options
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["files", "text_editor", "calculator", "chat", "meetings"]
    );
    for (id, _) in &catalog.role_options {
        assert!(catalog.resolve(id).is_some());
    }
    let src = Target {
        window: 1,
        pid: 2,
        process: "glide".into(),
    };
    let dst = Target {
        window: 3,
        pid: 4,
        process: "notepad".into(),
    };
    let builtin = catalog.resolve("Notisblokk").unwrap();
    assert_eq!(builtin.action, json!({"builtin":{"name":"notepad"}}));
    assert_eq!(
        builtin.activation(&src, &dst),
        json!({"activate":{"window":1,"pid":2,"destination":3,"owner":4,"app":{"builtin":"notepad"}}})
    );
    let installed = catalog.resolve("Teams").unwrap();
    assert_eq!(installed.action["installed"]["entry"]["id"], TEAMS);
    assert_eq!(
        installed.activation(&src, &dst)["activate"]["app"]["installed"],
        installed.action["installed"]["entry"]
    );
}

#[test]
fn complete_purpose_requests_resolve_locally_to_one_installed_app() {
    let catalog = Catalog::index(
        vec![
            desktop("Excel", r"C:\Fixture\excel.exe"),
            desktop("PowerPoint", r"C:\Fixture\powerpnt.exe"),
            desktop("Word", r"C:\Fixture\winword.exe"),
            desktop("Spotify", r"C:\Fixture\spotify.exe"),
            desktop("Photos", r"C:\Fixture\photos.exe"),
            desktop("OneNote", r"C:\Fixture\onenote.exe"),
            desktop("Microsoft Edge", r"C:\Fixture\msedge.exe"),
            desktop("VLC media player", r"C:\Fixture\vlc.exe"),
        ],
        |_| None,
    );
    for (request, name) in [
        ("Open a tool for editing spreadsheets", "Excel"),
        ("Åpne et program til å lage regneark.", "Excel"),
        (
            "Launch an application for making slide presentations",
            "PowerPoint",
        ),
        ("Opne eit verktøy for å laga presentasjonar", "PowerPoint"),
        ("Open something to write a document", "Word"),
        ("Åpne noe for å spille musikk", "Spotify"),
        ("Open an app for listening to music", "Spotify"),
        ("Åpne en app for å se på bilder", "Photos"),
        ("Open something for taking notes", "OneNote"),
        ("Open a program for reading PDF files", "Microsoft Edge"),
        ("Åpne en app for å lese PDF-filer", "Microsoft Edge"),
        ("Open a program to browse the web", "Microsoft Edge"),
        ("Opne noko for å sjå videoar", "VLC media player"),
        ("Åpne et program for å redigere ren tekst", "Notepad"),
        ("Open something to manage my files", "File Explorer"),
        ("Open a tool for doing calculations", "Calculator"),
    ] {
        let id = catalog
            .described_role(request)
            .unwrap_or_else(|| panic!("{request}"));
        assert_eq!(catalog.resolve(id).unwrap().name, name, "{request}");
        let prefs = crate::Prefs::from_settings(Some(&json!({})));
        assert!(
            matches!(
                crate::workflow::compile(request, &catalog, &prefs).as_deref(),
                Some([crate::workflow::Action::App(app, None)]) if app.name == name
            ),
            "{request}"
        );
    }
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    assert!(matches!(
        crate::workflow::compile("Open a tool for editing spreadsheets then open a program to play music", &catalog, &prefs).as_deref(),
        Some([crate::workflow::Action::App(a,None), crate::workflow::Action::App(b,None)]) if a.name == "Excel" && b.name == "Spotify"
    ));
    assert!(
        crate::workflow::compile(
            "Open a tool for editing spreadsheets then open missing-program",
            &catalog,
            &prefs
        )
        .is_none()
    );
    for (name, expected) in [
        ("my audio player", "Spotify"),
        ("videospilleren min", "VLC media player"),
        ("ordbehandleren", "Word"),
        ("picture viewer", "Photos"),
    ] {
        assert_eq!(catalog.resolve(name).unwrap().name, expected);
    }
}

#[test]
fn descriptions_never_grant_a_second_action_or_override_an_identity() {
    let catalog = Catalog::index(
        vec![
            desktop("Word", r"C:\Office\winword.exe"),
            desktop("Word processor", r"C:\Other\processor.exe"),
            desktop("Editor", r"C:\Other\editor.exe"),
            desktop("Spotify", r"C:\Apps\spotify.exe"),
            desktop("iTunes", r"C:\Apps\itunes.exe"),
            desktop("Excel", r"C:\Apps\excel.exe"),
            desktop("Excel", r"C:\Other\excel.exe"),
        ],
        |_| None,
    );
    for request in [
        "Open a tool for editing spreadsheets",
        "Open a tool for editing documents and sending them",
        "Open a program for editing documents in Word",
        "Open an app to play music",
        "Open an app to edit photos",
        "Open something to read mail",
        "Open an app to check my calendar",
        "Open an app for sending messages",
        "Open a tool to write text\nOpen Notes",
        "Open an app to edit text and click Send",
        "Åpne et program for å skrive til Lars",
        "Åpne noe for å redigere dokumenter i Editor",
        "Åpne et program for å slette filer",
        "Don't open something to write a document",
        "Open something to write documents?",
    ] {
        assert_eq!(catalog.described_role(request), None, "{request}");
    }
    assert!(catalog.resolve("word processor").is_none());
    for request in [
        "Open an app to play music",
        "Open a tool for editing documents in Word.",
        "Open an app for editing slides in PowerPoint!",
    ] {
        assert!(catalog.role_query(request).is_none(), "{request}");
    }
    assert_eq!(catalog.resolve("Word").unwrap().name, "Word");
}

#[test]
fn cached_shortlists_remain_in_catalog_order() {
    let catalog = Catalog::index(
        vec![
            desktop("Excel", r"C:\Apps\excel.exe"),
            desktop("Word", r"C:\Office\winword.exe"),
            desktop("Spotify", r"C:\Apps\spotify.exe"),
            desktop("OneNote", r"C:\Apps\onenote.exe"),
        ],
        |_| None,
    );
    for (role, _) in &catalog.role_options {
        let related = roles::related(role);
        if let Some(&key) = related.first() {
            let expected: Vec<_> = catalog
                .role_options
                .iter()
                .filter(|(id, _)| related.contains(&id.as_str()))
                .cloned()
                .collect();
            assert_eq!(catalog.shortlists[key], expected);
        }
    }
}

#[test]
fn purpose_hints_narrow_choices_without_silently_substituting_roles() {
    for (text, id) in [
        ("Open a tool for editing spreadsheets", "spreadsheets"),
        ("Åpne et program for å lage presentasjoner", "presentations"),
        ("Open a program to play music", "music"),
        ("Åpne et program for å spille musikk", "music"),
        ("Open something for organizing PDF files", "pdf_reader"),
        ("Åpne noe for å vise PDF filer", "pdf_reader"),
        ("Open a tool to use as a file browser", "files"),
        ("Open something with a plain text editor", "text_editor"),
        ("Open an app to use as a word processor", "documents"),
    ] {
        assert_eq!(roles::purpose(&text.to_lowercase()), Ok(Some(id)), "{text}");
        assert!(roles::related(id).contains(&id));
        assert!(roles::related(id).len() < roles::ALL.len());
    }
    assert!(roles::purpose("open something for video meetings").is_err());
    assert!(roles::purpose("open something for pdf files with music").is_err());
    assert_eq!(roles::purpose("open something for drawing"), Ok(None));
}

#[test]
fn punctuated_role_queries_keep_the_same_identity_hint_and_worker_input() {
    let empty = Catalog::builtins();
    assert!(!empty.may_rank_role("Åpne et program for å redigere bilder."));
    assert!(!empty.may_rank_role("Open something for editing PDF files."));
    assert!(!empty.may_rank_role("Open something for video meetings."));
    let catalog = synthetic_apps(&["Photos"]);
    for (text, role) in [
        ("Open a tool to use as a file browser", "files"),
        ("Open a tool to use as a file  browser", "files"),
        ("Åpne et program for å redigere bilder", "photos"),
    ] {
        for suffix in ["", ".", "?", " !"] {
            let spoken = format!("{text}{suffix}");
            assert_eq!(
                catalog.role_query(&spoken),
                Some((text.replace("  ", " ").into(), Some(role))),
                "{spoken}"
            );
        }
    }
}

#[test]
#[ignore = "requires both verified Veya checkpoints plus GLIDE_TEST_VEYA_DIR and GLIDE_TEST_VEYA_HASH"]
fn real_bilingual_desktop_routes() {
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    // Synthetic Start entries only. Never read the current profile, windows,
    // associations or real app paths, and never dispatch a compiled action.
    let catalog = Catalog::index(
        vec![
            desktop("Microsoft Edge", r"C:\Fixture\msedge.exe"),
            package("Outlook", OUTLOOK),
            desktop("Spotify", r"C:\Fixture\spotify.exe"),
            desktop("VLC media player", r"C:\Fixture\vlc.exe"),
            desktop("Photos", r"C:\Fixture\photos.exe"),
            desktop("OneNote", r"C:\Fixture\onenote.exe"),
            desktop("Word", r"C:\Fixture\winword.exe"),
            desktop("Excel", r"C:\Fixture\excel.exe"),
            desktop("PowerPoint", r"C:\Fixture\powerpnt.exe"),
            package("Microsoft Teams", TEAMS),
            desktop("Visual Studio Code", r"C:\Fixture\code.exe"),
            desktop("Settings", r"C:\Fixture\settings.exe"),
        ],
        |_| None,
    );
    assert_eq!(catalog.role_options.len(), roles::ALL.len());
    let dir = std::path::PathBuf::from(std::env::var_os("GLIDE_TEST_VEYA_DIR").unwrap());
    let hash = std::env::var("GLIDE_TEST_VEYA_HASH").unwrap();
    let start = Instant::now();
    let mut client = crate::veya::open(&dir, &hash, false).unwrap();
    eprintln!(
        "Veya ready in {:?}, {} app roles",
        start.elapsed(),
        catalog.role_options.len()
    );
    let cancel = AtomicBool::new(false);
    let prefs = crate::Prefs::from_settings(Some(&json!({})));
    let mut wrong = 0;
    for (model, cases) in [
        (
            "english",
            [
                ("Open a tool for editing spreadsheets", "spreadsheets"),
                (
                    "Open something for making slide presentations",
                    "presentations",
                ),
                ("Open a program to play music", "music"),
                ("Open a program for viewing photos", "photos"),
                ("Open a tool for watching videos", "video"),
                ("Open a program to write documents", "documents"),
            ],
        ),
        (
            "multilingual",
            [
                ("Åpne et program for å redigere regneark", "spreadsheets"),
                ("Åpne et program for å lage presentasjoner", "presentations"),
                ("Åpne et program for å spille musikk", "music"),
                ("Åpne noe for å se bilder", "photos"),
                ("Åpne et program for å se videoer", "video"),
                ("Åpne et program for å skrive dokumenter", "documents"),
            ],
        ),
    ] {
        let mut correct = 0;
        let mut abstained = 0;
        for (text, expected) in cases {
            let mut first = None;
            let spoken = format!("{}.", text.replace(' ', "  "));
            for repeat in [false, true] {
                let text = if repeat { spoken.as_str() } else { text };
                let start = Instant::now();
                let choice = catalog
                    .suggest_role(&mut client, text, None, &cancel)
                    .unwrap();
                let elapsed = start.elapsed();
                let (used, cached, reason) = client.last_route.take().unwrap();
                eprintln!(
                    "{used} expected={expected} choice={choice:?} reason={reason} cached={cached} elapsed={elapsed:?}"
                );
                assert_eq!(used, model);
                assert_eq!(cached, repeat);
                if repeat {
                    assert_eq!(choice, first);
                    continue;
                }
                if let Some(id) = &choice {
                    let app = catalog.resolve(id).unwrap();
                    let phrase = format!("Open {}", id.replace('_', " "));
                    let plan = crate::workflow::compile(&phrase, &catalog, &prefs).unwrap();
                    assert!(
                        matches!(&plan[..], [crate::workflow::Action::App(found, _)] if found.action == app.action)
                    );
                    if id == expected {
                        correct += 1;
                    } else {
                        wrong += 1;
                    }
                } else {
                    abstained += 1;
                }
                first = choice;
            }
        }
        eprintln!(
            "{model} correct={correct}/{} abstained={abstained}",
            cases.len()
        );
        assert_eq!(correct, cases.len(), "missed a {model} route");
    }
    assert_eq!(wrong, 0, "unexpected local app suggestions");
}

#[test]
#[ignore = "Read local Start catalog, without launching apps or printing names"]
fn scan_real_apps() {
    let start = std::time::Instant::now();
    let catalog = load().expect("Start catalog scan failed");
    let loaded = start.elapsed();
    assert!(!catalog.apps.is_empty());
    assert!(
        catalog
            .role_options
            .iter()
            .all(|(role, _)| catalog.resolve(role).is_some())
    );
    eprintln!(
        "{} unique apps, {} resolved roles, {loaded:?} to index",
        catalog.apps.len(),
        catalog.role_options.len()
    );
}
