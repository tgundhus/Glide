use super::*;
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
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

#[test]
#[ignore = "requires a local chat server, GLIDE_TEST_PORT and GLIDE_TEST_MODEL"]
fn local_answer_latency() {
    use crate::questions::{History, Route};
    use std::env;

    let port: u16 = env::var("GLIDE_TEST_PORT").unwrap().parse().unwrap();
    let profile = json!({
        "Client": "server",
        "LocalEndpoint": format!("http://127.0.0.1:{port}/v1/chat/completions"),
        "LocalModel": env::var("GLIDE_TEST_MODEL").unwrap(),
    });
    let target = crate::catalog::Target {
        window: 1,
        pid: 42,
        process: "demo".into(),
    };
    let cancel = AtomicBool::new(false);
    let measure = |question: &str| {
        let mut history = History::default();
        let start = Instant::now();
        let (route, _) = history
            .scoped_route(question, &target, "local", false, || None)
            .unwrap();
        assert_eq!(route, Route::Text, "{question}");
        let messages = history.messages(question, &target, "local", false, false);
        let answer = ask(&profile, &messages, &cancel).unwrap();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        eprintln!("{ms:.2} ms  {question}  {answer:?}");
        ms
    };
    eprintln!("Warmup");
    measure("What is the capital of France?");
    measure("Hva er to pluss to?");

    eprintln!("Measured questions");
    let mut times = [
        "What is the capital of Finland? Answer with the city only.",
        "Hva er hovedstaden i Danmark?",
        "Which keyboard shortcut pastes text in Windows? Answer with the shortcut only.",
        "Hva er hurtigtasten for fet tekst i den engelske versjonen av Word?",
        "What is the final price of a $200 desk after a 15% discount?",
        "Hvor mange minutter er det fra klokka 13.40 til 14.15 samme dag?",
        "How many bytes are in a kibibyte? Answer with just a number.",
        "Hvilken planet er nærmest sola?",
        "Why is a backup on a separate drive useful if my laptop drive breaks? Answer in one sentence.",
        "Hvorfor er en sikkerhetskopi nyttig ved en diskfeil?",
        "How do I undo the last edit in a Windows text editor? Give a keyboard shortcut and one menu alternative.",
        "Hva er hurtigtasten for å finne et ord på en nettside i Windows?",
    ].map(measure);
    times.sort_by(f64::total_cmp);
    let mid = times.len() / 2;
    eprintln!("Median {:.2} ms", (times[mid - 1] + times[mid]) / 2.0);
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
fn localhost_probes_both_families_without_redirecting_literal_addresses() {
    let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    for (url, port, expected) in [
        ("https://LOCALHOST", 443, vec![v4, v6]),
        ("http://localhost:1234", 1234, vec![v4, v6]),
        ("http://127.0.0.1", 80, vec![v4]),
        ("http://[::1]:11434", 11434, vec![v6]),
    ] {
        assert_eq!(
            local_probe(&format!("{url}/v1/chat/completions")),
            Some((port, expected.as_slice()))
        );
    }
    assert!(local_probe("https://worker.example/v1/chat/completions").is_none());
    assert!(local_probe("http://localhost:0/v1/chat/completions").is_none());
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
    let mut stream = wire::Stream::default();
    assert!(!stream.feed(event.as_bytes()).unwrap());
    assert!(stream.finish().is_err());
    for msg in [
        json!({"content":"ACTION:next_tab"}),
        json!({"content":"Text","tool_calls":[{}]}),
        json!({"content":"Text","function_call":{}}),
        json!({"content":"Text","role":"user"}),
        json!({"content":"x".repeat(4097)}),
    ] {
        let bytes = serde_json::to_vec(&json!({"choices":[{"message":msg}]})).unwrap();
        assert!(wire::json_answer(&bytes).is_err());
    }
}

#[test]
fn streamed_choices_never_merge_alternates_or_publish_error_text() {
    let first = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"First\"}}]}\n\n";
    for tail in [
        r#"data: {"choices":[{"index":1,"delta":{"content":"Other answer"}}]}"#,
        r#"data: {"choices":[{"index":0,"delta":{},"error":{"message":"failed"}}]}"#,
        r#"data: {"choices":[{"delta":{"error":{"message":"failed"}}}]}"#,
        "event: error\ndata: [DONE]",
    ] {
        let wire = format!("{first}{tail}\n\ndata: [DONE]\n\n");
        let mut stream = wire::Stream::default();
        let mut result = Ok(false);
        for chunk in wire.as_bytes().chunks(3) {
            result = stream.feed(chunk);
            if result != Ok(false) {
                break;
            }
        }
        assert_eq!(result, Err(INVALID), "{tail}");
    }
    let mut stream = wire::Stream::default();
    assert!(!stream.feed(first.as_bytes()).unwrap());
    assert!(stream.feed(b"data: [DONE]\n\n").unwrap());
    assert_eq!(stream.finish().unwrap(), "First");
    assert!(
        wire::json_answer(br#"{"choices":[{"index":1,"message":{"content":"Other"}}]}"#).is_err()
    );
}

#[test]
fn duplicate_reply_fields_cannot_hide_an_error_or_replace_the_answer() {
    for json in [
        r#"{"error":{"message":"failed"},"\u0065rror":null,"choices":[{"message":{"content":"partial"}}]}"#,
        r#"{"choices":[{"index":1,"index":0,"message":{"content":"other"}}]}"#,
        r#"{"choices":[{"message":{"content":"first","content":"second"}}]}"#,
        r#"{"choices":[{"message":{"tool_calls":[{}],"tool_calls":[],"content":"partial"}}]}"#,
        r#"{"choices":[{"finish_reason":"length","finish_reason":"stop","message":{"content":"partial"}}]}"#,
    ] {
        assert_eq!(wire::json_answer(json.as_bytes()), Err(INVALID));
        let frame = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json.replace("\"message\":{", "\"delta\":{")
        );
        assert_eq!(wire::Stream::default().feed(frame.as_bytes()), Err(INVALID));
    }
    let valid = br#"{"error":null,"choices":[{"message":{"content":"ok","tool_calls":[]}}]}"#;
    assert_eq!(wire::json_answer(valid).unwrap(), "ok");
}

#[test]
fn typed_answers_skip_vendor_metadata_and_require_one_named_choice() {
    let body = json!({
        "id": 7, "model":"demo", "usage": {"tokens":12},
        "choices":[{"index":0, "message":{"role":"assistant","content":"på tur",
            "tool_calls":null,"reasoning":"omitted"},"logprobs":[1,2],"finish_reason":"stop"}]
    });
    assert_eq!(
        wire::json_answer(body.to_string().as_bytes()).unwrap(),
        "på tur"
    );
    for invalid in [
        r#"{"choices":[{"message":{"content":"one"}},{"message":{"content":"two"}}]}"#,
        r#"{"choices":[{"index":null,"message":{"content":"ambiguous"}}]}"#,
        r#"{"choices":[{"message":["assistant","wrong",null,null,null,null]}]}"#,
        r#"{"choices":[[0,null,null,{"content":"wrong"},null]]}"#,
        r#"[null,null,[{"message":{"content":"wrong"}}]]"#,
    ] {
        assert_eq!(wire::json_answer(invalid.as_bytes()), Err(INVALID));
    }
    let mut stream = wire::Stream::default();
    for _ in 0..256 {
        assert!(!stream.feed("data: {\"id\":7,\"vendor\":{\"extra\":42},\"choices\":[{\"delta\":{\"content\":\"ø\"}}]}\n\n".as_bytes()).unwrap());
    }
    assert!(stream.feed(b"data: [DONE]\n\n").unwrap());
    assert_eq!(stream.finish().unwrap(), "ø".repeat(256));
}

#[test]
fn streams_keep_one_completion_even_when_choice_zero_repeats() {
    let first = json!({"id":"a","choices":[{"index":0,"delta":{"content":"one"}}]});
    for (id, expected) in [("a", Ok(true)), ("b", Err(INVALID))] {
        let last =
            json!({"id":id,"choices":[{"index":0,"delta":{"content":"!"},"finish_reason":"stop"}]});
        let body =
            format!("data: {first}\n\ndata: {{\"choices\":[],\"usage\":{{}}}}\n\ndata: {last}\n\n");
        let mut stream = wire::Stream::default();
        let mut result = Ok(false);
        for bytes in body.as_bytes().chunks(5) {
            result = stream.feed(bytes);
            if result != Ok(false) {
                break;
            }
        }
        assert_eq!(result, expected);
        if expected.is_ok() {
            assert_eq!(stream.finish().unwrap(), "one!");
        }
    }
}

#[test]
fn one_choice_cannot_supply_both_a_message_and_a_delta() {
    let dual = r#"{"choices":[{"message":{"content":"first"},"delta":{"content":"second"}}]}"#;
    assert_eq!(wire::json_answer(dual.as_bytes()), Err(INVALID));
    let body = format!("data: {dual}\n\ndata: [DONE]\n\n");
    assert_eq!(wire::Stream::default().feed(body.as_bytes()), Err(INVALID));
}

#[test]
fn http_answers_reject_invisible_controls_but_preserve_layout() {
    for text in ["a\u{1b}b", "a\u{85}b", "\u{b}answer"] {
        let reply = json!({"choices":[{"message":{"content":text}}]});
        assert_eq!(
            wire::json_answer(reply.to_string().as_bytes()),
            Err(INVALID)
        );
    }
    let body = br#"{"choices":[{"message":{"content":" a\r\n\tb "}}]}"#;
    assert_eq!(wire::json_answer(body).unwrap(), "a\r\n\tb");
}

#[test]
fn streams_accept_split_utf8_and_require_a_complete_terminal_event() {
    let first = "\u{feff}: keepalive\r\ndata: {\"choices\":\r\ndata: [{\"delta\":{\"content\":\"På 🦀\"}}]}\r\n\r\n";
    for terminal in [
        "data: [DONE]\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    ] {
        let body = format!("{first}{terminal}");
        let mut stream = wire::Stream::default();
        for (index, byte) in body.as_bytes().iter().enumerate() {
            assert_eq!(stream.feed(&[*byte]).unwrap(), index + 1 == body.len());
        }
        assert_eq!(stream.finish().unwrap(), "På 🦀");
    }
    for partial in ["", "data: [DO", "data: [DONE]\n"] {
        let mut stream = wire::Stream::default();
        assert!(!stream.feed(first.as_bytes()).unwrap());
        assert!(!stream.feed(partial.as_bytes()).unwrap());
        assert_eq!(stream.finish().unwrap_err(), INVALID);
    }
    let mut stream = wire::Stream::default();
    assert!(!stream.feed(&vec![b' '; 1024 * 1024]).unwrap());
    assert_eq!(stream.feed(b"\n").unwrap_err(), INVALID);
}

fn read_request(socket: &TcpStream) -> (String, Value) {
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(socket);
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
    (headers, serde_json::from_slice(&body).unwrap())
}

// Each listener handles one synthetic request on loopback.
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
        let request = read_request(&socket);
        let _ = socket.write_all(response.as_bytes());
        request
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
fn loopback_returns_on_done_before_the_last_http_chunk() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let p = profile(listener.local_addr().unwrap().port());
    let (completed, returned) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let (_, body) = read_request(&socket);
        assert_eq!(body["stream"], true);
        socket.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        ).unwrap();
        let parts: &[&[u8]] = &[
            b"data: {\"choices\":[{\"delta\":{\"content\":\"P\xc3",
            b"\xa5 tur.\"}}]}\r\n\r\ndata: [DO",
            b"NE]\r\n\r\n",
        ];
        for part in parts {
            write!(socket, "{:X}\r\n", part.len()).unwrap();
            socket.write_all(part).unwrap();
            socket.write_all(b"\r\n").unwrap();
        }
        // Release the final chunk even on a regression. The assertion is
        // about ordering, not how quickly this host can start a worker.
        let early = returned.recv_timeout(Duration::from_secs(3)).is_ok();
        let _ = socket.write_all(b"0\r\n\r\n");
        early
    });
    let result = ask(&p, &question(), &AtomicBool::new(false));
    let _ = completed.send(());
    assert!(server.join().unwrap(), "waited for the HTTP terminator");
    assert_eq!(result.unwrap(), "På tur.");
}

#[test]
fn loopback_never_returns_partial_text_before_a_failed_stream() {
    let delta = r#"data: {"choices":[{"delta":{"content":"Første del"}}]}"#;
    for tail in [
        "",
        r#"data: {"error":{"message":"private service detail"}}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"length"}]}"#,
    ] {
        let mut body = format!("{delta}\n\n");
        if !tail.is_empty() {
            body.push_str(&format!("{tail}\n\ndata: [DONE]\n\n"));
        }
        let (profile, server) = mock("200 OK", "Content-Type: text/event-stream", &body);
        let answer = ask(&profile, &question(), &AtomicBool::new(false));
        let (_, request) = server.join().unwrap();
        assert_eq!(request["stream"], true);
        assert_eq!(answer.unwrap_err(), INVALID);
    }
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
