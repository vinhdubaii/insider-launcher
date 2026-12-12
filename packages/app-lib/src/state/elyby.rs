//! Ely.by accounts.
//!
//! Sign-in uses the launcher endpoints of `authserver.ely.by`, and the game is
//! started with [authlib-injector](https://github.com/yushijinhun/authlib-injector)
//! so that it talks to Ely.by instead of Mojang.

use std::path::Path;
use std::sync::LazyLock;

use chrono::{DateTime, Duration, TimeZone, Utc};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::{AccountType, Credentials, MinecraftProfile};
use crate::ErrorKind;
use crate::util::fetch::{INSECURE_REQWEST_CLIENT, REQWEST_CLIENT};

const AUTH_SERVER: &str = "https://authserver.ely.by";

/// How long a token is trusted before Ely.by is asked about it again.
const REVALIDATE_AFTER: Duration = Duration::hours(1);

const INJECTOR_FILE: &str = "authlib-injector-1.2.8.jar";
const INJECTOR_URL: &str = "https://github.com/yushijinhun/authlib-injector/releases/download/v1.2.8/authlib-injector-1.2.8.jar";
const INJECTOR_SHA256: &str =
    "9c7f4343e6c82034958ffb48c14a2cb0c85928be7283103ce17da00c6d5a7b10";

/// Stops two tasks from refreshing the same token at once, which would make
/// the slower one fail with an already replaced token.
static REFRESH_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Default::default);

/// Result of a sign-in attempt that reached Ely.by and had a valid password.
#[derive(Debug)]
pub enum ElyByLogin {
    SignedIn(Box<Credentials>),
    /// The account has two-factor authentication, ask for the code and retry.
    TwoFactorRequired,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    access_token: String,
    selected_profile: Option<Profile>,
}

#[derive(Deserialize)]
struct Profile {
    id: Uuid,
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    #[serde(default)]
    error_message: String,
}

fn rejected(message: impl Into<String>) -> crate::Error {
    ErrorKind::InputError(message.into()).into()
}

async fn post(
    server: &str,
    endpoint: &str,
    body: serde_json::Value,
) -> crate::Result<reqwest::Response> {
    Ok(INSECURE_REQWEST_CLIENT
        .post(format!("{server}/auth/{endpoint}"))
        .json(&body)
        .send()
        .await?)
}

/// Signs in with a password. The password is sent to Ely.by and not stored.
pub(crate) async fn login(
    username: &str,
    password: &str,
    totp: Option<&str>,
) -> crate::Result<ElyByLogin> {
    login_at(AUTH_SERVER, username, password, totp).await
}

async fn login_at(
    server: &str,
    username: &str,
    password: &str,
    totp: Option<&str>,
) -> crate::Result<ElyByLogin> {
    let client_token = Uuid::new_v4().simple().to_string();
    let password = match totp.map(str::trim).filter(|code| !code.is_empty()) {
        Some(code) => format!("{password}:{code}"),
        None => password.to_string(),
    };

    let response = post(
        server,
        "authenticate",
        json!({
            "username": username.trim(),
            "password": password,
            "clientToken": client_token,
        }),
    )
    .await?;

    let status = response.status();
    if !status.is_success() {
        let body: ErrorBody = response.json().await.unwrap_or_default();
        if body.error_message.contains("two factor") {
            return Ok(ElyByLogin::TwoFactorRequired);
        }
        return Err(rejected(if body.error_message.is_empty() {
            format!("Ely.by returned {status}")
        } else {
            body.error_message
        }));
    }

    let session: Session = response.json().await?;
    let profile = session
        .selected_profile
        .ok_or_else(|| rejected("This Ely.by account has no player profile"))?;

    Ok(ElyByLogin::SignedIn(Box::new(Credentials {
        offline_profile: MinecraftProfile {
            id: profile.id,
            name: profile.name,
            ..MinecraftProfile::default()
        },
        access_token: session.access_token,
        refresh_token: client_token,
        expires: Utc::now() + REVALIDATE_AFTER,
        active: true,
        account_type: AccountType::ElyBy,
    })))
}

