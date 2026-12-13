//! The JSON calls the iOS app makes, against the scripted mock.

use hearth_ffi::{call_json, open, OpenOptions};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn call(shared: &hearth_ffi::host::Shared, v: Value) -> Value {
    call_json(shared, &v.to_string())
}

/// Wait until `f` holds for the snapshot (the mock delivers its script on a timer).
fn wait_for(shared: &hearth_ffi::host::Shared, f: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let snap = call(shared, json!({ "op": "snapshot" }));
        if f(&snap) {
            return snap;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "timed out; last snapshot: {snap}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn drives_the_mock_through_json_calls() {
    let changes = Arc::new(AtomicUsize::new(0));
    let seen = changes.clone();
    let shared = open(
        &OpenOptions { mock: true, ..Default::default() },
        Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .unwrap();

    let snap = wait_for(&shared, |s| s["header"]["title"] == "#hearth" && !s["networks"].as_array().unwrap().is_empty());
    assert_eq!(snap["mock"], true);
    assert_eq!(snap["welcoming"], false);
    assert!(changes.load(Ordering::SeqCst) > 0, "the loop thread reports changes");

    let msgs = call(&shared, json!({ "op": "messages", "limit": 50, "dark": true }));
    let rows = msgs["rows"].as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(rows.len() <= 50 || msgs["focus"].is_string());
    assert!(rows.iter().any(|r| r["type"] == "line" && r["line"]["row"] == "talk" && !r["line"]["spans"].as_array().unwrap().is_empty()));

    let members = call(&shared, json!({ "op": "members", "query": "" }));
    assert!(members.as_array().unwrap().iter().any(|r| r["type"] == "head"));

    // Typing and sending goes through the model, and the line shows up.
    let caret = "hello from ios".encode_utf16().count();
    call(&shared, json!({ "op": "composer_edit", "text": "hello from ios", "caret": caret }));
    assert_eq!(call(&shared, json!({ "op": "snapshot" }))["composer"]["draft"], "hello from ios");
    assert_eq!(call(&shared, json!({ "op": "composer_submit" }))["sent"], true);
    // The mock echoes the message back a moment later, as a server with echo-message does.
    let start = Instant::now();
    loop {
        let msgs = call(&shared, json!({ "op": "messages", "limit": 5 }));
        if msgs["rows"].as_array().unwrap().iter().any(|r| r["line"]["spans"][0]["text"] == "hello from ios" && r["line"]["isSelf"] == true) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "the sent line never showed: {msgs}");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Panels open and close through the model.
    call(&shared, json!({ "op": "toggle_switcher" }));
    assert_eq!(call(&shared, json!({ "op": "snapshot" }))["switcherOpen"], true);
    assert!(!call(&shared, json!({ "op": "switcher" })).as_array().unwrap().is_empty());
    call(&shared, json!({ "op": "toggle_switcher" }));

    call(&shared, json!({ "op": "update_settings", "patch": { "layout": "compact" } }));
    assert_eq!(call(&shared, json!({ "op": "snapshot" }))["settings"]["layout"], "compact");

    assert!(call(&shared, json!({ "op": "nope" }))["error"].as_str().unwrap().contains("bad request"));
    shared.stop();
}

#[test]
fn starts_the_first_run_flow_with_no_servers() {
    let shared = open(&OpenOptions { mock: true, empty: true, ..Default::default() }, Box::new(|| {})).unwrap();
    let snap = wait_for(&shared, |s| s["welcoming"] == true);
    assert!(snap["welcome"]["presets"].as_array().unwrap().iter().any(|p| p["kind"] == "custom"));
    shared.stop();
}
