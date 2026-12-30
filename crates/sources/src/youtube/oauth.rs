use super::*;
use http::data::number;
const HANDLER: &str = "dev.lavalink.youtube.http.YoutubeOauth2Handler";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Account {
    Tv,
    Vr,
}

impl Account {
    fn name(self) -> &'static str {
        match self {
            Self::Tv => "TV",
            Self::Vr => "VR",
        }
    }
}

#[derive(Clone)]
pub struct DevicePrompt {
    pub verification_url: String,
    pub user_code: String,
}

#[derive(Debug)]
pub struct RestError {
    pub status: u16,
    pub message: String,
}
impl RestError {
    pub(super) fn bad(message: &str) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }
    pub(super) fn server(message: &str) -> Self {
        Self {
            status: 500,
            message: message.into(),
        }
    }
}
impl From<TrackError> for RestError {
    fn from(e: TrackError) -> Self {
        let message = if e.message.is_empty() {
            e.causes.first().map_or("null", String::as_str)
        } else {
            &e.message
        };
        Self::server(&format!(
            "Request processing failed: java.lang.RuntimeException: {message}"
        ))
    }
}
#[derive(Default)]
struct State {
    refresh: Option<String>,
    access: Option<(Instant, String)>,
    prompt: Option<DevicePrompt>,
    poll: Option<tokio::task::JoinHandle<()>>,
    generation: u64,
}
impl Drop for State {
    fn drop(&mut self) {
        if let Some(h) = self.poll.take() {
            h.abort();
        }
    }
}
impl State {
    fn accept(&mut self, response: &Value) -> Result<(), TrackError> {
        let access = token_string(response, "access_token")?;
        let kind = response["token_type"].as_str().unwrap_or("Bearer");
        if !kind.eq_ignore_ascii_case("Bearer") {
            return Err(fail("Unsupported token type"));
        }
        let secs = number(&response["expires_in"], 300).clamp(0, 86400) as u64;
        if let Some(t) = response["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 8192)
        {
            self.refresh = Some(t.to_owned())
        }
        self.access = Some((
            Instant::now() + Duration::from_secs(secs.saturating_sub(60)),
            format!("{kind} {access}"),
        ));
        Ok(())
    }
}
pub(super) struct Auth {
    accounts: [Mutex<State>; 2],
    refresh_errors: AtomicU64,
    pot: RwLock<Pot>,
    pub revision: AtomicU64,
}
impl Auth {
    pub fn new(mut pot: Pot) -> Self {
        if pot.token.as_deref().is_none_or(str::is_empty)
            || pot.visitor_data.as_deref().is_none_or(str::is_empty)
        {
            if pot.token.is_some() || pot.visitor_data.is_some() {
                tracing::warn!(target: LOADER,
                    "Both \"youtube.pot.token\" and \"youtube.pot.visitorData\" must be specified and valid for pot to apply."
                );
            }
            pot = Pot::default()
        }
        Self {
            accounts: Default::default(),
            refresh_errors: AtomicU64::default(),
            pot: RwLock::new(pot),
            revision: AtomicU64::default(),
        }
    }
    pub fn pot(&self) -> Pot {
        self.pot.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn account(&self, which: Account) -> &Mutex<State> {
        &self.accounts[which as usize]
    }
    fn change(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }
}
fn token_string<'a>(v: &'a Value, k: &str) -> Result<&'a str, TrackError> {
    v[k].as_str()
        .filter(|s| !s.is_empty() && s.len() <= 8192 && !s.chars().any(char::is_control))
        .ok_or_else(|| fail("Invalid OAuth response"))
}

