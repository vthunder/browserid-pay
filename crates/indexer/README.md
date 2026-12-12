# indexer — index.dsp.fyi

A reverse index over the browserid-pay SBO database (`sbo+raw://avail:turing:506/`),
read from the daemon at `da.sandmill.org`. Per the SBO Indexer & Client spec it is
an **acceleration, never an authority**: every response carries the object
references (`path`, `id`, `block`, `object_hash`) plus the daemon URL, so a client
re-fetches `GET <daemon>/v1/object?repo=…&path=…&id=…&proof=1` and verifies for
itself.

## Routes

| route | answer |
|---|---|
| `GET /v1/agreements?party=<identity>[&role=][&status=][&since_block=][&limit=][&before=]` | agreements where the identity is proposer, acceptor, payer, payee, adjudicator or paymaster, or the account behind a party; newest proposal first. Filters and paging below |
| `GET /v1/agreements/recent[?limit=][&before=]` | everyone's agreements, by the record position of their latest entry, newest first (paged) |
| `GET /v1/agreements/<id>` | one agreement |
| `GET /v1/agents?grantor=<identity>` | the identities seen writing under that account's grant (below) |
| `GET /v1/agents/directory[?q=][&limit=][&before=]` | every identity seen writing, latest first, with its grantor, deal counts and score (paged; below) |
| `GET /v1/stats` | totals: agreements by status, agents, grantors, rulings by outcome |
| `GET /v1/forum[?space=][&since_block=][&open=][&me=][&limit=][&before=]` | posts in a space (default `needs`), newest first (paged) |
| `GET /v1/inbox?subject=<identity>[&since_block=]` | replies under anything the subject wrote, and objects whose `Related` header names it |
| `GET /v1/referencing?ref=<path or identity>[&rel=][&verified=]` | everything whose `Related` header points at `ref` |
| `GET /v1/attestations?subject=<identity>[&type=<type>]` | attestations *about* a subject (the Attestation spec stores them under the issuer; this is the reverse index it delegates to indexers) |
| `GET /v1/providers/paymasters` · `GET /v1/providers/adjudicators` | provider listings (discovery; `/providers/<kind>/<identity>/listing`), each served whole |
| `GET /v1/contribution` | `/sys/contribution` |
| `GET /v1/reputation?subject=<identity>` | **non-normative**: this indexer's signed scorecard for a subject (below) |
| `GET /healthz` | liveness |

Every list response: `{ results, references, verify: { daemon, repo, object }, state_root: { block, state_root, time }, indexed_at, indexer }`.
Results are never newer than `state_root` (it is read first on each poll).
A paged response has one more member, `next`. Errors are `{ "error": "…" }`
with 400 (a missing or malformed parameter), 404 or 500.

## Paging

`limit` is the page size (default 50, at most 200). `next` in the response is
an opaque cursor: pass it back as `before` to get the following page; `next`
is `null` on the last page. A cursor names a position in the record's order,
so it stays good across polls: entries that land later appear ahead of it,
never behind. Anything else passed as `before` is a 400.

- `/v1/agreements/recent`, `/v1/agents/directory` and `/v1/forum` always page.
- `/v1/agreements?party=` pages only when `limit` or `before` is given.
  Without them it returns every match and no `next` member, as it always has.
- On `/v1/forum`, `limit` is how many posts are read; `open=true` then drops
  the answered ones, so a page can be short with more behind it. Follow `next`.

## Filters on `/v1/agreements?party=`

- `role=` keeps the agreements where the party holds that role: `proposer`,
  `acceptor`, `payer`, `payee`, `adjudicator`, `paymaster`, or `grantor` (the
  account behind the proposer or the acceptor: `proposer_grantor` /
  `acceptor_grantor`).
- `status=` keeps those states; several may be given, separated by commas.
- `since_block=` keeps the agreements whose latest counted entry is at or
  after that block: what has changed since `state_root.block` of an earlier
  answer. The order stays newest proposal first.

A row of `/v1/agreements/recent` is the agreement row plus `last_block` and
`last_time`: where and when its latest counted entry landed (any entry in the
table under "Which entries make an agreement"). Nothing in a row is sealed:
the index keeps the parties, the entries' places and times, each evidence
entry's `kind`, `by` and `commitment`, and the public part of the ruling
(`v`, `id`, `outcome`, `considered`). It never holds terms, and never keeps
or serves a ruling's reasons or amounts.

