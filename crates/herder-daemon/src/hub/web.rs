//! Plain HTTP transport for the artifact viewer hostname. Ingress terminates HTTPS.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};
use std::{convert::Infallible, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::artifacts::Artifacts;
use super::chat::{Chat, MAX_FORM_BYTES};
use super::edits::Edits;
use super::presence::{self, Presence};
use super::preview::{self, Format};
use super::sign_in::SignIn;
use crate::config::HubWebConfig;

/// What the web listener serves, as owners change it while the hub runs.
#[derive(Default)]
pub(crate) struct WebState {
    /// The published artifacts, while publishing is on; hosts' connections watch it.
    pub(super) artifacts: tokio::sync::watch::Sender<Option<Arc<Artifacts>>>,
    /// Artifact edit requests, routed to the requesters' hosts; set once publishing is
    /// first on.
    pub(super) edits: OnceLock<Arc<Edits>>,
    /// The browser sign-in and artifact chat pages, for the public URL in effect while
    /// publishing is on; the chat holds the sign-in.
    pages: RwLock<Option<Arc<Chat>>>,
    /// Tokens of HTTPS checks under way: `/healthz?check=<token>` answers with the token.
    checks: Mutex<HashSet<String>>,
    /// Who has each artifact open in the viewer.
    presence: Presence,
    /// The hub's sign-ins to Basecamp and Jira, whose OAuth callback this serves.
    pub(super) trackers: OnceLock<Arc<crate::trackers::auth::Trackers>>,
}

impl WebState {
    /// The published artifacts, while publishing is on.
    pub(super) fn artifacts(&self) -> Option<Arc<Artifacts>> {
        self.artifacts.borrow().clone()
    }

    /// The artifact chat pages, while publishing is on.
    pub(super) fn chat(&self) -> Option<Arc<Chat>> {
        self.pages
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The browser sign-in pages, while publishing is on.
    pub(super) fn sign_in(&self) -> Option<Arc<SignIn>> {
        self.chat().map(|chat| Arc::clone(&chat.sign_in))
    }

    /// Serves the sign-in and chat pages of `chat`, or none.
    pub(super) fn set_pages(&self, chat: Option<Arc<Chat>>) {
        *self.pages.write().unwrap_or_else(PoisonError::into_inner) = chat;
    }

    /// Lets `/healthz` echo `token` until the returned guard drops.
    pub(super) fn expect_check(self: &Arc<Self>, token: String) -> CheckGuard {
        self.checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token.clone());
        CheckGuard {
            state: Arc::clone(self),
            token,
        }
    }

    fn checking(&self, token: &str) -> bool {
        self.checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(token)
    }
}

/// An HTTPS check under way; ends it when dropped.
pub(super) struct CheckGuard {
    state: Arc<WebState>,
    token: String,
}

impl Drop for CheckGuard {
    fn drop(&mut self) {
        self.state
            .checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.token);
    }
}

pub(super) async fn bind(config: Option<&HubWebConfig>) -> Result<Option<TcpListener>> {
    let Some(config) = config else {
        return Ok(None);
    };
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("binding hub web listener on {}", config.listen))?;
    info!(listen = %listener.local_addr()?, public_url = %config.public_url, "hub web listener bound");
    Ok(Some(listener))
}

pub(super) async fn serve(
    listener: TcpListener,
    state: Arc<WebState>,
    shutdown: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let shutdown = shutdown.clone();
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        let mut http = http1::Builder::new();
                        http.timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(10))
                            .keep_alive(false);
                        tokio::select! {
                            () = shutdown.cancelled() => {}
                            result = http.serve_connection(TokioIo::new(stream), service_fn(move |request| route(request, Arc::clone(&state)))) => {
                                if let Err(err) = result {
                                    debug!("hub web connection closed: {err}");
                                }
                            }
                        }
                    });
                }
                Err(err) => {
                    warn!("cannot accept hub web connection: {err}");
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_millis(100)) => {}
                    }
                }
            }
        }
    }
}

async fn route(
    request: Request<Incoming>,
    state: Arc<WebState>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let mut response = Response::new(Full::default());
    if let ["", "a", id, "presence"] = request.uri().path().split('/').collect::<Vec<_>>()[..] {
        let id = id.to_owned();
        return Ok(presence_response(request, &state, &id).await);
    }
    let chat = state.chat();
    let chat_of = match request.uri().path().split('/').collect::<Vec<_>>()[..] {
        ["", "a", id, "chat"] => Some(id.to_owned()),
        _ => None,
    };
    if let Some(chat) = &chat
        && let Some(id) = chat_of
    {
        let (parts, body) = request.into_parts();
        let body = match Limited::new(body, MAX_FORM_BYTES).collect().await {
            Ok(body) => body.to_bytes(),
            Err(_) => {
                *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
                return Ok(response);
            }
        };
        let query = parts.uri.query().unwrap_or("");
        return Ok(chat
            .respond(&parts.method, &id, query, &parts.headers, &body)
            .await);
    }
    *response.status_mut() = match (request.uri().path(), request.method()) {
        ("/sign-in" | "/sign-out", _) if let Some(sign_in) = state.sign_in() => {
            let (parts, _) = request.into_parts();
            let now = herder_protocol::Timestamp::now();
            match tokio::task::spawn_blocking(move || {
                sign_in.respond(&parts.method, parts.uri.path(), &parts.headers, now)
            })
            .await
            {
                Ok(response) => return Ok(response),
                Err(err) => warn!("browser sign-in stopped: {err}"),
            }
            StatusCode::INTERNAL_SERVER_ERROR
        }
        (crate::trackers::auth::CALLBACK_PATH, &Method::GET)
            if let Some(trackers) = state.trackers.get() =>
        {
            let trackers = Arc::clone(trackers);
            let query = request.uri().query().unwrap_or("").to_owned();
            match tokio::task::spawn_blocking(move || trackers.callback(&query)).await {
                Ok(outcome) => return Ok(tracker_page(outcome)),
                Err(err) => warn!("a tracker's OAuth callback stopped: {err}"),
            }
            StatusCode::INTERNAL_SERVER_ERROR
        }
        ("/icon.png", &Method::GET | &Method::HEAD) => {
            use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
            let headers = response.headers_mut();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("image/png"));
            headers.insert(
                CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400"),
            );
            if request.method() == Method::GET {
                *response.body_mut() = Full::new(Bytes::from_static(ICON));
            }
            StatusCode::OK
        }
        ("/healthz", &Method::GET | &Method::HEAD) => {
            // An owner's HTTPS check: the token proves the answer came from this hub.
            if let Some(token) = request
                .uri()
                .query()
                .and_then(|query| query.strip_prefix("check="))
                .filter(|token| state.checking(token))
            {
                *response.body_mut() = Full::new(Bytes::from(token.to_owned()));
            }
            StatusCode::OK
        }
        ("/healthz", _) => {
            response.headers_mut().insert(
                hyper::header::ALLOW,
                hyper::header::HeaderValue::from_static("GET, HEAD"),
            );
            StatusCode::METHOD_NOT_ALLOWED
        }
        (path, &Method::GET | &Method::HEAD) if path.starts_with("/a/") => {
            if let Some(artifacts) = state.artifacts() {
                let query = request.uri().query().unwrap_or("");
                let head = request.method() == Method::HEAD;
                // Only a signed-in browser gets the chat; anyone else sees the artifact alone.
                let chat = chat.is_some_and(|chat| {
                    chat.sign_in
                        .person(request.headers(), herder_protocol::Timestamp::now())
                        .is_some()
                });
                match artifact_response(&artifacts, path, query, head, chat).await {
                    Ok(response) => return Ok(response),
                    Err(err) => warn!("reading a web artifact failed: {err:#}"),
                }
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                StatusCode::NOT_FOUND
            }
        }
        _ => StatusCode::NOT_FOUND,
    };
    Ok(response)
}

