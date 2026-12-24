//! Signs people in with the accounts of a company's provider, by OpenID Connect.
//!
//! The browser goes to the provider, which sends it back to the server with a code. The server asks the provider itself whose that is. It
//! then gives the browser a code of its own, for the command that began this. Nobody else can use it, as only that has the secret whose
//! hash it began with. If the browser itself began, it has the secret as a cookie.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use axum::http::StatusCode;
use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use clap::Args;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::task::spawn_blocking;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

use crate::error::{self, Error, refuse};
use crate::secrets;

/// Where the provider sends browsers back to. An administrator tells the provider so.
pub const RETURN: &str = "/sign-in/return";

/// How long a person may take.
const TIME_TO_SIGN_IN: Duration = Duration::from_secs(10 * 60);

/// How long it is remembered what the provider says about itself.
const TIME_TO_REMEMBER: Duration = Duration::from_secs(60 * 60);

const TIME_TO_ANSWER: Duration = Duration::from_secs(20);

/// How many sign-ins there can be at once, so that nobody fills the memory with them.
const MOST: usize = 10_000;

/// By how many seconds the provider's clock may be another.
const LEEWAY: u64 = 60;

#[derive(Args)]
#[group(id = "oidc")]
pub struct Options {
    /// Let people sign in with the accounts of this OpenID Connect provider, as in `https://login.example.com`
    #[arg(long, env = "HANGAR_OIDC_ISSUER", value_name = "ADDRESS")]
    oidc_issuer: Option<String>,
    /// The ID that the provider gave this server
    #[arg(long, env = "HANGAR_OIDC_CLIENT", value_name = "ID")]
    oidc_client: Option<String>,
    /// The secret that it gave this server
    #[arg(long, env = "HANGAR_OIDC_SECRET", hide_env_values = true, value_name = "SECRET")]
    oidc_secret: Option<String>,
    /// What people call the provider. The issuer's host if left out
    #[arg(long, env = "HANGAR_OIDC_NAME", value_name = "NAME")]
    oidc_name: Option<String>,
    /// More to ask the provider for, such as `groups` if it needs that to tell them
    #[arg(long, env = "HANGAR_OIDC_SCOPES", value_name = "SCOPES", value_delimiter = ' ')]
    oidc_scopes: Vec<String>,
    /// Give everyone an account whom the provider lets sign in here
    #[arg(long, env = "HANGAR_OIDC_ADD_PEOPLE")]
    oidc_add_people: bool,
    /// What the provider calls the list of someone's groups
    #[arg(long, env = "HANGAR_OIDC_GROUPS", value_name = "CLAIM", default_value = "groups")]
    oidc_groups: String,
    /// Have those who sign in with the provider be administrators if they are in this group there, and only then
    #[arg(long, env = "HANGAR_OIDC_ADMINS", value_name = "GROUP")]
    oidc_admins: Option<String>,
}

pub struct Provider {
    /// What people call it.
    pub name: String,
    pub issuer: String,
    /// Whether someone new gets an account.
    pub adds_people: bool,
    /// The group whose people are administrators.
    pub admins: Option<String>,
    client: String,
    secret: String,
    scopes: Vec<String>,
    /// The name of the claim with someone's groups.
    groups: String,
    /// The server's address with [`RETURN`].
    returns_to: String,
    agent: Agent,
    endpoints: Mutex<Option<(Instant, Arc<Endpoints>)>>,
    /// Those who are at the provider, by what it sends back.
    waiting: Mutex<HashMap<String, (Instant, Waiting)>>,
    /// Those who were there, by the hash of the code that they got.
    returned: Mutex<HashMap<Vec<u8>, (Instant, Returned)>>,
}

/// What the provider says about itself.
#[derive(Deserialize)]
struct Endpoints {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
}

/// Who began to sign in, and how.
pub struct Begun {
    /// The hash of a secret that only the command or the browser knows.
    pub challenge: Vec<u8>,
    pub place: Place,
    pub computer: String,
    /// The account that this is to be for from now on.
    pub link: Option<Link>,
}

/// Who gets the code once the browser is back from the provider.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Place {
    /// The command, which waits on this port of the person's computer.
    Port(u16),
    /// The person, who pastes it where the command runs.
    Page,
    /// The browser itself, for the server's own pages.
    Browser,
}

pub struct Link {
    pub person: i64,
    /// The hash of the administrator's code that allows it, if it isn't the person's own session.
    pub code: Option<Vec<u8>>,
    /// The browser's session that the new one takes the place of.
    pub session: Option<i64>,
}

struct Waiting {
    nonce: String,
    /// Proves to the provider that it is this server that began (PKCE).
    verifier: String,
    begun: Begun,
}

