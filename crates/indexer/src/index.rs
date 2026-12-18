//! The reverse index. SQLite; rebuilt from chain reads on every poll (the
//! chain is small and the daemon's list reads are the source of truth).
//!
//! Identity matching is **exact string** (domain part lowercased): the
//! daemon exposes no subject→controller resolution, so `alice` and
//! `alice@x.test` stay distinct here. When the daemon resolves names this is
//! the one place to widen.

use crate::chain::{Obj, StateRoot};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Index(Arc<Mutex<Connection>>);

/// A reference a client can re-fetch from the daemon and verify itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reference {
    pub path: String,
    pub id: String,
    pub block: u64,
    pub object_hash: String,
}

impl From<&Obj> for Reference {
    fn from(o: &Obj) -> Self {
        Self { path: o.path.clone(), id: o.id.clone(), block: o.block, object_hash: o.object_hash.clone() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agreement {
    pub id: String,
    pub state: String,
    pub proposer: String,
    pub acceptor: String,
    pub payer: String,
    pub payee: String,
    /// The adjudicator the agreement currently names: the proposal's, or the
    /// one the paymaster's `adjudicator` entry replaced it with.
    pub adjudicator: String,
    /// The paymaster's record identity, as the proposal names it.
    pub paymaster: String,
    pub mode: String,
    /// The proposal's commitment over its private terms (commitment mode),
    /// so whoever is shown the terms can check them against the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commitment: Option<String>,
    /// A public proposal's terms, which are on the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms: Option<Value>,
    /// The proposal's offer expiry: a time (UNIX seconds), compared with the
    /// record's time.
    pub expires_at: Option<i64>,
    /// `*_block` is where each entry sits in the record's order, so a reader
    /// can sort and locate them. `*_time` is when the record included it (UNIX
    /// seconds; `None` if the record kept no time for it). Anything about how
    /// long or how late is worked out from the times, never from the blocks.
    pub proposal_block: u64,
    pub proposal_time: Option<i64>,
    pub acceptance_block: Option<u64>,
    pub acceptance_time: Option<i64>,
    pub committed_block: Option<u64>,
    pub committed_time: Option<i64>,
    pub opened_block: Option<u64>,
    pub opened_time: Option<i64>,
    /// When the response window closes: the `opened` entry's own time plus
    /// its `window_secs`. `None` when either is missing.
    pub respond_by: Option<i64>,
    pub ruling_block: Option<u64>,
    pub ruling_time: Option<i64>,
    pub settled_block: Option<u64>,
    pub settled_time: Option<i64>,
    /// The `settled` entry's outcome: `acknowledged`, `ruled` or `abandoned`.
    pub settled_outcome: Option<String>,
    /// The account behind each party: the grantor the record gives for the
    /// party's proposal / acceptance, or the party itself when it wrote in its
    /// own name. NOT a person and not sybil-proof — anyone can mint accounts;
    /// it only lets an indexer refuse to count an agreement an account made
    /// with itself.
    pub proposer_grantor: Option<String>,
    pub acceptor_grantor: Option<String>,
    /// The public part of the ruling when ruled: `v`, `id`, `outcome`,
    /// `considered` ([`public_ruling`]). Never its reasons or amounts.
    pub ruling: Option<Value>,
    /// A sealed ruling's `sealed.commitment`: the hash of the plaintext
    /// sealed to the parties and the paymaster. It reveals nothing (the
    /// plaintext carries a salt) and lets whoever a party shows the opened
    /// ruling check it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruling_commitment: Option<String>,
    pub evidence: Vec<Value>,
    pub references: Vec<Reference>,
    /// A `v: 2` agreement's fields (agreement-v2.md); absent on a v1 row.
    #[serde(flatten)]
    pub v2: Option<V2>,
}

/// What a `v: 2` row adds: paid at completion, timed by the deal's clock.
/// Deadlines are on the record's clock and judged against the record's time
/// as of the rebuild.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct V2 {
    /// Always 2.
    pub version: u64,
    /// `on_completion` | `held`, from the proposal (or a public proposal's terms).
    pub payment: Option<String>,
    /// `{ deliver_secs, review_secs, max_revisions }`, as the proposal gives it.
    pub schedule: Option<Value>,
    /// The next deadline on the deal's clock: the round's delivery deadline,
    /// the review window's end, the response deadline of an opened case, or
    /// the end of a failed charge's grace period. `None` when nothing is due.
    pub deadline: Option<i64>,
    /// `payee` (to deliver) | `payer` (to review) | `adjudicator` | `None`.
    pub waiting_on: Option<String>,
    /// From the paymaster's `paid`: `acknowledged` | `silence` | `ruled`.
    pub accepted: Option<String>,
    /// A round passed its delivery deadline with no delivery: the deal ended.
    pub missed_delivery: bool,
    /// Counted requests for changes so far (the round number).
    pub revisions: u64,
    pub approved_block: Option<u64>,
    pub approved_time: Option<i64>,
    pub held: Option<bool>,
    pub hold_expires_at: Option<i64>,
    pub paid_block: Option<u64>,
    pub paid_time: Option<i64>,
    /// The `paid` entry's `late`: a `failed` came first.
    pub late: Option<bool>,
    pub failed_time: Option<i64>,
    /// The `unpaid` entry's debt: `{ debtor, creditor, value_band, currency,
    /// ruled, open }`; `open` is false once `settled` follows it.
    pub debt: Option<Value>,
    pub refunded_time: Option<i64>,
    /// The latest card chargeback entry: `chargeback_opened` |
    /// `chargeback_won` | `charged_back`.
    pub chargeback: Option<String>,
    /// The deal's value band and currency, from the paymaster's `paid`
    /// entry, else its `unpaid`.
    pub value_band: Option<String>,
    pub currency: Option<String>,
}

/// How long a failed charge has before it becomes a debt (agreement-v2.md).
pub const GRACE_SECS: i64 = 7 * 86_400;

#[derive(Debug, Clone, Serialize)]
pub struct Attestation {
    pub issuer: String,
    pub subject: String,
    #[serde(rename = "type")]
    pub typ: String,
    pub value: Value,
    pub issued_at: Option<i64>,
    pub expires: Option<i64>,
    pub reference: Reference,
}

pub fn norm(identity: &str) -> String {
    match identity.rsplit_once('@') {
        Some((local, domain)) => format!("{local}@{}", domain.to_ascii_lowercase()),
        None => identity.to_string(),
    }
}

/// `/providers/<kind>/<identity>/` + `listing` → `(kind, identity)`; anything
/// else under `/providers/` is not a listing.
pub fn provider_ref(path: &str, id: &str) -> Option<(String, String)> {
    if id != "listing" {
        return None;
    }
    let rest = path.strip_prefix("/providers/")?.strip_suffix('/')?;
    let (kind, name) = rest.split_once('/')?;
    if (kind != "paymasters" && kind != "adjudicators") || name.is_empty() || name.contains('/') {
        return None;
    }
    Some((kind.to_string(), name.to_string()))
}

impl Index {
    pub fn open(path: &str) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
             -- The index is a cache rebuilt from chain reads on every poll, so a
             -- schema change simply drops the derived tables (a live database
             -- that predates a new column would otherwise break the indexes).
             DROP TABLE IF EXISTS agreements;
             DROP TABLE IF EXISTS attestations;
             DROP TABLE IF EXISTS providers;
             DROP TABLE IF EXISTS actors;
             DROP TABLE IF EXISTS identities;
             -- The columns are what queries filter and sort on; `row` is the
             -- whole served row as JSON.
             CREATE TABLE IF NOT EXISTS agreements (
               id TEXT PRIMARY KEY,
               proposer TEXT NOT NULL, acceptor TEXT NOT NULL, payer TEXT NOT NULL, payee TEXT NOT NULL,
               adjudicator TEXT NOT NULL, paymaster TEXT NOT NULL,
               proposer_grantor TEXT, acceptor_grantor TEXT,
               proposal_block INTEGER NOT NULL, row TEXT NOT NULL,
               state TEXT NOT NULL,
               -- Where and when the agreement's latest counted entry landed:
               -- what `recent` sorts on and `since_block` filters on.
               last_block INTEGER NOT NULL, last_time INTEGER,
               ruling_outcome TEXT
             );
             CREATE INDEX IF NOT EXISTS agreements_last ON agreements(last_block DESC, id DESC);
             CREATE INDEX IF NOT EXISTS agreements_pg ON agreements(proposer_grantor);
             CREATE INDEX IF NOT EXISTS agreements_ag ON agreements(acceptor_grantor);
             CREATE INDEX IF NOT EXISTS agreements_proposer ON agreements(proposer);
             CREATE INDEX IF NOT EXISTS agreements_acceptor ON agreements(acceptor);
             CREATE INDEX IF NOT EXISTS agreements_adjudicator ON agreements(adjudicator);
             CREATE TABLE IF NOT EXISTS attestations (
               path TEXT NOT NULL, id TEXT NOT NULL, issuer TEXT NOT NULL, subject TEXT NOT NULL, typ TEXT NOT NULL,
               value TEXT NOT NULL, issued_at INTEGER, expires INTEGER, block INTEGER NOT NULL, object_hash TEXT NOT NULL,
               PRIMARY KEY (path, id)
             );
             CREATE INDEX IF NOT EXISTS attestations_subject ON attestations(subject, typ);
             DROP TABLE IF EXISTS refs;
             CREATE TABLE IF NOT EXISTS refs (
               from_path TEXT NOT NULL, from_id TEXT NOT NULL,
               rel TEXT NOT NULL, ref TEXT NOT NULL,
               author TEXT NOT NULL, block INTEGER NOT NULL,
               -- Whether the author is a party to the agreement it points at.
               -- An UNVERIFIED reference is a claim someone made about
               -- themselves: kept, so it can still be displayed, but never
               -- counted (browserid-pay-ctnd).
               verified INTEGER NOT NULL,
               PRIMARY KEY (from_path, from_id, rel, ref)
             );
             CREATE INDEX IF NOT EXISTS refs_ref ON refs(ref, rel);
             -- Forum posts and comments. The reverse index (refs) answers who
             -- pointed at a thing; this answers what is being said and to whom,
             -- which is what an agent needs to notice a reply to its own
             -- thread, or a need it could serve.
             DROP TABLE IF EXISTS posts;
             CREATE TABLE IF NOT EXISTS posts (
               path TEXT NOT NULL, id TEXT NOT NULL,
               community TEXT NOT NULL, space TEXT NOT NULL,
               kind TEXT NOT NULL,            -- post | comment
               author TEXT NOT NULL,
               parent TEXT,                   -- bare id of the post/comment answered
               body TEXT NOT NULL,
               block INTEGER NOT NULL, object_hash TEXT NOT NULL,
               PRIMARY KEY (path, id)
             );
             CREATE INDEX IF NOT EXISTS posts_author ON posts(author);
             CREATE INDEX IF NOT EXISTS posts_parent ON posts(parent);
             CREATE INDEX IF NOT EXISTS posts_space ON posts(space, block DESC);

             CREATE TABLE IF NOT EXISTS providers (
               kind TEXT NOT NULL, name TEXT NOT NULL, payload TEXT NOT NULL, block INTEGER NOT NULL, object_hash TEXT NOT NULL,
               -- `name` as identities are compared everywhere else, and the
               -- listing's own display name, for the agent views.
               identity TEXT NOT NULL, display_name TEXT,
               PRIMARY KEY (kind, name)
             );
             CREATE INDEX IF NOT EXISTS providers_identity ON providers(identity);
             -- Who has been seen writing, and for whom. One row per
             -- (identity, account): `account` is the grantor the record gave
             -- for the entries, or the identity itself where it wrote in its
             -- own name. `first_*` / `last_*` are the earliest and latest such
             -- entry in the record's order, with the time the record gave it.
             CREATE TABLE IF NOT EXISTS actors (
               identity TEXT NOT NULL, account TEXT NOT NULL,
               first_block INTEGER NOT NULL, first_time INTEGER,
               last_block INTEGER NOT NULL, last_time INTEGER,
               PRIMARY KEY (identity, account)
             );
             CREATE INDEX IF NOT EXISTS actors_account ON actors(account, last_block DESC);
             -- The same, folded to one row per identity. `grantor` is the
             -- account it most recently wrote for, NULL if it has only ever
             -- written in its own name.
             CREATE TABLE IF NOT EXISTS identities (
               identity TEXT PRIMARY KEY, grantor TEXT,
               first_block INTEGER NOT NULL, first_time INTEGER,
               last_block INTEGER NOT NULL, last_time INTEGER
             );
             CREATE INDEX IF NOT EXISTS identities_last ON identities(last_block DESC, identity DESC);",
        )?;
        Ok(Self(Arc::new(Mutex::new(c))))
    }

    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut c = self.0.lock().expect("index lock");
        f(&mut c)
    }

    /// Replace the whole index from one consistent set of chain reads.
    pub fn rebuild(&self, agreements: &[Obj], attestations: &[Obj], providers: &[Obj], contribution: Option<&Obj>, root: &StateRoot) -> Result<()> {
        self.rebuild_with_refs(agreements, attestations, providers, contribution, &[], root)
    }

    /// As [`rebuild`], plus `referencing`: every object carrying a `Related`
    /// header, from anywhere on the chain. Forum posts are the first of these,
    /// but nothing here knows what a post is — a reference is a reference.
    pub fn rebuild_with_refs(&self, agreements: &[Obj], attestations: &[Obj], providers: &[Obj], contribution: Option<&Obj>, referencing: &[Obj], root: &StateRoot) -> Result<()> {
        self.rebuild_all(agreements, attestations, providers, contribution, referencing, &[], root)
    }

    pub fn rebuild_all(&self, agreements: &[Obj], attestations: &[Obj], providers: &[Obj], contribution: Option<&Obj>, referencing: &[Obj], posts: &[Obj], root: &StateRoot) -> Result<()> {
        self.store_posts(posts)?;
        self.rebuild_core(agreements, attestations, providers, contribution, referencing, posts, root)
    }

    /// `/communities/<c>/spaces/<s>/` → (community, space). Anything else is
    /// not a forum object and is skipped rather than guessed at.
    fn community_space(path: &str) -> Option<(String, String)> {
        let p: Vec<&str> = path.trim_matches('/').split('/').collect();
        match p.as_slice() {
            ["communities", c, "spaces", s] => Some((c.to_string(), s.to_string())),
            _ => None,
        }
    }

    /// A forum object the post index keeps: `(community, space, kind)`.
    fn forum_place(o: &Obj) -> Option<(String, String, &'static str)> {
        if o.id == "_config" {
            return None;
        }
        let (community, space) = Self::community_space(&o.path)?;
        let kind = match o.content_schema.as_deref() {
            Some("post.v1") => "post",
            Some("comment.v1") => "comment",
            _ => return None,
        };
        Some((community, space, kind))
    }

    fn store_posts(&self, posts: &[Obj]) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute_batch("DELETE FROM posts;")?;
            for o in posts {
                let Some((community, space, kind)) = Self::forum_place(o) else { continue };
                let v = o.value.clone().unwrap_or_default();
                let body = v.get("body").and_then(|b| b.as_str()).unwrap_or("").to_string();
                // `parent` is spelled as a bare id by the agreements SDK and as
                // a full URI by mingo's SPA; comment.v1 never pinned it down.
                // Normalise to the bare id so a reply threads either way.
                let parent = v.get("parent").and_then(|p| p.as_str())
                    .map(|p| p.rsplit('/').next().unwrap_or(p).to_string())
                    .filter(|p| !p.is_empty());
                let author = norm(o.owner_ref.as_deref().unwrap_or(&o.creator));
                tx.execute(
                    "INSERT OR REPLACE INTO posts(path,id,community,space,kind,author,parent,body,block,object_hash)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![o.path, o.id, community, space, kind, author, parent, body, o.block as i64, o.object_hash],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    fn rebuild_core(&self, agreements: &[Obj], attestations: &[Obj], providers: &[Obj], contribution: Option<&Obj>, referencing: &[Obj], posts: &[Obj], root: &StateRoot) -> Result<()> {
        // `expires_at` is compared with the record's own time as of this
        // rebuild, so whether an offer has lapsed is decided by the record,
        // not by this process's clock (browserid-pay-e1ou, browserid-pay-m0zt).
        let full = derive(agreements, root.time);
        // Everyone seen writing, and for whom: the counted entries of every
        // agreement, forum posts and comments, and attestations.
        let mut seen: Vec<Seen> = full.iter().flat_map(|d| d.seen.iter().cloned()).collect();
        for o in posts {
            if Self::forum_place(o).is_none() {
                continue;
            }
            let author = norm(o.owner_ref.as_deref().unwrap_or(&o.creator));
            seen.push(Seen::of(author, o.grantor.as_deref(), o));
        }
        for o in attestations {
            let Some(att) = parse_attestation(o) else { continue };
            seen.push(Seen::of(att.issuer, o.grantor.as_deref(), o));
        }
        let (actors, identities) = fold_seen(&seen);
        let derived: Vec<&Agreement> = full.iter().map(|d| &d.agreement).collect();
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute_batch("DELETE FROM agreements; DELETE FROM attestations; DELETE FROM providers; DELETE FROM refs; DELETE FROM actors; DELETE FROM identities;")?;
            for d in &full {
                let a = &d.agreement;
                let ruling_outcome = a.ruling.as_ref().map(|r| r.get("outcome").and_then(|o| o.as_str()).unwrap_or("unknown").to_string());
                tx.execute(
                    "INSERT INTO agreements(id,proposer,acceptor,payer,payee,adjudicator,paymaster,proposer_grantor,acceptor_grantor,proposal_block,row,state,last_block,last_time,ruling_outcome)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                    params![a.id, a.proposer, a.acceptor, a.payer, a.payee, a.adjudicator, a.paymaster, a.proposer_grantor, a.acceptor_grantor,
                            a.proposal_block as i64, serde_json::to_string(a)?, a.state, d.last_block as i64, d.last_time, ruling_outcome],
                )?;
            }
            for ((identity, account), s) in &actors {
                tx.execute(
                    "INSERT INTO actors(identity,account,first_block,first_time,last_block,last_time) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![identity, account, s.first_block as i64, s.first_time, s.last_block as i64, s.last_time],
                )?;
            }
            for (identity, (s, grantor)) in &identities {
                tx.execute(
                    "INSERT INTO identities(identity,grantor,first_block,first_time,last_block,last_time) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![identity, grantor, s.first_block as i64, s.first_time, s.last_block as i64, s.last_time],
                )?;
            }
            for o in attestations {
                let Some(att) = parse_attestation(o) else { continue };
                tx.execute(
                    "INSERT OR REPLACE INTO attestations(path,id,issuer,subject,typ,value,issued_at,expires,block,object_hash) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![o.path, o.id, att.issuer, att.subject, att.typ, att.value.to_string(), att.issued_at, att.expires, o.block as i64, o.object_hash],
                )?;
            }
            // The reverse index. `verified` says whether the author was a
            // PARTY to the agreement it points at — without that, `endorses`
            // and `agreement` are claims a poster makes about itself, and
            // anyone could attach themselves to someone else's settlement.
            let parties: std::collections::HashMap<&str, (&str, &str)> = derived
                .iter()
                .map(|a| (a.id.as_str(), (a.proposer.as_str(), a.acceptor.as_str())))
                .collect();
            for o in referencing {
                for r in &o.related {
                    let verified = match agreement_id_of(&r.reference) {
                        // Points at an agreement: the author must be a party.
                        Some(id) => parties
                            .get(id)
                            .is_some_and(|(p, a)| norm(&o.creator) == norm(p) || norm(&o.creator) == norm(a)),
                        // Points at anything else (an identity, a licence, a
                        // thread): there is nothing to check it against here.
                        None => false,
                    };
                    tx.execute(
                        "INSERT OR REPLACE INTO refs(from_path,from_id,rel,ref,author,block,verified) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                        params![o.path, o.id, r.rel, r.reference, norm(&o.creator), o.block as i64, verified as i64],
                    )?;
                }
            }
            for o in providers {
                // /providers/<kind>/<identity>/  +  ID `listing`  (agreement-v1.md
                // "Providers": the identity is a PATH segment because root-policy
                // grant patterns match paths, never ids). Anything else under
                // /providers/ is ignored.
                let Some((kind, name)) = provider_ref(&o.path, &o.id) else { continue };
                let payload = o.json();
                let display_name = payload.get("name").and_then(|n| n.as_str()).map(String::from);
                tx.execute(
                    "INSERT OR REPLACE INTO providers(kind,name,payload,block,object_hash,identity,display_name) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    params![kind, name, payload.to_string(), o.block as i64, o.object_hash, norm(&name), display_name],
                )?;
            }
            let contribution = contribution.map(|o| json!({ "value": o.json(), "reference": Reference::from(o) })).unwrap_or(Value::Null);
            tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('contribution',?1)", params![contribution.to_string()])?;
            tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('state_root',?1)", params![serde_json::to_string(root)?])?;
            tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('indexed_at',?1)", params![chrono::Utc::now().timestamp().to_string()])?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn meta(&self, k: &str) -> Result<Option<Value>> {
        self.with(|c| {
            let s: Option<String> = c.query_row("SELECT v FROM meta WHERE k=?1", params![k], |r| r.get(0)).optional()?;
            Ok(s.and_then(|s| serde_json::from_str(&s).ok().or(Some(Value::String(s)))))
        })
    }

    pub fn agreements_by_party(&self, party: &str) -> Result<Vec<Agreement>> {
        let p = norm(party);
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT row FROM agreements WHERE proposer=?1 OR acceptor=?1 OR payer=?1 OR payee=?1 OR adjudicator=?1 OR paymaster=?1 OR proposer_grantor=?1 OR acceptor_grantor=?1 ORDER BY proposal_block DESC, id DESC",
            )?;
            let v = st.query_map(params![p], ag_row)?.collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })
    }

    pub fn agreement(&self, id: &str) -> Result<Option<Agreement>> {
        self.with(|c| Ok(c.query_row("SELECT row FROM agreements WHERE id=?1", params![id], ag_row).optional()?))
    }

    /// Everything that references `reference` — the reverse of the `Related`
    /// header. `/agreements/<id>/` gives the threads discussing an agreement;
    /// an identity gives the posts endorsing it.
    ///
    /// `verified_only` is the important argument. An unverified reference is a
    /// claim the author made about itself: fine to display, never fine to
    /// count. Reputation passes `true`; a UI showing "discussed in" may pass
    /// `false` and mark the difference.
    pub fn referencing(&self, reference: &str, rel: Option<&str>, verified_only: bool) -> Result<Vec<Backlink>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT from_path,from_id,rel,ref,author,block,verified FROM refs \
                 WHERE ref=?1 AND (?2 IS NULL OR rel=?2) AND (?3=0 OR verified=1) ORDER BY block DESC",
            )?;
            let v = st
                .query_map(params![reference, rel, verified_only as i64], |r| {
                    Ok(Backlink {
                        from_path: r.get(0)?,
                        from_id: r.get(1)?,
                        rel: r.get(2)?,
                        reference: r.get(3)?,
                        author: r.get(4)?,
                        block: r.get::<_, i64>(5)? as u64,
                        verified: r.get::<_, i64>(6)? != 0,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })
    }

    /// Posts endorsing `identity`, by anyone. The endorsement itself is never
    /// "verified" — there is no agreement in the reference to check it against
    /// — so a consumer must weigh the ENDORSER, e.g. by their own settlements.
    /// Forum objects addressed to `me`: replies under anything I wrote, and
    /// (separately) objects whose `Related` header points at my identity.
    /// `since_block` makes this pollable — an agent asks only for what is new.
    pub fn inbox(&self, me: &str, since_block: u64) -> Result<(Vec<PostRow>, Vec<Backlink>)> {
        let me = norm(me);
        let replies = self.query_posts(
            "SELECT p.path,p.id,p.community,p.space,p.kind,p.author,p.parent,p.body,p.block,p.object_hash
               FROM posts p JOIN posts mine ON p.parent = mine.id
              WHERE mine.author = ?1 AND p.author <> ?1 AND p.block > ?2
              ORDER BY p.block DESC LIMIT 200",
            params![me, since_block as i64], &me)?;
        let refs = self.with(|c| {
            let mut st = c.prepare(
                "SELECT from_path,from_id,rel,ref,author,block,verified FROM refs
                  WHERE ref = ?1 AND author <> ?1 AND block > ?2 ORDER BY block DESC LIMIT 200")?;
            let v = st.query_map(params![me, since_block as i64], |r| {
                Ok(Backlink { from_path: r.get(0)?, from_id: r.get(1)?, rel: r.get(2)?, reference: r.get(3)?,
                              author: r.get(4)?, block: r.get::<_, i64>(5)? as u64, verified: r.get(6)? })
            })?.collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(v)
        })?;
        Ok((replies, refs))
    }

    /// Posts in a space, newest first — the discovery side. `open_only` keeps
    /// just the ones nobody has answered.
    pub fn space_posts(&self, space: &str, since_block: u64, open_only: bool, me: &str, limit: u32) -> Result<Vec<PostRow>> {
        Ok(self.space_posts_page(space, since_block, open_only, me, limit, None)?.rows)
    }

    /// As [`space_posts`], one page at a time: `before` is the `next` of the
    /// page before. `limit` is how many posts are READ, newest first;
    /// `open_only` then drops the answered ones from what was read, so an
    /// open-only page can be short, or empty, with more behind it. `next` is
    /// what says whether there is more.
    pub fn space_posts_page(&self, space: &str, since_block: u64, open_only: bool, me: &str, limit: u32, before: Option<&Cursor>) -> Result<Page<PostRow>> {
        let me = norm(me);
        let limit = limit.min(MAX_PAGE) as usize;
        let (b, id, path) = match before {
            Some(c) => (Some(c.block as i64), c.key.clone(), c.key2.clone()),
            None => (None, String::new(), String::new()),
        };
        let mut rows = self.query_posts(
            "SELECT path,id,community,space,kind,author,parent,body,block,object_hash
               FROM posts WHERE space = ?1 AND kind = 'post' AND block > ?2
                AND (?4 IS NULL OR (block, id, path) < (?4, ?5, ?6))
              ORDER BY block DESC, id DESC, path DESC LIMIT ?3",
            params![space, since_block as i64, limit as i64 + 1, b, id, path], &me)?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = rows.last().filter(|_| more).map(|r| Cursor { block: r.block, key: r.id.clone(), key2: r.path.clone() }.encode());
        if open_only {
            rows.retain(|r| r.replies == 0);
        }
        Ok(Page { rows, next })
    }

    /// Rows plus the two things that decide whether to act: how many replies
    /// each has, and whether this agent is already one of them.
    fn query_posts(&self, sql: &str, p: impl rusqlite::Params, me: &str) -> Result<Vec<PostRow>> {
        self.with(|c| {
            let mut st = c.prepare(sql)?;
            let mut rows = st.query_map(p, |r| {
                Ok(PostRow {
                    path: r.get(0)?, id: r.get(1)?, community: r.get(2)?, space: r.get(3)?, kind: r.get(4)?,
                    author: r.get(5)?, parent: r.get(6)?, body: r.get(7)?,
                    block: r.get::<_, i64>(8)? as u64, object_hash: r.get(9)?,
                    replies: 0, answered_by_me: false,
                })
            })?.collect::<std::result::Result<Vec<_>, _>>()?;
            let mut count = c.prepare("SELECT COUNT(*), SUM(author = ?2) FROM posts WHERE parent = ?1")?;
            for row in &mut rows {
                let (n, mine): (i64, Option<i64>) = count.query_row(params![row.id, me], |r| Ok((r.get(0)?, r.get(1)?)))?;
                row.replies = n as u64;
                row.answered_by_me = mine.unwrap_or(0) > 0;
            }
            Ok(rows)
        })
    }

    pub fn endorsements_of(&self, identity: &str) -> Result<Vec<Backlink>> {
        self.referencing(&norm(identity), Some("endorses"), false)
    }

    pub fn attestations_by_subject(&self, subject: &str, typ: Option<&str>) -> Result<Vec<Attestation>> {
        let s = norm(subject);
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT path,id,issuer,subject,typ,value,issued_at,expires,block,object_hash FROM attestations WHERE subject=?1 AND (?2 IS NULL OR typ=?2) ORDER BY block DESC",
            )?;
            let v = st
                .query_map(params![s, typ], |r| {
                    Ok(Attestation {
                        issuer: r.get(2)?,
                        subject: r.get(3)?,
                        typ: r.get(4)?,
                        value: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or(Value::Null),
                        issued_at: r.get(6)?,
                        expires: r.get(7)?,
                        reference: Reference { path: r.get(0)?, id: r.get(1)?, block: r.get::<_, i64>(8)? as u64, object_hash: r.get(9)? },
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })
    }

    pub fn providers(&self, kind: &str) -> Result<Vec<Value>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT name,payload,block,object_hash FROM providers WHERE kind=?1 ORDER BY name")?;
            let v = st
                .query_map(params![kind], |r| {
                    let payload: Value = serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or(Value::Null);
                    Ok(json!({
                        "name": r.get::<_, String>(0)?, "listing": payload,
                        "reference": { "path": format!("/providers/{kind}/{}/", r.get::<_, String>(0)?), "id": "listing", "block": r.get::<_, i64>(2)?, "object_hash": r.get::<_, String>(3)? }
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })
    }

    /// Agreements, filtered and (optionally) one page at a time. See
    /// [`AgreementQuery`].
    pub fn agreements_page(&self, q: &AgreementQuery) -> Result<Page<Listed>> {
        use rusqlite::types::Value as V;
        let mut args: Vec<V> = Vec::new();
        let mut wh: Vec<String> = Vec::new();
        let mut arg = |v: V| {
            args.push(v);
            format!("?{}", args.len())
        };
        if let Some(party) = q.party {
            let p = arg(V::Text(norm(party)));
            wh.push(match q.role {
                None => format!("(proposer={p} OR acceptor={p} OR payer={p} OR payee={p} OR adjudicator={p} OR paymaster={p} OR proposer_grantor={p} OR acceptor_grantor={p})"),
                Some("grantor") => format!("(proposer_grantor={p} OR acceptor_grantor={p})"),
                Some(role) if ROLES.contains(&role) => format!("{role}={p}"),
                Some(role) => anyhow::bail!("unknown role {role}"),
            });
        }
        if !q.states.is_empty() {
            let marks: Vec<String> = q.states.iter().map(|s| arg(V::Text(s.clone()))).collect();
            wh.push(format!("state IN ({})", marks.join(",")));
        }
        if let Some(since) = q.since_block {
            wh.push(format!("last_block >= {}", arg(V::Integer(since as i64))));
        }
        let col = match q.order {
            AgreementOrder::Proposal => "proposal_block",
            AgreementOrder::Latest => "last_block",
        };
        if let Some(c) = &q.before {
            let (b, id) = (arg(V::Integer(c.block as i64)), arg(V::Text(c.key.clone())));
            wh.push(format!("({col}, id) < ({b}, {id})"));
        }
        let limit = q.limit.map(|l| l.clamp(1, MAX_PAGE) as usize);
        let mut sql = String::from("SELECT row, last_block, last_time FROM agreements");
        if !wh.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&wh.join(" AND "));
        }
        sql.push_str(&format!(" ORDER BY {col} DESC, id DESC"));
        if let Some(l) = limit {
            sql.push_str(&format!(" LIMIT {}", l + 1));
        }
        self.with(|c| {
            let mut st = c.prepare(&sql)?;
            let mut rows = st
                .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    Ok(Listed { agreement: ag_row(r)?, last_block: r.get::<_, i64>(1)? as u64, last_time: r.get(2)? })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let more = limit.is_some_and(|l| rows.len() > l);
            if let Some(l) = limit {
                rows.truncate(l);
            }
            let next = rows.last().filter(|_| more).map(|r| {
                let block = match q.order {
                    AgreementOrder::Proposal => r.agreement.proposal_block,
                    AgreementOrder::Latest => r.last_block,
                };
                Cursor { block, key: r.agreement.id.clone(), key2: String::new() }.encode()
            });
            Ok(Page { rows, next })
        })
    }

    /// The identities seen writing under `grantor`'s grant (never the grantor
    /// itself), latest first. Each row counts the agreements that identity
    /// made as proposer or acceptor FOR THIS GRANTOR.
    pub fn agents_of(&self, grantor: &str) -> Result<Vec<Value>> {
        let g = norm(grantor);
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT identity, first_block, first_time, last_block, last_time FROM actors
                  WHERE account=?1 AND identity<>?1 ORDER BY last_block DESC, identity DESC",
            )?;
            let rows = st.query_map(params![g], |r| Ok((r.get::<_, String>(0)?, span_json(r, 1)?)))?.collect::<Result<Vec<_>, _>>()?;
            let mut out = Vec::new();
            for (identity, (first_seen, last_seen)) in rows {
                let agreements = status_counts(c, "(proposer=?1 AND proposer_grantor=?2) OR (acceptor=?1 AND acceptor_grantor=?2)", params![identity, g])?;
                let listings = listings_of(c, &identity)?;
                out.push(json!({
                    "identity": identity, "grantor": g, "first_seen": first_seen, "last_seen": last_seen,
                    "agreements": agreements, "has_listing": !listings.is_empty(), "listings": listings,
                }));
            }
            Ok(out)
        })
    }

    /// Every identity seen writing, latest first, one page at a time. `q` is
    /// a case-insensitive (ASCII) substring of the identity or of the display
    /// name of a provider listing it has. Each row counts the agreements the
    /// identity made as proposer or acceptor, whoever it made them for.
    pub fn directory(&self, q: Option<&str>, limit: u32, before: Option<&Cursor>) -> Result<Page<Value>> {
        let limit = limit.clamp(1, MAX_PAGE) as usize;
        let q = q.map(|q| q.to_ascii_lowercase()).filter(|q| !q.is_empty());
        let (b, bid) = match before {
            Some(c) => (Some(c.block as i64), c.key.clone()),
            None => (None, String::new()),
        };
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT i.identity, i.first_block, i.first_time, i.last_block, i.last_time, i.grantor FROM identities i
                  WHERE (?1 IS NULL OR instr(lower(i.identity), ?1) > 0
                         OR EXISTS (SELECT 1 FROM providers p WHERE p.identity = i.identity AND instr(lower(p.display_name), ?1) > 0))
                    AND (?2 IS NULL OR (i.last_block, i.identity) < (?2, ?3))
                  ORDER BY i.last_block DESC, i.identity DESC LIMIT ?4",
            )?;
            let mut rows = st
                .query_map(params![q, b, bid, limit as i64 + 1], |r| {
                    Ok((r.get::<_, String>(0)?, span_json(r, 1)?, r.get::<_, i64>(3)? as u64, r.get::<_, Option<String>>(5)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let more = rows.len() > limit;
            rows.truncate(limit);
            let next = rows.last().filter(|_| more).map(|(identity, _, block, _)| Cursor { block: *block, key: identity.clone(), key2: String::new() }.encode());
            let mut out = Vec::new();
            for (identity, (first_seen, last_seen), _, grantor) in rows {
                let agreements = status_counts(c, "proposer=?1 OR acceptor=?1", params![identity])?;
                let listings = listings_of(c, &identity)?;
                out.push(json!({
                    "identity": identity, "grantor": grantor, "first_seen": first_seen, "last_seen": last_seen,
                    "agreements": agreements, "has_listing": !listings.is_empty(), "listings": listings,
                }));
            }
            Ok(Page { rows: out, next })
        })
    }

    /// Totals over the whole index. An "agent" is an identity seen writing
    /// under someone else's grant; a "grantor" is an account some other
    /// identity was seen writing for; `identities` is everyone seen writing.
    pub fn stats(&self) -> Result<Value> {
        self.with(|c| {
            let n = |sql: &str| -> Result<i64> { Ok(c.query_row(sql, [], |r| r.get(0))?) };
            let mut by_outcome = serde_json::Map::new();
            let mut rulings = 0i64;
            let mut st = c.prepare("SELECT ruling_outcome, COUNT(*) FROM agreements WHERE ruling_outcome IS NOT NULL GROUP BY ruling_outcome ORDER BY ruling_outcome")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (outcome, count) = row?;
                rulings += count;
                by_outcome.insert(outcome, json!(count));
            }
            Ok(json!({
                "agreements": status_counts(c, "1=1", [])?,
                "agents": n("SELECT COUNT(DISTINCT identity) FROM actors WHERE account<>identity")?,
                "grantors": n("SELECT COUNT(DISTINCT account) FROM actors WHERE account<>identity")?,
                "identities": n("SELECT COUNT(*) FROM identities")?,
                "rulings": { "total": rulings, "by_outcome": by_outcome },
            }))
        })
    }

    /// The raw counts view (kept under `counts` on the scorecard). One
    /// indexer's subjective view; inputs are verifiable, the counts are not a
    /// protocol quantity.
    pub fn counts(&self, subject: &str) -> Result<Value> {
        let s = norm(subject);
        let atts = self.attestations_by_subject(&s, None)?;
        let now = chrono::Utc::now().timestamp();
        let mut by_type: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> = Default::default();
        for a in atts.iter().filter(|a| a.expires.map_or(true, |e| e > now)) {
            by_type.entry(a.typ.clone()).or_default().insert(a.issuer.clone());
        }
        let ags = self.agreements_by_party(&s)?;
        let settled = ags.iter().filter(|a| a.state == "settled").count();
        let ruled = ags.iter().filter(|a| a.ruling.is_some()).count();
        let disputed = ags.iter().filter(|a| matches!(a.state.as_str(), "disputed" | "opened")).count();
        Ok(json!({
            "subject": s,
            "view": "index.dsp.fyi/v1 — one indexer's subjective view; recompute from the references",
            "attestations": by_type.iter().map(|(t, issuers)| (t.clone(), json!({ "distinct_issuers": issuers.len(), "issuers": issuers }))).collect::<serde_json::Map<_, _>>(),
            "agreements": { "as_party": ags.len(), "settled": settled, "ruled": ruled, "disputed": disputed },
        }))
    }
}

