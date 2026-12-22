# Protocol

Version 1. One JSON object per line, over the helper's stdin and stdout. Start
`skiff <absolute-profile-directory>`, wait for `ready`, then send commands.
The commands, replies and events are the same on Windows and macOS except
where a line says otherwise.

```
<- {"event":"ready","protocol":1,"engine":"webview2"}
-> {"id":1,"op":"open","viewId":"tab","url":"https://example.com/","parent":"132456"}
<- {"id":1,"ok":true}
-> {"id":2,"op":"evaluate","viewId":"tab","expression":"document.title"}
<- {"id":2,"ok":true,"result":{"value":"Example Domain"}}
-> {"id":3,"op":"nav","viewId":"gone","action":"back"}
<- {"id":3,"ok":false,"reason":"not-found","message":"Browser view not found."}
```

The version changes when an existing caller would break. New commands, fields
and events do not change it, so ignore the ones you do not know. A field in a
command that the helper does not know is refused.

`skiff --check` prints `{"available":…,"reason":…,"message":…}` and exits:
whether this machine can host a browser.

## Commands

Every command has a numeric `id` above 0 and an `op`; all but `quit`, `clear`
and the profile's cookie commands name a view with `viewId`. `?` marks an
optional field.

### Views

| Op | Fields | What it does |
| --- | --- | --- |
| `open` | `url`, `parent?`, `bounds?`, `visible?`, `pageZoomPercent?`, `tabShortcuts?`, `navigationGate?` | Opens a view on an HTTP(S) address or `about:blank`. `parent` is the window it belongs to, as a decimal string: the `HWND` (required on Windows) or the macOS window number. `visible` says whether that window is on show. |
| `bounds` | `bounds` | Places the view: `{x, y, width, height, contentOrigin?}` in device-independent pixels. `contentOrigin` is where the parent window's content starts on screen, in the system's own units: physical pixels on Windows, points on macOS. `null` or an empty size hides the view. |
| `parent` | `visible`, `parent?` | Reports the parent window shown, hidden or replaced. Windows needs only the check: child windows follow by themselves. |
| `background` | `enabled` | Keeps a view without a place drawing, for work nobody watches. |
| `focus`, `focus-host` | | Gives the keyboard to the page, or back to the app. |
| `close` | | Closes the view and its popups. |

### Pages

| Op | Fields | What it does |
| --- | --- | --- |
| `navigate` | `url`, `approved?` | Loads an address. `approved` also tells the navigation gate the user agreed to that site. |
| `nav` | `action` | `back`, `forward`, `reload` or `stop`. |
| `page-zoom` | `pageZoomPercent` | 50 to 200 in steps of 25. |
| `print` | | Opens the print dialog. Refused when the view is not visible. |
| `site-info` | `url` | `{certificateError, certificate?}` for the site of `url`, if the page is on it. |
| `view-state` | | What the view shows now, for diagnosis: at least `mode`, `visible`, `key` and `page` (as in the `state` event). |
| `tab-shortcuts` | `tabShortcuts` | Reports Ctrl/Cmd+1–9 and holding Ctrl/Cmd, for switching tabs. |

### Control

| Op | Fields | What it does |
| --- | --- | --- |
| `evaluate` | `expression`, `world?`, `frame?`, `guard?`, `then?` | Runs JavaScript and replies `{value}` with its JSON value; promises are awaited. `world` is `page` for the page's own globals or a name for an isolated world. `frame` is an id from `frames`. `guard` holds statements to run first; `then` is a function applied to the value. |
| `frames` | `enabled?` | `{frames: […]}`, parents first, and reports changes from then on. On Windows tracking starts with the first `frames` and `enabled: false` stops it; macOS always tracks. |
| `input` | `input` | One mouse, key or text event; see below. |
| `screenshot` | `rect`, `scale?`, `format?`, `quality?` | `{data}`: base64 of a viewport area in CSS pixels. `scale` is 0 to 1, `format` is `png` or `jpeg`, `quality` 0 to 100. |
| `capture-annotation` | | A PNG data URL of the whole view, up to 28 MB. |
| `pixel-ratio` | | `{value}`: device pixels per CSS pixel, zoom included. |
| `focus-emulation` | `enabled` | Makes the page believe it has the keyboard. |
| `navigation-gate` | `navigationGate` | Holds navigations to other sites and reports each as a `navigation-gate` event. While it is on, pages cannot ask the user anything. |
| `navigation-decision` | `gateId`, `allow` | Answers one. |
| `control-activity` | `turnId` | Shows a popup as controlled, with a Stop button; `null` ends it. |
| `cdp`, `cdp-subscribe` | `method`, `params?`, `sessionId?`, `enabled` | Windows only: raw DevTools protocol calls and a fixed set of events. |

