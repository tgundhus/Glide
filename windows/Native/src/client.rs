//! A PATH entry, a profile, a signed binary and a
//! signed-in first-party account are separate checks. Only the final call has
//! access to any text from the conversation.
mod models;
mod process;
mod sources;
pub(crate) mod trust;
mod wire;

use regex::Regex;
use serde_json::Value;
use std::{
    sync::{
        LazyLock, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const SETUP: &str = "Check the selected client and sign-in in Settings.";
const INVALID: &str = "The client didn't return a complete text answer.";
const STOPPED: &str = "Stopped.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Client {
    Codex,
    Claude,
}

impl Client {
    fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Codex => "ChatGPT",
            Self::Claude => "Claude",
        }
    }

    fn cache(self) -> &'static Mutex<Option<Ready>> {
        static CODEX: Mutex<Option<Ready>> = Mutex::new(None);
        static CLAUDE: Mutex<Option<Ready>> = Mutex::new(None);
        match self {
            Self::Codex => &CODEX,
            Self::Claude => &CLAUDE,
        }
    }
}

struct Settings<'a> {
    client: Client,
    path: &'a str,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    sources: sources::Sources,
}

impl<'a> Settings<'a> {
    fn parse(profile: &'a Value) -> Option<Self> {
        let (client, section) = match profile["Client"].as_str()? {
            "codex" => (Client::Codex, "Codex"),
            "claude" => (Client::Claude, "Claude"),
            _ => return None,
        };
        let options = &profile[section];
        if !(options.is_null() || options.is_object()) {
            return None;
        }
        let get = |key: &str| match options.get(key) {
            Some(value) => value.as_str(),
            None => Some(""),
        };
        let path = get("Path")?;
        let arguments = get("Arguments")?;
        let sources = sources::Sources::parse(get("Sources")?)?;
        if (client != Client::Claude && sources.enabled())
            || arguments.len() > 192
            || arguments.chars().any(char::is_control)
            || (!path.is_empty()
                && (!trust::valid_path(path) || !path.to_ascii_lowercase().ends_with(".exe")))
        {
            return None;
        }
        let mut config = Self {
            client,
            path,
            model: None,
            effort: None,
            sources,
        };
        let mut words = arguments.split(' ').filter(|s| !s.is_empty());
        while let Some(flag) = words.next() {
            let value = words.next()?;
            match flag {
                "--model" | "-m" if config.model.is_none() && models::valid_model(value) => {
                    config.model = Some(value)
                }
                "--effort"
                    if config.effort.is_none()
                        && matches!(value, "low" | "medium" | "high" | "xhigh") =>
                {
                    config.effort = Some(value)
                }
                _ => return None,
            }
        }
        Some(config)
    }

    fn select(&self, visual: bool) -> Result<(Option<String>, Option<String>), String> {
        match self.client {
            Client::Codex => models::resolve(self.model, self.effort, visual),
            Client::Claude if self.model.is_none() => Ok((
                Some("haiku".into()),
                Some(self.effort.unwrap_or("low").into()),
            )),
            Client::Claude => Ok((
                self.model.map(str::to_owned),
                self.effort.map(str::to_owned),
            )),
        }
    }
}

pub fn label(profile: &Value) -> Option<String> {
    Some(Settings::parse(profile)?.client.label().into())
}

pub fn valid(profile: &Value) -> bool {
    Settings::parse(profile).is_some()
}

// Hold the verified image across optional window capture, not just a boolean
// result. One request consumes the lease, even if it fails or is cancelled.
pub struct Connection<'a> {
    settings: Settings<'a>,
    lease: trust::Lease,
}

pub fn connect(profile: &Value) -> Result<Connection<'_>, String> {
    let settings = Settings::parse(profile).ok_or(SETUP)?;
    let lease = trust::verified(settings.client, settings.path).ok_or(SETUP)?;
    Ok(Connection { settings, lease })
}

#[derive(Clone, Copy)]
struct Features {
    images: bool,
    sources: bool,
}

struct Ready {
    image: trust::Identity,
    features: Features,
    until: Instant,
}

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err(STOPPED.into())
    } else {
        Ok(())
    }
}

