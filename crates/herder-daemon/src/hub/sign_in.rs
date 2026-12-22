//! Browser sign-in pages on the hub's web hostname. The browser asks with a button, shows
//! a code until a signed-in person approves it from an app or the TUI, and then claims its
//! session. No script runs: the waiting page reloads itself.
//!
//! Both cookies are `__Host-` cookies, so the browser keeps them to this exact host, over
//! HTTPS, for every path. Artifact previews on the same host cannot use them: a preview
//! runs in a sandbox with an opaque origin, so it cannot read cookies, its content security
//! policy blocks its network requests, and every request that changes a session must come
//! from this origin, which a preview's `null` origin never is.

use std::sync::Arc;

use herder_protocol::{ErrorCode, PersonInfo, Timestamp};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use tracing::warn;

use super::web::{MARK, THEME, escape};
use crate::auth::Auth;
use crate::auth::browser::{BrowserLogins, Claim, REQUEST_TTL, SESSION_TTL};

/// The session's cookie.
const SESSION: &str = "__Host-herder-session";

/// The claim secret's cookie, while a sign-in waits.
const CLAIM: &str = "__Host-herder-sign-in";

/// How often the waiting page looks for the approval.
const POLL_SECS: u32 = 3;

const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; \
                   frame-ancestors 'none'; base-uri 'none'";

/// What the sign-in pages need of the hub.
pub(super) struct SignIn {
    browsers: Arc<BrowserLogins>,
    auth: Arc<Auth>,
    /// The web hostname's origin, e.g. `https://hub.example.com`.
    origin: String,
    /// Its host, e.g. `hub.example.com`.
    hostname: String,
}

impl SignIn {
    pub(super) fn new(
        browsers: Arc<BrowserLogins>,
        auth: Arc<Auth>,
        public_url: &url::Url,
    ) -> Self {
        Self {
            browsers,
            auth,
            origin: public_url.origin().ascii_serialization(),
            hostname: public_url.host_str().unwrap_or_default().to_owned(),
        }
    }

    /// Answers a request for `/sign-in` or `/sign-out`.
    pub(super) fn respond(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        now: Timestamp,
    ) -> Response<Full<Bytes>> {
        match (path, method) {
            ("/sign-in", &Method::GET | &Method::HEAD) => self.page(headers, now),
            ("/sign-in", &Method::POST) if self.same_origin(headers) => self.start(headers, now),
            ("/sign-out", &Method::POST) if self.same_origin(headers) => {
                if let Some(cookie) = cookie(headers, SESSION)
                    && let Err(err) = self.browsers.sign_out(cookie, now)
                {
                    warn!("cannot sign a browser out: {}", err.message);
                    return status(StatusCode::INTERNAL_SERVER_ERROR);
                }
                see_other().set(SESSION, "", 0).0
            }
            (_, &Method::POST) => status(StatusCode::FORBIDDEN),
            _ => {
                let mut response = status(StatusCode::METHOD_NOT_ALLOWED);
                let allow = if path == "/sign-in" {
                    "GET, HEAD, POST"
                } else {
                    "POST"
                };
                response
                    .headers_mut()
                    .insert(hyper::header::ALLOW, HeaderValue::from_static(allow));
                response
            }
        }
    }

    /// The person whose session the request's cookie carries, if it is still good.
    pub(super) fn person(&self, headers: &HeaderMap, now: Timestamp) -> Option<PersonInfo> {
        let session = self
            .browsers
            .session(cookie(headers, SESSION)?, &self.hostname, now)?;
        self.auth
            .people()
            .into_iter()
            .find(|person| person.person_id == session.person_id)
    }

    /// Whether a request comes from a page of this origin, not another site's or a preview's.
    pub(super) fn same_origin(&self, headers: &HeaderMap) -> bool {
        headers
            .get(hyper::header::ORIGIN)
            .is_some_and(|origin| origin.as_bytes() == self.origin.as_bytes())
    }

