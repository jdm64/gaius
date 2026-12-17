/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    auth::{
        client::{LOGIN_TIMEOUT, OAuthClient},
        file::{OAuthFile, OAuthFileRequester},
        spec::{OAuthKind, OAuthSpec},
    },
    config::Config,
};
use std::{
    error::Error,
    sync::{Arc, OnceLock},
};
use tokio::{
    io::BufReader,
    sync::{Mutex, watch},
};

const INVALID_GRANT: &str = "invalid_grant";

pub struct OAuthHandle {
    spec: &'static OAuthSpec,
    token: watch::Sender<Option<OAuthFile>>,
    token_rx: watch::Receiver<Option<OAuthFile>>,
    login_lock: Mutex<()>,
}

/// One login per provider, kept for the life of the process.
static SHARED: [OnceLock<Result<Arc<OAuthHandle>, String>>; 2] = [OnceLock::new(), OnceLock::new()];

impl std::fmt::Debug for OAuthHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubAuth")
            .field("provider", &self.spec.id)
            .field("logged_in", &self.is_logged_in())
            .field("account_id", &self.account_id())
            .finish_non_exhaustive()
    }
}

impl PartialEq for OAuthHandle {
    fn eq(&self, other: &Self) -> bool {
        self.token() == other.token() && std::ptr::eq(self.spec, other.spec)
    }
}

impl OAuthHandle {
    fn new(spec: &'static OAuthSpec) -> Result<OAuthHandle, Box<dyn Error>> {
        let token = OAuthFile::load(spec.id)?;
        Ok(Self::at(spec, token))
    }

    pub fn get(kind: OAuthKind) -> Result<Arc<OAuthHandle>, Box<dyn Error>> {
        let spec = kind.spec();
        match SHARED[kind.slot()].get_or_init(|| {
            OAuthHandle::new(spec)
                .map(Arc::new)
                .map_err(|err| err.to_string())
        }) {
            Ok(auth) => Ok(auth.clone()),
            Err(err) => Err(err.clone().into()),
        }
    }

    pub fn at(spec: &'static OAuthSpec, token: Option<OAuthFile>) -> OAuthHandle {
        let (token, token_rx) = watch::channel(token);
        OAuthHandle {
            spec,
            token,
            token_rx,
            login_lock: Mutex::new(()),
        }
    }

