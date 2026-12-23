//! Navigation policy for viewer-owned browser tabs.

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_foundation::{NSData, NSDictionary, NSHTTPURLResponse, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationResponse, WKNavigationType, WKWebView,
};

use super::{BrowserHistory, Phase, State, Tab};
use crate::{BROWSER_BLANK_URL, BrowserError, BrowserEventKind, BrowserNavigation, BrowserNotice};

// The document is synthetic; this address is never loaded as a network request.
const STATIC_HTML_URL: &str = "https://ev-static-preview.invalid/";
const STATIC_HTML_CSP: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'";

/// `html` with every `link` tag turned into a `meta` tag, which does
/// nothing with the same attributes. The policy above refuses all that a
/// link can load, but `WebKit` opens a connection for `rel=preconnect`
/// without asking it. A tag's name is always these bytes: the parser
/// decodes nothing in it, and the page has no script to make an element.
fn without_links(html: &str) -> Vec<u8> {
    let mut bytes = html.as_bytes().to_vec();
    let mut from = 0;
    while let Some(at) = bytes[from..].iter().position(|&b| b == b'<') {
        let name = from + at + 1;
        from = name;
        let ends = bytes
            .get(name + 4)
            .is_none_or(|b| matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>'));
        if let Some(tag) = bytes.get_mut(name..name + 4)
            && ends
            && tag.eq_ignore_ascii_case(b"link")
        {
            tag.copy_from_slice(b"meta");
        }
    }
    bytes
}

fn is_static_document(url: Option<Retained<NSURL>>) -> bool {
    url.and_then(|url| url.absoluteString())
        .is_some_and(|url| url == NSString::from_str(STATIC_HTML_URL))
}

pub(super) fn static_html_action(action: &WKNavigationAction) -> bool {
    // SAFETY: WebKit lends a live action within the policy callback.
    unsafe {
        action
            .targetFrame()
            .is_some_and(|frame| frame.isMainFrame())
            && !action.shouldPerformDownload()
            && is_static_document(action.request().URL())
    }
}

pub(super) fn static_html_response(response: &WKNavigationResponse) -> bool {
    // SAFETY: WebKit lends a live response within the policy callback.
    unsafe {
        response.isForMainFrame()
            && response.canShowMIMEType()
            && is_static_document(response.response().URL())
    }
}

pub(super) fn private_action(action: &WKNavigationAction) -> bool {
    // SAFETY: WebKit lends a live action within the policy callback.
    unsafe {
        action.targetFrame().is_some()
            && !action.shouldPerformDownload()
            && action
                .request()
                .URL()
                .is_some_and(|url| address_allowed(&url))
    }
}

pub(super) fn private_action_notice(action: &WKNavigationAction) -> Option<BrowserNotice> {
    // SAFETY: WebKit lends the action throughout the policy callback.
    unsafe {
        // Scripted anchor activations can report LinkActivated without a mouse button.
        if action.navigationType() != WKNavigationType::LinkActivated || action.buttonNumber() == 0
        {
            return None;
        }
        if action.shouldPerformDownload() {
            Some(BrowserNotice::Download)
        } else if action.targetFrame().is_none() {
            Some(BrowserNotice::NewWindow)
        } else {
            None
        }
    }
}

pub(super) fn private_response(response: &WKNavigationResponse) -> bool {
    // SAFETY: WebKit lends a live response within the policy callback.
    let url_response = unsafe {
        if !response.canShowMIMEType() {
            return false;
        }
        response.response()
    };
    if !url_response.URL().is_some_and(|url| address_allowed(&url)) {
        return false;
    }
    url_response
        .downcast::<NSHTTPURLResponse>()
        .map_or(true, |http| {
            http.valueForHTTPHeaderField(&NSString::from_str("Content-Disposition"))
                .is_none_or(|value| {
                    !value
                        .to_string()
                        .split(';')
                        .next()
                        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
                })
        })
}

fn address_allowed(url: &NSURL) -> bool {
    if url
        .absoluteString()
        .is_some_and(|url| url == NSString::from_str(BROWSER_BLANK_URL))
    {
        return true;
    }
    url.scheme().is_some_and(|scheme| {
        let scheme = scheme.to_string();
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }) && url.host().is_some_and(|host| host.length() != 0)
        && url.user().is_none()
        && url.password().is_none()
}

pub(in crate::mac) fn address(value: &str) -> Result<Retained<NSURL>, BrowserError> {
    if value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(BrowserError::InvalidInput);
    }
    NSURL::URLWithString(&NSString::from_str(value))
        .filter(|url| address_allowed(url))
        .ok_or(BrowserError::OriginDenied)
}

