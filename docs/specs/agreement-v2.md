# agreement.v2: paying at completion (working spec)

**Status:** build spec, 2026-12-15. Design:
https://claude.ai/artifact/HTHDaaFLQ9SqGvk2emkqqa ("Dulybound: paying at
completion"). Where the design and this file differ, this file wins for code.

agreement.v2 replaces escrow. Nothing is held at agreement. The buyer is
charged when the work is accepted, when the review window passes in
silence, or when a ruling goes to the seller. A paymaster may offer a card
hold placed at approval and captured at completion.

Everything in `agreement-v1.md` stays true unless this file changes it:
parties, the id, one place per writer, reading an agreement, sealed
material, timing, finding a service, look calls, attestations. A proposal
says which spec it follows by its `v`: `v: 1` is escrow (`agreement-v1.md`),
`v: 2` is this file. Escrow agreements already on the record finish under
v1. No paymaster accepts a new v1 commit (`POST /api/commit` answers
`410 escrow_retired`).

## Words

- **payer / buyer**: `roles.payer`. **payee / seller**: `roles.payee`.
- **approval**: the paymaster's yes to a deal before work starts, written
  as `approved`. It may place a hold. It is not a guarantee of payment.
- **charge**: taking the money from the payer and paying it out.
- **debt**: a charge that failed and stayed failed for the grace period,
  written as `unpaid`.

## Terms (private; canonical JSON)

```json
{ "v": 2, "salt": "…", "money_salt": "…",
  "title": "…", "description": "… (unverified prose)",
  "obligations": [ { "by": "b@y", "what": "deliver the summaries", "kind": "deliverable" } ],
  "price": { "amount": "50.00", "currency": "USD" },
  "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
  "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.0 },
  "payment": "on_completion",
  "schedule": { "deliver_secs": 21600, "review_secs": 21600, "max_revisions": 2 },
  "evidence": "what counts as delivered, in words" }
```

- `payment`: `"on_completion"` or `"held"`.
- `schedule.deliver_secs`: how long the seller has for each delivery,
  counted from approval or from a request for changes. Whole seconds, > 0.
- `schedule.review_secs`: how long the buyer has after each delivery to
  accept, ask for changes, or dispute. Whole seconds, > 0.
- `schedule.max_revisions`: how many times the buyer may ask for changes,
  0 to 10.
- Obligations carry no `deadline_at` and there is no `latest_deadline_at`:
  the schedule is the deal's timing. An obligation's `deadline_at`, if
  present, is ignored.

**money** = `{ v, salt: <money_salt>, price, fees, contribution, payment, schedule }`
(absent members omitted); **rest** = the terms without `money_salt` and
those five members. The commitment is computed as in v1.

## Proposal (`agreement.proposal.v1` schema name kept; `v: 2` in the payload)

```json
{ "v": 2, "mode": "commitment", "commitment": "sha256:…",
  "parties": { "proposer": "a+agent@x", "acceptor": "b+agent@y" },
  "roles": { "payer": "a+agent@x", "payee": "b+agent@y" },
  "adjudicator": "judge@dsp.fyi", "paymaster": "paymaster@dsp.fyi",
  "contribution": { … }, "fees": { … },
  "payment": "on_completion",
  "schedule": { "deliver_secs": 21600, "review_secs": 21600, "max_revisions": 2 },
  "expires_at": 1900000000 }
```

`payment` and `schedule` are clear copies, like `fees` and `contribution`.
The acceptor checks all four equal the terms before accepting. In mode
`public` the terms carry them and the clear copies may be omitted.

## The deal's clock

All times are record times (`agreement-v1.md`, "Timing"). Let `A` be the
time of the paymaster's `approved` entry. The deal runs in rounds:

1. Round 0 starts at `A`. Round `r > 0` starts at the time of the `r`-th
   counted `changes` entry.
2. A round's delivery is the first seller `delivery` after the round's
   starting entry (the `approved` entry, or the `changes` entry) in record
   order, with `time <= start + deliver_secs`. Order, not time, says
   "after": an entry in the same block, or the same second, as the one it
   follows still counts. If there is none, the round has **missed its
   delivery**.
3. A delivery opens a review window: `delivery.time + review_secs`. In it
   the buyer may write an `acknowledgement` (accept), a `changes` entry
   (ask for changes; counted only while fewer than `max_revisions` have been
   counted), or a `dispute`.
4. The first of these in the window decides the round. If the window ends
   with none of them, the delivery is **accepted in silence**.

What happens next:

| Event | Result |
|---|---|
| acknowledgement (`ok` not false) in the window | accepted: charge |
| window ends with nothing | accepted in silence: charge |
| counted `changes` | next round |
| a `changes` beyond `max_revisions` | ignored; the window keeps running |
| missed delivery | the deal ends, nothing is charged, any hold is released |
| `dispute` by either party, after `A`, before a charge | the clock stops; the adjudicator decides |
| acknowledgement with `ok: false` | ignored (dispute instead) |