fn first_party(client: Client, out: &str, err: &str) -> bool {
    match client {
        Client::Codex => {
            let mut status = out
                .lines()
                .chain(err.lines())
                .map(str::trim)
                .filter(|line| line.starts_with("Logged in using ") || *line == "Not logged in");
            status.next() == Some("Logged in using ChatGPT") && status.next().is_none()
        }
        Client::Claude => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Account {
                logged_in: bool,
                auth_method: String,
                api_provider: String,
            }
            serde_json::from_str::<Account>(out).is_ok_and(|a| {
                a.logged_in && a.auth_method == "claude.ai" && a.api_provider == "firstParty"
            })
        }
    }
}

fn images_supported(client: Client, help: &str) -> bool {
    static CODEX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*(?:-i,\s*)?--image\s+<").unwrap());
    match client {
        Client::Codex => CODEX.is_match(help),
        Client::Claude => {
            help.contains("stream-json")
                && ["--input-format", "--output-format", "--verbose"]
                    .iter()
                    .all(|flag| {
                        help.lines()
                            .any(|line| line.split_whitespace().next() == Some(*flag))
                    })
        }
    }
}

fn capabilities(
    client: Client,
    run: impl Fn(&[&str]) -> Result<(String, String), String> + Sync,
) -> Result<Features, String> {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,6}\b").unwrap());
    let (help, flags): (&[&str], &[&str]) = match client {
        Client::Codex => (
            &["exec", "--help"],
            &[
                "--ignore-user-config",
                "--ignore-rules",
                "--ephemeral",
                "--json",
                "--model",
            ],
        ),
        Client::Claude => (
            &["--help"],
            &[
                "--safe-mode",
                "--strict-mcp-config",
                "--tools",
                "--no-session-persistence",
                "--model",
                "--effort",
            ],
        ),
    };
    let (version, help) = std::thread::scope(|scope| {
        let version = scope.spawn(|| run(&["--version"]));
        let help = run(help);
        (version.join(), help)
    });
    let version = version.map_err(|_| SETUP)??.0;
    let help = help?.0;
    if !version.to_ascii_lowercase().contains(client.id())
        || !VERSION.is_match(&version)
        || !flags.iter().all(|flag| {
            help.split_whitespace()
                .any(|word| word.trim_end_matches(',') == *flag)
        })
    {
        return Err(format!("Update {} to enable Glide.", client.label()));
    }
    if client == Client::Codex {
        let features = run(&["features", "list"])?.0;
        if !wire::features_available(&features) {
            return Err("Update Codex to enable Glide.".into());
        }
    }
    let sources = client == Client::Claude
        && ["--setting-sources", "--allowedTools", "--disallowedTools"]
            .iter()
            .all(|flag| {
                help.split_whitespace()
                    .any(|word| word.trim_end_matches(',') == *flag)
            });
    Ok(Features {
        images: images_supported(client, &help),
        sources,
    })
}

fn probe(
    client: Client,
    known: Option<Features>,
    run: impl Fn(&[&str]) -> Result<(String, String), String> + Sync,
) -> Result<Features, String> {
    let features = match known {
        Some(features) => features,
        None => capabilities(client, &run)?,
    };
    let auth: &[&str] = match client {
        Client::Codex => &["login", "status"],
        Client::Claude => &["--safe-mode", "auth", "status", "--json"],
    };
    let (out, err) = run(auth)?;
    first_party(client, &out, &err)
        .then_some(features)
        .ok_or_else(|| format!("Sign in with your {} account.", client.label()))
}