impl Session {
    pub async fn initialize(self: &Arc<Self>, mut oauth: OAuth) -> Result<(), TrackError> {
        if !oauth.enabled {
            return Ok(());
        }
        if oauth.tv.is_none() && oauth.vr.is_none() {
            oauth.tv = Some(AccountOptions::default())
        }
        for (account, option) in [(Account::Tv, oauth.tv), (Account::Vr, oauth.vr)] {
            if let Some(o) = option {
                if !self.profiles.iter().any(|p| p.account() == Some(account)) {
                    tracing::warn!(target: MANAGER, "OAuth has been enabled for {} without registering a client that can use it. Please consult https://github.com/lavalink-devs/youtube-source?tab=readme-ov-file#available-clients for a list of OAuth-compatible clients.", account.name());
                }
                if self.application(account).is_err() {
                    let field = if account == Account::Tv { "tv" } else { "vr" };
                    tracing::warn!(target: LOADER, "Ignoring YouTube OAuth for {field} because application credentials are missing. Set {field}.clientId and {field}.clientSecret in oauth.json under plugins.youtube.directory.");
                    continue;
                }
                self.configure(account, o).await?;
            }
        }
        Ok(())
    }
    fn application(&self, a: Account) -> Result<&config::Application, TrackError> {
        let app = match a {
            Account::Tv => &self.data.oauth.tv,
            Account::Vr => &self.data.oauth.vr,
        };
        if app.client_id.trim().is_empty() || app.client_secret.trim().is_empty() {
            return Err(fail("OAuth application credentials are required."));
        }
        Ok(app)
    }
    async fn oauth_request(
        client: &Client,
        agent: &str,
        url: &str,
        body: Value,
        context: &str,
    ) -> Result<Value, TrackError> {
        let mut r = api::request(url, agent)?;
        Self::payload(&mut r, body, true)?;
        let res = client.single(r, None).await.map_err(api::connection)?;
        res.require_success(context)?;
        res.json(64 << 10)
            .await?
            .ok_or_else(|| fail("Invalid OAuth response"))
    }
    async fn exchange(&self, a: Account, refresh: &str) -> Result<Value, TrackError> {
        let app = self.application(a)?;
        let body = json!({"client_id":app.client_id,"client_secret":app.client_secret,"refresh_token":refresh,"grant_type":"refresh_token"});
        let result = Self::oauth_request(
            &self.client,
            &self.data.api.agent,
            &self.data.oauth.token,
            body,
            "oauth2 token fetch",
        )
        .await?;
        if let Some(error) = result["error"].as_str() {
            let code = match error {
                "invalid_grant"
                | "invalid_client"
                | "unauthorized_client"
                | "invalid_request"
                | "access_denied"
                | "invalid_scope"
                | "unsupported_grant_type" => error,
                _ => "<redacted>",
            };
            return Err(fail(format!(
                "Refreshing access token returned error {code}"
            )));
        }
        Ok(result)
    }
    async fn configure(
        self: &Arc<Self>,
        a: Account,
        options: AccountOptions,
    ) -> Result<(), TrackError> {
        let mut state = self.auth.account(a).lock().await;
        self.auth.change();
        let generation = state.generation.wrapping_add(1);
        *state = State::default();
        state.generation = generation;
        state.refresh = options.refresh_token.filter(|s| !s.is_empty());
        if let Some(t) = &state.refresh {
            let value = self.exchange(a, t).await?;
            state.accept(&value)?;
            self.auth.refresh_errors.store(0, Ordering::Relaxed);
            tracing::info!(target: HANDLER, "YouTube access token refreshed successfully");
            return Ok(());
        }
        if options.skip_initialization {
            return Ok(());
        }
        let app = self.application(a)?;
        let mut uuid = rand::random::<[u8; 16]>();
        uuid[6] = uuid[6] & 15 | 64;
        uuid[8] = uuid[8] & 63 | 128;
        let device = json!({"client_id":app.client_id,"scope":app.scope,"device_id":format!("{:032x}",u128::from_be_bytes(uuid)),"device_model":app.device_model});
        let v = Self::oauth_request(
            &self.client,
            &self.data.api.agent,
            &self.data.oauth.device,
            device,
            "device code fetch",
        )
        .await?;
        let url = token_string(&v, "verification_url")?;
        if ![
            "www.youtube.com",
            "youtube.com",
            "www.google.com",
            "accounts.google.com",
        ]
        .iter()
        .any(|h| config::host(url, h))
        {
            return Err(fail("Invalid OAuth verification URL"));
        }
        let request = json!({"client_id":app.client_id,"client_secret":app.client_secret,"code":token_string(&v,"device_code")?,"grant_type":"http://oauth.net/grant_type/device/1.0"});
        let interval = match number(&v["interval"], 5) {
            1..=300 => number(&v["interval"], 5) as u64,
            _ => 5,
        };
        let until = Instant::now()
            + Duration::from_secs(number(&v["expires_in"], 1800).clamp(1, 3600) as u64);
        let code = token_string(&v, "user_code")?;
        if code.len() > 64
            || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !matches!(Url::parse(url).ok().as_ref(),Some(u) if u.query().is_none() && matches!(u.path(), "/activate" | "/device" | "/device/"))
        {
            return Err(fail("Invalid OAuth device prompt"));
        }
        let name = a.name();
        tracing::info!(target: HANDLER, "==================================================");
        tracing::info!(target: HANDLER, "!!! DO NOT AUTHORISE WITH YOUR MAIN ACCOUNT, USE A BURNER !!!");
        tracing::info!(target: HANDLER, "OAUTH INTEGRATION ({name}): To give youtube-source access to your account, go to {url} and enter code {code}");
        tracing::info!(target: HANDLER, "!!! DO NOT AUTHORISE WITH YOUR MAIN ACCOUNT, USE A BURNER !!!");
        tracing::info!(target: HANDLER, "==================================================");
        state.prompt = Some(DevicePrompt {
            verification_url: url.into(),
            user_code: code.into(),
        });
        // Renewing the data keeps the account and the prompt already displayed.
        let weak = Arc::downgrade(&self.auth);
        let client = self.client.clone();
        let agent = self.data.api.agent.clone();
        let url = self.data.oauth.token.clone();
        state.poll = Some(tokio::spawn(async move {
            loop {
                let Some(auth) = weak.upgrade() else {
                    return;
                };
                let response = if Instant::now() >= until {
                    Ok(json!({"error":"expired_token"}))
                } else {
                    Self::oauth_request(
                        &client,
                        &agent,
                        &url,
                        request.clone(),
                        "oauth2 token fetch",
                    )
                    .await
                };
                match response {
                    Err(_) => {
                        tracing::error!(target: HANDLER, "Failed to fetch OAuth2 token response")
                    }
                    Ok(v)
                        if matches!(
                            v["error"].as_str(),
                            Some("authorization_pending" | "slow_down")
                        ) => {}
                    Ok(v) => {
                        let mut state = auth.account(a).lock().await;
                        if state.generation == generation {
                            state.prompt = None;
                            match v["error"].as_str() {
                                None if v["error"].is_null() && state.accept(&v).is_ok() => {
                                    auth.change();
                                    tracing::info!(target: HANDLER, "OAUTH INTEGRATION ({name}): Token retrieved successfully. Store your refresh token as this can be reused.");
                                }
                                Some("expired_token") => {
                                    tracing::error!(target: HANDLER, "OAUTH INTEGRATION ({name}): The device token has expired. OAuth integration has been canceled.")
                                }
                                Some("access_denied") => {
                                    tracing::error!(target: HANDLER, "OAUTH INTEGRATION ({name}): Account linking was denied. OAuth integration has been canceled.")
                                }
                                Some(
                                    err @ ("invalid_grant"
                                    | "invalid_client"
                                    | "unauthorized_client"
                                    | "invalid_request"
                                    | "invalid_scope"
                                    | "unsupported_grant_type"),
                                ) => {
                                    tracing::error!(target: HANDLER, "Unhandled OAuth2 error: {err}")
                                }
                                _ => {
                                    tracing::error!(target: HANDLER, "Unhandled OAuth2 error: <redacted>")
                                }
                            }
                        }
                        return;
                    }
                }
                drop(auth);
                tokio::time::sleep(Duration::from_secs(interval)).await;
            }
        }));
        Ok(())
    }