pub(super) fn show_location(state: &State, web: &WKWebView, loading: bool) {
    // SAFETY: all getters are on the live main-thread view.
    let location = unsafe {
        BrowserNavigation {
            url: web
                .URL()
                .and_then(|url| url.absoluteString())
                .map_or_else(|| BROWSER_BLANK_URL.to_owned(), |url| text_of(&url, 4096)),
            title: web
                .title()
                .map_or_else(String::new, |title| text_of(&title, 256)),
            loading,
            can_go_back: web.canGoBack(),
            can_go_forward: web.canGoForward(),
        }
    };
    state.notify(BrowserEventKind::Navigation(location));
}

fn text_of(value: &NSString, limit: usize) -> String {
    if value.length() > limit {
        return String::new();
    }
    value
        .to_string()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn history_available(web: &WKWebView, movement: BrowserHistory) -> bool {
    // SAFETY: reads the current history of a live main-thread view.
    unsafe {
        match movement {
            BrowserHistory::Back => web.canGoBack(),
            BrowserHistory::Forward => web.canGoForward(),
            BrowserHistory::Reload => true,
        }
    }
}

fn traverse(web: &WKWebView, movement: BrowserHistory) -> Option<Retained<WKNavigation>> {
    // SAFETY: WebKit owns the live history and checks the navigation policy.
    unsafe {
        match movement {
            BrowserHistory::Back => web.goBack(),
            BrowserHistory::Forward => web.goForward(),
            BrowserHistory::Reload => web.reload(),
        }
    }
}

impl Tab {
    pub(super) fn navigate(&self, url: &str) -> Result<(), BrowserError> {
        let url = address(url)?;
        self.load(&url)
    }

    pub(super) fn load(&self, url: &NSURL) -> Result<(), BrowserError> {
        let request = NSURLRequest::requestWithURL(url);
        // SAFETY: the view is live and the URL has passed the private policy.
        let nav = unsafe { self.view.loadRequest(&request) };
        self.state.track_navigation(nav)
    }

    pub(super) fn load_static_html(&self, html: &str) -> Result<(), BrowserError> {
        let url = NSURL::URLWithString(&NSString::from_str(STATIC_HTML_URL))
            .ok_or(BrowserError::OpenFailed)?;
        let headers = NSDictionary::from_slices(
            &[
                &*NSString::from_str("Content-Type"),
                &*NSString::from_str("Content-Security-Policy"),
                &*NSString::from_str("X-DNS-Prefetch-Control"),
            ],
            &[
                &*NSString::from_str("text/html; charset=utf-8"),
                &*NSString::from_str(STATIC_HTML_CSP),
                &*NSString::from_str("off"),
            ],
        );
        let response = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
            NSHTTPURLResponse::alloc(),
            &url,
            200,
            None,
            Some(&headers),
        )
        .ok_or(BrowserError::OpenFailed)?;
        let request = NSURLRequest::requestWithURL(&url);
        let bytes = NSData::with_bytes(&without_links(html));
        // SAFETY: the main-thread view and response objects are live. The
        // supplied bytes are this request's whole response, not a file grant.
        let nav = unsafe {
            self.view
                .loadSimulatedRequest_response_responseData(&request, &response, &bytes)
        };
        self.state.track_navigation(Some(nav))
    }

    pub(super) fn navigate_history(&self, movement: BrowserHistory) -> Result<(), BrowserError> {
        if !history_available(&self.view, movement) {
            return Ok(());
        }
        self.state.track_navigation(traverse(&self.view, movement))
    }
}

impl State {
    fn track_navigation(&self, nav: Option<Retained<WKNavigation>>) -> Result<(), BrowserError> {
        let nav = nav.ok_or(BrowserError::OpenFailed)?;
        *self.navigation.borrow_mut() = Some(nav);
        self.phase.set(Phase::Loading);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_become_inert_and_the_rest_stays() {
        let html = "<LiNk rel=preconnect href=x><p>é < link <link/><<link></p><linker><";
        let want = "<meta rel=preconnect href=x><p>é < link <meta/><<meta></p><linker><";
        assert_eq!(super::without_links(html), want.as_bytes());
        for whole in ["", "<", "<lin", "<!doctype html><a>link</a>"] {
            assert_eq!(super::without_links(whole), whole.as_bytes());
        }
    }

    #[test]
    fn private_addresses_require_http_or_https_without_credentials() {
        for url in [
            "https://example.test/",
            "http://127.0.0.1:8080/",
            "about:blank",
        ] {
            assert!(address(url).is_ok(), "{url}");
        }
        for url in [
            "file:///etc/hosts",
            "javascript:alert(1)",
            "https://user:pass@example.test/",
            "mailto:test@example.test",
        ] {
            assert_eq!(address(url), Err(BrowserError::OriginDenied), "{url}");
        }
    }
}
