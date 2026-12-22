//! A person's herder passkey, in the browser: WebAuthn's `navigator.credentials`, for the
//! relying party `herder.sh` (`PASSKEY_RP_ID`), which only a `herder.sh` page may use. The same
//! passkeys the apps use, synced by iCloud Keychain or a password manager.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use herder_protocol::{
    HostId, PasskeyAssertion, PasskeyChallenge, PasskeyCreation, PasskeyRegistration,
};
use js_sys::{Array, Function, Object, Reflect, Uint8Array};
use send_wrapper::SendWrapper;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

/// What signing or creating a passkey gives, once the person confirms.
pub type Pending<T> = Pin<Box<dyn Future<Output = Result<T, String>>>>;

type Sign = dyn Fn(PasskeyChallenge) -> Pending<PasskeyAssertion> + Send + Sync;
type Create = dyn Fn(PasskeyCreation, String) -> Pending<PasskeyRegistration> + Send + Sync;

/// How the app signs a machine's challenge and creates a new passkey: the browser's WebAuthn
/// ([`Passkeys::browser`]), or what a test gives ([`Passkeys::new`]).
#[derive(Clone)]
pub struct Passkeys {
    sign: Arc<Sign>,
    create: Arc<Create>,
}

impl Passkeys {
    /// The browser's passkeys for `herder.sh`, asking for user verification, which every
    /// machine requires.
    pub fn browser() -> Self {
        Self::new(
            |challenge| Box::pin(assert(challenge)),
            |creation, name| Box::pin(create(creation, name)),
        )
    }

    /// Passkeys that sign with `sign` and create with `create`.
    pub fn new(
        sign: impl Fn(PasskeyChallenge) -> Pending<PasskeyAssertion> + Send + Sync + 'static,
        create: impl Fn(PasskeyCreation, String) -> Pending<PasskeyRegistration> + Send + Sync + 'static,
    ) -> Self {
        Self {
            sign: Arc::new(sign),
            create: Arc::new(create),
        }
    }

    /// Signs `challenge` with one of the person's passkeys.
    pub async fn sign(&self, challenge: PasskeyChallenge) -> Result<PasskeyAssertion, String> {
        (self.sign)(challenge).await
    }

    /// Creates a new passkey for `name` from a machine's `creation`.
    pub async fn create(
        &self,
        creation: PasskeyCreation,
        name: String,
    ) -> Result<PasskeyRegistration, String> {
        (self.create)(creation, name).await
    }
}

/// The client core's [`Authenticator`](herder_client_core::Authenticator) over the person's
/// passkeys: a command a machine wants a fresh assertion for, such as opening a terminal, asks
/// for the passkey and is sent again with it.
impl herder_client_core::Authenticator for Passkeys {
    fn assert(&self, _: HostId, challenge: PasskeyChallenge) -> herder_client_core::Assertion {
        let passkeys = self.clone();
        // The browser's promise is not `Send`; the page has one thread, so it never moves.
        Box::pin(SendWrapper::new(async move {
            passkeys
                .sign(challenge)
                .await
                .map_err(|message| herder_client_core::Error::Local { message })
        }))
    }
}

/// `navigator.credentials.get` over `challenge`.
async fn assert(challenge: PasskeyChallenge) -> Result<PasskeyAssertion, String> {
    let public_key = Object::new();
    set(&public_key, "challenge", &bytes(&challenge.challenge)?)?;
    set(&public_key, "rpId", &challenge.rp_id.as_str().into())?;
    set(&public_key, "userVerification", &"required".into())?;
    let allowed = Array::new();
    for id in &challenge.allow_credentials {
        allowed.push(&descriptor(id)?);
    }
    set(&public_key, "allowCredentials", &allowed)?;
    let options = Object::new();
    set(&options, "publicKey", &public_key)?;
    let promise = credentials()?
        .get_with_options(options.unchecked_ref())
        .map_err(failure)?;
    json(JsFuture::from(promise).await.map_err(failure)?)
}

