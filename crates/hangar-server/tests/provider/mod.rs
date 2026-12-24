//! A small OpenID Connect provider. Everyone at its one browser is the same person, whom the tests choose.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const CLIENT: &str = "hangar";
const SECRET: &str = "a secret/with+signs";

#[derive(Default)]
struct State {
    /// Whose browser it is.
    person: Option<String>,
    /// What there is to say about people, by their ID.
    people: HashMap<String, Value>,
    gone: HashSet<String>,
    is_down: bool,
    /// Whom codes are for, and the request that they answer.
    codes: HashMap<String, (String, HashMap<String, String>)>,
    /// Whom tokens are for. Each works once.
    refresh: HashMap<String, String>,
    access: HashMap<String, String>,
    count: u32,
}

pub struct Provider {
    issuer: String,
    state: Arc<Mutex<State>>,
}

impl Provider {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::<Mutex<State>>::default();
        let provider = Self { issuer: issuer.clone(), state: state.clone() };
        thread::spawn(move || {
            for connection in listener.incoming() {
                let (issuer, state) = (issuer.clone(), state.clone());
                thread::spawn(move || answer(connection.unwrap(), &issuer, &state));
            }
        });
        provider
    }

    pub fn options(&self) -> Vec<String> {
        let options = ["--oidc-issuer", &self.issuer, "--oidc-client", CLIENT, "--oidc-secret", SECRET, "--oidc-name", "Example"];
        options.map(str::to_owned).to_vec()
    }

    /// Has this person be at the browser from now on.
    pub fn is(&self, id: &str, name: &str, groups: &[&str]) {
        let mut state = self.state.lock().unwrap();
        state.person = Some(id.to_owned());
        state.people.insert(id.to_owned(), json!({"preferred_username": name, "groups": groups}));
    }

    /// Has nobody be let in at the browser.
    pub fn refuse(&self) {
        self.state.lock().unwrap().person = None;
    }

    pub fn dismiss(&self, id: &str) {
        self.state.lock().unwrap().gone.insert(id.to_owned());
    }

    pub fn is_down(&self, is_down: bool) {
        self.state.lock().unwrap().is_down = is_down;
    }
}

fn answer(connection: TcpStream, issuer: &str, state: &Mutex<State>) {
    let mut reader = BufReader::new(&connection);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let Some(target) = line.split(' ').nth(1).map(str::to_owned) else { return };
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim().split_once(": ") else { break };
        headers.insert(name.to_lowercase(), value.to_owned());
    }
    let mut body = vec![0; headers.get("content-length").map_or(0, |length| length.parse().unwrap())];
    reader.read_exact(&mut body).unwrap();

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let authorization = headers.get("authorization").map_or("", String::as_str);
    let mut state = state.lock().unwrap();
    let (status, head, content) = match path {
        _ if state.is_down => (503, String::new(), Value::Null),
        "/.well-known/openid-configuration" => {
            let at = |path: &str| format!("{issuer}{path}");
            let about = json!({
                "issuer": issuer, "authorization_endpoint": at("/authorize"), "token_endpoint": at("/token"),
                "userinfo_endpoint": at("/person"), "scopes_supported": ["openid", "profile", "email", "offline_access"],
            });
            (200, String::new(), about)
        }
        "/authorize" => {
            let request = decode(query);
            assert!(request["scope"].split(' ').any(|scope| scope == "offline_access"));
            assert_eq!((&*request["client_id"], &*request["code_challenge_method"]), (CLIENT, "S256"));
            let answer = match state.person.clone() {
                Some(person) => {
                    state.count += 1;
                    let code = format!("code{}", state.count);
                    state.codes.insert(code.clone(), (person, request.clone()));
                    format!("code={code}")
                }
                None => "error=access_denied&error_description=You%20are%20not%20assigned".into(),
            };
            (302, format!("Location: {}?{answer}&state={}\r\n", request["redirect_uri"], request["state"]), Value::Null)
        }
        "/token" => match tokens(&mut state, issuer, &decode(&String::from_utf8(body).unwrap()), authorization) {
            Ok(tokens) => (200, String::new(), tokens),
            Err(error) => (400, String::new(), json!({"error": error})),
        },
        "/person" => {
            let id = state.access[authorization.strip_prefix("Bearer ").unwrap()].clone();
            let mut about = state.people[&id].clone();
            about["sub"] = id.into();
            (200, String::new(), about)
        }
        _ => (404, String::new(), Value::Null),
    };
    let content = content.to_string();
    let head = format!("HTTP/1.1 {status} -\r\n{head}Connection: close\r\nContent-Length: {}\r\n\r\n", content.len());
    let _ = (&connection).write_all((head + &content).as_bytes());
}

fn tokens(state: &mut State, issuer: &str, form: &HashMap<String, String>, authorization: &str) -> Result<Value, &'static str> {
    // Both parts are encoded once more, as OAuth wants it.
    let login = BASE64_STANDARD.decode(authorization.strip_prefix("Basic ").unwrap()).unwrap();
    let login = String::from_utf8(login).unwrap();
    let (client, secret) = login.split_once(':').unwrap();
    if (&*decode_part(client), &*decode_part(secret)) != (CLIENT, SECRET) {
        return Err("invalid_client");
    }
    let (id, nonce) = match &*form["grant_type"] {
        "authorization_code" => {
            let (id, request) = state.codes.remove(&form["code"]).ok_or("invalid_grant")?;
            let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
            if request["code_challenge"] != challenge || request["redirect_uri"] != form["redirect_uri"] {
                return Err("invalid_grant");
            }
            (id, request["nonce"].clone().into())
        }
        "refresh_token" => (state.refresh.remove(&form["refresh_token"]).ok_or("invalid_grant")?, Value::Null),
        _ => return Err("unsupported_grant_type"),
    };
    if state.gone.contains(&id) {
        return Err("invalid_grant");
    }
    state.count += 1;
    let (access, refresh) = (format!("access{}", state.count), format!("refresh{}", state.count));
    state.access.insert(access.clone(), id.clone());
    state.refresh.insert(refresh.clone(), id.clone());
    let expires = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 300;
    // It leaves the rest for the server to ask for.
    let claims = json!({"iss": issuer, "aud": CLIENT, "sub": id, "exp": expires, "nonce": nonce});
    let token = format!("{}.{}.", BASE64_URL_SAFE_NO_PAD.encode("{}"), BASE64_URL_SAFE_NO_PAD.encode(claims.to_string()));
    Ok(json!({"access_token": access, "refresh_token": refresh, "id_token": token, "token_type": "Bearer"}))
}

fn decode(form: &str) -> HashMap<String, String> {
    form.split('&').filter_map(|pair| pair.split_once('=')).map(|(name, value)| (name.to_owned(), decode_part(value))).collect()
}

fn decode_part(text: &str) -> String {
    let mut parts = text.split('%');
    let mut bytes = parts.next().unwrap().replace('+', " ").into_bytes();
    for part in parts {
        bytes.push(u8::from_str_radix(&part[..2], 16).unwrap());
        bytes.extend(part[2..].replace('+', " ").bytes());
    }
    String::from_utf8(bytes).unwrap()
}