/// Checks the token of `credentials` and replaces it if Ely.by no longer
/// accepts it. Keeps the current token when Ely.by cannot be reached, so that
/// an outage does not block offline play.
pub(crate) async fn refresh(
    credentials: &mut Credentials,
    exec: impl sqlx::Executor<'_, Database = sqlx::Sqlite> + Copy,
) -> crate::Result<()> {
    let _guard = REFRESH_LOCK.lock().await;

    // Another task may have refreshed this account while we waited.
    let uuid = credentials.offline_profile.id.as_hyphenated().to_string();
    let stored = sqlx::query!(
        "SELECT access_token, expires FROM minecraft_users WHERE uuid = $1",
        uuid,
    )
    .fetch_optional(exec)
    .await?;
    if let Some(stored) = stored {
        credentials.access_token = stored.access_token;
        credentials.expires = timestamp(stored.expires);
        if !super::minecraft_auth::needs_refresh(credentials.expires) {
            return Ok(());
        }
    }

    if refresh_at(AUTH_SERVER, credentials).await? {
        credentials.upsert(exec).await?;
    }

    Ok(())
}

/// Returns whether `credentials` changed and needs saving.
async fn refresh_at(
    server: &str,
    credentials: &mut Credentials,
) -> crate::Result<bool> {
    let body = json!({ "accessToken": credentials.access_token });
    match post(server, "validate", body).await {
        Ok(response) if response.status().is_success() => {
            credentials.expires = Utc::now() + REVALIDATE_AFTER;
            return Ok(true);
        }
        Ok(response) if is_rejection(response.status()) => {}
        Ok(response) => {
            tracing::warn!("Ely.by validate returned {}", response.status());
            return Ok(false);
        }
        Err(error) => {
            tracing::warn!("Could not reach Ely.by: {error}");
            return Ok(false);
        }
    }

    let body = json!({
        "accessToken": credentials.access_token,
        "clientToken": credentials.refresh_token,
    });
    let response = match post(server, "refresh", body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!("Could not reach Ely.by: {error}");
            return Ok(false);
        }
    };

    let status = response.status();
    if is_rejection(status) {
        return Err(rejected(format!(
            "The Ely.by session of {} has expired. Add the account again.",
            credentials.offline_profile.name
        )));
    }
    if !status.is_success() {
        tracing::warn!("Ely.by refresh returned {status}");
        return Ok(false);
    }

    let session: Session = response.json().await?;
    credentials.access_token = session.access_token;
    credentials.expires = Utc::now() + REVALIDATE_AFTER;
    Ok(true)
}

fn is_rejection(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
    )
}

fn timestamp(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(seconds, 0)
        .single()
        .unwrap_or_else(Utc::now)
}

fn is_expected_injector(bytes: &[u8]) -> bool {
    hex::encode(Sha256::digest(bytes)) == INJECTOR_SHA256
}

