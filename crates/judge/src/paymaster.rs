//! The adjudicator's one dealing with a paymaster: telling it to look at an
//! agreement it has ruled on. The call carries no ruling: the paymaster reads
//! that from the record. Nothing needs setting up to be paid: every account
//! can be paid (agreement-v2.md, "The grant").

use crate::App;
use anyhow::{bail, Context, Result};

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
