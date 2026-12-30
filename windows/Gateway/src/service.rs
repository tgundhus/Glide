use crate::model::{fast_chat_model, provider_binding};
use crate::payload::{parse_chat, request_limit};
use crate::policy::{self, Catalog, ENDPOINT, Failure, PROVIDERS, Route};
use futures_util::{
    Stream, StreamExt,
    future::{Either, select},
};
use serde_json::json;
use std::{cell::RefCell, time::Duration};
use worker::*;

const UNAVAILABLE: Failure = (502, "Provider unavailable");
const INVALID: Failure = (400, "Invalid chat content");
const NO_MODEL: Failure = (503, "No eligible fast chat model available");
thread_local! {
    static CACHE: RefCell<Catalog> = RefCell::default();
}

fn secret(env: &Env, name: &str) -> Option<String> {
    env.secret(name).ok().map(|s| s.to_string())
}

fn media(h: &Headers) -> Option<String> {
    Some(
        h.get("content-type")
            .ok()??
            .split(';')
            .next()?
            .trim()
            .to_ascii_lowercase(),
    )
}

async fn bounded(
    mut body: impl Stream<Item = Result<Vec<u8>>> + Unpin,
    limit: usize,
) -> std::result::Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| INVALID)?;
        if chunk.len() > limit - bytes.len() {
            return Err((413, "Request too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn upstream(route: &Route, chat: Option<String>) -> Result<Request> {
    let h = Headers::new();
    h.set("authorization", &format!("Bearer {}", route.key))?;
    h.set("cache-control", "no-store")?;
    let mut init = RequestInit::new();
    let path = if let Some(body) = chat {
        h.set("content-type", "application/json")?;
        h.set("accept", "text/event-stream")?;
        init.with_method(Method::Post).with_body(Some(body.into()));
        "chat/completions"
    } else {
        h.set("accept", "application/json")?;
        route.catalog()
    };
    init.with_headers(h).with_redirect(RequestRedirect::Manual);
    Request::new_with_init(&format!("{}{path}", route.root), &init)
}

async fn refresh(
    request: Request,
    name: &'static str,
    visual: bool,
    ticket: u64,
) -> (Option<String>, u64) {
    let timeout = AbortController::default();
    let signal = timeout.signal();
    let fetch = async {
        let mut response = Fetch::Request(request)
            .send_with_signal(&signal)
            .await
            .ok()?;
        if response.status_code() != 200
            || media(response.headers())?.as_str() != "application/json"
        {
            return None;
        }
        let bytes = bounded(response.stream().ok()?, 512 * 1024).await.ok()?;
        fast_chat_model(name, &serde_json::from_slice(&bytes).ok()?, visual)
    };
    let id = match select(
        Box::pin(fetch),
        Box::pin(Delay::from(Duration::from_secs(3))),
    )
    .await
    {
        Either::Left((model, _)) => model,
        Either::Right(_) => {
            timeout.abort();
            None
        }
    };
    let version =
        CACHE.with_borrow_mut(|cache| cache.finish(ticket, id.clone(), Date::now().as_millis()));
    (id, version)
}

async fn choose(
    route: &Route,
    token: &str,
    visual: bool,
    ctx: &Context,
) -> std::result::Result<(String, u64), Failure> {
    if !route.explicit {
        return Err((400, "Select a provider for auto-fast"));
    }
    let cached =
        CACHE.with_borrow_mut(|c| c.lookup(route.scope(token, visual), Date::now().as_millis()));
    if let Some(id) = cached.id {
        if cached.refresh {
            let lookup = upstream(route, None).map_err(|_| NO_MODEL)?;
            let name = route.name;
            ctx.wait_until(async move {
                refresh(lookup, name, visual, cached.generation).await;
            });
        }
        return Ok((id, cached.generation));
    }
    let (id, version) = refresh(
        upstream(route, None).map_err(|_| NO_MODEL)?,
        route.name,
        visual,
        cached.generation,
    )
    .await;
    Ok((id.ok_or(NO_MODEL)?, version))
}

async fn respond(
    mut request: Request,
    env: Env,
    ctx: Context,
) -> std::result::Result<Response, Failure> {
    if request.path() != ENDPOINT {
        return Err((404, "Not found"));
    }
    if !matches!(request.method(), Method::Get | Method::Post) {
        return Err((405, "Method not allowed"));
    }
    let token = secret(&env, "CLICKY_GATEWAY_TOKEN").unwrap_or_default();
    let h = request.headers();
    policy::authorize(
        &token,
        &h.get("authorization")
            .map_err(|_| INVALID)?
            .unwrap_or_default(),
    )?;
    if request.method() == Method::Get {
        let providers = PROVIDERS
            .into_iter()
            .filter(|name| {
                provider_binding(name)
                    .and_then(|binding| secret(&env, binding))
                    .is_some_and(|k| !k.trim().is_empty())
            })
            .collect::<Vec<_>>();
        return Response::from_json(&json!({"providers":providers})).map_err(|_| UNAVAILABLE);
    }
    let selected = h.get("x-clicky-provider").map_err(|_| INVALID)?;
    let default = env.var("CLICKY_PROVIDER").ok().map(|p| p.to_string());
    let route = policy::route(selected.as_deref(), default.as_deref(), |name| {
        secret(&env, name)
    })?;
    if media(h).as_deref() != Some("application/json") {
        return Err((415, "Expected JSON"));
    }
    let visual = match h.get("x-clicky-image").map_err(|_| INVALID)?.as_deref() {
        None => false,
        Some("jpeg") => true,
        _ => return Err((400, "Unsupported image format")),
    };
    let limit = request_limit(visual);
    if h.get("content-length")
        .map_err(|_| INVALID)?
        .is_some_and(|s| s.parse::<usize>().is_ok_and(|n| n > limit))
    {
        return Err((413, "Request too large"));
    }
    let bytes = bounded(request.stream().map_err(|_| INVALID)?, limit).await?;
    let mut chat = parse_chat(&bytes, visual).ok_or(INVALID)?;
    drop(bytes);
    let signal = request.signal();
    if signal.aborted() {
        return Err(UNAVAILABLE);
    }
    let choice = if chat["model"] == "auto-fast" {
        Some(choose(&route, &token, visual, &ctx).await?)
    } else {
        None
    };
    route.complete(&mut chat, choice.as_ref().map(|(id, _)| id.as_str()));
    if signal.aborted() {
        return Err(UNAVAILABLE);
    }
    // Build a fresh request with only the selected provider's headers. Never
    // follow a redirect or retry a submitted chat.
    let send = upstream(&route, Some(chat.to_string())).map_err(|_| UNAVAILABLE)?;
    let response = Fetch::Request(send)
        .send_with_signal(&signal)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let kind = media(response.headers()).unwrap_or_default();
    if !(200..300).contains(&response.status_code())
        || !matches!(kind.as_str(), "text/event-stream" | "application/json")
    {
        if let Some((_, ticket)) = choice {
            CACHE.with_borrow_mut(|c| c.invalidate(ticket));
        }
        return Err((
            if response.status_code() == 429 {
                429
            } else {
                502
            },
            "Provider did not accept the request",
        ));
    }
    // Pass the ReadableStream through without buffering or copying vendor headers.
    let mut result = Response::from_body(response.into_parts().1).map_err(|_| UNAVAILABLE)?;
    result
        .headers_mut()
        .set("content-type", &kind)
        .map_err(|_| UNAVAILABLE)?;
    Ok(result)
}

#[event(fetch)]
pub async fn fetch(request: Request, env: Env, ctx: Context) -> Result<Response> {
    let post = request.method() == Method::Post;
    let mut response = match respond(request, env, ctx).await {
        Ok(r) => r,
        Err((status, message)) => {
            Response::from_json(&json!({"error":message}))?.with_status(status)
        }
    };
    let cache = if post && response.status_code() == 200 {
        "no-store, no-transform"
    } else {
        "no-store"
    };
    response.headers_mut().set("cache-control", cache)?;
    Ok(response)
}
