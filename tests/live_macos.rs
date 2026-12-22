//! What a person can do in a page on macOS, with real key presses. Ignored by default
//! because it types into the desktop session: run it like `live_page`.
#![cfg(target_os = "macos")]

mod support;

use serde_json::json;
use std::{
    process::Command,
    thread,
    time::{Duration, Instant},
};
use support::Helper;

const PAGES: &[(&str, &str)] = &[("/private", "<!doctype html><title>Private</title>"), (
    "/",
    "<!doctype html><title>Page</title><input id=text value='some text'><input id=paste>\
     <input id=file type=file>\
     <div style='height:5000px'></div><p>the needle</p>\
     <script>const ask = (name, run) => setTimeout(() => { window[name] = JSON.stringify(run()) }, 200)</script>",
)];

fn keys(script: &str) {
    let script = format!("tell application \"System Events\" to {script}");
    let output = Command::new("osascript").args(["-e", &script]).output().unwrap();
    assert!(output.status.success(), "{script}: {}", String::from_utf8_lossy(&output.stderr));
}

fn clipboard() -> String {
    String::from_utf8(Command::new("pbpaste").output().unwrap().stdout).unwrap()
}

/// Opens the page and makes its window the one the keyboard types into.
fn focused() -> Helper {
    let mut helper = Helper::start(PAGES);
    helper.open("tab", "/");
    helper.ok(json!({ "op": "focus", "viewId": "tab" }));
    view_state(&mut helper, "key", json!(true));
    helper
}

