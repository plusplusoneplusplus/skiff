//! Drives the real helper binary against a local web server, on whichever engine this
//! platform has. Tests speak the shared parts of the protocol.

// Each test file uses its own part of this.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(windows)]
mod platform {
    use serde_json::{json, Value};
    use windows::{
        core::w,
        Win32::{
            Foundation::{HWND, POINT},
            Graphics::Gdi::ClientToScreen,
            UI::WindowsAndMessaging::*,
        },
    };

    /// The desktop window the helper's child window attaches to.
    pub struct Parent(HWND);

    impl Parent {
        pub fn new() -> Self {
            unsafe {
                let window = CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("Skiff live test"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    800,
                    600,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                Self(window)
            }
        }

        pub fn open(&self) -> Value {
            json!({ "parent": (self.0 .0 as usize).to_string() })
        }

        pub fn bounds(&self) -> Value {
            let mut origin = POINT::default();
            unsafe { ClientToScreen(self.0, &mut origin).ok().unwrap() };
            json!({ "x": 0, "y": 0, "width": 640, "height": 480,
                "contentOrigin": { "x": origin.x, "y": origin.y } })
        }

        /// Child windows send messages to this thread's window, so waiting must pump them.
        pub fn pump(&self) {
            unsafe {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }

    impl Drop for Parent {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use serde_json::{json, Value};

    /// The helper places its own panel on the screen when no parent window is given.
    pub struct Parent;

    impl Parent {
        pub fn new() -> Self {
            Self
        }

        pub fn open(&self) -> Value {
            json!({ "visible": true })
        }

        pub fn bounds(&self) -> Value {
            json!({ "x": 10, "y": 0, "width": 640, "height": 480,
                "contentOrigin": { "x": 50, "y": 60 } })
        }

        pub fn pump(&self) {}
    }
}

/// Serves `pages` by path from this machine; anything else is a 404.
fn serve(pages: &'static [(&'static str, &'static str)]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            thread::spawn(move || {
                let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                let mut request = [0u8; 8192];
                let Ok(count) = socket.read(&mut request) else { return };
                let request = String::from_utf8_lossy(&request[..count]).into_owned();
                let path = request.split_whitespace().nth(1).unwrap_or("/");
                let page = pages.iter().find(|(known, _)| *known == path);
                // user:secret opens the pages under /private.
                let allowed = !path.starts_with("/private")
                    || request.contains("Authorization: Basic dXNlcjpzZWNyZXQ=");
                let (status, body) = match page {
                    None => ("404 Not Found", ""),
                    Some(_) if !allowed => {
                        ("401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"", "")
                    }
                    Some((_, body)) => ("200 OK", *body),
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    address
}

pub struct Helper {
    child: Child,
    input: ChildStdin,
    events: mpsc::Receiver<Value>,
    backlog: VecDeque<Value>,
    states: HashMap<String, Value>,
    root: PathBuf,
    parent: platform::Parent,
    pub address: String,
    next_id: u64,
}

impl Helper {
    pub fn start(pages: &'static [(&'static str, &'static str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "live-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_skiff"))
            .arg(root.join("profile"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, events) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let event = serde_json::from_str(&line).expect("the helper writes JSON lines");
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        let mut helper = Self {
            child,
            input,
            events,
            backlog: VecDeque::new(),
            states: HashMap::new(),
            root,
            parent: platform::Parent::new(),
            address: serve(pages),
            next_id: 1,
        };
        let ready = helper.wait("ready", |event| event["event"] == "ready");
        assert_eq!(ready["protocol"], 1);
        helper
    }

    /// Opens `path` in a visible view and waits for its document.
    pub fn open(&mut self, view: &str, path: &str) {
        let url = format!("{}{path}", self.address);
        self.open_url(view, &url);
        self.loaded(view, path);
    }

    pub fn open_url(&mut self, view: &str, url: &str) {
        let mut command = json!({ "op": "open", "viewId": view, "url": url });
        command.as_object_mut().unwrap().extend(self.parent.open().as_object().unwrap().clone());
        self.ok(command);
        let bounds = self.parent.bounds();
        self.ok(json!({ "op": "bounds", "viewId": view, "bounds": bounds }));
    }

    /// Where `open` puts a view.
    pub fn bounds(&self) -> Value {
        self.parent.bounds()
    }

    pub fn loaded(&mut self, view: &str, path: &str) {
        let url = format!("{}{path}", self.address);
        self.state(view, &format!("{path} to load"), |state| {
            state["loading"] == false && state["url"] == url.as_str()
        });
    }

    /// Waits for the view's latest reported state to match.
    #[track_caller]
    pub fn state(&mut self, view: &str, what: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(state) = self.states.get(view).filter(|state| predicate(state)) {
                return state.clone();
            }
            assert!(Instant::now() < deadline, "waiting for {what}: {:#?}", self.states);
            self.receive();
        }
    }

    pub fn write_line(&mut self, line: &str) {
        writeln!(self.input, "{line}").unwrap();
        self.input.flush().unwrap();
    }

    pub fn send(&mut self, mut command: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        command["id"] = json!(id);
        self.write_line(&command.to_string());
        id
    }

    pub fn reply(&mut self, id: u64) -> Value {
        self.wait(&format!("reply {id}"), |event| event["id"] == id)
    }

    pub fn request(&mut self, command: Value) -> Value {
        let id = self.send(command);
        self.reply(id)
    }

    #[track_caller]
    pub fn ok(&mut self, command: Value) -> Value {
        let reply = self.request(command.clone());
        assert_eq!(reply["ok"], true, "{command} -> {reply}");
        reply["result"].clone()
    }

    /// The JSON value of an expression in the page's own world.
    #[track_caller]
    pub fn evaluate(&mut self, view: &str, expression: &str) -> Value {
        if cfg!(windows) {
            let result = self.ok(json!({
                "op": "cdp", "viewId": view, "method": "Runtime.evaluate",
                "params": { "expression": expression, "returnByValue": true, "awaitPromise": true, "userGesture": true }
            }));
            assert!(result.get("exceptionDetails").is_none(), "{expression} -> {result}");
            result["result"]["value"].clone()
        } else {
            self.ok(json!({
                "op": "evaluate", "viewId": view, "world": "page", "expression": expression
            }))["value"]
                .clone()
        }
    }

    /// Polls an expression until it is true.
    #[track_caller]
    pub fn until(&mut self, view: &str, expression: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while self.evaluate(view, expression) != true {
            assert!(Instant::now() < deadline, "never became true: {expression}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[track_caller]
    pub fn wait(&mut self, what: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(index) = self.backlog.iter().position(&predicate) {
                return self.backlog.remove(index).unwrap();
            }
            assert!(Instant::now() < deadline, "waiting for {what}: {:#?}", self.backlog);
            self.receive();
        }
    }

    /// Takes in what the helper has sent, for up to a moment.
    fn receive(&mut self) {
        self.parent.pump();
        match self.events.recv_timeout(Duration::from_millis(10)) {
            Ok(event) => {
                if event["event"] == "state" {
                    let view = event["viewId"].as_str().unwrap().to_string();
                    self.states.insert(view, event["state"].clone());
                }
                self.backlog.push_back(event);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(error) => panic!("the helper stopped: {error}"),
        }
    }

    /// Every event received so far and not waited for.
    pub fn seen(&self, predicate: impl Fn(&Value) -> bool) -> bool {
        self.backlog.iter().any(predicate)
    }

    /// Quits like the desktop does and checks the helper exits cleanly.
    pub fn quit(mut self) {
        self.ok(json!({ "op": "quit" }));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.parent.pump();
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                return;
            }
            assert!(Instant::now() < deadline, "the helper did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}
