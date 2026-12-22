//! Opens real pages in the platform's engine. Ignored by default because it needs a
//! desktop session: `cargo test --test live_page -- --ignored --test-threads=1`.
#![cfg(any(target_os = "macos", all(target_os = "windows", target_arch = "x86_64")))]

mod support;

use serde_json::json;
use support::Helper;

const PAGES: &[(&str, &str)] = &[
    ("/", "<!doctype html><title>First</title><a id=next href=/second>next</a>"),
    ("/second", "<!doctype html><title>Second</title><p>two</p>"),
];

#[test]
#[ignore = "needs a desktop session"]
fn pages_load_navigate_and_go_back() {
    let mut helper = Helper::start(PAGES);
    helper.open("tab", "/");
    assert_eq!(helper.evaluate("tab", "document.title"), "First");
    helper.evaluate("tab", "document.getElementById('next').click()");
    helper.loaded("tab", "/second");
    // The back list can update after the load finishes.
    helper.state("tab", "a back entry", |state| state["canGoBack"] == true);
    helper.ok(json!({ "op": "nav", "viewId": "tab", "action": "back" }));
    helper.until("tab", "document.title === 'First'");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_bad_command_fails_alone_and_leaves_every_view_working() {
    let mut helper = Helper::start(PAGES);
    helper.open("one", "/");
    helper.open("two", "/second");
    for command in [
        json!({ "op": "no-such-op", "viewId": "one" }),
        json!({ "op": "page-zoom", "viewId": "one", "pageZoomPercent": 33 }),
        json!({ "op": "navigate", "viewId": "one", "url": "file:///etc/hosts" }),
        json!({ "op": "nav", "viewId": "one", "action": "sideways" }),
        json!({ "op": "control-activity", "viewId": "one", "turnId": "turn" }),
        json!({ "op": "bounds", "viewId": "one", "bounds": "wide" }),
        json!({ "op": "focus", "viewId": "one", "unexpected": true }),
    ] {
        let reply = helper.request(command.clone());
        assert_eq!(
            (&reply["ok"], &reply["reason"]),
            (&json!(false), &json!("invalid")),
            "{command} -> {reply}"
        );
    }
    helper.write_line("not json");
    helper.wait("the rejection", |event| event["event"] == "command-rejected");
    assert_eq!(helper.evaluate("one", "document.title"), "First");
    assert_eq!(helper.evaluate("two", "document.title"), "Second");
    assert!(!helper.seen(|event| event["state"]["errorCode"] == "runtime-crashed"));
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn another_site_waits_for_approval_while_the_gate_is_on() {
    let mut helper = Helper::start(PAGES);
    helper.open("tab", "/");
    helper.ok(json!({ "op": "navigation-gate", "viewId": "tab", "navigationGate": true }));
    let other = helper.address.replace("127.0.0.1", "localhost");
    let go = |path: &str| format!("setTimeout(() => {{ location.href = '{other}{path}' }}, 0); 0");
    let asked = |event: &serde_json::Value| event["event"] == "navigation-gate";

    helper.evaluate("tab", &go("/second"));
    let gate = helper.wait("the first question", asked)["gateId"].clone();
    helper.ok(
        json!({ "op": "navigation-decision", "viewId": "tab", "gateId": gate, "allow": false }),
    );
    assert_eq!(helper.evaluate("tab", "document.title"), "First");

    helper.evaluate("tab", &go("/second"));
    let gate = helper.wait("the second question", asked)["gateId"].clone();
    helper
        .ok(json!({ "op": "navigation-decision", "viewId": "tab", "gateId": gate, "allow": true }));
    helper.until("tab", "document.title === 'Second' && location.hostname === 'localhost'");
    // An approved site is not asked about again.
    helper.evaluate("tab", &go("/"));
    helper.until("tab", "document.title === 'First'");
    assert!(!helper.seen(asked));
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_view_can_start_blank_and_go_on_to_a_page() {
    let mut helper = Helper::start(PAGES);
    helper.open_url("tab", "about:blank");
    helper.state("tab", "the blank page", |state| {
        state["loading"] == false && state["url"] == "about:blank"
    });
    let url = format!("{}/", helper.address);
    helper.ok(json!({ "op": "navigate", "viewId": "tab", "url": url }));
    helper.loaded("tab", "/");
    helper.quit();
}