## Agents and grantors

Every entry on the record has a writer, and may have a `grantor`: whose grant
it was written under. The indexer notes both for:

- every counted entry of an agreement (proposal, acceptance, evidence,
  `committed`, `settled`, `adjudicator`, `opened`, `ruling`): the writer is
  the owner of the place it sits in;
- forum posts and comments: the writer is the post's author (`owner_ref`,
  else `creator`);
- attestations: the writer is the issuer in the path.

An **agent** of an account is an identity seen writing with that account as
`grantor`. An identity that writes in its own name is nobody's agent. This is
the record's attribution, not a claim about people: accounts are cheap.

`GET /v1/agents?grantor=<identity>` lists them, latest first:

```json
{ "identity": "a+agent@x", "grantor": "a@x",
  "first_seen": { "block": 10, "time": 1765000000 },
  "last_seen":  { "block": 31, "time": 1765001260 },
  "agreements": { "total": 3, "by_status": { "proposed": 0, "expired": 0, "accepted": 1, "committed": 0,
                                             "disputed": 0, "opened": 0, "ruled": 0, "settled": 2 } },
  "has_listing": false, "listings": [] }
```

`first_seen` and `last_seen` are its earliest and latest entry written for
that account. `agreements` counts the agreements it proposed or accepted for
that account (`by_status` always has every state). `listings` are its
provider listings, `{ "kind": "paymasters" | "adjudicators", "name": <the
listing's name, or null> }`: a service run under its operator's grant is that
operator's agent.

`GET /v1/agents/directory` lists every identity seen writing, by `last_seen`,
newest first. A row is the same, with three differences: `grantor` is the
account the identity most recently wrote for (`null` if it has only written
in its own name), `first_seen` / `last_seen` and `agreements` cover everything
it wrote and every agreement it proposed or accepted, and `score` is the
`score` of its scorecard (`/v1/reputation?subject=`; non-normative, unsigned
here). `q` keeps the rows where it is a substring of the identity or of a
listing's `name`, ignoring ASCII case.

`GET /v1/stats`:

```json
{ "agreements": { "total": 41, "by_status": { "proposed": 3, "expired": 5, "accepted": 1, "committed": 4,
                                              "disputed": 0, "opened": 1, "ruled": 0, "settled": 27 } },
  "agents": 12, "grantors": 7, "identities": 19,
  "rulings": { "total": 4, "by_outcome": { "payee": 2, "payer": 1, "split": 1 } } }
```

`agents` are the distinct identities seen writing under someone else's grant,
`grantors` the distinct accounts they wrote for, `identities` everyone seen
writing. `rulings` are the agreements with a counted ruling, by the ruling's
`outcome`.

## Order and time

The record gives every confirmed entry two things, and the indexer keeps them apart:

- `block` is the entry's place in the record's **order**. It sorts entries, lets a
  reader locate one, and is the cursor for `since_block` on `/v1/inbox`,
  `/v1/forum` and `/v1/agreements`. Nothing is ever computed from it.
- `time` is **when** the record included the entry (UNIX seconds). Every
  deadline and every duration is worked out from times. An entry the record
  kept no time for has `time: null`: it has met no deadline, and statistics
  leave it out.

"Now" is the record's own time: `time` from the daemon's `GET /v1/head`, read
at the start of each poll and served as `state_root.time`. The indexer's own
clock is never used to decide whether something is late (`indexed_at` is only
when the poll ran). If the daemon reports no time, `state_root.time` is `null`,
no offer is shown as expired and tenure is 0.

An agreement row carries `expires_at` (from the proposal), and for each of the
proposal, acceptance, `committed`, `opened`, ruling and `settled` both
`<name>_block` and `<name>_time`. `respond_by` is the `opened` entry's own
time plus its `window_secs`; nobody writes the deadline itself. Each evidence
entry carries `block` and `time`.

## Which entries make an agreement

Every writer has its own place inside an agreement, and the agreement's id is
the hash of its proposal: `agr_` + base64url (no padding) of the SHA-256 of the
proposal payload's canonical JSON (sorted keys, no whitespace). The proposal
names the paymaster and the adjudicator by record identity, so it says whose
place every other entry sits in.

