//! Verify deliveries for a configured forge and wake its poller. The body is
//! authenticated as received, never interpreted as a job or admission decision.

use super::transport::HttpApp;
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, Method, Request, StatusCode},
};
use ring::hmac;
use std::{sync::PoisonError, time::Duration};
use subtle::ConstantTimeEq;
use wrq_core::ForgeConfig;

const MAX_BODY: usize = 1024 * 1024;

enum Proof {
    Signature([u8; 32]),
    Token,
}

impl Proof {
    fn parse(forge: &ForgeConfig, headers: &HeaderMap) -> Option<Self> {
        let signature = match forge {
            ForgeConfig::Github(_) => headers
                .get("x-hub-signature-256")?
                .to_str()
                .ok()?
                .strip_prefix("sha256=")?,
            ForgeConfig::Gitea(_) => headers.get("x-gitea-signature")?.to_str().ok()?,
            ForgeConfig::Forgejo(_) => headers.get("x-forgejo-signature")?.to_str().ok()?,
            ForgeConfig::Gitlab(_) => {
                return headers
                    .contains_key("x-gitlab-token")
                    .then_some(Self::Token)
            }
        };
        let bytes: &[u8; 64] = signature.as_bytes().try_into().ok()?;
        let mut digest = [0; 32];
        for (byte, pair) in digest.iter_mut().zip(bytes.as_chunks::<2>().0) {
            let digits = std::str::from_utf8(pair).ok()?;
            if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            *byte = u8::from_str_radix(digits, 16).ok()?;
        }
        Some(Self::Signature(digest))
    }

    fn valid(&self, secret: &[u8], headers: &HeaderMap, body: &[u8]) -> bool {
        match self {
            Self::Signature(tag) => {
                hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, secret), body, tag).is_ok()
            }
            Self::Token => headers
                .get("x-gitlab-token")
                .is_some_and(|token| bool::from(token.as_bytes().ct_eq(secret))),
        }
    }
}

fn proof(app: &HttpApp, name: &str, headers: &HeaderMap) -> Option<Proof> {
    if name.is_empty()
        || name.starts_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    let snapshot = app.context.host_snapshot.load();
    let snapshot = snapshot.as_ref()?;
    let forge = match &snapshot.pool {
        Some(pool) => pool
            .hosts
            .values()
            .find_map(|host| host.ledger.config().forges.get(name)),
        None => snapshot.ledger.config().forges.get(name),
    }?;
    Proof::parse(forge, headers)
}

pub(super) async fn receive(app: &HttpApp, name: &str, request: Request<Body>) -> StatusCode {
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    let Some(proof) = proof(app, name, request.headers()) else {
        return StatusCode::FORBIDDEN;
    };
    let Ok(_slot) = app.active_slots.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let (parts, body) = request.into_parts();
    let body = match tokio::time::timeout(Duration::from_secs(5), to_bytes(body, MAX_BODY)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE,
        Err(_) => return StatusCode::REQUEST_TIMEOUT,
    };
    let path = app.context.root.join("webhooks").join(name);
    let verified = tokio::task::spawn_blocking(move || {
        crate::forge_token::read(&path, "webhook")
            .is_ok_and(|key| proof.valid(key.as_bytes(), &parts.headers, &body))
    })
    .await;
    if !matches!(verified, Ok(true)) {
        return StatusCode::FORBIDDEN;
    }
    let mut pending = app
        .context
        .forge_wakes
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !pending.contains(name) {
        if app.context.wake.send(()).is_err() {
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        pending.insert(name.to_owned());
    }
    StatusCode::ACCEPTED
}
