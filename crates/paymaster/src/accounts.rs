//! Accounts: whether a person has chosen to pay from one and to be paid into
//! one, the one-time setup link where they choose, and the status a manager
//! shows in its settings.
//!
//! In this stage money is operator test credit, so the setup page only
//! records the two choices. Later it is where a payment method and payout
//! details are added.

use crate::db::{self, Db};
use crate::grant::{caller, refuse, Caller, Refusal, COMMIT_SCOPE, SETUP_SCOPE};
use crate::verify::Verify;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// How long a setup link works.
pub const SETUP_TOKEN_SECS: i64 = 600;

pub fn schema(c: &Connection) -> anyhow::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS setup_tokens (
           token_hash TEXT PRIMARY KEY,
           account TEXT NOT NULL,
           expires_at INTEGER NOT NULL,
           used_at INTEGER
         );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    pub can_pay: bool,
    pub can_be_paid: bool,
}

/// An account's two choices; both off when there is no account yet.
pub fn flags(c: &Connection, account: &str) -> rusqlite::Result<Flags> {
    Ok(c.query_row("SELECT can_pay, can_be_paid FROM accounts WHERE identity=?1", params![account], |r| {
        Ok(Flags { can_pay: r.get(0)?, can_be_paid: r.get(1)? })
    })
    .optional()?
    .unwrap_or_default())
}

/// Set either choice (`None` leaves it as it is), creating the account on
/// first touch.
pub fn set_flags(c: &Connection, account: &str, currency: &str, can_pay: Option<bool>, can_be_paid: Option<bool>) -> rusqlite::Result<Flags> {
    c.execute(
        "INSERT OR IGNORE INTO accounts(identity, currency, balance_minor, created_at) VALUES(?1, ?2, 0, ?3)",
        params![account, currency, db::now()],
    )?;
    if let Some(v) = can_pay {
        c.execute("UPDATE accounts SET can_pay=?2 WHERE identity=?1", params![account, v])?;
    }
    if let Some(v) = can_be_paid {
        c.execute("UPDATE accounts SET can_be_paid=?2 WHERE identity=?1", params![account, v])?;
    }
    flags(c, account)
}

/// Only the hash of a setup token is kept.
fn token_hash(token: &str) -> String {
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, Sha256::digest(token.as_bytes()))
}

/// A new one-time setup token for `account`, valid for [`SETUP_TOKEN_SECS`].
pub fn issue_setup_token(c: &Connection, account: &str, now: i64) -> rusqlite::Result<String> {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    let token = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, b);
    // Old links are of no use to anyone.
    c.execute("DELETE FROM setup_tokens WHERE expires_at < ?1", params![now - 86_400])?;
    c.execute(
        "INSERT INTO setup_tokens(token_hash, account, expires_at) VALUES(?1, ?2, ?3)",
        params![token_hash(&token), account, now + SETUP_TOKEN_SECS],
    )?;
    Ok(token)
}

/// The account a setup token is for, while it is unused and has not expired.
pub fn setup_token_account(c: &Connection, token: &str, now: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT account FROM setup_tokens WHERE token_hash=?1 AND used_at IS NULL AND expires_at >= ?2",
        params![token_hash(token), now],
        |r| r.get(0),
    )
    .optional()
}

/// Use a setup token: turn on what was ticked on the account it is for, and
/// spend the token. `None` when the token is unknown, expired or already
/// used. A choice that was not ticked is left as it was (turning one off is
/// the operator's `/admin/account`).
pub fn use_setup_token(c: &mut Connection, token: &str, now: i64, currency: &str, pay: bool, payout: bool) -> anyhow::Result<Option<(String, Flags)>> {
    let tx = c.transaction()?;
    let Some(account) = setup_token_account(&tx, token, now)? else { return Ok(None) };
    // Spent here, inside the transaction, so two posts of one link cannot
    // both succeed.
    let spent = tx.execute("UPDATE setup_tokens SET used_at=?2 WHERE token_hash=?1 AND used_at IS NULL", params![token_hash(token), now])?;
    if spent != 1 {
        return Ok(None);
    }
    let f = set_flags(&tx, &account, currency, pay.then_some(true), payout.then_some(true))?;
    tx.commit()?;
    Ok(Some((account, f)))
}