/// The page a browser comes back to from a tracker's sign-in: connected, or why not.
fn tracker_page(
    outcome: std::result::Result<herder_protocol::Tracker, String>,
) -> Response<Full<Bytes>> {
    match outcome {
        Ok(tracker) => {
            let name = crate::trackers::auth::name(tracker);
            super::sign_in::page(
                StatusCode::OK,
                &format!("{name} is connected"),
                &format!(
                    "<p>herder now works with your {name} account. You can close this tab.</p>"
                ),
                false,
            )
        }
        Err(why) => super::sign_in::page(
            StatusCode::BAD_REQUEST,
            "Not connected",
            &format!("<p>{}</p>", escape(&why)),
            false,
        ),
    }
}

/// Answers a viewer's check-in on artifact `id`: `POST /a/{id}/presence` with its token as the
/// body records it and answers who else is watching, as JSON; with `?leave`, forgets it. Only
/// this origin's pages may check in, so another site cannot inflate the count.
async fn presence_response(
    request: Request<Incoming>,
    state: &WebState,
    id: &str,
) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::default());
    let Some(artifacts) = state.artifacts() else {
        *response.status_mut() = StatusCode::NOT_FOUND;
        return response;
    };
    if request.method() != Method::POST {
        response.headers_mut().insert(
            hyper::header::ALLOW,
            hyper::header::HeaderValue::from_static("POST"),
        );
        *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        return response;
    }
    // A browser says a request is from this origin's own page with `Sec-Fetch-Site`, which
    // no page can set; an older one only by `Origin`.
    let origin = artifacts.origin().origin().ascii_serialization();
    let headers = request.headers();
    let same_origin = headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "same-origin")
        || headers
            .get(hyper::header::ORIGIN)
            .is_some_and(|sent| sent.as_bytes() == origin.as_bytes());
    if !same_origin || !super::artifacts::valid_id(id) {
        *response.status_mut() = StatusCode::FORBIDDEN;
        return response;
    }
    let leave = request.uri().query() == Some("leave");
    let person = state.sign_in().and_then(|sign_in| {
        sign_in
            .person(request.headers(), herder_protocol::Timestamp::now())
            .map(|person| (person.person_id, person.name))
    });
    let Ok(body) = Limited::new(request.into_body(), 128).collect().await else {
        *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
        return response;
    };
    let body = body.to_bytes();
    let token = std::str::from_utf8(&body).unwrap_or_default();
    if !presence::valid_token(token) {
        *response.status_mut() = StatusCode::BAD_REQUEST;
        return response;
    }
    if leave {
        state.presence.leave(id, token);
        *response.status_mut() = StatusCode::NO_CONTENT;
        return response;
    }
    let watching = state
        .presence
        .beat(id, token, person, std::time::Instant::now());
    let headers = response.headers_mut();
    headers.insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    headers.insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    match serde_json::to_vec(&watching) {
        Ok(json) => *response.body_mut() = Full::new(Bytes::from(json)),
        Err(_) => *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR,
    }
    response
}

/// The surface and control colors of every herder web page, after HerderKit's Theme.swift.
pub(super) const THEME: &str = r":root{
  color-scheme:light;
  --canvas:#f2f2f7;--pane:#e8e8ed;--card:#fff;--raised:#e5e5ea;
  --stroke:#e5e5ea;--stroke-strong:#d4d4d4;--text:#1d1d1f;--secondary:#6e6e73;
  --accent:#007aff;--accent-subtle:#e8f1fe;
  --tertiary:#aeaeb2;--hover:rgba(0,0,0,.05);
  font:15px/1.45 system-ui,sans-serif;
}
@media(prefers-color-scheme:dark) {
  :root{
    color-scheme:dark;
    --canvas:#161616;--pane:#1c1c1c;--card:#262626;--raised:#3a3a3a;
    --stroke:#363636;--stroke-strong:#474747;--text:#ececec;--secondary:#9a9a9a;
    --accent:#0a84ff;--accent-subtle:#1b2a3d;
    --tertiary:#6b6b6b;--hover:rgba(255,255,255,.07);
  }
}";

/// The herder app icon, the picture of a link preview of an artifact that is not an image.
const ICON: &[u8] = include_bytes!("../../../../site/apple-touch-icon.png");

/// The herder mark, as the web pages show it.
pub(super) const MARK: &str = include_str!("../../../../site/favicon.svg");

async fn artifact_response(
    artifacts: &Artifacts,
    path: &str,
    query: &str,
    head: bool,
    chat: bool,
) -> Result<Response<Full<Bytes>>> {
    use hyper::header::{
        CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    };

    let (id, version) = match path.split('/').collect::<Vec<_>>().as_slice() {
        ["", "a", id] => (*id, None),
        ["", "a", id, "v", version] => (*id, Some(*version)),
        _ => return Ok(not_found()),
    };
    let Some((content, versions)) = artifacts.get(id, version).await? else {
        return Ok(not_found());
    };
    let exact = match version {
        Some(version) => version,
        None => versions
            .first()
            .context("artifact head has no version")?
            .version
            .version_id
            .as_str(),
    };
    let exact_url = format!("/a/{id}/v/{exact}");
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let view = params
        .iter()
        .find(|(key, _)| key == "view")
        .map(|(_, value)| value.as_str());
    let format = Format::of(
        content.file.attachment.name.as_deref(),
        &content.file.data.0,
    );
    // Only text has a source worth reading; binary files never show as code.
    let source = format.is_none_or(Format::has_source) && preview::is_text(&content.file.data.0);
    let mut response = Response::builder()
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .header(CACHE_CONTROL, "no-store");
    let bytes = match view {
        Some("preview") if let Some(format) = format => {
            let preview = preview::render(format, &content.title, content.file.data.0);
            response = response
                .header(CONTENT_TYPE, preview.content_type)
                .header(CONTENT_SECURITY_POLICY, preview.csp);
            preview.body
        }
        Some("print") if let Some(format) = format.filter(|format| format.prints()) => {
            let print = preview::print(format, &content.title, content.file.data.0)
                .context("a printing format has no print preview")?;
            response = response
                .header(CONTENT_TYPE, print.content_type)
                .header(CONTENT_SECURITY_POLICY, print.csp);
            print.body
        }
        // The picture of an image artifact's link preview.
        Some("image") if let Some(Format::Image(mime)) = format => {
            response = response
                .header(CONTENT_TYPE, mime)
                .header(CONTENT_SECURITY_POLICY, "default-src 'none'");
            content.file.data.0
        }
        Some("download") => {
            let name = file_name(&content.title, content.file.attachment.name.as_deref());
            response = response
                .header(CONTENT_TYPE, "application/octet-stream")
                .header(CONTENT_DISPOSITION, attachment(&name));
            content.file.data.0
        }
        _ => {
            response = response
                .header(CONTENT_TYPE, "text/html; charset=utf-8")
                .header(CONTENT_SECURITY_POLICY, viewer_csp());
            let current = versions
                .iter()
                .position(|record| record.version.version_id.as_str() == exact)
                .context("artifact version is not in its history")?;
            let viewer = Viewer {
                id,
                here: match version {
                    Some(_) => exact_url.clone(),
                    None => format!("/a/{id}"),
                },
                exact_url,
                pinned: version,
                versions: versions
                    .iter()
                    .map(|record| record.version.version_id.as_str())
                    .collect(),
                current,
                previews: format.is_some(),
                prints: format.is_some_and(Format::prints),
                source,
                code: source && (format.is_none() || view == Some("code")),
                // The chat beside the preview stays open as the person moves between views
                // and versions.
                chat: chat.then_some(params.iter().any(|(key, _)| key == "chat")),
            };
            let name = file_name(&content.title, content.file.attachment.name.as_deref());
            let unfurl = unfurl(
                artifacts.origin(),
                &viewer,
                &content.title,
                &name,
                format,
                &content.file.data.0,
            );
            viewer
                .page(&content.title, &name, &content.file.data.0, &unfurl)
                .into_bytes()
        }
    };
    Ok(response.body(if head {
        Full::default()
    } else {
        Full::new(Bytes::from(bytes))
    })?)
}