    pub fn spec(&self) -> &'static OAuthSpec {
        self.spec
    }

    pub fn token(&self) -> Option<OAuthFile> {
        self.token_rx.borrow().clone()
    }

    pub fn account_id(&self) -> Option<String> {
        self.token_rx
            .borrow()
            .as_ref()
            .and_then(|token| token.account_id.clone())
    }

    pub fn is_logged_in(&self) -> bool {
        self.token_rx.borrow().is_some()
    }

    pub fn set_token(&self, token: Option<OAuthFile>) {
        self.token.send_replace(token);
    }

    pub async fn save_token(&self) -> Result<(), Box<dyn Error>> {
        if let Some(token) = self.token() {
            token.save(self.spec.id)?
        }
        Ok(())
    }

    /// Run the OAuth authorization code + PKCE flow and store the token.
    pub async fn login(kind: OAuthKind) -> Result<(), Box<dyn Error>> {
        let handle = OAuthHandle::get(kind)?;
        let login = handle.begin_login().await?;

        println!();
        println!("{}", login.spec.sign_in_msg);
        println!("If a browser doesn't automatically open,");
        println!("Open this URL to continue:");
        println!();
        println!("  {}", login.short_url);
        println!();

        let _browser = webbrowser::open(&login.short_url);

        let code = if login.spec.paste_code {
            println!("If the page shows a code to copy back instead of redirecting,");
            println!("paste it here and press Enter:");
            println!();

            let mut paste = BufReader::new(tokio::io::stdin());
            tokio::time::timeout(LOGIN_TIMEOUT, login.oauth.await_code(&mut paste))
                .await
                .map_err(|_| OAuthClient::login_timed_out())??
        } else {
            login.oauth.await_callback().await?
        };

        handle.finish_login(&login, &code).await?;

        let mut config = Config::new();
        config.load(false).await?;
        config.ensure_oauth_provider(kind)?;

        println!("Logged in to {}.", login.spec.display);
        Ok(())
    }

    pub async fn begin_login(&self) -> Result<Login, Box<dyn Error>> {
        let spec = self.spec;
        let redirect = &spec.redirect;
        let addrs = redirect.addrs();
        let addrs: Vec<&str> = addrs.iter().map(String::as_str).collect();
        let nonce = spec.generate_nonce();

        let mut oauth = OAuthClient::new(
            |code_verifier, state, addr| {
                let redirect_uri = redirect.uri(addr.port());
                spec.authorize_url(code_verifier, state, &redirect_uri, nonce.as_deref())
            },
            &addrs,
        )
        .await?;

        let addr = oauth.local_addr()?;
        let host = match addr.ip() {
            std::net::IpAddr::V4(ip) => ip.to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
        };
        let short_url = format!("http://{host}:{}/oauth/{}", addr.port(), spec.id);
        oauth.set_short_redirect(format!("/oauth/{}", spec.id), oauth.url.clone());
        let redirect_uri = redirect.uri(addr.port());

        Ok(Login {
            oauth,
            spec,
            nonce,
            redirect_uri,
            short_url,
        })
    }

    pub async fn finish_login(&self, login: &Login, code: &str) -> Result<(), Box<dyn Error>> {
        let _guard = self.login_lock.lock().await;
        let client = OAuthFileRequester::new(self.spec)?;
        let token = client
            .authorization_code(
                code,
                &login.oauth.code_verifier,
                &login.redirect_uri,
                login.nonce.as_deref(),
            )
            .await?;

        self.set_token(Some(token));
        self.save_token().await
    }

    pub async fn refresh_now(&self) -> Result<(), Box<dyn Error>> {
        let _guard = self.login_lock.lock().await;
        self.exchange_token().await
    }

    pub async fn refresh(&self) -> Result<(), Box<dyn Error>> {
        let _guard = self.login_lock.lock().await;
        let current = self.token().ok_or_else(|| self.spec.not_logged_in())?;
        if !current.needs_refresh() {
            return Ok(());
        }

        self.exchange_token().await
    }

    async fn exchange_token(&self) -> Result<(), Box<dyn Error>> {
        let current = self.token().ok_or_else(|| self.spec.not_logged_in())?;
        let client = OAuthFileRequester::new(self.spec)?;
        let token = match client.refresh_token(&current).await {
            Ok(token) => token,
            Err(err) => {
                if err
                    .downcast_ref::<TokenError>()
                    .is_some_and(TokenError::is_permanent)
                {
                    self.forget()?;
                }

                return Err(err);
            }
        };

        self.set_token(Some(token));
        self.save_token().await
    }

    fn forget(&self) -> Result<(), Box<dyn Error>> {
        self.set_token(None);
        OAuthFile::delete(self.spec.id)?;
        Ok(())
    }

    pub async fn access_token(&self) -> Result<String, Box<dyn Error>> {
        let token = self.token().ok_or_else(|| self.spec.not_logged_in())?;
        if !token.needs_refresh() {
            return Ok(token.access_token);
        }

        self.refresh().await?;
        Ok(self
            .token()
            .map(|token| token.access_token)
            .ok_or_else(|| self.spec.not_logged_in())?)
    }
}

#[derive(Debug)]
pub struct TokenError {
    pub status: reqwest::StatusCode,
    pub code: Option<String>,
    pub message: String,
}

impl TokenError {
    pub fn is_permanent(&self) -> bool {
        if self.status == reqwest::StatusCode::UNAUTHORIZED {
            return true;
        }

        self.status == reqwest::StatusCode::BAD_REQUEST
            && self.code.as_deref() == Some(INVALID_GRANT)
    }
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for TokenError {}

pub struct Login {
    pub oauth: OAuthClient,
    pub spec: &'static OAuthSpec,
    pub nonce: Option<String>,
    pub redirect_uri: String,
    pub short_url: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("spec", &self.spec.id)
            .field("nonce", &self.nonce)
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}
