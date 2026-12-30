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
    assert!(!catalog.roles().iter().any(|(id, _)| id == "chat"));
    assert_eq!(catalog.resolve("Teams").unwrap().name, "Microsoft Teams");

    // The shell can report a duplicate display name before the second
    // shortcut's target can be read. Its absence must not unlock an alias.
    let catalog = Catalog::index_snapshot(
        vec![package("Microsoft Teams", TEAMS)],
        HashSet::from(["teams".into()]),
        |_| None,
    );
    assert!(catalog.resolve("Teams").is_none());
    assert!(catalog.resolve("Microsoft Teams").is_some());
}

#[test]
fn exact_protocol_and_role_order() {
    let catalog = Catalog::index(vec![package("Samtaler", TEAMS)], |_| None);
    assert_eq!(
        catalog
            .roles()
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["files", "text_editor", "calculator", "chat", "meetings"]
    );
    for (id, _) in catalog.roles() {
        assert!(catalog.resolve(&id).is_some());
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
#[ignore = "Read local Start catalog, without launching apps or printing names"]
fn scan_real_apps() {
    let start = std::time::Instant::now();
    let catalog = load();
    let loaded = start.elapsed();
    assert!(!catalog.apps.is_empty());
    assert!(
        catalog
            .roles()
            .into_iter()
            .all(|(role, _)| catalog.resolve(&role).is_some())
    );
    eprintln!(
        "{} unique apps, {} resolved roles, {loaded:?} to index",
        catalog.apps.len(),
        catalog.roles().len()
    );
}
