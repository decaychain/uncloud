#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // NVIDIA's Wayland explicit-sync path can make WebKitGTK commit a surface
    // without an acquire point, causing the compositor to disconnect us with
    // Error 71. Falling back to implicit sync keeps accelerated compositing
    // enabled, unlike WEBKIT_DISABLE_COMPOSITING_MODE.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("__NV_DISABLE_EXPLICIT_SYNC").is_none()
    {
        std::env::set_var("__NV_DISABLE_EXPLICIT_SYNC", "1");
    }

    // WebKitGTK hands frames to the window as GPU buffers. Once other programs
    // have used up the memory an NVIDIA card can map (256 MiB without Resizable
    // BAR), the driver cannot import them: the window stays blank, or the
    // driver crashes the app. Shared memory avoids that and still lets the web
    // process render on the GPU.
    #[cfg(target_os = "linux")]
    if std::path::Path::new("/proc/driver/nvidia/version").exists()
        && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
    {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    // Skip GTK's AT-SPI accessibility bridge. Tauri renders through
    // WebKit anyway, so the bridge wasn't doing useful screen-reader
    // work — and on Fedora 43 it consistently triggers the libdbus
    // init race below.
    #[cfg(target_os = "linux")]
    std::env::set_var("NO_AT_BRIDGE", "1");

    // Initialize libdbus's thread-safe global locks BEFORE any GTK,
    // WebKit, or NVIDIA-EGL code runs. libdbus has a long-standing race:
    // its global mutexes are populated lazily on first use, and if two
    // consumers (atk-bridge, NVIDIA's libnvidia-eglcore, etc.) race into
    // dbus_lock concurrently, one of them can find the mutex still NULL
    // and segfault inside pthread_mutex_lock. Calling
    // dbus_threads_init_default() up-front populates the globals
    // synchronously, closing the window.
    //
    // Done via dlopen so we don't take a build-time dependency on
    // dbus-devel — libdbus-1.so.3 is always present on any system that
    // can run a GTK app, and absent systems just skip the init silently.
    #[cfg(target_os = "linux")]
    init_dbus_threads();

    uncloud_desktop_lib::run();
}

#[cfg(target_os = "linux")]
fn init_dbus_threads() {
    use std::os::raw::{c_char, c_int};
    type DbusInit = extern "C" fn() -> c_int;

    unsafe {
        for name in [b"libdbus-1.so.3\0".as_ptr(), b"libdbus-1.so\0".as_ptr()] {
            let handle = libc::dlopen(name as *const c_char, libc::RTLD_LAZY | libc::RTLD_GLOBAL);
            if handle.is_null() {
                continue;
            }
            let sym = libc::dlsym(
                handle,
                b"dbus_threads_init_default\0".as_ptr() as *const c_char,
            );
            if !sym.is_null() {
                let f: DbusInit = std::mem::transmute(sym);
                f();
                return;
            }
        }
    }
}
