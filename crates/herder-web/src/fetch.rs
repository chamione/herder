//! What a session's parts fetch from its machine: an attachment's bytes, as the page shows them
//! (a `blob:` URL), each fetched once while the session is open; and commands a person signs
//! with their passkey.

use std::collections::HashMap;

use herder_client_core::{Client, Error};
use herder_protocol::{AttachmentId, CommandBody, CommandResult, ErrorCode, HostId, SessionId};
use js_sys::{Array, Uint8Array};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::passkey::Passkeys;

/// An attachment's bytes, as the page has them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched {
    Loading,
    /// A `blob:` URL of the bytes, their media type, and the bytes as text when they are.
    Ready {
        url: String,
        media_type: String,
        text: Option<String>,
    },
    /// Why there are none.
    Missing(String),
}

/// The open session's attachments, each fetched once. Cheap to copy.
#[derive(Clone, Copy)]
pub struct Attachments {
    client: StoredValue<Client>,
    via: StoredValue<HostId>,
    session_id: StoredValue<SessionId>,
    fetched: StoredValue<HashMap<AttachmentId, ArcRwSignal<Fetched>>>,
}

impl Attachments {
    pub fn new(client: Client, via: HostId, session_id: SessionId) -> Self {
        let fetched = StoredValue::new(HashMap::<AttachmentId, ArcRwSignal<Fetched>>::new());
        on_cleanup(move || {
            fetched.try_with_value(|fetched| {
                for signal in fetched.values() {
                    if let Fetched::Ready { url, .. } = signal.get_untracked() {
                        let _ = web_sys::Url::revoke_object_url(&url);
                    }
                }
            });
        });
        Self {
            client: StoredValue::new(client),
            via: StoredValue::new(via),
            session_id: StoredValue::new(session_id),
            fetched,
        }
    }

    /// The attachment `id`, fetched the first time it is asked for.
    pub fn get(&self, id: &AttachmentId) -> ArcRwSignal<Fetched> {
        let key = id.clone();
        if let Some(known) = self.fetched.with_value(|f| f.get(&key).cloned()) {
            return known;
        }
        // Owned by the cache, not by the view that asked first.
        let signal = ArcRwSignal::new(Fetched::Loading);
        self.fetched.update_value(|f| {
            f.insert(key.clone(), signal.clone());
        });
        let command = CommandBody::GetAttachment {
            session_id: self.session_id.get_value(),
            attachment_id: id.clone(),
            preview: false,
        };
        let (client, via) = (self.client.get_value(), self.via.get_value());
        let result = signal.clone();
        spawn_local(async move {
            let fetched = match client.send(via, command).await {
                Ok(CommandResult::Attachment { media_type, data }) => {
                    // Text shows as text, whatever type its machine gives it.
                    let text = std::str::from_utf8(&data.0)
                        .ok()
                        .filter(|text| !text.contains('\0'))
                        .map(|text| text.chars().take(512 * 1024).collect());
                    match blob_url(&data.0, &media_type) {
                        Ok(url) => Fetched::Ready {
                            url,
                            media_type,
                            text,
                        },
                        Err(why) => Fetched::Missing(why),
                    }
                }
                Ok(_) => Fetched::Missing("The machine sent no file.".to_owned()),
                Err(err) => Fetched::Missing(err.to_string()),
            };
            result.set(fetched);
        });
        signal
    }
}

/// A `blob:` URL of `bytes`, of `media_type`.
fn blob_url(bytes: &[u8], media_type: &str) -> Result<String, String> {
    let parts = Array::of1(&Uint8Array::from(bytes));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type(media_type);
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options)
        .map_err(|_| "This browser cannot hold the file.".to_owned())?;
    web_sys::Url::create_object_url_with_blob(&blob)
        .map_err(|_| "This browser cannot hold the file.".to_owned())
}

/// Puts `text` on the clipboard.
pub fn copy(text: &str) {
    if let Some(window) = web_sys::window() {
        let _ = window.navigator().clipboard().write_text(text);
    }
}

/// Sends `command`, one that needs a fresh passkey assertion from a person, to `host`, signed
/// first with `passkeys` over a challenge of `host`'s. The web app's client signs no
/// assertion of its own (it is opened without an authenticator), so unsigned the machine
/// would wait for another device of the person's to approve it. A device that is no person
/// there gets no challenge and sends it as it is.
pub async fn send_signed(
    client: &Client,
    passkeys: &Passkeys,
    host: HostId,
    command: CommandBody,
) -> Result<CommandResult, String> {
    let mut command = command;
    match client
        .send(host.clone(), CommandBody::PasskeyChallenge)
        .await
    {
        Ok(CommandResult::PasskeyChallenge { challenge, .. }) => {
            command.sign(passkeys.sign(challenge).await?);
        }
        Err(Error::Rejected { info }) if info.code == ErrorCode::Forbidden => {}
        Ok(_) => return Err("The machine sent no passkey challenge.".to_owned()),
        Err(err) => return Err(err.to_string()),
    }
    client
        .send(host, command)
        .await
        .map_err(|err| err.to_string())
}

/// `at` as a local time of day, with the date unless it is today.
pub fn time(at: herder_protocol::Timestamp) -> String {
    let millis = (at.as_millisecond()) as f64;
    let date = js_sys::Date::new(&millis.into());
    let today = js_sys::Date::new_0();
    let clock = format!("{:02}:{:02}", date.get_hours(), date.get_minutes());
    if date.to_date_string() == today.to_date_string() {
        clock
    } else {
        format!(
            "{} {clock}",
            String::from(date.to_locale_date_string("default", &js_sys::Object::new().into()))
        )
    }
}
