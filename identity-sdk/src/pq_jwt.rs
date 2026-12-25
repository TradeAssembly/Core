// Copyright (c) 2026 OptionLab LLC. All rights reserved.

//! RFC 9964 (`ML-DSA-65` / `kty: "AKP"`) JOSE/JWS signing, JWKS, and
//! verification for TradeAssembly Hub access grants and post-quantum OIDC ID
//! tokens.

use aws_lc_rs::signature::{
    KeyPair, PqdsaKeyPair, UnparsedPublicKey, ML_DSA_65, ML_DSA_65_SIGNING,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

pub const ML_DSA_65_ALG: &str = "ML-DSA-65";
pub const AKP_KEY_TYPE: &str = "AKP";
pub const HUB_GRANT_TOKEN_TYP: &str = "at+jwt";
pub const ML_DSA_65_PUBLIC_KEY_BYTES: usize = 1_952;
pub const ML_DSA_65_SIGNATURE_BYTES: usize = 3_309;
pub const ML_DSA_65_SEED_BYTES: usize = 32;

pub const MAX_COMPACT_JWS_BYTES: usize = 16_384;
pub const MAX_JWS_HEADER_BYTES: usize = 1_024;
pub const MAX_JWS_PAYLOAD_BYTES: usize = 4_096;
pub const DEFAULT_MAX_GRANT_TTL_SECONDS: i64 = 900;
pub const MAX_GRANT_TTL_SECONDS: i64 = 3_600;
pub const MAX_CLOCK_SKEW_SECONDS: i64 = 60;
const MAX_KEY_ID_BYTES: usize = 128;
const MAX_JTI_BYTES: usize = 128;
const MAX_IDENTIFIER_BYTES: usize = 256;
const MAX_PERMISSION_BYTES: usize = 128;
const MAX_PERMISSIONS_COUNT: usize = 64;

#[derive(Debug, Error, Eq, PartialEq)]
pub enum PqJwtError {
    #[error("RFC 9964 AKP key material or identifier is invalid")]
    InvalidKey,
    #[error("RFC 9964 JWKS document is invalid")]
    InvalidJwks,
    #[error("duplicate key identifier in JWKS or keyring")]
    DuplicateKeyId,
    #[error("key has been revoked")]
    RevokedKey,
    #[error("compact JWS shape or size is invalid")]
    MalformedToken,
    #[error("protected JWS header is invalid or uses unsupported parameters")]
    InvalidHeader,
    #[error("unsupported or mismatched JWS algorithm")]
    UnsupportedAlgorithm,
    #[error("signing key identifier is unknown")]
    UnknownKeyId,
    #[error("ML-DSA-65 signature verification failed")]
    InvalidSignature,
    #[error("JWT payload claims are invalid or outside policy bounds")]
    InvalidClaims,
    #[error("token has expired")]
    Expired,
    #[error("token is not yet valid")]
    NotYetValid,
    #[error("token issuer mismatch")]
    IssuerMismatch,
    #[error("token audience mismatch")]
    AudienceMismatch,
    #[error("token has been revoked")]
    RevokedToken,
    #[error("ML-DSA-65 signing operation failed")]
    SigningFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AkpPublicJwk {
    pub kid: String,
    pub public_key_bytes: Vec<u8>,
}

impl AkpPublicJwk {
    pub fn from_raw(kid: impl Into<String>, public_key: &[u8]) -> Result<Self, PqJwtError> {
        let kid = kid.into();
        if !valid_key_id(&kid) || public_key.len() != ML_DSA_65_PUBLIC_KEY_BYTES {
            return Err(PqJwtError::InvalidKey);
        }
        Ok(Self {
            kid,
            public_key_bytes: public_key.to_vec(),
        })
    }

    pub fn from_jwk_value(value: &Value) -> Result<Self, PqJwtError> {
        let obj = value.as_object().ok_or(PqJwtError::InvalidKey)?;
        if obj.contains_key("priv") || obj.contains_key("d") {
            return Err(PqJwtError::InvalidKey);
        }
        let kty = obj
            .get("kty")
            .and_then(Value::as_str)
            .ok_or(PqJwtError::InvalidKey)?;
        if kty != AKP_KEY_TYPE {
            return Err(PqJwtError::InvalidKey);
        }
        let alg = obj
            .get("alg")
            .and_then(Value::as_str)
            .ok_or(PqJwtError::InvalidKey)?;
        if alg != ML_DSA_65_ALG {
            return Err(PqJwtError::UnsupportedAlgorithm);
        }
        if let Some(key_use) = obj.get("use") {
            if key_use.as_str() != Some("sig") {
                return Err(PqJwtError::InvalidKey);
            }
        }
        if let Some(key_ops) = obj.get("key_ops") {
            let ops = key_ops.as_array().ok_or(PqJwtError::InvalidKey)?;
            let mut has_verify = false;
            for op in ops {
                match op.as_str() {
                    Some("verify") => has_verify = true,
                    Some("sign") | None => return Err(PqJwtError::InvalidKey),
                    Some(_) => {}
                }
            }
            if !has_verify {
                return Err(PqJwtError::InvalidKey);
            }
        }
        let kid = obj
            .get("kid")
            .and_then(Value::as_str)
            .ok_or(PqJwtError::InvalidKey)?;
        if !valid_key_id(kid) {
            return Err(PqJwtError::InvalidKey);
        }
        let pub_b64 = obj
            .get("pub")
            .and_then(Value::as_str)
            .ok_or(PqJwtError::InvalidKey)?;
        let public_key = URL_SAFE_NO_PAD
            .decode(pub_b64)
            .map_err(|_| PqJwtError::InvalidKey)?;
        Self::from_raw(kid, &public_key)
    }

    pub fn to_jwk_value(&self) -> Value {
        json!({
            "kty": AKP_KEY_TYPE,
            "alg": ML_DSA_65_ALG,
            "use": "sig",
            "kid": self.kid,
            "pub": URL_SAFE_NO_PAD.encode(&self.public_key_bytes),
        })
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AkpJwkSet {
    keys: BTreeMap<String, AkpPublicJwk>,
}

impl AkpJwkSet {
    pub fn from_jwks_value(value: &Value) -> Result<Self, PqJwtError> {
        let entries = value
            .as_object()
            .and_then(|obj| obj.get("keys"))
            .and_then(Value::as_array)
            .ok_or(PqJwtError::InvalidJwks)?;
        let mut keys = BTreeMap::new();
        for entry in entries {
            let obj = entry.as_object().ok_or(PqJwtError::InvalidJwks)?;
            if obj.contains_key("priv") || obj.contains_key("d") {
                return Err(PqJwtError::InvalidKey);
            }
            let kty = obj
                .get("kty")
                .and_then(Value::as_str)
                .ok_or(PqJwtError::InvalidJwks)?;
            // Mixed JWKS documents may contain classical keys (e.g., RSA for WorkOS)
            // or non-ML-DSA-65 / non-signing AKP entries. Skip those cleanly while
            // failing closed on key leakage or malformed ML-DSA-65 entries.
            if kty != AKP_KEY_TYPE {
                continue;
            }
            let alg = obj
                .get("alg")
                .and_then(Value::as_str)
                .ok_or(PqJwtError::InvalidKey)?;
            if alg != ML_DSA_65_ALG {
                continue;
            }
            if let Some(key_use) = obj.get("use") {
                let use_str = key_use.as_str().ok_or(PqJwtError::InvalidKey)?;
                if use_str != "sig" {
                    continue;
                }
            }
            let jwk = AkpPublicJwk::from_jwk_value(entry)?;
            if keys.insert(jwk.kid.clone(), jwk).is_some() {
                return Err(PqJwtError::DuplicateKeyId);
            }
        }
        Ok(Self { keys })
    }

    pub fn get(&self, kid: &str) -> Option<&AkpPublicJwk> {
        self.keys.get(kid)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn to_jwks_value(&self) -> Value {
        let entries: Vec<Value> = self.keys.values().map(AkpPublicJwk::to_jwk_value).collect();
        json!({ "keys": entries })
    }
}

pub struct MlDsa65TokenSigner {
    kid: String,
    key_pair: PqdsaKeyPair,
}

impl MlDsa65TokenSigner {
    pub fn generate(kid: impl Into<String>) -> Result<Self, PqJwtError> {
        let kid = kid.into();
        if !valid_key_id(&kid) {
            return Err(PqJwtError::InvalidKey);
        }
        let key_pair =
            PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).map_err(|_| PqJwtError::InvalidKey)?;
        Ok(Self { kid, key_pair })
    }

    pub fn from_seed(kid: impl Into<String>, seed: &[u8]) -> Result<Self, PqJwtError> {
        let kid = kid.into();
        if !valid_key_id(&kid) || seed.len() != ML_DSA_65_SEED_BYTES {
            return Err(PqJwtError::InvalidKey);
        }
        let key_pair = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed)
            .map_err(|_| PqJwtError::InvalidKey)?;
        Ok(Self { kid, key_pair })
    }

    pub fn from_pkcs8(kid: impl Into<String>, pkcs8: &[u8]) -> Result<Self, PqJwtError> {
        let kid = kid.into();
        if !valid_key_id(&kid) {
            return Err(PqJwtError::InvalidKey);
        }
        let key_pair = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, pkcs8)
            .map_err(|_| PqJwtError::InvalidKey)?;
        Ok(Self { kid, key_pair })
    }

    pub fn kid(&self) -> &str {
        &self.kid
    }

    pub fn public_jwk(&self) -> Result<AkpPublicJwk, PqJwtError> {
        AkpPublicJwk::from_raw(self.kid.clone(), self.key_pair.public_key().as_ref())
    }

    pub fn sign_compact_jws<T: Serialize>(
        &self,
        typ: &str,
        claims: &T,
    ) -> Result<String, PqJwtError> {
        if !valid_typ(typ) {
            return Err(PqJwtError::InvalidHeader);
        }
        let header = json!({
            "alg": ML_DSA_65_ALG,
            "typ": typ,
            "kid": self.kid,
        });
        let header_bytes = serde_json::to_vec(&header).map_err(|_| PqJwtError::InvalidHeader)?;
        if header_bytes.len() > MAX_JWS_HEADER_BYTES {
            return Err(PqJwtError::InvalidHeader);
        }
        let payload_bytes = serde_json::to_vec(claims).map_err(|_| PqJwtError::InvalidClaims)?;
        if payload_bytes.len() > MAX_JWS_PAYLOAD_BYTES {
            return Err(PqJwtError::InvalidClaims);
        }

        let header_b64 = URL_SAFE_NO_PAD.encode(&header_bytes);
        let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);
        let signing_input = format!("{header_b64}.{payload_b64}");

        let mut signature = vec![0u8; ML_DSA_65_SIGNING.signature_len()];
        let sig_len = self
            .key_pair
            .sign(signing_input.as_bytes(), &mut signature)
            .map_err(|_| PqJwtError::SigningFailed)?;
        if sig_len != ML_DSA_65_SIGNATURE_BYTES {
            return Err(PqJwtError::SigningFailed);
        }
        let sig_b64 = URL_SAFE_NO_PAD.encode(&signature[..sig_len]);
        let token = format!("{signing_input}.{sig_b64}");
        if token.len() > MAX_COMPACT_JWS_BYTES {
            return Err(PqJwtError::MalformedToken);
        }
        Ok(token)
    }
}

pub struct MlDsa65Keyring {
    active_kid: String,
    active_signer: MlDsa65TokenSigner,
    verification_keys: BTreeMap<String, AkpPublicJwk>,
    revoked_kids: BTreeSet<String>,
    revoked_jtis: BTreeMap<String, i64>,
}

impl MlDsa65Keyring {
    pub fn new(active_signer: MlDsa65TokenSigner) -> Result<Self, PqJwtError> {
        let public = active_signer.public_jwk()?;
        let active_kid = active_signer.kid().to_string();
        let mut verification_keys = BTreeMap::new();
        verification_keys.insert(active_kid.clone(), public);
        Ok(Self {
            active_kid,
            active_signer,
            verification_keys,
            revoked_kids: BTreeSet::new(),
            revoked_jtis: BTreeMap::new(),
        })
    }

    pub fn active_signer(&self) -> &MlDsa65TokenSigner {
        &self.active_signer
    }

    pub fn active_kid(&self) -> &str {
        &self.active_kid
    }

    pub fn revoked_kids(&self) -> &BTreeSet<String> {
        &self.revoked_kids
    }

    pub fn revoked_jtis(&self) -> BTreeSet<String> {
        self.revoked_jtis.keys().cloned().collect()
    }

    /// Rotates the active signing key while keeping previously published public
    /// keys in the JWKS so in-flight short-lived tokens remain verifiable until
    /// `retire_key` or `revoke_key` is called.
    pub fn rotate(&mut self, next_signer: MlDsa65TokenSigner) -> Result<(), PqJwtError> {
        let next_kid = next_signer.kid().to_string();
        if self.revoked_kids.contains(&next_kid) {
            return Err(PqJwtError::RevokedKey);
        }
        if self.verification_keys.contains_key(&next_kid) {
            return Err(PqJwtError::DuplicateKeyId);
        }
        let next_public = next_signer.public_jwk()?;
        self.verification_keys.insert(next_kid.clone(), next_public);
        self.active_kid = next_kid;
        self.active_signer = next_signer;
        Ok(())
    }

    /// Drops an inactive key from the published JWKS after the rollout window.
    pub fn retire_key(&mut self, kid: &str) -> Result<(), PqJwtError> {
        if kid == self.active_kid {
            return Err(PqJwtError::InvalidKey);
        }
        if self.verification_keys.remove(kid).is_none() {
            return Err(PqJwtError::UnknownKeyId);
        }
        Ok(())
    }

    /// Permanently revokes an inactive key and records its `kid` in `revoked_kids`.
    pub fn revoke_key(&mut self, kid: &str) -> Result<(), PqJwtError> {
        if kid == self.active_kid {
            return Err(PqJwtError::InvalidKey);
        }
        self.verification_keys.remove(kid);
        self.revoked_kids.insert(kid.to_string());
        Ok(())
    }

    pub fn revoke_jti(
        &mut self,
        jti: impl Into<String>,
        expires_at: i64,
    ) -> Result<(), PqJwtError> {
        let jti = jti.into();
        if !valid_jti(&jti) {
            return Err(PqJwtError::InvalidClaims);
        }
        let entry = self.revoked_jtis.entry(jti).or_insert(expires_at);
        if expires_at > *entry {
            *entry = expires_at;
        }
        Ok(())
    }

    pub fn purge_expired_revocations(&mut self, now_unix: i64) {
        self.revoked_jtis
            .retain(|_, expires_at| *expires_at > now_unix.saturating_sub(MAX_CLOCK_SKEW_SECONDS));
    }

    pub fn is_jti_revoked(&self, jti: &str) -> bool {
        self.revoked_jtis.contains_key(jti)
    }

    pub fn is_kid_revoked(&self, kid: &str) -> bool {
        self.revoked_kids.contains(kid)
    }

    pub fn jwk_set(&self) -> AkpJwkSet {
        AkpJwkSet {
            keys: self.verification_keys.clone(),
        }
    }

    pub fn jwks_value(&self) -> Value {
        self.jwk_set().to_jwks_value()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HubAccessGrantClaims {
    pub iss: String,
    pub sub: String,
    pub aud: String,
    pub client_id: String,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    pub jti: String,
    pub iat: i64,
    pub nbf: i64,
    pub exp: i64,
}

impl HubAccessGrantClaims {
    pub fn validate(&self, policy: &GrantVerificationPolicy<'_>) -> Result<(), PqJwtError> {
        if self.iss != policy.expected_issuer {
            return Err(PqJwtError::IssuerMismatch);
        }
        if self.aud != policy.expected_audience {
            return Err(PqJwtError::AudienceMismatch);
        }
        if !valid_identifier(&self.sub) || !valid_identifier(&self.client_id) {
            return Err(PqJwtError::InvalidClaims);
        }
        if self
            .org_id
            .as_deref()
            .is_some_and(|org| !valid_identifier(org))
        {
            return Err(PqJwtError::InvalidClaims);
        }
        if !valid_jti(&self.jti) {
            return Err(PqJwtError::InvalidClaims);
        }
        if self.permissions.len() > MAX_PERMISSIONS_COUNT
            || self.permissions.iter().any(|perm| !valid_permission(perm))
        {
            return Err(PqJwtError::InvalidClaims);
        }
        if policy.revoked_jtis.contains(&self.jti) {
            return Err(PqJwtError::RevokedToken);
        }
        let max_ttl = policy.max_ttl_seconds.clamp(1, MAX_GRANT_TTL_SECONDS);
        validate_timestamps(
            Some(self.iat),
            Some(self.nbf),
            self.exp,
            policy.now_unix,
            Some(max_ttl),
        )
    }
}

pub struct GrantVerificationPolicy<'a> {
    pub expected_issuer: &'a str,
    pub expected_audience: &'a str,
    pub now_unix: i64,
    pub max_ttl_seconds: i64,
    pub revoked_kids: &'a BTreeSet<String>,
    pub revoked_jtis: &'a BTreeSet<String>,
}

#[derive(Deserialize)]
struct ProtectedHeader {
    alg: String,
    #[serde(default)]
    typ: Option<String>,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    crit: Option<Value>,
    #[serde(default)]
    jwk: Option<Value>,
    #[serde(default)]
    jku: Option<Value>,
    #[serde(default)]
    x5u: Option<Value>,
    #[serde(default)]
    x5c: Option<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

pub fn peek_jws_alg(token: &str) -> Result<String, PqJwtError> {
    let (header_b64, _, _) = split_compact_jws(token)?;
    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| PqJwtError::InvalidHeader)?;
    if header_bytes.len() > MAX_JWS_HEADER_BYTES {
        return Err(PqJwtError::InvalidHeader);
    }
    let header: ProtectedHeader =
        serde_json::from_slice(&header_bytes).map_err(|_| PqJwtError::InvalidHeader)?;
    if header.alg.trim().is_empty() {
        return Err(PqJwtError::InvalidHeader);
    }
    Ok(header.alg)
}

pub fn verify_ml_dsa_65_jws_payload(
    token: &str,
    jwks: &AkpJwkSet,
    expected_typ: Option<&str>,
    revoked_kids: &BTreeSet<String>,
) -> Result<(String, Value), PqJwtError> {
    let (header_b64, payload_b64, sig_b64) = split_compact_jws(token)?;
    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| PqJwtError::InvalidHeader)?;
    if header_bytes.len() > MAX_JWS_HEADER_BYTES {
        return Err(PqJwtError::InvalidHeader);
    }
    let header: ProtectedHeader =
        serde_json::from_slice(&header_bytes).map_err(|_| PqJwtError::InvalidHeader)?;
    if header.alg != ML_DSA_65_ALG {
        return Err(PqJwtError::UnsupportedAlgorithm);
    }
    if header.crit.is_some()
        || header.jwk.is_some()
        || header.jku.is_some()
        || header.x5u.is_some()
        || header.x5c.is_some()
        || !header.extra.is_empty()
    {
        return Err(PqJwtError::InvalidHeader);
    }
    if let Some(expected_typ) = expected_typ {
        if header.typ.as_deref() != Some(expected_typ) {
            return Err(PqJwtError::InvalidHeader);
        }
    } else if let Some(actual_typ) = header.typ.as_deref() {
        if !actual_typ.eq_ignore_ascii_case("JWT") {
            return Err(PqJwtError::InvalidHeader);
        }
    }

    let kid = header.kid.ok_or(PqJwtError::InvalidHeader)?;
    if !valid_key_id(&kid) {
        return Err(PqJwtError::InvalidHeader);
    }
    if revoked_kids.contains(&kid) {
        return Err(PqJwtError::RevokedKey);
    }
    let jwk = jwks.get(&kid).ok_or(PqJwtError::UnknownKeyId)?;

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| PqJwtError::InvalidSignature)?;
    if sig_bytes.len() != ML_DSA_65_SIGNATURE_BYTES {
        return Err(PqJwtError::InvalidSignature);
    }
    let signing_input = &token[..header_b64.len() + 1 + payload_b64.len()];
    UnparsedPublicKey::new(&ML_DSA_65, &jwk.public_key_bytes)
        .verify(signing_input.as_bytes(), &sig_bytes)
        .map_err(|_| PqJwtError::InvalidSignature)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| PqJwtError::InvalidClaims)?;
    if payload_bytes.len() > MAX_JWS_PAYLOAD_BYTES {
        return Err(PqJwtError::InvalidClaims);
    }
    let payload: Value =
        serde_json::from_slice(&payload_bytes).map_err(|_| PqJwtError::InvalidClaims)?;
    Ok((kid, payload))
}