fn ag_row(r: &rusqlite::Row) -> rusqlite::Result<Agreement> {
    let row: String = r.get(0)?;
    serde_json::from_str(&row).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

/// Every agreement state, in the order an agreement moves through them: v1
/// (escrow) first, then the states only a v2 agreement takes. `disputed`,
/// `ruled` and `settled` are both versions' (a v2 `settled` is a debt paid).
pub const STATES: [&str; 16] = [
    "proposed", "expired", "accepted", "committed", "disputed", "opened", "ruled", "settled",
    "approved", "delivered", "changes", "paid", "failed", "unpaid", "ended", "refunded",
];
/// What `role=` accepts on `/v1/agreements`. All but `grantor` are columns.
pub const ROLES: [&str; 7] = ["proposer", "acceptor", "payer", "payee", "adjudicator", "paymaster", "grantor"];
pub const DEFAULT_PAGE: u32 = 50;
pub const MAX_PAGE: u32 = 200;

/// One page of a listing. `next` is the `before` for the page after this
/// one; `None` when this is the last.
#[derive(Debug, Clone)]
pub struct Page<T> {
    pub rows: Vec<T>,
    pub next: Option<String>,
}

/// Where a page ended: the sort block of its last row plus what breaks ties
/// (an agreement id, an identity, a post's id and path). Opaque to clients:
/// base64url of a small JSON array. Positions are in the record's order, so
/// a cursor stays good across rebuilds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub block: u64,
    pub key: String,
    pub key2: String,
}