The paymaster's own timer walks its open v2 deals and applies these rules
when a deadline passes; a `look` applies them at once. Nobody writes an
entry for a missed delivery or for silence: the paymaster's `paid` entry
says how the deal was accepted (and its value band, read by indexers), and an indexer reads a miss from the record.

**A held deal must fit its hold.** The longest a deal can run is
`(deliver_secs + review_secs) × (1 + max_revisions)`. Approval is refused
(`does_not_fit_hold`) unless `A + longest + 86400 <= hold expiry`. The
manager checks the same before asking.

## Evidence kinds (v2 additions)

| `kind` | By | Meaning |
|---|---|---|
| `changes` | the payer | asks for changes to the latest delivery; `note` or `note_sealed` says what |

`delivery`, `acknowledgement`, `dispute`, `response`, `replace_adjudicator`,
`handoff`, `receipt` are as in v1.

## What the paymaster writes, at `/agreements/<id>/<paymaster>/`

| ID | Payload | When |
|---|---|---|
| `approved` | `{ v: 2, id, held, hold_expires_at? }` | approval; `hold_expires_at` on the record's clock when `held` |
| `paid` | `{ v: 2, id, accepted: "acknowledged" \| "silence" \| "ruled", late, value_band, currency }` | the charge succeeded. `late` is true when a `failed` came first |
| `failed` | `{ v: 2, id }` | the first failed charge |
| `unpaid` | `{ v: 2, id, debtor, creditor, value_band, currency, ruled }` | the grace period (7 days after `failed`) ended unpaid. `debtor` and `creditor` are the people (accounts), `ruled` is true when a ruling set the amount. The debt object: it names its creditor so that a later entry could transfer it |
| `settled` | `{ v: 2, id }` | a debt was paid. Always after `unpaid` and `paid` |
| `refunded` | `{ v: 2, id }` | a captured payment was refunded after a ruling for the buyer |
| `chargeback_opened`, `chargeback_won`, `charged_back` | `{ v: 2, id }` | card paymasters only (Stripe); see the design |
| `adjudicator` | as v1 | a replacement adjudicator |

A deal with no charge to make (ended undelivered, or ruled for the buyer
before any charge) gets no paymaster entry beyond `approved`.

## Who is charged what

- The **payer** pays the price, the paymaster's fee and the contribution.
  The contribution is computed on the price that is charged.
- The **adjudicator's fee** is charged only when there is a ruling, to the
  side the sealed ruling names in `fee` (`"payer"` or `"payee"`; `"escrow"`
  is read as `"payer"`). The adjudicator sets it to the side ruled against,
  and names one on a split.
- The **payee** receives the price minus the card fee. The card fee is the
  paymaster's `card_fee` (fixed + basis points, both 0 on test credit).
  If a captured payment is refunded, the payee still owes the card fee.
- A **hold** covers price + paymaster fee + contribution + adjudicator fee.

A charge the payee owes (the adjudicator's fee on a ruling against them, a
card fee after a refund) is taken from the payee's balance. If that fails,
it goes through `failed` and `unpaid` like the payer's, with the payee as
debtor.

Rulings: `payee` charges the whole price; `payer` charges nothing (a hold
is released, or a captured hold refunded); `split` charges `split.payee` of
the price. The ruling plaintext is v1's `v: 2` sealed shape; check 4
becomes: `split.payee` and `split.payer` add up to the price.

**A dispute still open a day before the hold expires**: the paymaster
captures the hold and pays nobody until the ruling. A ruling for the buyer
then refunds it.

## Failed charges and debts

A failed charge is retried by the paymaster's timer and whenever the
debtor's account is funded. The debtor's status shows a "needs you" item
with the deadline. Seven days after `failed`, the paymaster writes
`unpaid`. Paying later writes `paid` (`late: true`) and `settled`.

While a person has an open debt, the paymaster approves no deal where they
pay (`open_debt`); they can still sell, and their earnings pay the debt
first.

## The grant

grantor = the person, grantee = the manager, audience = the paymaster's
origin. Scopes:

- `{ "scope": "pay:charge", "cap": { "amount", "currency", "window" } }`:
  ask for approvals, place holds, and charge on completion or after a
  ruling. The cap is a backstop, enforced on approvals (below).
- `pay:read`: the account's status: balance, what needs the person, the
  backstop's use.
- `pay:fund`: add test credit (only on a test-credit paymaster).

`pay:setup` and `pay:commit` are retired: a paymaster refuses them
(`no_grant`). Accounts are made on first use, and every account can be
paid.

## Paymaster routes

`GET /.well-known/paymaster`: the listing, now with
`"conformance": "browserid-pay-paymaster-v3"`, `"holds": { "secs": 604800 }`
when it offers holds (absent when not), `"card_fee": { "fixed", "bps" }`,
`"deal_limit": { "base": "100.00" }`, and `"test_credit": true` when it offers test credit (`pay:fund`).

