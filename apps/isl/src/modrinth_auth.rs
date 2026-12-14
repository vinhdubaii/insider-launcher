//! Sign in with a Modrinth account, the way the Modrinth app does it.
//!
//! The browser signs the user in on modrinth.com, then sends the new session
//! token back to a tiny web server that ISL runs on the loopback address. The
//! token travels sealed to a one-time key made by ISL, so a program that peeks
//! at the local request cannot use it.
//!
//! Protocol 2 of the Modrinth site, as written down in the Modrinth app:
//! wire format, base64url without padding:
//! `version || spki_len || spki || iv || ciphertext`
//! - `version`: 1 byte, `0x02`
//! - `spki_len`: 2 bytes, big-endian length of the ephemeral P-256 public key
//! - `spki`: the ephemeral public key, DER SubjectPublicKeyInfo
//! - `iv`: 12-byte AES-GCM nonce
//! - `ciphertext`: AES-256-GCM ciphertext with the 16-byte tag appended
//!
//! The AES key is HKDF-SHA256 over the ECDH shared secret (the P-256 x
//! coordinate), salt of 32 zero bytes, info `modrinth-app-auth-v2`, 32 bytes of
//! output. The plain text is UTF-8 `{nonce}.{sessionToken}`.

use std::net::SocketAddr;
use std::time::Duration;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use anyhow::{Context, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::PublicKey;
use p256::SecretKey;
use p256::ecdh::diffie_hellman;
use p256::elliptic_curve::Generate;
use p256::pkcs8::{DecodePublicKey, EncodePublicKey};
use rand::Rng;
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use url::Url;

/// The version of the sign-in conversation with modrinth.com.
const LAUNCHER_AUTH_PROTOCOL: &str = "2";
const SEAL_VERSION: u8 = 2;
const PROTOCOL_INFO: &[u8] = b"modrinth-app-auth-v2";
const MAX_SEALED_LEN: usize = 4096;
const MAX_EPHEMERAL_SPKI_LEN: usize = 256;
/// Longest value accepted in the reply of the browser.
const MAX_PARAM_LEN: usize = 4096;
/// Longest start of a request that is looked at.
const MAX_REQUEST_HEAD: usize = 8192;

/// The key pair and the one-time number of a single sign-in attempt.
pub struct AuthSeal {
    secret: SecretKey,
    nonce: String,
}

impl AuthSeal {
    pub fn generate() -> Self {
        let mut rng = rand::rng();
        let secret = SecretKey::generate_from_rng(&mut rng);
        let mut nonce_bytes = [0u8; 16];
        rng.fill_bytes(&mut nonce_bytes);

        Self {
            secret,
            nonce: URL_SAFE_NO_PAD.encode(nonce_bytes),
        }
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// The public half of the key, ready to be put in a web address.
    pub fn public_key(&self) -> anyhow::Result<String> {
        let der = self
            .secret
            .public_key()
            .to_public_key_der()
            .context("failed to encode the sign-in public key")?;

        Ok(URL_SAFE_NO_PAD.encode(der.as_bytes()))
    }

    /// Unseals the session token the site sent back.
    pub fn open(&self, sealed: &str) -> anyhow::Result<String> {
        open_session(&self.secret, sealed, &self.nonce)
    }
}

fn open_session(
    secret: &SecretKey,
    sealed: &str,
    expected_nonce: &str,
) -> anyhow::Result<String> {
    if sealed.len() > MAX_SEALED_LEN {
        return Err(invalid_sealed_session());
    }

    let bytes = URL_SAFE_NO_PAD
        .decode(sealed)
        .map_err(|_| invalid_sealed_session())?;
    if bytes.first() != Some(&SEAL_VERSION) || bytes.len() < 3 {
        return Err(invalid_sealed_session());
    }

    let spki_len = u16::from_be_bytes([bytes[1], bytes[2]]) as usize;
    let header_len = 3 + spki_len + 12;
    if spki_len == 0
        || spki_len > MAX_EPHEMERAL_SPKI_LEN
        || bytes.len() < header_len + 16
    {
        return Err(invalid_sealed_session());
    }

    let spki = &bytes[3..3 + spki_len];
    let iv = &bytes[3 + spki_len..header_len];
    let ciphertext = &bytes[header_len..];
    let ephemeral_public = PublicKey::from_public_key_der(spki)
        .map_err(|_| invalid_sealed_session())?;
    let cipher = derive_cipher(secret, &ephemeral_public)?;
    let mut iv_bytes = [0u8; 12];
    iv_bytes.copy_from_slice(iv);
    let plaintext = cipher
        .decrypt(&Nonce::from(iv_bytes), ciphertext)
        .map_err(|_| invalid_sealed_session())?;
    let plaintext = std::str::from_utf8(&plaintext)
        .map_err(|_| invalid_sealed_session())?;
    let (nonce, token) = plaintext
        .split_once('.')
        .ok_or_else(invalid_sealed_session)?;

    if nonce != expected_nonce || !is_session_token(token) {
        return Err(invalid_sealed_session());
    }

    Ok(token.to_string())
}

fn derive_cipher(
    secret: &SecretKey,
    public: &PublicKey,
) -> anyhow::Result<Aes256Gcm> {
    let shared = diffie_hellman(secret.to_nonzero_scalar(), public.as_affine());
    let mut aes_key = [0u8; 32];
    Hkdf::<Sha256>::new(None, shared.raw_secret_bytes())
        .expand(PROTOCOL_INFO, &mut aes_key)
        .map_err(|_| invalid_sealed_session())?;

    Aes256Gcm::new_from_slice(&aes_key).map_err(|_| invalid_sealed_session())
}

/// Modrinth session tokens look like `mra_` followed by letters and digits.
fn is_session_token(token: &str) -> bool {
    let Some(rest) = token.strip_prefix("mra_") else {
        return false;
    };

    (32..=128).contains(&rest.len())
        && rest.chars().all(|character| character.is_ascii_alphanumeric())
}

fn invalid_sealed_session() -> anyhow::Error {
    anyhow!("invalid sealed sign-in session")
}

/// The address to open in the browser: the sign-in page of Modrinth plus the
/// parts it needs to send the sealed token back to this computer.
pub fn auth_request_url(
    begin_url: &str,
    socket: &SocketAddr,
    public_key: &str,
    nonce: &str,
) -> anyhow::Result<String> {
    let mut url =
        Url::parse(begin_url).context("failed to build the sign-in address")?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("launcher", "true");
        query.append_pair("protocol", LAUNCHER_AUTH_PROTOCOL);
        query.append_pair("key", public_key);
        query.append_pair("nonce", nonce);
        query.append_pair("ipver", if socket.is_ipv4() { "4" } else { "6" });
        query.append_pair("port", &socket.port().to_string());
    }

    Ok(url.into())
}

/// Reads the sealed code out of the first line of the browser's request, for
/// example `GET /?code=abc&nonce=def HTTP/1.1`. Requests of another sign-in
/// attempt (a different nonce) are refused.
fn parse_reply(request_head: &str, expected_nonce: &str) -> Option<String> {
    let line = request_head.lines().next()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;

    let url = Url::parse("http://localhost").ok()?.join(target).ok()?;
    let mut code = None;
    let mut nonce = None;
    for (key, value) in url.query_pairs() {
        if value.len() > MAX_PARAM_LEN {
            return None;
        }
        match key.as_ref() {
            "code" => code = Some(value.into_owned()),
            "nonce" => nonce = Some(value.into_owned()),
            _ => {}
        }
    }

    let code = code.filter(|code| !code.is_empty())?;
    (nonce.as_deref() == Some(expected_nonce)).then_some(code)
}

/// Waits for the browser to deliver the code. Returns `None` when cancelled.
pub async fn wait_for_code(
    listener: TcpListener,
    expected_nonce: &str,
    mut cancel: oneshot::Receiver<()>,
) -> Option<String> {
    loop {
        tokio::select! {
            biased;
            _ = &mut cancel => return None,
            accepted = listener.accept() => {
                let Ok((mut socket, _)) = accepted else {
                    continue;
                };
                if let Some(code) = answer(&mut socket, expected_nonce).await {
                    return Some(code);
                }
            }
        }
    }
}

/// Handles one connection. Gives the code back when the request was valid.
async fn answer(socket: &mut TcpStream, expected_nonce: &str) -> Option<String> {
    let head = read_request_head(socket).await;
    let code = parse_reply(&head, expected_nonce);

    let (status, title, message) = if code.is_some() {
        (
            "200 OK",
            "Signed in",
            "You are signed in. You can close this page and go back to ISL.",
        )
    } else {
        (
            "400 Bad Request",
            "Something went wrong",
            "The sign-in code was not found. Please try signing in again.",
        )
    };
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
         </head><body style=\"font-family:sans-serif;text-align:center;margin-top:20vh\">\
         <h1>{title}</h1><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );

    // The browser may already be gone, the code was read either way.
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
    code
}

/// Reads up to the end of the first line of the request.
async fn read_request_head(socket: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];

    while head.len() < MAX_REQUEST_HEAD && !head.contains(&b'\n') {
        let read = tokio::time::timeout(
            Duration::from_secs(5),
            socket.read(&mut chunk),
        )
        .await;
        match read {
            Ok(Ok(count)) if count > 0 => head.extend_from_slice(&chunk[..count]),
            _ => break,
        }
    }

    String::from_utf8_lossy(&head).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::Aead;

    const TOKEN: &str = "mra_0123456789abcdef0123456789abcdef0123";

    /// Seals a token the way the Modrinth site does, to test `open`.
    fn seal_like_the_site(app_public_key: &str, nonce: &str, token: &str) -> String {
        let app_public = PublicKey::from_public_key_der(
            &URL_SAFE_NO_PAD.decode(app_public_key).unwrap(),
        )
        .unwrap();

        let mut rng = rand::rng();
        let site_secret = SecretKey::generate_from_rng(&mut rng);
        let cipher = derive_cipher(&site_secret, &app_public).unwrap();

        let mut iv = [0u8; 12];
        rng.fill_bytes(&mut iv);
        let ciphertext = cipher
            .encrypt(&Nonce::from(iv), format!("{nonce}.{token}").as_bytes())
            .unwrap();

        let spki = site_secret.public_key().to_public_key_der().unwrap();
        let mut sealed = vec![SEAL_VERSION];
        sealed.extend_from_slice(&(spki.as_bytes().len() as u16).to_be_bytes());
        sealed.extend_from_slice(spki.as_bytes());
        sealed.extend_from_slice(&iv);
        sealed.extend_from_slice(&ciphertext);
        URL_SAFE_NO_PAD.encode(sealed)
    }

    #[test]
    fn a_sealed_token_can_be_opened() {
        let seal = AuthSeal::generate();
        let sealed = seal_like_the_site(
            &seal.public_key().unwrap(),
            seal.nonce(),
            TOKEN,
        );
        assert_eq!(seal.open(&sealed).unwrap(), TOKEN);
    }

    #[test]
    fn a_token_sealed_for_another_attempt_is_refused() {
        let seal = AuthSeal::generate();
        let other = AuthSeal::generate();
        let sealed = seal_like_the_site(
            &seal.public_key().unwrap(),
            other.nonce(),
            TOKEN,
        );
        assert!(seal.open(&sealed).is_err());

        // Sealed to somebody else's key.
        let stolen = seal_like_the_site(
            &other.public_key().unwrap(),
            seal.nonce(),
            TOKEN,
        );
        assert!(seal.open(&stolen).is_err());
    }

    #[test]
    fn junk_and_odd_tokens_are_refused() {
        let seal = AuthSeal::generate();
        assert!(seal.open("").is_err());
        assert!(seal.open("AAAA").is_err());
        assert!(seal.open(&"A".repeat(5000)).is_err());

        let sealed = seal_like_the_site(
            &seal.public_key().unwrap(),
            seal.nonce(),
            "not-a-session-token",
        );
        assert!(seal.open(&sealed).is_err());
    }

    #[test]
    fn the_request_address_carries_everything_the_site_needs() {
        let socket: SocketAddr = "127.0.0.1:5123".parse().unwrap();
        let url = auth_request_url(
            "https://modrinth.com/auth/sign-in",
            &socket,
            "KEY",
            "NONCE",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://modrinth.com/auth/sign-in?launcher=true&protocol=2\
             &key=KEY&nonce=NONCE&ipver=4&port=5123"
        );
    }

    #[test]
    fn replies_need_the_right_nonce() {
        let good = "GET /?code=SEALED&nonce=N1 HTTP/1.1\r\nHost: x\r\n\r\n";
        assert_eq!(parse_reply(good, "N1"), Some("SEALED".to_string()));
        assert_eq!(parse_reply(good, "N2"), None);
        assert_eq!(parse_reply("POST /?code=a&nonce=N1 HTTP/1.1", "N1"), None);
        assert_eq!(parse_reply("GET /?nonce=N1 HTTP/1.1", "N1"), None);
        assert_eq!(parse_reply("GET /?code=a HTTP/1.1", "N1"), None);
        assert_eq!(parse_reply("", "N1"), None);
    }

    #[tokio::test]
    async fn the_listener_hands_over_the_code_and_ignores_strangers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let waiting = tokio::spawn(async move {
            wait_for_code(listener, "N1", cancel_rx).await
        });

        // A request with the wrong nonce is answered with an error.
        let mut stranger = TcpStream::connect(address).await.unwrap();
        stranger
            .write_all(b"GET /?code=EVIL&nonce=nope HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        stranger.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 400"));

        let mut browser = TcpStream::connect(address).await.unwrap();
        browser
            .write_all(b"GET /?code=GOOD&nonce=N1 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        browser.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"));

        assert_eq!(waiting.await.unwrap(), Some("GOOD".to_string()));
    }

    #[tokio::test]
    async fn cancelling_stops_the_wait() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let waiting = tokio::spawn(async move {
            wait_for_code(listener, "N1", cancel_rx).await
        });
        cancel_tx.send(()).unwrap();
        assert_eq!(waiting.await.unwrap(), None);
    }
}
