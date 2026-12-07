//! A deterministic fake of Juice for hermetic tests: its MCP server, its OAuth sign-in service
//! and its private download links, all in memory.
//!
//! [`FakeJuice`] implements [`HttpTransport`], and [`FakeJuice::handle`] answers one request, so
//! a test can also put it behind a real loopback socket. Nothing here reaches a network, no
//! account exists and no credit is spent. Jobs finish after a set number of status checks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use reqwest::Url;
use serde_json::{json, Value};

use crate::http::{HttpRequest, HttpResponse, HttpTransport, TransportError};
use crate::juice::pkce_challenge;

const API: &str = "https://api.tryjuice.ai";
const AUTH: &str = "https://auth.tryjuice.ai";
const FILES: &str = "https://files.tryjuice.ai";
const BILLING: &str = "https://tryjuice.ai/platform/dashboard/billing";

#[derive(Debug, Clone)]
struct Generation {
    prompt: String,
    status: String,
    /// Status checks left before the job ends.
    checks_left: u32,
    error: Option<String>,
    share: Option<String>,
    link: String,
}

#[derive(Debug, Clone)]
struct PendingCode {
    challenge: String,
    client_id: String,
    redirect_uri: String,
}

#[derive(Debug)]
struct State {
    offline: bool,
    lose_replies: bool,
    unreadable_reply: Option<u16>,
    event_stream: bool,
    sessions: bool,
    access_disabled: bool,
    api_keys: HashSet<String>,
    access_tokens: HashSet<String>,
    refresh_tokens: HashMap<String, String>,
    clients: HashMap<String, String>,
    codes: HashMap<String, PendingCode>,
    registration: bool,
    expires_in: Option<u64>,
    rotate_refresh: bool,
    minted: u64,
    credits: u64,
    /// The account balance and each design's price, in micro-dollars (Juice bills in USD).
    balance_micros: u64,
    price_micros: u64,
    /// Whether `get_account` names the balance and the per-design price.
    account_balance: bool,
    account_price: bool,
    max_active: usize,
    checks_to_finish: u32,
    job_error: Option<String>,
    create_error: Option<String>,
    generations: BTreeMap<String, Generation>,
    calls: Vec<(String, Value)>,
    log: Vec<HttpRequest>,
    link_carried_credentials: bool,
    blank_pages: bool,
    broken_links: bool,
}

/// The fake Juice.
#[derive(Debug)]
pub struct FakeJuice {
    state: Mutex<State>,
}

impl Default for FakeJuice {
    fn default() -> Self {
        Self::new()
    }
}

fn error_body(code: &str, details: Value) -> Value {
    json!({"error": {
        "code": code,
        "message": format!("fake juice: {code}"),
        "request_id": "req_fake",
        "details": details,
    }})
}

fn usd(micros: u64) -> Value {
    json!(micros as f64 / 1_000_000.0)
}

fn tool_ok(value: &Value) -> Value {
    json!({
        "content": [{"type": "text", "text": value.to_string()}],
        "structuredContent": value,
    })
}

fn tool_error(code: &str, details: Value) -> Value {
    json!({
        "isError": true,
        "content": [{"type": "text", "text": error_body(code, details).to_string()}],
    })
}

fn form_pairs(body: Option<&[u8]>) -> HashMap<String, String> {
    let raw = String::from_utf8_lossy(body.unwrap_or_default()).into_owned();
    Url::parse(&format!("https://form.invalid/?{raw}"))
        .map(|u| u.query_pairs().into_owned().collect())
        .unwrap_or_default()
}

impl State {
    fn active(&self) -> usize {
        self.generations
            .values()
            .filter(|g| matches!(g.status.as_str(), "pending" | "processing"))
            .count()
    }

    fn mint(&mut self, kind: &str) -> String {
        self.minted += 1;
        format!("fake-{kind}-{}", self.minted)
    }

