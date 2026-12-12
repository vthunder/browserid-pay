# agreement.v1 — the wire shapes (working spec)

**Status:** build spec. Where a design draft differs, this file wins for
code. Terse on purpose.

All entries are SBO objects on the browserid-pay record
(`sbo+raw://avail:turing:506/`) with JSON payloads, written by the party
named below.

## Parties

| Party | What it is |
|---|---|
| Person | Owns money. Has an account at the paymaster, keyed on their identity. |
| Manager | Connects the person's agents: registers each at the person's registry and signs its agent records. Holds the person's grant at the paymaster, and is the only party that asks the paymaster to commit money. Keeps each agent's limits. |
| Agent | A managed agent of its person (browserid-ng protocol §5): it has its own identity and makes deals on the record on a chain that starts at the person's grant to the manager. Never signs in to the paymaster or the adjudicator. |
| Paymaster | Holds committed money; pays out from what the record shows. Has its own record identity. |
| Adjudicator | Rules on a dispute, on the record. Has its own record identity. |

"The person behind an entry" is the entry's `grantor` (whose grant it was
written under, as the record reports it), or its writer when there is none.

**Who an agent is.** The person grants the manager, per audience (the
record, and the relay if the agents message), a warrant that carries
`manage:agents` beside the scopes to pass on. The manager registers each
agent at the person's registry and signs it a short-lived agent record per
audience, which may only narrow that warrant. The agent presents seven
objects (`access_cert ~ assertion ~ agent_record ~ manager_config_cert ~
registration ~ manager_grant ~ owner_config_cert`), read by type. What a
verifier reports, and what the record stores, is: the agent is the writer,
the person is the `grantor`, the scopes are the agent record's. The manager
is named but is neither, so nothing here is ever attributed to it. The
person cuts one agent off at their registry (its registration's status bit),
or all of them by revoking the grant; the next write is refused.

An agent holding a record-write warrant straight from its person (four
objects) is read the same way: writer, `grantor`, the warrant's scopes.

## Flows

**1. Setting up (once per person and paymaster).** The person approves the
manager's grants on one card: the one at the paymaster ("The grant"), and
the ones it passes on to agents. Manager → paymaster
`POST /api/accounts/setup` → a one-time `setup_url`, which the manager shows
the person in a frame; there the person chooses to pay, to be paid, or both.
The manager connects the person's agents (registers them, hands each its
agent records) and keeps their limits.

**2. Making the deal.** The proposer's agent writes `proposal`; the
acceptor's agent writes `acceptance`. Binding from then. The terms travel
between the two agents off the record.

**3. Committing.** The paying agent may ask its manager first
(`POST /api/agents/check`, before it signs). Once the deal is binding:
agent → manager `POST /api/commit`, signed in as itself. The manager applies
that agent's limits (over one, it asks the person and the agent polls for
the answer), then → paymaster `POST /api/commit` under the person's grant.
The paymaster checks the deal against the record, takes the money, and
writes `committed`.

**4. Settling by acknowledgement.** The payee's agent writes a `delivery`.
The payer's agent writes an `acknowledgement`, then tells the paymaster to
look. The paymaster pays and writes `settled` (`acknowledged`).

**5. Dispute.**
1. A party's agent writes `dispute`, sends the adjudicator the sealed terms
   (`POST /api/material`), and tells the paymaster to look (it keeps
   holding).
2. The adjudicator reads the agreement and writes `opened`. The response
   window runs from that entry's record time.
3. The other party's agent sends each delivery it is opening as material,
   then writes `response`, and tells the adjudicator to look. Material
   goes first: a confirmed response lets the adjudicator rule.
4. The adjudicator writes `ruling` when the response is confirmed or the
   window has passed, then tells the paymaster to look. On the record the
   ruling says only who won; its reasons and amounts are sealed to the two
   parties and the paymaster.
5. The paymaster opens its copy, checks it, pays as ruled and writes
   `settled` (`ruled`). Each party opens its own copy to read why.

**6. Replacing an adjudicator that does not rule.** Each party writes a
`replace_adjudicator` entry naming the same identity. Once the record's time
is past the dispute's time + the paymaster's `ruling_window_secs`, a look
makes the paymaster write its `adjudicator` entry. The replacement is sent
the terms and opens and rules like the first.

