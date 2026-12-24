use wasm_bindgen::{JsCast, JsValue};
use web_sys::HtmlTextAreaElement;

/// Copy text and report whether it worked. `navigator.clipboard` exists only
/// on https and localhost, and calling it elsewhere throws, so a server
/// reached over plain http needs the older way of copying.
pub async fn copy_text(text: &str) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let navigator = window.navigator();
    let has_clipboard = js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard"))
        .is_ok_and(|clipboard| !clipboard.is_undefined() && !clipboard.is_null());
    if has_clipboard {
        let write = navigator.clipboard().write_text(text);
        if wasm_bindgen_futures::JsFuture::from(write).await.is_ok() {
            return true;
        }
    }
    copy_with_selection(text).unwrap_or(false)
}

fn copy_with_selection(text: &str) -> Option<bool> {
    let document = web_sys::window()?.document()?;
    let area: HtmlTextAreaElement = document.create_element("textarea").ok()?.unchecked_into();
    area.set_value(text);
    area.set_attribute("readonly", "").ok()?;
    area.set_attribute("style", "position:fixed;top:0;left:0;opacity:0")
        .ok()?;
    let previous = document.active_element();
    document.body()?.append_child(&area).ok()?;
    area.select();
    let copied = js_sys::Reflect::get(&document, &JsValue::from_str("execCommand"))
        .ok()
        .and_then(|command| command.dyn_into::<js_sys::Function>().ok())
        .and_then(|command| command.call1(&document, &JsValue::from_str("copy")).ok())
        .is_some_and(|result| result.is_truthy());
    area.remove();
    if let Some(previous) = previous.and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = previous.focus();
    }
    Some(copied)
}
