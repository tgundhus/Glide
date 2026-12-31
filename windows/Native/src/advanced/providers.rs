use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use windows_sys::Win32::Security::Cryptography::*;

const SOURCE: usize = 51;
const CODEX_PATH: usize = 52;
const CODEX_ARGS: usize = 53;
const CLAUDE_PATH: usize = 54;
const CLAUDE_ARGS: usize = 55;
const CONNECTORS: usize = 56;
const LOCAL_URL: usize = 57;
const LOCAL_MODEL: usize = 58;
const URL: usize = 59;
const MODEL: usize = 60;
const TOKEN: usize = 61;
const REFRESH: usize = 62;
const SIGN_IN: usize = 63;
const UPDATE: usize = 64;
const INFO: usize = 65;
const OLLAMA: usize = 66;
const STUDIO: usize = 67;
const FORGET: usize = 68;
const OLLAMA_URL: &str = "http://127.0.0.1:11434/v1/chat/completions";
const STUDIO_URL: &str = "http://127.0.0.1:1234/v1/chat/completions";

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Source {
    Off,
    Codex,
    Claude,
    Server,
    Gateway(&'static str),
}

const PROVIDERS: &[(Source, &str)] = &[
    (Source::Off, "No provider"),
    (Source::Codex, "ChatGPT · Codex"),
    (Source::Claude, "Claude"),
    (Source::Server, "Local server"),
    (Source::Gateway("openai"), "OpenAI · gateway"),
    (Source::Gateway("gemini"), "Gemini · gateway"),
    (Source::Gateway("openrouter"), "OpenRouter · gateway"),
    (Source::Gateway(""), "Custom gateway"),
];

impl Source {
    pub(super) fn read(profile: &Value) -> Self {
        match profile["Client"].as_str().unwrap_or("") {
            "codex" => Self::Codex,
            "claude" => Self::Claude,
            "server" => Self::Server,
            "" if profile["Endpoint"].as_str().is_some_and(|s| !s.is_empty()) => {
                match profile["Provider"].as_str() {
                    Some("openai") => Self::Gateway("openai"),
                    Some("gemini") => Self::Gateway("gemini"),
                    Some("openrouter") => Self::Gateway("openrouter"),
                    _ => Self::Gateway(""),
                }
            }
            _ => Self::Off,
        }
    }

    fn cli(self) -> Option<(&'static str, usize, usize)> {
        match self {
            Self::Codex => Some(("Codex", CODEX_PATH, CODEX_ARGS)),
            Self::Claude => Some(("Claude", CLAUDE_PATH, CLAUDE_ARGS)),
            _ => None,
        }
    }
}

impl Panel<'_> {
    pub(super) fn providers(&self) {
        let source = self.provider.get();
        self.caption(SOURCE, 64, "Fallback provider");
        self.item(
            SOURCE,
            [178, 64, 352, 36],
            PROVIDERS.iter().find(|p| p.0 == source).map_or("", |p| p.1),
            Choice,
            "Glide tries local commands first. Choose what handles eligible questions.",
        );
        let field = |id, top, label, value: &str, limit, tip: &str| {
            self.caption(id, top, label);
            self.item(
                id,
                [188, top + 8, 332, 19],
                value,
                Field(limit, id == TOKEN),
                tip,
            );
        };
        match source {
            Source::Off => {
                self.item(
                    INFO,
                    [20, 136, 490, 48],
                    "Choose a provider to answer questions Glide can’t resolve on this PC.",
                    Note,
                    "",
                );
            }
            Source::Claude | Source::Codex => {
                let Some((section, path, args)) = source.cli() else {
                    return;
                };
                let options = self.draft.borrow()[section].clone();
                let value = |k: &str| options[k].as_str().unwrap_or("");
                self.item(
                    REFRESH,
                    [178, 113, 112, 34],
                    "Check again",
                    Action,
                    "Check the signed client and its sign-in state.",
                );
                self.item(
                    SIGN_IN,
                    [300, 113, 96, 34],
                    "Sign in",
                    Action,
                    "Open the verified client’s sign-in flow.",
                );
                self.item(
                    UPDATE,
                    [406, 113, 124, 34],
                    "Update client",
                    Action,
                    "Open the verified client’s update process.",
                );
                field(
                    path,
                    170,
                    "Client path",
                    value("Path"),
                    1024,
                    "Leave blank for automatic detection. Choose the signed client executable.",
                );
                field(
                    args,
                    216,
                    "Arguments",
                    value("Arguments"),
                    192,
                    "Optional --model and --effort values. Leave blank for automatic model selection.",
                );
                if source == Source::Claude {
                    field(
                        CONNECTORS,
                        262,
                        "Read-only sources",
                        value("Sources"),
                        248,
                        "Optional. Enter up to five connector names, separated by commas.",
                    );
                }
                self.item(INFO,[20,319,506,46],"Leave the path and arguments blank to detect the client and choose a fast model automatically.",Note,"");
            }
            Source::Server => {
                self.item(
                    OLLAMA,
                    [178, 113, 113, 34],
                    "Ollama",
                    Action,
                    "Use Ollama on port 11434.",
                );
                self.item(
                    STUDIO,
                    [301, 113, 114, 34],
                    "LM Studio",
                    Action,
                    "Use LM Studio on port 1234.",
                );
                self.item(
                    REFRESH,
                    [425, 113, 105, 34],
                    "Check port",
                    Action,
                    "Check whether the local server accepts connections. No message is sent.",
                );
                let endpoint = self.value("LocalEndpoint");
                field(
                    LOCAL_URL,
                    174,
                    "Local endpoint",
                    if endpoint.is_empty() {
                        OLLAMA_URL
                    } else {
                        &endpoint
                    },
                    512,
                    "Localhost only. Use the /v1/chat/completions route.",
                );
                field(
                    LOCAL_MODEL,
                    221,
                    "Model ID",
                    &self.local_model(&endpoint),
                    128,
                    "Use the exact ID of a model running on this PC.",
                );
                self.item(
                    INFO,
                    [20, 298, 502, 53],
                    "Choose a local server, then enter the model ID shown in the server app.",
                    Note,
                    "",
                );
            }
            Source::Gateway(vendor) => {
                field(
                    URL,
                    120,
                    "Gateway URL",
                    &self.value("Endpoint"),
                    512,
                    "Your Clicky Worker URL ending in /v1/chat/completions. Keep vendor keys on the Worker.",
                );
                field(
                    MODEL,
                    166,
                    "Model ID",
                    &self.gateway_model(vendor),
                    128,
                    "Use a model ID supported by the gateway.",
                );
                field(
                    TOKEN,
                    212,
                    "Gateway token",
                    "",
                    1025,
                    "Enter a gateway token, never a vendor API key. Changing the URL requires a new token.",
                );
                if !self.value("EncryptedToken").is_empty() {
                    self.item(
                        FORGET,
                        [20, 264, 164, 32],
                        "Forget gateway",
                        Action,
                        "Remove the saved gateway and token when you save.",
                    );
                }
                self.item(INFO,[20,311,507,55],"Use your Clicky Worker. Leave the token blank to keep a saved token for the same URL. Vendor keys stay on the Worker.",Note,"");
            }
        }
    }

    fn local_model(&self, endpoint: &str) -> String {
        if let Some(model) = self.local_models.borrow().get(endpoint) {
            return model.clone();
        }
        if !endpoint.is_empty() && endpoint == self.value("LocalEndpoint") {
            return self.value("LocalModel");
        }
        String::new()
    }

    pub(super) fn edited_field(&self, id: usize) {
        if !(CODEX_PATH..=TOKEN).contains(&id) {
            return;
        }
        self.stop_background();
        self.edited.set(true);
        if id == URL {
            // A pasted token belongs only to the endpoint the user saw.
            self.set_text(TOKEN, "");
        } else if id == LOCAL_URL {
            // Preset clicks and manually edited URLs use the same change notification.
            let model = self.local_model(&self.text(LOCAL_URL));
            if model != self.text(LOCAL_MODEL) {
                self.set_text(LOCAL_MODEL, &model);
            }
        } else if id == LOCAL_MODEL {
            let endpoint = self.text(LOCAL_URL);
            if matches!(endpoint.as_str(), OLLAMA_URL | STUDIO_URL)
                || (!endpoint.is_empty() && endpoint == self.value("LocalEndpoint"))
            {
                self.local_models
                    .borrow_mut()
                    .insert(endpoint, self.text(LOCAL_MODEL));
            }
        }
        self.note("");
    }

    fn selected_client(&self) -> Result<Value, String> {
        let Some((section, path, args)) = self.provider.get().cli() else {
            return Err("Select a client.".into());
        };
        let options = json!({"Path":self.text(path),"Arguments":self.text(args),
            "Sources":if section=="Claude"{self.text(CONNECTORS)}else{String::new()}});
        let profile = json!({"Client":section.to_ascii_lowercase(),(section):options});
        if !client::valid(&profile) {
            return Err("Check the client path, arguments and sources.".into());
        }
        Ok(profile)
    }

    pub(super) fn check_provider(&self, explicit: bool) {
        let source = self.provider.get();
        if source.cli().is_some() {
            let selected = match self.selected_client() {
                Ok(v) => v,
                Err(e) => {
                    self.note(&e);
                    return;
                }
            };
            self.start_job(None, "Checking client and sign-in…", move |cancel, _| {
                Ok(jobs::Event::Text(client::readiness(&selected, cancel)))
            });
        } else if explicit && source == Source::Server {
            let Some((port, addresses)) = provider::local_probe(&self.text(LOCAL_URL)) else {
                self.note("Use a localhost /v1/chat/completions URL.");
                return;
            };
            self.start_job(None, "Checking local server…", move |cancel, _| {
                use std::{net::TcpStream, time::Duration};
                let timeout = Duration::from_millis(800) / addresses.len() as u32;
                for &ip in addresses {
                    if cancel.load(Ordering::Acquire) {
                        return Err("Check stopped.".into());
                    }
                    if TcpStream::connect_timeout(&(ip, port).into(), timeout).is_ok() {
                        return Ok(jobs::Event::Text(format!(
                            "Port {port} is open. Check the model ID in your server."
                        )));
                    }
                }
                Err(format!("No local server answered on port {port}."))
            });
        }
    }

    fn gateway_model(&self, vendor: &str) -> String {
        if let Some(model) = self.gateway_models.borrow().get(vendor) {
            return model.clone();
        }
        let saved = self.value("Model");
        if self.value("Provider") == vendor && !saved.is_empty() {
            saved
        } else if vendor.is_empty() {
            String::new()
        } else {
            "auto-fast".into()
        }
    }

    fn switch_provider(&self, selected: Source) {
        if selected == self.provider.get() {
            return;
        }
        // The gateway vendors share an edit control, but their model IDs
        // are unrelated. Keep drafts in this panel only, never the token.
        self.stop_background();
        if let Source::Gateway(previous) = self.provider.get() {
            self.gateway_models
                .borrow_mut()
                .insert(previous, self.text(MODEL));
        }
        self.set_text(TOKEN, "");
        self.edited.set(true);
        self.provider.set(selected);
        self.note("");
        self.refresh();
        if let Source::Gateway(vendor) = selected {
            self.set_text(MODEL, &self.gateway_model(vendor));
        }
        self.check_provider(false);
    }

    pub(super) fn provider_command(&self, id: usize) {
        match id {
            SOURCE => {
                let labels = PROVIDERS.iter().map(|s| s.1).collect::<Vec<_>>();
                let Some(index) = self.select(SOURCE, &labels) else {
                    return;
                };
                self.switch_provider(PROVIDERS[index].0);
            }
            REFRESH => self.check_provider(true),
            SIGN_IN | UPDATE => {
                let selected = match self.selected_client() {
                    Ok(v) => v,
                    Err(e) => {
                        self.note(&e);
                        return;
                    }
                };
                self.start_job(None, "Opening client…", move |_, _| {
                    client::setup(&selected, id == UPDATE)?;
                    Ok(jobs::Event::Text(
                        "Select Check again when you finish in the client.".into(),
                    ))
                });
            }
            OLLAMA | STUDIO => {
                self.set_text(
                    LOCAL_URL,
                    if id == OLLAMA { OLLAMA_URL } else { STUDIO_URL },
                );
                self.check_provider(true);
            }
            FORGET => {
                self.gateway_models.borrow_mut().clear();
                self.set_text(TOKEN, "");
                self.set_text(URL, "");
                self.set_text(MODEL, "");
                let mut p = self.draft.borrow_mut();
                for key in ["Endpoint", "Provider", "Model", "EncryptedToken"] {
                    p[key] = json!("");
                }
                drop(p);
                self.provider.set(Source::Off);
                self.edited.set(true);
                self.refresh();
                self.note("Save to remove the gateway and its token.");
            }
            _ => {}
        }
    }

    pub(super) fn save_provider(&self) -> Result<(), String> {
        if !self.edited.get() {
            return Ok(());
        }
        let source = self.provider.get();
        let patch = match source {
            Source::Off => json!({"Client":"off"}),
            Source::Codex | Source::Claude => self.selected_client()?,
            Source::Server => {
                let p = json!({"Client":"server","LocalEndpoint":self.text(LOCAL_URL),"LocalModel":self.text(LOCAL_MODEL)});
                if provider::label(&p).is_none() {
                    return Err("Check the local server URL and model ID.".into());
                }
                p
            }
            Source::Gateway(vendor) => {
                let endpoint = self.text(URL);
                let saved = if endpoint == self.value("Endpoint") {
                    self.value("EncryptedToken")
                } else {
                    String::new()
                };
                let token = protect(self.child(TOKEN), &endpoint)?.unwrap_or(saved);
                if token.is_empty() {
                    return Err("Enter a gateway token for this URL.".into());
                }
                let p = json!({"Client":"","Endpoint":endpoint,"Model":self.text(MODEL),
                    "Provider":vendor,"EncryptedToken":token});
                if provider::label(&p).is_none() {
                    return Err("Check the gateway URL and model ID.".into());
                }
                p
            }
        };
        let mut draft = self.draft.borrow_mut();
        for (key, value) in patch.as_object().ok_or("Invalid provider settings.")? {
            if let (Some(old), Some(new)) = (draft[key].as_object_mut(), value.as_object()) {
                old.extend(new.clone());
            } else {
                draft[key] = value.clone();
            }
        }
        Ok(())
    }
}