`POST /api/approve { presentation, agreement, terms: { money, rest_hash } }`
→ `200 { state: "approved", held, hold_expires_at? }`. Checks, in order:

| # | Check | `error` |
|---|---|---|
| 1 | The presentation verifies and carries `pay:charge` with a cap. Account = grantor; manager = grantee. | `no_grant` |
| 2 | A contract exists (v1 "Acceptance"), and the proposal is `v: 2`. | `no_contract`, `escrow_retired` |
| 3 | The proposal names this paymaster. | `wrong_paymaster` |
| 4 | The person behind the paying agent's entry is the account. | `not_your_agent` |
| 5 | `money` and `rest_hash` hash to the commitment and agree with the clear `fees`, `contribution`, `payment`, `schedule`; the fee is at least the listed fee; the currency is handled; the schedule is in range. | `terms_mismatch`, `fee_too_low`, `unsupported_currency`, `bad_schedule` |
| 6 | `held` only if the listing offers holds, and the deal fits the hold. | `holds_not_offered`, `does_not_fit_hold` |
| 7 | Neither side is past its deal limit (below). | `over_deal_limit` |
| 8 | The payer's person has no open debt. | `open_debt` |
| 9 | The hold amount, plus every approved deal of this (account, manager) not yet charged or ended, plus what was charged in the cap's current window, fits under the cap. | `over_ceiling` |
| 10 | The payer can pay: `on_completion`, the account has a funding source (test credit: it has ever been funded); `held`, the hold succeeds. | `payment_failed` |

Then it writes `approved` and answers. A repeat call returns the first
result and places no second hold.

**Deal limit.** The largest price the paymaster approves for a person,
as payer or as payee, is `deal_limit.base` plus `base` for each deal they
have been paid for or have paid, capped at 100 × base. The lower of the two
sides decides. This is the paymaster's own rule and may change.

`POST /api/accounts/status { presentation }` (`pay:read`, `pay:charge`, or
the account signed in as itself) → `200 { balance, currency, can_pay,
needs: [ { kind, detail, amount?, agreement?, deadline? } ], ceiling }`.

- `needs` kinds: `add_funds` (a charge failed or no funding source yet),
  `debt` (an `unpaid` against this account), `verify` (card paymasters:
  verify before a payout). Text in `detail` is the paymaster's.
- `ceiling`: `{ amount, currency, window, used, resets_at }` from a
  presented `pay:charge`, else `null`. `used` counts as check 9 does.
- `balance` is shown only with `pay:read` or signed in as itself; else
  `null`.

`POST /api/accounts/fund { presentation, amount }` (`pay:fund`, test credit
only) → `200 { balance }`. One a minute per account, and never past the
configured most. Funding retries the account's failed charges at once.

`POST /api/agreements/<id>/look` and `GET /api/agreements/<id>`: as v1. For
v2, `state` is one of `approved`, `delivered`, `changes`, `disputed`,
`paid`, `failed`, `unpaid`, `settled`, `ended`, `refunded`.

Retired: `POST /api/commit` for new deals (`410 escrow_retired`),
`/api/accounts/setup`, `/setup`, the ledger page and its `/api/login`,
`/api/logout`, `/api/me`, `/api/deposit`. `/api/pay` (direct payments) and
the admin routes stay.

## Adjudicator

It opens a v2 case when a contract exists that names it, a `dispute` by a
party is confirmed, the paymaster's `approved` is confirmed, and it holds
matching terms. It rules as in v1, sealed as v1's `v: 2` ruling, with `fee`
naming the side ruled against (on a split, the side that gets less).

## Manager route

`POST <manager>/api/approve { presentation, agreement, terms }` replaces
`/api/commit` (which answers `410 escrow_retired` for a v2 proposal).
Answer: `200 { ok: true, state: "approved", held, hold_expires_at?, repeat }`
or asked, or an error, as v1's commit. `check`'s `deal` gains
`payment` and `schedule`, and drops `latest_deadline_at`.

New errors: `does_not_fit_hold`, `holds_not_offered`, `bad_schedule` (400,
agent); `over_deal_limit` (403, owner), `open_debt` (403, owner),
`counterparty_open_debt` (403, owner: the agent's limits refuse buyers with
an open debt), `escrow_retired` (410, agent).

The manager keeps the person's one ceiling and counts, at approval: every
approved deal not yet paid or ended, plus what was paid this month.

## Attestations

The paymaster writes `agreement:settled` when a v2 deal is paid, with
`outcome` = the `accepted` value, and `agreement:debt` on `unpaid` (value
`{ contract, role, value_band, currency, open: true }`) and again on
`settled` (`open: false`). Missed deliveries are read from the record by
an indexer; nobody attests them.
