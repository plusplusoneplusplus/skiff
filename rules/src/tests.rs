//! Concrete cases; the `ensures` clauses are proved for all inputs.
use crate::{cookies::*, der::element};

#[test]
fn hosts_match_by_whole_labels() {
    assert!(domain_matches(b"app.example.com", b".Example.com"));
    assert!(domain_matches(b"example.com", b".example.com"));
    assert!(!domain_matches(b"app.example.com", b"example.com"));
    assert!(!domain_matches(b"notexample.com", b".example.com"));
    assert!(of_site(b"example.com", b"app.example.com"));
    assert!(!of_site(b"example.com", b".example.com.evil.test"));
}

#[test]
fn paths_match_by_whole_segments() {
    assert!(path_matches(b"/docs/page", b"/docs"));
    assert!(path_matches(b"/docs/page", b"/docs/"));
    assert!(path_matches(b"/docs", b"/docs"));
    assert!(!path_matches(b"/docs", b"/docs/"));
    assert!(!path_matches(b"/docs/page", b"/doc"));
}

#[test]
fn approval_is_per_host() {
    assert!(!needs_approval(true, Some(b"A.test"), b"a.test"));
    assert!(needs_approval(true, Some(b"a.test"), b"b.a.test"));
    assert!(needs_approval(true, None, b"a.test"));
    assert!(!needs_approval(false, None, b"a.test"));
}

#[test]
fn der_lengths() {
    assert_eq!(element(&[4, 2, 1, 2, 9], 4), Some((&[1, 2][..], &[9][..])));
    assert_eq!(element(&[4, 0x81, 1, 7], 4), Some((&[7][..], &[][..])));
    assert_eq!(element(&[4, 0x80, 0, 0], 4), None);
    assert_eq!(element(&[4, 0x84, 255, 255, 255, 255], 4), None);
    assert_eq!(element(&[4, 0x85, 0, 0, 0, 0, 0], 4), None);
    assert_eq!(element(&[4, 0], 5), None);
}
