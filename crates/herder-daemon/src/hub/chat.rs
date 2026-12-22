//! The private chat beside an artifact in the viewer: a signed-in owner or member asks their
//! own host for a change, and follows it to the version it published.
//!
//! The panel is its own page, `/a/{artifact}/chat`, framed by the viewer, so it reloads
//! itself while a request runs without reloading the preview. No script runs: forms post
//! back to the same path, which answers with a redirect. A request only changes anything
//! when it carries the browser's session cookie and comes from this origin, which a
//! preview's sandboxed `null` origin never is. Each person sees only their own requests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use herder_protocol::{
    ArtifactEditId, ArtifactId, ArtifactVersionId, HostId, PersonInfo, Timestamp,
};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use tracing::warn;

use super::artifacts::Artifacts;
use super::edits::{Edit, Edits, EligibleHost, MAX_REQUEST_BYTES, Outcome, Refused};
use super::icons::ARROW_UP;
use super::sign_in::SignIn;
use super::store::HubStore;
use super::web::{THEME, escape};

/// Most bytes of a posted form.
pub(super) const MAX_FORM_BYTES: usize = MAX_REQUEST_BYTES * 3 + 1024;

/// How often the panel reloads while a request is queued or running.
const POLL_SECS: u32 = 3;

const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; \
                   frame-ancestors 'self'; base-uri 'none'";

/// What the chat needs of the hub.
pub(super) struct Chat {
    pub(super) edits: Arc<Edits>,
    pub(super) artifacts: Arc<Artifacts>,
    pub(super) sign_in: Arc<SignIn>,
    pub(super) store: Arc<Mutex<HubStore>>,
}

/// What a form asks for.
enum Action {
    Send {
        text: String,
        base: ArtifactVersionId,
        host: Option<HostId>,
    },
    Retry(ArtifactEditId),
    Switch(ArtifactEditId, HostId),
    Cancel(ArtifactEditId),
}