#[track_caller]
fn view_state(helper: &mut Helper, field: &str, value: serde_json::Value) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = helper.ok(json!({ "op": "view-state", "viewId": "tab" }));
        if state[field] == value {
            // A sheet takes the keyboard once its opening animation ends.
            thread::sleep(Duration::from_millis(500));
            return;
        }
        assert!(Instant::now() < deadline, "{field} never became {value}: {state}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "needs a desktop session"]
fn editing_keys_reach_the_page() {
    let mut helper = focused();
    helper.evaluate("tab", "document.getElementById('text').focus()");
    keys("keystroke \"a\" using command down");
    helper.until("tab", "text.selectionEnd - text.selectionStart === 9");
    keys("keystroke \"c\" using command down");
    let deadline = Instant::now() + Duration::from_secs(5);
    while clipboard() != "some text" {
        assert!(Instant::now() < deadline, "copied {:?}", clipboard());
        thread::sleep(Duration::from_millis(50));
    }
    helper.evaluate("tab", "document.getElementById('paste').focus()");
    keys("keystroke \"v\" using command down");
    helper.until("tab", "paste.value === 'some text'");
    keys("keystroke \"z\" using command down");
    helper.until("tab", "paste.value === ''");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn page_dialogs_wait_for_the_user() {
    let mut helper = focused();
    for (name, run, press, answer) in [
        ("accepted", "confirm('sure?')", "key code 36", "true"),
        ("refused", "confirm('sure?')", "key code 53", "false"),
        ("named", "prompt('name?', 'old')", "keystroke \"new\" & return", "\"new\""),
        ("unnamed", "prompt('name?', 'old')", "key code 53", "null"),
    ] {
        helper.evaluate("tab", &format!("ask('{name}', () => {run}); 0"));
        view_state(&mut helper, "dialogs", json!(1));
        keys(press);
        view_state(&mut helper, "dialogs", json!(0));
        helper.until("tab", &format!("window.{name} === '{answer}'"));
    }
    // A question outlives its tab being hidden and shown again.
    helper.evaluate("tab", "ask('later', () => confirm('still there?')); 0");
    view_state(&mut helper, "dialogs", json!(1));
    helper.ok(json!({ "op": "bounds", "viewId": "tab", "bounds": null }));
    view_state(&mut helper, "visible", json!(false));
    let bounds = helper.bounds();
    helper.ok(json!({ "op": "bounds", "viewId": "tab", "bounds": bounds }));
    helper.ok(json!({ "op": "focus", "viewId": "tab" }));
    view_state(&mut helper, "visible", json!(true));
    keys("key code 36");
    helper.until("tab", "window.later === 'true'");
    // A page that goes away mid-question must not take the helper with it.
    helper.evaluate("tab", "ask('never', () => confirm('still there?')); 0");
    view_state(&mut helper, "dialogs", json!(1));
    helper.ok(json!({ "op": "close", "viewId": "tab" }));
    helper.open("tab", "/");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_file_can_be_chosen_for_upload() {
    let mut helper = focused();
    helper.evaluate("tab", "document.getElementById('file').click()");
    view_state(&mut helper, "dialogs", json!(1));
    keys("keystroke \"g\" using {command down, shift down}");
    thread::sleep(Duration::from_secs(1));
    keys("keystroke \"/etc/hosts\" & return");
    thread::sleep(Duration::from_secs(1));
    keys("key code 36");
    helper.until("tab", "file.files.length === 1 && file.files[0].name === 'hosts'");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_page_nobody_can_see_is_answered_at_once() {
    let mut helper = focused();
    helper.ok(json!({ "op": "bounds", "viewId": "tab", "bounds": null }));
    assert_eq!(helper.evaluate("tab", "confirm('sure?')"), false);
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn find_in_page_scrolls_to_the_match() {
    let mut helper = focused();
    helper.evaluate("tab", "document.getElementById('text').focus()");
    keys("keystroke \"f\" using command down");
    view_state(&mut helper, "findBar", json!(true));
    keys("keystroke \"needle\"");
    helper.until("tab", "scrollY > 1000 && String(getSelection()) === 'needle'");
    assert_eq!(helper.evaluate("tab", "text.value"), "some text");
    keys("key code 53");
    view_state(&mut helper, "findBar", json!(false));
    keys("keystroke \"f\" using command down");
    view_state(&mut helper, "findBar", json!(true));
    // The bar belongs to the page it was opened on.
    helper.ok(json!({ "op": "nav", "viewId": "tab", "action": "reload" }));
    view_state(&mut helper, "findBar", json!(false));
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_site_behind_http_sign_in_asks_for_the_password() {
    let mut helper = focused();
    let url = format!("{}/private", helper.address);
    helper.ok(json!({ "op": "navigate", "viewId": "tab", "url": url }));
    view_state(&mut helper, "dialogs", json!(1));
    keys("keystroke \"user\" & tab & \"secret\" & return");
    helper.until("tab", "document.title === 'Private'");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_page_asks_before_it_uses_the_microphone() {
    let mut helper = focused();
    assert_eq!(helper.evaluate("tab", "typeof navigator.mediaDevices?.getUserMedia"), "function");
    let ask = "var heard; navigator.mediaDevices.getUserMedia({ audio: true })
        .then(() => heard = 'granted', error => heard = error.name); 0";
    helper.evaluate("tab", ask);
    view_state(&mut helper, "dialogs", json!(1));
    keys("key code 53");
    helper.until("tab", "heard === 'NotAllowedError'");
    // Nobody can answer for a hidden page.
    helper.ok(json!({ "op": "bounds", "viewId": "tab", "bounds": null }));
    helper.evaluate("tab", ask);
    helper.until("tab", "typeof heard === 'string'");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn printing_opens_the_system_sheet() {
    let mut helper = focused();
    for start in ["page", "key", "command"] {
        match start {
            "page" => {
                helper.evaluate("tab", "setTimeout(() => window.print(), 50); 0");
            }
            "key" => keys("keystroke \"p\" using command down"),
            _ => {
                helper.ok(json!({ "op": "print", "viewId": "tab" }));
            }
        }
        view_state(&mut helper, "sheet", json!(true));
        keys("key code 53");
        view_state(&mut helper, "sheet", json!(false));
    }
    helper.ok(json!({ "op": "bounds", "viewId": "tab", "bounds": null }));
    let hidden = helper.request(json!({ "op": "print", "viewId": "tab" }));
    assert_eq!(hidden["reason"], "invalid", "{hidden}");
    // Closing the tab closes the sheet with it.
    let bounds = helper.bounds();
    helper.ok(json!({ "op": "bounds", "viewId": "tab", "bounds": bounds }));
    helper.ok(json!({ "op": "print", "viewId": "tab" }));
    view_state(&mut helper, "sheet", json!(true));
    helper.ok(json!({ "op": "close", "viewId": "tab" }));
    helper.open("tab", "/");
    helper.quit();
}
