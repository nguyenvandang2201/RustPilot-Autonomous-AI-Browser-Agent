//! The one WebSocket of the page. It reconnects by itself and then subscribes again from
//! the last event each task has seen, so a page never misses or repeats an event.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use js_sys::{ArrayBuffer, Uint8Array};
use rp_core::TaskId;
use rp_protocol::{ClientMsg, ServerMsg, TaskSummary, decode_frame};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::Closure;
use web_sys::{BinaryType, MessageEvent, WebSocket};

/// What a task's page receives.
pub enum Incoming<'a> {
    Msg(&'a ServerMsg),
    /// A live-view picture (JPEG).
    Frame(&'a [u8]),
}

pub type Handler = Rc<dyn Fn(Incoming<'_>)>;
pub type Watcher = Rc<dyn Fn(&TaskSummary)>;

struct Sub {
    id: u64,
    last_seq: u64,
    handler: Handler,
}

#[derive(Default)]
struct Socket {
    ws: Option<WebSocket>,
    open: bool,
    subs: HashMap<TaskId, Sub>,
    watchers: HashMap<u64, Watcher>,
    next_id: u64,
    /// Failed connection attempts in a row, for the back-off.
    failures: u32,
    /// The callbacks of the current connection, dropped with it.
    callbacks: Vec<Box<dyn std::any::Any>>,
}

thread_local! {
    static SOCKET: RefCell<Socket> = RefCell::new(Socket::default());
}

fn with<R>(f: impl FnOnce(&mut Socket) -> R) -> R {
    SOCKET.with(|s| f(&mut s.borrow_mut()))
}

fn log(msg: &str) {
    web_sys::console::warn_1(&JsValue::from_str(msg));
}

fn send_now(ws: &WebSocket, msg: &ClientMsg) {
    if let Ok(json) = serde_json::to_string(msg)
        && let Err(e) = ws.send_with_str(&json)
    {
        log(&format!("socket send failed: {e:?}"));
    }
}

/// Sends a message if the socket is open (control, takeover, input).
pub fn send(msg: &ClientMsg) {
    let ws = with(|s| if s.open { s.ws.clone() } else { None });
    if let Some(ws) = ws {
        send_now(&ws, msg);
    }
}

fn connect() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let location = window.location();
    let url = rp_web_url(
        &location.protocol().unwrap_or_default(),
        &location.host().unwrap_or_default(),
    );
    let ws = match WebSocket::new(&url) {
        Ok(ws) => ws,
        Err(e) => {
            log(&format!("cannot open {url}: {e:?}"));
            closed();
            return;
        }
    };
    ws.set_binary_type(BinaryType::Arraybuffer);

    let on_open = Closure::<dyn FnMut()>::new(opened);
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(received);
    let on_close = Closure::<dyn FnMut()>::new(closed);
    ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    with(|s| {
        s.ws = Some(ws);
        s.open = false;
        s.callbacks = vec![Box::new(on_open), Box::new(on_message), Box::new(on_close)];
    });
}

fn rp_web_url(protocol: &str, host: &str) -> String {
    crate::view::ws_url(protocol, host)
}

fn ensure_connected() {
    if with(|s| s.ws.is_none()) {
        connect();
    }
}

fn opened() {
    let (ws, resume, watch) = with(|s| {
        s.open = true;
        s.failures = 0;
        let resume: Vec<_> = s.subs.iter().map(|(id, sub)| (*id, sub.last_seq)).collect();
        (s.ws.clone(), resume, !s.watchers.is_empty())
    });
    let Some(ws) = ws else { return };
    if watch {
        send_now(&ws, &ClientMsg::WatchTasks);
    }
    for (task_id, after_seq) in resume {
        send_now(&ws, &ClientMsg::Subscribe { task_id, after_seq });
    }
}

fn closed() {
    let failures = with(|s| {
        if let Some(ws) = s.ws.take() {
            ws.set_onopen(None);
            ws.set_onmessage(None);
            ws.set_onclose(None);
        }
        s.open = false;
        s.failures = s.failures.saturating_add(1);
        s.failures
    });
    // 0.5 s, 1 s, 2 s, … up to 10 s.
    let delay = (500_i32 << failures.min(5).saturating_sub(1)).min(10_000);
    if let Some(window) = web_sys::window() {
        let retry = Closure::once_into_js(|| {
            let wanted = with(|s| !s.subs.is_empty() || !s.watchers.is_empty());
            if wanted {
                ensure_connected();
            }
        });
        let _ = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(retry.unchecked_ref(), delay);
    }
}

fn received(ev: MessageEvent) {
    let data = ev.data();
    if let Some(buf) = data.dyn_ref::<ArrayBuffer>() {
        let bytes = Uint8Array::new(buf).to_vec();
        if let Some((task, jpeg)) = decode_frame(&bytes) {
            let handler = with(|s| s.subs.get(&task).map(|sub| Rc::clone(&sub.handler)));
            if let Some(h) = handler {
                h(Incoming::Frame(jpeg));
            }
        }
        return;
    }
    let Some(text) = data.as_string() else { return };
    let msg: ServerMsg = match serde_json::from_str(&text) {
        Ok(m) => m,
        Err(e) => {
            log(&format!("unreadable server message: {e}"));
            return;
        }
    };
    match &msg {
        ServerMsg::Event { event } => {
            // Drops what a page has already seen (after subscribing again).
            let handler = with(|s| {
                let sub = s.subs.get_mut(&event.task_id)?;
                if event.seq <= sub.last_seq {
                    return None;
                }
                sub.last_seq = event.seq;
                Some(Rc::clone(&sub.handler))
            });
            if let Some(h) = handler {
                h(Incoming::Msg(&msg));
            }
        }
        ServerMsg::Task { task } => {
            let (watchers, handler) = with(|s| {
                (
                    s.watchers.values().cloned().collect::<Vec<_>>(),
                    s.subs.get(&task.id).map(|sub| Rc::clone(&sub.handler)),
                )
            });
            for w in watchers {
                w(task);
            }
            if let Some(h) = handler {
                h(Incoming::Msg(&msg));
            }
        }
        ServerMsg::Lagged { task_id } => {
            let after = with(|s| s.subs.get(task_id).map(|sub| sub.last_seq));
            if let Some(after_seq) = after {
                send(&ClientMsg::Subscribe {
                    task_id: *task_id,
                    after_seq,
                });
            }
        }
        ServerMsg::Error { message } => log(&format!("server: {message}")),
        ServerMsg::Replayed { task_id, .. }
        | ServerMsg::Takeover { task_id, .. }
        | ServerMsg::Approval { task_id, .. }
        | ServerMsg::ApprovalClosed { task_id, .. }
        | ServerMsg::Highlight { task_id, .. }
        | ServerMsg::Finding { task_id, .. } => {
            let handler = with(|s| s.subs.get(task_id).map(|sub| Rc::clone(&sub.handler)));
            if let Some(h) = handler {
                h(Incoming::Msg(&msg));
            }
        }
    }
}

/// Follows a task from its first event; returns a key for [`unsubscribe`]. A task has one
/// follower: a newer one replaces the older.
pub fn subscribe(task_id: TaskId, handler: Handler) -> u64 {
    let id = with(|s| {
        s.next_id += 1;
        s.subs.insert(
            task_id,
            Sub {
                id: s.next_id,
                last_seq: 0,
                handler,
            },
        );
        s.next_id
    });
    ensure_connected();
    send(&ClientMsg::Subscribe {
        task_id,
        after_seq: 0,
    });
    id
}

pub fn unsubscribe(task_id: TaskId, key: u64) {
    let removed = with(|s| {
        if s.subs.get(&task_id).is_some_and(|sub| sub.id == key) {
            s.subs.remove(&task_id);
            true
        } else {
            false
        }
    });
    if removed {
        send(&ClientMsg::Unsubscribe { task_id });
    }
}

/// Calls `watcher` with every task that changes; returns a key for [`unwatch`].
pub fn watch(watcher: Watcher) -> u64 {
    let (id, first) = with(|s| {
        s.next_id += 1;
        let first = s.watchers.is_empty();
        s.watchers.insert(s.next_id, watcher);
        (s.next_id, first)
    });
    ensure_connected();
    if first {
        send(&ClientMsg::WatchTasks);
    }
    id
}

pub fn unwatch(key: u64) {
    with(|s| s.watchers.remove(&key));
}
