//! Cryptographic primitives shared by authentication, per-user cookies and
//! TOTP/recovery-code storage.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use jsonwebtoken::{
    decode, encode, Algorithm as JwtAlgorithm, DecodingKey, EncodingKey, Header, Validation,
};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{ROLE_ADMIN, ROLE_USER};

const ARGON_MEMORY_KIB: u32 = 64 * 1024;
const ARGON_ITERATIONS: u32 = 3;
const ARGON_PARALLELISM: u32 = 4;
const ARGON_SALT_LEN: usize = 16;
const ARGON_KEY_LEN: usize = 32;

pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    OsRng.fill_bytes(&mut buf);
    buf
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(sha256_bytes(data))
}

pub fn token_hash(raw: &str) -> String {
    sha256_hex(raw.as_bytes())
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn user_cookie_key(jwt_secret: &str) -> [u8; 32] {
    let mut data = b"manga-reader/user-cookie/v1\0".to_vec();
    data.extend_from_slice(jwt_secret.as_bytes());
    sha256_bytes(&data)
}

pub fn totp_key(jwt_secret: &str) -> [u8; 32] {
    let mut data = b"manga-reader/totp/v1\0".to_vec();
    data.extend_from_slice(jwt_secret.as_bytes());
    sha256_bytes(&data)
}

pub fn seal(key: &[u8; 32], plain: &[u8]) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| format!("aes init: {e}"))?;
    let nonce_bytes = random_bytes(12);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plain)
        .map_err(|e| format!("aes encrypt: {e}"))?;
    let mut sealed = Vec::with_capacity(12 + ciphertext.len());
    sealed.extend_from_slice(&nonce_bytes);
    sealed.extend_from_slice(&ciphertext);
    Ok(STANDARD_NO_PAD.encode(sealed))
}

pub fn open(key: &[u8; 32], encoded: &str) -> Result<Vec<u8>, String> {
    let raw = STANDARD_NO_PAD
        .decode(encoded)
        .map_err(|e| format!("base64 decode: {e}"))?;
    if raw.len() < 12 {
        return Err("sealed value is truncated".to_string());
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| format!("aes init: {e}"))?;
    let nonce = Nonce::from_slice(&raw[..12]);
    cipher
        .decrypt(nonce, &raw[12..])
        .map_err(|e| format!("aes decrypt: {e}"))
}

pub fn generate_secret_hex() -> String {
    hex::encode(random_bytes(32))
}

pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = random_bytes(ARGON_SALT_LEN);
    let mut key = vec![0u8; ARGON_KEY_LEN];
    let params = Params::new(
        ARGON_MEMORY_KIB,
        ARGON_ITERATIONS,
        ARGON_PARALLELISM,
        Some(ARGON_KEY_LEN),
    )
    .map_err(|e| format!("argon2 params: {e}"))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &salt, &mut key)
        .map_err(|e| format!("argon2 hash: {e}"))?;
    Ok(format!(
        "$argon2id$v={}$m={},t={},p={}${}${}",
        Version::V0x13 as u32,
        ARGON_MEMORY_KIB,
        ARGON_ITERATIONS,
        ARGON_PARALLELISM,
        STANDARD_NO_PAD.encode(&salt),
        STANDARD_NO_PAD.encode(&key)
    ))
}

struct ArgonParams {
    memory: u32,
    iterations: u32,
    parallelism: u32,
}

fn parse_argon2id(encoded: &str) -> Option<(ArgonParams, Vec<u8>, Vec<u8>)> {
    let parts: Vec<&str> = encoded.split('$').collect();
    if parts.len() != 6 || parts[1] != "argon2id" {
        return None;
    }
    let version = parts[2].strip_prefix("v=")?.parse::<u32>().ok()?;
    if version != Version::V0x13 as u32 {
        return None;
    }
    let mut memory = 0u32;
    let mut iterations = 0u32;
    let mut parallelism = 0u32;
    for field in parts[3].split(',') {
        let (key, value) = field.split_once('=')?;
        let n: u64 = value.parse().ok()?;
        if n > u32::MAX as u64 {
            return None;
        }
        match key {
            "m" => memory = n as u32,
            "t" => iterations = n as u32,
            "p" => {
                if n == 0 || n > 255 {
                    return None;
                }
                parallelism = n as u32;
            }
            _ => return None,
        }
    }
    if memory == 0 || memory > 1024 * 1024 || iterations == 0 || iterations > 32 || parallelism == 0
    {
        return None;
    }
    let salt = STANDARD_NO_PAD.decode(parts[4]).ok()?;
    let hash = STANDARD_NO_PAD.decode(parts[5]).ok()?;
    if salt.len() < 8 || hash.is_empty() || hash.len() > 128 {
        return None;
    }
    Some((
        ArgonParams {
            memory,
            iterations,
            parallelism,
        },
        salt,
        hash,
    ))
}