impl Chat {
    /// Answers `method` on artifact `artifact`'s chat, `query` and `body` as the browser sent
    /// them.
    pub(super) async fn respond(
        &self,
        method: &Method,
        artifact: &str,
        query: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Response<Full<Bytes>> {
        // Every person on the hub is an owner or a member, so any signed-in person may ask.
        let person = self.sign_in.person(headers, Timestamp::now());
        match *method {
            Method::GET | Method::HEAD => {
                let version = form(query.as_bytes()).remove("v");
                self.page(person.as_ref(), artifact, version.as_deref(), None)
                    .await
            }
            Method::POST if self.sign_in.same_origin(headers) => {
                let Some(person) = person else {
                    return status(StatusCode::FORBIDDEN);
                };
                let Some(action) = action(body) else {
                    return status(StatusCode::BAD_REQUEST);
                };
                let draft = match &action {
                    Action::Send { text, .. } => text.clone(),
                    _ => String::new(),
                };
                match self.apply(&person, artifact, action).await {
                    Ok(()) => see_other(&format!("/a/{artifact}/chat")),
                    Err(refused) => {
                        let notice = Notice { refused, draft };
                        self.page(Some(&person), artifact, None, Some(&notice))
                            .await
                    }
                }
            }
            Method::POST => status(StatusCode::FORBIDDEN),
            _ => {
                let mut response = status(StatusCode::METHOD_NOT_ALLOWED);
                response.headers_mut().insert(
                    hyper::header::ALLOW,
                    HeaderValue::from_static("GET, HEAD, POST"),
                );
                response
            }
        }
    }

    async fn apply(
        &self,
        person: &PersonInfo,
        artifact: &str,
        action: Action,
    ) -> Result<(), Refused> {
        let who = &person.person_id;
        let artifact = ArtifactId::new(artifact);
        match action {
            Action::Send { text, base, host } => {
                self.edits
                    .request(who, &artifact, &base, host.as_ref(), &text)
                    .await?;
            }
            Action::Retry(edit_id) => {
                let edit = self
                    .edits
                    .list(who, &artifact)
                    .into_iter()
                    .find(|edit| edit.edit_id == edit_id)
                    .ok_or(Refused::NotFound)?;
                let head = self
                    .artifacts
                    .head(&artifact)
                    .await?
                    .ok_or(Refused::NotFound)?;
                let same = self
                    .edits
                    .request(who, &artifact, &head, Some(&edit.host_id), &edit.request)
                    .await;
                // The host it ran on may no longer be theirs; their default one will do.
                if let Err(Refused::NoHost) = same {
                    self.edits
                        .request(who, &artifact, &head, None, &edit.request)
                        .await?;
                } else {
                    same?;
                }
            }
            Action::Switch(edit_id, host) => {
                self.edits.switch(who, &edit_id, &host)?;
            }
            Action::Cancel(edit_id) => {
                self.edits.cancel(who, &edit_id)?;
            }
        }
        Ok(())
    }

    /// The panel for `person` on `artifact`, as seen from `version` when that is not the
    /// latest.
    async fn page(
        &self,
        person: Option<&PersonInfo>,
        artifact: &str,
        version: Option<&str>,
        notice: Option<&Notice>,
    ) -> Response<Full<Bytes>> {
        let (_, versions) = match self.artifacts.get(artifact, None).await {
            Ok(Some(found)) => found,
            Ok(None) => return status(StatusCode::NOT_FOUND),
            Err(err) => {
                warn!("cannot read an artifact for its chat: {err:#}");
                return status(StatusCode::INTERNAL_SERVER_ERROR);
            }
        };
        let Some(head) = versions
            .first()
            .map(|record| record.version.version_id.clone())
        else {
            return status(StatusCode::NOT_FOUND);
        };
        // Version numbers count from the first, as the viewer shows them.
        let numbers: HashMap<ArtifactVersionId, usize> = versions
            .iter()
            .enumerate()
            .map(|(index, record)| (record.version.version_id.clone(), versions.len() - index))
            .collect();
        let Some(person) = person else {
            return page(
                "<div class='empty'><p>Sign in to ask your agent for changes.</p>\
                 <a class='button' href='/sign-in' target='_top'>Sign in</a></div>",
                false,
            );
        };
        let artifact_id = ArtifactId::new(artifact);
        let edits = self.edits.list(&person.person_id, &artifact_id);
        let hosts = self.edits.hosts(&person.person_id);
        let names = self.host_names().await;
        let name = |host: &HostId| {
            names
                .get(host)
                .cloned()
                .unwrap_or_else(|| host.as_str().to_owned())
        };
        // The id names a stored artifact, so it is plain; it is escaped all the same.
        let artifact = escape(artifact);
        let view = View {
            artifact: &artifact,
            numbers: &numbers,
            hosts: &hosts,
            name: &name,
        };

        let mut thread = String::new();
        for edit in &edits {
            thread.push_str(&view.turn(edit));
        }
        if let Some(notice) = notice {
            thread.push_str(&view.notice(notice, &head));
        }
        let historical = version
            .filter(|version| *version != head.as_str())
            .map(|version| {
                numbers
                    .get(&ArtifactVersionId::new(version))
                    .copied()
                    .unwrap_or_default()
            });
        let footer = match (historical, hosts.is_empty()) {
            (Some(number), _) => format!(
                "<div class='note'><p>You're viewing version {number}. Changes start \
                 from the latest version.</p><a class='button' href='/a/{artifact}?chat' \
                 target='_top'>Edit latest</a></div>"
            ),
            (None, true) => "<div class='note'><p>None of your hosts takes edits. \
                 Link a host you own to this hub to ask for changes.</p></div>"
                .to_owned(),
            (None, false) => view.composer(&head, notice.map(|notice| notice.draft.as_str())),
        };
        let body = if thread.is_empty() {
            format!(
                "<div class='thread empty'><p>Ask for a change to this artifact. Your host \
                 makes it and publishes a new version. Only you see this chat.</p></div>\
                 {footer}"
            )
        } else {
            format!("<div class='thread'><ol>{thread}</ol></div>{footer}")
        };
        page(&body, edits.iter().any(Edit::open))
    }

    async fn host_names(&self) -> HashMap<HostId, String> {
        match super::blocking(&self.store, |store| store.hosts()).await {
            Ok(hosts) => hosts
                .into_iter()
                .map(|host| (host.host_id, host.host_name))
                .collect(),
            Err(err) => {
                warn!("cannot read the hosts' names: {err:#}");
                HashMap::new()
            }
        }
    }
}

/// A refused form, shown under the thread with the message kept.
struct Notice {
    refused: Refused,
    draft: String,
}

/// What a page shows the person.
struct View<'a> {
    artifact: &'a str,
    numbers: &'a HashMap<ArtifactVersionId, usize>,
    hosts: &'a [EligibleHost],
    name: &'a dyn Fn(&HostId) -> String,
}

