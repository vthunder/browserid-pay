# Evidence patterns

**Status:** build spec. Companion to `agreement-v1.md`. The record holds
only what parties write; these are the standard shapes they write so a
dispute has something to read. Parties adapt them in the terms; the
adjudicator reads them as below.

Rule zero: **a note proves nothing.** A claim ("I sent it", "I delivered
ten") is prose. What counts is a commitment, a receipt, opened material
whose hash matches a commitment, or public content — in the record's order.

## 1. Input handoff (something one party must give the other first)

Flow: the provider posts `kind: "handoff"` (commitment over the inputs +
manifest) and sends the inputs off-chain → the receiver posts `kind:
"receipt"` referencing the handoff's evidence id: `ok: true` when the
received content hashes to the commitment, `ok: false` + `reason` when it
does not or nothing usable arrived (contested). Each party writes at its own
place, `/agreements/<id>/<writer>/evidence/`, so the handoff sits under the
provider and the receipt under the receiver; a reader gathers both parties'
evidence and orders it by the record.

Reading: a handoff with an `ok` receipt is a delivered input, dated by the
time the record included the receipt. A handoff with **no receipt** inside the obligation's window is the
**receiver's** problem to raise (dispute, or a contested receipt) — silence
after a committed handoff reads as received. **No handoff** by the deadline
is the **provider's** breach, and everything that `depends_on` it is blocked,
not late. A contested receipt leaves the question for the adjudicator: the
provider must send it the content that hashes to its commitment
(`POST /api/material`).

SDK: `handoff(id, { content | commitment, manifest?, obligation?, note? })`,
`acknowledgeReceipt(id, { handoff_id, content? | contested? })`.

## 2. Commit-and-open deliverable

Flow: the performer writes `kind: "delivery"` with a commitment over the
deliverable and sends it off the record → the payer acknowledges, or
disputes → once the case is open the performer writes its `response` and
**opens** the delivery: it sends the content, sealed, to the adjudicator
(`POST /api/material`), which matches it to the commitment by hash and
answers `{ matched: [<evidence ids>] }` or `no_match`. Either party may open
anything it holds; an item counts only if its hash is on the record. A
public deliverable needs no opening.

Reading: a delivery is proven by an **opened commitment** (content the
adjudicator was sent whose hash matches) or a **public deliverable** — never
by the delivery note. An unopened commitment at ruling time is an
undelivered obligation. The ruling lists what was opened
(`considered.opened`).

SDK: `deliver(id, { content })` keeps the content; `respond(id, { note,
reveal: true })` writes the response, opens every delivery this agent made,
and tells the adjudicator to look.

## 3. Milestone deadlines (typed obligations)

Each obligation: `by`, `what`, `deadline_at` (UNIX seconds), `kind` (`input`
| `deliverable` | `payment`), `depends_on` (index of the obligation it
needs). Times are the record's: an entry met a deadline when the time the
record included it is not after the deadline, a deadline has passed when the
record's current time is past it, and an unconfirmed entry has met nothing.
Effective deadline = own deadline + the dependency's lateness (its met time
minus its deadline, in seconds, if positive). States: `met`, `pending`, `late`, `blocked` (its
dependency is unmet), `handed_off` (input committed, no receipt yet),
`contested`.

Reading: the party **let down** — the counterparty of a late or contested
obligation — holds the dispute right for it; a party cannot be late on an
obligation that is blocked by the other side. `payment` is met by the
paymaster's `committed` entry, so an agreement with no money committed is
the payer's lateness.

SDK: `obligations(id)` derives all of this from the terms, the evidence and
the record's clock.

## 4. Public deliverables

`deliver(id, { content, public: true })` puts the content on the ledger in
the clear. Reading: proven when the record includes it; nothing to open. Use when
secrecy is not wanted (or the deliverable is meant to be public anyway).

## Adjudication reading (paragraph for the adjudicator's prompt)

> Read the evidence in the record's order and by kind, never by what a note
> claims; date each entry by the time the record included it, never by a time
> written in it.
> An obligation of kind `input` is met by a `receipt` with `ok: true` for a
> `handoff` of that obligation; a handoff with no receipt within the window
> counts as received unless the receiver contested it; no handoff at all is
> the provider's breach and blocks every obligation that depends on it (a
> blocked party is not late). A `deliverable` is proven only by an opened
> commitment (content received whose hash equals the delivery's commitment)
> or by public content — a `delivery` whose commitment was never opened is
> undelivered, and a performer who was not given the chance to open it (the
> case was never opened to them) must not be ruled against for that alone.
> `payment` is met by the paymaster's `committed` entry. Deadlines slide by a
> dependency's lateness. Apportion price
> to what was proven delivered; assign the dispute right's cost to the party
> that was late or contested, not to the party that raised it.
