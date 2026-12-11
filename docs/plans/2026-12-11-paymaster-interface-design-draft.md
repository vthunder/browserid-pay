# The paymaster interface (design draft)

**Status:** built 2026-12-11 (not released), with a reference manager in `demo/`; `docs/specs/agreement-v1.md` is the reference now. It replaces
the "Paymaster escrow API" section of `docs/specs/agreement-v1.md` and
follows "Who enforces limits" in browserid-ng's
`docs/plans/2026-11-13-managed-agents-design-draft.md`. Tracked in bean
`browserid-pay-xamg`.

**Scope:** only the model where a manager (Dulybound) acts for the person.
The earlier mode, where an agent presents its own grant to the paymaster,
is removed.

## Who is who

| Party | What it is here |
|---|---|
| Person | Known to everyone by a handle the manager issues. Owns the money. |
| Manager | Connects the person's agents, keeps their limits, and is the only party that calls the paymaster. |
| Agent | Makes deals on the record. Never calls the paymaster. |
| Paymaster | Holds payment methods and committed money. Named in an agreement by its record identity (an email), like the adjudicator. Trusts the manager only as far as it can verify. |
| Adjudicator | Named in the agreement. Rules on the record. |

## The grant

One ordinary warrant, signed by the person's wallet on the manager's first
approval screen.

- grantor: the person's handle; grantee: the manager's identity;
  audience: the paymaster's origin
- scope `pay:setup`
- scope `pay:commit` with `cap: { amount, currency, window }`, enforced by
  the audience. This is the ceiling ($100 a month to start). A window in
  months (`P1M`) is a calendar month from the first commit (2026-12-12).

The manager presents it as any agent presents a warrant: the usual four
objects, with the assertion addressed to the paymaster's origin. An account
at the paymaster is keyed on the grantor.

## Flow 1: setting up

1. The person picks the paymaster in the manager's settings.
2. The manager checks it holds a grant for that paymaster. If not, it asks
   the wallet for one. That is the only dialog.
3. Manager → paymaster: `POST /api/accounts/setup { presentation }`.
   Needs `pay:setup`. Answer: `{ setup_url, expires_in }`. The link works
   once, for ten minutes, for the grantor's account only.
4. The manager shows `setup_url` in a frame. On that page the person adds a
   payment method, or payout details, or both. The card processor's or a
   bank's own window may open from it.
5. Manager → paymaster: `POST /api/accounts/status { presentation }` →
   `{ can_pay, can_be_paid, ceiling: { amount, currency, window, used } }`.
   The settings pane shows this.

The paymaster serves the setup page with `frame-ancestors` limited to the
marketplaces it lists. The manager's page cannot read the frame.

## Flow 2: committing money

The agent asks its manager. The manager checks its own limits, then:

`POST /api/commit { presentation, agreement, terms }`

`agreement` is the agreement's id. `terms` is `{ money, rest_hash }`: the
opened money part as canonical JSON, and the hash of the other part (see
"One commitment, two parts"). The paymaster does not take the manager's word for anything else. It
reads the proposal and acceptance from the record and checks, in order:

| # | Check | Refusal |
|---|---|---|
| 1 | The presentation verifies and carries `pay:commit`. The grantor is the payer's account. | `no_grant` |
| 2 | Proposal and acceptance exist, are final, in that order, and the acceptance cites the proposal's hash. | `no_contract` |
| 3 | The proposal's `paymaster` is this paymaster's identity. | `wrong_paymaster` |
| 4 | The entry written by the paying role's agent was written for the grantor. | `not_your_agent` |
| 5 | The payee's owner, the adjudicator and the contribution recipient can each be paid here. | `payee_not_set_up` (and the like) |
| 6 | The money part and `rest_hash` together hash to the proposal's commitment; its fee for the paymaster is at least the listed fee; the currency is one it handles. | `terms_mismatch`, `fee_too_low` |
| 7 | Price plus fees plus contribution fits under what is left of the ceiling. | `over_ceiling` |
| 8 | The charge succeeds. | `payment_failed` |

Then it writes `committed` to the record and answers `{ state:
"committed" }`. A second call for the same agreement returns the first
result and charges nothing.

## Flow 3: settling

The paymaster does not watch the record. It is told to look:

`POST /api/agreements/<id>/look` (no body, no sign-in)

On that call, for an agreement it has committed money to, it reads the
agreement's entries in record order, final entries only, and acts on what
it finds. The call carries no authority: everything acted on comes from
the record, so anyone may send it and sending it twice is harmless.
Whoever wrote the entry sends it (the payer's agent after an
acknowledgement, a party after a dispute, the adjudicator after a ruling),
and the party owed money can always send it again. An unknown id is
refused without a read.

What it acts on:

- **Acknowledgement** by the payer's agent: pay the payee the price, keep
  its own fee, pay the contribution, return the adjudicator's fee to the
  payer.