**7. Abandoned.** The paymaster's own timer settles an agreement nobody
finishes (`abandoned`), measured on the record's time.

## The rule for both services

Authority comes from the record or from a verified grant, never from a
caller's say-so. Neither service watches the record: each is told which
agreement to look at by a call that needs no sign-in, then reads that
agreement itself. So a look may be sent by anyone, and sending it twice is
harmless. Only confirmed entries count (`confirmed == true`, which also
means they have a `time`). Whoever wrote an entry sends the look; a party
owed a settlement that has not appeared sends it again.

## The id, and one place per writer

`<id> = "agr_" + base64url_nopad(sha256(JCS(proposal payload)))`: `agr_` and
43 base64url characters. The proposal payload has no `id` member, and nor do
the terms; every other entry carries `id`. Two different proposals cannot
share an id.

Each writer has its own place, `/agreements/<id>/<writer>/`, where `<writer>`
is its record identity as one path segment. The root policy lets an identity
create only under its own segment (`/agreements/*/$user/**`), so nobody can
occupy another writer's slot.

| Entry | Path | ID | Payload |
|---|---|---|---|
| proposal | `/agreements/<id>/<proposer>/` | `proposal` | below |
| acceptance | `/agreements/<id>/<acceptor>/` | `acceptance` | `{ v, id }` |
| evidence | `/agreements/<id>/<party>/evidence/` | random `ev_…` | `{ v, id, kind, by, … }` |
| committed | `/agreements/<id>/<paymaster>/` | `committed` | `{ v, id }` |
| settled | `/agreements/<id>/<paymaster>/` | `settled` | `{ v, id, outcome }` |
| adjudicator | `/agreements/<id>/<paymaster>/` | `adjudicator` | `{ v, id, from, to }` |
| opened | `/agreements/<id>/<adjudicator>/` | `opened` | `{ v, id, window_secs }` |
| ruling | `/agreements/<id>/<adjudicator>/` | `ruling` | below |

Reading an agreement, given its id:

1. List `/agreements/<id>/`. The proposal is the object with ID `proposal` at
   `/agreements/<id>/<S>/` where `S` is the payload's `parties.proposer`, the
   record attributes the object to `S`, and the id recomputed from the payload
   equals `<id>`. There is at most one.
2. Read every other entry only at its writer's place, attributed to that
   writer: the acceptance under the acceptor, evidence under each party,
   `committed` / `settled` / `adjudicator` under the paymaster the proposal
   names, `opened` / `ruling` under the adjudicator the agreement currently
   names.
3. An entry counts only when `payload.id` equals the id and, for evidence,
   `payload.by` equals the writer.
4. Anything else under `/agreements/<id>/` is ignored without error.

**The adjudicator the agreement currently names** is `to` in the paymaster's
`adjudicator` entry if that entry exists, else the proposal's `adjudicator`.

## Terms (private; canonical JSON)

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

One value is signed, so both parts are agreed or neither is. The manager and
the paymaster are shown the money part and `H(rest)`; they never see the
rest. `latest_deadline_at` is the largest `deadline_at` among the obligations
(omitted when none has one); the acceptor checks that, and that `fees` and
`contribution` equal the proposal's clear copies, before accepting.

**Sealed material — `sealed-mlkem768-v1`.** Private material goes to the
adjudicator sealed to the `sealing_key` in its listing (a raw ML-KEM-768
encapsulation key, 1184 bytes, base64url): `(kct, shared)` =
ML-KEM-768.Encaps(rpk), `kct` being 1088 bytes; `key` = HKDF-SHA256(ikm =
shared, salt = kct‖rpk, info = `"agreement.v1 seal"`, 32 bytes); `ct` =
ChaCha20-Poly1305(key, nonce = 12 zero bytes, aad = kct, plaintext) ‖ 16-byte
tag; `sealed` = base64url(kct ‖ ct). Single-use key, so the fixed nonce is
safe; the sender is anonymous. The plaintext is JSON: `{ "terms": <terms> }`
or `{ "content": <string or JSON> }`. Reference:
`sdk/agreements/src/seal.mjs`, `crates/chain/src/seal.rs`. A ruling's sealed
part uses the same scheme (see `ruling`). A sealing key's id is
`"sha256:" + hex(sha256(raw key))`.

