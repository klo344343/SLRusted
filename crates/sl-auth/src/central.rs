//! The Central Server API, as used by an unverified server: only the public key that signs
//! player tokens is needed (`ServerConsole.RefreshPublicKey`). The server is not registered on
//! the server list; players join it by address.
//!
//! The key comes from `https://<server>.<domain>/v5/publickey.php?major=<major>` as
//! `{"key": "<PEM>", "signature": "<base64>"}`; the signature is checked against the master key
//! embedded in the game (extracted locally by `tools/schema-extract`).
//!
//! Like the game, the server first picks a central server from `https://api.<domain>/servers.php`.
//! This matters: the signature covers the PEM with CRLF line endings, which the listed servers
//! return, while `api` itself returns LF and does not verify as is (not even with the game's code).

use std::{io::Read, path::Path, time::Duration};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use sl_crypto::PublicKey;

/// How often the game refreshes the key (`Thread.Sleep(360000)`).
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(360);
const MAX_SERVER_LIST_BYTES: usize = 16 * 1024;
/// Bound the on-disk response before parsing or allocating it.
const MAX_TOKEN_KEY_CACHE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug)]
pub struct CentralConfig {
    /// `CentralServer.CurrentDomain`.
    pub domain: String,
    /// `CentralServer.SelectedServer`; `api` is the fallback the game also uses.
    pub server: String,
    pub major_version: u8,
}

impl Default for CentralConfig {
    fn default() -> Self {
        Self {
            domain: "scpslgame.com".into(),
            server: "api".into(),
            major_version: 15,
        }
    }
}

impl CentralConfig {
    /// `CentralServer.StandardUrl`.
    pub fn standard_url(&self) -> String {
        format!("https://{}.{}/", self.server, self.domain)
    }

