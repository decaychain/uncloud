use std::rc::Rc;

use dioxus::prelude::*;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;

struct Guard {
    cb: Closure<dyn FnMut(web_sys::KeyboardEvent)>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(win) = web_sys::window() {
            let f: &js_sys::Function = self.cb.as_ref().unchecked_ref();
            let _ = win.remove_event_listener_with_callback("keydown", f);
        }
    }
}

/// Listen for keys anywhere in the window for as long as the component is
/// mounted. The handler is kept from the first render, so read changing values
/// from signals.
pub fn use_window_keydown(handler: impl FnMut(web_sys::KeyboardEvent) + 'static) {
    use_hook(|| {
        let cb = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(handler);
        if let Some(win) = web_sys::window() {
            let f: &js_sys::Function = cb.as_ref().unchecked_ref();
            let _ = win.add_event_listener_with_callback("keydown", f);
        }
        Rc::new(Guard { cb })
    });
}