/// The presentation's refusal: it did not verify (401) or it verified but
/// does not let the caller do this (403).
async fn verified(verify: &Verify, presentation: &str) -> Result<Caller, Refusal> {
    caller(verify, presentation).await.map_err(|e| refuse("verification_failed", e))
}

fn internal(e: impl std::fmt::Display) -> Refusal {
    refuse("internal", e.to_string())
}

/// `POST /api/accounts/setup`: a one-time link to the account's setup page.
/// For a manager holding the person's `pay:setup`, or the account signed in
/// as itself.
pub async fn setup(verify: &Verify, db: &Db, origin: &str, presentation: &str) -> Result<Value, Refusal> {
    let c = verified(verify, presentation).await?;
    if !c.has(SETUP_SCOPE) && !c.is_itself() {
        return Err(refuse("no_grant", "needs pay:setup from the account, or the account signed in as itself"));
    }
    let token = db.with(|conn| Ok(issue_setup_token(conn, &c.account, db::now())?)).map_err(internal)?;
    Ok(json!({ "setup_url": format!("{}/setup?t={token}", origin.trim_end_matches('/')), "expires_in": SETUP_TOKEN_SECS }))
}

/// `POST /api/accounts/status`: the account's two choices and, when the
/// presentation carries `pay:commit`, that ceiling and how much of it this
/// manager has used in the current window.
pub async fn status(verify: &Verify, db: &Db, reader: &dyn chain::ChainReader, presentation: &str) -> Result<Value, Refusal> {
    let c = verified(verify, presentation).await?;
    if !c.has(SETUP_SCOPE) && !c.has(COMMIT_SCOPE) && !c.is_itself() {
        return Err(refuse("no_grant", "needs pay:setup or pay:commit from the account, or the account signed in as itself"));
    }
    let ceiling = c.ceiling().map_err(|e| refuse("no_grant", e))?;
    // The ceiling's windows run on the record's clock.
    let now = match &ceiling {
        Some(_) => reader.now().await.map_err(|e| refuse("record_unavailable", format!("record time: {e}")))?,
        None => 0,
    };
    db.with(|conn| {
        let f = flags(conn, &c.account)?;
        let ceiling = match &ceiling {
            Some(cap) => {
                let (used, resets_at) = crate::agreements::ceiling_window(conn, &c.account, &c.actor, cap.period, now)?;
                json!({ "amount": crate::pay::fmt_minor(cap.cap_minor), "currency": cap.currency, "window": cap.window, "used": crate::pay::fmt_minor(used), "resets_at": resets_at })
            }
            None => Value::Null,
        };
        Ok(json!({ "can_pay": f.can_pay, "can_be_paid": f.can_be_paid, "ceiling": ceiling }))
    })
    .map_err(internal)
}