// Plaintext is limited to the masked native control and these temporary buffers.
// Match the existing CurrentUser DPAPI format, with the exact endpoint as entropy.
fn protect(hwnd: HWND, endpoint: &str) -> Result<Option<String>, String> {
    struct Input {
        units: [u16; 1026],
        bytes: [u8; 1024],
    }
    impl Drop for Input {
        fn drop(&mut self) {
            // SAFETY: volatile writes erase both uniquely owned, initialized buffers.
            unsafe {
                for u in &mut self.units {
                    std::ptr::write_volatile(u, 0);
                }
                for b in &mut self.bytes {
                    std::ptr::write_volatile(b, 0);
                }
            }
        }
    }
    let mut input = Input {
        units: [0; 1026],
        bytes: [0; 1024],
    };
    // SAFETY: the native edit copies a bounded UTF-16 string. DPAPI allocates
    // ciphertext using LocalAlloc. No clear token enters the settings document.
    unsafe {
        let n = GetWindowTextW(hwnd, input.units.as_mut_ptr(), input.units.len() as i32) as usize;
        if n == 0 {
            return Ok(None);
        }
        if !(32..=1024).contains(&n) || !input.units[..n].iter().all(|u| (33..=126).contains(u)) {
            return Err("Enter a gateway token of 32–1024 printable characters.".into());
        }
        for (u, b) in input.units[..n].iter().zip(&mut input.bytes) {
            *b = *u as u8;
        }
        let token = CRYPT_INTEGER_BLOB {
            cbData: n as u32,
            pbData: input.bytes.as_mut_ptr(),
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: endpoint.len() as u32,
            pbData: endpoint.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        if CryptProtectData(
            &token,
            null(),
            &entropy,
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        ) == 0
            || output.pbData.is_null()
        {
            return Err("Windows couldn’t save this token.".into());
        }
        let encoded = STANDARD.encode(std::slice::from_raw_parts(
            output.pbData,
            output.cbData as usize,
        ));
        LocalFree(output.pbData.cast());
        Ok(Some(encoded))
    }
}

#[test]
fn local_presets_keep_model_drafts_scoped_to_the_endpoint_until_save_or_cancel() {
    let original = json!({
        "Client":"server", "LocalEndpoint":OLLAMA_URL, "LocalModel":"saved-ollama",
        "Provider":"openai", "Model":"gateway-model"
    });
    for save in [false, true] {
        let mut profile = original.clone();
        with_panel(&mut profile, Path::new(""), |ui| {
            // Exercise the preset's native edit notification without probing a real port.
            ui.start_job(None, "Checking…", |_, _| {
                Ok(jobs::Event::Text("Old port".into()))
            });
            ui.set_text(LOCAL_URL, STUDIO_URL);
            ui.poll();
            assert!(ui.job.borrow().is_none());
            assert!(ui.status.borrow().is_empty());
            assert!(ui.text(LOCAL_MODEL).is_empty());
            assert!(ui.save_provider().is_err());
            ui.set_text(LOCAL_MODEL, "studio-draft");
            ui.set_text(LOCAL_URL, STUDIO_URL);
            assert_eq!(ui.text(LOCAL_MODEL), "studio-draft");
            ui.set_text(LOCAL_URL, OLLAMA_URL);
            assert_eq!(ui.text(LOCAL_MODEL), "saved-ollama");
            ui.set_text(LOCAL_MODEL, "ollama-draft");
            ui.switch_provider(Source::Off);
            ui.switch_provider(Source::Server);
            ui.set_text(LOCAL_URL, STUDIO_URL);
            assert_eq!(ui.text(LOCAL_MODEL), "studio-draft");
            ui.set_text(LOCAL_URL, OLLAMA_URL);
            assert_eq!(ui.text(LOCAL_MODEL), "ollama-draft");
            ui.set_text(LOCAL_URL, STUDIO_URL);
            ui.command(if save { SAVE } else { CANCEL });
            assert_eq!(ui.exit.get(), Some(save));
            Ok(save)
        })
        .unwrap();
        if save {
            assert_eq!(profile["LocalEndpoint"], STUDIO_URL);
            assert_eq!(profile["LocalModel"], "studio-draft");
            assert_eq!(profile["Model"], "gateway-model");
            assert!(!profile.to_string().contains("ollama-draft"));
        } else {
            assert_eq!(profile, original);
        }
    }
}

#[test]
fn gateway_model_edits_follow_the_selected_vendor_until_save_or_cancel() {
    let original = json!({
        "Endpoint":"https://gateway.example.com/v1/chat/completions",
        "Model":"saved-openai","Provider":"openai","EncryptedToken":"saved"
    });
    for save in [false, true] {
        let mut profile = original.clone();
        with_panel(&mut profile, Path::new(""), |ui| {
            assert_eq!(ui.text(MODEL), "saved-openai");
            ui.set_text(MODEL, "edited-openai");
            ui.switch_provider(Source::Gateway("gemini"));
            assert_eq!(ui.text(MODEL), "auto-fast");
            ui.set_text(MODEL, "edited-gemini");
            ui.switch_provider(Source::Gateway(""));
            assert!(ui.text(MODEL).is_empty());
            ui.switch_provider(Source::Off);
            ui.switch_provider(Source::Gateway("openai"));
            assert_eq!(ui.text(MODEL), "edited-openai");
            ui.switch_provider(Source::Gateway("gemini"));
            assert_eq!(ui.text(MODEL), "edited-gemini");
            ui.command(if save { SAVE } else { CANCEL });
            assert_eq!(ui.exit.get(), Some(save));
            Ok(save)
        })
        .unwrap();
        if save {
            assert_eq!(profile["Provider"], "gemini");
            assert_eq!(profile["Model"], "edited-gemini");
            assert_eq!(profile["EncryptedToken"], "saved");
            assert!(!profile.to_string().contains("edited-openai"));
        } else {
            assert_eq!(profile, original);
        }
    }
}

#[test]
fn hidden_provider_fields_do_not_retarget_tokens() {
    let url = "https://gateway.example.com/v1/chat/completions";
    let mut p =
        json!({"Endpoint":url,"Model":"sample","Provider":"openai","EncryptedToken":"saved"});
    with_panel(&mut p, Path::new(""), |ui| {
        assert_eq!(ui.text(URL), url);
        assert_ne!(ui.child(URL), ui.child(MODEL));
        assert_ne!(ui.child(MODEL), ui.child(TOKEN));
        ui.set_text(TOKEN, "synthetic-glide-test-only-sample-value");
        assert!(ui.text(TOKEN).is_empty());
        ui.set_text(URL, "https://other.example.com/v1/chat/completions");
        assert!(ui.save_provider().is_err());
        ui.set_text(TOKEN, "synthetic-glide-test-only-sample-value");
        ui.save_provider()?;
        Ok(true)
    })
    .unwrap();
    assert_ne!(p["EncryptedToken"], "saved");
    assert!(!p.to_string().contains("synthetic"));
    assert_eq!(
        p["Endpoint"],
        "https://other.example.com/v1/chat/completions"
    );
}
