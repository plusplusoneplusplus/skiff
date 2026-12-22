//! Opens real pages in the platform's engine. Ignored by default because it needs a
//! desktop session: `cargo test --test live_page -- --ignored --test-threads=1`.
#![cfg(any(target_os = "macos", all(target_os = "windows", target_arch = "x86_64")))]

mod support;

use serde_json::{json, Value};
use std::time::{Duration, Instant};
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

/// The same server under another name is another site, so its frame may get a process of
/// its own.
const FRAMES: &str = "<title>Frames</title><iframe name=near src=/child></iframe><iframe name=far></iframe>
<script>document.querySelector('[name=far]').src = `http://localhost:${location.port}/child`</script>";

#[test]
#[ignore = "needs a desktop session"]
fn scripts_run_in_the_page_and_in_worlds_of_their_own() {
    let mut helper = Helper::start(&[(
        "/strict",
        "<meta http-equiv=Content-Security-Policy content=\"default-src 'none'; script-src 'nonce-x'\">
         <title>Strict</title><script nonce=x>var mark = 'page'</script>",
    )]);
    helper.open("tab", "/strict");
    let mut run = |command: Value| {
        let mut request = json!({ "op": "evaluate", "viewId": "tab" });
        request.as_object_mut().unwrap().extend(command.as_object().unwrap().clone());
        helper.request(request)
    };
    let value = |reply: Value| {
        assert_eq!(reply["ok"], true, "{reply}");
        reply["result"]["value"].clone()
    };
    // A strict page is no obstacle, and a named world keeps its own globals.
    assert_eq!(value(run(json!({ "world": "page", "expression": "mark" }))), "page");
    let own = json!({ "world": "own", "expression": "typeof mark + (globalThis.kept = 5)" });
    assert_eq!(value(run(own)), "undefined5");
    let kept =
        json!({ "world": "own", "expression": "Promise.resolve({ kept, title: document.title })" });
    assert_eq!(value(run(kept)), json!({ "kept": 5, "title": "Strict" }));
    assert_eq!(value(run(json!({ "expression": "void 0" }))), Value::Null);
    let thrown = run(json!({ "expression": "throw new Error('boom')" }));
    assert_eq!(thrown["reason"], "evaluation-failed", "{thrown}");
    assert!(thrown["message"].as_str().unwrap().contains("boom"), "{thrown}");
    let refused = run(json!({ "world": "no spaces", "expression": "1" }));
    assert_eq!(refused["reason"], "invalid", "{refused}");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn frames_of_every_site_are_listed_and_run_scripts() {
    let mut helper = Helper::start(&[
        ("/frames", FRAMES),
        ("/child", "<title>Child</title><script>var mark = location.hostname</script>"),
        ("/plain", "<title>Plain</title>"),
    ]);
    helper.open("tab", "/frames");
    let deadline = Instant::now() + Duration::from_secs(20);
    let frames = loop {
        let list = helper.ok(json!({ "op": "frames", "viewId": "tab" }))["frames"].clone();
        let loaded = |name: &str| {
            list.as_array().unwrap().iter().any(|frame| {
                frame["name"] == name && frame["url"].as_str().unwrap().ends_with("/child")
            })
        };
        if loaded("near") && loaded("far") {
            break list;
        }
        assert!(Instant::now() < deadline, "{list:#}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(frames.as_array().unwrap().len(), 3, "{frames:#}");
    assert_eq!(frames[0]["frameId"], "main");
    for frame in frames.as_array().unwrap().iter().skip(1) {
        let host = if frame["name"] == "far" { "localhost" } else { "127.0.0.1" };
        assert_eq!(frame["parentFrameId"], "main");
        let mut run = |world: &str, expression: &str| {
            helper.ok(json!({
                "op": "evaluate", "viewId": "tab", "frame": frame["frameId"], "world": world,
                "expression": expression
            }))["value"]
                .clone()
        };
        assert_eq!(run("page", "mark"), host);
        assert_eq!(run("own", "typeof mark + document.title"), "undefinedChild");
        let token = run("skiff-frames", "globalThis[Symbol.for('skiff.frame')].token");
        assert_eq!(token, frame["token"]);
        // The parent knows which element holds the frame.
        let owner = helper.ok(json!({
            "op": "evaluate", "viewId": "tab", "world": "skiff-frames",
            "expression": format!(
                "globalThis[Symbol.for('skiff.frame')].owner({}).name", frame["owner"]
            )
        }));
        assert_eq!(owner["value"], frame["name"]);
    }
    // Both ways a frame can go are reported, and it takes no more scripts.
    for name in ["near", "far"] {
        let frame = frames.as_array().unwrap().iter().find(|frame| frame["name"] == name).unwrap();
        let id = frame["frameId"].clone();
        helper.evaluate("tab", &format!("document.querySelector('[name={name}]').remove()"));
        helper.wait(&format!("{name} to go"), |event| {
            event["event"] == "frame-detached" && event["frameId"] == id
        });
        let gone = helper.request(json!({
            "op": "evaluate", "viewId": "tab", "frame": id, "expression": "1"
        }));
        assert_eq!(gone["reason"], "invalid", "{gone}");
        assert!(gone["message"].as_str().unwrap().starts_with("No frame"), "{gone}");
    }
    let next = format!("{}/plain", helper.address);
    helper.ok(json!({ "op": "navigate", "viewId": "tab", "url": next }));
    helper.wait("the next document", |event| {
        event["event"] == "frame-navigated"
            && event["frameId"] == "main"
            && event["url"] == next.as_str()
    });
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn input_reaches_the_page_at_any_zoom() {
    let mut helper = Helper::start(&[(
        "/form",
        "<title>Form</title><style>body{margin:0}input{position:absolute;left:20px;top:20px;width:200px;height:30px}</style>
         <input><script>var clicks=[];addEventListener('click',e=>clicks.push([e.clientX,e.clientY,e.detail]));
         var wheel=0;addEventListener('wheel',e=>wheel+=e.deltaY)</script><div style=height:4000px>",
    )]);
    helper.open("tab", "/form");
    let input = |helper: &mut Helper, input: Value| {
        helper.ok(json!({ "op": "input", "viewId": "tab", "input": input }));
    };
    for zoom in [100, 200] {
        helper.ok(json!({ "op": "page-zoom", "viewId": "tab", "pageZoomPercent": zoom }));
        helper.until("tab", &format!("innerWidth <= 64000 / {zoom}"));
        for kind in ["move", "down", "up"] {
            let event = json!({ "kind": "mouse", "type": kind, "x": 60, "y": 30, "clickCount": 1 });
            input(&mut helper, event);
        }
        helper.until("tab", "clicks.length > 0");
        assert_eq!(helper.evaluate("tab", "clicks.splice(0)"), json!([[60, 30, 1]]), "{zoom}%");
        assert_eq!(helper.evaluate("tab", "document.activeElement.tagName"), "INPUT");
    }
    input(&mut helper, json!({ "kind": "text", "text": "héllo " }));
    for key in ["a", "b"] {
        let code = format!("Key{}", key.to_uppercase());
        for kind in ["down", "up"] {
            input(
                &mut helper,
                json!({ "kind": "key", "type": kind, "key": key, "code": code, "text": key }),
            );
        }
    }
    helper.until("tab", "document.querySelector('input').value === 'héllo ab'");
    let backspace =
        json!({ "kind": "key", "type": "down", "key": "Backspace", "code": "Backspace" });
    input(&mut helper, backspace);
    helper.until("tab", "document.querySelector('input').value === 'héllo a'");
    input(
        &mut helper,
        json!({ "kind": "mouse", "type": "wheel", "x": 60, "y": 200, "deltaY": 120 }),
    );
    helper.until("tab", "wheel > 0 && scrollY > 0");
    helper.quit();
}

/// Width and height from a base64 PNG's header.
fn png_size(data: &str) -> (u32, u32) {
    let bytes: Vec<u8> = data
        .bytes()
        .take(32)
        .collect::<Vec<_>>()
        .chunks(4)
        .flat_map(|chunk| {
            let bits = chunk.iter().fold(0u32, |bits, symbol| {
                let value = match symbol {
                    b'A'..=b'Z' => symbol - b'A',
                    b'a'..=b'z' => symbol - b'a' + 26,
                    b'0'..=b'9' => symbol - b'0' + 52,
                    b'+' => 62,
                    _ => 63,
                };
                bits << 6 | u32::from(value)
            });
            bits.to_be_bytes().into_iter().skip(1)
        })
        .collect();
    let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (number(16), number(20))
}

#[test]
#[ignore = "needs a desktop session"]
fn a_view_without_a_place_still_draws_and_can_be_captured() {
    let mut helper = Helper::start(&[(
        "/frames-count",
        "<title>Draws</title><script>var frames=0;(function tick(){frames++;requestAnimationFrame(tick)})()</script>",
    )]);
    helper.open("tab", "/frames-count");
    helper.state("tab", "the title", |state| state["title"] == "Draws");
    helper.ok(json!({ "op": "background", "viewId": "tab", "enabled": true }));
    helper.ok(json!({ "op": "bounds", "viewId": "tab", "bounds": null }));
    let state = helper.ok(json!({ "op": "view-state", "viewId": "tab" }));
    assert_eq!(state["mode"], "background", "{state}");
    assert_eq!(state["page"]["title"], "Draws");
    let drawn = helper.evaluate("tab", "frames").as_f64().unwrap();
    helper.until("tab", &format!("frames > {}", drawn + 10.0));
    helper.ok(json!({ "op": "focus-emulation", "viewId": "tab", "enabled": true }));
    assert_eq!(helper.evaluate("tab", "document.hasFocus()"), true);

    let ratio =
        helper.ok(json!({ "op": "pixel-ratio", "viewId": "tab" }))["value"].as_f64().unwrap();
    assert!(ratio >= 1.0, "{ratio}");
    let shot = helper.ok(json!({
        "op": "screenshot", "viewId": "tab", "rect": { "x": 0, "y": 0, "width": 200, "height": 100 }
    }));
    let size = png_size(shot["data"].as_str().unwrap());
    assert_eq!(size, ((200.0 * ratio) as u32, (100.0 * ratio) as u32));
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_sites_cookies_can_be_counted_and_shared() {
    let mut helper = Helper::start(&[(
        "/cookies",
        "<title>Cookies</title><script>document.cookie='kept=1; max-age=3600; samesite=strict';document.cookie='session=2'</script>",
    )]);
    // Reading works before any page is open.
    let url = format!("{}/cookies", helper.address);
    let none = helper.ok(json!({ "op": "site-cookies", "url": url }));
    assert_eq!(none["cookies"], json!([]));
    helper.open("tab", "/cookies");
    let deadline = Instant::now() + Duration::from_secs(20);
    while helper.ok(json!({ "op": "cookie-count", "url": url }))["count"] != 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(100));
    }
    let shared = helper.ok(json!({ "op": "site-cookies", "url": url }))["cookies"].clone();
    let cookie = |name: &str| {
        shared.as_array().unwrap().iter().find(|cookie| cookie["name"] == name).unwrap()
    };
    assert_eq!(cookie("kept")["sameSite"], "strict", "{shared}");
    assert!(cookie("kept")["expirationDate"].as_f64().unwrap() > 1.7e9, "{shared}");
    assert_eq!(cookie("session")["value"], "2");
    assert_eq!(cookie("session")["expirationDate"], Value::Null);
    assert_eq!(cookie("session")["domain"], "127.0.0.1");
    let other = helper.ok(json!({ "op": "site-cookies", "url": "https://example.com/" }));
    assert_eq!(other["cookies"], json!([]));
    let refused = helper.request(json!({ "op": "site-cookies", "url": "file:///etc" }));
    assert_eq!(refused["reason"], "invalid");
    helper.quit();
}

#[test]
#[ignore = "needs a desktop session"]
fn a_page_being_driven_cannot_ask_for_the_microphone() {
    let mut helper = Helper::start(PAGES);
    helper.open("tab", "/");
    helper.ok(json!({ "op": "navigation-gate", "viewId": "tab", "navigationGate": true }));
    helper.evaluate(
        "tab",
        "var heard; navigator.mediaDevices.getUserMedia({ audio: true })
            .then(() => heard = 'granted', error => heard = error.name); 0",
    );
    helper.until("tab", "typeof heard === 'string' && heard !== 'granted'");
    helper.quit();
}