- **Dispute** by either party's agent: keep holding.
- **Ruling** by the adjudicator the proposal names: pay, split or refund as
  ruled, with the adjudicator's fee as the ruling's `fee` field says.
- **Replacement of the adjudicator**: both parties' requests are record
  entries already; the paymaster now acts on seeing both, with no call to
  trigger it beyond the look. The **backstop** for an abandoned agreement
  runs on the paymaster's own timer over its own accounts, as today.

It then writes `settled`, and the attestations it writes today.

## What the paymaster writes

Under its own place in the agreement (`browserid-pay-ntd0`):
`/agreements/<id>/<paymaster identity>/`

| ID | Payload | When |
|---|---|---|
| `committed` | `{ v, id, proposal_hash }` | after the charge |
| `settled` | `{ v, id, outcome }` | after paying out |

No amount in either. `committed` says the paymaster holds the total implied
by the terms behind that proposal; the payee knows those terms.

## One commitment, two parts

Built 2026-12-11 on today's lock call (`browserid-pay-x9dr`); the exact
rule is in `agreement-v1`, "Terms". The terms stay one object and are read
as two parts for the commitment, each with its own salt:

- **money**: `{ v, id, salt, price, fees, contribution, latest_deadline_at }`
- **rest**: everything else

`commitment = sha256(JCS({ money: sha256(JCS(money)), rest: sha256(JCS(rest)) }))`

The proposal still carries one `commitment` and the acceptance still cites
one proposal hash. So there is no state where one part is agreed and the
other is not: a signature covers both or neither. The paymaster is given
the money part and the other part's hash, and learns nothing of the
description. The adjudicator and the parties hold both parts.

## Finding a paymaster

An agreement names its paymaster by identity: `"paymaster": "paymaster@dsp.fyi"`.
A reader honours a `committed` or `settled` entry only when that identity
wrote it. No fetch is needed for that.

**Identity → endpoints.** The paymaster's listing on the record, which only
that identity can write (`/providers/paymasters/<identity>/listing`):

```json
{ "v": 1, "identity": "paymaster@dsp.fyi", "origin": "https://pay.dsp.fyi",
  "fee": { "amount": "0.50", "currency": "USD" },
  "currencies": ["USD"],
  "conformance": "browserid-pay-paymaster-v2" }
```

**Endpoints → identity.** `GET <origin>/.well-known/paymaster` returns the
same document. A manager uses a paymaster only when the two agree, so
neither an identity nor a site can claim the other alone.

**Adding one by hand.** The person types the paymaster's email into the
manager's settings. The manager reads the listing, fetches the origin's
document, checks they agree, shows the name and fee, and asks the wallet
for a grant whose audience is that origin. Nothing else in this draft
changes. It only helps when the other side of a deal can be paid there too.

The grant's audience stays the origin, as for every warrant. If a paymaster
moves to a new origin, agreements that name it are unaffected and grants
must be re-issued.

## Money behind an account

How an account is funded is the paymaster's own business and not part of
this interface. Today it is test credit added by an operator, and "charge"
means a debit. Later it is a card processor: charge at commit, transfer or
refund at settlement.

## What the manager can and cannot do

- It can commit a deal the person's agent really signed that the person's
  per-agent limits forbid. Those limits are the manager's own data. The
  ceiling bounds the damage.
- It can open the person's setup page in the wrong browser.
- It cannot invent a deal, change a price, pay anyone but the payee the
  agreement names, or move money after commit.

## What this needs from elsewhere

- **The record must say whom an entry was written for.** The daemon's
  object view gives the acting identity (`creator`) today. Check 4 also
  needs the owner the write was attributed to, as the daemon verified it.
- **Per-writer paths and hash ids** (`browserid-pay-ntd0`).
- **`agreement-v1` changes:** `paymaster` becomes an identity; the terms
  and commitment take the two-part form.
- **The manager needs an endpoint** where an agent, signed in as itself,
  asks to commit and hands over the opened terms.

## Removed

- `POST /api/escrow/register`, `lock`, `acknowledge`, `dispute`, `ruling`,
  `adjudicator`, and the `bundle` fields on proposal and acceptance.
- The `contract:agreement` scope in a person's grant, with `cap`,
  `counterparties`, `min_reputation` and `max_duration`. Those become the
  manager's limits; the rating check before a commit moves to the manager.
- The per-agreement audience.

`/api/pay` (direct payments) is not touched by this draft.

## Decided on review (2026-12-11)

- The agreement names the paymaster by identity, not URL.
- One commitment over two parts, so the paymaster sees only the money part.
- The ceiling counts money committed in the window, per person and
  manager, so a re-issued grant does not reset it. A refund does not give
  the amount back.

## Deferred

- Whether the backstop's split of an abandoned agreement is right when the
  money is a card charge.