/// The Open Graph tags a chat app (Slack, Telegram, iMessage) previews the link of `viewer`
/// with: its title, what it is, and a picture; the image itself for an image, else the herder
/// icon. The hub draws no pictures of pages.
fn unfurl(
    origin: &url::Url,
    viewer: &Viewer,
    title: &str,
    name: &str,
    format: Option<Format>,
    data: &[u8],
) -> String {
    let absolute = |path: &str| {
        origin
            .join(path.trim_start_matches('/'))
            .map_or_else(|_| path.to_owned(), String::from)
    };
    let kind = match format {
        Some(Format::React { .. }) => "React".to_owned(),
        Some(Format::Image(_)) => "Image".to_owned(),
        Some(Format::Video(_)) => "Video".to_owned(),
        Some(Format::Audio(_)) => "Audio".to_owned(),
        _ => file_type(name).unwrap_or_else(|| "File".to_owned()),
    };
    let total = viewer.versions.len();
    let mut description = format!(
        "{kind} · {} · version {} of {total}",
        size(data.len()),
        total - viewer.current
    );
    if format == Some(Format::Markdown)
        && let Some(excerpt) = excerpt(&String::from_utf8_lossy(data))
    {
        description = format!("{excerpt} ({description})");
    }
    let (image, card) = match format {
        Some(Format::Image(_)) => (
            absolute(&format!("{}?view=image", viewer.exact_url)),
            "summary_large_image",
        ),
        _ => (absolute("/icon.png"), "summary"),
    };
    let (title, description) = (escape(title), escape(&description));
    let (url, image) = (escape(&absolute(&viewer.here)), escape(&image));
    format!(
        "<meta name=\"description\" content=\"{description}\">\n\
         <meta property=\"og:type\" content=\"website\">\n\
         <meta property=\"og:site_name\" content=\"herder\">\n\
         <meta property=\"og:title\" content=\"{title}\">\n\
         <meta property=\"og:description\" content=\"{description}\">\n\
         <meta property=\"og:url\" content=\"{url}\">\n\
         <meta property=\"og:image\" content=\"{image}\">\n\
         <meta name=\"twitter:card\" content=\"{card}\">\n\
         <link rel=\"icon\" href=\"/icon.png\">"
    )
}