/// Returns the JVM argument that points the game at Ely.by, downloading
/// authlib-injector into `dir` the first time.
pub(crate) async fn java_agent_argument(dir: &Path) -> crate::Result<String> {
    let path = dir.join(INJECTOR_FILE);
    let cached = tokio::fs::read(&path)
        .await
        .is_ok_and(|bytes| is_expected_injector(&bytes));

    if !cached {
        let bytes = REQWEST_CLIENT
            .get(INJECTOR_URL)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        if !is_expected_injector(&bytes) {
            return Err(ErrorKind::LauncherError(
                "The downloaded authlib-injector does not match its checksum"
                    .to_string(),
            )
            .into());
        }
        tokio::fs::create_dir_all(dir).await?;
        tokio::fs::write(&path, &bytes).await?;
    }

    Ok(format!("-javaagent:{}=ely.by", path.display()))
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    const SESSION: &str = r#"{"accessToken":"new-token","selectedProfile":{"id":"ffc8fdc95824509e8a57c99b940fb996","name":"ErickSkrauch"}}"#;

    /// Answers one request per entry and returns the request texts.
    async fn server(
        responses: Vec<(u16, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        crate::install_crypto_provider();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                // The JSON body is the last thing sent.
                while !request.ends_with(b"}") {
                    let read = stream.read(&mut buffer).await.unwrap();
                    assert_ne!(read, 0);
                    request.extend_from_slice(&buffer[..read]);
                }
                requests.push(String::from_utf8(request).unwrap());
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        (address, handle)
    }

    async fn signed_in(address: &str, totp: Option<&str>) -> Credentials {
        match login_at(address, " me@example.com ", "secret", totp)
            .await
            .unwrap()
        {
            ElyByLogin::SignedIn(credentials) => *credentials,
            ElyByLogin::TwoFactorRequired => panic!("asked for a code"),
        }
    }

    #[tokio::test]
    async fn signs_in_and_appends_the_two_factor_code() {
        let (address, requests) = server(vec![(200, SESSION)]).await;
        let credentials = signed_in(&address, Some(" 123456 ")).await;

        assert_eq!(credentials.account_type, AccountType::ElyBy);
        assert_eq!(credentials.offline_profile.name, "ErickSkrauch");
        assert_eq!(credentials.access_token, "new-token");
        let request = &requests.await.unwrap()[0];
        assert!(request.starts_with("POST /auth/authenticate "));
        assert!(request.contains(r#""password":"secret:123456""#));
        assert!(request.contains(r#""username":"me@example.com""#));
    }

    #[tokio::test]
    async fn reports_two_factor_and_wrong_passwords() {
        let (address, _) = server(vec![
            (401, r#"{"error":"ForbiddenOperationException","errorMessage":"Account protected with two factor auth."}"#),
            (401, r#"{"error":"ForbiddenOperationException","errorMessage":"Invalid credentials. Invalid email or password."}"#),
        ])
        .await;

        assert!(matches!(
            login_at(&address, "me", "secret", None).await.unwrap(),
            ElyByLogin::TwoFactorRequired
        ));
        let error = login_at(&address, "me", "wrong", None).await.unwrap_err();
        assert!(error.to_string().contains("Invalid email or password"));
    }

    #[tokio::test]
    async fn replaces_a_rejected_token_and_reports_an_expired_session() {
        let (address, requests) = server(vec![
            (200, SESSION),
            (401, "{}"),
            (200, r#"{"accessToken":"newer-token"}"#),
            (401, "{}"),
            (401, "{}"),
            (503, "{}"),
        ])
        .await;
        let mut credentials = signed_in(&address, None).await;

        assert!(refresh_at(&address, &mut credentials).await.unwrap());
        assert_eq!(credentials.access_token, "newer-token");
        assert!(refresh_at(&address, &mut credentials).await.is_err());
        // A server problem keeps the token.
        assert!(!refresh_at(&address, &mut credentials).await.unwrap());
        assert_eq!(credentials.access_token, "newer-token");
        let requests = requests.await.unwrap();
        assert!(requests[2].starts_with("POST /auth/refresh "));
        assert!(requests[2].contains(&credentials.refresh_token));
    }

    #[tokio::test]
    async fn saves_the_account_type() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .await
            .unwrap();
        sqlx::migrate!().run(&pool).await.unwrap();
        let (address, _) = server(vec![(200, SESSION)]).await;
        let credentials = signed_in(&address, None).await;

        credentials.upsert(&pool).await.unwrap();
        let stored = Credentials::get_active(&pool).await.unwrap().unwrap();

        assert_eq!(stored.account_type, AccountType::ElyBy);
        assert_eq!(stored.offline_profile.name, "ErickSkrauch");
        assert_eq!(stored.refresh_token, credentials.refresh_token);
    }

    #[tokio::test]
    #[ignore = "downloads authlib-injector from GitHub"]
    async fn downloads_the_injector() {
        crate::install_crypto_provider();
        let dir = tempfile::tempdir().unwrap();
        let argument = java_agent_argument(dir.path()).await.unwrap();
        assert!(argument.ends_with("=ely.by"));
    }
}
