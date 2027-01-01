//! Question-only transport for explicitly selected local servers and Clicky Workers.
mod winhttp;
mod wire;

use regex::Regex;
use serde_json::Value;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

const SETUP: &str = "Check the model and server in Settings.";
const UNAVAILABLE: &str = "Glide couldn't reach the selected provider.";
const INVALID: &str = "The provider didn't return a complete text answer.";
const STOPPED: &str = "Stopped.";
const TIMEOUT: &str = "The provider took too long to respond.";
const CHANGED: &str = "The window or provider changed. No question was shared.";

struct Gateway {
    endpoint: String,
    encrypted: String,
    provider: String,
}

struct Target {
    host: String,
    port: u16,
    secure: bool,
    model: String,
    gateway: Option<Gateway>,
}

fn target(profile: &Value) -> Option<Target> {
    let local = match profile.get("Client") {
        Some(value) => match value.as_str()? {
            "server" => true,
            "" => false,
            _ => return None,
        },
        None => false,
    };
    let endpoint = profile[if local { "LocalEndpoint" } else { "Endpoint" }].as_str()?;
    let model = profile[if local { "LocalModel" } else { "Model" }].as_str()?;
    static MODEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[^\s\p{Cc}\p{Cf}]+\z").unwrap());
    if endpoint.len() > 512 || model.encode_utf16().count() > 128 || !MODEL.is_match(model) {
        return None;
    }
    // Parse only the canonical chat route. Never pass arbitrary URLs or paths to WinHTTP.
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(https?)://([a-zA-Z0-9.-]+|\[::1\])(?::([0-9]{1,5}))?/v1/chat/completions\z")
            .unwrap()
    });
    let parts = URL.captures(endpoint)?;
    let secure = &parts[1] == "https";
    let host = parts[2].to_ascii_lowercase();
    let port = match parts.get(3) {
        Some(n) => n.as_str().parse::<u16>().ok()?,
        None if secure => 443,
        None => 80,
    };
    let loopback = matches!(host.as_str(), "localhost" | "[::1]" | "127.0.0.1");
    if port == 0 || (!loopback && (local || !secure || !worker_host(&host))) {
        return None;
    }
    let gateway = if local {
        // Saved gateway settings coexist with local settings. Do not even copy them here.
        None
    } else {
        let provider = match profile.get("Provider") {
            Some(name) => name.as_str()?,
            None => "",
        };
        let encrypted = profile["EncryptedToken"].as_str()?;
        if !matches!(provider, "" | "openai" | "gemini" | "openrouter")
            || (model == "auto-fast" && provider.is_empty())
            || !(1..=8192).contains(&encrypted.len())
        {
            return None;
        }
        Some(Gateway {
            endpoint: endpoint.to_owned(),
            encrypted: encrypted.to_owned(),
            provider: provider.to_owned(),
        })
    };
    Some(Target {
        host,
        port,
        secure,
        model: model.to_owned(),
        gateway,
    })
}

// Keep the settings probe on the same canonical host and port as chat.
// Only the name "localhost" can refer to either loopback address.
pub(crate) fn local_probe(endpoint: &str) -> Option<(u16, &'static [IpAddr])> {
    const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let target = target(&serde_json::json!({
        "Client":"server", "LocalEndpoint":endpoint, "LocalModel":"check"
    }))?;
    let addresses: &[IpAddr] = match target.host.as_str() {
        "localhost" => &[V4, V6],
        "127.0.0.1" => &[V4],
        "[::1]" => &[V6],
        _ => return None,
    };
    Some((target.port, addresses))
}

fn worker_host(host: &str) -> bool {
    !matches!(
        host,
        "api.openai.com"
            | "api.anthropic.com"
            | "generativelanguage.googleapis.com"
            | "api.groq.com"
            | "openrouter.ai"
            | "api.mistral.ai"
    ) && host.len() <= 253
        && host
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.bytes().all(|b| b.is_ascii_alphabetic()))
        && host
            .split('.')
            .all(|s| (1..=63).contains(&s.len()) && !s.starts_with('-') && !s.ends_with('-'))
}

pub fn label(profile: &Value) -> Option<String> {
    let target = target(profile)?;
    Some(
        match target
            .gateway
            .as_ref()
            .map(|gateway| gateway.provider.as_str())
        {
            Some("openai") => "OpenAI",
            Some("gemini") => "Gemini",
            Some("openrouter") => "OpenRouter",
            Some(_) => "Clicky gateway",
            None if target.port == 11434 => "Ollama",
            None if target.port == 1234 => "LM Studio",
            None => "Local server",
        }
        .to_owned(),
    )
}

// WinHTTP is synchronous. A cancelled read can still be unwinding on Windows.
// Cap outstanding workers even if the user repeatedly stops a stalled server.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
struct Slot;

impl Drop for Slot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
pub fn ask(profile: &Value, messages: &[Value], cancel: &AtomicBool) -> Result<String, String> {
    ask_checked(profile, messages, cancel, || true)
}

pub fn ask_checked(
    profile: &Value,
    messages: &[Value],
    cancel: &AtomicBool,
    current: impl Fn() -> bool + Send + 'static,
) -> Result<String, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    let target = target(profile).ok_or(SETUP)?;
    let request = wire::encode(&target.model, messages)?;
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    let deadline = Instant::now() + Duration::from_secs(40);
    IN_FLIGHT
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
            (count < 6).then_some(count + 1)
        })
        .map_err(|_| "A previous request is still stopping. Try again shortly.")?;
    let slot = Slot;
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("glide-http".into())
        .spawn(move || {
            let _slot = slot;
            let result = winhttp::post(target, request, current, || {
                signal.load(Ordering::Acquire) || Instant::now() >= deadline
            });
            let _ = tx.send(result);
        })
        .map_err(|_| UNAVAILABLE)?;
    loop {
        let result = rx.recv_timeout(Duration::from_millis(12));
        let cancelled = cancel.load(Ordering::Acquire);
        if cancelled || Instant::now() >= deadline {
            stop.store(true, Ordering::Release);
            return Err(if cancelled { STOPPED } else { TIMEOUT }.into());
        }
        match result {
            Ok(answer) => return answer,
            Err(RecvTimeoutError::Disconnected) => return Err(UNAVAILABLE.into()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests;