/// The first line of prose in Markdown `source`, plain and at most about 200 characters.
fn excerpt(source: &str) -> Option<String> {
    let mut fenced = false;
    let line = source.lines().map(str::trim).find(|line| {
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            return false;
        }
        !fenced && !line.is_empty() && !line.starts_with(['#', '|', '<', '!', '>', '-', '*', '='])
    })?;
    let plain: String = line
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`'))
        .collect();
    let mut chars = plain.chars();
    let short: String = chars.by_ref().take(200).collect();
    Some(if chars.next().is_some() {
        format!("{}…", short.trim_end())
    } else {
        short
    })
}

/// The name a download saves as: the file's own, else its title, with no path in it.
fn file_name(title: &str, name: Option<&str>) -> String {
    let name = name.unwrap_or(title);
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    if name.is_empty() {
        "artifact".to_owned()
    } else {
        name.to_owned()
    }
}

/// The `Content-Disposition` that saves a download as `name`: an ASCII `filename` for old
/// browsers, and the exact name as `filename*` (RFC 6266).
fn attachment(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| match c {
            ' '..='~' if c != '"' && c != '\\' => c,
            _ => '_',
        })
        .collect();
    let mut exact = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            exact.push(char::from(byte));
        } else {
            exact.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{exact}")
}

/// What a download of `name` is, as its menu says: "Markdown", "HTML", or its extension.
fn file_type(name: &str) -> Option<String> {
    let extension = std::path::Path::new(name).extension()?.to_str()?;
    Some(match extension.to_ascii_lowercase().as_str() {
        "md" | "markdown" => "Markdown".to_owned(),
        _ => extension.to_ascii_uppercase(),
    })
}

/// The viewer's one script. Copy link copies the page's link instead of opening it; without
/// it, the button is a plain link to the same page. The download menu closes on a choice or
/// a click outside it.
const COPY_SCRIPT: &str = "const copy=document.getElementById('copy');\
copy.addEventListener('click',event=>{event.preventDefault();\
navigator.clipboard.writeText(copy.href).then(()=>{copy.classList.add('done');\
document.getElementById('status').textContent='Link copied';\
setTimeout(()=>{copy.classList.remove('done');\
document.getElementById('status').textContent='';},1600);});});\
const menu=document.getElementById('download');\
if(menu){document.addEventListener('click',event=>{\
if(!menu.contains(event.target)||event.target.closest('.menu a'))menu.open=false;});}\
const presence=document.getElementById('presence');\
if(presence){let me=localStorage.getItem('herder-viewer');\
if(!me){me=crypto.randomUUID().replaceAll('-','');localStorage.setItem('herder-viewer',me);}\
const url=presence.dataset.url;\
const show=w=>{presence.hidden=!w.others;const names=w.people||[];\
const faces=names.slice(0,3).map(name=>{const face=document.createElement('span');\
face.className='face';face.textContent=name.trim().split(/\\s+/).map(part=>part[0]).join('').slice(0,2).toUpperCase();\
face.style.setProperty('--hue',[...name].reduce((hash,c)=>(hash*31+c.charCodeAt(0))>>>0,7)%360);return face;});\
presence.querySelector('.faces').replaceChildren(...faces);\
presence.querySelector('.n').textContent=w.others;\
const rest=w.others-names.length;const parts=[...names];\
if(rest>0)parts.push(rest+(names.length?' more':(rest==1?' person':' people')));\
const list=parts.length>1?parts.slice(0,-1).join(', ')+' and '+parts[parts.length-1]:parts[0];\
const label=list+(w.others==1?' is':' are')+' also viewing';\
presence.dataset.tip=label;presence.setAttribute('aria-label',label);};\
const beat=()=>fetch(url,{method:'POST',body:me}).then(r=>r.ok?r.json():null)\
.then(w=>w&&show(w)).catch(()=>{});\
const leave=()=>navigator.sendBeacon(url+'?leave',me);\
beat();setInterval(()=>{if(!document.hidden)beat();},8000);\
document.addEventListener('visibilitychange',()=>document.hidden?leave():beat());\
addEventListener('pagehide',leave);}";

/// The viewer page's policy: its styles, its frames, and only [`COPY_SCRIPT`] by its hash.
fn viewer_csp() -> &'static str {
    static CSP: OnceLock<String> = OnceLock::new();
    CSP.get_or_init(|| {
        use base64::Engine;
        use sha2::Digest;

        let hash = base64::engine::general_purpose::STANDARD
            .encode(sha2::Sha256::digest(COPY_SCRIPT.as_bytes()));
        format!(
            "default-src 'none'; script-src 'sha256-{hash}'; style-src 'unsafe-inline'; \
             img-src 'self'; connect-src 'self'; frame-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        )
    })
}

/// One artifact version in the viewer.
struct Viewer<'a> {
    id: &'a str,
    /// The page's own link: the latest link, or the pinned version's.
    here: String,
    exact_url: String,
    /// The version the link pins, if it does.
    pinned: Option<&'a str>,
    /// Version ids, newest first.
    versions: Vec<&'a str>,
    /// The shown version's index in `versions`.
    current: usize,
    /// Whether the format has a preview.
    previews: bool,
    /// Whether it prints as a document, so it saves as a PDF too.
    prints: bool,
    /// Whether the file is text, so it can show as code.
    source: bool,
    /// Whether the source shows instead of the preview.
    code: bool,
    /// For a signed-in browser, whether the chat is open.
    chat: Option<bool>,
}

impl Viewer<'_> {
    /// The query of a link that shows the source if `code`, and the chat if `chat`.
    fn query(code: bool, chat: bool) -> &'static str {
        match (code, chat) {
            (false, false) => "",
            (true, false) => "?view=code",
            (false, true) => "?chat",
            (true, true) => "?view=code&amp;chat",
        }
    }

    /// The query that keeps the current view and chat.
    fn keep(&self) -> &'static str {
        Self::query(self.code && self.previews, self.chat == Some(true))
    }

    /// The page for `data`, a file named `name`, published as `title`.
    fn page(&self, title: &str, name: &str, data: &[u8], unfurl: &str) -> String {
        use super::icons::{
            CHECK, CHEVRON_LEFT, CHEVRON_RIGHT, CLOSE, CODE, DOWNLOAD, EYE, FILE_TEXT, LINK,
            MESSAGE,
        };

        let id = self.id;
        let title = escape(title);
        let keep = self.keep();
        let total = self.versions.len();
        let number = total - self.current;
        let step = |index: Option<usize>, icon: &str, label: &str| match index
            .and_then(|index| self.versions.get(index).map(|version| (index, version)))
        {
            Some((index, version)) => format!(
                "<a class='button' href='/a/{id}/v/{}{keep}' aria-label='{label}: version {}' \
                 data-tip='{label}'>{icon}</a>",
                escape(version),
                total - index,
            ),
            None => format!("<span class='button' aria-hidden='true'>{icon}</span>"),
        };
        let older = step(Some(self.current + 1), CHEVRON_LEFT, "Older");
        let newer = step(self.current.checked_sub(1), CHEVRON_RIGHT, "Newer");
        let latest = if self.current == 0 {
            "<span class='latest'>Latest</span>".to_owned()
        } else {
            format!("<a class='latest' href='/a/{id}{keep}'>View latest</a>")
        };
        let versions = format!(
            "<nav class='versions' aria-label='Versions'>{older}\
             <span class='version' aria-current='page'>v{number} of {total}</span>\
             {newer}{latest}</nav>"
        );

        let here = &self.here;
        let chat_open = self.chat == Some(true);
        let code_toggle = if self.previews && self.source {
            let (on, label) = if self.code {
                (" on", "Show preview")
            } else {
                ("", "Show code")
            };
            format!(
                "<a class='button{on}' href='{here}{}' aria-label='{label}' data-tip='{label}'>\
                 {CODE}</a>",
                Self::query(!self.code, chat_open)
            )
        } else {
            String::new()
        };
        let chat_toggle = match self.chat {
            None => String::new(),
            Some(open) => {
                let (on, label) = if open {
                    (" on", "Hide chat")
                } else {
                    ("", "Chat")
                };
                format!(
                    "<a class='button{on}' href='{here}{}' aria-label='{label}' \
                     data-tip='{label}'>{MESSAGE}</a>",
                    Self::query(self.code && self.previews, !open)
                )
            }
        };
        let exact_url = &self.exact_url;
        let file = escape(name);
        // A document saves as its file or as a PDF, which its print dialog makes; anything
        // else only as its file.
        let download = if self.prints {
            let kind = file_type(name).map_or_else(|| "file".to_owned(), |kind| escape(&kind));
            format!(
                "<details class='download' id='download'><summary class='button' \
                 aria-label='Download' data-tip='Download'>{DOWNLOAD}</summary>\
                 <div class='menu' role='menu'>\
                 <a role='menuitem' href='{exact_url}?view=download' download='{file}'>\
                 {DOWNLOAD}<span>Download as {kind}<small>{file}</small></span></a>\
                 <a role='menuitem' href='{exact_url}?view=print' target='_blank' rel='noopener'>\
                 {FILE_TEXT}<span>Download as PDF<small>Opens the print dialog</small></span></a>\
                 </div></details>"
            )
        } else {
            format!(
                "<a class='button' href='{exact_url}?view=download' download='{file}' \
                 aria-label='Download {file}' data-tip='Download'>{DOWNLOAD}</a>"
            )
        };
        let actions = format!(
            "<nav class='actions' aria-label='Artifact actions'>{code_toggle}\
             <a class='button' id='copy' href='{here}' aria-label='Copy link' \
             data-tip='Copy link'>{LINK}{CHECK}</a>{download}{chat_toggle}</nav>"
        );

        let artifact = if self.code {
            code_view(data)
        } else if !self.previews {
            format!(
                "<div class='empty'><h2>No preview for this file type</h2>\
                 <p>{file} · {}</p><a href='{exact_url}?view=download' download='{file}'>\
                 {DOWNLOAD}Download</a></div>",
                size(data.len()),
            )
        } else {
            format!(
                "<iframe title='Artifact preview' sandbox='allow-scripts' \
                 src='{exact_url}?view=preview'></iframe>"
            )
        };
        let chat = if chat_open {
            let from = self
                .pinned
                .map_or_else(String::new, |version| format!("?v={}", escape(version)));
            format!(
                "<aside class='chat' aria-label='Chat'><div class='bar'><h2>Chat</h2>\
                 <a class='button' href='{here}{}' aria-label='Close chat'>{CLOSE}</a></div>\
                 <iframe title='Chat' src='/a/{id}/chat{from}'></iframe></aside>",
                Self::query(self.code && self.previews, false)
            )
        } else {
            String::new()
        };
        // Who else has it open; the script fills it in and shows it once someone does.
        let presence = format!(
            "<div class='presence' id='presence' role='status' data-url='/a/{id}/presence' \
             hidden><span class='faces'></span><span class='count'>{EYE}<span class='n'></span>\
             </span></div>"
        );
        let body_class = if chat_open { " class='chat-open'" } else { "" };
        format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, interactive-widget=resizes-content">
<title>{title} · herder</title>
{unfurl}
<style>
{THEME}
{VIEWER_STYLE}
</style></head><body{body_class}><header>
<h1 title="{title}">{title}</h1>{versions}{presence}{actions}
</header><main><div class="artifact">{artifact}</div>{chat}</main>
<p class="sr" id="status" role="status"></p><script>{COPY_SCRIPT}</script></body></html>"#
        )
    }
}

/// `bytes` as people read file sizes, in decimal units to one place.
fn size(bytes: usize) -> String {
    let Some((divisor, unit)) = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "KB")]
        .into_iter()
        .find(|(divisor, _)| bytes >= *divisor)
    else {
        return format!("{bytes} bytes");
    };
    let tenths = (bytes * 10 + divisor / 2) / divisor;
    format!("{}.{} {unit}", tenths / 10, tenths % 10)
}

/// `source` as numbered lines, wrapping long ones under their own text.
fn code_view(source: &[u8]) -> String {
    let source = String::from_utf8_lossy(source);
    let lines: Vec<&str> = source.lines().collect();
    let digits = lines.len().max(1).to_string().len();
    let mut code = format!("<pre class='code' style='--digits:{digits}'><code>");
    for line in lines {
        code.push_str("<span class='line'>");
        code.push_str(&escape(line));
        code.push_str("\n</span>");
    }
    code.push_str("</code></pre>");
    code
}

/// The viewer's layout: the artifact as a card on the canvas under a slim header, and the
/// chat as a side panel, or under the artifact on a phone. The page is as tall as the screen
/// shows (`dvh`), so nothing hides behind a phone browser's toolbar.
const VIEWER_STYLE: &str = r"*{box-sizing:border-box}
html,body{height:100%;height:100dvh}
body{margin:0;display:grid;grid-template-rows:auto minmax(0,1fr);overflow:hidden;background:var(--canvas);color:var(--text)}
header{display:flex;align-items:center;gap:6px;min-width:0;height:52px;padding:0 12px 0 20px}
h1{flex:0 1 auto;min-width:0;margin:0 6px 0 0;font-size:14px;font-weight:600;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
h2{margin:0;font-size:13px;font-weight:600}
nav{display:flex;align-items:center;flex:none}
.versions{gap:2px;font-size:13px;color:var(--secondary)}
.version{min-width:4.2em;text-align:center;color:var(--text);font-variant-numeric:tabular-nums}
.latest{margin-left:4px;color:var(--secondary)}
a.latest{color:var(--accent);text-decoration:none;padding:6px 4px;border-radius:6px}
a.latest:hover{text-decoration:underline}
.actions{gap:2px;margin-left:auto}
.button{position:relative;display:inline-grid;place-items:center;width:32px;height:32px;border-radius:8px;color:var(--secondary);text-decoration:none}
span.button{opacity:.35}
a.button:hover{background:var(--hover);color:var(--text)}
.button.on{background:var(--accent-subtle);color:var(--accent)}
.icon{display:block;width:18px;height:18px}
#copy .icon+.icon,#copy.done .icon:first-child{display:none}
#copy.done .icon+.icon{display:block;color:var(--accent)}
:focus-visible{outline:2px solid var(--accent);outline-offset:1px}
.presence{position:relative;display:flex;align-items:center;gap:6px;margin-left:auto;padding:0 8px;height:32px;cursor:default}
.presence[hidden]{display:none}
.presence:not([hidden])+.actions{margin-left:0}
.faces{display:flex;padding-left:6px}
.face{display:inline-grid;place-items:center;width:24px;height:24px;margin-left:-6px;border:2px solid var(--canvas);border-radius:50%;background:hsl(var(--hue) 50% 45%);color:#fff;font-size:10px;font-weight:600;letter-spacing:.02em}
.count{display:inline-flex;align-items:center;gap:4px;color:var(--secondary);font-size:13px;font-variant-numeric:tabular-nums}
.count .icon{width:16px;height:16px}
.download{position:relative}
.download summary{list-style:none;cursor:pointer}
.download summary::-webkit-details-marker{display:none}
.download[open] summary{background:var(--hover);color:var(--text)}
.download[open] .button[data-tip]::after{display:none}
.menu{position:absolute;top:calc(100% + 6px);right:0;z-index:5;width:max-content;min-width:220px;max-width:calc(100vw - 24px);padding:6px;background:var(--card);border:1px solid var(--stroke);border-radius:12px;box-shadow:0 8px 28px rgba(0,0,0,.14)}
.menu a{display:flex;align-items:center;gap:10px;padding:8px 10px;border-radius:8px;color:var(--text);font-size:13px;font-weight:500;text-decoration:none}
.menu a:hover{background:var(--hover)}
.menu a .icon{flex:none;color:var(--secondary)}
.menu span{min-width:0}
.menu small{display:block;max-width:240px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--secondary);font-size:12px;font-weight:400}
@media(hover:hover){
  .presence[data-tip]:hover::after,.button[data-tip]:hover::after,.button[data-tip]:focus-visible::after{content:attr(data-tip);position:absolute;top:calc(100% + 6px);left:50%;transform:translateX(-50%);z-index:2;padding:4px 8px;border-radius:6px;background:var(--text);color:var(--card);font-size:12px;line-height:1.3;white-space:nowrap;pointer-events:none}
  .actions .button:last-child::after{left:auto;right:0;transform:none}
}
main{display:grid;grid-template-columns:minmax(0,1fr);gap:12px;min-height:0;padding:0 12px 12px}
.chat-open main{grid-template-columns:minmax(0,1fr) 380px}
.artifact,.chat{min-width:0;min-height:0;overflow:hidden;background:var(--card);border:1px solid var(--stroke);border-radius:12px;box-shadow:0 1px 2px rgba(0,0,0,.04),0 2px 8px rgba(0,0,0,.03)}
iframe{display:block;width:100%;height:100%;border:0}
.artifact iframe{background:#fff}
.chat{display:grid;grid-template-rows:auto minmax(0,1fr)}
.bar{display:flex;align-items:center;justify-content:space-between;height:44px;padding:0 6px 0 16px;border-bottom:1px solid var(--stroke)}
.code{height:100%;margin:0;padding:14px 0;overflow:auto;font:12.5px/1.65 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;tab-size:4;counter-reset:line}
.line{position:relative;display:block;padding:0 20px 0 calc(var(--digits)*1ch + 36px);white-space:pre-wrap;overflow-wrap:anywhere}
.line::before{counter-increment:line;content:counter(line);position:absolute;left:0;width:calc(var(--digits)*1ch + 20px);text-align:right;color:var(--tertiary);user-select:none}
.empty{display:flex;flex-direction:column;align-items:center;justify-content:center;gap:4px;height:100%;padding:24px;text-align:center}
.empty h2{font-size:15px}
.empty p{margin:0 0 12px;max-width:100%;color:var(--secondary);font-size:13px;overflow-wrap:anywhere}
.empty a{display:inline-flex;align-items:center;gap:6px;height:32px;padding:0 14px;border:1px solid var(--stroke-strong);border-radius:8px;color:var(--text);font-size:13px;font-weight:500;text-decoration:none}
.empty a:hover{background:var(--hover)}
.sr{position:absolute;width:1px;height:1px;margin:-1px;overflow:hidden;clip-path:inset(50%)}
@media(max-width:600px){
  header{display:grid;grid-template-columns:minmax(0,1fr) auto;grid-template-areas:'title actions' 'versions presence';height:auto;padding:0 4px 0 16px;column-gap:0}
  h1{grid-area:title}
  .actions{grid-area:actions}
  .versions{grid-area:versions;margin-left:-12px}
  .presence{grid-area:presence;justify-self:end;height:44px;padding-right:12px}
  .button{width:44px;height:44px}
  a.latest{padding:12px 6px}
  main{padding:0}
  .artifact{border-width:1px 0 0;border-radius:0;box-shadow:none}
  .menu a{min-height:52px}
  .chat-open main{grid-template-columns:minmax(0,1fr);grid-template-rows:minmax(0,2fr) minmax(0,3fr);gap:0}
  .chat{border-width:1px 0 0;border-radius:0;box-shadow:none}
  .bar{height:44px}
}";

fn not_found() -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::default());
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

pub(super) fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::Config;

    fn load(toml: &str) -> Result<Config> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("daemon.toml");
        std::fs::write(&path, toml)?;
        Config::load_file(&path)
    }

    #[tokio::test]
    async fn default_and_disabled_configs_do_not_bind() {
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        for toml in [
            "mode = 'hub'".to_owned(),
            format!(
                "mode = 'hub'\n[hub.web]\nlisten = '{}'\npublic_url = 'https://web.example.com'",
                occupied.local_addr().unwrap()
            ),
        ] {
            let config = load(&toml).unwrap();
            assert!(bind(config.hub_web.as_ref()).await.unwrap().is_none());
        }
    }

    #[test]
    fn enabled_config_requires_a_bind_address_and_an_https_origin_on_a_hub() {
        for (toml, error) in [
            ("[hub.web]\nenabled = true", "[hub.web] requires mode"),
            ("mode = 'hub'\n[hub.web]\nenabled = true", "hub.web.listen"),
            (
                "mode = 'hub'\n[hub.web]\nenabled = true\nlisten = '127.0.0.1:0'",
                "hub.web.public_url",
            ),
        ] {
            assert!(load(toml).unwrap_err().to_string().contains(error));
        }
        for url in [
            "http://web.example.com",
            "https:///web.example.com",
            "https://@web.example.com",
            "https://user:pass@web.example.com",
            "https://web.example.com/path",
            "https://web.example.com/.",
            "https://web.example.com?",
            "https://web.example.com#",
            "https://web.example.com:65536",
            "https://web.example.com ",
        ] {
            let toml = format!(
                "mode = 'hub'\n[hub.web]\nenabled = true\nlisten = '127.0.0.1:0'\npublic_url = '{url}'"
            );
            assert!(
                load(&toml)
                    .unwrap_err()
                    .to_string()
                    .contains("hub.web.public_url"),
                "{url}"
            );
        }
    }

    async fn request(addr: SocketAddr, method: &str, path: &str) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            socket
                .write_all(
                    format!("{method} {path} HTTP/1.1\r\nHost: web.example.com\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
            let mut response = Vec::new();
            socket.read_to_end(&mut response).await.unwrap();
            String::from_utf8_lossy(&response).into_owned()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn published_html_remains_available_without_the_publisher() {
        use herder_protocol::{
            ArtifactId, ArtifactVersion, ArtifactVersionId, Attachment, AttachmentData,
            AttachmentId, Bytes as FileBytes, FILE_MEDIA_TYPE, HostId, SessionId,
        };

        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("db")).unwrap();
        let origin = url::Url::parse("https://web.example.com").unwrap();
        let disk = || {
            super::super::artifact_storage::open(&crate::config::ArtifactStorage::Disk, tmp.path())
                .unwrap()
        };
        let artifacts = Artifacts::open(tmp.path(), disk(), origin.clone(), None).unwrap();
        let id = ArtifactId::new(ulid::Ulid::generate().to_string());
        let first = ArtifactVersionId::new(ulid::Ulid::generate().to_string());
        let second = ArtifactVersionId::new(ulid::Ulid::generate().to_string());
        let host = HostId::new("publisher");
        for (version_id, base_version_id, html) in [
            (
                first.clone(),
                None,
                "<script>document.body.textContent='Original'</script>",
            ),
            (second.clone(), Some(first.clone()), "<p>Updated</p>"),
        ] {
            let url = artifacts
                .publish(
                    host.clone(),
                    ArtifactVersion {
                        artifact_id: id.clone(),
                        version_id,
                        base_version_id,
                    },
                    "<Report>".to_owned(),
                    AttachmentData {
                        session_id: SessionId::new("session"),
                        attachment: Attachment {
                            attachment_id: AttachmentId::new("attachment"),
                            media_type: FILE_MEDIA_TYPE.to_owned(),
                            size: html.len() as u64,
                            name: Some("report.html".to_owned()),
                        },
                        data: FileBytes(html.as_bytes().to_vec()),
                    },
                    false,
                )
                .await
                .unwrap();
            assert_eq!(url, format!("https://web.example.com/a/{id}"));
        }
        drop(artifacts);
        let artifacts = Arc::new(Artifacts::open(tmp.path(), disk(), origin, None).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        // With a chat, the viewer opens it beside the preview and keeps it open across views.
        let body = |response: Response<Full<Bytes>>| async move {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            String::from_utf8(bytes.to_vec()).unwrap()
        };
        let path = format!("/a/{id}/v/{first}");
        let closed = artifact_response(&artifacts, &path, "", false, true)
            .await
            .unwrap();
        let closed = body(closed).await;
        assert!(closed.contains(&format!("href='{path}?chat' aria-label='Chat'")));
        assert!(!closed.contains("class='chat'"));
        let open = artifact_response(&artifacts, &path, "chat", false, true)
            .await
            .unwrap();
        let open = body(open).await;
        assert!(open.contains(&format!("src='/a/{id}/chat?v={first}'")));
        assert!(open.contains(&format!("href='{path}?view=code&amp;chat'")));
        assert!(open.contains(&format!(
            "class='button on' href='{path}' aria-label='Hide chat'"
        )));
        let without = artifact_response(&artifacts, &path, "chat", false, false)
            .await
            .unwrap();
        let without = body(without).await;
        assert!(!without.contains("Chat"));

        // The latest version steps back to the older one and is marked; there is no newer.
        let latest = body(
            artifact_response(&artifacts, &format!("/a/{id}"), "", false, false)
                .await
                .unwrap(),
        )
        .await;
        assert!(latest.contains("aria-current='page'>v2 of 2</span>"));
        assert!(latest.contains("<span class='latest'>Latest</span>"));
        assert!(latest.contains(&format!(
            "href='/a/{id}/v/{first}' aria-label='Older: version 1'"
        )));
        assert!(!latest.contains("aria-label='Newer"));
        assert!(latest.contains(&format!("href='/a/{id}?view=code' aria-label='Show code'")));
        assert!(latest.contains(&format!("href='/a/{id}' aria-label='Copy link'")));
        // An HTML document saves as its file or, through its print dialog, as a PDF.
        assert!(latest.contains(&format!(
            "href='/a/{id}/v/{second}?view=download' download='report.html'>"
        )));
        assert!(latest.contains("Download as HTML"));
        // A chat app previews the link with its title, what it is, and the herder icon.
        assert!(latest.contains("<meta property=\"og:title\" content=\"&lt;Report&gt;\">"));
        assert!(latest.contains(&format!(
            "<meta property=\"og:url\" content=\"https://web.example.com/a/{id}\">"
        )));
        assert!(latest.contains("content=\"HTML · 14 bytes · version 2 of 2\">"));
        assert!(
            latest.contains(
                "<meta property=\"og:image\" content=\"https://web.example.com/icon.png\">"
            )
        );
        assert!(latest.contains("<meta name=\"twitter:card\" content=\"summary\">"));
        assert!(latest.contains(&format!(
            "href='/a/{id}/v/{second}?view=print' target='_blank'"
        )));

        // An older version's source steps forward and back to the latest, staying in code,
        // and its toggle goes back to the preview.
        let old = artifact_response(&artifacts, &path, "view=code", false, false)
            .await
            .unwrap();
        let csp = old.headers()[hyper::header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .to_owned();
        let old = body(old).await;
        assert!(old.contains("aria-current='page'>v1 of 2</span>"));
        assert!(old.contains(&format!(
            "href='/a/{id}/v/{second}?view=code' aria-label='Newer: version 2'"
        )));
        assert!(!old.contains("aria-label='Older"));
        assert!(old.contains(&format!(
            "<a class='latest' href='/a/{id}?view=code'>View latest</a>"
        )));
        assert!(old.contains(&format!(
            "class='button on' href='{path}' aria-label='Show preview'"
        )));
        assert!(old.contains("<span class='line'>&lt;script&gt;"));
        assert!(!old.contains("<iframe"));

        // The page runs only its own script, which its policy allows by hash.
        assert_eq!(old.matches("<script").count(), 1);
        let script = old
            .split_once("<script>")
            .and_then(|(_, rest)| rest.split_once("</script>"))
            .unwrap()
            .0;
        let hash = {
            use base64::Engine;
            use sha2::Digest;
            base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(script))
        };
        assert!(csp.contains(&format!("script-src 'sha256-{hash}';")));
        assert!(csp.starts_with("default-src 'none';"));
        let state = Arc::new(WebState::default());
        state.artifacts.send_replace(Some(artifacts));
        let task = tokio::spawn(serve(listener, state, shutdown.clone()));
        let latest = request(addr, "GET", &format!("/a/{id}")).await;
        assert!(latest.contains("sandbox='allow-scripts'"));
        assert!(latest.contains("&lt;Report&gt;"));
        assert!(latest.contains("v2 of 2"));
        let latest_source = request(addr, "GET", &format!("/a/{id}?view=code")).await;
        assert!(latest_source.contains("&lt;p&gt;Updated&lt;/p&gt;"));
        let exact = request(addr, "GET", &format!("/a/{id}/v/{first}?view=preview")).await;
        assert!(exact.contains(preview::SCRIPTED_CSP));
        assert!(exact.contains("<script>document.body.textContent='Original'</script>"));
        let attachment = request(addr, "GET", &format!("/a/{id}/v/{first}?view=download")).await;
        assert!(attachment.contains(
            "content-disposition: attachment; filename=\"report.html\"; \
             filename*=UTF-8''report.html\r\n"
        ));
        // Printing runs the page with modals allowed, then opens the print dialog.
        let print = request(addr, "GET", &format!("/a/{id}/v/{first}?view=print")).await;
        assert!(print.contains("content-security-policy: sandbox allow-scripts allow-modals;"));
        assert!(print.contains("<script>document.body.textContent='Original'</script>"));
        assert!(print.contains(&format!("<script>{}</script>", preview::PRINT_SCRIPT)));
        assert!(
            request(addr, "GET", "/a/invalid")
                .await
                .starts_with("HTTP/1.1 404")
        );
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn a_trackers_callback_with_an_unknown_state_connects_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let dir = tempfile::tempdir().unwrap();
        let store = super::super::HubStore::open(dir.path().join("hub.db")).unwrap();
        let state = Arc::new(WebState::default());
        let _ = state
            .trackers
            .set(Arc::new(crate::trackers::auth::Trackers::new(
                Arc::new(Mutex::new(store)),
                None,
            )));
        let task = tokio::spawn(serve(listener, state, shutdown.clone()));
        let page = request(addr, "GET", "/trackers/callback?state=%3Cforged%3E&code=c").await;
        assert!(page.starts_with("HTTP/1.1 400"));
        assert!(page.contains("Not connected"));
        assert!(page.contains("unknown, used or expired"));
        assert!(!page.contains("<forged>"));
        shutdown.cancel();
        task.await.unwrap();
    }

    async fn publish_file(artifacts: &Artifacts, name: &str, data: &[u8]) -> String {
        use herder_protocol::{
            ArtifactId, ArtifactVersion, ArtifactVersionId, Attachment, AttachmentData,
            AttachmentId, Bytes as FileBytes, FILE_MEDIA_TYPE, HostId, SessionId,
        };

        let id = ArtifactId::new(ulid::Ulid::generate().to_string());
        artifacts
            .publish(
                HostId::new("publisher"),
                ArtifactVersion {
                    artifact_id: id.clone(),
                    version_id: ArtifactVersionId::new(ulid::Ulid::generate().to_string()),
                    base_version_id: None,
                },
                name.to_owned(),
                AttachmentData {
                    session_id: SessionId::new("session"),
                    attachment: Attachment {
                        attachment_id: AttachmentId::new("attachment"),
                        media_type: FILE_MEDIA_TYPE.to_owned(),
                        size: data.len() as u64,
                        name: Some(name.to_owned()),
                    },
                    data: FileBytes(data.to_vec()),
                },
                false,
            )
            .await
            .unwrap();
        format!("/a/{id}")
    }

    fn open_artifacts(root: &std::path::Path) -> Arc<Artifacts> {
        std::fs::create_dir(root.join("db")).unwrap();
        let origin = url::Url::parse("https://web.example.com").unwrap();
        let storage =
            super::super::artifact_storage::open(&crate::config::ArtifactStorage::Disk, root)
                .unwrap();
        Arc::new(Artifacts::open(root, storage, origin, None).unwrap())
    }

    #[tokio::test]
    async fn each_format_previews_in_its_sandbox_and_others_show_source() {
        let tmp = tempfile::tempdir().unwrap();
        let artifacts = open_artifacts(tmp.path());
        let cases = [
            (
                "notes.md",
                "# Notes\n\n<b>raw</b>",
                "text/html",
                preview::STATIC_CSP,
                "<h1>Notes</h1>",
            ),
            (
                "logo.svg",
                "<svg xmlns='http://www.w3.org/2000/svg'><circle r='4'/></svg>",
                "image/svg+xml",
                preview::STATIC_CSP,
                "<circle r='4'/>",
            ),
            (
                "App.jsx",
                "export default () => <p>Hi</p>",
                "text/html",
                preview::SCRIPTED_CSP,
                "Sucrase",
            ),
            (
                "App.tsx",
                "export default (): JSX.Element => <p>Hi</p>",
                "text/html",
                preview::SCRIPTED_CSP,
                r#""typescript":true"#,
            ),
        ];
        let mut paths = Vec::new();
        for (name, source, ..) in &cases {
            paths.push(publish_file(&artifacts, name, source.as_bytes()).await);
        }
        paths.push(publish_file(&artifacts, "data.json", b"{\"a\":\"<b>\"}").await);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let state = Arc::new(WebState::default());
        state.artifacts.send_replace(Some(artifacts));
        let task = tokio::spawn(serve(listener, state, shutdown.clone()));
        for ((name, _, content_type, csp, body), path) in cases.iter().zip(&paths) {
            let viewer = request(addr, "GET", path).await;
            assert!(viewer.contains("sandbox='allow-scripts'"), "{name}");
            let preview = request(addr, "GET", &format!("{path}?view=preview")).await;
            assert!(
                preview.contains(&format!("content-type: {content_type}")),
                "{name}"
            );
            assert!(
                preview.contains(&format!("content-security-policy: {csp}\r\n")),
                "{name}"
            );
            assert!(preview.contains(body), "{name}");
        }
        let json = &paths[4];
        for view in ["", "?view=preview"] {
            let page = request(addr, "GET", &format!("{json}{view}")).await;
            assert!(!page.contains("<iframe"));
            assert!(page.contains("{&quot;a&quot;:&quot;&lt;b&gt;&quot;}"));
        }
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn media_previews_and_binary_files_never_show_as_code() {
        // A 1x1 PNG, published without an extension: the bytes say what it is.
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xcf\xc0\xf0\x1f\0\x05\0\x01\xff\x89\x99=\x1d\0\0\0\0IEND\xaeB`\x82";
        let tmp = tempfile::tempdir().unwrap();
        let artifacts = open_artifacts(tmp.path());
        let png = publish_file(&artifacts, "screenshot", PNG).await;
        let jpeg = publish_file(&artifacts, "photo.jpg", b"\xFF\xD8\xFF\xE0\0\x10JFIF\0").await;
        let video = publish_file(&artifacts, "clip.mov", b"\0\0\0\x14ftypqt  \0\0\0\0qt  ").await;
        let binary = publish_file(&artifacts, "trace.bin", b"\x00\x01\xFFbinary\x00").await;
        let text = publish_file(&artifacts, "notes.xyz", b"hello <world>\n").await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let state = Arc::new(WebState::default());
        state.artifacts.send_replace(Some(artifacts));
        let task = tokio::spawn(serve(listener, state, shutdown.clone()));

        for (path, media) in [
            (&png, "<img src=\"data:image/png;base64,iVBORw0KGgo"),
            (&jpeg, "<img src=\"data:image/jpeg;base64,/9j/4A"),
            (
                &video,
                "<video controls preload=\"metadata\" src=\"data:video/mp4;base64,",
            ),
        ] {
            // Media previews in the sandbox, with no source to toggle to, even when asked.
            for view in ["", "?view=code"] {
                let viewer = request(addr, "GET", &format!("{path}{view}")).await;
                assert!(
                    viewer.contains("<iframe title='Artifact preview'"),
                    "{path}{view}"
                );
                assert!(!viewer.contains("class='code'") && !viewer.contains("Show code"));
            }
            let preview = request(addr, "GET", &format!("{path}?view=preview")).await;
            assert!(preview.contains("content-type: text/html; charset=utf-8\r\n"));
            assert!(preview.contains(&format!(
                "content-security-policy: {}\r\n",
                preview::STATIC_CSP
            )));
            assert!(preview.contains("x-content-type-options: nosniff\r\n"));
            assert!(preview.contains(media), "{path}");
            assert!(!preview.contains("<script"));
        }

        // An image's link preview shows the image, served as itself; nothing else is.
        let page = request(addr, "GET", &png).await;
        assert!(page.contains("<meta name=\"twitter:card\" content=\"summary_large_image\">"));
        let image = page
            .split_once("og:image\" content=\"https://web.example.com")
            .and_then(|(_, rest)| rest.split_once('"'))
            .unwrap()
            .0
            .to_owned();
        assert!(image.ends_with("?view=image"));
        let served = request(addr, "GET", &image).await;
        assert!(served.contains("content-type: image/png\r\n"));
        assert!(served.contains("x-content-type-options: nosniff\r\n"));
        let html = request(addr, "GET", &format!("{binary}?view=image")).await;
        assert!(!html.contains("content-type: image/"));
        let icon = request(addr, "GET", "/icon.png").await;
        assert!(icon.starts_with("HTTP/1.1 200") && icon.contains("content-type: image/png"));

        // A binary file with no preview offers its download instead of its bytes as text.
        for view in ["", "?view=code", "?view=preview"] {
            let page = request(addr, "GET", &format!("{binary}{view}")).await;
            assert!(
                page.contains("<h2>No preview for this file type</h2>"),
                "{view}"
            );
            assert!(page.contains("<p>trace.bin · 10 bytes</p>"));
            assert!(page.contains("?view=download' download='trace.bin'>"));
            assert!(!page.contains("class='code'") && !page.contains("<iframe"));
            assert!(!page.contains("Show code") && !page.contains("binary"));
        }
        let download = request(addr, "GET", &format!("{binary}?view=download")).await;
        assert!(download.contains("content-type: application/octet-stream\r\n"));
        assert!(download.contains("filename=\"trace.bin\""));
        // A file that does not print as a document has only its download, and no PDF.
        let page = request(addr, "GET", &binary).await;
        assert!(!page.contains("Download as PDF") && !page.contains("id='download'"));
        let print = request(addr, "GET", &format!("{binary}?view=print")).await;
        assert!(!print.contains(preview::PRINT_SCRIPT));

        // Text in an unknown format still shows as code.
        let page = request(addr, "GET", &text).await;
        assert!(page.contains("<span class='line'>hello &lt;world&gt;"));
        assert!(!page.contains("No preview"));
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn markdown_saves_as_markdown_or_a_pdf_and_runs_only_the_print_script() {
        let tmp = tempfile::tempdir().unwrap();
        let artifacts = open_artifacts(tmp.path());
        let notes = publish_file(
            &artifacts,
            "Release notes.md",
            b"# Notes\n\n<script>alert(1)</script>",
        )
        .await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let state = Arc::new(WebState::default());
        state.artifacts.send_replace(Some(artifacts));
        let task = tokio::spawn(serve(listener, state, shutdown.clone()));

        let page = request(addr, "GET", &notes).await;
        assert!(page.contains("Download as Markdown<small>Release notes.md</small>"));
        assert!(page.contains("Download as PDF"));
        assert!(page.contains("download='Release notes.md'>"));
        let download = request(addr, "GET", &format!("{notes}?view=download")).await;
        assert!(
            download
                .contains("filename=\"Release notes.md\"; filename*=UTF-8''Release%20notes.md\r\n")
        );
        let print = request(addr, "GET", &format!("{notes}?view=print")).await;
        assert!(print.contains("<h1>Notes</h1>"));
        let hash = {
            use base64::Engine;
            use sha2::Digest;
            base64::engine::general_purpose::STANDARD
                .encode(sha2::Sha256::digest(preview::PRINT_SCRIPT))
        };
        // The Markdown's own script stays blocked: the policy allows the print script alone.
        assert!(print.contains(&format!(
            "content-security-policy: sandbox allow-scripts allow-modals; default-src 'none'; \
             script-src 'sha256-{hash}';"
        )));
        assert!(print.ends_with(&format!("<script>{}</script>", preview::PRINT_SCRIPT)));
        shutdown.cancel();
        task.await.unwrap();
    }

    /// Posts `body` to `path` as a page of `origin` would.
    async fn post(addr: SocketAddr, path: &str, origin: &str, body: &str) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            socket
                .write_all(
                    format!(
                        "POST {path} HTTP/1.1\r\nHost: web.example.com\r\nOrigin: {origin}\r\n\
                         Content-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let mut response = Vec::new();
            socket.read_to_end(&mut response).await.unwrap();
            String::from_utf8_lossy(&response).into_owned()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_viewer_counts_who_else_is_watching() {
        let tmp = tempfile::tempdir().unwrap();
        let artifacts = open_artifacts(tmp.path());
        let page = publish_file(&artifacts, "report.html", b"<p>Hi</p>").await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let state = Arc::new(WebState::default());
        state.artifacts.send_replace(Some(artifacts));
        let task = tokio::spawn(serve(listener, state, shutdown.clone()));

        let viewer = request(addr, "GET", &page).await;
        assert!(viewer.contains(&format!("data-url='{page}/presence' hidden>")));
        assert!(viewer.contains("connect-src 'self';"));
        let presence = format!("{page}/presence");
        let (ana, ben) = ("a".repeat(32), "b".repeat(32));
        let origin = "https://web.example.com";
        assert!(
            post(addr, &presence, origin, &ana)
                .await
                .ends_with("{\"others\":0}")
        );
        assert!(
            post(addr, &presence, origin, &ben)
                .await
                .ends_with("{\"others\":1}")
        );
        assert!(
            post(addr, &presence, origin, &ana)
                .await
                .ends_with("{\"others\":1}")
        );
        // A page that closes stops counting at once.
        let left = post(addr, &format!("{presence}?leave"), origin, &ben).await;
        assert!(left.starts_with("HTTP/1.1 204"));
        assert!(
            post(addr, &presence, origin, &ana)
                .await
                .ends_with("{\"others\":0}")
        );
        // Another site's page, a made-up token, or a GET counts nobody.
        let other = post(addr, &presence, "https://evil.example", &ben).await;
        assert!(other.starts_with("HTTP/1.1 403"));
        let fetched = post(
            addr,
            &presence,
            "https://evil.example\r\nSec-Fetch-Site: cross-site",
            &ben,
        )
        .await;
        assert!(fetched.starts_with("HTTP/1.1 403"));
        let own = post(addr, &presence, "null\r\nSec-Fetch-Site: same-origin", &ben).await;
        assert!(own.ends_with("{\"others\":1}"));
        let left = post(addr, &format!("{presence}?leave"), origin, &ben).await;
        assert!(left.starts_with("HTTP/1.1 204"));
        assert!(
            post(addr, &presence, origin, "x")
                .await
                .starts_with("HTTP/1.1 400")
        );
        assert!(
            request(addr, "GET", &presence)
                .await
                .starts_with("HTTP/1.1 405")
        );
        assert!(
            post(addr, &presence, origin, &ana)
                .await
                .ends_with("{\"others\":0}")
        );
        shutdown.cancel();
        task.await.unwrap();
    }

    #[test]
    fn a_markdown_preview_reads_its_first_prose() {
        assert_eq!(
            excerpt("# Title\n\n```\ncode\n```\n- item\n\nThe **plan** is `ready`.\n").as_deref(),
            Some("The plan is ready.")
        );
        let long = excerpt(&"word ".repeat(100)).unwrap();
        assert!(long.ends_with('…') && long.chars().count() <= 201);
        assert_eq!(excerpt("# Only a title"), None);
    }

    #[test]
    fn downloads_keep_their_names_in_any_language() {
        assert_eq!(file_name("Report", Some("../dir/notes.md")), "notes.md");
        assert_eq!(file_name("Report", None), "Report");
        assert_eq!(file_name("", Some(" ")), "artifact");
        assert_eq!(
            attachment("Ataskaita \"č\".pdf"),
            "attachment; filename=\"Ataskaita ___.pdf\"; \
             filename*=UTF-8''Ataskaita%20%22%C4%8D%22.pdf"
        );
        assert_eq!(file_type("a.MD").as_deref(), Some("Markdown"));
        assert_eq!(file_type("a.tsx").as_deref(), Some("TSX"));
        assert_eq!(file_type("Makefile"), None);
    }

    #[test]
    fn sizes_read_in_decimal_units() {
        for (bytes, shown) in [
            (0, "0 bytes"),
            (999, "999 bytes"),
            (1_000, "1.0 KB"),
            (48_213, "48.2 KB"),
            (10_485_760, "10.5 MB"),
            (2_000_000_000, "2.0 GB"),
        ] {
            assert_eq!(size(bytes), shown);
        }
    }

    /// Serves each file in `$PREVIEW_FIXTURES` as an artifact for the browser check in
    /// `design/artifacts/previews/check.cjs`, until the process is killed.
    #[tokio::test]
    #[ignore = "run by the browser check"]
    async fn serve_preview_fixtures() {
        let directory = std::env::var("PREVIEW_FIXTURES").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let artifacts = open_artifacts(tmp.path());
        let mut paths = serde_json::Map::new();
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let data = std::fs::read(&path).unwrap();
            paths.insert(
                name.clone(),
                publish_file(&artifacts, &name, &data).await.into(),
            );
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        println!(
            "preview fixtures: {}",
            serde_json::json!({ "origin": format!("http://{}", listener.local_addr().unwrap()), "paths": paths })
        );
        let state = Arc::new(WebState::default());
        state.artifacts.send_replace(Some(artifacts));
        serve(listener, state, CancellationToken::new()).await;
    }

    #[tokio::test]
    async fn enabled_listener_routes_ingress_health_probes_and_shuts_down() {
        let config = load(
            "mode = 'hub'\n[hub.web]\nenabled = true\nlisten = '127.0.0.1:0'\npublic_url = 'https://WEB.example.com:443'",
        )
        .unwrap();
        let web = config.hub_web.as_ref().unwrap();
        assert_eq!(web.public_url.as_str(), "https://web.example.com/");
        let listener = bind(Some(web)).await.unwrap().unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let state = Arc::new(WebState::default());
        let check = state.expect_check("token".to_owned());
        let task = tokio::spawn(serve(listener, Arc::clone(&state), shutdown.clone()));
        assert!(
            request(addr, "GET", "/healthz?check=token")
                .await
                .ends_with("\r\n\r\ntoken")
        );
        drop(check);
        assert!(
            request(addr, "GET", "/healthz?check=token")
                .await
                .ends_with("\r\n\r\n")
        );
        for (method, path, status) in [
            ("GET", "/healthz", "200 OK"),
            ("HEAD", "/healthz", "200 OK"),
            ("POST", "/healthz", "405 Method Not Allowed"),
            ("GET", "/", "404 Not Found"),
        ] {
            assert!(
                request(addr, method, path)
                    .await
                    .starts_with(&format!("HTTP/1.1 {status}\r\n"))
            );
        }
        shutdown.cancel();
        task.await.unwrap();
        assert!(TcpStream::connect(addr).await.is_err());
    }
}