pub fn verify_hub_grant_token(
    token: &str,
    jwks: &AkpJwkSet,
    policy: &GrantVerificationPolicy<'_>,
) -> Result<(String, HubAccessGrantClaims), PqJwtError> {
    let (kid, payload) =
        verify_ml_dsa_65_jws_payload(token, jwks, Some(HUB_GRANT_TOKEN_TYP), policy.revoked_kids)?;
    let claims: HubAccessGrantClaims =
        serde_json::from_value(payload).map_err(|_| PqJwtError::InvalidClaims)?;
    claims.validate(policy)?;
    Ok((kid, claims))
}

pub(crate) fn validate_timestamps(
    iat: Option<i64>,
    nbf: Option<i64>,
    exp: i64,
    now_unix: i64,
    max_ttl_seconds: Option<i64>,
) -> Result<(), PqJwtError> {
    if exp <= now_unix.saturating_sub(MAX_CLOCK_SKEW_SECONDS) {
        return Err(PqJwtError::Expired);
    }
    if let Some(iat) = iat {
        if iat > now_unix.saturating_add(MAX_CLOCK_SKEW_SECONDS) {
            return Err(PqJwtError::NotYetValid);
        }
        if exp <= iat {
            return Err(PqJwtError::InvalidClaims);
        }
        if let Some(max_ttl) = max_ttl_seconds {
            if exp.saturating_sub(iat) > max_ttl {
                return Err(PqJwtError::InvalidClaims);
            }
        }
    }
    if let Some(nbf) = nbf {
        if nbf > now_unix.saturating_add(MAX_CLOCK_SKEW_SECONDS) {
            return Err(PqJwtError::NotYetValid);
        }
        if nbf > exp {
            return Err(PqJwtError::InvalidClaims);
        }
    }
    Ok(())
}