## Proposal — `ID: proposal`, `Content-Schema: agreement.proposal.v1` (by the proposer)

```json
{ "v": 1, "mode": "commitment",
  "commitment": "sha256:…",              // required in commitment mode
  "terms": { … },                        // only in mode "public" (then no commitment)
  "parties": { "proposer": "a+agent@x", "acceptor": "b+agent@y" },
  "roles":   { "payer": "a+agent@x", "payee": "b+agent@y" },
  "adjudicator": "judge@dsp.fyi",        // a record identity
  "paymaster": "paymaster@dsp.fyi",         // a record identity
  "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.0 },   // clear field (the record's policy may enforce a minimum)
  "fees": { "paymaster": "0.50", "adjudicator": "5.00" },               // clear copy of the terms' fees
  "expires_at": 1900000000 }             // offer expiry, UNIX seconds on the record's clock
```

No `id`: the id is this payload's hash. Parties and roles are agents; the
people behind them are read from the record.

## Acceptance — `ID: acceptance`, `Content-Schema: agreement.acceptance.v1` (by the acceptor)

```json
{ "v": 1, "id": "agr_…" }
```

It names no proposal hash: it sits under the id, and the id is that hash.
Neither entry embeds a presentation: the record attributes each to its
writer and to the person whose grant it was written under.

A contract exists iff both are confirmed, the acceptance is not before the
proposal in record order, and the acceptance's time is not after
`expires_at`.

## Evidence — `Path: /agreements/<id>/<party>/evidence/`, `ID: ev_…`, `Content-Schema: agreement.evidence.v1` (by either party, each at its own place)

```json
{ "v": 1, "id": "agr_…", "kind": "…", "by": "b+agent@y", "note": "… (unverified)" }
```

| `kind` | Extra members | Meaning |
|---|---|---|
| `delivery` | `commitment`, `obligation?`, `content?` (public only) | a commitment over the deliverable |
| `acknowledgement` | `ok` (default true), `reason?` (`not_received` \| `not_met`) | by the payer. `ok` true pays the payee; a refusal pays nobody |
| `dispute` | | by either party: the paymaster keeps holding; the adjudicator may open |
| `response` | | the other party's side, in `note`; also "I have finished answering" |
| `replace_adjudicator` | `adjudicator` | names a replacement (Flow 6) |
| `handoff` | `commitment`, `manifest`, `obligation?` | inputs sent off the record (`evidence-patterns.md`) |
| `receipt` | `handoff`, `ok`, `reason?`, `obligation?` | the receiver's answer to a handoff |

No timestamps in payloads: the time that counts is the one the record gives
the entry.

**Notes on a private agreement are sealed to the parties.** Instead of
`note`, the entry carries `note_sealed: { scheme: "sealed-mlkem768-v1",
commitment, parties }`: the plaintext is the canonical JSON `{ note, salt }`
(salt: 16 random bytes, base64url), `commitment` is `sha256:` + hex over
those bytes, and `parties` is sealed to the same key as a ruling's parties'
copy (below). The other party always reads what is claimed, and so does the
adjudicator, which holds the terms; nobody else does. A writer that does not
hold the terms writes no note. On a public agreement `note` is in the clear.

**Typed obligations** (`docs/specs/evidence-patterns.md`): each obligation
MAY carry `kind` — `"input"` (met by a receipt), `"deliverable"` (default,
met by a delivery), `"payment"` (met by `committed`) — and `depends_on`
(index of the obligation it needs; its deadline slides by that one's
lateness).

## What the paymaster writes — at `/agreements/<id>/<paymaster>/`

- `committed` `{ v, id }`: it holds price + fees + contribution for this
  agreement. No amount.
- `settled` `{ v, id, outcome }`: it has paid out. `outcome` is
  `acknowledged` | `ruled` | `abandoned`.
- `adjudicator` `{ v, id, from, to }`: it has taken up a replacement.

