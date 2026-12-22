//! The profile every view shares: its cookies and browsing data.
use super::*;

/// The profile's dedicated persistent store; every view and profile op uses it.
pub(super) fn data_store(
    mtm: MainThreadMarker,
) -> Result<Retained<WKWebsiteDataStore>, &'static str> {
    let store_id =
        DATA_STORE.with(|cell| cell.get().cloned()).ok_or("Browser profile unavailable.")?;
    let uuid = NSUUID::from_string(&NSString::from_str(&store_id))
        .ok_or("Browser profile unavailable.")?;
    // One shared instance: cookies set through a short-lived instance are dropped with it.
    Ok(STORE.with(|cell| {
        cell.get_or_init(|| unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&uuid, mtm) })
            .clone()
    }))
}

/// Bounds the cookie flush on quit; the desktop waits longer before it kills the helper.
pub(super) const QUIT_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

/// WebKit's network process saves cookies to disk lazily, so exiting right after a
/// cookie change drops it from the persistent profile. Flush first, then exit.
pub(super) fn exit_after_cookie_flush(id: Option<u64>) {
    let exit = move || {
        if let Some(id) = id {
            protocol::success(id);
        }
        std::process::exit(0);
    };
    let flush = sel!(_flushCookiesToDiskWithCompletionHandler:);
    let Some(cookie_store) = STORE
        .with(|cell| cell.get().map(|store| unsafe { store.httpCookieStore() }))
        .filter(|cookie_store| cookie_store.respondsToSelector(flush))
    else {
        return exit();
    };
    let done = RcBlock::new(exit);
    let _: () =
        unsafe { msg_send![&*cookie_store, _flushCookiesToDiskWithCompletionHandler: &*done] };
    let when = DispatchTime::try_from(QUIT_FLUSH_TIMEOUT).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, exit);
}

pub(super) fn object<T: Message>(value: Retained<T>) -> Retained<AnyObject> {
    // Every Objective-C object is an AnyObject.
    unsafe { Retained::cast_unchecked(value) }
}

pub(super) fn ns_cookie(
    cookie: &protocol::ImportCookie,
    domain: &str,
) -> Option<Retained<objc2_foundation::NSHTTPCookie>> {
    use objc2_foundation::{
        NSDate, NSHTTPCookie, NSHTTPCookieDomain, NSHTTPCookieExpires, NSHTTPCookieName,
        NSHTTPCookiePath, NSHTTPCookieSameSiteLax, NSHTTPCookieSameSitePolicy,
        NSHTTPCookieSameSiteStrict, NSHTTPCookieSecure, NSHTTPCookieValue,
    };
    let text = |value: &str| object(NSString::from_str(value));
    let http_only = NSString::from_str("HttpOnly");
    let mut keys: Vec<&NSString> =
        unsafe { vec![NSHTTPCookieName, NSHTTPCookieValue, NSHTTPCookieDomain, NSHTTPCookiePath] };
    let mut values =
        vec![text(&cookie.name), text(&cookie.value), text(domain), text(&cookie.path)];
    if cookie.secure {
        keys.push(unsafe { NSHTTPCookieSecure });
        values.push(text("TRUE"));
    }
    if cookie.http_only {
        keys.push(&http_only);
        values.push(text("TRUE"));
    }
    let same_site = match cookie.same_site {
        protocol::SameSite::Lax => Some(unsafe { NSHTTPCookieSameSiteLax }),
        protocol::SameSite::Strict => Some(unsafe { NSHTTPCookieSameSiteStrict }),
        protocol::SameSite::None => None,
    };
    if let Some(policy) = same_site {
        keys.push(unsafe { NSHTTPCookieSameSitePolicy });
        values.push(object(policy.retain()));
    }
    if let Some(expiry) = cookie.expiration_date {
        keys.push(unsafe { NSHTTPCookieExpires });
        values.push(object(NSDate::dateWithTimeIntervalSince1970(expiry)));
    }
    let properties = NSDictionary::from_retained_objects(&keys, &values);
    unsafe { NSHTTPCookie::cookieWithProperties(&properties) }
}

