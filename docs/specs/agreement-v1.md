# agreement.v1 — the wire shapes (working spec)

**Status:** build spec, 2026-09-15. Follows
`docs/plans/2026-09-15-agreements-design-draft.md`; where they differ this
file wins for code. Terse on purpose.

All objects are SBO objects on the browserid-pay database
(`sbo+raw://avail:turing:530/`), JSON payloads, posted by the party named
below.

## The id, and one place per writer

`<id> = "agr_" + base64url_nopad(sha256(JCS(proposal payload)))`: `agr_` and
43 base64url characters. The proposal payload has no `id` member, and nor do
the terms; every other entry carries `id`. Two different proposals cannot
share an id.

Each writer has its own place, `/agreements/<id>/<writer>/`, where `<writer>`
is its record identity as one path segment. The root policy lets an identity
create only under its own segment (`/agreements/*/$user/**`), so nobody can
occupy another writer's slot.

| Entry | Path | ID | Writer |
|---|---|---|---|
| proposal | `/agreements/<id>/<proposer>/` | `proposal` | proposer |
| acceptance | `/agreements/<id>/<acceptor>/` | `acceptance` | acceptor |
| evidence | `/agreements/<id>/<writer>/evidence/` | random `ev_…` | either party |
| lock | `/agreements/<id>/<paymaster identity>/` | `lock` | paymaster |
| ruling | `/agreements/<id>/<adjudicator identity>/` | `ruling` | adjudicator |

Reading an agreement, given its id:

1. List `/agreements/<id>/`. The proposal is the object with ID `proposal` at
   `/agreements/<id>/<S>/` where `S` is the payload's `parties.proposer`, the
   record attributes the object to `S`, and the id recomputed from the payload
   equals `<id>`. There is at most one.
2. Read every other entry only at its writer's place, attributed to that
   writer: the acceptance under the acceptor, evidence under each party, the
   lock under the paymaster, the ruling under the adjudicator. The proposal
   names the paymaster by origin; its identity is that of the provider
   listing whose `origin` equals it.
3. Anything else under `/agreements/<id>/` is ignored without error.

## Contract audience

`sbo+raw://avail:turing:530/agreements/<id>` — the audience every party's
`contract:agreement` warrant names. A bundle presented for a contract is
`access_cert~assertion~warrant~config_cert` with assertion `aud` and warrant
`audience` equal to this string.

## Terms (private; canonical JSON, sealed to the adjudicator)

```json
{ "v": 1, "salt": "<32 bytes base64url>", "money_salt": "<32 bytes base64url>",
  "title": "…", "description": "… (unverified prose)",
  "obligations": [ { "by": "a@x", "what": "hand over the ten papers", "deadline_at": 1790000000, "kind": "input" },
                   { "by": "b@y", "what": "deliver the summaries", "deadline_at": 1790600000, "kind": "deliverable", "depends_on": 0 } ],
  "price": { "amount": "50.00", "currency": "USD" },
  "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
  "evidence": "what counts as delivered, in words",
  "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.0 },
  "latest_deadline_at": 1790600000 }
```

Canonical JSON = RFC 8785 (JCS). `H(x) = "sha256:" + hex(sha256(JCS(x)))`.
The commitment reads the terms as two parts, each with its own salt:

- **money** = `{ v, salt: <money_salt>, price, fees, contribution, latest_deadline_at }` (absent members omitted)
- **rest** = the terms without `money_salt` and those four members

`commitment = H({ "money": H(money), "rest": H(rest) })`

