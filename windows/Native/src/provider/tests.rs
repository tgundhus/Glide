use super::*;
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
};

fn profile(port: u16) -> Value {
    json!({
        "Client":"server","LocalModel":"mock:1",
        "LocalEndpoint": format!("http://127.0.0.1:{port}/v1/chat/completions"),
        "Endpoint":"https://worker.example/v1/chat/completions","Model":"auto-fast",
        "Provider":"gemini","EncryptedToken":"never-unlock-on-local-server"
    })
}

fn question() -> [Value; 2] {
    [
        json!({"role":"system","content":"Answer in plain text."}),
        json!({"role":"user","content":"Hvor er jeg?"}),
    ]
}

fn visual() -> [Value; 2] {
    let mut messages = question();
    messages[1]["content"] = json!([
        {"type":"text","text":"Hvor er jeg?"},
        {"type":"text","text":"Foreground app: Demo"},
        {"type":"image_url","image_url":{"url":"data:image/jpeg;base64,/9j/2Q=="}}
    ]);
    messages
}

#[test]
fn selected_server_never_falls_back_to_a_saved_gateway() {
    let mut p = profile(11434);
    assert_eq!(label(&p).as_deref(), Some("Ollama"));
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        p["LocalEndpoint"] = json!(format!("https://{host}:1234/v1/chat/completions"));
        assert_eq!(label(&p).as_deref(), Some("LM Studio"));
    }
    for host in [
        "localhost.",
        "127.1",
        "127.0.0.1:0",
        "localhost:99999",
        "localhost@host",
        "localhost\\host",
        "192.168.0.8",
        "worker.example",
    ] {
        p["LocalEndpoint"] = json!(format!("https://{host}/v1/chat/completions"));
        assert_eq!(label(&p), None);
    }
    for suffix in ["?x", "#name", "/", "/../completions"] {
        p["LocalEndpoint"] = json!(format!("http://localhost/v1/chat/completions{suffix}"));
        assert_eq!(label(&p), None);
    }
    p["Client"] = json!("codex");
    assert_eq!(label(&p), None);
    p["Client"] = json!("");
    assert_eq!(label(&p).as_deref(), Some("Gemini"));
    for endpoint in [
        "https://api.openai.com/v1/chat/completions",
        "http://worker.example/v1/chat/completions",
        "https://worker.example/redirect",
        "https://openrouter.ai./v1/chat/completions",
    ] {
        p["Endpoint"] = json!(endpoint);
        assert_eq!(label(&p), None);
    }
}

#[test]
fn restricts_questions_to_one_inline_image_and_bounded_text_history() {
    let [system, user] = question();
    let mut history = vec![system];
    for _ in 0..10 {
        history.push(user.clone());
        history.push(json!({"role":"assistant","content":"Her."}));
    }
    history.push(visual()[1].clone());
    assert!(wire::encode("mock", &history).unwrap().visual);
    history[1] = visual()[1].clone();
    assert!(wire::encode("mock", &history).is_err());
    history[1] = user;
    history[2]["content"] = json!("😀".repeat(1025));
    assert!(wire::encode("mock", &history).is_err());
    let mut bad = visual();
    bad[1]["content"][2]["image_url"]["url"] = json!("https://example.invalid/image");
    assert!(wire::encode("mock", &bad).is_err());
}

#[test]
fn rejects_incomplete_streams_actions_and_tools() {
    let event = "data: {\"choices\":[{\"delta\":{\"content\":\"Hei\"}}]}\n\n";
    assert!(wire::answer(event.as_bytes(), true).is_err());
    for msg in [
        json!({"content":"ACTION:next_tab"}),
        json!({"content":"Text","tool_calls":[{}]}),
        json!({"content":"Text","function_call":{}}),
        json!({"content":"Text","role":"user"}),
        json!({"content":"x".repeat(4097)}),
    ] {
        let bytes = serde_json::to_vec(&json!({"choices":[{"message":msg}]})).unwrap();
        assert!(wire::answer(&bytes, false).is_err());
    }
}

// One loopback request per test. The server handles no external data.
fn mock(status: &str, headers: &str, body: &str) -> (Value, thread::JoinHandle<(String, Value)>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    mock_on(listener, status, headers, body)
}