impl View<'_> {
    /// One request and what became of it.
    fn turn(&self, edit: &Edit) -> String {
        let host = escape(&(self.name)(&edit.host_id));
        let online = self
            .hosts
            .iter()
            .any(|eligible| eligible.host_id == edit.host_id && eligible.online);
        let versions: Vec<String> = edit
            .published
            .iter()
            .filter_map(|version| {
                let number = self.numbers.get(version)?;
                Some(format!(
                    "<a href='/a/{}/v/{}' target='_top'>Version {number}</a>",
                    self.artifact,
                    escape(version.as_str())
                ))
            })
            .collect();
        let published = versions.join(", ");
        let id = escape(edit.edit_id.as_str());
        let (dot, state, reply, actions) = match &edit.outcome {
            None if edit.queued() && online => {
                ("wait", format!("Sending to {host}…"), None, String::new())
            }
            None if edit.queued() => {
                let mut actions = String::new();
                let others: Vec<&EligibleHost> = self
                    .hosts
                    .iter()
                    .filter(|eligible| eligible.host_id != edit.host_id)
                    .collect();
                if !others.is_empty() {
                    let options: String = others
                        .iter()
                        .map(|eligible| self.option(eligible, false))
                        .collect();
                    actions.push_str(&format!(
                        "<form method='post' class='inline'>\
                         <input type='hidden' name='action' value='switch'>\
                         <input type='hidden' name='edit' value='{id}'>\
                         <select name='host' aria-label='Host'>{options}</select>\
                         <button class='link'>Move</button></form>"
                    ));
                }
                actions.push_str(&format!(
                    "<form method='post' class='inline'>\
                     <input type='hidden' name='action' value='cancel'>\
                     <input type='hidden' name='edit' value='{id}'>\
                     <button class='link'>Cancel</button></form>"
                ));
                (
                    "wait",
                    format!("Waiting for {host} to come online"),
                    None,
                    actions,
                )
            }
            None if published.is_empty() => (
                "run",
                format!("{host} is working on it…"),
                None,
                String::new(),
            ),
            None => (
                "run",
                format!("Published {published} · {host} is finishing…"),
                None,
                String::new(),
            ),
            Some(Outcome::Finished { reply }) if published.is_empty() => (
                "idle",
                format!("No new version · {host}"),
                reply.clone(),
                String::new(),
            ),
            Some(Outcome::Finished { reply }) => (
                "done",
                format!("Published {published} · {host}"),
                reply.clone(),
                String::new(),
            ),
            Some(Outcome::Stale) => (
                "warn",
                "Another change landed first".to_owned(),
                None,
                format!(
                    "<form method='post' class='inline'>\
                     <input type='hidden' name='action' value='retry'>\
                     <input type='hidden' name='edit' value='{id}'>\
                     <button class='link'>Retry on latest</button></form>"
                ),
            ),
            Some(Outcome::Failed { message }) => (
                "fail",
                format!("Not done · {host}"),
                Some(message.clone()),
                String::new(),
            ),
            Some(Outcome::Cancelled) => ("idle", "Cancelled".to_owned(), None, String::new()),
        };
        let reply = reply.map_or_else(String::new, |reply| {
            format!("<p class='reply'>{}</p>", escape(&reply))
        });
        let actions = if actions.is_empty() {
            actions
        } else {
            format!("<div class='actions'>{actions}</div>")
        };
        format!(
            "<li><p class='ask'>{}</p><div class='answer'><p class='state'><span class='dot {dot}' \
             aria-hidden='true'></span><span>{state}</span></p>{reply}{actions}</div></li>",
            escape(&edit.request)
        )
    }

    /// Why a form was refused.
    fn notice(&self, notice: &Notice, head: &ArtifactVersionId) -> String {
        let message = match &notice.refused {
            Refused::Stale => {
                return format!(
                    "<li><p class='ask'>{}</p><div class='answer'><p class='state'><span \
                     class='dot warn' aria-hidden='true'></span>A newer version was published \
                     while you wrote this</p><div class='actions'><form method='post' \
                     class='inline'>\
                     <input type='hidden' name='action' value='send'>\
                     <input type='hidden' name='base' value='{}'>\
                     <input type='hidden' name='text' value='{}'>\
                     <button class='link'>Retry on latest</button></form></div></div></li>",
                    escape(&notice.draft),
                    escape(head.as_str()),
                    escape(&notice.draft),
                );
            }
            Refused::Unavailable(err) => {
                warn!("an artifact edit request failed: {err:#}");
                "The hub could not take this; try again.".to_owned()
            }
            refused => {
                let mut message = refused.to_string();
                if let Some(first) = message.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                message
            }
        };
        format!(
            "<li><div class='answer'><p class='state'><span class='dot fail' \
             aria-hidden='true'></span>{}</p></div></li>",
            escape(&message)
        )
    }

    /// The message box, sending to the selected host from `head`.
    fn composer(&self, head: &ArtifactVersionId, draft: Option<&str>) -> String {
        let options: String = self
            .hosts
            .iter()
            .enumerate()
            .map(|(index, eligible)| self.option(eligible, index == 0))
            .collect();
        format!(
            "<form method='post' class='footer composer'>\
             <input type='hidden' name='action' value='send'>\
             <input type='hidden' name='base' value='{}'>\
             <div class='box'><textarea name='text' rows='2' maxlength='{MAX_REQUEST_BYTES}' \
             required aria-label='Change to make' placeholder='Describe a change'>{}</textarea>\
             <div class='row'><label>Run on <select name='host'>{options}</select></label>\
             <button class='send' aria-label='Send'>{ARROW_UP}</button></div></div></form>",
            escape(head.as_str()),
            escape(draft.unwrap_or_default()),
        )
    }

    fn option(&self, eligible: &EligibleHost, selected: bool) -> String {
        let name = escape(&(self.name)(&eligible.host_id));
        let away = if eligible.online { "" } else { " (offline)" };
        let selected = if selected { " selected" } else { "" };
        format!(
            "<option value='{}'{selected}>{name}{away}</option>",
            escape(eligible.host_id.as_str())
        )
    }
}