One value is signed, so both parts are agreed or neither is. The paymaster
is shown the money part and `H(rest)` and checks them against the
commitment; it never sees the rest. `latest_deadline_at` is the largest
`deadline_at` among the obligations (omitted when none has one); the
acceptor checks that, and that `fees` and `contribution` equal the
proposal's clear copies, before accepting.
Sealed copy — **`sealed-mlkem768-v1`** (the adjudicator's `sealing_key` is a
raw ML-KEM-768 encapsulation key, 1184 bytes, base64url):
`(kct, shared)` = ML-KEM-768.Encaps(rpk), `kct` being 1088 bytes; `key` =
HKDF-SHA256(ikm = shared, salt = kct‖rpk, info = `"agreement.v1 seal"`, 32
bytes); `ct` = ChaCha20-Poly1305(key, nonce = 12 zero bytes, aad = kct,
plaintext = the canonical terms) ‖ 16-byte tag; `sealed` = base64url(kct ‖
ct). Single-use key ⇒ fixed nonce is safe;
anonymous sender. Carried off-chain to the paymaster at lock time and to
the adjudicator on dispute. Reference: `sdk/agreements/src/seal.mjs` (seal) and `crates/judge/src/seal.rs`
(unseal). The judge's listing also carries `sealing_scheme: "sealed-mlkem768-v1"`;
the listing lives at `/providers/adjudicators/<identity>/` with ID `listing`
(root policy: `/providers/adjudicators/$user/**`, `$user` = the attributed
email — grant patterns match paths, not ids).

**Two warrants per agent.** The chain (sbo-core `audience_identifies_db`)
only honours a presentation whose warrant audience is the *bare* database
reference (`sbo+raw://avail:turing:530/`), so on-chain writes use a
ledger-write warrant at that audience (scopes `action:post`,
`path:/agreements/**`, `path:/<me>/**`); the `contract:agreement` warrant at
the contract audience is presented to the paymaster, never to the chain.
Neither the proposal nor the acceptance embeds a presentation: the record
attributes each to its writer.

## Proposal — `Path: /agreements/<id>/<proposer>/`, `ID: proposal`, `Content-Schema: agreement.proposal.v1` (by the proposer)

```json
{ "v": 1, "mode": "commitment",
  "commitment": "sha256:…",              // required in commitment mode
  "terms": { … },                        // only in mode "public" (then no commitment)
  "parties": { "proposer": "a@x", "acceptor": "b@y" },
  "roles":   { "payer": "a@x", "payee": "b@y" },
  "adjudicator": "judge@dsp.fyi",
  "paymaster": "https://pay.dsp.fyi",
  "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.0 },   // clear field (chain may enforce a minimum)
  "fees": { "paymaster": "0.50", "adjudicator": "5.00" },               // clear copy of the terms' fees
  "expires_at": 1789400000 }             // offer expiry, UNIX seconds on the record's clock
```
No `id`: the id is this payload's hash. It is known before the proposal is
posted, so the contract audience can name it.

## Acceptance — `Path: /agreements/<id>/<acceptor>/`, `ID: acceptance` (by the acceptor)

```json
{ "v": 1, "id": "agr_…" }               // plus optional "min_reputation": { "indexer", "score" }
```
It names no proposal hash: it sits under the id, and the id is that hash.

A contract exists iff `proposal` precedes `acceptance` in chain order.
Binding at acceptance; active at lock.

## Lock — `Path: /agreements/<id>/<paymaster identity>/`, `ID: lock`, `Content-Schema: agreement.lock.v1` (by the paymaster named in the proposal)

```json
{ "v": 1, "id": "agr_…", "locked_at": 1760000000 }
```
No amount. The paymaster holds price + fees + contribution against the
payer's account and keeps the sealed terms.

## Evidence — `Path: /agreements/<id>/<writer>/evidence/`, `ID: <random>` (by either party, each at its own place)

```json
{ "v": 1, "id": "agr_…", "kind": "delivery" | "acknowledgement" | "dispute" | "response",
  "by": "b@y", "commitment": "sha256:…", "note": "… (unverified)",
  "reveals": [ { "evidence_id": "ev_…", "sha256": "sha256:…" } ] }   // response only
```
`delivery`: commitment over the deliverable (or the deliverable inline when
public). `acknowledgement` by the payer releases escrow. `dispute` by either
party opens Flow 3. `response`: the disputed-against party's answer — a note
and the hashes of the delivery commitments it is opening (the contents go to
the adjudicator off chain; the chain records that they were opened).
`by` equals the writer; an entry that says otherwise is ignored.

### Dispute response phase