fn mock_on(
    listener: TcpListener,
    status: &str,
    headers: &str,
    body: &str,
) -> (Value, thread::JoinHandle<(String, Value)>) {
    let addr = listener.local_addr().unwrap();
    let mut p = profile(addr.port());
    p["LocalEndpoint"] = json!(format!("http://{addr}/v1/chat/completions"));
    let response = format!(
        "HTTP/1.1 {status}\r\n{headers}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        let headers = headers.to_ascii_lowercase();
        let count: usize = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; count];
        reader.read_exact(&mut body).unwrap();
        let _ = socket.write_all(response.as_bytes());
        (headers, serde_json::from_slice(&body).unwrap())
    });
    (p, server)
}

#[test]
fn norwegian_quest_followup_carries_only_one_fresh_image() {
    use crate::{
        catalog::Target,
        questions::{History, Route},
    };
    let game = Target {
        window: 1,
        pid: 9,
        process: "wow".into(),
    };
    let key = "local-profile";
    let first = "Hva er oppdraget på skjermen?";
    let second = "Hva med nå?";
    let mut history = History::default();
    assert_eq!(history.route(first, &game, key, true), Route::Visual);
    history.remember(first, "Hvilket område er du i?", &game, key, true);
    assert_eq!(history.route(second, &game, key, true), Route::Visual);
    let mut messages = history.messages(second, &game, key, true, true);
    assert_eq!(messages.len(), 4);
    let mut window = visual()[1].clone();
    window["content"][0]["text"] = json!(second);
    *messages.last_mut().unwrap() = window;
    let (profile, server) = mock(
        "200 OK",
        "Content-Type: application/json",
        r#"{"choices":[{"message":{"content":"I byen."}}]}"#,
    );
    assert_eq!(
        ask(&profile, &messages, &AtomicBool::new(false)).unwrap(),
        "I byen."
    );
    let (_, body) = server.join().unwrap();
    assert_eq!(body["messages"][1]["content"], first);
    assert_eq!(body["messages"][2]["content"], "Hvilket område er du i?");
    assert_eq!(body.to_string().matches("data:image/jpeg").count(), 1);
}

#[test]
fn loopback_stream_preserves_jpeg_and_never_shares_worker_credentials() {
    let (profile, server) = mock(
        "200 OK",
        "Content-Type: text/event-stream; charset=utf-8",
        "data: {\"choices\":[{\"delta\":{\"content\":\"På \"}}]}\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"tur.\"},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]\r\n\r\n",
    );
    let messages = visual();
    assert_eq!(
        ask(&profile, &messages, &AtomicBool::new(false)).unwrap(),
        "På tur."
    );
    let (headers, body) = server.join().unwrap();
    assert!(headers.starts_with("post /v1/chat/completions "));
    assert!(headers.contains("x-clicky-image: jpeg"));
    for header in ["authorization:", "cookie:", "x-clicky-provider:"] {
        assert!(!headers.contains(header));
    }
    assert_eq!(
        body,
        json!({"model":"mock:1","stream":true,"messages":messages})
    );
}

#[test]
fn loopback_json_and_redirect_rejection() {
    if let Ok(ipv6) = TcpListener::bind(("::1", 0)) {
        let (profile, server) = mock_on(
            ipv6,
            "200 OK",
            "Content-Type: application/json",
            r#"{"choices":[{"message":{"content":"IPv6"}}]}"#,
        );
        assert_eq!(
            ask(&profile, &question(), &AtomicBool::new(false)).unwrap(),
            "IPv6"
        );
        server.join().unwrap();
    }
    let (profile, server) = mock(
        "200 OK",
        "Content-Type: application/json",
        r#"{"choices":[{"message":{"content":"Hei!"}}]}"#,
    );
    assert_eq!(
        ask(&profile, &question(), &AtomicBool::new(false)).unwrap(),
        "Hei!"
    );
    assert!(!server.join().unwrap().0.contains("x-clicky-image:"));
    let to = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    to.set_nonblocking(true).unwrap();
    let (profile, server) = mock(
        "307 Temporary Redirect",
        &format!(
            "Location: http://{}/v1/chat/completions",
            to.local_addr().unwrap()
        ),
        "private error",
    );
    let error = ask(&profile, &question(), &AtomicBool::new(false)).unwrap_err();
    assert!(error.contains("307") && !error.contains("private"));
    server.join().unwrap();
    assert!(to.accept().is_err());
}