    fn start(&self, headers: &HeaderMap, now: Timestamp) -> Response<Full<Bytes>> {
        let agent = headers
            .get(hyper::header::USER_AGENT)
            .and_then(|agent| agent.to_str().ok())
            .unwrap_or_default();
        match self.browsers.start(&self.hostname, &browser(agent), now) {
            Ok(started) => {
                see_other()
                    .set(CLAIM, &started.claim, REQUEST_TTL.as_secs())
                    .0
            }
            Err(err) => page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Sign in to herder",
                &format!(
                    "<p>{}</p>{}",
                    escape(&err.message),
                    start_button("Try again")
                ),
                false,
            ),
        }
    }

    fn page(&self, headers: &HeaderMap, now: Timestamp) -> Response<Full<Bytes>> {
        if let Some(person) = self.person(headers, now) {
            return page(
                StatusCode::OK,
                "Signed in",
                &format!(
                    "<p>You are signed in to {} as {}.</p>\
                     <form method='post' action='/sign-out'><button>Sign out</button></form>",
                    escape(&self.hostname),
                    escape(&person.name),
                ),
                false,
            );
        }
        let Some(claim) = cookie(headers, CLAIM) else {
            return self.signed_out(None);
        };
        match self.browsers.claim(claim, now) {
            Ok(Claim::Waiting { code, expires_at }) => {
                let minutes = (expires_at.duration_since(now).as_secs() + 59) / 60;
                let link = link(&self.hostname, &code);
                page(
                    StatusCode::OK,
                    "Approve this browser",
                    &format!(
                        "<p>Scan this with the herder app, or choose Approve a Browser there \
                         and enter the code. In the TUI, type /browser and the code.</p>\
                         {}<p class='code'>{}</p>\
                         <p class='quiet'>{} · ends in {minutes} min · \
                         <a href='{}'>Open in herder</a></p>",
                        qr(&link),
                        escape(&code),
                        escape(&self.hostname),
                        escape(&link),
                    ),
                    true,
                )
            }
            Ok(Claim::Signed { cookie, .. }) => {
                see_other()
                    .set(SESSION, &cookie, SESSION_TTL.as_secs())
                    .set(CLAIM, "", 0)
                    .0
            }
            Err(err) if err.code == ErrorCode::NotFound => {
                let mut response = self.signed_out(Some(&err.message));
                expire(&mut response, CLAIM);
                response
            }
            Err(err) => {
                warn!("cannot claim a browser session: {}", err.message);
                status(StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    }

    fn signed_out(&self, note: Option<&str>) -> Response<Full<Bytes>> {
        let note = note.map_or_else(String::new, |note| format!("<p>{}</p>", escape(note)));
        page(
            StatusCode::OK,
            "Sign in to herder",
            &format!(
                "{note}<p>Approve this browser from the herder app or the TUI, where you are \
                 signed in to {}.</p>{}",
                escape(&self.hostname),
                start_button("Sign in"),
            ),
            false,
        )
    }
}

/// A response that sends the browser back to `/sign-in`, with cookies to set.
struct Redirect(Response<Full<Bytes>>);

fn see_other() -> Redirect {
    let mut response = status(StatusCode::SEE_OTHER);
    response.headers_mut().insert(
        hyper::header::LOCATION,
        HeaderValue::from_static("/sign-in"),
    );
    Redirect(response)
}

impl Redirect {
    /// Sets cookie `name` to `value` for `max_age` seconds; 0 removes it.
    fn set(mut self, name: &str, value: &str, max_age: i64) -> Self {
        set_cookie(&mut self.0, name, value, max_age);
        self
    }
}

fn expire(response: &mut Response<Full<Bytes>>, name: &str) {
    set_cookie(response, name, "", 0);
}

fn set_cookie(response: &mut Response<Full<Bytes>>, name: &str, value: &str, max_age: i64) {
    let cookie =
        format!("{name}={value}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Strict");
    // Names are constants and values URL-safe base64, so the header is always valid.
    if let Ok(cookie) = HeaderValue::from_str(&cookie) {
        response
            .headers_mut()
            .append(hyper::header::SET_COOKIE, cookie);
    }
}

/// The value of cookie `name` the request carries.
fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(hyper::header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value)
}

fn status(status: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::default());
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
}

fn start_button(label: &str) -> String {
    format!("<form method='post' action='/sign-in'><button>{label}</button></form>")
}