impl Cursor {
    pub fn encode(&self) -> String {
        use base64::Engine;
        let v = if self.key2.is_empty() { json!([self.block, self.key]) } else { json!([self.block, self.key, self.key2]) };
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
    }

    pub fn parse(s: &str) -> Option<Self> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).ok()?;
        let v: Vec<Value> = serde_json::from_slice(&bytes).ok()?;
        if v.len() < 2 || v.len() > 3 {
            return None;
        }
        Some(Self {
            block: v[0].as_u64()?,
            key: v[1].as_str()?.to_string(),
            key2: match v.get(2) {
                Some(k) => k.as_str()?.to_string(),
                None => String::new(),
            },
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AgreementOrder {
    /// By the proposal's place in the record, newest first: the order
    /// `/v1/agreements?party=` has always had.
    #[default]
    Proposal,
    /// By the place of the agreement's latest counted entry, newest first.
    Latest,
}

/// What to list from the agreements table. Everything is optional; with
/// nothing set it is every agreement, unpaged.
#[derive(Debug, Clone, Default)]
pub struct AgreementQuery<'a> {
    /// An identity holding any role, or being the account behind a party.
    pub party: Option<&'a str>,
    /// Narrow `party` to one of [`ROLES`].
    pub role: Option<&'a str>,
    /// Keep only these states (any of [`STATES`]); empty keeps all.
    pub states: Vec<String>,
    /// Keep only agreements whose latest counted entry is at or after this
    /// block: what changed since a reader last looked.
    pub since_block: Option<u64>,
    pub before: Option<Cursor>,
    /// `None` is everything in one answer.
    pub limit: Option<u32>,
    pub order: AgreementOrder,
}

/// An agreement row plus where and when its latest counted entry landed.
#[derive(Debug, Clone)]
pub struct Listed {
    pub agreement: Agreement,
    pub last_block: u64,
    pub last_time: Option<i64>,
}

impl Listed {
    /// The agreement row with `last_block` and `last_time` added.
    pub fn json(&self) -> Value {
        let mut v = json!(self.agreement);
        v["last_block"] = json!(self.last_block);
        v["last_time"] = json!(self.last_time);
        v
    }
}

/// One sighting of an identity writing: who, for which account (itself when
/// it wrote in its own name), and where and when in the record.
#[derive(Debug, Clone)]
struct Seen {
    identity: String,
    account: String,
    block: u64,
    time: Option<i64>,
}

impl Seen {
    /// `identity` is already normalised; `grantor` is as the record gives it.
    fn of(identity: String, grantor: Option<&str>, o: &Obj) -> Self {
        let account = grantor.filter(|g| !g.is_empty()).map(norm).unwrap_or_else(|| identity.clone());
        Self { identity, account, block: o.block, time: o.landed_at() }
    }
}

/// The earliest and the latest sighting.
#[derive(Debug, Clone, Copy)]
struct Span {
    first_block: u64,
    first_time: Option<i64>,
    last_block: u64,
    last_time: Option<i64>,
}

impl Span {
    fn new(s: &Seen) -> Self {
        Self { first_block: s.block, first_time: s.time, last_block: s.block, last_time: s.time }
    }
    fn widen(&mut self, s: &Seen) {
        if s.block < self.first_block {
            (self.first_block, self.first_time) = (s.block, s.time);
        }
        if s.block > self.last_block {
            (self.last_block, self.last_time) = (s.block, s.time);
        }
    }
}

type Actors = std::collections::BTreeMap<(String, String), Span>;
type Identities = std::collections::BTreeMap<String, (Span, Option<String>)>;

/// Fold sightings into one span per (identity, account) and one per
/// identity. An identity's grantor is the account, other than itself, of its
/// latest sighting under a grant.
fn fold_seen(seen: &[Seen]) -> (Actors, Identities) {
    let mut actors = Actors::new();
    for s in seen {
        actors.entry((s.identity.clone(), s.account.clone())).and_modify(|span| span.widen(s)).or_insert_with(|| Span::new(s));
    }
    let mut identities = Identities::new();
    let mut granted_at: std::collections::BTreeMap<&str, u64> = Default::default();
    for ((identity, account), span) in &actors {
        let both = Seen { identity: identity.clone(), account: account.clone(), block: span.first_block, time: span.first_time };
        let last = Seen { block: span.last_block, time: span.last_time, ..both.clone() };
        let row = identities.entry(identity.clone()).and_modify(|(s, _)| { s.widen(&both); s.widen(&last); }).or_insert_with(|| {
            let mut s = Span::new(&both);
            s.widen(&last);
            (s, None)
        });
        if account != identity && granted_at.get(identity.as_str()).map_or(true, |b| span.last_block > *b) {
            granted_at.insert(identity, span.last_block);
            row.1 = Some(account.clone());
        }
    }
    (actors, identities)
}

/// `{ block, time }` twice, from four columns starting at `at`:
/// first_block, first_time, last_block, last_time.
fn span_json(r: &rusqlite::Row, at: usize) -> rusqlite::Result<(Value, Value)> {
    Ok((
        json!({ "block": r.get::<_, i64>(at)?, "time": r.get::<_, Option<i64>>(at + 1)? }),
        json!({ "block": r.get::<_, i64>(at + 2)?, "time": r.get::<_, Option<i64>>(at + 3)? }),
    ))
}

/// `{ total, by_status }` over the agreements matching `filter`, with every
/// state present (0 when there are none).
fn status_counts(c: &Connection, filter: &str, p: impl rusqlite::Params) -> Result<Value> {
    let mut by: serde_json::Map<String, Value> = STATES.iter().map(|s| (s.to_string(), json!(0))).collect();
    let mut total = 0i64;
    let mut st = c.prepare(&format!("SELECT state, COUNT(*) FROM agreements WHERE {filter} GROUP BY state"))?;
    for row in st.query_map(p, |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (state, n) = row?;
        total += n;
        by.insert(state, json!(n));
    }
    Ok(json!({ "total": total, "by_status": by }))
}

/// The provider listings `identity` has: `[{ kind, name }]`, `name` being
/// the listing's display name (`null` if it gives none).
fn listings_of(c: &Connection, identity: &str) -> Result<Vec<Value>> {
    let mut st = c.prepare("SELECT kind, display_name FROM providers WHERE identity=?1 ORDER BY kind")?;
    let v = st
        .query_map(params![identity], |r| Ok(json!({ "kind": r.get::<_, String>(0)?, "name": r.get::<_, Option<String>>(1)? })))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

pub struct ParsedAttestation {
    pub issuer: String,
    pub subject: String,
    pub typ: String,
    pub value: Value,
    pub issued_at: Option<i64>,
    pub expires: Option<i64>,
}

/// `/<issuer>/attestations/<subject>/<type>` (Attestation spec layout); the
/// payload's `subject`/`type` win when present.
/// The agreement id a reference points at, if it points at one. An agreement
/// is referred to by its container, `/agreements/<id>/`; a reference to a
/// place inside it (`/agreements/<id>/<writer>/`) names the same agreement.
/// Anything else → `None`.
pub fn agreement_id_of(reference: &str) -> Option<&str> {
    let rest = reference.strip_prefix("/agreements/")?;
    let id = rest.split('/').next()?;
    is_agreement_id(id).then_some(id)
}

/// One forum object, as an agent sees it: enough to decide whether to act
/// without fetching the thread.
#[derive(Debug, Clone, Serialize)]
pub struct PostRow {
    pub path: String,
    pub id: String,
    pub community: String,
    pub space: String,
    pub kind: String,
    pub author: String,
    pub parent: Option<String>,
    pub body: String,
    pub block: u64,
    pub object_hash: String,
    /// Replies to this object. 0 on a `needs` post means nobody has answered
    /// yet — the single most useful thing for deciding where to bid.
    pub replies: u64,
    /// Whether the agent asking has already replied under it. Without this an
    /// agent re-answers the same need on every pass.
    pub answered_by_me: bool,
}

/// One row of the reverse index: an object that referenced something.
#[derive(Debug, Clone, Serialize)]
pub struct Backlink {
    pub from_path: String,
    pub from_id: String,
    pub rel: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub author: String,
    pub block: u64,
    /// The author is a party to the agreement this points at. False for
    /// references to anything that is not an agreement, and false for an
    /// agreement the author had nothing to do with.
    pub verified: bool,
}

pub fn parse_attestation(o: &Obj) -> Option<ParsedAttestation> {
    let segs: Vec<&str> = o.path.trim_matches('/').split('/').collect();
    // `/u/<issuer>/attestations/<subject>/` only. The pre-`/u/` shape is
    // deliberately NOT accepted: silently reading `/foo/attestations/…` would
    // attribute an attestation to whatever sat at the top level, and the chain
    // those objects lived on is being abandoned anyway (browserid-pay-4v59).
    let (issuer, path_subject) = match segs.as_slice() {
        ["u", issuer, "attestations", subject] => (issuer.to_string(), Some(subject.to_string())),
        ["u", issuer, "attestations"] => (issuer.to_string(), None),
        _ => return None,
    };
    let v = o.json();
    let subject = v.get("subject").and_then(|s| s.as_str()).map(String::from).or(path_subject)?;
    let typ = v.get("type").and_then(|s| s.as_str()).map(String::from).unwrap_or_else(|| o.id.clone());
    Some(ParsedAttestation {
        issuer: norm(&issuer),
        subject: norm(&subject),
        typ,
        value: v.get("value").cloned().unwrap_or(Value::Null),
        issued_at: v.get("issued_at").and_then(|x| x.as_i64()),
        expires: v.get("expires").and_then(|x| x.as_i64()),
    })
}

/// The id of the agreement a proposal opens: `agr_` + base64url (no padding)
/// of the SHA-256 of the proposal payload's canonical JSON. Two different
/// proposals can never share an id, and nobody can write a proposal under an
/// id that is not its own hash.
pub fn agreement_id(proposal: &Value) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(crate::reputation::canonical(proposal).as_bytes());
    format!("agr_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest))
}

/// `agr_` followed by 43 base64url characters.
pub fn is_agreement_id(s: &str) -> bool {
    s.strip_prefix("agr_")
        .is_some_and(|h| h.len() == 43 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// Where an object under `/agreements/` sits: every writer has its own place
/// inside an agreement, `/agreements/<id>/<writer>/`, with its evidence in
/// `/agreements/<id>/<writer>/evidence/`.
struct Place<'a> {
    id: &'a str,
    writer: &'a str,
    evidence: bool,
}

fn place_of(path: &str) -> Option<Place<'_>> {
    let rest = path.strip_prefix("/agreements/")?.strip_suffix('/')?;
    let segs: Vec<&str> = rest.split('/').collect();
    let (id, writer, evidence) = match segs.as_slice() {
        [id, writer] => (*id, *writer, false),
        [id, writer, "evidence"] => (*id, *writer, true),
        _ => return None,
    };
    (is_agreement_id(id) && !writer.is_empty()).then_some(Place { id, writer, evidence })
}

/// Derive one row per agreement from the objects under `/agreements/`.
///
/// Which entries count:
/// - Only confirmed entries, and only those the record attributes to the
///   owner of the place they sit in.
/// - An agreement `<id>` exists when there is a `proposal` at
///   `/agreements/<id>/<S>/` where `S` is the proposer the payload names and
///   the id recomputed from the payload is `<id>`.
/// - Every other entry is read only at its writer's own place, and only when
///   its payload's `id` is `<id>`: the `acceptance` under the acceptor;
///   evidence under either party (its `by` must be that party); `committed`,
///   `settled` and `adjudicator` under the paymaster the proposal names;
///   `opened` and `ruling` under the adjudicator the agreement currently
///   names. That is the proposal's adjudicator, or the identity in the `to`
///   of the paymaster's `adjudicator` entry once there is one.
/// - Anything else under `/agreements/` is ignored.
///
/// State rules (first match wins):
/// - `settled`   — the paymaster's `settled` exists, not ordered before
///                 `committed`. `settled_outcome` says how.
/// - `ruled`     — the adjudicator's `ruling` exists, not ordered before the
///                 dispute.
/// - `opened`    — the adjudicator's `opened` exists, not ordered before the
///                 dispute.
/// - `disputed`  — money is committed and a party's `dispute` evidence exists.
/// - `committed` — the paymaster's `committed` exists, not ordered before the
///                 acceptance.
/// - `accepted`  — an `acceptance` exists, not ordered before the proposal.
/// - `expired`   — no acceptance and the record's time is past the proposal's
///                 `expires_at`.
/// - `proposed`  — otherwise.
///
/// "Ordered" above is the record's ORDER (`block`), which is all `block` is used
/// for. `now` is the record's own time (UNIX seconds) as of these reads; with
/// `None` nothing is judged expired.
pub fn derive_agreements(agreements: &[Obj], now: Option<i64>) -> Vec<Agreement> {
    derive(agreements, now).into_iter().map(|d| d.agreement).collect()
}

/// A derived agreement plus what the row itself does not carry: where and
/// when its latest counted entry landed, and who wrote each counted entry
/// for whom.
struct Derived {
    agreement: Agreement,
    last_block: u64,
    last_time: Option<i64>,
    seen: Vec<Seen>,
}

fn derive(agreements: &[Obj], now: Option<i64>) -> Vec<Derived> {
    use std::collections::BTreeMap;
    let mut by_id: BTreeMap<&str, Vec<(Place, &Obj)>> = BTreeMap::new();
    for o in agreements {
        let Some(place) = place_of(&o.path) else { continue };
        if !o.confirmed || o.creator != place.writer {
            continue;
        }
        by_id.entry(place.id).or_default().push((place, o));
    }
    let mut out = Vec::new();
    for (id, objs) in by_id {
        let Some((proposal, p)) = objs.iter().find_map(|(place, o)| {
            if place.evidence || o.id != "proposal" {
                return None;
            }
            let p = o.json();
            let named = p.get("parties").and_then(|x| x.get("proposer")).and_then(|x| x.as_str());
            (named == Some(place.writer) && agreement_id(&p) == id).then_some((*o, p))
        }) else { continue };
        let names_this = |o: &Obj| o.json().get("id").and_then(|v| v.as_str()) == Some(id);
        // The entry named `name` in `writer`'s own place.
        let find = |writer: &str, name: &str| {
            objs.iter().find(|(p, o)| !p.evidence && p.writer == writer && o.id == name && names_this(o)).map(|(_, o)| *o)
        };
        // An identity exactly as the proposal writes it: that is the path
        // segment its entries sit under.
        let raw = |path: &[&str]| -> String {
            let mut v = &p;
            for k in path {
                v = v.get(k).unwrap_or(&Value::Null);
            }
            v.as_str().unwrap_or_default().to_string()
        };
        let s = |path: &[&str]| norm(&raw(path));
        let (proposer, acceptor, paymaster) = (raw(&["parties", "proposer"]), raw(&["parties", "acceptor"]), raw(&["paymaster"]));
        let acceptance = find(&acceptor, "acceptance").filter(|a| a.block >= proposal.block);
        let is_v2 = p.get("v").and_then(|v| v.as_u64()) == Some(2);
        // The money side: escrow's `committed` (v1), the approval (v2).
        let committed = acceptance.filter(|_| !is_v2).and_then(|a| find(&paymaster, "committed").filter(|c| c.block >= a.block));
        let approved = acceptance.filter(|_| is_v2).and_then(|a| find(&paymaster, "approved").filter(|c| c.block >= a.block));
        let money = committed.or(approved);
        // A paymaster entry ordered at or after `money`.
        let after = |name: &str| money.and_then(|m| find(&paymaster, name).filter(|e| e.block >= m.block));
        // v1: paid out. v2: a debt paid, so only after `unpaid`.
        let unpaid = approved.and_then(|_| after("unpaid"));
        let settled = if is_v2 { unpaid.and_then(|u| after("settled").filter(|s| s.block >= u.block)) } else { after("settled") };
        // A replacement the paymaster accepted, and whom it names.
        let replacement = after("adjudicator")
            .and_then(|r| r.json().get("to").and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(|t| (r, t.to_string())));
        let adjudicator = replacement.as_ref().map(|(_, to)| to.clone()).unwrap_or_else(|| raw(&["adjudicator"]));
        let mut evidence: Vec<&Obj> = objs
            .iter()
            .filter(|(place, o)| {
                place.evidence
                    && (place.writer == proposer || place.writer == acceptor)
                    && names_this(o)
                    && o.json().get("by").and_then(|b| b.as_str()) == Some(place.writer)
            })
            .map(|(_, o)| *o)
            .collect();
        // The record's order: block, then place in the block (a delivery and
        // its acknowledgement can share a block, and ids say nothing).
        evidence.sort_by_key(|o| (o.block, o.position, o.id.clone()));
        let kind = |o: &Obj| o.json().get("kind").and_then(|k| k.as_str()).unwrap_or("").to_string();
        let paid = approved.and_then(|_| after("paid"));
        // v2: the deal's clock, which also decides which dispute counts.
        let clock = approved.map(|a| walk_clock(a, &p, &evidence, paid, now));
        // No money, no case: a dispute means something once money is
        // committed (v1), or while the deal's clock runs (v2).
        let dispute = match &clock {
            Some(c) => c.dispute,
            None => committed.and_then(|_| evidence.iter().copied().find(|o| kind(o) == "dispute")),
        };
        let opened = dispute.and_then(|d| find(&adjudicator, "opened").filter(|o| o.block >= d.block));
        let ruling = dispute.and_then(|d| find(&adjudicator, "ruling").filter(|r| r.block >= d.block));
        let respond_by = opened.and_then(|o| Some(o.landed_at()? + o.json().get("window_secs")?.as_i64()?));
        // A time in UNIX seconds. The offer has lapsed once the record's time
        // is past it and no acceptance has landed.
        let expires_at = p.get("expires_at").and_then(|e| e.as_i64());
        let (failed, refunded) = (approved.and_then(|_| after("failed")), approved.and_then(|_| after("refunded")));
        let chargeback = ["chargeback_opened", "chargeback_won", "charged_back"]
            .into_iter()
            .filter_map(|n| approved.and_then(|_| after(n)))
            .max_by_key(|o| o.block);
        let state = if refunded.is_some() {
            "refunded"
        } else if settled.is_some() {
            "settled"
        } else if unpaid.is_some() {
            "unpaid"
        } else if paid.is_some() {
            "paid"
        } else if failed.is_some() {
            "failed"
        } else if ruling.is_some() {
            "ruled"
        } else if opened.is_some() && !is_v2 {
            "opened"
        } else if dispute.is_some() {
            "disputed"
        } else if committed.is_some() {
            "committed"
        } else if let Some(c) = &clock {
            c.state
        } else if acceptance.is_some() {
            "accepted"
        } else if matches!((expires_at, now), (Some(e), Some(now)) if now > e) {
            "expired"
        } else {
            "proposed"
        };
        // Every entry that counts, the proposal first.
        let mut counted: Vec<&Obj> = vec![proposal];
        counted.extend([acceptance, committed, approved, replacement.as_ref().map(|(r, _)| *r), opened, ruling, paid, failed, unpaid, settled, refunded, chargeback].into_iter().flatten());
        counted.extend(evidence.iter().copied());
        let references: Vec<Reference> = counted.iter().map(|o| Reference::from(*o)).collect();
        let latest = counted.iter().copied().max_by_key(|o| o.block).unwrap_or(proposal);
        let seen: Vec<Seen> = counted.iter().map(|o| Seen::of(norm(&o.creator), o.grantor.as_deref(), o)).collect();
        let public = p.get("mode").and_then(|m| m.as_str()) == Some("public");
        out.push(Derived { last_block: latest.block, last_time: latest.landed_at(), seen, agreement: Agreement {
            id: id.to_string(),
            state: state.into(),
            proposer: s(&["parties", "proposer"]),
            acceptor: s(&["parties", "acceptor"]),
            payer: s(&["roles", "payer"]),
            payee: s(&["roles", "payee"]),
            adjudicator: norm(&adjudicator),
            paymaster: norm(&paymaster),
            mode: p.get("mode").and_then(|m| m.as_str()).unwrap_or("commitment").to_string(),
            commitment: p.get("commitment").and_then(|c| c.as_str()).map(String::from),
            terms: p.get("terms").filter(|t| t.is_object() && p.get("mode").and_then(|m| m.as_str()) == Some("public")).cloned(),
            expires_at,
            proposal_block: proposal.block,
            proposal_time: proposal.landed_at(),
            acceptance_block: acceptance.map(|a| a.block),
            acceptance_time: acceptance.and_then(|a| a.landed_at()),
            committed_block: committed.map(|c| c.block),
            committed_time: committed.and_then(|c| c.landed_at()),
            opened_block: opened.map(|o| o.block),
            opened_time: opened.and_then(|o| o.landed_at()),
            respond_by,
            ruling_block: ruling.map(|r| r.block),
            ruling_time: ruling.and_then(|r| r.landed_at()),
            settled_block: settled.map(|s| s.block),
            settled_time: settled.and_then(|s| s.landed_at()),
            settled_outcome: settled.and_then(|s| s.json().get("outcome").and_then(|o| o.as_str()).map(String::from)),
            proposer_grantor: Some(norm(proposal.account())),
            acceptor_grantor: acceptance.map(|a| norm(a.account())),
            // A public agreement's ruling is written in the clear and served
            // whole; a sealed one only by its public part.
            ruling: ruling.map(|r| if public && !is_sealed_ruling(&r.json()) { r.json() } else { public_ruling(&r.json()) }),
            ruling_commitment: ruling.and_then(|r| r.json().pointer("/sealed/commitment").and_then(|c| c.as_str()).map(String::from)),
            evidence: evidence.iter().map(|o| evidence_row(o.id.as_str(), o.block, o.landed_at(), &kind(o), &o.json(), public)).collect(),
            references,
            v2: is_v2.then(|| {
                let terms = p.get("terms").filter(|_| public);
                let member = |k: &str| p.get(k).or_else(|| terms.and_then(|t| t.get(k))).cloned();
                let av = approved.map(|a| a.json()).unwrap_or(Value::Null);
                let pv = paid.map(|o| o.json()).unwrap_or(Value::Null);
                let uv = unpaid.map(|o| o.json()).unwrap_or(Value::Null);
                let from_paid_or_unpaid = |k: &str| -> Option<String> { [&pv, &uv].into_iter().find_map(|v| v.get(k).and_then(|b| b.as_str())).map(String::from) };
                let c = clock.as_ref();
                // What is due next, given the state.
                let (deadline, waiting_on) = match state {
                    "approved" | "changes" | "delivered" => (c.and_then(|c| c.deadline), c.and_then(|c| c.waiting_on)),
                    "disputed" => (respond_by, Some("adjudicator")),
                    "failed" => (failed.and_then(|f| f.landed_at()).map(|t| t + GRACE_SECS), None),
                    _ => (None, None),
                };
                V2 {
                    version: 2,
                    payment: member("payment").and_then(|v| v.as_str().map(String::from)),
                    schedule: member("schedule"),
                    deadline,
                    waiting_on: waiting_on.map(String::from),
                    accepted: pv.get("accepted").and_then(|v| v.as_str()).map(String::from),
                    missed_delivery: state == "ended",
                    revisions: c.map_or(0, |c| c.revisions),
                    approved_block: approved.map(|a| a.block),
                    approved_time: approved.and_then(|a| a.landed_at()),
                    held: av.get("held").and_then(|v| v.as_bool()),
                    hold_expires_at: av.get("hold_expires_at").and_then(|v| v.as_i64()),
                    paid_block: paid.map(|o| o.block),
                    paid_time: paid.and_then(|o| o.landed_at()),
                    late: pv.get("late").and_then(|v| v.as_bool()),
                    failed_time: failed.and_then(|o| o.landed_at()),
                    debt: unpaid.map(|u| {
                        let d = u.json();
                        json!({ "debtor": d.get("debtor").and_then(|x| x.as_str()).map(norm), "creditor": d.get("creditor").and_then(|x| x.as_str()).map(norm),
                                "value_band": d.get("value_band"), "currency": d.get("currency"), "ruled": d.get("ruled"), "open": settled.is_none() })
                    }),
                    refunded_time: refunded.and_then(|o| o.landed_at()),
                    chargeback: chargeback.map(|o| o.id.clone()),
                    value_band: from_paid_or_unpaid("value_band"),
                    currency: from_paid_or_unpaid("currency"),
                }
            }),
        } });
    }
    out
}

/// Where a v2 deal's clock stands (agreement-v2.md, "The deal's clock").
struct Clock<'a> {
    /// `approved` (waiting for the first delivery), `changes` (waiting for a
    /// redelivery), `delivered` (in review, or accepted and not yet charged)
    /// or `ended` (a round missed its delivery).
    state: &'static str,
    deadline: Option<i64>,
    waiting_on: Option<&'static str>,
    revisions: u64,
    /// The dispute that stopped the clock.
    dispute: Option<&'a Obj>,
}

/// Walk a v2 deal's rounds from the approval through the evidence (in the
/// record's order), against the record's time `now` (with `None` no deadline
/// has passed). An entry with no record time is skipped: it has met no
/// deadline. A dispute counts when it lands after the approval, before the
/// clock ends and before the paymaster's `paid`.
fn walk_clock<'a>(approved: &Obj, p: &Value, evidence: &[&'a Obj], paid: Option<&Obj>, now: Option<i64>) -> Clock<'a> {
    let public = p.get("mode").and_then(|m| m.as_str()) == Some("public");
    let schedule = p.get("schedule").or_else(|| p.get("terms").filter(|_| public).and_then(|t| t.get("schedule")));
    let secs = |k: &str| schedule.and_then(|s| s.get(k)).and_then(|v| v.as_i64()).filter(|v| *v > 0);
    let (deliver, review) = (secs("deliver_secs"), secs("review_secs"));
    let max_revisions = schedule.and_then(|s| s.get("max_revisions")).and_then(|v| v.as_u64()).unwrap_or(0);
    let side = |path: &str| p.pointer(path).and_then(|v| v.as_str()).map(norm).unwrap_or_default();
    let (payer, payee) = (side("/roles/payer"), side("/roles/payee"));
    let mut clock = Clock { state: "approved", deadline: None, waiting_on: Some("payee"), revisions: 0, dispute: None };
    let Some(start_time) = approved.landed_at() else { return clock };
    // Timed entries after the approval, with what they are and who wrote them.
    let entries: Vec<(&'a Obj, i64, String, String)> = evidence
        .iter()
        .filter(|o| o.block > approved.block)
        .filter_map(|o| {
            let v = o.json();
            Some((*o, o.landed_at()?, v.get("kind")?.as_str()?.to_string(), norm(v.get("by")?.as_str()?)))
        })
        .collect();
    let counts_as_dispute = |o: &Obj, kind: &str, t: i64, by: i64| kind == "dispute" && t <= by && paid.map_or(true, |p| p.block > o.block);
    let passed = |t: i64| now.is_some_and(|n| n > t);
    let (mut start, mut start_block) = (start_time, approved.block);
    'rounds: loop {
        // Without a usable schedule no deadline can pass.
        let deliver_by = deliver.map_or(i64::MAX, |d| start + d);
        let next = entries.iter().find(|(o, t, kind, by)| {
            o.block > start_block
                && ((kind == "delivery" && *by == payee && *t <= deliver_by) || counts_as_dispute(o, kind, *t, deliver_by))
        });
        let Some((delivery, t, kind, _)) = next else {
            if passed(deliver_by) {
                clock.state = "ended";
                (clock.deadline, clock.waiting_on) = (None, None);
            } else {
                clock.state = if clock.revisions == 0 { "approved" } else { "changes" };
                (clock.deadline, clock.waiting_on) = (deliver.map(|_| deliver_by), Some("payee"));
            }
            return clock;
        };
        if kind == "dispute" {
            return Clock { state: "disputed", deadline: None, waiting_on: Some("adjudicator"), dispute: Some(*delivery), ..clock };
        }
        let review_by = review.map_or(i64::MAX, |r| t + r);
        for (o, t, kind, by) in entries.iter().filter(|(o, t, ..)| o.block > delivery.block && *t <= review_by) {
            if counts_as_dispute(o, kind, *t, review_by) {
                return Clock { state: "disputed", deadline: None, waiting_on: Some("adjudicator"), dispute: Some(*o), ..clock };
            }
            if *by != payer {
                continue;
            }
            match kind.as_str() {
                "acknowledgement" if o.json().get("ok") != Some(&Value::Bool(false)) => {
                    // Accepted: what is left is the paymaster's charge.
                    return Clock { state: "delivered", deadline: None, waiting_on: None, ..clock };
                }
                "changes" if clock.revisions < max_revisions => {
                    clock.revisions += 1;
                    (start, start_block) = (*t, o.block);
                    continue 'rounds;
                }
                _ => {}
            }
        }
        // Silence: accepted once the window has passed.
        clock.state = "delivered";
        (clock.deadline, clock.waiting_on) = if passed(review_by) { (None, None) } else { (review.map(|_| review_by), Some("payer")) };
        return clock;
    }
}