Input points are CSS pixels of the viewport. `modifiers` adds up 1 Alt,
2 Control, 4 Meta and 8 Shift.

```
{"kind":"mouse","type":"move|down|up|wheel","x":10,"y":20,"clickCount":1,"deltaX":0,"deltaY":120}
{"kind":"key","type":"down|up|char","key":"a","code":"KeyA","modifiers":0,"text":"a","unmodifiedText":"a","commands":["selectAll"]}
{"kind":"text","text":"typed at once"}
```

`commands` are editing actions the key performs whatever the system binds to
it: `selectAll`, `copy`, `cut`, `paste`, `undo` or `redo`.

### Profile

| Op | Fields | What it does |
| --- | --- | --- |
| `import-cookies`, `import-profile-cookies` | `cookies` | Adds up to 200 cookies through a view, or without one. |
| `cookie-count` | `url` | `{count}` of the cookies an address would be sent. |
| `site-cookies` | `url` | `{cookies: […]}`: every cookie of a site and its subdomains, with values. Ask the user first. |
| `clear` | | Deletes the profile's browsing data. |
| `quit` | | Ends the helper. |

### Downloads

| Op | Fields | What it does |
| --- | --- | --- |
| `download-decide` | `downloadId`, `action`, `destination?` | Answers a `download` event: `approve` with an absolute path, or `cancel`. |
| `download-action` | `downloadId`, `action` | `pause`, `resume` or `cancel` a running one. |

## Failures

A failed command replies `{"id":…,"ok":false,"reason":…,"message":…}` and
harms nothing else. `message` is for people; `reason` is one of:

| Reason | Meaning |
| --- | --- |
| `invalid` | Unknown command, bad field, or not possible now. |
| `not-found` | No such view, or it closed. |
| `evaluation-failed` | The script threw, or its document went away. |
| `capture-failed` | The page could not be drawn. |
| `runtime-crashed` | The page's process ended; `nav` `reload` starts it again. |
| `no-window`, `startup-failed`, `cleanup-failed`, `native-unavailable` | The system refused. |

A line without a usable `id` is answered by a `command-rejected` event. A
failure with `id` 0 means the helper itself cannot go on. Lines are capped at
1 MiB both ways, except the two captures' replies; a larger event is left out.

## Events

Events carry `viewId`, except `ready` and `command-rejected`.

| Event | Fields |
| --- | --- |
| `state` | `state`: `{engine, url, title, canGoBack, canGoForward, loading, error?, errorCode?, favicon?}`, on every change. `favicon` is Windows only. |
| `visited`, `title-updated` | `url`, `title`, `sourceViewId`: for a history list. |
| `new-tab` | `url` a page wants opened in a tab. |
| `popup-opened`, `popup-closed` | `rootId`, and `url` when opened. Popups are views of their own: `<root>:popup:<n>`. |
| `fullscreen` | `fullscreen`: the page wants the whole window. |
| `navigation-gate` | `gateId`, `url` |
| `frame-navigated` | `frameId`, `parentFrameId`, `owner`, `token`, `url`, `origin`, `name` |
| `frame-detached` | `frameId` |
| `control-focused` | The page took the keyboard. |
| `focus-host` | Tab left the page; the app should take the keyboard. |
| `control-stop` | `turnId`: Stop was pressed in a popup. |
| `tab-shortcut-requested` | `digit` |
| `tab-modifier` | `held` |
| `close-requested`, `open-menu-requested`, `reopen-closed-requested`, `focus-address-requested` | The matching browser shortcut was pressed. |
| `download` | `downloadId`, `url`, `filename`: held until `download-decide`. With `reason` instead of an id, it was refused. |
| `download-progress` | `downloadId`, `state`, `received`, `total`, `canPause`, `canResume`, `final` |
| `download-error` | A download could not start. |
| `application`, `document-starting`, `cdp-event`, `cdp-error` | Windows only: ClickOnce applications and raw DevTools. |

## What the user is asked directly

Page dialogs, uploads, HTTP sign-in, printing and find in page are native and
need nothing from the caller. So are requests for the camera and microphone,
and on Windows for location, notifications and reading the clipboard. A page
that is hidden, or held by the navigation gate, is refused without asking.
