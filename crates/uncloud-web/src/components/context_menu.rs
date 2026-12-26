use dioxus::prelude::*;

use crate::hooks::use_window_keydown::use_window_keydown;

const MARGIN: f64 = 8.0;

/// Where a menu of `size` goes when opened at `at` in a window of `window`
/// size, for one axis: after the pointer, before it when there is no room, and
/// against the edge when it fits on neither side.
fn place(at: f64, size: f64, window: f64) -> f64 {
    if at + size + MARGIN <= window {
        at.max(MARGIN)
    } else if at - size >= MARGIN {
        at - size
    } else {
        (window - size - MARGIN).max(MARGIN)
    }
}

/// A menu opened at a point of the window, kept entirely on screen.
#[component]
pub fn ContextMenu(x: f64, y: f64, on_close: EventHandler<()>, children: Element) -> Element {
    // The size depends on the entries and the font scale, so the menu stays
    // invisible until it has been measured.
    let mut position: Signal<Option<(f64, f64)>> = use_signal(|| None);

    use_window_keydown(move |e| {
        if e.key() == "Escape" {
            on_close.call(());
        }
    });

    let measure = move |e: Event<MountedData>| {
        let Some(menu) = e.data().downcast::<web_sys::Element>().cloned() else {
            position.set(Some((x, y)));
            return;
        };
        let size = menu.get_bounding_client_rect();
        let window = |dimension: Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>| {
            dimension.ok().and_then(|v| v.as_f64()).unwrap_or(f64::MAX)
        };
        if let Some(win) = web_sys::window() {
            position.set(Some((
                place(x, size.width(), window(win.inner_width())),
                place(y, size.height(), window(win.inner_height())),
            )));
        }
    };

    // A property missing from the new text would keep its old value.
    let (left, top) = position().unwrap_or_default();
    let visibility = if position().is_some() { "visible" } else { "hidden" };
    let style = format!("left: {left:.0}px; top: {top:.0}px; visibility: {visibility};");

    rsx! {
        // The menu sits inside the item it belongs to: closing it must not
        // count as a click on that item.
        div {
            class: "fixed inset-0 z-[60]",
            onclick: move |e| {
                e.stop_propagation();
                on_close.call(());
            },
            ondoubleclick: move |e| e.stop_propagation(),
            oncontextmenu: move |e| {
                e.stop_propagation();
                e.prevent_default();
                on_close.call(());
            },
        }
        ul {
            class: "menu menu-sm flex-nowrap bg-base-100 rounded-box shadow-lg border border-base-300 w-44 p-1 fixed z-[60] overflow-y-auto max-h-[calc(100dvh-1rem)]",
            style,
            role: "menu",
            onmounted: measure,
            onclick: move |e| e.stop_propagation(),
            ondoubleclick: move |e| e.stop_propagation(),
            oncontextmenu: move |e| {
                e.stop_propagation();
                e.prevent_default();
            },
            {children}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn menus_stay_inside_the_window() {
        assert_eq!(place(100.0, 300.0, 800.0), 100.0);
        assert_eq!(place(700.0, 300.0, 800.0), 400.0);
        assert_eq!(place(250.0, 300.0, 500.0), 192.0);
        assert_eq!(place(0.0, 300.0, 200.0), 8.0);
    }
}