struct Returned {
    begun: Begun,
    /// Otherwise what to tell the person.
    found: std::result::Result<Found, (StatusCode, String)>,
}

pub struct Found {
    pub who: Who,
    pub refresh: Option<String>,
}

/// Someone, as the provider knows them.
pub struct Who {
    /// The provider's ID for them.
    pub subject: String,
    /// What they are called there, which may be an email address.
    pub name: Option<String>,
    pub groups: Vec<String>,
}

/// What the browser brings back from the provider.
#[derive(Deserialize)]
pub struct Answer {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// The code, and who gets it.
pub struct Next {
    pub place: Place,
    /// Whether the person was signed in before, and linked the account.
    pub is_linked: bool,
    pub computer: String,
    pub code: String,
}

/// What the provider says about someone's session there.
pub enum Session {
    /// It goes on. There may be something else to ask with the next time, and something newer about the person.
    Active {
        refresh: Option<String>,
        who: Option<Who>,
    },
    Ended,
}

#[derive(Deserialize)]
struct Tokens {
    id_token: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct Refusal {
    error: String,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Value,
    exp: f64,
    nonce: Option<String>,
    azp: Option<String>,
    #[serde(flatten)]
    about: About,
}

/// What both kinds of answers have about someone.
#[derive(Deserialize)]
struct About {
    sub: String,
    preferred_username: Option<String>,
    email: Option<String>,
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl Provider {
    /// The provider that the options name, if they do.
    pub fn new(options: Options, address: &str) -> Result<Option<Self>> {
        let given = |option: Option<String>| option.filter(|text| !text.is_empty());
        let Some(issuer) = given(options.oidc_issuer) else { return Ok(None) };
        let (Some(client), Some(secret)) = (given(options.oidc_client), given(options.oidc_secret)) else {
            bail!("Say which ID and secret the provider gave this server, with --oidc-client and --oidc-secret");
        };
        if !address.starts_with("https://") && !address.starts_with("http://") {
            bail!("Say what the server's own address is, with --address. The provider sends people there");
        }
        check_address(&issuer)?;
        let host = issuer.split('/').nth(2).unwrap_or_default().to_owned();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(TIME_TO_ANSWER))
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .unversioned_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()))
                    .build(),
            )
            .build()
            .new_agent();
        Ok(Some(Self {
            name: given(options.oidc_name).unwrap_or(host),
            issuer,
            adds_people: options.oidc_add_people,
            admins: given(options.oidc_admins),
            client,
            secret,
            scopes: options.oidc_scopes.into_iter().filter(|scope| !scope.is_empty()).collect(),
            groups: options.oidc_groups,
            returns_to: format!("{}{RETURN}", address.trim_end_matches('/')),
            agent,
            endpoints: Mutex::default(),
            waiting: Mutex::default(),
            returned: Mutex::default(),
        }))
    }

    /// Where the person has to go with a browser.
    pub async fn begin(self: &Arc<Self>, begun: Begun) -> error::Result<String> {
        let provider = self.clone();
        let endpoints = spawn_blocking(move || provider.endpoints()).await??;
        let (state, nonce, verifier) = (secrets::token("state")?, secrets::token("nonce")?, secrets::token("verifier")?);
        let mut scopes = vec!["openid", "profile", "email"];
        // Without it, many providers can't be asked again.
        scopes.extend(endpoints.scopes_supported.iter().map(String::as_str).filter(|scope| *scope == "offline_access"));
        scopes.extend(self.scopes.iter().map(String::as_str));
        let scopes = scopes.join(" ");
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let mut parameters = vec![
            ("response_type", "code"),
            ("client_id", &self.client),
            ("redirect_uri", &self.returns_to),
            ("scope", &scopes),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        if self.issuer == "https://accounts.google.com" {
            // Its own way to say the same.
            parameters.extend([("access_type", "offline"), ("prompt", "consent")]);
        }
        let parameters: Vec<_> = parameters.into_iter().map(|(name, value)| format!("{name}={}", encode(value))).collect();
        let start = if endpoints.authorization_endpoint.contains('?') { '&' } else { '?' };
        let address = format!("{}{start}{}", endpoints.authorization_endpoint, parameters.join("&"));
        keep(&self.waiting, state, Waiting { nonce, verifier, begun })?;
        Ok(address)
    }

    /// Takes the person back from the provider. If that didn't let them in, whoever began learns so with the code.
    pub async fn take_back(self: &Arc<Self>, answer: Answer) -> error::Result<Next> {
        let Some(Waiting { nonce, verifier, begun }) = answer.state.and_then(|state| take(&self.waiting, &state)) else {
            refuse!(BAD_REQUEST, "This sign-in took too long, or was completed already. Sign in again");
        };
        let found = match (answer.code, answer.error) {
            (Some(code), _) => {
                let provider = self.clone();
                let found = spawn_blocking(move || provider.find(&code, &verifier, &nonce)).await?;
                found.map_err(|error| {
                    log::error!("Couldn't sign someone in with {}: {error:#}", self.name);
                    (StatusCode::BAD_GATEWAY, format!("The server couldn't sign you in with {}. Its log says why", self.name))
                })
            }
            (None, error) => {
                let why = answer.error_description.or(error).unwrap_or_else(|| "It didn't say why".into());
                Err((StatusCode::FORBIDDEN, format!("{} didn't let you sign in: {why}", self.name)))
            }
        };
        let code = secrets::code()?;
        let is_linked = begun.link.as_ref().is_some_and(|link| link.code.is_none());
        let next = Next { place: begun.place, is_linked, computer: begun.computer.clone(), code: code.clone() };
        keep(&self.returned, secrets::hash(&code), Returned { begun, found })?;
        Ok(next)
    }

    /// Who has signed in, for whoever began it. The code works once.
    pub fn finish(&self, code: &str, verifier: &str) -> error::Result<(Begun, Found)> {
        let returned = take(&self.returned, &secrets::hash(&code.to_lowercase()));
        let Some(Returned { begun, found }) = returned.filter(|returned| returned.begun.challenge == secrets::hash(verifier)) else {
            refuse!(UNAUTHORIZED, "The code is wrong, or was used already, or is too old. Sign in again");
        };
        let found = found.map_err(|(status, text)| Error::new(status, text))?;
        Ok((begun, found))
    }

    fn find(&self, code: &str, verifier: &str, nonce: &str) -> Result<Found> {
        let form = [("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &self.returns_to), ("code_verifier", verifier)];
        let tokens = match self.tokens(&form)? {
            Ok(tokens) => tokens,
            Err(Refusal { error, error_description }) => bail!("It answered {error}. {}", error_description.unwrap_or_default()),
        };
        let who = self.who(&tokens, Some(nonce))?.context("It sent no ID token")?;
        Ok(Found { who, refresh: tokens.refresh_token })
    }

    /// Asks whether someone may still be signed in.
    pub async fn ask_again(self: &Arc<Self>, refresh: String, subject: String) -> Result<Session> {
        let provider = self.clone();
        spawn_blocking(move || {
            let tokens = match provider.tokens(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)])? {
                Ok(tokens) => tokens,
                Err(refusal) if refusal.error == "invalid_grant" => return Ok(Session::Ended),
                Err(Refusal { error, error_description }) => bail!("It answered {error}. {}", error_description.unwrap_or_default()),
            };
            let who = provider.who(&tokens, None)?;
            if who.as_ref().is_some_and(|who| who.subject != subject) {
                bail!("It answered about someone else");
            }
            Ok(Session::Active { refresh: tokens.refresh_token, who })
        })
        .await?
    }

    fn endpoints(&self) -> Result<Arc<Endpoints>> {
        if let Some((since, endpoints)) = &*self.endpoints.lock().unwrap()
            && since.elapsed() < TIME_TO_REMEMBER
        {
            return Ok(endpoints.clone());
        }
        let address = format!("{}/.well-known/openid-configuration", self.issuer.trim_end_matches('/'));
        let endpoints: Endpoints = self.get(&address, None)?;
        if endpoints.issuer.trim_end_matches('/') != self.issuer.trim_end_matches('/') {
            bail!("The provider at {} says that it is {}", self.issuer, endpoints.issuer);
        }
        for address in [&endpoints.authorization_endpoint, &endpoints.token_endpoint].into_iter().chain(&endpoints.userinfo_endpoint) {
            check_address(address)?;
        }
        let endpoints = Arc::new(endpoints);
        *self.endpoints.lock().unwrap() = Some((Instant::now(), endpoints.clone()));
        Ok(endpoints)
    }

    fn get<T: DeserializeOwned>(&self, address: &str, token: Option<&str>) -> Result<T> {
        let mut request = self.agent.get(address).header("Accept", "application/json");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let mut answer = request.call().with_context(|| format!("Couldn't reach {address}"))?;
        if answer.status() != 200 {
            bail!("{address} answered with the status {}", answer.status());
        }
        serde_json::from_slice(&answer.body_mut().read_to_vec()?).with_context(|| format!("The answer of {address} can't be read"))
    }

    fn tokens(&self, form: &[(&str, &str)]) -> Result<std::result::Result<Tokens, Refusal>> {
        let endpoints = self.endpoints()?;
        let mut form = form.to_vec();
        let mut request = self.agent.post(&endpoints.token_endpoint).header("Accept", "application/json");
        let ways = &endpoints.token_endpoint_auth_methods_supported;
        if ways.is_empty() || ways.iter().any(|way| way == "client_secret_basic") {
            let login = BASE64_STANDARD.encode(format!("{}:{}", encode(&self.client), encode(&self.secret)));
            request = request.header("Authorization", format!("Basic {login}"));
        } else {
            form.extend([("client_id", self.client.as_str()), ("client_secret", &self.secret)]);
        }
        let mut answer = request.send_form(form).with_context(|| format!("Couldn't reach {}", endpoints.token_endpoint))?;
        let status = answer.status();
        let text = answer.body_mut().read_to_vec()?;
        if status == 200 {
            return Ok(Ok(serde_json::from_slice(&text).context("Its tokens can't be read")?));
        }
        let refusal = serde_json::from_slice(&text).with_context(|| format!("It answered with the status {status}"))?;
        Ok(Err(refusal))
    }

    /// Whom the ID token is about, if there is one. It came from the provider itself over an encrypted connection, so its signature says
    /// nothing more.
    fn who(&self, tokens: &Tokens, nonce: Option<&str>) -> Result<Option<Who>> {
        let Some(token) = &tokens.id_token else { return Ok(None) };
        let payload = token.split('.').nth(1).context("The ID token has no content")?;
        let payload = BASE64_URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).context("The ID token can't be read")?;
        let claims: Claims = serde_json::from_slice(&payload).context("The ID token can't be read")?;
        if claims.iss != self.endpoints()?.issuer {
            bail!("The ID token is by {}", claims.iss);
        }
        let is_for_us = match &claims.aud {
            Value::Array(all) => all.iter().any(|one| *one == *self.client) && claims.azp.as_ref().is_none_or(|azp| *azp == self.client),
            one => *one == *self.client,
        };
        if !is_for_us {
            bail!("The ID token is for {}", claims.aud);
        }
        if claims.exp + (LEEWAY as f64) < SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64() {
            bail!("The ID token has expired. Is the clock right?");
        }
        if nonce.is_some() && claims.nonce.as_deref() != nonce {
            bail!("The ID token is for another sign-in");
        }
        let mut about = claims.about;
        // Some providers have more to say there.
        let is_all = about.others.contains_key(&self.groups) && about.preferred_username.is_some();
        if let (false, Some(token), Some(address)) = (is_all, &tokens.access_token, &self.endpoints()?.userinfo_endpoint) {
            let more: About = self.get(address, Some(token))?;
            if more.sub != about.sub {
                bail!("What it says about the person is about someone else");
            }
            about.preferred_username = about.preferred_username.or(more.preferred_username);
            about.email = about.email.or(more.email);
            for (name, value) in more.others {
                about.others.entry(name).or_insert(value);
            }
        }
        let groups = match about.others.remove(&self.groups) {
            Some(Value::Array(groups)) => groups.into_iter().filter_map(|group| Some(group.as_str()?.to_owned())).collect(),
            Some(Value::String(group)) => vec![group],
            _ => vec![],
        };
        Ok(Some(Who { subject: about.sub, name: about.preferred_username.or(about.email), groups }))
    }
}

