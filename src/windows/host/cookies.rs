//! Cookies move in and out of the shared profile. WebView2 reaches the profile only
//! through a view, so any live one does, and a hidden one starts when there is none.
use super::*;
use calls::spawn;

pub fn import(view: &View, cookies: &[protocol::ImportCookie]) -> Result<()> {
    if cookies.is_empty() || cookies.len() > protocol::MAX_IMPORT_COOKIES {
        return Err(windows::core::Error::from(E_INVALIDARG));
    }
    unsafe {
        let manager = view.webview.cast::<ICoreWebView2_2>()?.CookieManager()?;
        // Prepare the whole batch before modifying the shared profile.
        let mut prepared = Vec::with_capacity(cookies.len());
        for item in cookies {
            let url =
                url::Url::parse(&item.url).map_err(|_| windows::core::Error::from(E_INVALIDARG))?;
            let domain = item
                .domain
                .as_deref()
                .or_else(|| url.host_str())
                .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
            let cookie = manager.CreateCookie(
                &HSTRING::from(&item.name),
                &HSTRING::from(&item.value),
                &HSTRING::from(domain),
                &HSTRING::from(&item.path),
            )?;
            cookie.SetIsSecure(item.secure)?;
            cookie.SetIsHttpOnly(item.http_only)?;
            cookie.SetSameSite(match item.same_site {
                protocol::SameSite::Lax => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX,
                protocol::SameSite::Strict => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
                protocol::SameSite::None => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
            })?;
            if let Some(expiry) = item.expiration_date {
                cookie.SetExpires(expiry)?;
            }
            prepared.push(cookie);
        }
        for cookie in prepared {
            manager.AddOrUpdateCookie(&cookie)?;
        }
    }
    Ok(())
}

/// The commands that read the profile's cookies.
pub fn is_read(op: &str) -> bool {
    matches!(op, "cookie-count" | "site-cookies")
}

fn wanted(command: &Command) -> Option<url::Url> {
    let url = command.url.as_deref().filter(|url| allowed_url(url, false))?;
    url::Url::parse(url).ok()
}

pub fn read(state: &State, command: Command) {
    if wanted(&command).is_none() {
        protocol::failure(command.id, "invalid", "An HTTP(S) URL is required.");
        return;
    }
    let (view, started) = {
        let host = state.borrow();
        let mut views = host.views.values().chain(&host.profile_view);
        (views.find(|view| !view.closed.get()).cloned(), host.environment.is_some())
    };
    match view {
        Some(view) => answer_read(&view, &command),
        None if started => start_controller(state, command, None),
        None => {
            state.borrow_mut().pending.push(command);
            if !state.borrow().initializing {
                start_environment(state);
            }
        }
    }
}

/// `site-cookies` is the one command that returns cookie values. Main asks only after the
/// user agreed to share the site. A count carries no names or values.
pub fn answer_read(view: &View, command: &Command) {
    let Some(url) = wanted(command) else { return };
    let (id, share) = (command.id, command.op == "site-cookies");
    let (sender, all) = calls::answer();
    let sender = Cell::new(Some(sender));
    let requested = (|| unsafe {
        view.webview.cast::<ICoreWebView2_2>()?.CookieManager()?.GetCookies(
            w!(""),
            &GetCookiesCompletedHandler::create(Box::new(move |result, list| {
                if let Some(sender) = sender.take() {
                    sender.send(
                        result.and_then(|_| list.map_or(Ok(Vec::new()), |list| all_of(&list))),
                    );
                }
                Ok(())
            })),
        )
    })();
    spawn(async move {
        let cookies = match requested {
            Ok(()) => all.await,
            Err(error) => Some(Err(error)),
        };
        let Some(Ok(cookies)) = cookies else {
            return protocol::failure(id, "invalid", "The browser's cookies are unavailable.");
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |now| now.as_secs_f64());
        let live = cookies
            .into_iter()
            .filter(|cookie| cookie.expiration_date.is_none_or(|expiry| expiry > now));
        protocol::reply(
            id,
            Some(if share {
                let site = url.host_str().unwrap_or_default();
                let cookies: Vec<_> =
                    live.filter(|cookie| protocol::cookie_of_site(site, &cookie.domain)).collect();
                json!({ "cookies": cookies })
            } else {
                let count = live
                    .filter(|cookie| {
                        protocol::cookie_matches(&url, &cookie.domain, &cookie.path, cookie.secure)
                    })
                    .count();
                json!({ "count": count })
            }),
        );
    });
}

/// One cookie as `site-cookies` reports it.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SiteCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    secure: bool,
    http_only: bool,
    /// Absent both for `None` and for a cookie that named no policy: the engine does not
    /// tell them apart.
    same_site: Option<&'static str>,
    expiration_date: Option<f64>,
}

fn all_of(list: &ICoreWebView2CookieList) -> Result<Vec<SiteCookie>> {
    let mut count = 0;
    unsafe { list.Count(&mut count)? };
    (0..count).map(|index| unsafe { site_cookie(&list.GetValueAtIndex(index)?) }).collect()
}

unsafe fn site_cookie(cookie: &ICoreWebView2Cookie) -> Result<SiteCookie> {
    let text = |read: &dyn Fn(*mut PWSTR) -> Result<()>| {
        let mut value = PWSTR::null();
        read(&mut value)?;
        Ok::<_, windows::core::Error>(CoTaskMemPWSTR::from(value).to_string())
    };
    let flag = |read: &dyn Fn(*mut BOOL) -> Result<()>| {
        let mut value = BOOL(0);
        read(&mut value)?;
        Ok::<_, windows::core::Error>(value.as_bool())
    };
    let mut same_site = COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE;
    cookie.SameSite(&mut same_site)?;
    let mut expires = 0.0;
    cookie.Expires(&mut expires)?;
    Ok(SiteCookie {
        name: text(&|value| cookie.Name(value))?,
        value: text(&|value| cookie.Value(value))?,
        domain: text(&|value| cookie.Domain(value))?,
        path: text(&|value| cookie.Path(value))?,
        secure: flag(&|value| cookie.IsSecure(value))?,
        http_only: flag(&|value| cookie.IsHttpOnly(value))?,
        same_site: match same_site {
            COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX => Some("lax"),
            COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT => Some("strict"),
            _ => None,
        },
        expiration_date: (!flag(&|value| cookie.IsSession(value))?).then_some(expires),
    })
}