/// The setup page. It records two choices and nothing else in this stage.
pub fn setup_page(token: &str, account: &str, f: Flags) -> String {
    let tick = |on: bool| if on { " checked" } else { "" };
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Set up payments</title>
<style>
body {{ font: 15px/1.5 system-ui, sans-serif; margin: 0; padding: 20px; color: #1c1c1c; background: #fff; }}
main {{ max-width: 30em; margin: 0 auto; }}
h1 {{ font-size: 18px; margin: 0 0 4px; }}
.who {{ color: #555; margin: 0 0 14px; }}
label {{ display: block; margin: 10px 0; }}
.note {{ color: #555; font-size: 13px; margin: 14px 0; }}
button {{ font: inherit; padding: 7px 16px; }}
</style></head><body><main>
<h1>Set up payments</h1>
<p class="who">Account: <b>{account}</b></p>
<form method="post" action="/setup?t={token}">
<label><input type="checkbox" name="pay"{pay}> Pay from this account</label>
<label><input type="checkbox" name="payout"{payout}> Be paid into this account</label>
<p class="note">Money here is test credit added by the operator, so there is no card or bank
to connect yet. This page only records the two choices above. To turn one off later, ask the operator.</p>
<button type="submit">Save</button>
</form>
</main></body></html>"#,
        account = escape(account),
        token = escape(token),
        pay = tick(f.can_pay),
        payout = tick(f.can_be_paid),
    )
}

/// What the person sees after saving.
pub fn setup_done_page(account: &str, f: Flags) -> String {
    let yn = |on: bool| if on { "yes" } else { "no" };
    message_page(
        "Saved",
        &format!(
            "Account <b>{}</b>. Pay from this account: <b>{}</b>. Be paid into this account: <b>{}</b>. You can close this page.",
            escape(account),
            yn(f.can_pay),
            yn(f.can_be_paid)
        ),
    )
}

/// What a spent, expired or unknown link shows.
pub fn setup_gone_page() -> String {
    message_page("This link no longer works", "A setup link works once, for ten minutes. Ask for a new one where you started.")
}

fn message_page(title: &str, body_html: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<style>body {{ font: 15px/1.5 system-ui, sans-serif; margin: 0; padding: 20px; color: #1c1c1c; background: #fff; }} main {{ max-width: 30em; margin: 0 auto; }} h1 {{ font-size: 18px; }}</style>
</head><body><main><h1>{title}</h1><p>{body_html}</p></main></body></html>"#
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agreements::tests::{commit_scope, presentation, setup as fixture, MANAGER, ORIGIN};
    use browserid_core::device::ScopeEntry;

    fn token_of(v: &Value) -> String {
        let url = v["setup_url"].as_str().unwrap();
        assert!(url.starts_with(&format!("{ORIGIN}/setup?t=")), "{url}");
        url.split_once("?t=").unwrap().1.to_string()
    }

    #[tokio::test]
    async fn a_setup_link_is_for_one_account_and_works_once() {
        let s = fixture();
        // Carol has no account yet. Her manager holds pay:setup from her.
        let grant = presentation(&s.issuer, "carol@z.test", MANAGER, vec![ScopeEntry::Bare(SETUP_SCOPE.into())], 20);
        let v = setup(&s.verify, &s.db, ORIGIN, &grant).await.unwrap();
        assert_eq!(v["expires_in"], 600);
        let token = token_of(&v);
        let now = db::now();
        assert_eq!(s.db.with(|c| Ok(setup_token_account(c, &token, now)?)).unwrap().as_deref(), Some("carol@z.test"));
        assert_eq!(s.db.with(|c| Ok(flags(c, "carol@z.test")?)).unwrap(), Flags::default(), "looking at the page changes nothing");

        // Posting the form records what was ticked and spends the link.
        let (account, f) = s.db.with(|c| use_setup_token(c, &token, now, "USD", true, false)).unwrap().expect("first use");
        assert_eq!(account, "carol@z.test");
        assert_eq!(f, Flags { can_pay: true, can_be_paid: false });
        assert!(s.db.with(|c| use_setup_token(c, &token, now, "USD", true, true)).unwrap().is_none(), "a link works once");
        assert!(s.db.with(|c| Ok(setup_token_account(c, &token, now)?)).unwrap().is_none());
        assert_eq!(s.db.with(|c| Ok(flags(c, "carol@z.test")?)).unwrap(), Flags { can_pay: true, can_be_paid: false }, "the second post changed nothing");

        // A second link adds the other choice and leaves the first as it was.
        let token = token_of(&setup(&s.verify, &s.db, ORIGIN, &grant).await.unwrap());
        let (_, f) = s.db.with(|c| use_setup_token(c, &token, now, "USD", false, true)).unwrap().unwrap();
        assert_eq!(f, Flags { can_pay: true, can_be_paid: true });

        // A link is no good after ten minutes, and a made-up one never was.
        let token = token_of(&setup(&s.verify, &s.db, ORIGIN, &grant).await.unwrap());
        assert!(s.db.with(|c| use_setup_token(c, &token, now + SETUP_TOKEN_SECS + 1, "USD", true, true)).unwrap().is_none());
        assert!(s.db.with(|c| use_setup_token(c, &token, now + SETUP_TOKEN_SECS, "USD", true, true)).unwrap().is_some(), "still good at ten minutes exactly");
        assert!(s.db.with(|c| use_setup_token(c, "made-up", now, "USD", true, true)).unwrap().is_none());
    }

    #[tokio::test]
    async fn setup_is_for_the_accounts_manager_or_the_account_itself() {
        let s = fixture();
        // A service paid in its own name signs in as itself.
        let own = presentation(&s.issuer, "newjudge@dsp.test", "newjudge@dsp.test", vec![ScopeEntry::Bare("login".into())], 21);
        let token = token_of(&setup(&s.verify, &s.db, ORIGIN, &own).await.unwrap());
        let (account, f) = s.db.with(|c| use_setup_token(c, &token, db::now(), "USD", false, true)).unwrap().unwrap();
        assert_eq!((account.as_str(), f.can_be_paid), ("newjudge@dsp.test", true));

        // A grant that says nothing about setup is not enough, even with pay:commit.
        let commit_only = presentation(&s.issuer, "carol@z.test", MANAGER, vec![commit_scope("100.00", None)], 22);
        assert_eq!(setup(&s.verify, &s.db, ORIGIN, &commit_only).await.err().unwrap().error, "no_grant");
        // An agent signing in under a grant its person approved reaches its
        // OWN account, never the person's.
        let other = presentation(&s.issuer, "carol@z.test", "carol+agent@z.test", vec![ScopeEntry::Bare("login".into())], 23);
        let token = token_of(&setup(&s.verify, &s.db, ORIGIN, &other).await.unwrap());
        let (account, _) = s.db.with(|c| use_setup_token(c, &token, db::now(), "USD", false, true)).unwrap().unwrap();
        assert_eq!(account, "carol+agent@z.test");
        // A grant with neither a pay: scope nor login reaches nothing.
        let none = presentation(&s.issuer, "carol@z.test", "carol+agent@z.test", vec![ScopeEntry::Bare("other".into())], 29);
        assert_eq!(setup(&s.verify, &s.db, ORIGIN, &none).await.err().unwrap().error, "no_grant");
        assert_eq!(setup(&s.verify, &s.db, ORIGIN, "not~a~real~one").await.err().unwrap().error, "verification_failed");
    }

    #[tokio::test]
    async fn status_reports_the_choices_and_the_presented_ceiling() {
        let s = fixture();
        // With pay:setup only: the choices, no ceiling.
        let setup_only = presentation(&s.issuer, "alice@x.test", MANAGER, vec![ScopeEntry::Bare(SETUP_SCOPE.into())], 24);
        assert_eq!(status(&s.verify, &s.db, s.chain.as_ref(), &setup_only).await.unwrap(), json!({ "can_pay": true, "can_be_paid": false, "ceiling": null }));
        // With pay:commit: the ceiling as granted, and nothing used yet.
        let grant = presentation(&s.issuer, "alice@x.test", MANAGER, vec![commit_scope("100.00", Some("P30D"))], 25);
        assert_eq!(
            status(&s.verify, &s.db, s.chain.as_ref(), &grant).await.unwrap(),
            json!({ "can_pay": true, "can_be_paid": false, "ceiling": { "amount": "100.00", "currency": "USD", "window": "P30D", "used": "0.00", "resets_at": null } })
        );
        // Someone with no account yet has made neither choice.
        let nobody = presentation(&s.issuer, "nobody@z.test", MANAGER, vec![ScopeEntry::Bare(SETUP_SCOPE.into())], 26);
        assert_eq!(status(&s.verify, &s.db, s.chain.as_ref(), &nobody).await.unwrap(), json!({ "can_pay": false, "can_be_paid": false, "ceiling": null }));
        // The account itself may ask; an unrelated grant may not.
        let own = presentation(&s.issuer, "judge@dsp.test", "judge@dsp.test", vec![ScopeEntry::Bare("login".into())], 27);
        assert_eq!(status(&s.verify, &s.db, s.chain.as_ref(), &own).await.unwrap()["can_be_paid"], true);
        // An agent signing in sees its own (empty) account, not alice's.
        let other = presentation(&s.issuer, "alice@x.test", "alice+agent@x.test", vec![ScopeEntry::Bare("login".into())], 28);
        assert_eq!(status(&s.verify, &s.db, s.chain.as_ref(), &other).await.unwrap(), json!({ "can_pay": false, "can_be_paid": false, "ceiling": null }));
        let none = presentation(&s.issuer, "alice@x.test", "alice+agent@x.test", vec![ScopeEntry::Bare("other".into())], 30);
        assert_eq!(status(&s.verify, &s.db, s.chain.as_ref(), &none).await.err().unwrap().error, "no_grant");
    }

    #[test]
    fn the_setup_page_escapes_what_it_shows() {
        let page = setup_page("tok", "a<b>@x.test", Flags { can_pay: true, can_be_paid: false });
        assert!(page.contains("a&lt;b&gt;@x.test") && !page.contains("a<b>@x.test"));
        assert!(page.contains(r#"action="/setup?t=tok""#));
        assert!(page.contains(r#"name="pay" checked"#) && page.contains(r#"name="payout">"#));
        assert!(page.contains("test credit"));
    }
}