/// Refuses an address where secrets would go without encryption.
fn check_address(address: &str) -> Result<()> {
    let host = address.strip_prefix("http://").map(|rest| rest.split(['/', ':']).next().unwrap_or_default());
    if !address.starts_with("https://") && !matches!(host, Some("localhost" | "127.0.0.1")) {
        bail!("The provider has to be reached with https://, and {address} isn't");
    }
    Ok(())
}

fn keep<K: std::hash::Hash + Eq, V>(all: &Mutex<HashMap<K, (Instant, V)>>, key: K, value: V) -> error::Result<()> {
    let mut all = all.lock().unwrap();
    all.retain(|_, (since, _)| since.elapsed() < TIME_TO_SIGN_IN);
    if all.len() >= MOST {
        refuse!(SERVICE_UNAVAILABLE, "Too many people are signing in. Try again in a few minutes");
    }
    all.insert(key, (Instant::now(), value));
    Ok(())
}

fn take<K: std::hash::Hash + Eq, V>(all: &Mutex<HashMap<K, (Instant, V)>>, key: &K) -> Option<V> {
    let (since, value) = all.lock().unwrap().remove(key)?;
    (since.elapsed() < TIME_TO_SIGN_IN).then_some(value)
}

/// For a part of an address.
fn encode(text: &str) -> String {
    let byte = |byte: u8| match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => char::from(byte).to_string(),
        _ => format!("%{byte:02X}"),
    };
    text.bytes().map(byte).collect()
}