    fn generation_json(&self, id: &str, artifacts: bool) -> Value {
        let g = &self.generations[id];
        let mut v = json!({
            "id": id,
            "object": "generation",
            "model": "juice-1",
            "prompt": g.prompt,
            "status": g.status,
            "title": (g.status == "completed").then(|| format!("Design for {}", g.prompt)),
            "share_url": g.share.as_ref().map(|slug| format!("https://designs.tryjuice.ai/{slug}")),
            "warnings": [],
            "error": g.error.as_ref().map(|code| json!({"code": code, "message": format!("fake juice: {code}")})),
        });
        if artifacts && g.status == "completed" {
            v["artifacts"] = json!({"html": page(&g.prompt), "assets": []});
        }
        v
    }

    /// One status check: a job that is still running moves one step toward its end.
    fn check(&mut self, id: &str) {
        let job_error = self.job_error.clone();
        if let Some(g) = self.generations.get_mut(id) {
            if matches!(g.status.as_str(), "pending" | "processing") {
                if g.checks_left > 0 {
                    g.checks_left -= 1;
                    g.status = "processing".into();
                }
                if g.checks_left == 0 {
                    match job_error {
                        Some(code) => {
                            g.status = "failed".into();
                            g.error = Some(code);
                        }
                        None => g.status = "completed".into(),
                    }
                }
            }
        }
    }

    fn tool(&mut self, name: &str, args: &Value) -> Value {
        self.calls.push((name.to_owned(), args.clone()));
        let id = args["id"].as_str().unwrap_or_default().to_owned();
        let needs_id = !matches!(
            name,
            "get_account" | "list_models" | "list_generations" | "create_generation"
        ) && !(name == "wait_for_generation" && args["ids"].is_array());
        if needs_id && !self.generations.contains_key(&id) {
            return tool_error("NOT_FOUND", json!({}));
        }
        match name {
            "get_account" => {
                let mut account = json!({
                    "object": "account",
                    "credits": self.credits,
                    "active_jobs": self.active(),
                    "limits": {"max_active_jobs": self.max_active},
                });
                if self.account_balance {
                    account["balance_usd"] = usd(self.balance_micros);
                }
                if self.account_price {
                    account["estimated_per_design_usd"] = usd(self.price_micros);
                }
                tool_ok(&account)
            }
            "list_models" => tool_ok(&json!({"object": "list", "data": [
                {"id": "juice-1", "object": "model", "default": true, "aliases": ["juice-latest"]}
            ]})),
            "list_generations" => {
                let status = args["status"].as_str();
                let limit = args["limit"].as_u64().unwrap_or(20) as usize;
                let data: Vec<Value> = self
                    .generations
                    .iter()
                    .rev()
                    .filter(|(_, g)| status.is_none_or(|s| s == g.status))
                    .take(limit)
                    .map(|(id, _)| self.generation_json(id, false))
                    .collect();
                tool_ok(&json!({"object": "list", "data": data, "next_cursor": null}))
            }
            "create_generation" => self.create(args),
            "wait_for_generation" => {
                let ids: Vec<String> = match args["ids"].as_array() {
                    Some(list) => list
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect(),
                    None => vec![id.clone()],
                };
                if ids.iter().any(|i| !self.generations.contains_key(i)) {
                    return tool_error("NOT_FOUND", json!({}));
                }
                for i in &ids {
                    self.check(i);
                }
                let data: Vec<Value> = ids.iter().map(|i| self.generation_json(i, false)).collect();
                let timed_out = data
                    .iter()
                    .any(|g| g["status"] == "pending" || g["status"] == "processing");
                if args["ids"].is_array() {
                    tool_ok(&json!({"object": "list", "data": data, "timed_out": timed_out}))
                } else {
                    let mut one = data[0].clone();
                    one["timed_out"] = json!(timed_out);
                    tool_ok(&one)
                }
            }
            "get_generation" => {
                self.check(&id);
                tool_ok(&self.generation_json(&id, args["include_artifacts"] == true))
            }
            "get_generation_html" | "get_generation_download_url" | "share_generation" => {
                let g = self.generations[&id].clone();
                if g.status != "completed" {
                    return tool_error("GENERATION_NOT_COMPLETED", json!({}));
                }
                match name {
                    "get_generation_html" | "get_generation_download_url" if self.blank_pages => {
                        tool_ok(&json!({"id": id}))
                    }
                    // The page comes back as bare text, as a real page would.
                    "get_generation_html" => {
                        json!({"content": [{"type": "text", "text": page(&g.prompt)}]})
                    }
                    "get_generation_download_url" => {
                        let sig = if self.broken_links {
                            "expired"
                        } else {
                            g.link.as_str()
                        };
                        tool_ok(&json!({
                            "id": id,
                            "html_url": format!("{FILES}/gen/{id}.html?sig={sig}"),
                        }))
                    }
                    _ => {
                        if g.prompt.contains("unshareable") {
                            return tool_error("REQUEST_NOT_ALLOWED", json!({}));
                        }
                        let slug = format!("fake-design-{}", &id[4..]);
                        if let Some(g) = self.generations.get_mut(&id) {
                            g.share = Some(slug.clone());
                        }
                        tool_ok(&share_json(&id, &slug, false))
                    }
                }
            }
            "get_generation_share" => match &self.generations[&id].share {
                Some(slug) => tool_ok(&share_json(&id, slug, false)),
                None => tool_error("NOT_FOUND", json!({})),
            },
            "unshare_generation" => {
                let slug = self.generations.get_mut(&id).and_then(|g| g.share.take());
                match slug {
                    Some(slug) => tool_ok(&share_json(&id, &slug, true)),
                    None => tool_error("NOT_FOUND", json!({})),
                }
            }
            "cancel_generation" => {
                if let Some(g) = self.generations.get_mut(&id) {
                    if matches!(g.status.as_str(), "pending" | "processing") {
                        g.status = "canceled".into();
                    }
                }
                tool_ok(&self.generation_json(&id, false))
            }
            "delete_generation" => {
                if let Some(g) = self.generations.get_mut(&id) {
                    g.status = "deleted".into();
                    g.prompt.clear();
                    g.share = None;
                }
                tool_ok(&json!({"id": id, "object": "generation", "status": "deleted"}))
            }
            _ => json!({"isError": true, "content": [{"type": "text", "text": "unknown tool"}]}),
        }
    }