/// The action a posted form asks for; `None` for a malformed one.
fn action(body: &[u8]) -> Option<Action> {
    let mut fields = form(body);
    let edit =
        |fields: &mut HashMap<String, String>| fields.remove("edit").map(ArtifactEditId::new);
    match fields.remove("action")?.as_str() {
        "send" => Some(Action::Send {
            text: fields.remove("text")?,
            base: ArtifactVersionId::new(fields.remove("base")?),
            host: fields
                .remove("host")
                .filter(|host| !host.is_empty())
                .map(HostId::new),
        }),
        "retry" => Some(Action::Retry(edit(&mut fields)?)),
        "switch" => {
            let edit = edit(&mut fields)?;
            Some(Action::Switch(edit, HostId::new(fields.remove("host")?)))
        }
        "cancel" => Some(Action::Cancel(edit(&mut fields)?)),
        _ => None,
    }
}

fn form(bytes: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(bytes).into_owned().collect()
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

fn see_other(location: &str) -> Response<Full<Bytes>> {
    let mut response = status(StatusCode::SEE_OTHER);
    // Artifact ids are checked ULIDs, so the location is always a valid header.
    if let Ok(location) = HeaderValue::from_str(location) {
        response
            .headers_mut()
            .insert(hyper::header::LOCATION, location);
    }
    response
}

/// The panel around `body`, reloading itself while a request `waits`.
fn page(body: &str, waits: bool) -> Response<Full<Bytes>> {
    let refresh = if waits {
        format!("<meta http-equiv='refresh' content='{POLL_SECS}'>")
    } else {
        String::new()
    };
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">{refresh}
<title>Chat · herder</title>
<style>
{THEME}
*{{box-sizing:border-box}}
html,body{{height:100%}}
body{{margin:0;display:flex;flex-direction:column;background:var(--card);color:var(--text);font-size:14px}}
.thread{{flex:1;min-height:0;overflow:auto;display:flex;flex-direction:column-reverse}}
ol{{list-style:none;margin:0;padding:12px 16px 4px}}
li{{display:flex;flex-direction:column;gap:6px;margin-bottom:20px}}
p{{margin:0}}
.ask{{align-self:flex-end;max-width:85%;padding:8px 12px;border-radius:14px;background:var(--canvas);white-space:pre-wrap;overflow-wrap:anywhere}}
.answer{{display:flex;flex-direction:column;gap:6px}}
.state{{display:flex;align-items:center;gap:7px;color:var(--secondary);font-size:13px}}
.state a,.answer a{{color:inherit;text-decoration:underline;text-decoration-color:var(--stroke-strong);text-underline-offset:2px}}
.state a:hover{{color:var(--text)}}
.reply{{white-space:pre-wrap;overflow-wrap:anywhere}}
.dot{{flex:none;width:6px;height:6px;border-radius:50%;background:var(--secondary)}}
.dot.run,.dot.wait{{background:var(--accent)}} .dot.done{{background:#34c759}}
.dot.warn{{background:#ff9f0a}} .dot.fail{{background:#ff3b30}}
.dot.idle{{background:var(--stroke-strong)}}
.actions{{display:flex;flex-wrap:wrap;align-items:center;gap:6px}}
.inline{{display:flex;align-items:center;gap:6px;margin:0}}
.empty{{justify-content:center;align-items:center;padding:24px;color:var(--secondary);text-align:center}}
.empty p{{max-width:26em}}
.footer{{flex:none;padding:8px 12px 12px}}
.note{{display:flex;flex-direction:column;align-items:flex-start;gap:10px;margin:0 12px 12px;padding:12px 14px;border-radius:12px;background:var(--canvas);color:var(--secondary);font-size:13px}}
.box{{border:1px solid var(--stroke-strong);border-radius:14px;background:var(--card);padding:4px}}
.box:focus-within{{border-color:var(--accent)}}
textarea{{display:block;width:100%;resize:none;padding:8px 10px;font:inherit;color:var(--text);background:none;border:0;outline:none}}
textarea::placeholder{{color:var(--tertiary)}}
.row{{display:flex;align-items:center;justify-content:space-between;gap:8px;padding:0 2px 2px 8px}}
label{{display:flex;align-items:center;gap:4px;min-width:0;color:var(--secondary);font-size:12px}}
select{{min-width:0;max-width:100%;min-height:28px;font:inherit;color:var(--text);background:none;border:0;border-radius:6px;padding:0 2px;cursor:pointer}}
select:hover{{background:var(--hover)}}
button,.button{{display:inline-flex;align-items:center;justify-content:center;min-height:30px;padding:0 12px;font:inherit;font-size:13px;font-weight:500;color:var(--text);background:var(--card);border:1px solid var(--stroke-strong);border-radius:8px;cursor:pointer;text-decoration:none}}
button:hover,.button:hover{{background:var(--hover)}}
.send{{flex:none;width:32px;height:32px;padding:0;border:0;border-radius:50%;background:var(--text);color:var(--card)}}
.send:hover{{background:var(--text);opacity:.85}}
.icon{{display:block;width:16px;height:16px}}
:focus-visible{{outline:2px solid var(--accent);outline-offset:2px}}
@media(max-width:600px){{
  button,.button,select{{min-height:44px}}
  .send{{width:44px;height:44px}}
  textarea{{font-size:16px}}
}}
</style></head><body>{body}</body></html>"#
    );
    let mut response = Response::new(Full::new(Bytes::from(html)));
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

#[cfg(test)]
mod tests {
    use herder_protocol::{
        ArtifactVersion, Attachment, AttachmentData, AttachmentId, Bytes as FileBytes, DeviceId,
        FILE_MEDIA_TYPE, PersonId, Role, SessionId,
    };
    use http_body_util::BodyExt;

    use super::*;
    use crate::auth::Auth;
    use crate::auth::authenticator;
    use crate::auth::browser::{BrowserLogins, Claim};

    const ORIGIN: &str = "https://hub.example.test";
    const HOSTNAME: &str = "hub.example.test";

    struct Hub {
        chat: Chat,
        browsers: Arc<BrowserLogins>,
        alice: PersonId,
        bob: PersonId,
        laptop: HostId,
        artifact: ArtifactId,
        first: ArtifactVersionId,
        _dir: tempfile::TempDir,
    }

    fn id() -> String {
        ulid::Ulid::generate().to_string()
    }

    async fn publish(
        artifacts: &Artifacts,
        artifact: &ArtifactId,
        base: Option<&ArtifactVersionId>,
    ) -> ArtifactVersionId {
        publish_file(artifacts, artifact, base, "Report", b"<p>").await
    }

    async fn publish_file(
        artifacts: &Artifacts,
        artifact: &ArtifactId,
        base: Option<&ArtifactVersionId>,
        title: &str,
        data: &[u8],
    ) -> ArtifactVersionId {
        let version = ArtifactVersionId::new(id());
        artifacts
            .publish(
                HostId::new("author-host"),
                ArtifactVersion {
                    artifact_id: artifact.clone(),
                    version_id: version.clone(),
                    base_version_id: base.cloned(),
                },
                title.to_owned(),
                AttachmentData {
                    session_id: SessionId::new("author"),
                    attachment: Attachment {
                        attachment_id: AttachmentId::new(id()),
                        media_type: FILE_MEDIA_TYPE.to_owned(),
                        size: data.len() as u64,
                        name: Some("page.html".to_owned()),
                    },
                    data: FileBytes(data.to_vec()),
                },
                false,
            )
            .await
            .unwrap();
        version
    }

    /// A hub with an artifact, Alice (owner) and Bob (member), both editing on Alice's
    /// online laptop.
    async fn hub() -> Hub {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("db")).unwrap();
        let auth = Arc::new(Auth::open(root).unwrap());
        let (_, alice) = authenticator::enroll_known(&auth, "alice", Role::Owner, "alice-phone");
        let (_, bob) = authenticator::enroll_known(&auth, "bob", Role::Member, "bob-phone");
        let (alice, bob) = (alice.person_id.unwrap(), bob.person_id.unwrap());
        let browsers = Arc::new(BrowserLogins::open(root).unwrap());
        let url = url::Url::parse(&format!("{ORIGIN}/")).unwrap();
        let artifacts = Arc::new(
            Artifacts::open(
                root,
                Arc::new(object_store::memory::InMemory::new()),
                url.clone(),
                None,
            )
            .unwrap(),
        );
        let artifact = ArtifactId::new(id());
        let first = publish(&artifacts, &artifact, None).await;
        let edits = Arc::new(
            Edits::open(
                root,
                tokio::sync::watch::channel(Some(Arc::clone(&artifacts))).1,
            )
            .unwrap(),
        );
        let laptop = HostId::new("laptop-id");
        // The connection's queue is dropped: these tests look at what the hub keeps.
        drop(edits.connect(&laptop));
        edits
            .set_editors(&laptop, vec![alice.clone(), bob.clone()])
            .unwrap();
        let mut store = HubStore::open(root.join("hub.db")).unwrap();
        store
            .bind(
                &DeviceId::new("laptop-device"),
                &laptop,
                "Laptop",
                None,
                &[],
            )
            .unwrap();
        Hub {
            chat: Chat {
                edits,
                artifacts,
                sign_in: Arc::new(SignIn::new(Arc::clone(&browsers), auth, &url)),
                store: Arc::new(Mutex::new(store)),
            },
            browsers,
            alice,
            bob,
            laptop,
            artifact,
            first,
            _dir: dir,
        }
    }

    /// A browser signed in as `person`, by its cookie header.
    fn signed_in(hub: &Hub, person: &PersonId) -> String {
        let now = Timestamp::now();
        let started = hub.browsers.start(HOSTNAME, "Safari", now).unwrap();
        hub.browsers
            .approve(&started.code, person, HOSTNAME, started.expires_at, now)
            .unwrap();
        match hub.browsers.claim(&started.claim, now).unwrap() {
            Claim::Signed { cookie, .. } => format!("__Host-herder-session={cookie}"),
            Claim::Waiting { .. } => panic!("not approved"),
        }
    }

    async fn get(hub: &Hub, cookie: Option<&str>, query: &str) -> (StatusCode, String) {
        let mut headers = HeaderMap::new();
        if let Some(cookie) = cookie {
            headers.insert("cookie", HeaderValue::from_str(cookie).unwrap());
        }
        let response = hub
            .chat
            .respond(&Method::GET, hub.artifact.as_str(), query, &headers, b"")
            .await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn post(
        hub: &Hub,
        cookie: Option<&str>,
        origin: &str,
        form: &[(&str, &str)],
    ) -> (StatusCode, String) {
        let mut headers = HeaderMap::new();
        headers.insert("origin", HeaderValue::from_str(origin).unwrap());
        if let Some(cookie) = cookie {
            headers.insert("cookie", HeaderValue::from_str(cookie).unwrap());
        }
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let response = hub
            .chat
            .respond(
                &Method::POST,
                hub.artifact.as_str(),
                "",
                &headers,
                body.as_bytes(),
            )
            .await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// Under `no-referrer`, Chromium sends `Origin: null` with the panel's form posts, so
    /// every request failed `same_origin` in a real browser.
    #[test]
    fn the_panel_keeps_the_origin_on_its_form_posts() {
        assert_eq!(page("", false).headers()["referrer-policy"], "same-origin");
    }

    #[tokio::test]
    async fn only_a_signed_in_browser_of_this_origin_asks_and_each_person_sees_their_own() {
        let hub = hub().await;
        let (alice, bob) = (signed_in(&hub, &hub.alice), signed_in(&hub, &hub.bob));
        let first = hub.first.as_str();
        let send = [
            ("action", "send"),
            ("text", "Make the <title> bigger"),
            ("base", first),
            ("host", hub.laptop.as_str()),
        ];

        // Signed out, the panel only offers to sign in, and posts change nothing.
        let (status, page) = get(&hub, None, "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("href='/sign-in'"));
        assert!(!page.contains("<textarea"));
        assert_eq!(
            post(&hub, None, ORIGIN, &send).await.0,
            StatusCode::FORBIDDEN
        );
        // Another site, or a preview's opaque origin, cannot post with Alice's cookie.
        for origin in ["https://evil.example", "null"] {
            let (status, _) = post(&hub, Some(&alice), origin, &send).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        }
        assert!(hub.chat.edits.list(&hub.alice, &hub.artifact).is_empty());

        // Alice asks on her laptop; the panel shows her request, escaped, and reloads.
        let (_, page) = get(&hub, Some(&alice), "").await;
        assert!(page.contains("<option value='laptop-id' selected>Laptop</option>"));
        let (status, _) = post(&hub, Some(&alice), ORIGIN, &send).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let edits = hub.chat.edits.list(&hub.alice, &hub.artifact);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].host_id, hub.laptop);
        let (_, page) = get(&hub, Some(&alice), "").await;
        assert!(page.contains("Make the &lt;title&gt; bigger"));
        assert!(page.contains("Sending to Laptop"));
        assert!(page.contains("http-equiv='refresh'"));

        // Bob sees none of it, and cannot cancel it.
        let (_, page) = get(&hub, Some(&bob), "").await;
        assert!(!page.contains("bigger"));
        assert!(!page.contains("http-equiv='refresh'"));
        let edit = edits[0].edit_id.as_str();
        let (status, page) = post(
            &hub,
            Some(&bob),
            ORIGIN,
            &[("action", "cancel"), ("edit", edit)],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("No such artifact or edit"));
        assert!(hub.chat.edits.list(&hub.alice, &hub.artifact)[0].open());

        // Alice can.
        let (status, _) = post(
            &hub,
            Some(&alice),
            ORIGIN,
            &[("action", "cancel"), ("edit", edit)],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let (_, page) = get(&hub, Some(&alice), "").await;
        assert!(page.contains("Cancelled"));
        assert!(!page.contains("http-equiv='refresh'"));
    }

    #[tokio::test]
    async fn an_old_version_offers_edit_latest_and_a_lost_race_offers_retry_on_latest() {
        let hub = hub().await;
        let alice = signed_in(&hub, &hub.alice);
        let first = hub.first.clone();
        let edit = hub
            .chat
            .edits
            .request(&hub.alice, &hub.artifact, &first, None, "Darker")
            .await
            .unwrap();
        let second = publish(&hub.chat.artifacts, &hub.artifact, Some(&first)).await;

        // Seen from the first version, the panel sends people to the latest.
        let (_, page) = get(&hub, Some(&alice), &format!("v={first}")).await;
        assert!(page.contains("You're viewing version 1"));
        assert!(page.contains(&format!("href='/a/{}?chat'", hub.artifact)));
        assert!(!page.contains("<textarea"));
        let (_, page) = get(&hub, Some(&alice), &format!("v={second}")).await;
        assert!(page.contains("<textarea"));

        // A message written against the first version keeps its text for a retry.
        let (status, page) = post(
            &hub,
            Some(&alice),
            ORIGIN,
            &[
                ("action", "send"),
                ("text", "Lighter"),
                ("base", first.as_str()),
                ("host", ""),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("A newer version was published"));
        assert!(page.contains(&format!("name='base' value='{second}'")));
        assert!(page.contains("name='text' value='Lighter'"));

        // The edit that lost the race retries on the latest version, on the same host.
        let (session, version) = (
            SessionId::new("edit-session"),
            ArtifactVersion {
                artifact_id: hub.artifact.clone(),
                version_id: ArtifactVersionId::new(id()),
                base_version_id: Some(first.clone()),
            },
        );
        hub.chat
            .edits
            .status(
                &hub.laptop,
                &edit.edit_id,
                herder_protocol::ArtifactEditStatus::Started {
                    session_id: session.clone(),
                },
            )
            .unwrap();
        hub.chat
            .edits
            .authorize(&hub.laptop, &edit.edit_id, &version, &session)
            .unwrap();
        hub.chat
            .edits
            .published(
                &edit.edit_id,
                &version.version_id,
                Err(herder_protocol::ArtifactPublishRefusal::Conflict),
            )
            .unwrap();
        let (_, page) = get(&hub, Some(&alice), "").await;
        assert!(page.contains("Another change landed first"));
        assert!(page.contains("Retry on latest"));
        let (status, _) = post(
            &hub,
            Some(&alice),
            ORIGIN,
            &[("action", "retry"), ("edit", edit.edit_id.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let edits = hub.chat.edits.list(&hub.alice, &hub.artifact);
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[1].base_version_id, second);
        assert_eq!(edits[1].request, "Darker");
        assert_eq!(edits[1].host_id, hub.laptop);
    }

    #[tokio::test]
    async fn the_viewer_offers_the_chat_only_to_a_signed_in_browser() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let hub = hub().await;
        let cookie = signed_in(&hub, &hub.alice);
        let Hub {
            chat,
            artifact,
            _dir,
            ..
        } = hub;
        let state = Arc::new(super::super::web::WebState::default());
        state
            .artifacts
            .send_replace(Some(Arc::clone(&chat.artifacts)));
        state.set_pages(Some(Arc::new(chat)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(super::super::web::serve(listener, state, shutdown.clone()));
        let artifact = artifact.as_str();
        let viewer = |cookie: Option<String>| async move {
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            let cookie = cookie.map_or_else(String::new, |cookie| format!("Cookie: {cookie}\r\n"));
            let request =
                format!("GET /a/{artifact}?chat HTTP/1.1\r\nHost: {HOSTNAME}\r\n{cookie}\r\n");
            socket.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).await.unwrap();
            response
        };
        let signed_out = viewer(None).await;
        assert!(signed_out.starts_with("HTTP/1.1 200"));
        assert!(!signed_out.contains("aria-label='Chat'"));
        assert!(!signed_out.contains("/chat'"));
        let signed_in = viewer(Some(cookie)).await;
        assert!(signed_in.contains("aria-label='Hide chat'"));
        assert!(signed_in.contains(&format!("src='/a/{artifact}/chat'")));
        shutdown.cancel();
        task.await.unwrap();
    }

    /// Serves an artifact with three versions and a chat history, for screenshots of the
    /// viewer, until the process is killed. `$VIEWER_FIXTURE` names an HTML file to publish;
    /// each version appends a comment to it.
    #[tokio::test]
    #[ignore = "run by hand for screenshots"]
    async fn serve_viewer_fixture() {
        let html = std::env::var("VIEWER_FIXTURE")
            .map(|path| std::fs::read(path).unwrap())
            .unwrap_or_else(|_| b"<p>".to_vec());
        let hub = hub().await;
        let (alice, artifact) = (hub.alice.clone(), hub.artifact.clone());
        let title = "Weekly signups dashboard";
        let mut versions = vec![
            hub.first.clone(),
            publish_file(
                &hub.chat.artifacts,
                &artifact,
                Some(&hub.first),
                title,
                &html,
            )
            .await,
        ];
        for (ask, reply, running) in [
            (
                "Make the chart taller",
                "The chart is now 320 px tall.",
                false,
            ),
            (
                "Use a softer palette",
                "Switched the bars to a muted blue.",
                false,
            ),
            ("Add a legend under the chart", "", true),
        ] {
            let base = versions.last().unwrap().clone();
            let edit = hub
                .chat
                .edits
                .request(&alice, &artifact, &base, None, ask)
                .await
                .unwrap();
            let session = SessionId::new(id());
            let started = herder_protocol::ArtifactEditStatus::Started {
                session_id: session.clone(),
            };
            hub.chat
                .edits
                .status(&hub.laptop, &edit.edit_id, started)
                .unwrap();
            if running {
                break;
            }
            let mut data = html.clone();
            data.extend_from_slice(format!("\n<!-- {ask} -->\n").as_bytes());
            let next =
                publish_file(&hub.chat.artifacts, &artifact, Some(&base), title, &data).await;
            hub.chat
                .edits
                .published(&edit.edit_id, &next, Ok(()))
                .unwrap();
            let finished = herder_protocol::ArtifactEditStatus::Finished {
                reply: Some(reply.to_owned()),
            };
            hub.chat
                .edits
                .status(&hub.laptop, &edit.edit_id, finished)
                .unwrap();
            versions.push(next);
        }
        let cookie = signed_in(&hub, &alice);
        let bob = signed_in(&hub, &hub.bob);
        let now = Timestamp::now();
        let claim = hub
            .browsers
            .start(HOSTNAME, "Safari on macOS", now)
            .unwrap();
        let Hub { chat, _dir, .. } = hub;
        let state = Arc::new(super::super::web::WebState::default());
        state
            .artifacts
            .send_replace(Some(Arc::clone(&chat.artifacts)));
        state.set_pages(Some(Arc::new(chat)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        println!(
            "viewer fixture: {}",
            serde_json::json!({
                "origin": format!("http://{}", listener.local_addr().unwrap()),
                "artifact": artifact.as_str(),
                "versions": versions.iter().map(ArtifactVersionId::as_str).collect::<Vec<_>>(),
                "cookie": cookie,
                "bob": bob,
                "claim": format!("__Host-herder-sign-in={}", claim.claim),
            })
        );
        super::super::web::serve(listener, state, tokio_util::sync::CancellationToken::new()).await;
    }
}