#[test]
fn already_cancelled_request_does_not_connect() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let p = profile(listener.local_addr().unwrap().port());
    assert_eq!(
        ask(&p, &question(), &AtomicBool::new(true)).unwrap_err(),
        STOPPED
    );
    assert!(listener.accept().is_err());
}

#[test]
fn stale_window_after_connect_withholds_the_entire_question() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let p = profile(listener.local_addr().unwrap().port());
    let first = AtomicBool::new(true);
    let result = ask_checked(&p, &visual(), &AtomicBool::new(false), move || {
        first.swap(false, Ordering::AcqRel)
    });
    assert_eq!(result.unwrap_err(), CHANGED);
    listener.set_nonblocking(true).unwrap();
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut bytes = Vec::new();
    if let Err(error) = socket.read_to_end(&mut bytes) {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
    assert!(bytes.is_empty() || bytes.ends_with(b"\r\n\r\n"));
    assert!(!bytes.windows(5).any(|s| s == b"Hvor "));
}

#[test]
fn cancelling_a_stalled_response_releases_the_caller() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let p = profile(listener.local_addr().unwrap().port());
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let caller = thread::spawn(move || {
        tx.send(ask(&p, &question(), &signal)).unwrap();
    });
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket.read_exact(&mut [0; 1]).unwrap();
    cancel.store(true, Ordering::Release);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap_err(),
        STOPPED
    );
    drop(socket);
    caller.join().unwrap();
}

#[test]
fn oversized_json_is_rejected_before_parsing() {
    let body = format!(
        r#"{{"choices":[{{"message":{{"content":"Hi"}}}}]}}{}"#,
        " ".repeat(65536)
    );
    let (profile, server) = mock("200 OK", "Content-Type: application/json", &body);
    assert_eq!(
        ask(&profile, &question(), &AtomicBool::new(false)).unwrap_err(),
        INVALID
    );
    server.join().unwrap();
}

fn protected_placeholder(endpoint: &str, fixture: &[u8]) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::ptr::null;
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: Both fixture slices outlive the synchronous call. The returned
    // DPAPI buffer is copied before it is freed.
    unsafe {
        assert_ne!(
            CryptProtectData(
                &blob(fixture),
                null(),
                &blob(endpoint.as_bytes()),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            ),
            0
        );
        let encoded = STANDARD.encode(std::slice::from_raw_parts(out.pbData, out.cbData as usize));
        LocalFree(out.pbData.cast());
        encoded
    }
}

#[test]
fn only_the_configured_worker_receives_the_bound_synthetic_header() {
    let (mut p, server) = mock(
        "200 OK",
        "Content-Type: application/json",
        r#"{"choices":[{"message":{"content":"ok"}}]}"#,
    );
    let dummy = "x".repeat(32);
    p["Client"] = json!("");
    p["Endpoint"] = p["LocalEndpoint"].clone();
    p["EncryptedToken"] = json!(protected_placeholder(
        p["Endpoint"].as_str().unwrap(),
        dummy.as_bytes()
    ));
    assert_eq!(ask(&p, &question(), &AtomicBool::new(false)).unwrap(), "ok");
    let (headers, body) = server.join().unwrap();
    assert!(headers.contains(&format!("authorization: bearer {dummy}\r\n")));
    assert!(headers.contains("x-clicky-provider: gemini\r\n"));
    assert_eq!(body["model"], "auto-fast");
    assert!(!body.to_string().contains(&dummy));

    let other = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    other.set_nonblocking(true).unwrap();
    p["Endpoint"] = json!(format!(
        "http://{}/v1/chat/completions",
        other.local_addr().unwrap()
    ));
    assert!(
        ask(&p, &question(), &AtomicBool::new(false))
            .unwrap_err()
            .contains("gateway token")
    );
    assert!(other.accept().is_err());
}