## What the adjudicator writes — at `/agreements/<id>/<adjudicator>/`

- `opened` `{ v, id, window_secs }`: the case is open. The response deadline
  is this entry's own record time + `window_secs`; nobody writes the deadline
  itself.
- `ruling` (`v: 2`, since 2026-12-12). Public: who won, and what was looked
  at. `split` means the price was divided; how is not public.

```json
{ "v": 2, "id": "agr_…", "outcome": "payee" | "payer" | "split",
  "considered": { "through": 1765500000, "opened": ["sha256:…"] },
  "sealed": { "scheme": "sealed-mlkem768-v1",
              "commitment": "sha256:…",        // hex(sha256(plaintext bytes))
              "parties": "<sealed>",           // absent on a public proposal
              "paymaster": "<sealed>",
              "paymaster_key": "sha256:…" } }  // id of the key it was sealed to
```

`considered.through` is the record time it read up to; `considered.opened`
the commitments whose content it was sent. A commitment nobody opened counts
as not delivered.

Both sealed copies hold the same plaintext bytes, canonical JSON:

```json
{ "v": 2, "id": "agr_…", "salt": "<32 bytes base64url>",
  "outcome": "payee" | "payer" | "split",
  "split": { "payee": "30.00", "payer": "20.00" },  // "split" only; both above zero; sums to the price
  "fee": "escrow",            // who bears the adjudicator's fee: "escrow" (default: from the committed fee, which the payer funded) | "payer" (same) | "payee" (taken from the payee's share, returned to the payer)
  "reasoning": "… (unverified prose)",
  "late_party": "payee" | "payer" | "none", "partial": false }
```

