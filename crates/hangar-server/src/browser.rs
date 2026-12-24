//! What only browsers need: sessions that they keep as cookies, and the pages of the web interface.

use std::sync::Arc;

use axum::extract::{FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::post;
use axum::{Json, Router};
use hangar_types::api::{BrowserSignIn, FinishSignIn, GoTo, Person, Redeem, Session, SignIn};

use crate::error::{Error, Result, refuse};
use crate::oidc::{Answer, Next, Place};
use crate::people::Caller;
use crate::web::{App, From, Shared, unknown};

// The files of `web/dist/files`, by path, as `FILES`. There are none if that wasn't built before the server.
include!(concat!(env!("OUT_DIR"), "/files.rs"));

/// Has the token of a session.
const SESSION: &str = "hangar-session";

/// Has the secret of who is at the company's provider to sign in.
const SIGN_IN: &str = "hangar-sign-in";

/// The longest that browsers allow. The server knows itself when a session ends.
const LONG: u32 = 400 * 24 * 60 * 60;

/// As long as the server remembers it.
const TIME_TO_SIGN_IN: u32 = 10 * 60;

/// The pages load nothing from elsewhere, and no other page can have them inside it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data:; connect-src 'self'; \
                      base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// How browsers reach the server.
pub struct Browsers {
    /// The server's address, as people type it.
    pub address: String,
    /// Whether that is only over HTTPS.
    pub is_encrypted: bool,
    /// Whether requests come from a proxy, which says for which host.
    pub has_proxy: bool,
}

type Cookie = [(HeaderName, String); 1];

impl Browsers {
    /// A browser takes one with this start only over HTTPS, and only from this very host.
    fn name(&self, name: &str) -> String {
        if self.is_encrypted { format!("__Host-{name}") } else { name.to_owned() }
    }

    fn cookie(&self, name: &str, value: &str, sent: &str, seconds: u32) -> Cookie {
        let secure = if self.is_encrypted { "; Secure" } else { "" };
        let name = self.name(name);
        [(header::SET_COOKIE, format!("{name}={value}; Path=/; Max-Age={seconds}; HttpOnly; SameSite={sent}{secure}"))]
    }

    fn keep(&self, session: &Session) -> Cookie {
        self.cookie(SESSION, &session.token, "Strict", LONG)
    }

    /// Has the browser forget its session.
    pub fn forget(&self) -> Cookie {
        self.cookie(SESSION, "", "Strict", 0)
    }

    fn find(&self, headers: &HeaderMap, name: &str) -> Option<String> {
        let name = self.name(name);
        let cookies = headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok()).flat_map(|text| text.split(';'));
        let (_, value) = cookies.filter_map(|cookie| cookie.trim().split_once('=')).find(|(other, _)| *other == name)?;
        Some(value.to_owned())
    }

    /// The token that the browser has, if it is one that has any. Refuses requests that another site has it send.
    pub fn token(&self, parts: &Parts) -> Result<Option<String>> {
        let token = self.find(&parts.headers, SESSION);
        if token.is_some() {
            self.check_own(parts)?;
        }
        Ok(token)
    }

    /// Refuses requests that aren't from the server's own pages.
    fn check_own(&self, parts: &Parts) -> Result<()> {
        let given = |name: &str| parts.headers.get(name).and_then(|value| value.to_str().ok());
        let is_own = match (given("sec-fetch-site"), given("origin")) {
            (Some(site), _) => site == "same-origin",
            // Older browsers don't say the first, and some don't for WebSockets.
            (None, Some(origin)) => {
                let host = |address: &str| address.split_once("://").map(|(_, host)| host.trim_end_matches('/').to_owned());
                let hosts = [given("host").map(str::to_owned), given("x-forwarded-host").filter(|_| self.has_proxy).map(str::to_owned)];
                hosts.into_iter().chain([host(&self.address)]).flatten().any(|known| Some(known) == host(origin))
            }
            // Others can't read the answer, and nothing is changed by it.
            (None, None) => parts.method == Method::GET,
        };
        if !is_own {
            refuse!(FORBIDDEN, "This request comes from another site");
        }
        Ok(())
    }
}

/// A request of the server's own pages.
struct Own;

impl FromRequestParts<Arc<App>> for Own {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self> {
        app.browsers.check_own(parts).map(|()| Self)
    }
}

pub fn for_sessions() -> Router<Arc<App>> {
    Router::new()
        .route("/browser/sign-in", post(sign_in))
        .route("/browser/sign-in/code", post(redeem))
        .route("/browser/sign-in/provider", post(begin_sign_in))
}

async fn sign_in(State(app): Shared, _: Own, From(address): From, Json(body): Json<SignIn>) -> Result<(Cookie, Json<Person>)> {
    let session = app.people.sign_in(&body.name, body.password, &body.computer, &address).await?;
    Ok((app.browsers.keep(&session), Json(session.person)))
}

