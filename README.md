# skiff

A small native browser helper and its reusable Rust contracts. On Windows
(x64) it hosts a WebView2 browser; on macOS (14 or later) it hosts a
WKWebView browser. On Linux it builds and reports itself unavailable.
[CoC](https://github.com/plusplusoneplusplus/shortcuts) uses it for its
in-app browser.

## Build

```sh
cargo build --release          # target/release/skiff (or skiff.exe)
cargo install --path .
```

Windows needs the WebView2 Runtime. The default `native-host` feature builds
the `skiff` binary and the platform backend. Rust hosts that only need the
shared contracts (cookie DTOs, framing limits, download and history helpers)
can depend on the library without native UI dependencies:

```toml
skiff = { git = "https://github.com/plusplusoneplusplus/skiff", tag = "v0.1.0", default-features = false }
```

## Protocol

Launch `skiff <absolute-profile-directory>` with piped stdin and stdout. The
profile must have one owner; `.skiff-profile-lock` is held until the process
exits.

The helper exchanges newline-delimited JSON. It first emits a `ready` event
with the `protocol` version and the `engine` in use. The commands, their rules
and their replies are the same on every engine and live in
[`src/protocol.rs`](src/protocol.rs); the version changes only when an
existing caller would break. Commands carry a numeric `id` and an `op`, and replies echo the `id`.
Unsolicited events identify their view with `viewId`. Send
`{"id":1,"op":"quit"}` to shut down. Normal frames are capped at 1 MiB; only
correlated annotation capture replies may use the 28 MB limit. Diagnostics go
to stderr.

A command that is malformed, unknown or refused fails alone with reason
`invalid`; a line without a usable id is reported as a `command-rejected`
event. An event too large to send is left out. A
failure with id 0 means the helper itself cannot continue.

Application authorization and download destination selection belong to the
caller; the helper enforces its own native navigation and path checks.

## Development

`scripts/ci.sh` runs what CI runs: formatting, clippy and tests with and
without the native host, on Linux, Windows and macOS. CI then opens real pages in
WebView2 and WKWebView, which needs a desktop session:

```sh
cargo test --tests -- --ignored --test-threads=1
```

History before this repository was created lives in CoC
(`packages/coc-native/rust/skiff`, earlier `rust/webview2` and
`rust/wkwebview`); imported commits carry an `Original-commit:` trailer.

## License

MIT