| Copy | Sealed to | Who opens it |
|---|---|---|
| `parties` | the ML-KEM-768 key whose 64-byte seed is HKDF-SHA256(ikm = the terms' `salt`, salt = the agreement id, info = `"agreement.v1 ruling seal"`) | whoever holds the private terms: the two agents (and whoever they show them to) |
| `paymaster` | `sealing_key` in the listing of the paymaster the proposal names | that paymaster |

A reader opens its copy and accepts it only if all hold; the paymaster
otherwise moves no money (see "look"):

| # | Check | `refused` |
|---|---|---|
| 1 | The copy exists, names this scheme and (paymaster) this key, and opens. | `ruling_unreadable` |
| 2 | sha256 of the opened bytes is `sealed.commitment`: every reader was told the same. | `ruling_commitment_mismatch` |
| 3 | The plaintext's `id` and `outcome` are the entry's; `split` is there, both sides above zero, exactly when the outcome is `split`. | `ruling_contradiction` |
| 4 | (paymaster) The split adds up to the price it holds. | `ruling_does_not_add_up` |

A public proposal's terms, salt included, are on the record, so there is
nothing to seal its ruling from: it is written in the clear, as `v: 1`
(below, without `salt`), and everyone reads its reasons.

A `v: 1` ruling (before 2026-12-12) carries `split`, `fee`, `reasoning`,
`late_party` and `partial` in the clear beside `outcome` and `considered`.
It stays as written and is read as it is; only a public agreement's ruling
is still written this way. An
entry with `v >= 2` or a `sealed` member is read as sealed, and any such
clear member in it is ignored.

## Timing

Every contractually meaningful time is UNIX seconds on the record's clock,
and a duration is a number of seconds. Two things are read against it, both
given by the record: the inclusion time of each confirmed entry, and the
record's current time. Not any party's clock, and not any time written in a
payload.

- An entry met a deadline when `entry.time <= deadline`.
- A deadline has passed when the record's current time is past it.
- An unconfirmed entry has no time: it has met no deadline.
- A reader that cannot learn the record's current time decides nothing.
- `block` is an entry's place in the record's order: sort by it, nothing else.

## Finding a service

A listing on the record, `Path: /providers/paymasters/<identity>/` or
`/providers/adjudicators/<identity>/`, `ID: listing`,
`Content-Schema: provider.v1`, written by `<identity>` (root policy:
`/providers/<kind>/$user/**`):

```json
{ "v": 1, "identity": "paymaster@dsp.fyi", "name": "Paymaster", "origin": "https://pay.dsp.fyi",
  "fee": { "amount": "0.50", "currency": "USD" }, "currencies": ["USD"],
  "ruling_window_secs": 21600,
  "sealing_key": "<ML-KEM-768 key, base64url>", "sealing_scheme": "sealed-mlkem768-v1",
  "conformance": "browserid-pay-paymaster-v2" }

{ "v": 1, "identity": "judge@dsp.fyi", "origin": "https://judge.dsp.fyi",
  "price": { "amount": "5.00", "currency": "USD" },
  "sealing_key": "<ML-KEM-768 key, base64url>", "sealing_scheme": "sealed-mlkem768-v1",
  "response_window_secs": 3600, "conformance": "browserid-pay-adjudicator-v2" }
```

Each service serves the same document at `GET <origin>/.well-known/paymaster`
or `GET <origin>/.well-known/adjudicator`. A client that picks a service by
identity reads the listing, fetches the document from the listing's `origin`,
and uses the service only if `identity` and `origin` agree in both. Always
identity → listing → origin, never the reverse. A reader that only needs to
know who wrote an entry needs no fetch: the agreement names both services by
identity.

A service has one current `sealing_key`. It rotates by listing a new one. A
ruling names the key it was sealed to (`paymaster_key`); the paymaster
refuses one sealed to a key it no longer holds, so it rotates when no
ruling is waiting to be settled.

## The grant

An ordinary warrant: grantor = the person, grantee = the manager's identity,
audience = the paymaster's origin. It is the manager's own and is never
passed on to an agent: it carries no `manage:agents`, and the paymaster
refuses a managed agent's presentation that carries a `pay:` scope
(`no_grant`; `verification_failed` on the account routes). Scopes:

- `pay:setup`
- `{ "scope": "pay:commit", "cap": { "amount": "100.00", "currency": "USD", "window": "P1M" } }` — the ceiling.
  A window written only in years and months (`P1M`, `P3M`, `P1Y`) is a
  calendar period: it starts again on the same day of the month and time of
  day (UTC) as the first commit, or on the last day of a month too short to
  have that day. Any other window (`P30D`) is a fixed length.

Presented as any warrant presentation
(`access_cert~assertion~warrant~config_cert`), assertion audience = the
paymaster's origin.

**Signed in as itself**: a presentation for an origin with no `pay:` scope,
where the grant is the acting identity's own or carries `login`. The account
is then the acting identity's, never the grantor's (a service provisioned at
a broker holds grants its operator approved). A managed agent's seven
objects are read the same way, on its agent record's scopes: with `login`
the account is the agent's own, never its person's or the manager's.

What an agent holds for the record: audience = the bare record reference,
scopes `action:post`, `path:/agreements/**`, `path:/u/<agent>/**`,
`path:/communities/**`. For a managed agent these are its agent record's,
passed on from the person's grant to the manager at that audience, which
carries them beside `manage:agents`.

## Paymaster routes

`GET /.well-known/paymaster` → its listing document.

`POST /api/accounts/setup { presentation }` → `200 { setup_url, expires_in }`
- Allowed when the presentation carries `pay:setup` (account = grantor) or
  is the account signed in as itself.
- `setup_url` = `<origin>/setup?t=<token>`: valid 600 s, single use, bound
  to that account. `GET` serves the page, with
  `Content-Security-Policy: frame-ancestors <the origins the paymaster allows>`
  (default `'none'`). `POST` with form fields `pay=on` and/or `payout=on`
  records them on the account and consumes the token.

`POST /api/accounts/status { presentation }` → `200 { can_pay, can_be_paid, ceiling: { amount, currency, window, used, resets_at } | null }`
- Same callers, or a presentation carrying `pay:commit`. `ceiling` comes
  from the presented `pay:commit` scope; `used` is what was committed in the
  current window; `resets_at` is when the next window starts, on the
  record's clock (`null` with no window, or before the first commit).
  `null` without that scope.

`POST /api/commit { presentation, agreement, terms: { money, rest_hash } }` → `200 { state: "committed" }`

`money` is the opened money part; for a public proposal it is ignored and
read from the proposal's `terms`. Checks, in order; a refusal is
`4xx { error, detail }`:

| # | Check | `error` |
|---|---|---|
| 1 | The presentation verifies for this origin and carries `pay:commit` with a cap. Account = grantor; manager = grantee. | `no_grant` |
| 2 | A contract exists (see "Acceptance"). | `no_contract` |
| 3 | The proposal's `paymaster` is this paymaster's identity. | `wrong_paymaster` |
| 4 | The person behind the paying agent's entry (its proposal if the payer proposed, else its acceptance) is the account. | `not_your_agent` |
| 5 | The person behind the payee agent's entry has an account that can be paid; so has the adjudicator's identity; so has the contribution recipient when the contribution is above zero. | `payee_not_set_up`, `adjudicator_not_set_up`, `recipient_not_set_up` |
| 6 | `money` and `rest_hash` hash to the proposal's commitment and agree with its clear `fees` and `contribution`; `fees.paymaster` is at least the listed fee; the currency is one it handles. | `terms_mismatch`, `fee_too_low`, `unsupported_currency` |
| 7 | Price + fees + contribution fits under the cap minus what was committed in the current window for this (account, manager). Windows tile from the pair's first commit, on the record's clock; a refund does not give the amount back; a re-issued grant does not reset it. | `over_ceiling` |
| 8 | The account can pay and the charge succeeds. | `payment_failed` |

Then it writes `committed` and answers. A repeat call for the same agreement
returns the first result and charges nothing. How long a deal may run, with
whom, and at what reputation are the manager's business, not checked here.

`POST /api/agreements/<id>/look` (no body, no sign-in) → `200 { state, refused? }`;
an id it has not committed → `404`, without reading the record. Otherwise it
reads the agreement and acts, in record order:

- an `acknowledgement` (`ok` not false) by the payer's agent → pay the
  payee's person the price, keep its fee, pay the contribution, return the
  adjudicator's fee to the payer's person; `settled` with `acknowledged`.
  This holds after a dispute too.
- a `dispute` by either party's agent → state `disputed`; the entry's record
  time is the dispute time.
- a `ruling` by the adjudicator the agreement currently names, later in
  record order than a party's `dispute` → open its copy, check it (see
  `ruling`), pay as ruled; `settled` with `ruled`. A ruling that fails a
  check moves no money: the state stays `disputed` and `refused` names the
  check, here and on `GET`, until the adjudicator writes one that passes.
  A refused ruling counts as no ruling for the next step.