    pub fn public_key_url(&self) -> String {
        format!(
            "{}v5/publickey.php?major={}",
            self.standard_url(),
            self.major_version
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CentralError {
    #[error("request to the Central Server failed: {0}")]
    Http(String),
    #[error("unexpected response from the Central Server: {0}")]
    Response(String),
    #[error("the token key is not signed by the Central Server master key")]
    BadSignature,
    #[error("the master key is missing or invalid (run tools/schema-extract)")]
    MasterKey,
}

/// `CentralServer.CentralServerRegex`: server names are alphanumeric.
fn valid_server_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 63 && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Parses `servers.php` (`;`-separated names).
pub fn parse_server_list(body: &str) -> Vec<String> {
    body.split(';')
        .map(str::trim)
        .filter(|s| valid_server_name(s))
        .map(str::to_owned)
        .collect()
}

fn http_get(url: &str) -> Result<String, CentralError> {
    ureq::get(url)
        .set("User-Agent", "SCPSL") // as DotnetHttp
        .timeout(Duration::from_secs(15))
        .call()
        .map_err(|e| CentralError::Http(e.to_string()))?
        .into_string()
        .map_err(|e| CentralError::Http(e.to_string()))
}

/// `RefreshServerList`: the central servers to use, from `api`.
pub fn fetch_server_list(config: &CentralConfig) -> Result<Vec<String>, CentralError> {
    let list = parse_server_list(&http_get(&format!(
        "https://api.{}/servers.php",
        config.domain
    ))?);
    if list.is_empty() {
        return Err(CentralError::Response("empty server list".into()));
    }
    Ok(list)
}

/// The key that signs player tokens, verified against the master key.
#[derive(Clone, Debug)]
pub struct TokenKey {
    pub key: PublicKey,
    pub pem: String,
    /// `Sha.HashToString(Sha.Sha256(ECDSA.KeyToString(key)))`, what the game logs to identify the key.
    pub sha256: String,
    /// The `publickey.php` response it was read from: what a cache stores, since it carries the
    /// master key's signature and can be verified again when loaded.
    pub response: String,
}

#[derive(Deserialize)]
struct PublicKeyResponse {
    key: String,
    signature: String,
}

/// Checks a `publickey.php` response body against the master key.
pub fn parse_public_key_response(body: &str, master: &PublicKey) -> Result<TokenKey, CentralError> {
    let response: PublicKeyResponse =
        serde_json::from_str(body).map_err(|e| CentralError::Response(e.to_string()))?;
    // The signed text has CRLF line endings; accept an LF copy of it too (see the module docs).
    let crlf = response.key.replace("\r\n", "\n").replace('\n', "\r\n");
    let pem = [response.key.clone(), crlf]
        .into_iter()
        .find(|text| master.verify_base64(text, &response.signature))
        .ok_or(CentralError::BadSignature)?;
    let key = PublicKey::from_pem(&pem).map_err(|e| CentralError::Response(e.to_string()))?;
    let sha256 = Sha256::digest(key_to_string(&pem).as_bytes())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    Ok(TokenKey {
        key,
        pem,
        sha256,
        response: body.to_owned(),
    })
}

/// Loads a cached response only after bounding its size and rechecking its master signature.
pub fn load_cached_token_key(path: &Path, master_pem: &str) -> Option<TokenKey> {
    let mut body = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_TOKEN_KEY_CACHE_BYTES + 1)
        .read_to_string(&mut body)
        .ok()?;
    if body.len() as u64 > MAX_TOKEN_KEY_CACHE_BYTES {
        return None;
    }
    let master = PublicKey::from_pem(master_pem).ok()?;
    parse_public_key_response(&body, &master).ok()
}

/// `ECDSA.KeyToString`: the key re-encoded the way BouncyCastle's `PemWriter` writes it
/// (base64 in 64-character lines, CRLF line endings, trailing CRLF).
pub fn key_to_string(pem: &str) -> String {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    let mut out = String::from("-----BEGIN PUBLIC KEY-----\r\n");
    for chunk in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ascii"));
        out.push_str("\r\n");
    }
    out.push_str("-----END PUBLIC KEY-----\r\n");
    out
}

/// Downloads and verifies the token key from `config.server` (blocking).
pub fn fetch_token_key(config: &CentralConfig, master_pem: &str) -> Result<TokenKey, CentralError> {
    let master = PublicKey::from_pem(master_pem).map_err(|_| CentralError::MasterKey)?;
    parse_public_key_response(&http_get(&config.public_key_url())?, &master)
}

/// Picks a central server like the game (random entry of `servers.php`, `api` if the list is
/// unavailable) and downloads the token key from it.
pub fn select_and_fetch_token_key(
    config: &mut CentralConfig,
    master_pem: &str,
) -> Result<TokenKey, CentralError> {
    config.server = select_server(fetch_server_list(config).ok().unwrap_or_default());
    fetch_token_key(config, master_pem)
}

/// Refreshes discovery and keeps the last usable server list for a discovery outage. The
/// cached names still resolve only in the configured domain, and every key is verified.
pub fn select_and_fetch_cached_token_key(
    config: &mut CentralConfig,
    master_pem: &str,
    cache: &Path,
) -> Result<TokenKey, CentralError> {
    let list = cached_server_list(fetch_server_list(config), cache);
    config.server = select_server(list);
    fetch_token_key(config, master_pem)
}

fn select_server(list: Vec<String>) -> String {
    use rand::seq::IteratorRandom;
    list.into_iter()
        .choose(&mut rand::thread_rng())
        .unwrap_or_else(|| "api".into())
}

fn cached_server_list(fresh: Result<Vec<String>, CentralError>, cache: &Path) -> Vec<String> {
    if let Ok(list) = fresh
        && list.join(";").len() <= MAX_SERVER_LIST_BYTES
    {
        // A single key-refresh worker owns the cache. A failed write leaves discovery usable.
        if let Some(parent) = cache.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let temporary = cache.with_extension("tmp");
        if std::fs::write(&temporary, list.join(";")).is_ok() {
            let _ = std::fs::rename(temporary, cache);
        }
        return list;
    }
    let mut buffer = String::new();
    if std::fs::File::open(cache).is_ok_and(|file| {
        file.take(MAX_SERVER_LIST_BYTES as u64 + 1)
            .read_to_string(&mut buffer)
            .is_ok()
    }) && buffer.len() <= MAX_SERVER_LIST_BYTES
    {
        parse_server_list(&buffer)
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sl_crypto::SigningKey;

    #[test]
    fn cached_key_is_bounded_and_always_reverified() {
        use base64::Engine;
        let master = SigningKey::generate();
        let other = SigningKey::generate();
        let token_key = SigningKey::generate();
        let pem = token_key.public_key_pem();
        let signature = base64::engine::general_purpose::STANDARD.encode(master.sign(&pem));
        let body = serde_json::json!({"key": pem, "signature": signature}).to_string();
        let dir =
            std::env::temp_dir().join(format!("slrusted-key-cache-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("key.json");
        assert!(load_cached_token_key(&path, &master.public_key_pem()).is_none());
        std::fs::write(&path, &body).unwrap();
        assert!(load_cached_token_key(&path, &master.public_key_pem()).is_some());
        assert!(load_cached_token_key(&path, &other.public_key_pem()).is_none());
        std::fs::write(&path, b"{corrupt").unwrap();
        assert!(load_cached_token_key(&path, &master.public_key_pem()).is_none());
        std::fs::write(&path, vec![b' '; MAX_TOKEN_KEY_CACHE_BYTES as usize + 1]).unwrap();
        assert!(load_cached_token_key(&path, &master.public_key_pem()).is_none());
        std::fs::write(&path, &body).unwrap();
        assert!(load_cached_token_key(&path, &master.public_key_pem()).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn discovery_uses_only_valid_cached_names_after_a_failed_refresh() {
        let dir =
            std::env::temp_dir().join(format!("slrusted-discovery-{}", rand::random::<u64>()));
        let cache = dir.join("CentralServers");
        let unavailable = || Err(CentralError::Http("test discovery unavailable".into()));
        assert_eq!(
            select_server(cached_server_list(unavailable(), &cache)),
            "api"
        );
        let fresh = vec!["LOCAL1".to_owned()];
        assert_eq!(cached_server_list(Ok(fresh.clone()), &cache), fresh);
        assert_eq!(cached_server_list(unavailable(), &cache), fresh);
        let updated = vec!["LOCAL2".to_owned()];
        assert_eq!(cached_server_list(Ok(updated.clone()), &cache), updated);
        assert_eq!(cached_server_list(unavailable(), &cache), updated);
        std::fs::write(&cache, format!("in.valid;VALID;{}", "a".repeat(64))).unwrap();
        assert_eq!(
            select_server(cached_server_list(unavailable(), &cache)),
            "VALID"
        );
        std::fs::write(&cache, "a".repeat(MAX_SERVER_LIST_BYTES + 1)).unwrap();
        assert!(cached_server_list(unavailable(), &cache).is_empty());
        std::fs::remove_file(cache).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn server_list() {
        assert_eq!(
            parse_server_list("SBG1;GRA2;bad name;"),
            vec!["SBG1", "GRA2"]
        );
    }

    #[test]
    fn lf_copies_of_the_signed_crlf_key_are_accepted() {
        use base64::Engine;
        let master = SigningKey::generate();
        let crlf = SigningKey::generate()
            .public_key_pem()
            .replace('\n', "\r\n");
        let sig = base64::engine::general_purpose::STANDARD.encode(master.sign(&crlf));
        let lf = crlf.replace("\r\n", "\n");
        let body = serde_json::json!({ "key": lf, "signature": sig }).to_string();
        assert_eq!(
            parse_public_key_response(&body, &master.public_key())
                .unwrap()
                .pem,
            crlf
        );
    }

    #[test]
    fn urls() {
        let c = CentralConfig::default();
        assert_eq!(
            c.public_key_url(),
            "https://api.scpslgame.com/v5/publickey.php?major=15"
        );
    }

    #[test]
    fn response_must_be_signed_by_the_master_key() {
        use base64::Engine;
        let master = SigningKey::generate();
        let token_key = SigningKey::generate();
        let pem = token_key.public_key_pem();
        let sig = base64::engine::general_purpose::STANDARD.encode(master.sign(&pem));
        let body = serde_json::json!({ "key": pem, "signature": sig }).to_string();
        let parsed = parse_public_key_response(&body, &master.public_key()).unwrap();
        assert_eq!(parsed.pem, pem);
        assert_eq!(parsed.sha256.len(), 64);
        let other = SigningKey::generate();
        assert!(matches!(
            parse_public_key_response(&body, &other.public_key()),
            Err(CentralError::BadSignature)
        ));
    }
}