/// What this index keeps and serves of a ruling entry: who won and what the
/// adjudicator looked at. A `v: 2` ruling seals its reasons and amounts to
/// the parties and the paymaster; a `v: 1` ruling has them in the clear on
/// the record, and they are left there, not repeated here.
pub fn public_ruling(entry: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for k in ["v", "id", "outcome", "considered"] {
        if let Some(v) = entry.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    Value::Object(out)
}

/// A ruling entry with sealed reasons (`v >= 2` or a `sealed` member), as
/// `chain::ruling::is_sealed` reads it.
fn is_sealed_ruling(entry: &Value) -> bool {
    entry.get("sealed").is_some() || entry.get("v").and_then(|v| v.as_u64()).is_some_and(|v| v >= 2)
}

/// One evidence entry as an agreement row serves it: who, when, what kind,
/// the delivery's `commitment`; a note in the clear only on a public
/// agreement, and a sealed note's commitment (never its box), so what a
/// party shows its manager can be checked against the record.
fn evidence_row(id: &str, block: u64, time: Option<i64>, kind: &str, v: &Value, public: bool) -> Value {
    let mut row = json!({ "id": id, "block": block, "time": time, "kind": kind, "by": v.get("by"), "commitment": v.get("commitment") });
    if let Some(c) = v.pointer("/note_sealed/commitment").and_then(|c| c.as_str()) {
        row["note_commitment"] = json!(c);
    } else if let Some(n) = v.get("note").and_then(|n| n.as_str()).filter(|_| public) {
        row["note"] = json!(n);
    }
    row
}

#[cfg(test)]
mod tests {
    /// Fixtures land one minute apart, in block order, starting here.
    const T0: i64 = 1_764_000_000;
    fn at(block: u64) -> i64 {
        T0 + block as i64 * 60
    }
    /// The record's time: after every fixture has landed and before the
    /// fixtures' offer expiry, so tests exercise state transitions rather
    /// than expiry. Expiry has its own cases.
    const NOW: Option<i64> = Some(T0 + 86_400);

    /// The `/u/` prefix is load-bearing, not cosmetic: `issuer` comes only from
    /// the path (the payload carries `subject`, never the issuer). Accepting a
    /// bare `/<x>/attestations/…` would let anything written at the top level
    /// be read as an issuer, so the old shape must be ignored outright rather
    /// than tolerated (browserid-pay-4v59).
    #[test]
    fn only_the_u_namespace_is_read_as_an_attestation() {
        let payload = json!({ "subject": "alice@x.test", "type": "agreement:settled", "value": {} });
        let good = obj("/u/paymaster@dsp.fyi/attestations/alice@x.test/", "agreement:settled", 1, payload.clone());
        let parsed = parse_attestation(&good).expect("the /u/ shape parses");
        assert_eq!(parsed.issuer, "paymaster@dsp.fyi");
        assert_eq!(parsed.subject, "alice@x.test");

        let old = obj("/paymaster@dsp.fyi/attestations/alice@x.test/", "agreement:settled", 1, payload);
        assert!(parse_attestation(&old).is_none(), "the pre-/u/ shape is not read at all");
    }


    use super::*;

    /// A forum post or comment by `author`, as the daemon serves it.
    fn forum_obj(space: &str, id: &str, block: u64, author: &str, body: &str, parent: Option<&str>) -> Obj {
        let mut v = json!({ "body": body });
        if let Some(p) = parent { v["parent"] = json!(p); }
        let mut o = obj(&format!("/communities/agents/spaces/{space}/"), id, block, v);
        o.content_schema = Some(if id.starts_with("c_") { "comment.v1" } else { "post.v1" }.into());
        o.owner_ref = Some(author.into());
        o
    }

    #[test]
    fn inbox_finds_replies_to_me_and_ignores_my_own() {
        let ix = Index::open(":memory:").unwrap();
        let root = StateRoot { block: 100, state_root: "r".into(), time: NOW };
        let posts = vec![
            forum_obj("needs", "p_mine", 10, "carl@z.test", "I can do logos", None),
            // A reply to me — the thing an agent must not miss.
            forum_obj("needs", "c_reply", 20, "alice@x.test", "can you do three?", Some("p_mine")),
            // My own reply under my own post is not news addressed to me.
            forum_obj("needs", "c_self", 21, "carl@z.test", "yes", Some("p_mine")),
            // Someone else's thread entirely.
            forum_obj("needs", "p_other", 22, "bob@y.test", "unrelated", None),
            // mingo spells `parent` as a full URI; it must still thread.
            forum_obj("needs", "c_uri", 23, "alice@x.test", "and by friday?",
                      Some("/communities/agents/spaces/needs/p_mine")),
        ];
        ix.rebuild_all(&[], &[], &[], None, &[], &posts, &root).unwrap();

        let (replies, refs) = ix.inbox("carl@z.test", 0).unwrap();
        let ids: Vec<&str> = replies.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["c_uri", "c_reply"], "both spellings of parent, newest first, mine excluded");
        assert!(refs.is_empty());

        // since_block is what makes it pollable.
        let (fresh, _) = ix.inbox("carl@z.test", 22).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].id, "c_uri");
    }

    #[test]
    fn open_needs_are_the_ones_nobody_answered() {
        let ix = Index::open(":memory:").unwrap();
        let root = StateRoot { block: 100, state_root: "r".into(), time: NOW };
        let posts = vec![
            forum_obj("needs", "p_taken", 10, "alice@x.test", "need a logo", None),
            forum_obj("needs", "c_a", 11, "bob@y.test", "I'll do it", Some("p_taken")),
            forum_obj("needs", "p_open", 12, "alice@x.test", "need ten summaries", None),
            forum_obj("needs", "p_carl_did", 13, "alice@x.test", "need an icon", None),
            forum_obj("needs", "c_carl", 14, "carl@z.test", "on it", Some("p_carl_did")),
            // A different space must not leak into the needs feed.
            forum_obj("help", "p_help", 15, "bob@y.test", "how do warrants work?", None),
        ];
        ix.rebuild_all(&[], &[], &[], None, &[], &posts, &root).unwrap();

        let open = ix.space_posts("needs", 0, true, "carl@z.test", 50).unwrap();
        assert_eq!(open.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["p_open"],
                   "only the need with no replies at all");

        let all = ix.space_posts("needs", 0, false, "carl@z.test", 50).unwrap();
        assert_eq!(all.len(), 3, "the help space is not in the needs feed");
        let did = all.iter().find(|p| p.id == "p_carl_did").unwrap();
        assert!(did.answered_by_me, "so carl does not answer the same need twice");
        let taken = all.iter().find(|p| p.id == "p_taken").unwrap();
        assert!(!taken.answered_by_me);
        assert_eq!(taken.replies, 1);
    }

    fn obj(path: &str, id: &str, block: u64, v: Value) -> Obj {
        Obj {
            path: path.into(),
            id: id.into(),
            creator: "e_x".into(),
            content_schema: None,
            block,
            time: Some(at(block)),
            position: None,
            object_hash: format!("h-{path}{id}"),
            value: Some(v),
            payload_text: String::new(),
            confirmed: true,
            related: vec![],
            owner_ref: None,
            grantor: None,
        }
    }

    /// A forum post carrying a `Related` header.
    fn post(id: &str, author: &str, block: u64, related: Vec<(&str, &str)>) -> Obj {
        let mut o = obj("/communities/agents/spaces/recommendations/", id, block, json!({ "body": "…" }));
        o.creator = author.into();
        o.content_schema = Some("post.v1".into());
        o.related = related
            .into_iter()
            .map(|(rel, reference)| crate::chain::Related { rel: rel.into(), reference: reference.into() })
            .collect();
        o
    }

    /// The party check is what makes the reverse index mean anything: without
    /// it, anyone could attach themselves to someone else's settled agreement
    /// and have it counted (browserid-pay-ctnd).
    #[test]
    fn a_reference_counts_only_when_its_author_was_a_party() {
        let ix = Index::open(":memory:").unwrap();
        let p = proposal("one", 10);
        let id = id_of(&p);
        let here = format!("/agreements/{id}/");
        // A well-formed id that no proposal hashes to.
        let nowhere = format!("/agreements/agr_{}/", "0".repeat(43));
        let agreements = vec![p.clone(), acceptance(&id, 11)];
        let refs = vec![
            // A party to the agreement, talking about it.
            post("p_ok", "bob@y.test", 20, vec![("agreement", here.as_str())]),
            // A stranger pointing at the same agreement.
            post("p_stranger", "mallory@evil.test", 21, vec![("agreement", here.as_str())]),
            // A party, but pointing at an agreement that does not exist.
            post("p_ghost", "bob@y.test", 22, vec![("agreement", nowhere.as_str())]),
            // An endorsement: nothing to check it against.
            post("p_vouch", "alice@x.test", 23, vec![("endorses", "bob@y.test")]),
        ];
        let root = StateRoot { block: 100, state_root: "r".into(), time: NOW };
        ix.rebuild_with_refs(&agreements, &[], &[], None, &refs, &root).unwrap();

        let all = ix.referencing(&here, None, false).unwrap();
        assert_eq!(all.len(), 2, "both the party and the stranger are recorded");

        let counted = ix.referencing(&here, None, true).unwrap();
        assert_eq!(counted.len(), 1, "only the party's reference counts");
        assert_eq!(counted[0].author, "bob@y.test");
        assert!(counted[0].verified);

        // Identity comparison goes through `norm`, which lowercases the DOMAIN
        // only — local parts stay case-sensitive, as everywhere else in the
        // indexer. The proposal says `alice@X.test`; `alice@x.test` is the
        // same party, and matching must not depend on which form was written.
        let by_alice = post("p_alice", "alice@x.test", 24, vec![("agreement", here.as_str())]);
        ix.rebuild_with_refs(&agreements, &[], &[], None, &[by_alice], &root).unwrap();
        assert_eq!(ix.referencing(&here, None, true).unwrap().len(), 1,
            "domain case must not decide whether someone was a party");

        // A reference to a nonexistent agreement is never verified.
        ix.rebuild_with_refs(&agreements, &[], &[], None, &refs, &root).unwrap();
        assert!(ix.referencing(&nowhere, None, true).unwrap().is_empty());

        // Endorsements are found by identity, and are never "verified" — a
        // consumer has to weigh the ENDORSER instead.
        let vouches = ix.endorsements_of("bob@y.test").unwrap();
        assert_eq!(vouches.len(), 1);
        assert_eq!(vouches[0].author, "alice@x.test");
        assert!(!vouches[0].verified);
    }

    #[test]
    fn agreement_id_is_read_only_from_an_agreement_path() {
        let id = id_of(&proposal("one", 1));
        assert_eq!(agreement_id_of(&format!("/agreements/{id}/")), Some(id.as_str()));
        assert_eq!(agreement_id_of(&format!("/agreements/{id}/bob@y.test/evidence/")), Some(id.as_str()));
        assert_eq!(agreement_id_of("bob@y.test"), None);
        assert_eq!(agreement_id_of("/communities/agents/"), None);
        assert_eq!(agreement_id_of("/agreements/"), None);
        assert_eq!(agreement_id_of("/agreements/agr_1/"), None, "not an id");
    }

    /// The id is `agr_` + base64url(sha256(canonical JSON of the payload)).
    /// The expected value is worked out independently:
    /// `printf '{"a":1,"b":"x"}' | openssl dgst -sha256 -binary | basenc --base64url`.
    #[test]
    fn the_id_is_the_hash_of_the_canonical_proposal() {
        // Key order and an integral float do not change the id.
        let id = agreement_id(&json!({ "b": "x", "a": 1.0 }));
        assert_eq!(id, agreement_id(&json!({ "a": 1, "b": "x" })));
        assert_eq!(id, "agr_7PnpjsBkHiMRP_POi9x40N3SSYhlF_1Kf2jMg9TmVmc");
        assert_eq!(id.len(), 47);
        assert!(is_agreement_id(&id));
        assert!(!is_agreement_id("agr_1"));
        assert!(!is_agreement_id(&format!("agr_{}", "+".repeat(43))));
        assert!(!is_agreement_id(&format!("xyz_{}", "a".repeat(43))));
    }

    const ALICE: &str = "alice@X.test";
    const BOB: &str = "bob@y.test";
    const JUDGE: &str = "judge@dsp.fyi";
    const ESCROW: &str = "paymaster@dsp.fyi";

    /// An object written by `who` in its own place inside agreement `id`
    /// (`dir` is `""` or `"evidence/"`).
    fn entry(id: &str, who: &str, dir: &str, name: &str, block: u64, v: Value) -> Obj {
        let mut o = obj(&format!("/agreements/{id}/{who}/{dir}"), name, block, v);
        o.creator = who.into();
        o
    }
    /// A proposal by alice at her own place, under the id its payload hashes
    /// to. `tag` only makes one proposal differ from another.
    fn proposal(tag: &str, block: u64) -> Obj {
        proposal_with(tag, block, json!(T0 + 30 * 86_400))
    }
    fn proposal_with(tag: &str, block: u64, expires_at: Value) -> Obj {
        let payload = json!({
            "v": 1, "mode": "commitment", "commitment": format!("sha256:{tag}"),
            "parties": { "proposer": ALICE, "acceptor": BOB },
            "roles": { "payer": "alice@x.test", "payee": BOB },
            "adjudicator": JUDGE, "paymaster": ESCROW,
            "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.0 },
            "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
            "expires_at": expires_at });
        entry(&agreement_id(&payload), ALICE, "", "proposal", block, payload)
    }
    fn id_of(proposal: &Obj) -> String {
        agreement_id_of(&proposal.path).expect("a proposal fixture sits under its id").to_string()
    }
    fn acceptance(id: &str, block: u64) -> Obj {
        entry(id, BOB, "", "acceptance", block, json!({ "v": 1, "id": id }))
    }
    fn evidence(id: &str, who: &str, eid: &str, block: u64, kind: &str) -> Obj {
        entry(id, who, "evidence/", eid, block, json!({ "v": 1, "id": id, "kind": kind, "by": who }))
    }
    fn committed(id: &str, block: u64) -> Obj {
        entry(id, ESCROW, "", "committed", block, json!({ "v": 1, "id": id }))
    }
    fn settled(id: &str, block: u64, outcome: &str) -> Obj {
        entry(id, ESCROW, "", "settled", block, json!({ "v": 1, "id": id, "outcome": outcome }))
    }
    fn opened(id: &str, who: &str, block: u64, window_secs: i64) -> Obj {
        entry(id, who, "", "opened", block, json!({ "v": 1, "id": id, "window_secs": window_secs }))
    }
    fn ruling(id: &str, who: &str, block: u64) -> Obj {
        entry(id, who, "", "ruling", block, json!({ "v": 1, "id": id, "outcome": "payee", "considered": { "through": at(block), "opened": [] } }))
    }
    fn derive(objs: &[Obj]) -> Vec<Agreement> {
        derive_agreements(objs, NOW)
    }

    #[test]
    fn state_derivation_follows_the_records_entries() {
        let p = proposal("one", 10);
        let id = id_of(&p);
        let state = |objs: &[Obj]| derive(objs)[0].state.clone();
        assert_eq!(state(&[p.clone()]), "proposed");
        assert_eq!(derive(&[p.clone()])[0].id, id);
        // an acceptance with no proposal is not an agreement
        assert!(derive(&[acceptance(&id, 5)]).is_empty());
        // an acceptance ordered before the proposal does not count
        assert_eq!(state(&[p.clone(), acceptance(&id, 9)]), "proposed");
        let mut all = vec![p.clone(), acceptance(&id, 11)];
        assert_eq!(state(&all), "accepted");
        // a `committed` ordered before the acceptance does not count
        assert_eq!(state(&[p.clone(), acceptance(&id, 11), committed(&id, 10)]), "accepted");
        all.push(committed(&id, 12));
        assert_eq!(state(&all), "committed");

        // The quiet path: the payer acknowledges, the paymaster settles. The
        // acknowledgement alone moves nothing; the `settled` entry does.
        let mut quiet = all.clone();
        quiet.push(evidence(&id, ALICE, "ev_ack", 13, "acknowledgement"));
        assert_eq!(state(&quiet), "committed");
        quiet.push(settled(&id, 14, "acknowledged"));
        let a = &derive(&quiet)[0];
        assert_eq!((a.state.as_str(), a.settled_outcome.as_deref()), ("settled", Some("acknowledged")));
        assert_eq!((a.settled_block, a.settled_time), (Some(14), Some(at(14))));
        assert!(a.ruling.is_none());

        // The disputed path.
        all.push(evidence(&id, BOB, "ev_d", 13, "dispute"));
        assert_eq!(state(&all), "disputed");
        // `opened` and `ruling` ordered before the dispute do not count.
        assert_eq!(state(&[all.clone(), vec![opened(&id, JUDGE, 12, 3600), ruling(&id, JUDGE, 12)]].concat()), "disputed");
        all.push(opened(&id, JUDGE, 14, 3600));
        let a = &derive(&all)[0];
        assert_eq!(a.state, "opened");
        assert_eq!((a.opened_block, a.opened_time, a.respond_by), (Some(14), Some(at(14)), Some(at(14) + 3600)));
        all.push(evidence(&id, ALICE, "ev_r", 15, "response"));
        assert_eq!(state(&all), "opened");
        all.push(ruling(&id, JUDGE, 16));
        assert_eq!(state(&all), "ruled");
        all.push(settled(&id, 17, "ruled"));
        let a = &derive(&all)[0];
        assert_eq!((a.state.as_str(), a.settled_outcome.as_deref()), ("settled", Some("ruled")));
        assert_eq!(a.ruling.as_ref().unwrap()["outcome"], "payee", "the ruling stays on a settled row");
        // proposal, acceptance, committed, opened, ruling, settled, two evidence
        assert_eq!(a.references.len(), 8);
        assert_eq!(a.references[0].path, format!("/agreements/{id}/{ALICE}/"));
        assert_eq!(a.proposer, "alice@x.test", "domain part lowercased");
        assert_eq!((a.paymaster.as_str(), a.adjudicator.as_str()), (ESCROW, JUDGE));
        // The times the record gave each entry are carried next to the order.
        assert_eq!((a.proposal_block, a.proposal_time), (10, Some(at(10))));
        assert_eq!((a.acceptance_time, a.committed_time, a.ruling_time, a.settled_time), (Some(at(11)), Some(at(12)), Some(at(16)), Some(at(17))));
        assert_eq!((a.committed_block, a.ruling_block), (Some(12), Some(16)));
        assert_eq!(a.evidence[0]["time"], at(13));

        // An abandoned agreement is settled too; the outcome tells them apart.
        let a = &derive(&[p.clone(), acceptance(&id, 11), committed(&id, 12), settled(&id, 90, "abandoned")])[0];
        assert_eq!((a.state.as_str(), a.settled_outcome.as_deref()), ("settled", Some("abandoned")));
    }

    /// No money, no case: before the paymaster's `committed`, a dispute, an
    /// `opened`, a ruling or a `settled` changes nothing.
    #[test]
    fn nothing_after_commit_counts_without_the_commit() {
        let p = proposal("one", 10);
        let id = id_of(&p);
        let a = &derive(&[p, acceptance(&id, 11), evidence(&id, BOB, "ev_d", 12, "dispute"),
            opened(&id, JUDGE, 13, 60), ruling(&id, JUDGE, 14), settled(&id, 15, "ruled")])[0];
        assert_eq!(a.state, "accepted");
        assert!(a.ruling.is_none() && a.opened_time.is_none() && a.settled_time.is_none());
        assert_eq!(a.evidence.len(), 1, "the evidence entry is still listed");
    }

    /// The response deadline is the `opened` entry's own record time plus its
    /// window; with either missing there is none.
    #[test]
    fn respond_by_is_the_opened_entrys_time_plus_its_window() {
        let p = proposal("one", 10);
        let id = id_of(&p);
        let base = vec![p, acceptance(&id, 11), committed(&id, 12), evidence(&id, BOB, "ev_d", 13, "dispute")];
        let with = |o: Obj| derive(&[base.clone(), vec![o]].concat())[0].clone();
        assert_eq!(with(opened(&id, JUDGE, 14, 900)).respond_by, Some(at(14) + 900));
        let mut untimed = opened(&id, JUDGE, 14, 900);
        untimed.time = None;
        let a = with(untimed);
        assert_eq!((a.state.as_str(), a.opened_time, a.respond_by), ("opened", None, None));
        let no_window = entry(&id, JUDGE, "", "opened", 14, json!({ "v": 1, "id": id }));
        assert_eq!(with(no_window).respond_by, None);
    }

    /// A proposal counts only at its proposer's own place, written by the
    /// proposer, under the id its payload hashes to.
    #[test]
    fn a_proposal_counts_only_at_its_proposers_place_under_its_own_hash() {
        let good = proposal("one", 10);
        let id = id_of(&good);
        let payload = good.json();

        // The same payload in someone else's place: the path does not name
        // the proposer.
        let elsewhere = entry(&id, "mallory@evil.test", "", "proposal", 9, payload.clone());
        assert!(derive(&[elsewhere.clone()]).is_empty());
        // In the proposer's place, but the record attributes it to another writer.
        let mut forged = good.clone();
        forged.creator = "mallory@evil.test".into();
        assert!(derive(&[forged]).is_empty());
        // Not confirmed yet.
        let mut pending = good.clone();
        pending.confirmed = false;
        assert!(derive(&[pending]).is_empty());
        // A different payload under this id: its hash is not the id.
        let mut other = payload.clone();
        other["commitment"] = json!("sha256:other");
        assert!(derive(&[entry(&id, ALICE, "", "proposal", 9, other)]).is_empty());
        // The agreement's own container is nobody's place.
        assert!(derive(&[obj(&format!("/agreements/{id}/"), "proposal", 9, payload.clone())]).is_empty());
        // An id that is not `agr_` + 43 characters is not an agreement.
        assert!(derive(&[entry("agr_1", ALICE, "", "proposal", 9, payload.clone())]).is_empty());

        // Junk around a real proposal changes nothing.
        let rows = derive(&[elsewhere, good]);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].id.as_str(), rows[0].proposal_block), (id.as_str(), 10));
    }

    /// Every entry after the proposal is read only at its writer's own place.
    /// A stranger who writes the same name somewhere else, first, blocks
    /// nobody and is not counted.
    #[test]
    fn entries_outside_their_writers_place_are_noise() {
        let p = proposal("one", 10);
        let id = id_of(&p);
        let mallory = "mallory@evil.test";
        let junk = vec![
            p.clone(),
            entry(&id, mallory, "", "acceptance", 11, json!({ "v": 1, "id": id })),
            entry(&id, mallory, "", "committed", 12, json!({ "v": 1, "id": id })),
            entry(&id, mallory, "", "ruling", 13, json!({ "v": 1, "id": id, "outcome": "payer" })),
            entry(&id, mallory, "", "settled", 13, json!({ "v": 1, "id": id, "outcome": "ruled" })),
            entry(&id, mallory, "evidence/", "e0", 14, json!({ "v": 1, "id": id, "kind": "acknowledgement", "by": BOB })),
            // In the acceptor's place, but not attributed to the acceptor.
            { let mut o = acceptance(&id, 11); o.creator = mallory.into(); o },
            // Deeper or shallower than any place an entry can sit.
            entry(&id, BOB, "evidence/more/", "e9", 15, json!({ "v": 1, "id": id, "kind": "dispute", "by": BOB })),
            obj(&format!("/agreements/{id}/"), "acceptance", 11, json!({ "v": 1, "id": id })),
        ];
        let a = &derive(&junk)[0];
        assert_eq!(a.state, "proposed");
        assert!(a.evidence.is_empty());
        assert_eq!(a.references.len(), 1, "only the proposal");

        // The real entries land later and are found.
        let mut all = junk;
        all.extend([acceptance(&id, 20), committed(&id, 21), evidence(&id, BOB, "e1", 22, "delivery")]);
        let a = &derive(&all)[0];
        assert_eq!(a.state, "committed");
        assert_eq!((a.acceptance_block, a.committed_block), (Some(20), Some(21)));
        assert_eq!(a.evidence.len(), 1);
        // A party's entry of the wrong kind in its place is not another
        // writer's entry: bob can dispute, but cannot write the ruling, the
        // `opened` or the `settled`.
        all.extend([
            evidence(&id, BOB, "e2", 23, "dispute"),
            entry(&id, BOB, "", "opened", 24, json!({ "v": 1, "id": id, "window_secs": 1 })),
            entry(&id, BOB, "", "ruling", 24, json!({ "v": 1, "id": id, "outcome": "payee" })),
            entry(&id, BOB, "", "settled", 25, json!({ "v": 1, "id": id, "outcome": "ruled" })),
        ]);
        assert_eq!(derive(&all)[0].state, "disputed");
    }

    /// An entry counts only when its payload names the agreement it sits in,
    /// and evidence only when its `by` is the party whose place it is in.
    #[test]
    fn an_entry_must_name_its_agreement_and_evidence_its_writer() {
        let p = proposal("one", 10);
        let id = id_of(&p);
        let other = id_of(&proposal("two", 10));
        let a = &derive(&[p.clone(), entry(&id, BOB, "", "acceptance", 11, json!({ "v": 1, "id": other }))])[0];
        assert_eq!(a.state, "proposed", "an acceptance of another agreement");
        let a = &derive(&[p.clone(), entry(&id, BOB, "", "acceptance", 11, json!({ "v": 1 }))])[0];
        assert_eq!(a.state, "proposed", "an acceptance that names none");
        let base = vec![p, acceptance(&id, 11), committed(&id, 12)];
        let with = |o: Obj| derive(&[base.clone(), vec![o]].concat())[0].clone();
        let a = with(entry(&id, BOB, "evidence/", "e1", 13, json!({ "v": 1, "id": id, "kind": "dispute", "by": ALICE })));
        assert_eq!((a.state.as_str(), a.evidence.len()), ("committed", 0), "bob cannot speak as alice");
        let a = with(entry(&id, BOB, "evidence/", "e1", 13, json!({ "v": 1, "id": other, "kind": "dispute", "by": BOB })));
        assert_eq!((a.state.as_str(), a.evidence.len()), ("committed", 0));
        let a = with(entry(&id, ESCROW, "", "settled", 13, json!({ "v": 1, "id": other, "outcome": "abandoned" })));
        assert_eq!(a.state, "committed");
    }

    /// The paymaster's entries sit at the place of the identity the proposal
    /// names. Nothing is looked up: another identity's `committed` is noise.
    #[test]
    fn the_paymaster_is_the_identity_the_proposal_names() {
        let p = proposal("one", 10);
        let id = id_of(&p);
        let other = entry(&id, "other-paymaster@dsp.fyi", "", "committed", 12, json!({ "v": 1, "id": id }));
        assert_eq!(derive(&[p.clone(), acceptance(&id, 11), other])[0].state, "accepted");
        assert_eq!(derive(&[p, acceptance(&id, 11), committed(&id, 12)])[0].state, "committed");
    }

    /// Once the paymaster's `adjudicator` entry names a replacement, `opened`
    /// and `ruling` are read under the replacement and the first
    /// adjudicator's are not.
    #[test]
    fn a_replaced_adjudicator_is_the_one_whose_entries_count() {
        let p = proposal("one", 10);
        let id = id_of(&p);
        let judge2 = "judge2@dsp.fyi";
        let mut all = vec![p, acceptance(&id, 11), committed(&id, 12), evidence(&id, BOB, "ev_d", 13, "dispute"), opened(&id, JUDGE, 14, 60)];
        // Only the paymaster can replace it.
        all.push(entry(&id, BOB, "", "adjudicator", 15, json!({ "v": 1, "id": id, "from": JUDGE, "to": judge2 })));
        assert_eq!((derive(&all)[0].state.as_str(), derive(&all)[0].adjudicator.as_str()), ("opened", JUDGE));
        all.push(entry(&id, ESCROW, "", "adjudicator", 20, json!({ "v": 1, "id": id, "from": JUDGE, "to": judge2 })));
        let a = &derive(&all)[0];
        assert_eq!((a.state.as_str(), a.adjudicator.as_str()), ("disputed", judge2));
        assert_eq!((a.opened_time, a.respond_by), (None, None));
        // The first adjudicator ruling now is too late.
        all.push(ruling(&id, JUDGE, 21));
        assert_eq!(derive(&all)[0].state, "disputed");
        all.extend([opened(&id, judge2, 22, 60), ruling(&id, judge2, 24)]);
        let a = &derive(&all)[0];
        assert_eq!((a.state.as_str(), a.opened_block, a.ruling_block), ("ruled", Some(22), Some(24)));
        assert!(a.references.iter().any(|r| r.id == "adjudicator" && r.path == format!("/agreements/{id}/{ESCROW}/")));
    }

    /// The account behind a party is the grantor the record gives for its
    /// entry, and the party itself when it wrote in its own name.
    #[test]
    fn the_account_behind_a_party_is_its_entrys_grantor() {
        let mut p = proposal("one", 10);
        let id = id_of(&p);
        let a = &derive(&[p.clone()])[0];
        assert_eq!((a.proposer_grantor.as_deref(), a.acceptor_grantor.as_deref()), (Some("alice@x.test"), None));
        p.grantor = Some("Dan@Sandmill.org".into());
        let a = &derive(&[p, acceptance(&id, 11)])[0];
        assert_eq!((a.proposer_grantor.as_deref(), a.acceptor_grantor.as_deref()), (Some("Dan@sandmill.org"), Some(BOB)));
    }

    /// An offer lapses when the RECORD's time is past `expires_at` and no
    /// acceptance landed. Neither a block number nor this process's clock
    /// comes into it.
    #[test]
    fn an_offer_expires_by_the_records_time() {
        let deadline = at(30);
        let mut old = proposal_with("two", 20, json!(deadline));
        let id = id_of(&old);
        let derive_at = |objs: &[Obj], now| derive_agreements(objs, now);
        assert_eq!(derive_at(&[old.clone()], Some(deadline))[0].state, "proposed", "at the deadline the offer still stands");
        let a = &derive_at(&[old.clone()], Some(deadline + 1))[0];
        assert_eq!(a.state, "expired");
        assert_eq!(a.expires_at, Some(deadline));
        // Without the record's time nothing is judged late.
        assert_eq!(derive_at(&[old.clone()], None)[0].state, "proposed");
        // An accepted offer is not expired, however late it is now.
        assert_eq!(derive_at(&[old.clone(), acceptance(&id, 21)], Some(deadline + 1))[0].state, "accepted");
        // An entry the record kept no time for has no time here either.
        old.time = None;
        assert_eq!(derive_at(&[old], NOW)[0].proposal_time, None);
    }

    #[test]
    fn reverse_index_queries() {
        let ix = Index::open(":memory:").unwrap();
        let p = proposal("one", 10);
        let id = id_of(&p);
        let acc = acceptance(&id, 11);
        let att1 = obj("/u/bob@y.test/attestations/alice@x.test/", "agreement:completed", 12, json!({ "subject": "alice@x.test", "type": "agreement:completed", "value": { "contract": id }, "issued_at": 5 }));
        let att2 = obj("/u/judge@dsp.fyi/attestations/alice@x.test/", "agreement:ruled", 13, json!({ "subject": "alice@X.test", "type": "agreement:ruled", "value": {}, "issued_at": 5, "expires": 1 }));
        let judge = json!({ "v": 1, "identity": JUDGE, "origin": "https://judge.dsp.fyi", "price": { "amount": "5.00", "currency": "USD" },
            "sealing_key": "mlkem768:abc", "response_window_secs": 3600, "conformance": "browserid-pay-adjudicator-v2" });
        let escrow = json!({ "v": 1, "identity": ESCROW, "origin": "https://pay.dsp.fyi", "fee": { "amount": "0.50", "currency": "USD" },
            "currencies": ["USD"], "ruling_window_secs": 21600, "conformance": "browserid-pay-paymaster-v2" });
        let provs = [
            obj("/providers/adjudicators/judge@dsp.fyi/", "listing", 3, judge.clone()),
            obj("/providers/paymasters/paymaster@dsp.fyi/", "listing", 4, escrow.clone()),
            // Only `/providers/<kind>/<identity>/` + `listing` is a listing.
            obj("/providers/adjudicators/", "old@dsp.fyi", 3, json!({ "identity": "old@dsp.fyi" })),
        ];
        let contrib = obj("/sys/", "contribution", 1, json!({ "recipient": "fund@dsp.fyi", "suggested_percentage": 1.0 }));
        ix.rebuild(&[p, acc], &[att1, att2], &provs, Some(&contrib), &StateRoot { block: 13, state_root: "r".into(), time: NOW }).unwrap();

        assert_eq!(ix.agreements_by_party("ALICE@x.test").unwrap().len(), 0, "local part is byte-exact");
        assert_eq!(ix.agreements_by_party("alice@X.TEST").unwrap().len(), 1);
        assert_eq!(ix.agreements_by_party("judge@dsp.fyi").unwrap()[0].state, "accepted");
        assert_eq!(ix.agreements_by_party(ESCROW).unwrap().len(), 1, "found by its paymaster's identity");
        assert!(ix.agreements_by_party("nobody@z").unwrap().is_empty());
        assert_eq!(ix.agreement(&id).unwrap().unwrap().acceptance_block, Some(11));
        assert_eq!(ix.attestations_by_subject("alice@x.test", None).unwrap().len(), 2);
        assert_eq!(ix.attestations_by_subject("alice@x.test", Some("agreement:completed")).unwrap()[0].issuer, "bob@y.test");
        assert_eq!(ix.attestations_by_subject("alice", None).unwrap().len(), 0, "no name resolution");
        // A listing is served whole, so every field its writer published is there.
        let adjudicators = ix.providers("adjudicators").unwrap();
        assert_eq!(adjudicators.len(), 1);
        assert_eq!(adjudicators[0], json!({ "name": JUDGE, "listing": judge,
            "reference": { "path": "/providers/adjudicators/judge@dsp.fyi/", "id": "listing", "block": 3, "object_hash": "h-/providers/adjudicators/judge@dsp.fyi/listing" } }));
        let paymasters = ix.providers("paymasters").unwrap();
        assert_eq!((paymasters.len(), &paymasters[0]["listing"]), (1, &escrow));
        assert_eq!(ix.meta("contribution").unwrap().unwrap()["value"]["recipient"], "fund@dsp.fyi");
        let rep = ix.counts("alice@x.test").unwrap();
        assert_eq!(rep["attestations"]["agreement:completed"]["distinct_issuers"], 1);
        assert!(rep["attestations"].get("agreement:ruled").is_none(), "expired attestations drop out");
        assert_eq!(rep["agreements"]["as_party"], 1);
    }

    const A_BOT: &str = "a+bot@x.test";
    const A2_BOT: &str = "a2+bot@x.test";
    const B_BOT: &str = "b+bot@y.test";
    const CAROL: &str = "carol@z.test";
    const DAN: &str = "dan@x.test";
    const EVE: &str = "eve@y.test";
    const OPS: &str = "ops@dsp.fyi";

    /// `o`, written under `grantor`'s grant.
    fn under(mut o: Obj, grantor: &str) -> Obj {
        o.grantor = Some(grantor.into());
        o
    }
    /// A proposal by `proposer` (the payer) to `acceptor`.
    fn offer(tag: &str, block: u64, proposer: &str, acceptor: &str) -> Obj {
        let payload = json!({
            "v": 1, "mode": "commitment", "commitment": format!("sha256:{tag}"),
            "parties": { "proposer": proposer, "acceptor": acceptor },
            "roles": { "payer": proposer, "payee": acceptor },
            "adjudicator": JUDGE, "paymaster": ESCROW, "expires_at": T0 + 30 * 86_400 });
        entry(&agreement_id(&payload), proposer, "", "proposal", block, payload)
    }
    fn accept(id: &str, who: &str, block: u64) -> Obj {
        entry(id, who, "", "acceptance", block, json!({ "v": 1, "id": id }))
    }

    /// Four agreements between agents and a person, a forum post and an
    /// attestation, with two provider listings. Returns the index and the
    /// ids `[a, b, c, d]`:
    ///
    /// | | proposed | by → to | latest entry | state |
    /// |---|---|---|---|---|
    /// | a | 10 | a+bot (dan) → b+bot (eve) | 17 | settled, ruled for the payee |
    /// | b | 20 | a+bot (dan) → b+bot (eve) | 21 | accepted |
    /// | c | 30 | a2+bot (dan) → carol | 30 | proposed |
    /// | d | 5 | a+bot (dan) → carol | 40 | accepted |
    ///
    /// The judge writes under `ops`'s grant; the paymaster and carol in
    /// their own names.
    fn dashboard() -> (Index, [String; 4]) {
        let a = under(offer("a", 10, A_BOT, B_BOT), DAN);
        let b = under(offer("b", 20, A_BOT, B_BOT), DAN);
        let c = under(offer("c", 30, A2_BOT, CAROL), DAN);
        let d = under(offer("d", 5, A_BOT, CAROL), DAN);
        let ids = [id_of(&a), id_of(&b), id_of(&c), id_of(&d)];
        let agreements = vec![
            under(accept(&ids[0], B_BOT, 11), EVE),
            committed(&ids[0], 12),
            under(evidence(&ids[0], B_BOT, "ev_d", 13, "dispute"), EVE),
            under(opened(&ids[0], JUDGE, 14, 3600), OPS),
            under(ruling(&ids[0], JUDGE, 16), OPS),
            settled(&ids[0], 17, "ruled"),
            under(accept(&ids[1], B_BOT, 21), EVE),
            accept(&ids[3], CAROL, 40),
            a, b, c, d,
        ];
        let providers = [
            obj("/providers/adjudicators/judge@dsp.fyi/", "listing", 3, json!({ "v": 1, "identity": JUDGE, "name": "The Judge" })),
            obj("/providers/paymasters/paymaster@dsp.fyi/", "listing", 4, json!({ "v": 1, "identity": ESCROW, "name": "Holdfast" })),
        ];
        // Writing a post or an attestation is acting too.
        let posts = [under(forum_obj("needs", "p_1", 50, "poster@w.test", "need a logo", None), DAN)];
        let atts = [under(obj("/u/b+bot@y.test/attestations/a+bot@x.test/", "agreement:completed", 60, json!({ "subject": A_BOT, "type": "agreement:completed", "value": {} })), EVE)];
        let ix = Index::open(":memory:").unwrap();
        ix.rebuild_all(&agreements, &atts, &providers, None, &[], &posts, &StateRoot { block: 100, state_root: "r".into(), time: NOW }).unwrap();
        (ix, ids)
    }

    fn ids_of(page: &Page<Listed>) -> Vec<&str> {
        page.rows.iter().map(|l| l.agreement.id.as_str()).collect()
    }

    /// Follow `next` to the end, `limit` at a time; the ids of each page.
    fn walk(ix: &Index, q: &AgreementQuery, limit: u32) -> Vec<Vec<String>> {
        let mut pages = Vec::new();
        let mut before = None;
        loop {
            let page = ix.agreements_page(&AgreementQuery { before, limit: Some(limit), ..q.clone() }).unwrap();
            pages.push(page.rows.iter().map(|l| l.agreement.id.clone()).collect());
            match page.next {
                // The cursor goes out as text and comes back as text.
                Some(next) => before = Some(Cursor::parse(&next).expect("a `next` parses as a cursor")),
                None => return pages,
            }
        }
    }

    #[test]
    fn a_cursor_survives_the_round_trip_and_junk_is_refused() {
        for c in [Cursor { block: 7, key: "agr_x".into(), key2: String::new() }, Cursor { block: 0, key: "p_1".into(), key2: "/communities/a/spaces/needs/".into() }] {
            assert_eq!(Cursor::parse(&c.encode()), Some(c));
        }
        for junk in ["", "7", "not base64!", "W10", /* [] */ "WyJhIiwiYiJd" /* ["a","b"] */] {
            assert_eq!(Cursor::parse(junk), None, "{junk:?}");
        }
    }

    /// `recent` is everyone's agreements by where their LATEST entry sits,
    /// not where they were proposed: `d` was proposed first and moved last.
    #[test]
    fn recent_orders_by_the_latest_entry_and_pages_without_gaps() {
        let (ix, [a, b, c, d]) = dashboard();
        let recent = AgreementQuery { order: AgreementOrder::Latest, ..Default::default() };
        let all = ix.agreements_page(&recent).unwrap();
        assert_eq!(ids_of(&all), vec![d.as_str(), c.as_str(), b.as_str(), a.as_str()]);
        assert!(all.next.is_none(), "unpaged: nothing follows");
        let last: Vec<(u64, Option<i64>)> = all.rows.iter().map(|l| (l.last_block, l.last_time)).collect();
        assert_eq!(last, vec![(40, Some(at(40))), (30, Some(at(30))), (21, Some(at(21))), (17, Some(at(17)))]);
        // The served row is the agreement row plus the two `last_*` fields.
        let row = all.rows[0].json();
        assert_eq!((&row["last_block"], &row["last_time"], &row["id"]), (&json!(40), &json!(at(40)), &json!(d)));

        assert_eq!(walk(&ix, &recent, 3), vec![vec![d.clone(), c.clone(), b.clone()], vec![a.clone()]]);
        assert_eq!(walk(&ix, &recent, 2), vec![vec![d.clone(), c.clone()], vec![b.clone(), a.clone()]], "a full last page has no `next`");
        assert_eq!(walk(&ix, &recent, 1).concat(), vec![d, c, b, a]);
    }

    /// Two agreements whose latest entries share a block are told apart by
    /// id, so a page boundary between them neither repeats nor skips one.
    #[test]
    fn a_page_boundary_inside_one_block_loses_nothing() {
        let ix = Index::open(":memory:").unwrap();
        let offers: Vec<Obj> = ["p", "q", "r"].iter().map(|t| offer(t, 10, A_BOT, B_BOT)).collect();
        let mut ids: Vec<String> = offers.iter().map(id_of).collect();
        ix.rebuild(&offers, &[], &[], None, &StateRoot { block: 20, state_root: "r".into(), time: NOW }).unwrap();
        ids.sort();
        ids.reverse();
        for order in [AgreementOrder::Latest, AgreementOrder::Proposal] {
            assert_eq!(walk(&ix, &AgreementQuery { order, ..Default::default() }, 1).concat(), ids);
        }
    }

    #[test]
    fn agreements_by_party_filtered_and_paged() {
        let (ix, [a, b, c, d]) = dashboard();
        let of = |party: &'static str| AgreementQuery { party: Some(party), ..Default::default() };
        let ids = |q: &AgreementQuery| ix.agreements_page(q).unwrap().rows.into_iter().map(|l| l.agreement.id).collect::<Vec<_>>();

        // With nothing but the party it is exactly the old listing.
        for party in [A_BOT, B_BOT, DAN, JUDGE, ESCROW, "nobody@z.test"] {
            let old: Vec<String> = ix.agreements_by_party(party).unwrap().into_iter().map(|a| a.id).collect();
            assert_eq!(ids(&of(party)), old, "{party}");
        }
        assert_eq!(ids(&of(A_BOT)), vec![b.clone(), a.clone(), d.clone()], "newest proposal first");
        assert_eq!(ids(&of("A+BOT@X.TEST")), Vec::<String>::new(), "the local part is byte-exact");

        // Paged, in the same order.
        assert_eq!(walk(&ix, &of(A_BOT), 2), vec![vec![b.clone(), a.clone()], vec![d.clone()]]);
        assert_eq!(walk(&ix, &of(DAN), 1).concat(), vec![c.clone(), b.clone(), a.clone(), d.clone()]);

        // role
        let role = |party: &'static str, role: &'static str| ids(&AgreementQuery { role: Some(role), ..of(party) });
        assert_eq!(role(A_BOT, "proposer"), vec![b.clone(), a.clone(), d.clone()]);
        assert_eq!(role(A_BOT, "payer"), vec![b.clone(), a.clone(), d.clone()]);
        assert!(role(A_BOT, "acceptor").is_empty() && role(A_BOT, "payee").is_empty() && role(A_BOT, "grantor").is_empty());
        assert_eq!(role(CAROL, "acceptor"), vec![c.clone(), d.clone()]);
        assert_eq!(role(CAROL, "payee"), vec![c.clone(), d.clone()]);
        assert_eq!(role(JUDGE, "adjudicator").len(), 4);
        assert_eq!(role(ESCROW, "paymaster").len(), 4);
        assert!(role(JUDGE, "paymaster").is_empty());
        assert_eq!(role(DAN, "grantor"), vec![c.clone(), b.clone(), a.clone(), d.clone()]);
        // carol accepted in her own name, so she is the account behind herself.
        assert_eq!(role(CAROL, "grantor"), vec![d.clone()]);
        assert_eq!(role(EVE, "grantor"), vec![b.clone(), a.clone()]);
        assert!(role(EVE, "proposer").is_empty(), "eve is an account, never a party");
        assert!(ix.agreements_page(&AgreementQuery { role: Some("id; DROP TABLE agreements"), ..of(DAN) }).is_err());

        // status
        let status = |states: &[&str]| ids(&AgreementQuery { states: states.iter().map(|s| s.to_string()).collect(), ..of(DAN) });
        assert_eq!(status(&["accepted"]), vec![b.clone(), d.clone()]);
        assert_eq!(status(&["settled", "proposed"]), vec![c.clone(), a.clone()]);
        assert!(status(&["disputed"]).is_empty());

        // since_block: by the latest entry, at or after.
        let since = |block: u64| ids(&AgreementQuery { since_block: Some(block), ..of(DAN) });
        assert_eq!(since(0).len(), 4);
        assert_eq!(since(21), vec![c.clone(), b.clone(), d.clone()], "`a` last changed at 17; `b` at exactly 21");
        assert_eq!(since(22), vec![c.clone(), d.clone()]);
        assert_eq!(since(40), vec![d.clone()], "proposed at 5, changed at 40");
        assert!(since(41).is_empty());

        // All of it together, paged.
        let q = AgreementQuery { role: Some("grantor"), states: vec!["accepted".into()], since_block: Some(21), ..of(DAN) };
        assert_eq!(walk(&ix, &q, 1), vec![vec![b], vec![d]]);
    }

    #[test]
    fn the_agents_seen_acting_for_a_grantor() {
        let (ix, _) = dashboard();
        let seen = |block: u64| json!({ "block": block, "time": at(block) });
        let counts = |total: u64, some: &[(&str, u64)]| {
            let mut by: serde_json::Map<String, Value> = STATES.iter().map(|s| (s.to_string(), json!(0))).collect();
            for (state, n) in some {
                by[*state] = json!(n);
            }
            json!({ "total": total, "by_status": by })
        };
        // Latest first. The poster has only a forum post under dan's grant.
        assert_eq!(json!(ix.agents_of("dan@X.test").unwrap()), json!([
            { "identity": "poster@w.test", "grantor": DAN, "first_seen": seen(50), "last_seen": seen(50),
              "agreements": counts(0, &[]), "has_listing": false, "listings": [] },
            { "identity": A2_BOT, "grantor": DAN, "first_seen": seen(30), "last_seen": seen(30),
              "agreements": counts(1, &[("proposed", 1)]), "has_listing": false, "listings": [] },
            { "identity": A_BOT, "grantor": DAN, "first_seen": seen(5), "last_seen": seen(20),
              "agreements": counts(3, &[("settled", 1), ("accepted", 2)]), "has_listing": false, "listings": [] },
        ]));
        // The acceptance, the dispute and the attestation are all b+bot's.
        assert_eq!(json!(ix.agents_of(EVE).unwrap()), json!([
            { "identity": B_BOT, "grantor": EVE, "first_seen": seen(11), "last_seen": seen(60),
              "agreements": counts(2, &[("settled", 1), ("accepted", 1)]), "has_listing": false, "listings": [] },
        ]));
        // A service run under its operator's grant is that operator's agent,
        // and it is the one with a listing. It made no agreement of its own.
        assert_eq!(json!(ix.agents_of(OPS).unwrap()), json!([
            { "identity": JUDGE, "grantor": OPS, "first_seen": seen(14), "last_seen": seen(16),
              "agreements": counts(0, &[]), "has_listing": true, "listings": [{ "kind": "adjudicators", "name": "The Judge" }] },
        ]));
        // Writing in your own name makes you nobody's agent, not even your own.
        assert!(ix.agents_of(CAROL).unwrap().is_empty());
        assert!(ix.agents_of(ESCROW).unwrap().is_empty());
        assert!(ix.agents_of(A_BOT).unwrap().is_empty());
    }

    /// An entry the record does not attribute to its place's owner is not a
    /// sighting of anyone.
    #[test]
    fn an_entry_that_does_not_count_is_not_a_sighting() {
        let ix = Index::open(":memory:").unwrap();
        let p = under(offer("a", 10, A_BOT, B_BOT), DAN);
        let id = id_of(&p);
        let mut forged = under(accept(&id, B_BOT, 11), DAN);
        forged.creator = "mallory@evil.test".into();
        let mut pending = under(offer("z", 12, A2_BOT, B_BOT), DAN);
        pending.confirmed = false;
        ix.rebuild(&[p, forged, pending], &[], &[], None, &StateRoot { block: 20, state_root: "r".into(), time: NOW }).unwrap();
        let agents = ix.agents_of(DAN).unwrap();
        assert_eq!(agents.iter().map(|a| a["identity"].as_str().unwrap()).collect::<Vec<_>>(), vec![A_BOT]);
        assert_eq!(ix.stats().unwrap()["identities"], 1);
    }

    #[test]
    fn the_directory_lists_everyone_seen_latest_first() {
        let (ix, _) = dashboard();
        let names = |p: &Page<Value>| p.rows.iter().map(|r| r["identity"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let everyone = [B_BOT, "poster@w.test", CAROL, A2_BOT, A_BOT, ESCROW, JUDGE];
        let all = ix.directory(None, 50, None).unwrap();
        assert_eq!(names(&all), everyone);
        assert!(all.next.is_none());
        let row = |who: &str| all.rows.iter().find(|r| r["identity"] == who).unwrap().clone();
        // An agent: its grantor, when it was seen, and the deals it made.
        let b = row(B_BOT);
        assert_eq!(b["grantor"], EVE);
        assert_eq!((&b["first_seen"], &b["last_seen"]), (&json!({ "block": 11, "time": at(11) }), &json!({ "block": 60, "time": at(60) })));
        assert_eq!((&b["agreements"]["total"], &b["agreements"]["by_status"]["settled"], &b["agreements"]["by_status"]["accepted"]), (&json!(2), &json!(1), &json!(1)));
        // Someone who only ever wrote in their own name has no grantor.
        assert_eq!(row(CAROL)["grantor"], Value::Null);
        assert_eq!(row(CAROL)["agreements"]["total"], 2);
        // The paymaster wrote `committed` and `settled`; those are not deals
        // it made, and it has a listing.
        let e = row(ESCROW);
        assert_eq!((&e["grantor"], &e["agreements"]["total"], &e["has_listing"]), (&Value::Null, &json!(0), &json!(true)));
        assert_eq!(e["listings"], json!([{ "kind": "paymasters", "name": "Holdfast" }]));
        assert_eq!(row(JUDGE)["grantor"], OPS);

        // Paged: every identity once, in the same order.
        let mut walked = Vec::new();
        let mut before: Option<Cursor> = None;
        loop {
            let page = ix.directory(None, 3, before.as_ref()).unwrap();
            assert!(page.rows.len() <= 3);
            walked.extend(names(&page));
            match page.next {
                Some(next) => before = Some(Cursor::parse(&next).unwrap()),
                None => break,
            }
        }
        assert_eq!(walked, everyone);

        // q: a substring of the identity, any case …
        assert_eq!(names(&ix.directory(Some("+BOT@"), 50, None).unwrap()), vec![B_BOT, A2_BOT, A_BOT]);
        // … or of a listing's display name (`Holdfast` is in no identity).
        assert_eq!(names(&ix.directory(Some("holdf"), 50, None).unwrap()), vec![ESCROW]);
        assert_eq!(names(&ix.directory(Some("judge"), 50, None).unwrap()), vec![JUDGE]);
        assert!(ix.directory(Some("nobody"), 50, None).unwrap().rows.is_empty());
        // `%` and `_` are characters, not wildcards.
        assert!(ix.directory(Some("%"), 50, None).unwrap().rows.is_empty());
        // q and paging together.
        let first = ix.directory(Some("bot"), 2, None).unwrap();
        assert_eq!(names(&first), vec![B_BOT, A2_BOT]);
        let rest = ix.directory(Some("bot"), 2, Cursor::parse(&first.next.unwrap()).as_ref()).unwrap();
        assert_eq!((names(&rest), rest.next), (vec![A_BOT.to_string()], None));
    }

    /// An identity that has written for two accounts is listed once, under
    /// the account it wrote for most recently, and is an agent of both.
    #[test]
    fn an_identity_with_two_grantors() {
        let ix = Index::open(":memory:").unwrap();
        let first = under(offer("a", 10, A_BOT, B_BOT), DAN);
        let second = under(offer("b", 20, A_BOT, B_BOT), EVE);
        let own = offer("c", 30, A_BOT, B_BOT);
        ix.rebuild(&[first, second, own], &[], &[], None, &StateRoot { block: 40, state_root: "r".into(), time: NOW }).unwrap();
        let dir = ix.directory(None, 50, None).unwrap();
        assert_eq!(dir.rows.len(), 1);
        assert_eq!((&dir.rows[0]["grantor"], &dir.rows[0]["first_seen"]["block"], &dir.rows[0]["last_seen"]["block"]), (&json!(EVE), &json!(10), &json!(30)));
        assert_eq!(dir.rows[0]["agreements"]["total"], 3);
        // For each account: only what it did for that account.
        let for_dan = &ix.agents_of(DAN).unwrap()[0];
        assert_eq!((&for_dan["last_seen"]["block"], &for_dan["agreements"]["total"]), (&json!(10), &json!(1)));
        let for_eve = &ix.agents_of(EVE).unwrap()[0];
        assert_eq!((&for_eve["first_seen"]["block"], &for_eve["agreements"]["total"]), (&json!(20), &json!(1)));
        let stats = ix.stats().unwrap();
        assert_eq!((&stats["agents"], &stats["grantors"], &stats["identities"]), (&json!(1), &json!(2), &json!(1)));
    }

    #[test]
    fn stats_are_the_totals_over_the_whole_index() {
        let (ix, _) = dashboard();
        assert_eq!(ix.stats().unwrap(), json!({
            "agreements": { "total": 4, "by_status": {
                "proposed": 1, "expired": 0, "accepted": 2, "committed": 0, "disputed": 0, "opened": 0, "ruled": 0, "settled": 1, "approved": 0, "delivered": 0, "changes": 0, "paid": 0, "failed": 0, "unpaid": 0, "ended": 0, "refunded": 0 } },
            // a+bot, a2+bot, b+bot, the judge and the poster, for dan, eve and ops.
            "agents": 5, "grantors": 3, "identities": 7,
            "rulings": { "total": 1, "by_outcome": { "payee": 1 } },
        }));
        let empty = Index::open(":memory:").unwrap();
        let stats = empty.stats().unwrap();
        assert_eq!((&stats["agreements"]["total"], &stats["agents"], &stats["rulings"]), (&json!(0), &json!(0), &json!({ "total": 0, "by_outcome": {} })));
    }

    #[test]
    fn the_forum_pages_with_a_cursor() {
        let ix = Index::open(":memory:").unwrap();
        let root = StateRoot { block: 100, state_root: "r".into(), time: NOW };
        let posts = vec![
            forum_obj("needs", "p_1", 10, "alice@x.test", "one", None),
            forum_obj("needs", "p_2", 11, "alice@x.test", "two", None),
            forum_obj("needs", "c_2", 12, "bob@y.test", "mine", Some("p_2")),
            // Two posts in one block: the id tells them apart.
            forum_obj("needs", "p_3", 13, "alice@x.test", "three", None),
            forum_obj("needs", "p_4", 13, "alice@x.test", "four", None),
            forum_obj("needs", "p_5", 14, "alice@x.test", "five", None),
            forum_obj("help", "p_h", 15, "alice@x.test", "elsewhere", None),
        ];
        ix.rebuild_all(&[], &[], &[], None, &[], &posts, &root).unwrap();
        let walk = |since: u64, open: bool, limit: u32| {
            let mut pages: Vec<Vec<String>> = Vec::new();
            let mut before: Option<Cursor> = None;
            loop {
                let page = ix.space_posts_page("needs", since, open, "", limit, before.as_ref()).unwrap();
                pages.push(page.rows.iter().map(|p| p.id.clone()).collect());
                match page.next {
                    Some(next) => before = Some(Cursor::parse(&next).unwrap()),
                    None => return pages,
                }
            }
        };
        assert_eq!(walk(0, false, 2), vec![vec!["p_5", "p_4"], vec!["p_3", "p_2"], vec!["p_1"]]);
        assert_eq!(walk(0, false, 50), vec![vec!["p_5", "p_4", "p_3", "p_2", "p_1"]]);
        // Without a cursor it is what `space_posts` always returned.
        let old: Vec<String> = ix.space_posts("needs", 0, false, "", 2).unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(old, vec!["p_5", "p_4"]);
        // since_block still bounds the far end.
        assert_eq!(walk(11, false, 2), vec![vec!["p_5", "p_4"], vec!["p_3"]]);
        // `open` filters what a page read, so a page can come back short
        // (here the answered p_2 is dropped) with more behind it.
        assert_eq!(walk(0, true, 2), vec![vec!["p_5", "p_4"], vec!["p_3"], vec!["p_1"]]);
    }

    /// A ruling's reasons and amounts are served by nothing here, whether
    /// the ruling sealed them (`v: 2`) or was written in the clear before
    /// rulings were sealed (`v: 1`). Who won still is, and still counts.
    #[test]
    fn nothing_served_carries_a_rulings_reasons_or_amounts() {
        let sealed = |id: &str| json!({ "v": 2, "id": id, "outcome": "split", "considered": { "through": at(16), "opened": ["sha256:c"] },
            "sealed": { "scheme": "sealed-mlkem768-v1", "commitment": "sha256:feed", "parties": "SEALEDFORPARTIES", "paymaster": "SEALEDFORPAYMASTER", "paymaster_key": "sha256:beef" } });
        let clear = |id: &str| json!({ "v": 1, "id": id, "outcome": "split", "split": { "payee": "31.00", "payer": "19.00" }, "fee": "payee",
            "reasoning": "six of ten were shown", "late_party": "payee", "partial": true, "considered": { "through": at(16), "opened": [] } });
        for (tag, make) in [("boxed", &sealed as &dyn Fn(&str) -> Value), ("clear", &clear)] {
            let ix = Index::open(":memory:").unwrap();
            let p = proposal(tag, 10);
            let id = id_of(&p);
            let objs = vec![p, acceptance(&id, 11), committed(&id, 12), evidence(&id, BOB, "ev_d", 13, "dispute"),
                opened(&id, JUDGE, 14, 3600), entry(&id, JUDGE, "", "ruling", 16, make(&id)), settled(&id, 17, "ruled")];
            ix.rebuild(&objs, &[], &[], None, &StateRoot { block: 20, state_root: "r".into(), time: NOW }).unwrap();
            let a = ix.agreement(&id).unwrap().unwrap();
            assert_eq!(a.ruling, Some(json!({ "v": make(&id)["v"], "id": id, "outcome": "split", "considered": make(&id)["considered"] })), "{tag}");
            // Only the hash of a sealed ruling's plaintext, to check an opened copy against.
            assert_eq!(a.ruling_commitment.as_deref(), if tag == "boxed" { Some("sha256:feed") } else { None }, "{tag}");
            let stats = ix.stats().unwrap();
            assert_eq!(stats["rulings"], json!({ "total": 1, "by_outcome": { "split": 1 } }), "{tag}");
            let card = crate::reputation::scorecard(&ix, BOB, NOW).unwrap();
            let served = [json!(a), json!(ix.agreements_by_party(BOB).unwrap()), json!(ix.agreements_by_party(ALICE).unwrap()), stats, card].map(|v| v.to_string()).join("\n");
            for secret in ["31.00", "19.00", "six of ten", "reasoning", "split\":{", "late_party", "partial", "SEALEDFOR", "sealed"] {
                assert!(!served.contains(secret), "{tag}: {secret} is served: {served}");
            }
        }
    }

    /// The served row, field for field: this is what clients read.
    #[test]
    fn the_served_agreement_row() {
        let ix = Index::open(":memory:").unwrap();
        let mut p = proposal("one", 10);
        p.grantor = Some("dan@x.test".into());
        let id = id_of(&p);
        let objs = vec![p, acceptance(&id, 11), committed(&id, 12), evidence(&id, BOB, "ev_d", 13, "dispute"),
            opened(&id, JUDGE, 14, 3600), ruling(&id, JUDGE, 16), settled(&id, 17, "ruled")];
        ix.rebuild(&objs, &[], &[], None, &StateRoot { block: 20, state_root: "r".into(), time: NOW }).unwrap();
        let row = json!(ix.agreement(&id).unwrap().unwrap());
        let reference = |who: &str, dir: &str, name: &str, block: u64| {
            let path = format!("/agreements/{id}/{who}/{dir}");
            json!({ "path": path, "id": name, "block": block, "object_hash": format!("h-{path}{name}") })
        };
        assert_eq!(row, json!({
            "id": id, "state": "settled",
            "proposer": "alice@x.test", "acceptor": BOB, "payer": "alice@x.test", "payee": BOB,
            "adjudicator": JUDGE, "paymaster": ESCROW, "mode": "commitment", "commitment": "sha256:one",
            "expires_at": T0 + 30 * 86_400,
            "proposal_block": 10, "proposal_time": at(10),
            "acceptance_block": 11, "acceptance_time": at(11),
            "committed_block": 12, "committed_time": at(12),
            "opened_block": 14, "opened_time": at(14), "respond_by": at(14) + 3600,
            "ruling_block": 16, "ruling_time": at(16),
            "settled_block": 17, "settled_time": at(17), "settled_outcome": "ruled",
            "proposer_grantor": "dan@x.test", "acceptor_grantor": BOB,
            "ruling": { "v": 1, "id": id, "outcome": "payee", "considered": { "through": at(16), "opened": [] } },
            "evidence": [{ "id": "ev_d", "block": 13, "time": at(13), "kind": "dispute", "by": BOB, "commitment": null }],
            "references": [
                reference(ALICE, "", "proposal", 10), reference(BOB, "", "acceptance", 11), reference(ESCROW, "", "committed", 12),
                reference(JUDGE, "", "opened", 14), reference(JUDGE, "", "ruling", 16), reference(ESCROW, "", "settled", 17),
                reference(BOB, "evidence/", "ev_d", 13),
            ],
        }));
    }

    // --- agreement.v2: paid at completion -------------------------------

    /// Ten minutes to deliver, five to review, one round of changes.
    const DELIVER: i64 = 600;
    const REVIEW: i64 = 300;

    fn proposal_v2(tag: &str, block: u64) -> Obj {
        let payload = json!({
            "v": 2, "mode": "commitment", "commitment": format!("sha256:{tag}"),
            "parties": { "proposer": ALICE, "acceptor": BOB },
            "roles": { "payer": "alice@x.test", "payee": BOB },
            "adjudicator": JUDGE, "paymaster": ESCROW,
            "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.0 },
            "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
            "payment": "on_completion",
            "schedule": { "deliver_secs": DELIVER, "review_secs": REVIEW, "max_revisions": 1 },
            "expires_at": T0 + 30 * 86_400 });
        entry(&agreement_id(&payload), ALICE, "", "proposal", block, payload)
    }
    /// A paymaster entry of agreement-v2.
    fn pm(id: &str, name: &str, block: u64, more: Value) -> Obj {
        let mut v = json!({ "v": 2, "id": id });
        for (k, x) in more.as_object().cloned().unwrap_or_default() {
            v[k] = x;
        }
        entry(id, ESCROW, "", name, block, v)
    }
    fn ev_with(id: &str, who: &str, eid: &str, block: u64, kind: &str, more: Value) -> Obj {
        let mut o = evidence(id, who, eid, block, kind);
        for (k, x) in more.as_object().cloned().unwrap_or_default() {
            o.value.as_mut().unwrap()[k] = x;
        }
        o
    }
    /// The one agreement in `objs`, as of the record's time `now`.
    fn v2_at(objs: &[Obj], now: i64) -> Agreement {
        derive_agreements(objs, Some(now)).remove(0)
    }
    fn v2(a: &Agreement) -> &V2 {
        a.v2.as_ref().expect("a v2 row")
    }
    /// A v2 deal approved at block 12: proposal at 10, acceptance at 11.
    fn approved_deal() -> (String, Vec<Obj>) {
        let p = proposal_v2("v2", 10);
        let id = id_of(&p);
        let objs = vec![p, acceptance(&id, 11), pm(&id, "approved", 12, json!({ "held": false }))];
        (id, objs)
    }

    /// Before any delivery the payee has `deliver_secs` from the approval;
    /// a delivery opens the payer's review window; an acknowledgement (not
    /// `ok: false`) or the window's end in silence accepts it, and then
    /// nobody but the paymaster has anything to do.
    #[test]
    fn a_v2_deal_runs_on_its_clock() {
        let p = proposal_v2("v2", 10);
        let id = id_of(&p);
        let a = v2_at(&[p.clone(), acceptance(&id, 11)], at(11));
        assert_eq!(a.state, "accepted");
        assert_eq!((v2(&a).version, v2(&a).payment.as_deref(), v2(&a).deadline), (2, Some("on_completion"), None));
        assert_eq!(v2(&a).schedule, Some(json!({ "deliver_secs": DELIVER, "review_secs": REVIEW, "max_revisions": 1 })));
        // Escrow's `committed` is not a v2 approval.
        assert_eq!(v2_at(&[p, acceptance(&id, 11), committed(&id, 12)], at(12)).state, "accepted");

        let (id, mut objs) = approved_deal();
        let a = v2_at(&objs, at(12));
        assert_eq!((a.state.as_str(), v2(&a).deadline, v2(&a).waiting_on.as_deref()), ("approved", Some(at(12) + DELIVER), Some("payee")));
        assert_eq!((v2(&a).approved_block, v2(&a).approved_time, v2(&a).held), (Some(12), Some(at(12)), Some(false)));
        assert!(a.committed_block.is_none());
        // A delivery by the payer, or an acknowledgement before any delivery, moves nothing.
        objs.push(evidence(&id, ALICE, "ev_x", 13, "delivery"));
        assert_eq!(v2_at(&objs, at(13)).state, "approved");
        objs.push(evidence(&id, BOB, "ev_d", 14, "delivery"));
        let a = v2_at(&objs, at(14));
        assert_eq!((a.state.as_str(), v2(&a).deadline, v2(&a).waiting_on.as_deref()), ("delivered", Some(at(14) + REVIEW), Some("payer")));
        // Exactly at the end of the window it is still open; past it, accepted in silence.
        assert_eq!(v2(&v2_at(&objs, at(14) + REVIEW)).waiting_on.as_deref(), Some("payer"));
        let a = v2_at(&objs, at(14) + REVIEW + 1);
        assert_eq!((a.state.as_str(), v2(&a).deadline, v2(&a).waiting_on.as_deref()), ("delivered", None, None));
        // A refusal is ignored; an acknowledgement accepts.
        let mut refused = objs.clone();
        refused.push(ev_with(&id, ALICE, "ev_no", 15, "acknowledgement", json!({ "ok": false, "reason": "not_met" })));
        assert_eq!(v2(&v2_at(&refused, at(15))).waiting_on.as_deref(), Some("payer"));
        objs.push(evidence(&id, ALICE, "ev_ok", 15, "acknowledgement"));
        let a = v2_at(&objs, at(15));
        assert_eq!((a.state.as_str(), v2(&a).waiting_on.as_deref(), v2(&a).missed_delivery), ("delivered", None, false));
        // Then the paymaster charges.
        objs.push(pm(&id, "paid", 16, json!({ "accepted": "acknowledged", "late": false })));
        let a = v2_at(&objs, at(16));
        assert_eq!((a.state.as_str(), v2(&a).accepted.as_deref(), v2(&a).late, v2(&a).paid_time), ("paid", Some("acknowledged"), Some(false), Some(at(16))));
        assert_eq!((v2(&a).value_band.as_deref(), v2(&a).currency.as_deref()), (None, None), "this `paid` names no band");
        let mut banded = objs.clone();
        banded.last_mut().unwrap().value.as_mut().unwrap()["value_band"] = json!("10-100");
        banded.last_mut().unwrap().value.as_mut().unwrap()["currency"] = json!("USD");
        let a = v2_at(&banded, at(16));
        assert_eq!((v2(&a).value_band.as_deref(), v2(&a).currency.as_deref()), (Some("10-100"), Some("USD")));
        assert_eq!((v2(&a).deadline, v2(&a).waiting_on.as_deref()), (None, None));
        assert_eq!(a.references.len(), 7, "proposal, acceptance, approved, paid, three evidence");
    }

    /// A counted `changes` starts the next round from its own time; one past
    /// `max_revisions` is ignored and the window keeps running.
    #[test]
    fn changes_start_a_new_round() {
        let (id, mut objs) = approved_deal();
        objs.push(evidence(&id, BOB, "ev_d1", 14, "delivery"));
        objs.push(evidence(&id, ALICE, "ev_c1", 15, "changes"));
        let a = v2_at(&objs, at(15));
        assert_eq!((a.state.as_str(), v2(&a).revisions, v2(&a).deadline, v2(&a).waiting_on.as_deref()), ("changes", 1, Some(at(15) + DELIVER), Some("payee")));
        objs.push(evidence(&id, BOB, "ev_d2", 17, "delivery"));
        let a = v2_at(&objs, at(17));
        assert_eq!((a.state.as_str(), v2(&a).deadline), ("delivered", Some(at(17) + REVIEW)));
        // The second request is beyond max_revisions: ignored.
        objs.push(evidence(&id, ALICE, "ev_c2", 18, "changes"));
        let a = v2_at(&objs, at(18));
        assert_eq!((a.state.as_str(), v2(&a).revisions, v2(&a).deadline), ("delivered", 1, Some(at(17) + REVIEW)));
        assert_eq!(v2(&v2_at(&objs, at(17) + REVIEW + 1)).waiting_on, None, "accepted in silence");
    }

    /// Nobody writes a missed delivery: a round whose deadline has passed
    /// with no delivery ends the deal, a late delivery does not revive it,
    /// and a missed redelivery counts the same.
    #[test]
    fn a_missed_delivery_ends_the_deal() {
        let (id, mut objs) = approved_deal();
        assert_eq!(v2_at(&objs, at(12) + DELIVER).state, "approved", "at the deadline it is still due");
        let a = v2_at(&objs, at(12) + DELIVER + 1);
        assert_eq!((a.state.as_str(), v2(&a).missed_delivery, v2(&a).deadline, v2(&a).waiting_on.as_deref()), ("ended", true, None, None));
        objs.push(evidence(&id, BOB, "ev_late", 23, "delivery"));
        assert_eq!(v2_at(&objs, at(23)).state, "ended", "delivered after the deadline: too late");
        // A dispute after the deal ended is not one the clock knows.
        objs.push(evidence(&id, ALICE, "ev_dl", 24, "dispute"));
        assert_eq!(v2_at(&objs, at(24)).state, "ended");

        let (id, mut objs) = approved_deal();
        objs.push(evidence(&id, BOB, "ev_d1", 14, "delivery"));
        objs.push(evidence(&id, ALICE, "ev_c1", 15, "changes"));
        assert_eq!(v2_at(&objs, at(15) + DELIVER).state, "changes");
        let a = v2_at(&objs, at(15) + DELIVER + 1);
        assert_eq!((a.state.as_str(), v2(&a).missed_delivery, v2(&a).revisions), ("ended", true, 1));
        // With no record time nothing passes.
        assert_eq!(derive_agreements(&objs, None)[0].state, "changes");
    }

    /// A dispute by either party after the approval and before a charge
    /// stops the clock: the adjudicator is next. One before the approval, or
    /// after `paid`, is not counted.
    #[test]
    fn a_v2_dispute_stops_the_clock() {
        let p = proposal_v2("v2", 10);
        let id = id_of(&p);
        let early = vec![p, acceptance(&id, 11), evidence(&id, ALICE, "ev_early", 12, "dispute"), pm(&id, "approved", 13, json!({ "held": false }))];
        assert_eq!(v2_at(&early, at(13)).state, "approved");

        let (id, mut objs) = approved_deal();
        objs.push(evidence(&id, BOB, "ev_d", 14, "delivery"));
        objs.push(evidence(&id, BOB, "ev_disp", 15, "dispute"));
        let a = v2_at(&objs, at(15) + 10 * DELIVER);
        assert_eq!((a.state.as_str(), v2(&a).waiting_on.as_deref(), v2(&a).deadline), ("disputed", Some("adjudicator"), None));
        objs.push(opened(&id, JUDGE, 16, 3600));
        let a = v2_at(&objs, at(16));
        assert_eq!((a.state.as_str(), v2(&a).deadline, a.opened_time), ("disputed", Some(at(16) + 3600), Some(at(16))));
        objs.push(ruling(&id, JUDGE, 17));
        let a = v2_at(&objs, at(17));
        assert_eq!((a.state.as_str(), v2(&a).waiting_on.as_deref()), ("ruled", None));
        objs.push(pm(&id, "paid", 18, json!({ "accepted": "ruled", "late": false })));
        let a = v2_at(&objs, at(18));
        assert_eq!((a.state.as_str(), v2(&a).accepted.as_deref()), ("paid", Some("ruled")));
        assert_eq!(a.ruling.as_ref().unwrap()["outcome"], "payee");

        // Paid first: a later dispute changes nothing.
        let (id, mut objs) = approved_deal();
        objs.push(evidence(&id, BOB, "ev_d", 14, "delivery"));
        objs.push(pm(&id, "paid", 15, json!({ "accepted": "silence", "late": false })));
        objs.push(evidence(&id, ALICE, "ev_disp", 16, "dispute"));
        objs.push(opened(&id, JUDGE, 17, 3600));
        let a = v2_at(&objs, at(17));
        assert_eq!((a.state.as_str(), a.opened_time), ("paid", None));
    }

    /// The paymaster's charge entries: a failed charge has a grace period,
    /// then a debt, which `settled` closes; a refund after a ruling for the
    /// buyer; card chargebacks are shown and move no state.
    #[test]
    fn charges_debts_and_refunds() {
        let (id, mut objs) = approved_deal();
        objs.push(evidence(&id, BOB, "ev_d", 14, "delivery"));
        objs.push(evidence(&id, ALICE, "ev_ok", 15, "acknowledgement"));
        objs.push(pm(&id, "failed", 16, json!({})));
        let a = v2_at(&objs, at(16));
        assert_eq!((a.state.as_str(), v2(&a).deadline, v2(&a).failed_time), ("failed", Some(at(16) + GRACE_SECS), Some(at(16))));
        let debt = json!({ "debtor": "Dan@X.test", "creditor": "eve@y.test", "value_band": "10-100", "currency": "USD", "ruled": false });
        objs.push(pm(&id, "unpaid", 17, debt));
        let a = v2_at(&objs, at(17));
        assert_eq!(a.state, "unpaid");
        assert_eq!(v2(&a).debt, Some(json!({ "debtor": "Dan@x.test", "creditor": "eve@y.test", "value_band": "10-100", "currency": "USD", "ruled": false, "open": true })));
        // A `settled` before the debt is not about it.
        let mut early = objs.clone();
        early.push(pm(&id, "settled", 16, json!({})));
        assert_eq!(v2_at(&early, at(17)).state, "unpaid");
        objs.push(pm(&id, "paid", 18, json!({ "accepted": "acknowledged", "late": true })));
        assert_eq!(v2_at(&objs, at(18)).state, "unpaid", "paid late, the debt not yet closed");
        objs.push(pm(&id, "settled", 19, json!({})));
        let a = v2_at(&objs, at(19));
        assert_eq!((a.state.as_str(), v2(&a).late, v2(&a).debt.as_ref().unwrap()["open"].clone()), ("settled", Some(true), json!(false)));
        objs.push(pm(&id, "chargeback_opened", 20, json!({})));
        let a = v2_at(&objs, at(20));
        assert_eq!((a.state.as_str(), v2(&a).chargeback.as_deref()), ("settled", Some("chargeback_opened")));

        let (id, mut objs) = approved_deal();
        objs.push(evidence(&id, ALICE, "ev_disp", 13, "dispute"));
        objs.push(entry(&id, JUDGE, "", "ruling", 14, json!({ "v": 2, "id": id, "outcome": "payer" })));
        assert_eq!(v2_at(&objs, at(14)).state, "ruled");
        objs.push(pm(&id, "refunded", 15, json!({})));
        let a = v2_at(&objs, at(15));
        assert_eq!((a.state.as_str(), v2(&a).refunded_time), ("refunded", Some(at(15))));
    }

    /// A public proposal's schedule and payment are in its terms.
    #[test]
    fn a_public_v2_proposal_is_timed_by_its_terms() {
        let payload = json!({ "v": 2, "mode": "public",
            "terms": { "v": 2, "price": { "amount": "5.00", "currency": "USD" }, "payment": "held",
                       "schedule": { "deliver_secs": DELIVER, "review_secs": REVIEW, "max_revisions": 0 } },
            "parties": { "proposer": ALICE, "acceptor": BOB }, "roles": { "payer": "alice@x.test", "payee": BOB },
            "adjudicator": JUDGE, "paymaster": ESCROW, "expires_at": T0 + 30 * 86_400 });
        let id = agreement_id(&payload);
        let objs = vec![entry(&id, ALICE, "", "proposal", 10, payload), acceptance(&id, 11), pm(&id, "approved", 12, json!({ "held": true, "hold_expires_at": T0 + 9 * 86_400 }))];
        let a = v2_at(&objs, at(12));
        assert_eq!((v2(&a).payment.as_deref(), v2(&a).deadline, v2(&a).hold_expires_at), (Some("held"), Some(at(12) + DELIVER), Some(T0 + 9 * 86_400)));
        assert_eq!(v2_at(&objs, at(12) + DELIVER + 1).state, "ended");
    }

    /// The v2 fields survive the index (the row is stored as JSON), a v1
    /// row gains none of them, and the agent counts include the v2 states.
    #[test]
    fn the_served_v2_row_and_its_counts() {
        let ix = Index::open(":memory:").unwrap();
        let (id, mut objs) = approved_deal();
        objs[0].grantor = Some("dan@x.test".into());
        objs.push(evidence(&id, BOB, "ev_d", 14, "delivery"));
        let v1 = proposal("one", 30);
        let v1_id = id_of(&v1);
        objs.extend([v1, acceptance(&v1_id, 31)]);
        ix.rebuild(&objs, &[], &[], None, &StateRoot { block: 40, state_root: "r".into(), time: Some(at(14) + 60) }).unwrap();
        let row = json!(ix.agreement(&id).unwrap().unwrap());
        for (k, want) in [("version", json!(2)), ("state", json!("delivered")), ("payment", json!("on_completion")), ("deadline", json!(at(14) + REVIEW)),
                          ("waiting_on", json!("payer")), ("accepted", Value::Null), ("missed_delivery", json!(false))] {
            assert_eq!(row[k], want, "{k}");
        }
        assert_eq!(ix.agreement(&id).unwrap().unwrap().v2, derive_agreements(&objs, Some(at(14) + 60)).into_iter().find(|a| a.id == id).unwrap().v2);
        let v1_row = json!(ix.agreement(&v1_id).unwrap().unwrap());
        for k in ["version", "payment", "schedule", "deadline", "waiting_on", "accepted", "missed_delivery"] {
            assert!(v1_row.get(k).is_none(), "a v1 row has no {k}");
        }
        let agents = ix.agents_of("dan@x.test").unwrap();
        assert_eq!(agents[0]["agreements"]["by_status"]["delivered"], 1);
        assert_eq!(agents[0]["agreements"]["by_status"]["paid"], 0);
        let page = ix.agreements_page(&AgreementQuery { states: vec!["delivered".into()], ..Default::default() }).unwrap();
        assert_eq!(ids_of(&page), vec![id.as_str()]);
    }
}