    fn create(&mut self, args: &Value) -> Value {
        let prompt = args["prompt"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let count = args.get("count").map_or(Some(1), Value::as_u64);
        let list = |key: &str| args[key].as_array().map_or(0, Vec::len);
        let known_refs = args["reference_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|r| r.as_str().is_some_and(|r| self.generations.contains_key(r)));
        let count = match count {
            Some(n @ 1..=4)
                if !prompt.is_empty()
                    && prompt.chars().count() <= 32_000
                    && list("images") <= 4
                    && list("reference_ids") <= 5
                    && known_refs =>
            {
                n
            }
            _ => return tool_error("INVALID_REQUEST", json!({})),
        };
        if prompt.contains("forbidden") {
            return tool_error("REQUEST_NOT_ALLOWED", json!({}));
        }
        if self.credits < count {
            return tool_error(
                "INSUFFICIENT_FUNDS",
                json!({
                    // What is left is short of this create: the designs it still covers.
                    "balance_usd": usd(self.credits * self.price_micros),
                    "in_flight_designs": self.active(),
                    "estimated_per_design_usd": usd(self.price_micros),
                    "billing_url": BILLING,
                }),
            );
        }
        if self.active() + count as usize > self.max_active {
            return tool_error(
                "TOO_MANY_REQUESTS",
                json!({"active_jobs": self.active(), "max_active_jobs": self.max_active, "requested": count}),
            );
        }
        self.credits -= count;
        // Each design is billed on its own.
        self.balance_micros = self
            .balance_micros
            .saturating_sub(count * self.price_micros);
        if let Some(code) = self.create_error.clone() {
            return tool_error(&code, json!({}));
        }
        let mut made = Vec::new();
        for _ in 0..count {
            let id = format!("gen_{:04}", self.generations.len() + 1);
            let link = self.mint("sig");
            self.generations.insert(
                id.clone(),
                Generation {
                    prompt: prompt.clone(),
                    status: "pending".into(),
                    checks_left: self.checks_to_finish,
                    error: None,
                    share: None,
                    link,
                },
            );
            made.push(self.generation_json(&id, false));
        }
        if made.len() == 1 {
            tool_ok(&made[0])
        } else {
            tool_ok(&json!({"object": "list", "data": made}))
        }
    }
}

fn share_json(id: &str, slug: &str, revoked: bool) -> Value {
    json!({
        "object": "share",
        "generation_id": id,
        "slug": slug,
        "url": format!("https://designs.tryjuice.ai/{slug}"),
        "views": 0,
        "revoked_at": revoked.then_some("2026-01-01T00:00:00.000Z"),
    })
}

/// The page the fake "designs" for a prompt.
pub fn page(prompt: &str) -> String {
    let text = prompt.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>{text}</title>\n\
         <style>:root {{ --juice-accent: #c2410c; }} h1 {{ color: var(--juice-accent); }}</style>\n\
         </head><body><h1>{text}</h1></body></html>\n"
    )
}

impl FakeJuice {
    pub fn new() -> Self {
        FakeJuice {
            state: Mutex::new(State {
                offline: false,
                lose_replies: false,
                unreadable_reply: None,
                event_stream: false,
                sessions: false,
                access_disabled: false,
                api_keys: HashSet::new(),
                access_tokens: HashSet::new(),
                refresh_tokens: HashMap::new(),
                clients: HashMap::new(),
                codes: HashMap::new(),
                registration: true,
                expires_in: Some(3600),
                rotate_refresh: true,
                minted: 0,
                credits: 100,
                balance_micros: 4_000_000,
                price_micros: 40_000,
                account_balance: true,
                account_price: true,
                max_active: 12,
                checks_to_finish: 1,
                job_error: None,
                create_error: None,
                generations: BTreeMap::new(),
                calls: Vec::new(),
                log: Vec::new(),
                link_carried_credentials: false,
                blank_pages: false,
                broken_links: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Registers an API key the fake accepts.
    pub fn add_api_key(&self, key: &str) -> &Self {
        self.lock().api_keys.insert(key.to_owned());
        self
    }

    pub fn set_credits(&self, credits: u64) -> &Self {
        self.lock().credits = credits;
        self
    }

    /// The price of one design, in US dollars (each of a create's `count` is billed).
    pub fn set_price_usd(&self, usd: f64) -> &Self {
        self.lock().price_micros = (usd * 1_000_000.0).round() as u64;
        self
    }

    /// Whether `get_account` names the balance (`balance_usd`) and the per-design price
    /// (`estimated_per_design_usd`).
    pub fn set_account_money(&self, balance: bool, price: bool) -> &Self {
        let mut state = self.lock();
        state.account_balance = balance;
        state.account_price = price;
        self
    }

    /// The balance left, in micro-dollars.
    pub fn balance_micros(&self) -> u64 {
        self.lock().balance_micros
    }

    pub fn set_max_active(&self, max: usize) -> &Self {
        self.lock().max_active = max;
        self
    }

    /// How many status checks a job takes to end (0 = it is done when created... on its
    /// first check).
    pub fn set_checks_to_finish(&self, checks: u32) -> &Self {
        self.lock().checks_to_finish = checks;
        self
    }

    /// Jobs end as failed with this job error code instead of completing.
    pub fn fail_jobs_with(&self, code: Option<&str>) -> &Self {
        self.lock().job_error = code.map(str::to_owned);
        self
    }

    /// Creates are billed and then answered with this error code instead of their jobs.
    pub fn bill_then_fail_creates_with(&self, code: Option<&str>) -> &Self {
        self.lock().create_error = code.map(str::to_owned);
        self
    }

    /// Page answers carry no page and no link (an answer this client cannot use).
    pub fn set_blank_pages(&self, on: bool) -> &Self {
        self.lock().blank_pages = on;
        self
    }

    /// Download links are handed out already expired.
    pub fn set_broken_links(&self, on: bool) -> &Self {
        self.lock().broken_links = on;
        self
    }

    /// Nothing reaches Juice.
    pub fn set_offline(&self, offline: bool) -> &Self {
        self.lock().offline = offline;
        self
    }

    /// Tool calls reach Juice and take effect, but the reply never comes back.
    pub fn set_lose_replies(&self, on: bool) -> &Self {
        self.lock().lose_replies = on;
        self
    }

    /// Tool calls take effect, but the reply is an unreadable body with this HTTP status.
    pub fn set_unreadable_reply(&self, status: Option<u16>) -> &Self {
        self.lock().unreadable_reply = status;
        self
    }

    /// Answer MCP calls as a server-sent event stream instead of plain JSON.
    pub fn set_event_stream(&self, on: bool) -> &Self {
        self.lock().event_stream = on;
        self
    }

    /// Hand out an `Mcp-Session-Id` at `initialize` and require it afterwards.
    pub fn set_sessions(&self, on: bool) -> &Self {
        self.lock().sessions = on;
        self
    }

    /// The Juice team turned API access off.
    pub fn set_access_disabled(&self, on: bool) -> &Self {
        self.lock().access_disabled = on;
        self
    }

    /// Whether the sign-in service offers dynamic client registration.
    pub fn set_registration(&self, on: bool) -> &Self {
        self.lock().registration = on;
        self
    }

    /// The lifetime new access tokens report (`None` = no expiry given).
    pub fn set_expires_in(&self, secs: Option<u64>) -> &Self {
        self.lock().expires_in = secs;
        self
    }

    /// Whether a refresh returns a new refresh token.
    pub fn set_rotate_refresh(&self, on: bool) -> &Self {
        self.lock().rotate_refresh = on;
        self
    }

    /// Juice stops accepting every access token handed out so far.
    pub fn expire_access_tokens(&self) -> &Self {
        self.lock().access_tokens.clear();
        self
    }

    /// The person disconnected the app in Juice: no token works any more.
    pub fn revoke_sign_in(&self) -> &Self {
        let mut s = self.lock();
        s.access_tokens.clear();
        s.refresh_tokens.clear();
        drop(s);
        self
    }

    /// What the browser does when the person approves: the redirect back to the app.
    pub fn approve(&self, authorize_url: &str) -> String {
        self.browser(authorize_url, true)
    }

    /// What the browser does when the person says no.
    pub fn deny(&self, authorize_url: &str) -> String {
        self.browser(authorize_url, false)
    }

    fn browser(&self, authorize_url: &str, approve: bool) -> String {
        let url = Url::parse(authorize_url).expect("authorize url");
        assert_eq!(url.origin().ascii_serialization(), AUTH);
        assert_eq!(url.path(), "/authorize");
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["resource"], format!("{API}/mcp"));
        let mut s = self.lock();
        assert_eq!(
            s.clients.get(&q["client_id"]),
            Some(&q["redirect_uri"]),
            "the redirect must be the registered one"
        );
        let mut back = Url::parse(&q["redirect_uri"]).expect("redirect uri");
        if approve {
            let code = s.mint("code");
            s.codes.insert(
                code.clone(),
                PendingCode {
                    challenge: q["code_challenge"].clone(),
                    client_id: q["client_id"].clone(),
                    redirect_uri: q["redirect_uri"].clone(),
                },
            );
            back.query_pairs_mut().append_pair("code", &code);
        } else {
            back.query_pairs_mut().append_pair("error", "access_denied");
        }
        back.query_pairs_mut()
            .append_pair("state", &q["state"])
            .append_pair("iss", AUTH);
        back.into()
    }

    /// Every MCP tool call so far: `(tool, arguments)`.
    pub fn calls(&self) -> Vec<(String, Value)> {
        self.lock().calls.clone()
    }

    /// How many times `tool` was called.
    pub fn count(&self, tool: &str) -> usize {
        self.lock().calls.iter().filter(|(t, _)| t == tool).count()
    }

    /// Every HTTP request so far.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.lock().log.clone()
    }

    /// A job's status, if it exists.
    pub fn status(&self, id: &str) -> Option<String> {
        self.lock().generations.get(id).map(|g| g.status.clone())
    }

    pub fn credits(&self) -> u64 {
        self.lock().credits
    }

    /// True when a private download link was requested with a credential attached.
    pub fn link_carried_credentials(&self) -> bool {
        self.lock().link_carried_credentials
    }

    /// Answers one request.
    pub fn handle(&self, req: &HttpRequest) -> HttpResponse {
        let mut s = self.lock();
        s.log.push(req.clone());
        let Ok(url) = Url::parse(&req.url) else {
            return HttpResponse::new(400, "");
        };
        let origin = url.origin().ascii_serialization();
        match (req.method.as_str(), origin.as_str(), url.path()) {
            ("GET", API, "/.well-known/oauth-protected-resource/mcp") => HttpResponse::json(
                200,
                &json!({"resource": format!("{API}/mcp"), "authorization_servers": [AUTH]}),
            ),
            ("GET", AUTH, "/.well-known/oauth-authorization-server") => {
                let mut meta = json!({
                    "issuer": AUTH,
                    "authorization_endpoint": format!("{AUTH}/authorize"),
                    "token_endpoint": format!("{AUTH}/token"),
                    "code_challenge_methods_supported": ["S256"],
                    "authorization_response_iss_parameter_supported": true,
                });
                if s.registration {
                    meta["registration_endpoint"] = json!(format!("{AUTH}/register"));
                }
                HttpResponse::json(200, &meta)
            }
            ("POST", AUTH, "/register") => {
                let body = req.json_body();
                let Some(redirect) = body["redirect_uris"][0].as_str() else {
                    return HttpResponse::new(400, "");
                };
                let id = s.mint("client");
                s.clients.insert(id.clone(), redirect.to_owned());
                HttpResponse::json(201, &json!({"client_id": id}))
            }
            ("POST", AUTH, "/token") => {
                let form = form_pairs(req.body.as_deref());
                let field = |k: &str| form.get(k).cloned().unwrap_or_default();
                let refused = HttpResponse::json(400, &json!({"error": "invalid_grant"}));
                let client = field("client_id");
                match field("grant_type").as_str() {
                    "authorization_code" => {
                        let Some(pending) = s.codes.remove(&field("code")) else {
                            return refused;
                        };
                        if pending.client_id != client
                            || pending.redirect_uri != field("redirect_uri")
                            || pending.challenge != pkce_challenge(&field("code_verifier"))
                            || field("resource") != format!("{API}/mcp")
                        {
                            return refused;
                        }
                    }
                    "refresh_token" => {
                        if s.refresh_tokens.get(&field("refresh_token")) != Some(&client) {
                            return refused;
                        }
                        if s.rotate_refresh {
                            s.refresh_tokens.remove(&field("refresh_token"));
                        }
                    }
                    _ => return refused,
                }
                let access = s.mint("access");
                s.access_tokens.insert(access.clone());
                let mut body = json!({"access_token": access, "token_type": "Bearer"});
                if let Some(secs) = s.expires_in {
                    body["expires_in"] = json!(secs);
                }
                if s.rotate_refresh || field("grant_type") == "authorization_code" {
                    let refresh = s.mint("refresh");
                    s.refresh_tokens.insert(refresh.clone(), client);
                    body["refresh_token"] = json!(refresh);
                }
                HttpResponse::json(200, &body)
            }
            ("POST", API, "/mcp") => Self::mcp(&mut s, req),
            ("GET", FILES, path) => {
                if req.header("authorization").is_some() {
                    s.link_carried_credentials = true;
                }
                let id = path
                    .strip_prefix("/gen/")
                    .and_then(|p| p.strip_suffix(".html"))
                    .unwrap_or_default();
                let sig = url
                    .query_pairs()
                    .find(|(k, _)| k == "sig")
                    .map(|(_, v)| v.into_owned());
                match s.generations.get(id) {
                    Some(g) if sig.as_deref() == Some(&g.link) && g.status == "completed" => {
                        HttpResponse::new(200, page(&g.prompt))
                            .with_header("content-type", "text/html; charset=utf-8")
                    }
                    Some(_) => HttpResponse::new(403, ""),
                    None => HttpResponse::new(404, ""),
                }
            }
            _ => HttpResponse::new(404, ""),
        }
    }

    fn mcp(s: &mut State, req: &HttpRequest) -> HttpResponse {
        let bearer = req
            .header("authorization")
            .and_then(|h| h.strip_prefix("Bearer "))
            .unwrap_or_default();
        if !s.api_keys.contains(bearer) && !s.access_tokens.contains(bearer) {
            return HttpResponse::json(401, &error_body("UNAUTHORIZED", json!({})))
                .with_header("WWW-Authenticate", "Bearer");
        }
        if s.access_disabled {
            return HttpResponse::json(403, &error_body("PLATFORM_ACCESS_DISABLED", json!({})));
        }
        let body = req.json_body();
        let method = body["method"].as_str().unwrap_or_default();
        if s.sessions
            && method != "initialize"
            && req.header("mcp-session-id") != Some("fake-session")
        {
            return HttpResponse::new(400, "missing session");
        }
        let result = match method {
            "initialize" => json!({
                "protocolVersion": body["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake-juice", "version": "0"},
            }),
            "notifications/initialized" => return HttpResponse::new(202, ""),
            "tools/call" => {
                let name = body["params"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                s.tool(&name, &body["params"]["arguments"])
            }
            _ => {
                return HttpResponse::json(
                    200,
                    &json!({"jsonrpc": "2.0", "id": body["id"], "error": {"code": -32601, "message": "Method not found"}}),
                )
            }
        };
        let message = json!({"jsonrpc": "2.0", "id": body["id"], "result": result});
        let mut response = if s.event_stream {
            HttpResponse::new(200, format!("event: message\ndata: {message}\n\n"))
                .with_header("content-type", "text/event-stream")
        } else {
            HttpResponse::json(200, &message)
        };
        if s.sessions && method == "initialize" {
            response = response.with_header("Mcp-Session-Id", "fake-session");
        }
        response
    }
}

impl HttpTransport for FakeJuice {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if self.lock().offline {
            return Err(TransportError::Offline("fake juice is offline".into()));
        }
        let response = self.handle(req);
        let tool_call = req
            .body
            .as_deref()
            .and_then(|body| serde_json::from_slice::<Value>(body).ok())
            .is_some_and(|body| body["method"] == "tools/call");
        if tool_call && self.lock().lose_replies {
            return Err(TransportError::LostAfterSend(
                "fake juice dropped the reply".into(),
            ));
        }
        if let Some(status) = tool_call.then(|| self.lock().unreadable_reply).flatten() {
            return Ok(HttpResponse::new(status, "<html>gateway</html>"));
        }
        Ok(response)
    }
}