    pub async fn authorization(&self, a: Account, user: Option<&Value>) -> Option<String> {
        let key = match a {
            Account::Tv => "oauth-token",
            Account::Vr => "vr-oauth-token",
        };
        if let Some(t) = user.and_then(|v| v[key].as_str()) {
            return (!t.is_empty() && t.len() <= 8192 && !t.chars().any(char::is_control))
                .then(|| format!("Bearer {t}"));
        }
        let mut state = self.auth.account(a).lock().await;
        if let Some((deadline, value)) = &state.access
            && *deadline > Instant::now()
        {
            return Some(value.clone());
        }
        let refresh = state.refresh.as_deref()?;
        match self
            .exchange(a, refresh)
            .await
            .and_then(|v| state.accept(&v))
        {
            Ok(()) => {
                self.auth.refresh_errors.store(0, Ordering::Relaxed);
                tracing::info!(target: HANDLER, "YouTube access token refreshed successfully");
                state.access.as_ref().map(|(_, t)| t.clone())
            }
            Err(_) => {
                if self.auth.refresh_errors.fetch_add(1, Ordering::Relaxed) < 3 {
                    tracing::error!(target: HANDLER, "Refreshing YouTube access token failed");
                } else {
                    tracing::debug!(target: HANDLER, "Refreshing YouTube access token failed");
                }
                if let Some((until, _)) = &mut state.access {
                    *until = Instant::now() + Duration::from_secs(15)
                }
                None
            }
        }
    }
}