pub fn verify_password(encoded: &str, password: &str) -> bool {
    let Some((params, salt, want)) = parse_argon2id(encoded) else {
        return false;
    };
    let Ok(p) = Params::new(
        params.memory,
        params.iterations,
        params.parallelism,
        Some(want.len()),
    ) else {
        return false;
    };
    let mut got = vec![0u8; want.len()];
    if Argon2::new(Algorithm::Argon2id, Version::V0x13, p)
        .hash_password_into(password.as_bytes(), &salt, &mut got)
        .is_err()
    {
        return false;
    }
    constant_time_eq(&got, &want)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwtClaims {
    pub sub: String,
    pub user_id: String,
    pub username: String,
    pub role: String,
    pub ver: i64,
    pub iss: String,
    pub iat: i64,
    pub exp: i64,
    #[serde(default)]
    pub nbf: Option<i64>,
    #[serde(default)]
    pub jti: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedClaims {
    pub user_id: Uuid,
    pub username: String,
    pub role: String,
    pub token_version: i64,
}

#[derive(Clone)]
pub struct TokenManager {
    secret: Vec<u8>,
    issuer: String,
    ttl_secs: i64,
}

impl TokenManager {
    pub fn new(secret: &str, issuer: &str, ttl: std::time::Duration) -> Self {
        TokenManager {
            secret: secret.as_bytes().to_vec(),
            issuer: issuer.to_string(),
            ttl_secs: ttl.as_secs() as i64,
        }
    }

    pub fn issue(
        &self,
        user_id: Uuid,
        username: &str,
        role: &str,
        token_version: i64,
    ) -> Result<(String, DateTime<Utc>), String> {
        let now = Utc::now();
        let expires = now + chrono::Duration::seconds(self.ttl_secs);
        let claims = JwtClaims {
            sub: user_id.to_string(),
            user_id: user_id.to_string(),
            username: username.to_string(),
            role: role.to_string(),
            ver: token_version,
            iss: self.issuer.clone(),
            iat: now.timestamp(),
            exp: expires.timestamp(),
            nbf: Some(now.timestamp()),
            jti: Some(random_jti()),
        };
        let token = encode(
            &Header::new(JwtAlgorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
        .map_err(|e| format!("sign token: {e}"))?;
        Ok((token, expires))
    }

    pub fn parse(&self, raw: &str) -> Option<ParsedClaims> {
        if raw.is_empty() {
            return None;
        }
        let mut validation = Validation::new(JwtAlgorithm::HS256);
        validation.leeway = 0;
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.validate_aud = false;
        let mut required = HashSet::new();
        required.insert("exp".to_string());
        required.insert("iss".to_string());
        required.insert("sub".to_string());
        required.insert("iat".to_string());
        validation.required_spec_claims = required;
        validation.set_issuer(&[self.issuer.as_str()]);
        let data =
            decode::<JwtClaims>(raw, &DecodingKey::from_secret(&self.secret), &validation).ok()?;
        let claims = data.claims;
        if claims.sub.is_empty() || claims.username.is_empty() {
            return None;
        }
        let user_id = Uuid::parse_str(&claims.user_id).ok()?;
        if user_id.is_nil() {
            return None;
        }
        let subject = Uuid::parse_str(&claims.sub).ok()?;
        if subject != user_id {
            return None;
        }
        if !matches!(claims.role.as_str(), ROLE_ADMIN | ROLE_USER) {
            return None;
        }
        if claims.ver < 0 {
            return None;
        }
        if claims.exp <= claims.iat {
            return None;
        }
        let now = Utc::now().timestamp();
        if claims.iat > now + 1 {
            return None;
        }
        Some(ParsedClaims {
            user_id,
            username: claims.username,
            role: claims.role,
            token_version: claims.ver,
        })
    }

    pub fn ttl_secs(&self) -> i64 {
        self.ttl_secs
    }
}

fn random_jti() -> String {
    Uuid::new_v4().to_string()
}

pub fn recovery_hmac_key(jwt_secret: &str) -> [u8; 32] {
    let mut data = b"manga-reader/totp-recovery/v1\0".to_vec();
    data.extend_from_slice(jwt_secret.as_bytes());
    sha256_bytes(&data)
}

pub fn normalize_recovery_code(code: &str) -> String {
    code.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn recovery_code_hash(jwt_secret: &str, code: &str) -> String {
    let key = recovery_hmac_key(jwt_secret);
    let normalized = normalize_recovery_code(code);
    hex::encode(hmac_sha256(&key, normalized.as_bytes()))
}

fn base32_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &byte in data {
        buffer = (buffer << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 0x1f) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

pub fn generate_recovery_codes(jwt_secret: &str) -> (Vec<String>, Vec<String>) {
    let mut plain = Vec::with_capacity(10);
    let mut hashes = Vec::with_capacity(10);
    for _ in 0..10 {
        let raw = base32_encode(&random_bytes(10));
        let mut groups = Vec::new();
        for chunk in raw.as_bytes().chunks(4) {
            groups.push(std::str::from_utf8(chunk).unwrap_or(""));
        }
        let code = groups.join("-");
        hashes.push(recovery_code_hash(jwt_secret, &code));
        plain.push(code);
    }
    (plain, hashes)
}

pub fn generate_sync_key() -> (String, String, String) {
    let raw = URL_SAFE_NO_PAD.encode(random_bytes(32));
    let plaintext = format!("mrk_{raw}");
    let hash = token_hash(&plaintext);
    let prefix = plaintext.chars().take(12).collect::<String>();
    (plaintext, hash, prefix)
}

pub fn unix_secs_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn new_refresh_token() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes(32))
}