Filing a dispute opens a case at the adjudicator in state `open` with a
**response window** (`respond_by`, adjudicator-configured, UNIX seconds on
the record's clock). A window that decides whether a party forfeited their
right to answer must not rest on any party's clock.
The other party may answer once within it: `POST <adjudicator>/api/cases/<id>/respond
{ presentation (adjudicator audience), note?, reveals: [{ evidence_id, content }] }`
— the adjudicator checks each reveal's `sha256(content)` (string as-is, JSON
in canonical form) against the commitment on that delivery evidence and
records it as `matched` or not. The adjudicator rules when the response is
in, or when the window passes with none. `GET /api/cases/<id>` shows the
window and whether a response exists; `GET /api/cases?party=<identity>`
lists a party's cases. A commitment opened in a matching reveal is judged
as delivered content; a mismatching reveal counts against the revealer; an
unanswered window counts against the non-responder only where the terms
obliged them. The record's order is the truth: every confirmed entry carries its place in
that order (`block`, used only to sort, never for arithmetic) and the `time`
the record included it. Evidence reaches the adjudicator sorted by order,
with unconfirmed writes last.

**Timing is measured on the record's clock.** Every contractually meaningful
time — obligation deadlines, offer expiry, the delivery response window, the
adjudicator's response window — is a time in UNIX seconds, and a duration is
a number of seconds. Two things are read against it, both given by the
record: the inclusion time of each confirmed entry, and the record's current
time. Not any party's clock, and not any time written in a payload, which is
the writer's claim about itself and is validated by nothing.

- An entry met a deadline when `entry.time <= deadline`; it is late when
  `entry.time > deadline`.
- A deadline has passed when the record's current time is past it.
- An unconfirmed entry has no time: it has not landed and has met no
  deadline.
- A reader that cannot learn the record's current time decides nothing.

**Typed obligations** (`docs/specs/evidence-patterns.md`): each obligation
MAY carry `kind` — `"input"` (something a party must hand over first, met by
a receipt), `"deliverable"` (default, met by a delivery), `"payment"` (met by
the escrow lock) — and `depends_on` (index of the obligation it needs; its
deadline slides by that one's lateness). Missing `kind` = deliverable,
missing `depends_on` = none.

Two more evidence kinds serve the input handoff pattern:

```json
{ "v": 1, "id": "agr_…", "kind": "handoff", "by": "a@x",
  "commitment": "sha256:…", "manifest": { "count": 10, "items": [ { "name": "…", "size": 1234 } ] },
  "obligation": 0, "note": "… (unverified)" }
{ "v": 1, "id": "agr_…", "kind": "receipt", "by": "b@y",
  "handoff": "<evidence id of the handoff>", "ok": true, "obligation": 0 }
```
`handoff`: the provider's commitment over the inputs it sent off-chain (plus
a manifest for the reader). `receipt`: the receiver's answer — `ok: true`
when the received content hashes to the commitment, `ok: false` with
`reason` when it does not or nothing usable arrived (contested).

## Ruling — `Path: /agreements/<id>/<adjudicator identity>/`, `ID: ruling` (by the adjudicator named in the proposal)

```json
{ "v": 1, "id": "agr_…", "outcome": "payee" | "payer" | "split",
  "split": { "payee": "30.00", "payer": "20.00" },   // outcome "split" only; sums to the price
  "fee": "escrow",                                  // who bears the adjudicator fee: "escrow" (default, from the escrowed fee, which the payer funded) | "payer" (same as "escrow") | "payee" (taken from the payee's share, refunded to the payer)
  "reasoning": "… (unverified prose)" }
```
The paymaster honors one ruling per contract, only from the named
adjudicator, delivered to it by that adjudicator's own presentation
(audience = the paymaster). A ruling is issued only after the dispute
response phase (above): on the counterparty's response, or when the
window lapses.

## Paymaster escrow API