/// A sign-in page titled `title` around `body`, reloading itself while it `waits`.
pub(super) fn page(
    status: StatusCode,
    title: &str,
    body: &str,
    waits: bool,
) -> Response<Full<Bytes>> {
    let refresh = if waits {
        format!("<meta http-equiv='refresh' content='{POLL_SECS}'>")
    } else {
        String::new()
    };
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">{refresh}
<title>{title} · herder</title>
<style>
{THEME}
*{{box-sizing:border-box}}
body{{margin:0;min-height:100dvh;display:grid;place-items:center;padding:24px 16px;background:var(--canvas);color:var(--text)}}
main{{width:min(100%,380px);padding:32px 28px 28px;background:var(--card);border:1px solid var(--stroke);border-radius:14px;box-shadow:0 1px 2px rgba(0,0,0,.04),0 4px 16px rgba(0,0,0,.04)}}
.mark{{display:block;width:28px;height:28px;margin-bottom:20px;overflow:hidden;border-radius:7px}}
.mark svg{{display:block;width:100%;height:100%}}
h1{{font-size:18px;font-weight:600;margin:0 0 8px}} p{{margin:0 0 12px;color:var(--secondary)}}
.code{{font:600 26px/1.2 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.08em;color:var(--text);margin:20px 0 16px}}
.qr{{display:block;width:160px;height:160px;margin:20px 0 0;border:1px solid var(--stroke);border-radius:10px;background:#fff}}
a{{color:var(--text);text-underline-offset:2px}}
.quiet{{font-size:13px;margin:0}}
form{{margin:24px 0 0}}
button{{font:inherit;font-weight:500;width:100%;min-height:44px;border:0;border-radius:10px;background:var(--text);color:var(--card);cursor:pointer}}
button:hover{{opacity:.88}}
:focus-visible{{outline:2px solid var(--accent);outline-offset:2px}}
@media(max-width:420px){{main{{padding:28px 20px 24px}}}}
</style></head><body><main><span class="mark" role="img" aria-label="herder">{MARK}</span>
<h1>{title}</h1>{body}</main></body></html>"#
    );
    let mut response = Response::new(Full::new(Bytes::from(html)));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        hyper::header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    headers.insert(
        "X-Content-Type-Options",
        HeaderValue::from_static("nosniff"),
    );
    // Not `no-referrer`: under it browsers send `Origin: null` with this page's form posts,
    // which `same_origin` then refuses. `same-origin` still sends no referrer elsewhere.
    headers.insert("Referrer-Policy", HeaderValue::from_static("same-origin"));
    response
}

/// The `herder://browser` link the apps approve a request by, as its QR code or a tap opens.
fn link(hostname: &str, code: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("host", hostname)
        .append_pair("code", code)
        .finish();
    format!("herder://browser?{query}")
}

/// `text` as a QR code in inline SVG, or nothing for text too long for one.
fn qr(text: &str) -> String {
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else {
        return String::new();
    };
    let width = code.width();
    let mut path = String::new();
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = (index % width, index / width);
            path.push_str(&format!("M{x} {y}h1v1h-1z"));
        }
    }
    // A quiet zone of four modules, as scanners expect.
    let side = width + 8;
    format!(
        "<svg class='qr' role='img' aria-label='QR code of the sign-in link' \
         viewBox='-4 -4 {side} {side}' shape-rendering='crispEdges'>\
         <rect x='-4' y='-4' width='{side}' height='{side}' fill='#fff'/>\
         <path fill='#000' d='{path}'/></svg>"
    )
}

