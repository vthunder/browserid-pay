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
    /// The ruling payload (outcome, split, fee, considered, …) when ruled.
    pub ruling: Option<Value>,
    pub evidence: Vec<Value>,
    pub references: Vec<Reference>,
}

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
             -- The columns are what queries filter and sort on; `row` is the
             -- whole served row as JSON.
             CREATE TABLE IF NOT EXISTS agreements (
               id TEXT PRIMARY KEY,
               proposer TEXT NOT NULL, acceptor TEXT NOT NULL, payer TEXT NOT NULL, payee TEXT NOT NULL,
               adjudicator TEXT NOT NULL, paymaster TEXT NOT NULL,
               proposer_grantor TEXT, acceptor_grantor TEXT,
               proposal_block INTEGER NOT NULL, row TEXT NOT NULL
             );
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
               PRIMARY KEY (kind, name)
             );",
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
        self.rebuild_core(agreements, attestations, providers, contribution, referencing, root)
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

    fn store_posts(&self, posts: &[Obj]) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute_batch("DELETE FROM posts;")?;
            for o in posts {
                if o.id == "_config" { continue; }
                let Some((community, space)) = Self::community_space(&o.path) else { continue };
                let kind = match o.content_schema.as_deref() {
                    Some("post.v1") => "post",
                    Some("comment.v1") => "comment",
                    _ => continue,
                };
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

    fn rebuild_core(&self, agreements: &[Obj], attestations: &[Obj], providers: &[Obj], contribution: Option<&Obj>, referencing: &[Obj], root: &StateRoot) -> Result<()> {
        // `expires_at` is compared with the record's own time as of this
        // rebuild, so whether an offer has lapsed is decided by the record,
        // not by this process's clock (browserid-pay-e1ou, browserid-pay-m0zt).
        let derived = derive_agreements(agreements, root.time);
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute_batch("DELETE FROM agreements; DELETE FROM attestations; DELETE FROM providers; DELETE FROM refs;")?;
            for a in &derived {
                tx.execute(
                    "INSERT INTO agreements(id,proposer,acceptor,payer,payee,adjudicator,paymaster,proposer_grantor,acceptor_grantor,proposal_block,row)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    params![a.id, a.proposer, a.acceptor, a.payer, a.payee, a.adjudicator, a.paymaster, a.proposer_grantor, a.acceptor_grantor,
                            a.proposal_block as i64, serde_json::to_string(a)?],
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
                tx.execute(
                    "INSERT OR REPLACE INTO providers(kind,name,payload,block,object_hash) VALUES(?1,?2,?3,?4,?5)",
                    params![kind, name, o.json().to_string(), o.block as i64, o.object_hash],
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
                "SELECT row FROM agreements WHERE proposer=?1 OR acceptor=?1 OR payer=?1 OR payee=?1 OR adjudicator=?1 OR paymaster=?1 OR proposer_grantor=?1 OR acceptor_grantor=?1 ORDER BY proposal_block DESC",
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
        let me = norm(me);
        let rows = self.query_posts(
            "SELECT path,id,community,space,kind,author,parent,body,block,object_hash
               FROM posts WHERE space = ?1 AND kind = 'post' AND block > ?2
              ORDER BY block DESC LIMIT ?3",
            params![space, since_block as i64, limit.min(200) as i64], &me)?;
        Ok(if open_only { rows.into_iter().filter(|r| r.replies == 0).collect() } else { rows })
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
        let committed = acceptance.and_then(|a| find(&paymaster, "committed").filter(|c| c.block >= a.block));
        let settled = committed.and_then(|c| find(&paymaster, "settled").filter(|s| s.block >= c.block));
        // A replacement the paymaster accepted, and whom it names.
        let replacement = committed
            .and_then(|c| find(&paymaster, "adjudicator").filter(|r| r.block >= c.block))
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
        evidence.sort_by_key(|o| (o.block, o.id.clone()));
        let kind = |o: &Obj| o.json().get("kind").and_then(|k| k.as_str()).unwrap_or("").to_string();
        // No money, no case: a dispute means something once money is committed.
        let dispute = committed.and_then(|_| evidence.iter().copied().find(|o| kind(o) == "dispute"));
        let opened = dispute.and_then(|d| find(&adjudicator, "opened").filter(|o| o.block >= d.block));
        let ruling = dispute.and_then(|d| find(&adjudicator, "ruling").filter(|r| r.block >= d.block));
        let respond_by = opened.and_then(|o| Some(o.landed_at()? + o.json().get("window_secs")?.as_i64()?));
        // A time in UNIX seconds. The offer has lapsed once the record's time
        // is past it and no acceptance has landed.
        let expires_at = p.get("expires_at").and_then(|e| e.as_i64());
        let state = if settled.is_some() {
            "settled"
        } else if ruling.is_some() {
            "ruled"
        } else if opened.is_some() {
            "opened"
        } else if dispute.is_some() {
            "disputed"
        } else if committed.is_some() {
            "committed"
        } else if acceptance.is_some() {
            "accepted"
        } else if matches!((expires_at, now), (Some(e), Some(now)) if now > e) {
            "expired"
        } else {
            "proposed"
        };
        let mut references: Vec<Reference> = vec![proposal.into()];
        for o in [acceptance, committed, replacement.as_ref().map(|(r, _)| *r), opened, ruling, settled].into_iter().flatten() {
            references.push(o.into());
        }
        references.extend(evidence.iter().map(|o| Reference::from(*o)));
        out.push(Agreement {
            id: id.to_string(),
            state: state.into(),
            proposer: s(&["parties", "proposer"]),
            acceptor: s(&["parties", "acceptor"]),
            payer: s(&["roles", "payer"]),
            payee: s(&["roles", "payee"]),
            adjudicator: norm(&adjudicator),
            paymaster: norm(&paymaster),
            mode: p.get("mode").and_then(|m| m.as_str()).unwrap_or("commitment").to_string(),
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
            ruling: ruling.map(|r| r.json()),
            evidence: evidence.iter().map(|o| json!({ "id": o.id, "block": o.block, "time": o.landed_at(), "kind": kind(o), "by": o.json().get("by"), "commitment": o.json().get("commitment") })).collect(),
            references,
        });
    }
    out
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
            "adjudicator": JUDGE, "paymaster": ESCROW, "mode": "commitment",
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
}