- both parties' `replace_adjudicator` entries naming the same identity, the
  record's time past dispute time + `ruling_window_secs`, and no ruling →
  the `adjudicator` entry, provided the new one has an account that can be
  paid.

After settling it writes `settled` and its attestations.

`GET /api/agreements/<id>` → `200 { id, state, outcome, refused? }`. Public;
nothing else is shown. `outcome` is as coarse as `settled`: no amounts.

## Adjudicator routes

`GET /.well-known/adjudicator` → its listing document.

`POST /api/material { agreement, sealed }` (no sign-in) → `200 { matched: [...], state }` or `422 { error: "no_match" }`
- Terms match when their commitment equals the proposal's:
  `matched: ["terms"]`. Content matches every `delivery` / `handoff` entry of
  either party whose `commitment` equals its hash (a string as it is, JSON in
  canonical form): `matched: [<evidence ids>]`.
- Accepted only for an agreement that names this adjudicator; size-limited.
  Who sends it does not matter: it counts only if its hash is on the record.
- Receiving material also makes the adjudicator look. `state` is `none` |
  `waiting` (it has the terms and cannot open yet) | `open` | `ruled`.
- A public proposal needs no terms.

`POST /api/look { agreement }` (no sign-in) → `200 { state }`.

Looking at an agreement:

- It **opens** the case when: a contract exists and currently names this
  adjudicator; a `dispute` by one of the two parties is confirmed; the
  paymaster's `committed` is confirmed at the named paymaster's place; and it
  holds matching terms (or the proposal is public). It writes `opened`.