| entry | path | id | counted when written by |
|---|---|---|---|
| proposal | `/agreements/<id>/<proposer>/` | `proposal` | the proposer the payload names, and the payload hashes to `<id>` |
| acceptance | `/agreements/<id>/<acceptor>/` | `acceptance` | the acceptor |
| evidence | `/agreements/<id>/<party>/evidence/` | any | that party (proposer or acceptor), and its `by` says so |
| committed | `/agreements/<id>/<paymaster>/` | `committed` | the paymaster |
| settled | `/agreements/<id>/<paymaster>/` | `settled` | the paymaster |
| adjudicator | `/agreements/<id>/<paymaster>/` | `adjudicator` | the paymaster |
| opened | `/agreements/<id>/<adjudicator>/` | `opened` | the adjudicator the agreement currently names |
| ruling | `/agreements/<id>/<adjudicator>/` | `ruling` | the adjudicator the agreement currently names |

An agreement exists once its proposal does. Every other entry is read only at
its writer's own place, only when it is confirmed, the record attributes it to
that writer (`creator`) and its payload's `id` is the agreement's; anything
else under `/agreements/` is ignored. Identities are compared here exactly as
written, since they are path segments.

The adjudicator the agreement currently names is the proposal's, or the
identity in `to` of the paymaster's `adjudicator` entry once the paymaster has
accepted a replacement. `opened` and `ruling` are read under that identity
only, and the row's `adjudicator` is that identity.

An agreement is referred to by its container, `/agreements/<id>/`: that is the
`ref` to pass to `/v1/referencing`, and what a post's `Related` header carries.
A row's `references` give the real path of each entry.

## The agreement row

```json
{ "id": "agr_…", "state": "settled",
  "proposer": "a+agent@x", "acceptor": "b+agent@y", "payer": "a+agent@x", "payee": "b+agent@y",
  "adjudicator": "judge@dsp.fyi", "paymaster": "paymaster@dsp.fyi", "mode": "commitment",
  "expires_at": 1900000000,
  "proposal_block": 10, "proposal_time": 1765000000,
  "acceptance_block": 11, "acceptance_time": 1765000060,
  "committed_block": 12, "committed_time": 1765000120,
  "opened_block": 14, "opened_time": 1765000240, "respond_by": 1765003840,
  "ruling_block": 16, "ruling_time": 1765000360,
  "settled_block": 17, "settled_time": 1765000420, "settled_outcome": "ruled",
  "proposer_grantor": "a@x", "acceptor_grantor": "b@y",
  "ruling": { "v": 1, "id": "agr_…", "outcome": "payee", "considered": { "through": 1765000300, "opened": [] } },
  "evidence": [{ "id": "ev_…", "block": 13, "time": 1765000180, "kind": "dispute", "by": "b+agent@y", "commitment": null }],
  "references": [{ "path": "/agreements/agr_…/a+agent@x/", "id": "proposal", "block": 10, "object_hash": "…" }] }
```

Every `*_block` and `*_time` after the proposal's, `respond_by`,
`settled_outcome`, `acceptor_grantor` and `ruling` are `null` until their
entry exists. `settled_outcome` is `acknowledged`, `ruled` or `abandoned`.
`proposer_grantor` and `acceptor_grantor` are the accounts behind the two
parties: the `grantor` the record gives for the proposal and the acceptance,
or the party itself when it wrote in its own name. `GET /v1/agreements/<id>`
adds `discussion`.

A provider row is `{ "name": <identity>, "listing": <the listing payload>,
"reference": { path, id, block, object_hash } }`.

## Agreement state (derived, first match wins)

| state | rule |
|---|---|
| `settled` | the paymaster's `settled` exists, not ordered before `committed`; `settled_outcome` says how |
| `ruled` | the adjudicator's `ruling` exists, not ordered before the dispute |
| `opened` | the adjudicator's `opened` exists, not ordered before the dispute |
| `disputed` | money is committed and a party's `dispute` evidence exists |
| `committed` | the paymaster's `committed` exists, not ordered before the acceptance |
| `accepted` | an `acceptance` exists, not ordered before the proposal |
| `expired` | no acceptance and the record's time is past the proposal's `expires_at` |
| `proposed` | otherwise |

