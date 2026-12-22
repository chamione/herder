//! What the client core has of the browser it runs in, on wasm32: a WebSocket as a byte
//! stream, and IndexedDB to keep the profile in.
//!
//! The browser's only transport is a WebSocket, so a browser reaches a machine at a `wss://`
//! address of it or of its hub ([`crate::tunnel`]). Its binary frames carry the client's
//! ordinary connection: TLS pinning the daemon's certificate and presenting the device's,
//! the WebSocket and the hello, as through a tunnel from the apps.
//!
//! The profile, with each machine's device key, is one JSON document in the IndexedDB
//! database named after the config dir, for the web app's origin ([`crate::profile`]).

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use js_sys::{ArrayBuffer, Promise, Uint8Array};
use send_wrapper::SendWrapper;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    BinaryType, CloseEvent, IdbDatabase, IdbFactory, IdbRequest, IdbTransactionMode, MessageEvent,
    WebSocket,
};

/// What a browser WebSocket's handlers hand its reader.
enum Incoming {
    Data(Vec<u8>),
    /// The socket closed, cleanly when `None`.
    Closed(Option<String>),
}

/// A browser WebSocket to a `wss://` (or `ws://`) URL whose binary frames carry a byte
/// stream, read and written as one, as [`crate::tunnel::Frames`] carries one natively.
pub(crate) struct Socket(SendWrapper<Open>);

struct Open {
    ws: WebSocket,
    incoming: mpsc::UnboundedReceiver<Incoming>,
    /// What is left of the frame read last.
    read: Vec<u8>,
    at: usize,
    /// The handlers, kept for as long as the browser may call them.
    _handlers: Handlers,
}

struct Handlers {
    ws: WebSocket,
    _message: Closure<dyn FnMut(MessageEvent)>,
    _close: Closure<dyn FnMut(CloseEvent)>,
    _error: Closure<dyn FnMut(web_sys::Event)>,
    _open: Closure<dyn FnMut(web_sys::Event)>,
}

impl Drop for Handlers {
    /// Closes the socket, and leaves the browser nothing of ours to call.
    fn drop(&mut self) {
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        self.ws.set_onerror(None);
        self.ws.set_onopen(None);
        let _ = self.ws.close();
    }
}

impl Socket {
    /// Opens a WebSocket to `url`, once the browser says it is open.
    pub(crate) async fn connect(url: &str) -> anyhow::Result<Self> {
        SendWrapper::new(Self::connect_here(url)).await
    }

    async fn connect_here(url: &str) -> anyhow::Result<Self> {
        let ws = WebSocket::new(url).map_err(|err| anyhow::anyhow!("{url}: {}", text(&err)))?;
        ws.set_binary_type(BinaryType::Arraybuffer);
        let (sender, incoming) = mpsc::unbounded_channel();
        let (opened, open) = oneshot::channel::<Result<(), String>>();
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Some(opened)));
        let on_message = {
            let sender = sender.clone();
            Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
                if let Ok(buffer) = event.data().dyn_into::<ArrayBuffer>() {
                    let _ = sender.send(Incoming::Data(Uint8Array::new(&buffer).to_vec()));
                } else {
                    let _ = sender.send(Incoming::Closed(Some(
                        "a tunnel carries binary frames only".to_owned(),
                    )));
                }
            })
        };
        let on_close = {
            let (sender, opened) = (sender.clone(), opened.clone());
            Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
                let why = (!event.was_clean())
                    .then(|| format!("the WebSocket closed with code {}", event.code()));
                if let Some(opened) = opened.borrow_mut().take() {
                    let _ = opened.send(Err(why
                        .clone()
                        .unwrap_or_else(|| "the WebSocket closed before it opened".to_owned())));
                }
                let _ = sender.send(Incoming::Closed(why));
            })
        };
        let on_error = {
            let (sender, opened) = (sender, opened.clone());
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
                // The browser says no more of why, by design.
                let why = "the browser could not keep the WebSocket open".to_owned();
                if let Some(opened) = opened.borrow_mut().take() {
                    let _ = opened.send(Err(why.clone()));
                }
                let _ = sender.send(Incoming::Closed(Some(why)));
            })
        };
        let on_open = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            if let Some(opened) = opened.borrow_mut().take() {
                let _ = opened.send(Ok(()));
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        let handlers = Handlers {
            ws: ws.clone(),
            _message: on_message,
            _close: on_close,
            _error: on_error,
            _open: on_open,
        };
        match open.await {
            Ok(Ok(())) => {}
            Ok(Err(why)) => anyhow::bail!("{url}: {why}"),
            Err(_) => anyhow::bail!("{url}: the WebSocket went away before it opened"),
        }
        Ok(Self(SendWrapper::new(Open {
            ws,
            incoming,
            read: Vec::new(),
            at: 0,
            _handlers: handlers,
        })))
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let open = &mut *self.0;
        loop {
            if open.at < open.read.len() {
                let n = (open.read.len() - open.at).min(buf.remaining());
                buf.put_slice(&open.read[open.at..open.at + n]);
                open.at += n;
                return Poll::Ready(Ok(()));
            }
            match open.incoming.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Incoming::Data(data))) => {
                    open.read = data;
                    open.at = 0;
                }
                Poll::Ready(Some(Incoming::Closed(None)) | None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Incoming::Closed(Some(why)))) => {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::ConnectionReset, why)));
                }
            }
        }
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.0.ws.ready_state() != WebSocket::OPEN {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        // The browser copies the bytes before it returns, and buffers what the network has
        // not taken yet.
        match self.0.ws.send_with_u8_array(buf) {
            Ok(()) => Poll::Ready(Ok(buf.len())),
            Err(err) => Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, text(&err)))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let _ = self.0.ws.close();
        Poll::Ready(Ok(()))
    }
}

