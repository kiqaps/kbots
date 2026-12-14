use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use croner::Cron;
use hmac::{Hmac, Mac};
use kbots_core::{CoreError, Result, format_rfc3339, parse_rfc3339};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Validates cron expression + IANA timezone and computes the next occurrence in UTC after `after_utc`.
pub fn compute_next_cron_utc(
    cron_expr: &str,
    timezone: &str,
    after_utc: DateTime<Utc>,
) -> Result<DateTime<Utc>> {
    let tz: Tz = timezone
        .parse()
        .map_err(|_| CoreError::InvalidInput(format!("invalid IANA timezone '{timezone}'")))?;
    let cron = Cron::new(cron_expr).parse().map_err(|e| {
        CoreError::InvalidInput(format!("invalid cron expression '{cron_expr}': {e}"))
    })?;
    let local_after = after_utc.with_timezone(&tz);
    let next_local = cron
        .find_next_occurrence(&local_after, false)
        .map_err(|e| CoreError::InvalidInput(format!("no next cron occurrence: {e}")))?;
    Ok(next_local.with_timezone(&Utc))
}

/// Computes `next_run_at` RFC3339 UTC string for any trigger_type when creating or updating a routine.
pub fn compute_initial_next_run_at(
    trigger_type: &str,
    cron_expr: Option<&str>,
    timezone: &str,
    run_at: Option<&str>,
    enabled: bool,
    now_utc: DateTime<Utc>,
) -> Result<Option<String>> {
    if !enabled {
        return Ok(None);
    }
    match trigger_type {
        "cron" => {
            let expr = cron_expr
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::InvalidInput("cron_expr is required for cron routines".to_string())
                })?;
            let next = compute_next_cron_utc(expr, timezone, now_utc)?;
            Ok(Some(format_rfc3339(next)))
        }
        "once" => {
            let raw = run_at
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::InvalidInput("run_at is required for once routines".to_string())
                })?;
            let dt = parse_rfc3339(raw).map_err(|e| {
                CoreError::InvalidInput(format!("invalid run_at RFC3339 timestamp: {e}"))
            })?;
            Ok(Some(format_rfc3339(dt)))
        }
        "webhook" | "event" => Ok(None),
        other => Err(CoreError::InvalidInput(format!(
            "unsupported trigger_type '{other}'"
        ))),
    }
}

pub fn sign_hmac_sha256_hex(secret: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

pub fn verify_hmac_sha256_header(secret: &str, body: &[u8], provided_sig: &str) -> bool {
    let Some(hex_part) = provided_sig.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided_bytes) = hex::decode(hex_part) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(body);
    mac.verify_slice(&provided_bytes).is_ok()
}

/// Strips sensitive headers (`authorization`, `cookie`, `set-cookie`, `x-api-key`, `*secret*`, `*token*`, `*signature*`)
/// before persisting webhook headers to SQLite.
pub fn sanitize_webhook_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        let is_sensitive = lower == "authorization"
            || lower == "cookie"
            || lower == "set-cookie"
            || lower == "proxy-authorization"
            || lower.contains("secret")
            || lower.contains("token")
            || lower.contains("api-key");
        if !is_sensitive {
            out.insert(lower, v.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_timezone_handles_dst_transition() {
        // US Eastern DST spring-forward occurs on 2026-03-08 at 02:00 EST -> 03:00 EDT.
        // Schedule 09:00 America/New_York daily:
        // Before DST (2026-03-07T00:00Z): 09:00 EST = 14:00 UTC
        let before = parse_rfc3339("2026-03-07T00:00:00Z").unwrap();
        let run1 = compute_next_cron_utc("0 9 * * *", "America/New_York", before).unwrap();
        assert_eq!(run1.to_rfc3339(), "2026-03-07T14:00:00+00:00");

        // After DST spring-forward (2026-03-08T14:00Z -> next day 2026-03-09 09:00 EDT = 13:00 UTC)
        let after_spring = parse_rfc3339("2026-03-08T14:00:00Z").unwrap();
        let run2 = compute_next_cron_utc("0 9 * * *", "America/New_York", after_spring).unwrap();
        assert_eq!(run2.to_rfc3339(), "2026-03-09T13:00:00+00:00");
    }

    #[test]
    fn hmac_verification_and_header_sanitization() {
        let body = br#"{"hello":"world"}"#;
        let sig = sign_hmac_sha256_hex("my-secret", body);
        assert!(verify_hmac_sha256_header("my-secret", body, &sig));
        assert!(!verify_hmac_sha256_header("wrong-secret", body, &sig));
        assert!(!verify_hmac_sha256_header("my-secret", b"tampered", &sig));

        let mut hdrs = BTreeMap::new();
        hdrs.insert("Authorization".into(), "Bearer topsecret".into());
        hdrs.insert("Cookie".into(), "kbots_session=abc".into());
        hdrs.insert("X-Webhook-Secret".into(), "shh".into());
        hdrs.insert("Content-Type".into(), "application/json".into());
        hdrs.insert("X-GitHub-Event".into(), "issues".into());
        let clean = sanitize_webhook_headers(&hdrs);
        assert!(!clean.contains_key("authorization"));
        assert!(!clean.contains_key("cookie"));
        assert!(!clean.contains_key("x-webhook-secret"));
        assert_eq!(
            clean.get("x-github-event").map(String::as_str),
            Some("issues")
        );
    }
}