impl YouTube {
    pub(super) fn registered(&self) -> Result<Arc<Session>, RestError> {
        let s = self.session();
        if s.options.enabled {
            Ok(s)
        } else {
            Err(RestError::bad(
                "The YouTube source manager is not registered.",
            ))
        }
    }
    /// To be called only after authentication, without logging the response.
    pub async fn get_config(&self, a: Account) -> Result<Value, RestError> {
        let session = self.registered()?;
        let state = session.auth.account(a).lock().await;
        Ok(json!({"refreshToken":state.refresh}))
    }
    pub async fn device_prompt(&self, a: Account) -> Result<Option<DevicePrompt>, RestError> {
        let s = self.registered()?;
        let state = s.auth.account(a).lock().await;
        Ok(state.prompt.clone())
    }
    pub async fn exchange_token(&self, a: Account, token: &str) -> Result<Value, RestError> {
        let s = self.registered()?;
        if token.is_empty() || token.contains('/') || token.len() > 8192 {
            return Err(RestError {
                status: 404,
                message: "Not Found".into(),
            });
        }
        Ok(s.exchange(a, token).await?)
    }
    pub async fn post_config(&self, a: Account, body: &Value) -> Result<(), RestError> {
        let s = self.registered()?;
        let bad = || RestError::bad("Bad Request");
        if !body.is_object()
            || body
                .get("skipInitialization")
                .is_some_and(|v| !v.is_boolean())
        {
            return Err(bad());
        }
        let field = |key: &str| -> Result<Option<String>, RestError> {
            match &body[key] {
                Value::Null => Ok(None),
                Value::String(t) if t.len() <= 8192 => Ok(Some(t.clone())),
                _ => Err(bad()),
            }
        };
        let token = field("poToken")?;
        let visitor_data = field("visitorData")?;
        if body.get("refreshToken").is_some() && body["refreshToken"] != "x" {
            s.configure(
                a,
                AccountOptions {
                    refresh_token: field("refreshToken")?,
                    skip_initialization: body["skipInitialization"].as_bool().unwrap_or(true),
                },
            )
            .await?
        }
        if matches!(a, Account::Tv)
            && (token.is_none()
                || visitor_data.is_none()
                || (token.as_deref() != Some("") && visitor_data.as_deref() != Some("")))
        {
            *s.auth.pot.write().unwrap_or_else(|e| e.into_inner()) = Pot {
                token,
                visitor_data,
            };
            s.auth.change();
        }
        Ok(())
    }
}
