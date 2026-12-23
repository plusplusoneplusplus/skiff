# skiff-rules

Decisions proved with [Verus](https://github.com/verus-lang/verus) for every input. An
ordinary build erases the proofs. Check them with `scripts/verus.sh`.

| Module | What is proved |
|--------|----------------|
| `history` | For any order of browser events: a page load counts only if it is the latest one, and only once; a visit or title is reported only for a page that loaded successfully and is still shown |
| `cookies` | A cookie domain matches whole labels only (`notexample.com` is not `example.com`), a cookie without a leading dot goes to its own host only, and a cookie path matches whole segments only |
| `cookies::needs_approval` | During a control turn, a new document skips approval only on the host already shown |
| `der::element` | Splitting a certificate field never overflows or reads past the input, whatever length it claims, and always makes progress |

Assumed, not proved: Verus itself, and that skiff passes these functions the right values.
URL parsing, download approval, the frame tree and everything that talks to WebView2 or
WKWebView are tested, not proved.