// Concurrent questions share one probe. A cancelled caller must not wait for
// another client's process, and later stages may not reset the probe budget.
fn probe_lock<'a>(
    cache: &'a Mutex<Option<Ready>>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<MutexGuard<'a, Option<Ready>>, String> {
    loop {
        process::check(cancel, deadline)?;
        match cache.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(_)) => return Err(SETUP.into()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn ready(
    client: Client,
    lease: &trust::Lease,
    cancel: &AtomicBool,
    refresh: bool,
) -> Result<Features, String> {
    check(cancel)?;
    let deadline = Instant::now() + Duration::from_secs(6);
    let image = lease.identity();
    let mut state = probe_lock(client.cache(), cancel, deadline)?;
    check(cancel)?;
    let known = state.as_ref().filter(|s| Some(&s.image) == image.as_ref());
    if let Some(previous) = known
        && !refresh
        && Instant::now() < previous.until
    {
        return Ok(previous.features);
    }
    let known = known.map(|s| s.features);
    *state = None;
    let features = probe(client, known, |args| {
        check(cancel)?;
        let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        process::run(&lease.path, &args, None, cancel, deadline, None, || true)
    })?;
    check(cancel)?;
    *state = image.map(|image| Ready {
        image,
        features,
        until: Instant::now() + Duration::from_secs(15),
    });
    Ok(features)
}

pub fn readiness(profile: &Value, cancel: &AtomicBool) -> String {
    let Some(settings) = Settings::parse(profile) else {
        return "Check the path, model and connector names.".into();
    };
    if cancel.load(Ordering::Acquire) {
        return STOPPED.into();
    }
    let client = settings.client;
    let Some(lease) = trust::verified(client, settings.path) else {
        return format!(
            "Install the signed {} client or check its path.",
            client.id()
        );
    };
    match ready(client, &lease, cancel, true) {
        Ok(features) if settings.sources.enabled() && !features.sources => {
            "Update Claude to use connectors.".into()
        }
        Ok(features) if features.images => "Ready · signed in".into(),
        Ok(_) => "Ready · text only".into(),
        Err(error) => error,
    }
}

pub fn setup(profile: &Value, update: bool) -> Result<(), String> {
    let settings = Settings::parse(profile).ok_or(SETUP)?;
    let client = settings.client;
    let lease = trust::verified(client, settings.path).ok_or(SETUP)?;
    *client.cache().lock().map_err(|_| SETUP)? = None;
    process::setup(client, lease, update)
}

// Planning receives only a caller-vetted goal and grammar, never a screen,
// connector or an earlier exchange. The caller must parse and verify each
// suggested command against the local action policy before dispatch.
pub fn plan(
    profile: &Value,
    prompt: &str,
    cancel: &AtomicBool,
    current: impl Fn() -> bool,
) -> Result<String, String> {
    check(cancel)?;
    let prompt = wire::Prompt::plan(prompt).ok_or("Glide couldn't prepare a plan.")?;
    connect(profile)?.dispatch(prompt, cancel, current)
}

impl Connection<'_> {
    pub fn ask(
        self,
        messages: &[Value],
        cancel: &AtomicBool,
        current: impl Fn() -> bool,
    ) -> Result<String, String> {
        check(cancel)?;
        let prompt = wire::prompt(messages).ok_or("Glide couldn't prepare this question.")?;
        self.dispatch(prompt, cancel, current)
    }

    fn dispatch(
        self,
        prompt: wire::Prompt<'_>,
        cancel: &AtomicBool,
        current: impl Fn() -> bool,
    ) -> Result<String, String> {
        let Self { settings, lease } = self;
        let deadline = Instant::now() + Duration::from_secs(60);
        let client = settings.client;
        let features = ready(client, &lease, cancel, false)?;
        check(cancel)?;
        let visual = prompt.visual();
        let planning = prompt.planning();
        if !planning && !visual && settings.sources.enabled() && !features.sources {
            return Err("Update Claude to use connectors.".into());
        }
        if visual && !features.images {
            return Err(format!(
                "Update {} in Settings to include a window image.",
                client.label()
            ));
        }
        let (model, effort) = settings.select(visual)?;
        let req = wire::request(
            client,
            prompt,
            model.as_deref(),
            effort.as_deref(),
            &settings.sources,
        );
        check(cancel)?;
        if !current() {
            return Err("Context changed. Ask again with the app in front.".into());
        }
        let result = process::run(
            &lease.path,
            &req.args,
            Some(&req.input),
            cancel,
            deadline,
            req.file.as_deref(),
            current,
        )
        .and_then(|(out, _)| {
            check(cancel)?;
            wire::answer(client, &out).ok_or_else(|| INVALID.to_owned())
        });
        if result.is_err()
            && let Ok(mut state) = client.cache().try_lock()
        {
            *state = None;
        }
        let text = result?;
        if planning && !wire::valid_plan(&text) {
            return Err("I couldn't find a reliable next step.".into());
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queued_probes_honor_cancellation_and_expiry() {
        let cache = Mutex::new(None);
        let _busy = cache.lock().unwrap();
        let stop = AtomicBool::new(true);
        assert!(probe_lock(&cache, &stop, Instant::now() + Duration::from_secs(1)).is_err());
        stop.store(false, Ordering::Release);
        assert!(probe_lock(&cache, &stop, Instant::now()).is_err());
        drop(_busy);
        assert!(probe_lock(&cache, &stop, Instant::now() + Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn settings_only_accept_supported_profiles_and_valid_options() {
        let claude = json!({"Client":"claude","Claude":null});
        assert_eq!(label(&claude).as_deref(), Some("Claude"));
        assert_eq!(
            Settings::parse(&claude).unwrap().select(false).unwrap(),
            (Some("haiku".into()), Some("low".into()))
        );
        let codex = json!({"Client":"codex","Codex":{"Arguments":"--effort medium -m test-1.1"}});
        assert_eq!(label(&codex).as_deref(), Some("ChatGPT"));
        assert_eq!(
            Settings::parse(&codex).unwrap().select(false).unwrap(),
            (Some("test-1.1".into()), Some("medium".into()))
        );
        for args in [
            "--enable memories",
            "--model sk-example",
            "-m a --model b",
            "--effort highest",
            "--effort low\t--tools",
            "--model first&second",
            "-m",
            "--model --tools",
        ] {
            assert!(label(&json!({"Client":"codex","Codex":{"Arguments":args}})).is_none());
        }
        for invalid in [
            json!({"Client":"server"}),
            json!({"Client":"codex","Codex":{"Sources":"Some connector"}}),
            json!({"Client":"codex","Codex":{"Path":"tool.cmd"}}),
            json!({"Client":"codex","Codex":{"Arguments":null}}),
            json!({"Client":"claude","Claude":[]}),
        ] {
            assert!(!valid(&invalid));
        }
        assert_eq!(
            plan(&codex, "test", &AtomicBool::new(true), || true),
            Err(STOPPED.into())
        );
    }

    #[test]
    fn accept_only_first_party_account_status() {
        assert!(first_party(
            Client::Codex,
            "",
            "Logged in using ChatGPT\r\n"
        ));
        for status in [
            "Not logged in",
            "Logged in using API key",
            "Logged in using ChatGPT\nNot logged in",
        ] {
            assert!(!first_party(Client::Codex, status, ""));
        }
        let status = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty"}"#;
        assert!(first_party(Client::Claude, status, ""));
        for word in ["true", "claude.ai", "firstParty"] {
            assert!(!first_party(
                Client::Claude,
                &status.replace(word, "false"),
                ""
            ));
        }
    }

    #[test]
    fn probe_stops_before_auth_if_any_isolation_flag_is_missing() {
        let help = "--ignore-user-config --ignore-rules --ephemeral --json --model";
        let features = "apps stable\nshell_tool\nunified_exec\nmulti_agent\nhooks\nplugins\nview_image\nimage_generation\ncode_mode\nmemories\nskip_host_skill_discovery";
        for valid in [false, true] {
            let result = probe(Client::Codex, None, |args| {
                let out = match args {
                    ["--version"] => "codex-cli 0.12.34",
                    ["exec", "--help"] => help,
                    ["features", "list"] if valid => features,
                    ["features", "list"] => "apps\nshell_tool",
                    ["login", "status"] if valid => "Logged in using ChatGPT",
                    _ => panic!("unexpected probe"),
                };
                Ok((out.into(), String::new()))
            });
            assert_eq!(result.is_ok(), valid);
        }
        assert!(probe(Client::Claude,None, |args| {
            let out = match args {
                ["--version"] => "2.0.11 (Claude Code)",
                ["--help"] => "--safe-mode --strict-mcp-config --tools-extra --no-session-persistence --model --effort",
                _ => panic!("auth before verified capabilities"),
            };
            Ok((out.into(),String::new()))
        }).is_err());
    }

    #[test]
    fn visual_capabilities_require_exact_flags_and_stale_auth_is_rechecked() {
        assert!(images_supported(Client::Codex, "  -i, --image <PATH>"));
        assert!(!images_supported(
            Client::Codex,
            "--image-generation <PATH>"
        ));
        let help = "  --input-format stream-json\n --output-format stream-json\n --verbose";
        assert!(images_supported(Client::Claude, help));
        assert!(!images_supported(
            Client::Claude,
            &help.replace("--verbose", "--verbose-other")
        ));
        assert!(
            probe(
                Client::Codex,
                Some(Features {
                    images: true,
                    sources: false
                }),
                |args| {
                    assert_eq!(args, ["login", "status"]);
                    Ok(("Not logged in".into(), String::new()))
                }
            )
            .is_err()
        );
    }
}