/// What a JavaScript error says.
fn text(value: &JsValue) -> String {
    if let Some(err) = value.dyn_ref::<js_sys::Error>() {
        return String::from(err.message());
    }
    value.as_string().unwrap_or_else(|| format!("{value:?}"))
}

/// The one object store of a profile's database, holding its documents by name.
const STORE: &str = "profile";

/// The IndexedDB of the page or the worker the client runs in.
fn factory() -> Result<IdbFactory, String> {
    let global = js_sys::global();
    let factory = if let Some(window) = global.dyn_ref::<web_sys::Window>() {
        window.indexed_db()
    } else if let Some(worker) = global.dyn_ref::<web_sys::WorkerGlobalScope>() {
        worker.indexed_db()
    } else {
        return Err("this browser context has no IndexedDB".to_owned());
    };
    factory
        .map_err(|err| text(&err))?
        .ok_or_else(|| "this browser keeps no IndexedDB here, as in a private window".to_owned())
}

/// Waits for `request`, and takes its result.
async fn done(request: &IdbRequest) -> Result<JsValue, String> {
    // The browser fires a request's events in a later task, so they are not missed here.
    let promise = Promise::new(&mut |resolve, reject| {
        request.set_onsuccess(Some(&resolve));
        request.set_onerror(Some(&reject));
    });
    let settled = JsFuture::from(promise).await;
    request.set_onsuccess(None);
    request.set_onerror(None);
    if settled.is_err() {
        let why = match request.error() {
            Ok(Some(err)) => err.message(),
            _ => "the request failed".to_owned(),
        };
        return Err(why);
    }
    request.result().map_err(|err| text(&err))
}

/// The database `name`, created with its store the first time.
async fn database(name: &str) -> Result<IdbDatabase, String> {
    let open = factory()?
        .open_with_u32(name, 1)
        .map_err(|err| text(&err))?;
    let creating = open.clone();
    let upgrade = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
        if let Ok(db) = creating.result() {
            // Version 1 is the first, so there is no store yet.
            let _ = db
                .unchecked_into::<IdbDatabase>()
                .create_object_store(STORE);
        }
    });
    open.set_onupgradeneeded(Some(upgrade.as_ref().unchecked_ref()));
    let opened = done(&open).await;
    open.set_onupgradeneeded(None);
    drop(upgrade);
    opened.map(JsCast::unchecked_into)
}

/// The document `key` of the database `name`; `None` when there is none yet.
pub(crate) async fn load(name: &str, key: &str) -> Result<Option<String>, String> {
    SendWrapper::new(load_here(name, key)).await
}

async fn load_here(name: &str, key: &str) -> Result<Option<String>, String> {
    let db = database(name).await?;
    let request = db
        .transaction_with_str(STORE)
        .and_then(|tx| tx.object_store(STORE))
        .and_then(|store| store.get(&JsValue::from_str(key)))
        .map_err(|err| text(&err))?;
    let value = done(&request).await;
    db.close();
    Ok(value?.as_string())
}

/// Replaces the document `key` of the database `name` with `value`.
pub(crate) async fn save(name: &str, key: &str, value: &str) -> Result<(), String> {
    SendWrapper::new(save_here(name, key, value)).await
}

async fn save_here(name: &str, key: &str, value: &str) -> Result<(), String> {
    let db = database(name).await?;
    let request = db
        .transaction_with_str_and_mode(STORE, IdbTransactionMode::Readwrite)
        .and_then(|tx| tx.object_store(STORE))
        .and_then(|store| store.put_with_key(&JsValue::from_str(value), &JsValue::from_str(key)))
        .map_err(|err| text(&err))?;
    let saved = done(&request).await;
    db.close();
    saved.map(drop)
}