/// A browser named from its user agent, e.g. `Safari on macOS`, for the person approving it.
fn browser(agent: &str) -> String {
    let name = [
        ("Edg/", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("CriOS/", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]
    .into_iter()
    .find(|(token, _)| agent.contains(token))
    .map_or("A browser", |(_, name)| name);
    let system = [
        ("iPhone", "iOS"),
        ("iPad", "iPadOS"),
        ("Android", "Android"),
        ("Mac OS X", "macOS"),
        ("Windows", "Windows"),
        ("CrOS", "ChromeOS"),
        ("Linux", "Linux"),
    ]
    .into_iter()
    .find(|(token, _)| agent.contains(token))
    .map(|(_, system)| system);
    match system {
        Some(system) => format!("{name} on {system}"),
        None => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use herder_protocol::{PersonId, Role};
    use http_body_util::BodyExt;

    use super::*;
    use crate::auth::authenticator;

    const ORIGIN: &str = "https://hub.example.test";
    const SAFARI: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 \
                          (KHTML, like Gecko) Version/18.1 Safari/605.1.15";

    struct Hub {
        sign_in: SignIn,
        browsers: Arc<BrowserLogins>,
        auth: Arc<Auth>,
        tomas: PersonId,
        _dir: tempfile::TempDir,
    }

    fn hub() -> Hub {
        let dir = tempfile::tempdir().unwrap();
        let auth = Arc::new(Auth::open(dir.path()).unwrap());
        let (_, identity) = authenticator::enroll(&auth, "tomas", Role::Owner, "fingerprint");
        let browsers = Arc::new(BrowserLogins::open(dir.path()).unwrap());
        let url = url::Url::parse(&format!("{ORIGIN}/")).unwrap();
        Hub {
            sign_in: SignIn::new(Arc::clone(&browsers), Arc::clone(&auth), &url),
            browsers,
            auth,
            tomas: identity.person_id.unwrap(),
            _dir: dir,
        }
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    fn send(
        hub: &Hub,
        method: Method,
        path: &str,
        pairs: &[(&'static str, &str)],
    ) -> Response<Full<Bytes>> {
        hub.sign_in
            .respond(&method, path, &headers(pairs), Timestamp::now())
    }

    async fn body(response: Response<Full<Bytes>>) -> String {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    /// The cookies a response sets, as `name=value` with their attributes.
    fn set_cookies(response: &Response<Full<Bytes>>) -> Vec<String> {
        response
            .headers()
            .get_all(hyper::header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect()
    }

    /// The value cookie `name` is set to.
    fn value(cookies: &[String], name: &str) -> String {
        cookies
            .iter()
            .find_map(|cookie| cookie.strip_prefix(&format!("{name}=")))
            .and_then(|rest| rest.split(';').next())
            .unwrap()
            .to_owned()
    }

    /// A browser that signed in as Tomas, by its session cookie.
    fn signed_in(hub: &Hub) -> String {
        let started = send(
            hub,
            Method::POST,
            "/sign-in",
            &[("origin", ORIGIN), ("user-agent", SAFARI)],
        );
        let claim = value(&set_cookies(&started), CLAIM);
        let code = hub
            .browsers
            .claim(&claim, Timestamp::now())
            .map(|claim| match claim {
                Claim::Waiting { code, .. } => code,
                Claim::Signed { .. } => panic!("signed in unapproved"),
            });
        let code = code.unwrap();
        let request = hub.browsers.inspect(&code, Timestamp::now()).unwrap();
        hub.browsers
            .approve(
                &code,
                &hub.tomas,
                &request.hostname,
                request.expires_at,
                Timestamp::now(),
            )
            .unwrap();
        let claimed = send(
            hub,
            Method::GET,
            "/sign-in",
            &[("cookie", &format!("{CLAIM}={claim}"))],
        );
        value(&set_cookies(&claimed), SESSION)
    }

    /// Under `no-referrer`, Chromium sends `Origin: null` with a page's form posts, so every
    /// sign-in failed `same_origin` in a real browser.
    #[test]
    fn pages_keep_the_origin_on_their_form_posts() {
        let page = page(StatusCode::OK, "Sign in to herder", "", false);
        assert_eq!(page.headers()["referrer-policy"], "same-origin");
    }

    #[tokio::test]
    async fn a_browser_shows_its_code_until_approved_then_signs_in_and_out() {
        let hub = hub();
        let page = send(&hub, Method::GET, "/sign-in", &[]);
        assert_eq!(page.status(), StatusCode::OK);
        assert!(body(page).await.contains("action='/sign-in'"));

        let started = send(
            &hub,
            Method::POST,
            "/sign-in",
            &[("origin", ORIGIN), ("user-agent", SAFARI)],
        );
        assert_eq!(started.status(), StatusCode::SEE_OTHER);
        let cookies = set_cookies(&started);
        assert_eq!(cookies.len(), 1);
        assert!(cookies[0].starts_with(&format!("{CLAIM}=")));
        assert!(cookies[0].ends_with("; Path=/; Max-Age=600; Secure; HttpOnly; SameSite=Strict"));
        let claim = value(&cookies, CLAIM);
        let with_claim = format!("{CLAIM}={claim}");

        let waiting = send(&hub, Method::GET, "/sign-in", &[("cookie", &with_claim)]);
        let csp = waiting.headers()[hyper::header::CONTENT_SECURITY_POLICY].clone();
        assert_eq!(csp, CSP);
        let html = body(waiting).await;
        assert!(html.contains("http-equiv='refresh'"));
        assert!(html.contains("hub.example.test"));
        assert!(!html.contains(&claim), "the page shows the claim secret");
        assert!(html.contains("<svg class='qr'"));
        let code = html
            .split("<p class='code'>")
            .nth(1)
            .and_then(|rest| rest.split('<').next())
            .unwrap()
            .to_owned();
        let request = hub.browsers.inspect(&code, Timestamp::now()).unwrap();
        assert_eq!(request.client, "Safari on macOS");
        hub.browsers
            .approve(
                &code,
                &hub.tomas,
                &request.hostname,
                request.expires_at,
                Timestamp::now(),
            )
            .unwrap();

        let claimed = send(&hub, Method::GET, "/sign-in", &[("cookie", &with_claim)]);
        assert_eq!(claimed.status(), StatusCode::SEE_OTHER);
        let cookies = set_cookies(&claimed);
        assert!(
            cookies
                .iter()
                .any(|cookie| cookie.starts_with(&format!("{SESSION}="))
                    && cookie
                        .ends_with("; Path=/; Max-Age=2592000; Secure; HttpOnly; SameSite=Strict"))
        );
        assert!(cookies.contains(&format!(
            "{CLAIM}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict"
        )));
        let session = value(&cookies, SESSION);
        let with_session = format!("{SESSION}={session}");

        // A replayed claim starts over.
        let replayed = send(&hub, Method::GET, "/sign-in", &[("cookie", &with_claim)]);
        assert!(body(replayed).await.contains("this sign-in has ended"));

        let page = send(&hub, Method::GET, "/sign-in", &[("cookie", &with_session)]);
        assert!(body(page).await.contains("as tomas"));
        let out = send(
            &hub,
            Method::POST,
            "/sign-out",
            &[("origin", ORIGIN), ("cookie", &with_session)],
        );
        assert_eq!(out.status(), StatusCode::SEE_OTHER);
        assert!(hub.browsers.list(None, Timestamp::now()).is_empty());
        let page = send(&hub, Method::GET, "/sign-in", &[("cookie", &with_session)]);
        assert!(body(page).await.contains("action='/sign-in'"));
    }

    #[test]
    fn other_origins_and_previews_cannot_start_or_end_a_session() {
        let hub = hub();
        let session = signed_in(&hub);
        let with_session = format!("{SESSION}={session}");
        // A sandboxed preview's origin is `null`; a form elsewhere names its own.
        for origin in [
            None,
            Some("null"),
            Some("https://evil.example.test"),
            Some("http://hub.example.test"),
        ] {
            let mut pairs = vec![("cookie", with_session.as_str())];
            pairs.extend(origin.map(|origin| ("origin", origin)));
            for path in ["/sign-in", "/sign-out"] {
                let response = send(&hub, Method::POST, path, &pairs);
                assert_eq!(
                    response.status(),
                    StatusCode::FORBIDDEN,
                    "{origin:?} {path}"
                );
                assert!(set_cookies(&response).is_empty());
            }
        }
        assert_eq!(hub.browsers.list(None, Timestamp::now()).len(), 1);
        assert!(
            hub.browsers
                .session(&session, "hub.example.test", Timestamp::now())
                .is_some()
        );
    }

    #[test]
    fn previews_get_an_opaque_origin_without_network() {
        // Without `allow-same-origin` the preview's origin is opaque, so it has no cookies,
        // and with no `connect-src` it cannot send requests either.
        for csp in [
            super::super::preview::SCRIPTED_CSP,
            super::super::preview::STATIC_CSP,
        ] {
            assert!(csp.starts_with("sandbox"));
            assert!(!csp.contains("allow-same-origin"));
            assert!(csp.contains("default-src 'none'"));
            assert!(!csp.contains("connect-src"));
            assert!(!csp.contains("allow-forms") && !csp.contains("allow-top-navigation"));
        }
    }

    #[tokio::test]
    async fn a_removed_persons_browser_is_signed_out() {
        let hub = hub();
        let session = signed_in(&hub);
        // A second owner, so Tomas can go.
        authenticator::enroll(&hub.auth, "sam", Role::Owner, "other");
        hub.auth.revoke_person(&hub.tomas).unwrap();
        let page = send(
            &hub,
            Method::GET,
            "/sign-in",
            &[("cookie", &format!("{SESSION}={session}"))],
        );
        assert!(body(page).await.contains("action='/sign-in'"));
    }

    #[test]
    fn only_get_and_post_reach_the_pages() {
        let hub = hub();
        let response = send(&hub, Method::PUT, "/sign-in", &[("origin", ORIGIN)]);
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        let response = send(&hub, Method::GET, "/sign-out", &[]);
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn the_link_names_the_hostname_and_code() {
        assert_eq!(
            link("hub.example.test", "M5H8-DF2Q"),
            "herder://browser?host=hub.example.test&code=M5H8-DF2Q"
        );
    }

    #[test]
    fn browsers_are_named_from_their_user_agent() {
        for (agent, name) in [
            (SAFARI, "Safari on macOS"),
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
                "Safari on iOS",
            ),
            (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
                "Edge on Windows",
            ),
            (
                "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
                "Firefox on Linux",
            ),
            (
                "Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
                "Chrome on Android",
            ),
            ("curl/8.11.0", "A browser"),
        ] {
            assert_eq!(browser(agent), name);
        }
    }
}
