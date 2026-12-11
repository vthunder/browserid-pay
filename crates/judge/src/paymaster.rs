//! The adjudicator's two dealings with a paymaster: setting its own account
//! up to be paid there, and telling the paymaster to look at an agreement it
//! has ruled on. Neither carries a ruling: the paymaster reads that from the
//! record.

use crate::App;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

/// Tell the paymaster with record identity `identity` to look at agreement
/// `id`. Its origin comes from its own listing on the record, never from a
/// caller. The call needs no sign-in and is safe to repeat.
pub async fn tell_to_look(app: &App, identity: &str, id: &str) -> Result<()> {
    let origin = crate::record::paymaster_origin(app.reader.as_ref(), identity)
        .await?
        .with_context(|| format!("no listing on the record for paymaster {identity}"))?;
    let resp = app.http.post(format!("{origin}/api/agreements/{id}/look")).send().await?;
    let status = resp.status();
    if !status.is_success() {
        bail!("paymaster {origin} answered {status}: {}", resp.text().await.unwrap_or_default());
    }
    Ok(())
}

/// Set this adjudicator's account up to be paid at one paymaster: sign in
/// as itself, ask for a setup link, and post the setup form with
/// `payout=on`.
pub async fn set_up(app: &App, origin: &str) -> Result<()> {
    let origin = origin.trim_end_matches('/');
    let presentation = app.actor.sign_in(origin).await?;
    let resp = app.http.post(format!("{origin}/api/accounts/setup")).json(&json!({ "presentation": presentation })).send().await?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("accounts/setup answered {status}: {body}");
    }
    let v: Value = serde_json::from_str(&body).context("accounts/setup: not JSON")?;
    let url = v["setup_url"].as_str().context("accounts/setup: no setup_url")?;
    // The link is followed only when it is the paymaster's own setup page.
    if !url.starts_with(&format!("{origin}/setup?")) {
        bail!("setup_url {url} is not under {origin}/setup");
    }
    let resp = app
        .http
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body("payout=on")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("the setup form answered {}: {}", resp.status(), resp.text().await.unwrap_or_default());
    }
    Ok(())
}

/// Set up at every paymaster in `JUDGE_PAYMASTERS` that is not done yet.
/// One that cannot be reached is logged and left for the next try.
pub async fn set_up_everywhere(app: &App) {
    if app.actor.me().await.is_none() {
        return;
    }
    for origin in &app.cfg.paymasters {
        if app.set_up_at.lock().unwrap().contains(origin) {
            continue;
        }
        match set_up(app, origin).await {
            Ok(()) => {
                tracing::info!(%origin, "account set up to be paid at the paymaster");
                app.set_up_at.lock().unwrap().insert(origin.clone());
            }
            Err(e) => tracing::warn!(%origin, "paymaster setup (will retry): {e:#}"),
        }
    }
}