async fn redeem(State(app): Shared, _: Own, From(address): From, Json(body): Json<Redeem>) -> Result<(Cookie, Json<Person>)> {
    let session = app.people.redeem(&body.code, body.password, &body.computer, &address).await?;
    Ok((app.browsers.keep(&session), Json(session.person)))
}

async fn begin_sign_in(
    State(app): Shared,
    _: Own,
    From(address): From,
    headers: HeaderMap,
    Json(begin): Json<BrowserSignIn>,
) -> Result<(Cookie, Json<GoTo>)> {
    let caller: Option<Caller> = match app.browsers.find(&headers, SESSION).filter(|_| begin.link) {
        Some(token) => Some(app.people.caller(&token, address.clone()).await?),
        None if begin.link => refuse!(UNAUTHORIZED, "You are not signed in"),
        None => None,
    };
    let (address, secret) = app.people.begin_in_browser(begin, caller, &address).await?;
    // The browser comes back from another site, for which it wouldn't send a strict one.
    Ok((app.browsers.cookie(SIGN_IN, &secret, "Lax", TIME_TO_SIGN_IN), Json(GoTo { address })))
}

/// Where the provider sends browsers. Those that began here are signed in by it.
pub async fn return_from_provider(State(app): Shared, From(address): From, headers: HeaderMap, Query(answer): Query<Answer>) -> Response {
    let Next { place, is_linked, computer, code } = match app.people.take_back(answer).await {
        Ok(next) => next,
        Err(error) => return failed(&error),
    };
    match place {
        Place::Port(port) => Redirect::to(&format!("http://127.0.0.1:{port}/?code={code}")).into_response(),
        Place::Page => {
            let ask = format!("On {}, <code>hangar login</code> asks for this code:", escape(&computer));
            let warn = "Give it to nobody. If you didn't run that command yourself, close this page.";
            page(StatusCode::OK, &format!("<p>{ask}</p><p><strong><code>{code}</code></strong></p><p>{warn}</p>"))
        }
        Place::Browser => {
            let verifier = app.browsers.find(&headers, SIGN_IN).unwrap_or_default();
            match app.people.finish(FinishSignIn { code, verifier }, &address).await {
                // The browser sends the new cookie with what that page asks for, though not with the request for the page itself.
                Ok(session) => (app.browsers.keep(&session), Redirect::to(if is_linked { "/account" } else { "/" })).into_response(),
                Err(error) => failed(&error),
            }
        }
    }
}

fn failed(error: &Error) -> Response {
    page(StatusCode::BAD_REQUEST, &format!("<p>{}</p><p><a href=/>Back to Hangar</a></p>", escape(&error.text())))
}

/// One of the few pages that are there without the web interface.
fn page(status: StatusCode, text: &str) -> Response {
    let page = format!(
        "<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content='width=device-width'><title>Hangar</title>
<style>:root {{ color-scheme: light dark }} body {{ font: 1rem/1.5 system-ui, sans-serif; max-width: 34rem; margin: 15vh auto; padding: 0 1rem }}
strong {{ font-size: 1.3rem }}</style><h1>Hangar</h1>{text}</html>"
    );
    let headers = [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"),
    ];
    (status, headers, Html(page)).into_response()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A file of the web interface. Which page an address means is for the interface to know, so all of them are the same file.
pub async fn file(method: Method, address: Uri, headers: HeaderMap) -> Response {
    if !matches!(method, Method::GET | Method::HEAD) {
        return unknown().await;
    }
    let find = |path: &str| FILES.iter().find(|(name, _)| *name == path).map(|(_, bytes)| *bytes);
    let path = address.path().trim_start_matches('/');
    let is_named = path.starts_with("assets/");
    let path = if is_named || find(path).is_some() { path } else { "index.html" };
    let Some(bytes) = find(path) else {
        let text = if is_named { "<p>There is no such file.</p>" } else { "<p>This server was built without its web interface.</p>" };
        return page(StatusCode::NOT_FOUND, text);
    };
    let takes_packed =
        headers.get(header::ACCEPT_ENCODING).and_then(|value| value.to_str().ok()).is_some_and(|value| value.contains("gzip"));
    let packed = find(&format!("{path}.gz")).filter(|_| takes_packed);
    let kind = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    let headers = [
        (header::CONTENT_TYPE, kind),
        // Their names say what is in them, so another version has others.
        (header::CACHE_CONTROL, if is_named { "public, max-age=31536000, immutable" } else { "no-cache" }),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (HeaderName::from_static("cross-origin-opener-policy"), "same-origin"),
        (header::VARY, "accept-encoding"),
    ];
    let mut response = (headers, packed.unwrap_or(bytes)).into_response();
    if packed.is_some() {
        response.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}
