use dioxus::prelude::*;
use dioxus_core::{current_scope_id, Runtime, RuntimeGuard};
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use uncloud_common::ServerEvent;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::{EventSource, MessageEvent};

use super::api;

type Handler = RefCell<Box<dyn FnMut(ServerEvent)>>;

/// One component's interest in server events.
struct Subscriber {
    handler: Handler,
    runtime: Rc<Runtime>,
    scope: ScopeId,
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        disconnect_if_unused();
    }
}

/// The JS side of the connection. Closing it on drop stops the callbacks.
struct SseConnection {
    source: EventSource,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
}

impl Drop for SseConnection {
    fn drop(&mut self) {
        self.source.close();
    }
}

thread_local! {
    static SUBSCRIBERS: RefCell<Vec<Weak<Subscriber>>> = const { RefCell::new(Vec::new()) };
    static CONNECTION: RefCell<Option<SseConnection>> = const { RefCell::new(None) };
}

/// Calls `on_event` for every server event while the component is mounted.
///
/// All components share one connection. Browsers allow only six per server over
/// HTTP/1.1, across all tabs, and an event stream occupies one for good.
pub fn use_events<F>(on_event: F)
where
    F: FnMut(ServerEvent) + 'static,
{
    // The hook owns the only strong reference, so the subscription ends when
    // the component goes away. A later event must not reach its handler, which
    // captures signals that no longer exist by then.
    let subscriber = use_hook(|| {
        Rc::new(Subscriber {
            handler: RefCell::new(Box::new(|_: ServerEvent| {})),
            runtime: Runtime::current(),
            scope: current_scope_id(),
        })
    });

    // Replaced on every render, so that captured values are current.
    *subscriber.handler.borrow_mut() = Box::new(on_event);

    use_effect(move || {
        SUBSCRIBERS.with_borrow_mut(|all| {
            let this = Rc::downgrade(&subscriber);
            if !all.iter().any(|other| other.ptr_eq(&this)) {
                all.push(this);
            }
        });
        connect();
    });
}

fn connect() {
    CONNECTION.with_borrow_mut(|connection| {
        if connection.is_none() {
            *connection = open_connection();
        }
    });
}

fn disconnect_if_unused() {
    let unused = SUBSCRIBERS.with_borrow_mut(|all| {
        all.retain(|subscriber| subscriber.strong_count() > 0);
        all.is_empty()
    });
    if unused {
        CONNECTION.take();
    }
}

fn open_connection() -> Option<SseConnection> {
    let mut url = format!("{}/api/events", api::api_base());
    // EventSource does not support custom headers, so pass the auth token
    // as a query parameter when one is stored (Tauri / Android mode).
    if let Some(token) = api::auth_token() {
        url = format!("{}?token={}", url, token);
    }
    let source = EventSource::new(&url).ok()?;
    let on_message = Closure::wrap(Box::new(|evt: MessageEvent| {
        let Some(data) = evt.data().as_string() else {
            return;
        };
        if let Ok(event) = serde_json::from_str::<ServerEvent>(&data) {
            dispatch(event);
        }
    }) as Box<dyn FnMut(MessageEvent)>);
    source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    Some(SseConnection {
        source,
        _on_message: on_message,
    })
}

fn dispatch(event: ServerEvent) {
    let current = SUBSCRIBERS.with_borrow(|all| all.clone());
    for subscriber in current.iter().filter_map(Weak::upgrade) {
        // The callback fires outside any Dioxus scope. Without the runtime and
        // the component's scope, signal access in the handler would panic.
        let _guard = RuntimeGuard::new(subscriber.runtime.clone());
        subscriber.runtime.in_scope(subscriber.scope, || {
            // try_borrow_mut avoids a panic on unexpected re-entrance.
            if let Ok(mut handler) = subscriber.handler.try_borrow_mut() {
                handler(event.clone());
            }
        });
    }
}