/// `navigator.credentials.create` from `creation`, a resident ES256 key named `name`.
async fn create(creation: PasskeyCreation, name: String) -> Result<PasskeyRegistration, String> {
    let rp = Object::new();
    set(&rp, "id", &creation.rp_id.as_str().into())?;
    set(&rp, "name", &"herder".into())?;
    let user = Object::new();
    set(&user, "id", &bytes(&creation.user_handle)?)?;
    set(&user, "name", &name.as_str().into())?;
    set(&user, "displayName", &name.as_str().into())?;
    let es256 = Object::new();
    set(&es256, "type", &"public-key".into())?;
    set(&es256, "alg", &JsValue::from(-7))?;
    let selection = Object::new();
    // Machines sign you in without naming you first, so the passkey must hold who you are.
    set(&selection, "residentKey", &"required".into())?;
    set(&selection, "requireResidentKey", &JsValue::TRUE)?;
    set(&selection, "userVerification", &"required".into())?;
    let public_key = Object::new();
    set(&public_key, "rp", &rp)?;
    set(&public_key, "user", &user)?;
    set(&public_key, "challenge", &bytes(&creation.challenge)?)?;
    set(&public_key, "pubKeyCredParams", &Array::of1(&es256))?;
    set(&public_key, "authenticatorSelection", &selection)?;
    set(&public_key, "attestation", &"none".into())?;
    let options = Object::new();
    set(&options, "publicKey", &public_key)?;
    let promise = credentials()?
        .create_with_options(options.unchecked_ref())
        .map_err(failure)?;
    json(JsFuture::from(promise).await.map_err(failure)?)
}

fn credentials() -> Result<web_sys::CredentialsContainer, String> {
    let window = web_sys::window().ok_or("This page has no window.")?;
    Ok(window.navigator().credentials())
}

/// A credential as `PublicKeyCredential.toJSON()` encodes it, read as `T`.
fn json<T: serde::de::DeserializeOwned>(credential: JsValue) -> Result<T, String> {
    if credential.is_null() || credential.is_undefined() {
        return Err("No passkey was chosen.".to_owned());
    }
    let to_json: Function = Reflect::get(&credential, &"toJSON".into())
        .ok()
        .and_then(|f| f.dyn_into().ok())
        .ok_or("This browser cannot use passkeys: update it.")?;
    let encoded = to_json.call0(&credential).map_err(failure)?;
    let text = js_sys::JSON::stringify(&encoded).map_err(failure)?;
    serde_json::from_str(&String::from(text)).map_err(|err| format!("The passkey's answer: {err}"))
}

/// A credential id as `allowCredentials` takes it.
fn descriptor(id: &str) -> Result<JsValue, String> {
    let descriptor = Object::new();
    set(&descriptor, "type", &"public-key".into())?;
    set(&descriptor, "id", &bytes(id)?)?;
    Ok(descriptor.into())
}

/// base64url `text` as the bytes WebAuthn takes.
fn bytes(text: &str) -> Result<JsValue, String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .map_err(|_| "The machine sent a challenge that is not base64url.".to_owned())?;
    Ok(Uint8Array::from(bytes.as_slice()).into())
}

fn set(object: &Object, key: &str, value: &JsValue) -> Result<(), String> {
    Reflect::set(object, &key.into(), value)
        .map(drop)
        .map_err(failure)
}

/// What the browser's error says, in the app's words where it is a common one.
fn failure(err: JsValue) -> String {
    let name = Reflect::get(&err, &"name".into())
        .ok()
        .and_then(|name| name.as_string())
        .unwrap_or_default();
    match &*name {
        "NotAllowedError" => "The passkey prompt was closed, or timed out. Try again.".to_owned(),
        "SecurityError" => {
            "Passkeys for herder.sh work only on herder.sh: open https://herder.sh/app/.".to_owned()
        }
        "InvalidStateError" => "This passkey is already on this machine.".to_owned(),
        _ => Reflect::get(&err, &"message".into())
            .ok()
            .and_then(|message| message.as_string())
            .unwrap_or_else(|| format!("{err:?}")),
    }
}