| route | who | body |
|---|---|---|
| `POST /api/escrow/lock` | payer's agent | `{ presentation (contract audience), acceptance_bundle (the payee's presentation for the contract: the acceptance's `bundle`, or the proposal's when the proposer is the payee), proposal: <proposal payload>, money, rest_hash, sealed_terms }` → `{ lock }` — `money` is the opened money part of the terms and `rest_hash` is `H(rest)`; refused with `terms_mismatch` unless they hash to the proposal's commitment and the money part's `fees` and `contribution` equal the proposal's. For a public proposal the money part is read from the proposal's `terms` instead |
| `POST /api/escrow/<id>/acknowledge` | payer's agent | `{ presentation (contract audience) }` → releases to payee, pays fees + contribution, returns adjudicator fee |
| `POST /api/escrow/<id>/dispute` | either party's agent | `{ presentation (contract audience) }` → freezes; returns `{ sealed_terms }` for the adjudicator |
| `POST /api/escrow/<id>/ruling` | the adjudicator | `{ presentation (paymaster audience, identity = named adjudicator), ruling }` → settles per ruling |
| `GET /api/escrow/<id>` | any party | state: `binding` / `locked` / `released` / `disputed` / `ruled` |

**Parties are acting identities; accounts are their grantors.** Every
identity in `parties`/`roles`/`adjudicator` is the agent that presents —
the warrant grantee — and the paymaster matches it against the caller's
grantee. Money never touches an agent: the payer's grantor (from the lock
presentation) is debited and refunded, the payee's grantor (from
`acceptance_bundle`) is credited, and the escrow view exposes both as
`payer_account` / `payee_account`. The adjudicator is paid as named.

The `contract:agreement` scope's `cap` bounds `price + fees + contribution`;
`counterparties` (if present) must cover the other party; `max_duration`
(if present) must cover the latest obligation deadline, which the paymaster
reads from the money part (`latest_deadline_at`) and records alongside the
record time of the lock. Those two also size the abandonment backstop. The
deadline and the warrant expiry are both UNIX seconds, so they are compared
directly.

## Attestations (Attestation spec layout)

After settlement each party MAY post `/u/<issuer>/attestations/<subject>/agreement:completed`
(value `{ "contract": "agr_…" }`) and the paymaster posts
`agreement:settled`; on a ruling the adjudicator posts `agreement:ruled` on
both parties and the paymaster `agreement:disputed`.

Reputation-bearing fields (2026-09-16, `docs/plans/2026-09-16-reputation-design-draft.md`;
all additive, never the amount):

- paymaster `agreement:settled` / `agreement:disputed` value:
  `{ "contract", "outcome", "role": "payer"|"payee", "value_band": "lt10"|"10-100"|"100-1k"|"1k-10k"|"gte10k", "currency" }`.
- adjudicator `agreement:ruled` value: `{ "contract", "outcome", "role",
  "share": "<0..1, 4 decimals>" (this subject's share of the price),
  "late": bool (this subject missed a deadline after sliding for
  dependencies), "partial": bool (performance proven was some but not all),
  "disputed_by", "responded": bool, "reveals_matched": bool }` — the last two
  describe the disputed party; they are `true` on the disputer's own record.
  The ruling object itself gains `late_party` (`payee`|`payer`|`none`) and
  `partial`.

Scores are never on chain: an indexer computes a scorecard from these
(`GET https://index.dsp.fyi/v1/reputation?subject=…`, formula
`browserid-pay-reputation-v1`, signed by the indexer) — one indexer's view.

## Providers (discovery)

`Path: /providers/paymasters/<identity>/` and `/providers/adjudicators/<identity>/`,
`ID: listing`, `Content-Schema: provider.v1`, posted by `<identity>` (its
attributed email — the root policy grants `post` on
`/providers/<kind>/$user/**`; the identity is a path segment because grant
patterns match an object's path, never its id). Readers list the `/providers/<kind>/`
prefix and keep objects whose id is `listing` and whose path segment equals
the payload's `identity`:
```json
{ "v": 1, "identity": "judge@dsp.fyi", "origin": "https://judge.dsp.fyi",
  "price": { "amount": "5.00", "currency": "USD" }, "sealing_key": "<ML-KEM-768 key, base64url>",
  "conformance": "browserid-pay-adjudicator-v1" }
```