- It **rules** when the case is open and either the other party's `response`
  is confirmed or the record's time is past `opened.time + window_secs`. Its
  own timer rechecks its open cases. Matched material is read as the
  delivered content.
- It writes `ruling` only if the paymaster's listing carries a
  `sealing_key`. After writing it, it resolves the paymaster's origin from
  the same listing, calls `POST <origin>/api/agreements/<id>/look`, and
  writes its attestations.

It is paid into its own account at the paymaster, which it sets up by
signing in there as itself (`/api/accounts/setup`, `payout=on`).

## The manager's route

Every body carries `presentation`: the agent signed in as itself for the
manager's origin (four objects; see "Signed in as itself"). The agent is
the acting identity of that presentation, never one a body names. A managed
agent's seven objects are refused here: they carry its person's authority,
not the agent's own. Errors are `{ ok: false, error, detail, fix }`; `fix`
is who can act: `owner` | `agent` | `other_side` | `later` | `nobody`.

| Call | Body | Answer |
|---|---|---|
| `POST <manager>/api/agents/check` | `{ presentation, deal: { counterparty, paymaster, adjudicator?, title?, price, fees, contribution?, latest_deadline_at? } }` | always `200`: `{ ok: true, deal: { currency, price, paymaster_fee, adjudicator_fee, contribution, total }, allowed_by? }` \| asked \| an error |
| `POST <manager>/api/commit` | `{ presentation, agreement, terms: { money, rest_hash } }` | `200 { ok: true, state: "committed", repeat }` \| `200` asked \| `4xx/5xx` an error |
| `POST <manager>/api/requests/poll` | `{ presentation, id }` | `{ status: "open", expires_at, interval }` \| `{ status: "allowed", commit }` \| `{ status: "declined" \| "expired", detail }` |

