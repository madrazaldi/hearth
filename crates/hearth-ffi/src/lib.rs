//! Hearth's engine and client state for the iOS app, behind a small C ABI
//! (`include/hearth.h`). The model stays the source of truth: Swift sends
//! calls as JSON (`ops::Op`), reads snapshots back (`views`), and is told
//! through a callback when there is something new to read.

pub mod host;
pub mod ops;
pub mod views;

use hearth_model::mock::{MockOptions, View};
use hearth_model::types::{Layout, Theme};
use host::{Boot, Shared};
use serde::Deserialize;
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::Arc;

/// How Swift opens the host.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenOptions {
    pub config_dir: String,
    pub data_dir: String,
    /// Run the scripted demo instead of the engine.
    pub mock: bool,
    /// Mock: start with no servers (the first-run flow).
    pub empty: bool,
    pub theme: Option<String>,
    pub layout: Option<String>,
    pub view: Option<String>,
    pub buffer: Option<String>,
    pub query: Option<String>,
    pub tab: Option<String>,
    pub server: Option<String>,
}

impl OpenOptions {
    pub fn boot(&self) -> Boot {
        if !self.mock {
            return Boot::Real { config_dir: self.config_dir.clone().into(), data_dir: self.data_dir.clone().into() };
        }
        Boot::Mock(MockOptions {
            empty: self.empty,
            theme: match self.theme.as_deref() {
                Some("light") => Theme::Light,
                Some("system") => Theme::System,
                _ => Theme::Dark,
            },
            layout: match self.layout.as_deref() {
                Some("columns") => Layout::Columns,
                Some("compact") => Layout::Compact,
                _ => Layout::Cozy,
            },
            view: match self.view.as_deref() {
                Some("switcher") => Some(View::Switcher),
                Some("settings") => Some(View::Settings),
                Some("mentions") => Some(View::Mentions),
                Some("info") => Some(View::Info),
                Some("search") => Some(View::Search),
                Some("channels") => Some(View::Channels),
                _ => None,
            },
            buf: self.buffer.clone(),
            query: self.query.clone(),
            tab: self.tab.clone(),
            server: self.server.clone(),
            ..MockOptions::default()
        })
    }
}

/// The handle Swift holds.
pub struct Handle(Arc<Shared>);

/// A context pointer Swift owns; only ever handed back to its own callback.
struct Ctx(*mut c_void);
// SAFETY: the pointer is opaque here and only passed back to Swift, whose callback is thread-safe by contract (hearth.h).
unsafe impl Send for Ctx {}
unsafe impl Sync for Ctx {}

/// Open a host from JSON [`OpenOptions`] in Rust, for tests and other Rust callers.
pub fn open(options: &OpenOptions, changed: Box<dyn Fn() + Send + Sync>) -> Result<Arc<Shared>, String> {
    Shared::open(options.boot(), changed)
}

/// Run one JSON call against a host.
pub fn call_json(shared: &Shared, request: &str) -> Value {
    let op: ops::Op = match serde_json::from_str(request) {
        Ok(op) => op,
        Err(e) => return json!({ "error": format!("bad request: {e}") }),
    };
    shared.with(|h| ops::call(h, op))
}

fn into_c(v: &Value) -> *mut c_char {
    // serde_json escapes NULs, so this cannot fail.
    CString::new(v.to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// Open Hearth. `options` is JSON ([`OpenOptions`]); `changed(ctx)` is called
/// from any thread when there is something new to read. Returns null and
/// writes the reason to `*error` (free it with `hearth_free`) on failure.
///
/// # Safety
/// `options` must be a valid NUL-terminated string; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hearth_open(options: *const c_char, ctx: *mut c_void, changed: extern "C" fn(*mut c_void), error: *mut *mut c_char) -> *mut Handle {
    let fail = |msg: String| {
        if !error.is_null() {
            // SAFETY: the caller passed a writable pointer.
            unsafe { *error = into_c(&Value::String(msg)) };
        }
        std::ptr::null_mut()
    };
    if options.is_null() {
        return fail("no options".into());
    }
    // SAFETY: checked for null; the caller promises a NUL-terminated string.
    let text = unsafe { CStr::from_ptr(options) }.to_string_lossy();
    let options: OpenOptions = match serde_json::from_str(&text) {
        Ok(o) => o,
        Err(e) => return fail(format!("bad options: {e}")),
    };
    let ctx = Ctx(ctx);
    let notify = Box::new(move || {
        let ctx = &ctx;
        changed(ctx.0)
    });
    match open(&options, notify) {
        Ok(shared) => Box::into_raw(Box::new(Handle(shared))),
        Err(e) => fail(e),
    }
}

/// Run one call (JSON, see `ops::Op`) and return its JSON answer. Free it with `hearth_free`.
///
/// # Safety
/// `handle` must come from `hearth_open` and not be closed; `request` must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hearth_call(handle: *const Handle, request: *const c_char) -> *mut c_char {
    if handle.is_null() || request.is_null() {
        return into_c(&json!({ "error": "null argument" }));
    }
    // SAFETY: the caller promises a live handle and a NUL-terminated string.
    let (handle, request) = unsafe { (&*handle, CStr::from_ptr(request).to_string_lossy()) };
    into_c(&call_json(&handle.0, &request))
}

/// Free a string Hearth returned.
///
/// # Safety
/// `s` must come from `hearth_call` or `hearth_open`'s error, once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hearth_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: it was made by `CString::into_raw`.
        drop(unsafe { CString::from_raw(s) });
    }
}

/// Stop the engine and free the handle.
///
/// # Safety
/// `handle` must come from `hearth_open`, and is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hearth_close(handle: *mut Handle) {
    if !handle.is_null() {
        // SAFETY: it was made by `Box::into_raw`.
        let handle = unsafe { Box::from_raw(handle) };
        handle.0.stop();
    }
}
