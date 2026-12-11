# The adjudicator acts from the record (design draft)

**Status:** built 2026-12-11 (not released); `docs/specs/agreement-v1.md` is the reference now. Companion
to `2026-12-11-paymaster-interface-design-draft.md`; it replaces "Dispute
response phase" and the delivery of a ruling in `docs/specs/agreement-v1.md`.
Tracked in bean `browserid-pay-xamg`.

## The rule

Everything the adjudicator decides on is one of two things:

- **an entry on the record**, which the record attributes to its writer; or
- **private material whose hash is on the record** (the terms, a delivered
  file), which proves itself whoever hands it over.

So nobody signs in to the adjudicator, and the adjudicator signs in to
nobody. It receives sealed material, reads the record when told to look,
and writes its ruling to the record.

**Neither service watches the record.** Each is told which agreement to
look at, by a call that carries no authority and needs no sign-in:
everything acted on is then read from the record. The agent that wrote an
entry sends the call itself. It does not go through the manager, which
would otherwise be handed the private terms on the way.

## What happens today, for contrast

A party calls the paymaster to freeze the money and get the sealed terms
back, then calls the adjudicator with a presentation and those terms. The
other party answers with a second authenticated call. The adjudicator
writes the ruling and also posts it to the paymaster with its own
presentation. Four authenticated calls; all four go away.

## Flow 1: opening a dispute

1. A party's agent writes a `dispute` entry under its own place in the
   agreement. That alone tells the paymaster to keep holding.
2. The same agent sends the adjudicator the terms, sealed to the key in the
   adjudicator's listing:
   `POST <adjudicator origin>/api/material { agreement, sealed }`.
   No presentation. Either party may send them, and so may anyone else who
   has them. This call is also what tells the adjudicator the dispute
   exists; it then reads that one agreement.
3. The adjudicator opens the case when all of these hold:
   - proposal and acceptance are final on the record, and the proposal
     names this adjudicator;
   - a `dispute` entry by one of the two parties is final;
   - the paymaster's `committed` entry is final (no money, no case);
   - the terms it was sent hash to the proposal's commitment.
4. It writes `opened { v, id, window_secs }` under its own place in
   the agreement. The response deadline is that entry's own record time
   plus `window_secs`; nobody writes the deadline itself, because the
   adjudicator cannot know the entry's time before it is included.

A public proposal needs no step 2: the terms are on the record.

## Flow 2: answering

1. The other party's agent writes a `response` entry: its side of the
   story, on the record under its own name. It also says "I have finished
   answering", so the adjudicator can rule before the window ends. Its
   `note` field is where the party explains itself. (Today it also lists
   the deliveries being opened; the ruling's `considered` now carries
   that, so the list goes.) Then it tells the adjudicator to
   look: `POST /api/look { agreement }`.
2. It sends each opened delivery to the same endpoint:
   `POST /api/material { agreement, sealed }`. The adjudicator matches the
   content to the commitment on a delivery entry, by hash.
3. The disputing party may open material the same way. Nothing limits who
   opens what; an item counts only if its hash is on the record.

The answer to a material call is `{ matched: [<entry ids>] }`, or
`no_match`, so a sender learns at once that the bytes were the wrong ones.

## Flow 3: ruling

The adjudicator rules when the `response` entry is final and the material
it names has arrived, or when the record's time passes that deadline. As
today: a commitment nobody opened counts as not delivered; record order is
the only clock.

It writes `ruling` under its own place in the agreement, with today's
payload plus what it looked at:

```json
{ "v": 1, "id": "agr_…", "outcome": "split",
  "split": { "payee": "30.00", "payer": "20.00" }, "fee": "escrow",
  "reasoning": "…",
  "considered": { "through": 1765500000, "opened": ["sha256:…"] } }
```

It then tells the paymaster to look (paymaster draft, Flow 3). The
paymaster honours the first final `ruling` written by the identity the
proposal names, after a party's `dispute` entry, and settles: the
adjudicator's fee goes to the adjudicator's own account there. The attestations the adjudicator writes
today stay.

## What the adjudicator writes

`/agreements/<id>/<adjudicator identity>/` (`browserid-pay-ntd0`):

| ID | Payload | When |
|---|---|---|
| `opened` | `{ v, id, window_secs }` | it has the terms and a dispute |
| `ruling` | as above | after the answer, or the window |

`opened` replaces `GET /api/cases/<id>`: the other party learns from the
record that a case is open and how long it has.

## Finding an adjudicator

The same two-way check as a paymaster. Its listing on the record
(`/providers/adjudicators/<identity>/listing`) gives origin, price,
sealing key and `response_window_secs`. `GET
<origin>/.well-known/adjudicator` returns the same document, and the two
must agree. The agreement names it by identity, as today.

## What a party can and cannot do

- Either party can open a dispute at any time after the money is
  committed. As today. The adjudicator's fee is already held.
- A party cannot rule out the other's evidence by withholding it: either
  side can send the terms and any material it holds.
- Nobody can feed the adjudicator invented terms or invented deliveries.
  The hashes on the record decide.
- A party that never sends the terms does not stall the other: the other
  party sends them. If neither does, there is no case and the paymaster's
  abandoned-agreement rule applies.

## What this needs from elsewhere

- **Per-writer paths** (`browserid-pay-ntd0`), so "written by the named
  adjudicator" and "written by a party" are read off the path.
- **The adjudicator has an account at the paymaster.** Required: the
  paymaster refuses a commit when the named adjudicator has none (check 5
  of the paymaster draft), and pays the fee into it at the ruling. The
  adjudicator has no manager, so it opens that account by signing in to
  the paymaster as itself and getting the same setup link. The same holds
  for a contribution recipient.
- **Deadlines are times on the record's clock** (`browserid-pay-m0zt`,
  built 2026-12-11).
- **Large material.** The call takes the sealed bytes or a pointer to
  them (URL, hash, key sealed to the adjudicator), as decided for relay
  messages.

## Removed

- `POST /api/dispute`, `POST /api/cases/<id>/respond`,
  `POST /api/cases/<id>/deliver`, `GET /api/cases`, `GET /api/cases/<id>`.
- The adjudicator's call to the paymaster with the ruling, and its
  presentation for that.
- The paymaster keeping the sealed terms and handing them back on dispute.
  Each party already holds the terms.

## Decided on review (2026-12-11)

- Neither service watches the record; each is told to look, directly, by
  the agent that wrote the entry.
- The response window starts at the adjudicator's `opened` entry.
- The `response` entry stays, without the list of opened deliveries. Its
  payload is `{ v, id, kind: "response", by, note }`; `note` is the
  party's explanation in its own words, as on a `dispute` entry.
- Private material goes to the adjudicator by direct call.
- A managed agent disputes without its manager's approval.
- The adjudicator must have an account at the paymaster; checked at
  commit, paid at the ruling.