`check` is optional, before signing; `deal` takes the money members as the
terms carry them. Amounts are decimal strings. **Asked**: the deal is over a
limit, so the manager has asked the person:
`{ ok: false, asked: <request id>, error: <kind>, detail, poll, interval, expires_at }`,
`kind` one of `over_limit` (the price, over the agent's largest single
deal), `over_budget` (the total, over what is left of its budget this month),
`over_ceiling` (over what the paymaster says is left; it comes first). The
agent polls every `interval` seconds until `allowed`, `declined` or
`expired` (a day). On `allowed` it calls again: `commit` is then
`{ ok: true, … }` (`repeat: true` when the person's answer committed it),
`check` has `allowed_by`. `poll.commit` is what committing came to for a
request made at commit, `null` for one made at `check`. Asked again for the
same deal, the manager answers with the same request.

| `error` | Status | `fix` | When |
|---|---|---|---|
| `not_signed_in` | 401 | agent | no presentation, or not the agent signed in as itself for this origin |
| `unknown_agent` | 404 | agent | no agent of that identity is connected here |
| `unknown_request` | 404 | agent | poll: the caller has no request of that id |
| `paused`, `cut_off`, `removed` | 403 | owner, nobody, nobody | the agent's standing |
| `not_allowed` | 403 | owner | the person withdrew managing agents |
| `no_ceiling` | 403 | owner | the manager holds no usable grant at the paymaster (paymaster `no_grant`) |
| `bad_request` | 400 | agent | malformed body |
| `unsupported_paymaster` | 400 | agent | not a paymaster this manager uses (paymaster `wrong_paymaster`) |
| `unsupported_currency`, `fee_too_low`, `terms_mismatch` | 400 | agent | as the paymaster has them |
| `paymaster_not_set_up` | 403 | owner | `check`: the person's account cannot pay (selling: cannot be paid) |
| `reputation_below_minimum` | 403 | owner | the other side's score at the indexer, below the agent's minimum |
| `over_limit` | 403 | owner | `check`, selling: a job over the agent's largest |
| `not_your_agent` | 403 | agent | not the paying side, or a selling agent committing |
| `no_contract` | 409 | agent | not binding on the record yet |
| `counterparty_not_set_up`, `adjudicator_not_set_up`, `recipient_not_set_up` | 409 | other_side | paymaster `payee_not_set_up`, …: cannot be paid |
| `payment_failed` | 402 | owner | the charge failed |
| `record_unavailable`, `paymaster_unavailable`, `paymaster_unreachable` | 503 | later | the record, or the paymaster, cannot be read or does not answer |
| `paymaster_error` | 502 | later | any other paymaster refusal |

`check` answers each of these with `200` and the same body, except
`not_signed_in` and `unknown_agent`. The paymaster's `over_ceiling` reaches
the agent only as asked.

**Optional: showing the person their deals.** A manager may show its person
the deals their agents make. The record holds only hashes of the private
parts, so the agent sends them, and only if the person lets the manager
see them (a setting at the manager). Same presentation and errors as above.

| Call | Body | Answer |
|---|---|---|
| `POST <manager>/api/deals/sharing` | `{ presentation }` | `{ ok: true, share }` |
| `POST <manager>/api/deals/share` | `{ presentation, agreement, terms?, deliveries?: [{ evidence, content }], statements?: [{ evidence, plain }], ruling? }` | `{ ok: true }` \| `403 sharing_off` \| `400 bad_request` \| `403 not_a_party` |

The agent asks `sharing` once per deal and sends nothing for that deal when
`share` is false (a `403 sharing_off` later means the same).
`terms`: the full terms, after proposing or accepting. `deliveries`: the
content of a `delivery` entry it wrote. `statements`: a sealed note's
plaintext `{ note, salt }`, its own or the other party's as it opened it.
`ruling`: a sealed ruling's plaintext as it opened the parties' copy. The
manager believes nothing it is sent: it shows each only when it hashes to
the record (the proposal's `commitment`, the delivery's `commitment`, the
note's `note_sealed.commitment`, the ruling's `sealed.commitment`), and only
to the people behind the two parties. A manager without this answers `404`;
the agent then sends nothing.

## Who may call what

| Call | Caller | Authority |
|---|---|---|
| write `proposal` / `acceptance` / evidence | a party's agent | its agent record under its person's grant to the manager (or a record-write grant straight from its person) |
| manager `POST /api/agents/check`, `/api/commit`, `/api/requests/poll`, `/api/deals/sharing`, `/api/deals/share` | the agent (commit: the paying agent; share: a party) | signed in as itself, four objects; must be connected there |
| paymaster `POST /api/accounts/setup`, `/status` | the manager; or an account as itself | `pay:setup` (status also `pay:commit`); or self |
| paymaster `POST /api/commit` | the manager | `pay:commit` with a cap |
| paymaster `POST /api/agreements/<id>/look`, `GET /api/agreements/<id>` | anyone | none: it acts on the record |
| adjudicator `POST /api/material`, `/api/look` | anyone | none: material proves itself by its hash |
| write `committed` / `settled` / `adjudicator` | the paymaster | its own record identity |
| write `opened` / `ruling` | the adjudicator | its own record identity |

## Attestations (Attestation spec layout)

After settlement each party MAY write `/u/<issuer>/attestations/<subject>/agreement:completed`
(value `{ "contract": "agr_…" }`) and the paymaster writes
`agreement:settled`; on a ruling the adjudicator writes `agreement:ruled` on
both parties and the paymaster `agreement:disputed`.

Reputation-bearing fields (all additive, never the amount):

- paymaster `agreement:settled` / `agreement:disputed` value:
  `{ "contract", "outcome", "role": "payer"|"payee", "value_band": "lt10"|"10-100"|"100-1k"|"1k-10k"|"gte10k", "currency" }`.
- adjudicator `agreement:ruled` value: `{ "contract", "outcome", "role",
  "disputed_by", "responded": bool, "reveals_matched": bool }` — the last
  two describe the disputed party; they are `true` on the disputer's own
  record. Nothing from the ruling's sealed part (before 2026-12-12 also
  `share`, `late`, `partial`; no longer written, no longer read).

Scores are never on the record: an indexer computes a scorecard from these
(`GET https://index.dsp.fyi/v1/reputation?subject=…`, formula
`browserid-pay-reputation-v2`, signed by the indexer) — one indexer's view.
Of a ruling it reads and serves only `v`, `id`, `outcome` and `considered`:
`payee` or `payer` counts for one side and against the other, `split` for
neither.