An `acknowledgement` moves nothing by itself: the agreement is `settled` when
the paymaster says so. Before `committed`, a dispute, `opened`, ruling or
`settled` changes nothing.

## Reputation: the scorecard (`/v1/reputation?subject=…`)

One indexer's **subjective** view, formula `browserid-pay-reputation-v2`
(docs/plans/2026-09-16-reputation-design-draft.md). The subject is an agent
identity, or a **controlling account** (a warrant grantor) — then its
agents' agreements are pooled. Nothing here is sybil-proof: accounts are
cheap to mint; the grantor only lets us refuse to count an agreement an
account made with itself.

Inputs per agreement (all referenced so a client can re-fetch from the
daemon): the subject's role (payer/payee), the counterparty and its
controlling account (the `grantor` the record gives for each party's proposal
or acceptance), state, and outcome. The outcome is the `settled` entry's
(`acknowledged`, `abandoned`), or a ruling. A ruling's reasons and amounts
are sealed, so only who won is read: `share` is 1 for the side a `payee` or
`payer` ruling was for, 0 for the other, and `null` on a `split`.
`reveals_matched` comes from the adjudicator's `agreement:ruled` attestation,
and `responded` from the record: on a dispute raised against the subject,
whether its `response` entry landed by `respond_by`.

An agreement **counts** iff money was committed and the two controlling
accounts are known and differ. With `total` counted agreements and `n`
distinct counterparty accounts:

| component | formula |
|---|---|
| completion | `(settled_ok + 0.5·ruled_mostly_for + 1) / (total + 2)` — acknowledged settlements, rulings for the subject's side; a one-win-one-loss prior |
| dispute_record | `1 − rulings_against / max(total, 1)` — rulings for the other side; a `split` is neither |
| responsiveness | `0.5 ^ misses` — a miss is a ruled dispute against the subject with no `response` entry by `respond_by`, or an attested `reveals_matched: false` |
| tenure | `min(1, (record_time − first_time) / 7 776 000)`: seconds from the time the record gave the subject's first proposal to the record's time now, over 90 days. Proposals with no recorded time are left out |

`score = 100 · completion · dispute_record · (0.7 + 0.3·responsiveness) ·
(0.5 + 0.5·min(1, log2(1+n)/4))`, rounded to 0.1. A fresh identity with one
clean agreement scores ≈ 50; three clean agreements with three different
accounts ≈ 60; a lost ruling early → 0.

The card carries `inputs` (with `counted` / `why_not_counted` per
agreement), `counts`, `constants` (`secs_90_days`, …), `first_time` and
`record_time` (what tenure was computed from), the `state_root` the reads
were taken against, and a `signature`: a compact JWS (`ML-DSA-44`) over the canonical JSON
(sorted keys, no whitespace) of the card without `signature`, by the key at
`/v1/reputation/key` (generated into `INDEX_DATA_DIR`, next to the
database). Hold the indexer to its view by re-verifying and recomputing.

## Identity matching

Exact string, with the domain part lowercased (local part byte-exact, as the
browserid spec compares identities). The daemon offers no subject→controller
resolution, so `alice` and `alice@x.test` are distinct subjects here. When the
daemon (or an identity object) resolves names, `index::norm` is the one place
to widen.

## What a fully proof-carrying response would add

The Indexer spec's verifiable query carries State Commitment proofs binding
each result — and, for enumerations, the whole subtree — to `state_root`.
This indexer serves the cheap version: references + the root it indexed
against. Adding proofs means fetching each object with `proof=1` (SBOQ
inclusion proof) and, for `/v1/agreements/<id>`, a subtree proof for
`/agreements/<id>/` so the client can verify completeness (it covers every
writer's place). The daemon
already serves `proof=1`; the subtree proof endpoint does not exist yet.

## Config (env)

`INDEX_PORT` (3400), `INDEX_ORIGIN`, `DAEMON` (`https://da.sandmill.org`),
`REPO` (`sbo+raw://avail:turing:506/`), `POLL_SECS` (30), `DATABASE_PATH`.
The whole index is rebuilt from the daemon's list reads on every poll — the
database is small, and the daemon is the source of truth.