fn split_compact_jws(token: &str) -> Result<(&str, &str, &str), PqJwtError> {
    if token.is_empty()
        || token.len() > MAX_COMPACT_JWS_BYTES
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(PqJwtError::MalformedToken);
    }
    let mut parts = token.split('.');
    let header = parts.next().ok_or(PqJwtError::MalformedToken)?;
    let payload = parts.next().ok_or(PqJwtError::MalformedToken)?;
    let signature = parts.next().ok_or(PqJwtError::MalformedToken)?;
    if parts.next().is_some() || header.is_empty() || payload.is_empty() || signature.is_empty() {
        return Err(PqJwtError::MalformedToken);
    }
    Ok((header, payload, signature))
}

fn valid_key_id(kid: &str) -> bool {
    !kid.is_empty()
        && kid.len() <= MAX_KEY_ID_BYTES
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn valid_jti(jti: &str) -> bool {
    !jti.is_empty()
        && jti.len() <= MAX_JTI_BYTES
        && jti
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDENTIFIER_BYTES
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'@' | b'|')
        })
}

fn valid_permission(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PERMISSION_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn valid_typ(typ: &str) -> bool {
    !typ.is_empty()
        && typ.len() <= 32
        && typ
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'/' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_claims(now: i64) -> HubAccessGrantClaims {
        HubAccessGrantClaims {
            iss: "https://id.tradeassembly.org".into(),
            sub: "user_123".into(),
            aud: "tradeassembly-studio".into(),
            client_id: "client_studio".into(),
            org_id: Some("org_456".into()),
            permissions: vec!["hub:identity:read".into(), "hub:entitlements:read".into()],
            jti: "jti-0001".into(),
            iat: now,
            nbf: now,
            exp: now + 300,
        }
    }

    #[test]
    fn rfc9964_akp_jwk_and_compact_jws_roundtrip_enforces_exact_sizes() {
        let now = 1_800_000_000;
        let signer = MlDsa65TokenSigner::from_seed("hub-pq-2026-01", &[7u8; 32]).unwrap();
        let signer_repeat = MlDsa65TokenSigner::from_seed("hub-pq-2026-01", &[7u8; 32]).unwrap();
        assert_eq!(
            signer.public_jwk().unwrap(),
            signer_repeat.public_jwk().unwrap()
        );
        assert_eq!(
            signer.public_jwk().unwrap().public_key_bytes.len(),
            ML_DSA_65_PUBLIC_KEY_BYTES
        );

        let jwk_json = signer.public_jwk().unwrap().to_jwk_value();
        assert_eq!(jwk_json["kty"], "AKP");
        assert_eq!(jwk_json["alg"], "ML-DSA-65");
        assert_eq!(jwk_json["use"], "sig");
        assert!(jwk_json.get("priv").is_none());

        let keyring = MlDsa65Keyring::new(signer).unwrap();
        let claims = sample_claims(now);
        let token = keyring
            .active_signer()
            .sign_compact_jws(HUB_GRANT_TOKEN_TYP, &claims)
            .unwrap();
        assert!(
            token.len() > 4_400 && token.len() < 8_192,
            "expected ~4.7-5.5 KB compact JWS, got {} bytes",
            token.len()
        );

        let parsed_jwks = AkpJwkSet::from_jwks_value(&keyring.jwks_value()).unwrap();
        let empty_set = BTreeSet::new();
        let policy = GrantVerificationPolicy {
            expected_issuer: "https://id.tradeassembly.org",
            expected_audience: "tradeassembly-studio",
            now_unix: now + 10,
            max_ttl_seconds: DEFAULT_MAX_GRANT_TTL_SECONDS,
            revoked_kids: &empty_set,
            revoked_jtis: &empty_set,
        };
        let (verified_kid, verified) =
            verify_hub_grant_token(&token, &parsed_jwks, &policy).unwrap();
        assert_eq!(verified_kid, "hub-pq-2026-01");
        assert_eq!(verified, claims);
    }

    #[test]
    fn pkcs8_rotation_retirement_and_revocation_are_enforced() {
        let now = 1_800_000_000;
        let first_kp = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap();
        let pkcs8 = first_kp.to_pkcs8v1().unwrap();
        let first = MlDsa65TokenSigner::from_pkcs8("hub-k1", pkcs8.as_ref()).unwrap();
        let mut keyring = MlDsa65Keyring::new(first).unwrap();

        let token_k1 = keyring
            .active_signer()
            .sign_compact_jws(HUB_GRANT_TOKEN_TYP, &sample_claims(now))
            .unwrap();

        let second = MlDsa65TokenSigner::from_seed("hub-k2", &[9u8; 32]).unwrap();
        keyring.rotate(second).unwrap();
        let mut claims_k2 = sample_claims(now);
        claims_k2.jti = "jti-0002".into();
        let token_k2 = keyring
            .active_signer()
            .sign_compact_jws(HUB_GRANT_TOKEN_TYP, &claims_k2)
            .unwrap();

        let jwks = keyring.jwk_set();
        let empty = BTreeSet::new();
        let policy = GrantVerificationPolicy {
            expected_issuer: "https://id.tradeassembly.org",
            expected_audience: "tradeassembly-studio",
            now_unix: now,
            max_ttl_seconds: DEFAULT_MAX_GRANT_TTL_SECONDS,
            revoked_kids: &empty,
            revoked_jtis: &empty,
        };
        assert!(verify_hub_grant_token(&token_k1, &jwks, &policy).is_ok());
        assert!(verify_hub_grant_token(&token_k2, &jwks, &policy).is_ok());

        // Revoking a specific jti blocks only that token; purging keeps active entries.
        keyring.revoke_jti("jti-0002", now + 300).unwrap();
        let revoked_jtis: BTreeSet<String> = keyring.revoked_jtis.keys().cloned().collect();
        let jti_policy = GrantVerificationPolicy {
            revoked_jtis: &revoked_jtis,
            ..policy
        };
        assert!(verify_hub_grant_token(&token_k1, &keyring.jwk_set(), &jti_policy).is_ok());
        assert_eq!(
            verify_hub_grant_token(&token_k2, &keyring.jwk_set(), &jti_policy),
            Err(PqJwtError::RevokedToken)
        );
        keyring.purge_expired_revocations(now + 100);
        assert!(keyring.is_jti_revoked("jti-0002"));
        keyring.purge_expired_revocations(now + 400);
        assert!(!keyring.is_jti_revoked("jti-0002"));

        // Key retirement removes public key; key revocation blocks reuse and verification.
        assert_eq!(keyring.retire_key("hub-k2"), Err(PqJwtError::InvalidKey));
        keyring.retire_key("hub-k1").unwrap();
        assert_eq!(
            verify_hub_grant_token(&token_k1, &keyring.jwk_set(), &policy),
            Err(PqJwtError::UnknownKeyId)
        );
        keyring.revoke_key("hub-k1").unwrap();
        let policy_with_revoked_kid = GrantVerificationPolicy {
            revoked_kids: &keyring.revoked_kids,
            ..policy
        };
        assert_eq!(
            verify_hub_grant_token(&token_k1, &keyring.jwk_set(), &policy_with_revoked_kid),
            Err(PqJwtError::RevokedKey)
        );
        assert_eq!(
            keyring.rotate(MlDsa65TokenSigner::from_seed("hub-k1", &[3u8; 32]).unwrap()),
            Err(PqJwtError::RevokedKey)
        );
    }

    #[test]
    fn malformed_headers_tampering_alg_confusion_and_policy_violations_fail_closed() {
        let now = 1_800_000_000;
        let signer = MlDsa65TokenSigner::from_seed("hub-k1", &[5u8; 32]).unwrap();
        let jwks = AkpJwkSet {
            keys: BTreeMap::from([("hub-k1".into(), signer.public_jwk().unwrap())]),
        };

        // Public JWK must reject private parameters, wrong kty/alg, and wrong byte length.
        let mut with_priv = signer.public_jwk().unwrap().to_jwk_value();
        with_priv["priv"] = json!(URL_SAFE_NO_PAD.encode([1u8; 32]));
        assert_eq!(
            AkpPublicJwk::from_jwk_value(&with_priv),
            Err(PqJwtError::InvalidKey)
        );

        let mut wrong_len = signer.public_jwk().unwrap().to_jwk_value();
        wrong_len["pub"] = json!(URL_SAFE_NO_PAD.encode([1u8; 100]));
        assert_eq!(
            AkpPublicJwk::from_jwk_value(&wrong_len),
            Err(PqJwtError::InvalidKey)
        );

        // Mixed JWKS skips RSA keys cleanly, rejects duplicate AKP kids.
        let mixed = json!({
            "keys": [
                { "kty": "RSA", "alg": "RS256", "kid": "rsa-1", "n": "AQAB", "e": "AQAB" },
                signer.public_jwk().unwrap().to_jwk_value(),
            ]
        });
        assert_eq!(AkpJwkSet::from_jwks_value(&mixed).unwrap().keys.len(), 1);
        let dup = json!({
            "keys": [
                signer.public_jwk().unwrap().to_jwk_value(),
                signer.public_jwk().unwrap().to_jwk_value(),
            ]
        });
        assert_eq!(
            AkpJwkSet::from_jwks_value(&dup),
            Err(PqJwtError::DuplicateKeyId)
        );

        let claims = sample_claims(now);
        let token = signer
            .sign_compact_jws(HUB_GRANT_TOKEN_TYP, &claims)
            .unwrap();
        let empty = BTreeSet::new();
        let policy = GrantVerificationPolicy {
            expected_issuer: "https://id.tradeassembly.org",
            expected_audience: "tradeassembly-studio",
            now_unix: now,
            max_ttl_seconds: DEFAULT_MAX_GRANT_TTL_SECONDS,
            revoked_kids: &empty,
            revoked_jtis: &empty,
        };

        // Tampered payload fails signature verification.
        let parts: Vec<&str> = token.split('.').collect();
        let mut tampered_claims = claims.clone();
        tampered_claims.sub = "attacker".into();
        let tampered_payload =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&tampered_claims).unwrap());
        let tampered = format!("{}.{tampered_payload}.{}", parts[0], parts[2]);
        assert_eq!(
            verify_hub_grant_token(&tampered, &jwks, &policy),
            Err(PqJwtError::InvalidSignature)
        );

        // Alg substitution / critical / embedded jwk headers are rejected.
        for bad_hdr in [
            json!({"alg": "RS256", "typ": "at+jwt", "kid": "hub-k1"}),
            json!({"alg": "none", "typ": "at+jwt", "kid": "hub-k1"}),
            json!({"alg": "ML-DSA-44", "typ": "at+jwt", "kid": "hub-k1"}),
            json!({"alg": "ML-DSA-87", "typ": "at+jwt", "kid": "hub-k1"}),
            json!({"alg": "ML-DSA-65", "typ": "JWT", "kid": "hub-k1"}),
            json!({"alg": "ML-DSA-65", "typ": "at+jwt", "kid": "hub-k1", "jwk": signer.public_jwk().unwrap().to_jwk_value()}),
            json!({"alg": "ML-DSA-65", "typ": "at+jwt", "kid": "hub-k1", "crit": ["exp"]}),
        ] {
            let forged_hdr = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&bad_hdr).unwrap());
            let forged = format!("{forged_hdr}.{}.{}", parts[1], parts[2]);
            assert!(verify_hub_grant_token(&forged, &jwks, &policy).is_err());
        }

        // Overlong TTL (> max_ttl_seconds), expired, future nbf, wrong iss/aud all fail.
        let mut long_lived = sample_claims(now);
        long_lived.exp = now + 901;
        let long_token = signer
            .sign_compact_jws(HUB_GRANT_TOKEN_TYP, &long_lived)
            .unwrap();
        assert_eq!(
            verify_hub_grant_token(&long_token, &jwks, &policy),
            Err(PqJwtError::InvalidClaims)
        );

        let expired_policy = GrantVerificationPolicy {
            now_unix: now + 300 + MAX_CLOCK_SKEW_SECONDS + 1,
            ..policy
        };
        assert_eq!(
            verify_hub_grant_token(&token, &jwks, &expired_policy),
            Err(PqJwtError::Expired)
        );

        let future_policy = GrantVerificationPolicy {
            now_unix: now - MAX_CLOCK_SKEW_SECONDS - 1,
            ..policy
        };
        assert_eq!(
            verify_hub_grant_token(&token, &jwks, &future_policy),
            Err(PqJwtError::NotYetValid)
        );

        let wrong_aud = GrantVerificationPolicy {
            expected_audience: "tradeassembly-core",
            ..policy
        };
        assert_eq!(
            verify_hub_grant_token(&token, &jwks, &wrong_aud),
            Err(PqJwtError::AudienceMismatch)
        );

        let wrong_iss = GrantVerificationPolicy {
            expected_issuer: "https://evil.example",
            ..policy
        };
        assert_eq!(
            verify_hub_grant_token(&token, &jwks, &wrong_iss),
            Err(PqJwtError::IssuerMismatch)
        );

        let oversized = "a".repeat(MAX_COMPACT_JWS_BYTES + 1);
        assert_eq!(
            verify_hub_grant_token(&oversized, &jwks, &policy),
            Err(PqJwtError::MalformedToken)
        );

        // Mixed JWKS ignores non-ML-DSA-65 AKP / enc keys and rejects key_ops: ["sign"].
        let mixed_jwks = json!({
            "keys": [
                { "kty": "RSA", "alg": "RS256", "kid": "rsa-1", "n": "aa", "e": "AQAB" },
                { "kty": "AKP", "alg": "ML-DSA-44", "kid": "pq-44", "pub": "aa" },
                { "kty": "AKP", "alg": "ML-DSA-65", "use": "enc", "kid": "pq-enc", "pub": "aa" },
                signer.public_jwk().unwrap().to_jwk_value()
            ]
        });
        let parsed_mixed = AkpJwkSet::from_jwks_value(&mixed_jwks).unwrap();
        assert!(parsed_mixed.get("hub-k1").is_some());
        assert!(parsed_mixed.get("pq-44").is_none());

        let mut bad_ops = signer.public_jwk().unwrap().to_jwk_value();
        bad_ops["key_ops"] = json!(["sign"]);
        assert_eq!(
            AkpPublicJwk::from_jwk_value(&bad_ops),
            Err(PqJwtError::InvalidKey)
        );

        let mut auth0_claims = sample_claims(now);
        auth0_claims.sub = "auth0|user_99".into();
        let auth0_token = signer
            .sign_compact_jws(HUB_GRANT_TOKEN_TYP, &auth0_claims)
            .unwrap();
        assert!(verify_hub_grant_token(&auth0_token, &jwks, &policy).is_ok());
    }
}