/// A stored cookie for main; none for one that has expired.
pub(super) fn cookie_json(
    cookie: &objc2_foundation::NSHTTPCookie,
    now: f64,
) -> Option<serde_json::Value> {
    use objc2_foundation::{NSHTTPCookieSameSiteLax, NSHTTPCookieSameSiteStrict};
    let expiry = cookie.expiresDate().map(|date| date.timeIntervalSince1970());
    if expiry.is_some_and(|expiry| expiry <= now) {
        return None;
    }
    // WebKit reports no policy both for SameSite=None and for a cookie that named none.
    let same_site = cookie.sameSitePolicy().and_then(|policy| {
        if *policy == *unsafe { NSHTTPCookieSameSiteLax } {
            Some("lax")
        } else if *policy == *unsafe { NSHTTPCookieSameSiteStrict } {
            Some("strict")
        } else {
            None
        }
    });
    Some(json!({
        "name": cookie.name().to_string(),
        "value": cookie.value().to_string(),
        "domain": cookie.domain().to_string(),
        "path": cookie.path().to_string(),
        "secure": cookie.isSecure(),
        "httpOnly": cookie.isHTTPOnly(),
        "sameSite": same_site,
        "expirationDate": expiry,
    }))
}

/// Ops on the profile's shared data store rather than one view.
pub(super) fn profile_command(
    command: &Command,
    mtm: MainThreadMarker,
) -> Result<(), &'static str> {
    let store = data_store(mtm)?;
    let id = command.id;
    match command.op.as_str() {
        "import-profile-cookies" => {
            let cookies = command.cookies.as_deref().unwrap_or_default();
            if cookies.is_empty() || cookies.len() > protocol::MAX_IMPORT_COOKIES {
                return Err("Cookie import failed. Nothing was added.");
            }
            // Prepare the whole batch before modifying the shared profile.
            let prepared = cookies
                .iter()
                .map(|cookie| ns_cookie(cookie, &protocol::import_cookie_domain(cookie)?))
                .collect::<Option<Vec<_>>>()
                .ok_or("Cookie import failed. Nothing was added.")?;
            let remaining = Rc::new(Cell::new(prepared.len()));
            let cookie_store = unsafe { store.httpCookieStore() };
            for cookie in prepared {
                let remaining = remaining.clone();
                let done = RcBlock::new(move || {
                    remaining.set(remaining.get() - 1);
                    if remaining.get() == 0 {
                        protocol::success(id);
                    }
                });
                unsafe { cookie_store.setCookie_completionHandler(&cookie, Some(&done)) };
            }
        }
        "cookie-count" => {
            // Count only: names and values never leave the helper.
            let url = command
                .url
                .as_deref()
                .filter(|url| protocol::allowed_url(url, false))
                .and_then(|url| url::Url::parse(url).ok())
                .ok_or("An HTTP(S) URL is required.")?;
            let done = RcBlock::new(
                move |cookies: std::ptr::NonNull<
                    objc2_foundation::NSArray<objc2_foundation::NSHTTPCookie>,
                >| {
                    let now = objc2_foundation::NSDate::now().timeIntervalSince1970();
                    let count = unsafe { cookies.as_ref() }
                        .iter()
                        .filter(|cookie| {
                            cookie
                                .expiresDate()
                                .is_none_or(|date| date.timeIntervalSince1970() > now)
                                && protocol::cookie_matches(
                                    &url,
                                    &cookie.domain().to_string(),
                                    &cookie.path().to_string(),
                                    cookie.isSecure(),
                                )
                        })
                        .count();
                    protocol::reply(id, Some(json!({ "count": count })));
                },
            );
            unsafe { store.httpCookieStore().getAllCookies(&done) };
        }
        // The one op that returns cookie values. Main asks only after the user agreed to share the site.
        "site-cookies" => {
            let site = command
                .url
                .as_deref()
                .filter(|url| protocol::allowed_url(url, false))
                .and_then(|url| url::Url::parse(url).ok())
                .and_then(|url| url.host_str().map(str::to_string))
                .ok_or("An HTTP(S) URL is required.")?;
            let done = RcBlock::new(
                move |cookies: std::ptr::NonNull<
                    objc2_foundation::NSArray<objc2_foundation::NSHTTPCookie>,
                >| {
                    let now = objc2_foundation::NSDate::now().timeIntervalSince1970();
                    let cookies = unsafe { cookies.as_ref() }
                        .iter()
                        .filter(|cookie| {
                            protocol::cookie_of_site(&site, &cookie.domain().to_string())
                        })
                        .filter_map(|cookie| cookie_json(&cookie, now))
                        .collect::<Vec<_>>();
                    protocol::reply(id, Some(json!({ "cookies": cookies })));
                },
            );
            unsafe { store.httpCookieStore().getAllCookies(&done) };
        }
        "clear" => {
            let done = RcBlock::new(move || protocol::success(id));
            unsafe {
                store.removeDataOfTypes_modifiedSince_completionHandler(
                    &WKWebsiteDataStore::allWebsiteDataTypes(mtm),
                    &objc2_foundation::NSDate::distantPast(),
                    &done,
                );
            }
        }
        _ => unreachable!("profile op"),
    }
    Ok(())
}
