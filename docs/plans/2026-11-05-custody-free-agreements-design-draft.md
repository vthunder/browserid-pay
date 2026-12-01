# Custody-free escrow and co-signed budgets (design draft)

**Date:** 2026-11-05 · **Status:** exploration; nothing here is built ·
bean `browserid-pay-ebst`
Discussion with Dan, from 2026-09-26. Builds on the agreements draft
(`2026-09-15-agreements-design-draft.md`), the payments draft
(`2026-09-11-agent-payments-design-draft.md`) and `docs/specs/agreement-v1.md`.
Use cases, master agreements and vouchers are in the companion
`2026-11-05-use-cases-and-master-agreements-design-draft.md`.

## The one idea

The custodian does three jobs: it holds the money, it enforces the agent's
budget, and it moves money when an agreement concludes. Each can be done
without anyone taking custody, and **SBO stays the only place an agreement's
state lives**:

- **Holding and moving money:** a contract or private note on a payment rail,
  released only by signatures from the payer or the named adjudicator.
- **Enforcing the budget:** a policy co-signer that holds no funds and can only
  refuse. The agent's wallet balance is the hard ceiling.

The custodian remains a valid choice. Terms already name it and anyone can run
one; this adds other kinds of escrow next to it.

## Changed while writing this up

Checking the discussion against the repo overturned or tightened five things.
Read these first if you remember the conversation.

1. **The rail has no refund timer.** The discussion proposed a long fallback
   that returns the money to the payer. `browserid-pay-b1ue` and `-ov7g` already
   rejected refund-on-timeout ("take the work, go quiet, get your money back").
   They also require the backstop to be suspended by a dispute, which a rail
   cannot see. So abandonment moves to SBO and the rail gets no clock
   (see "Abandonment"). This also removes the Avail-stall race from the
   discussion.
2. **Auto-release to the payee was already built and deleted.** `claim_lapsed`
   is gone (`-b1ue`); "no direction is neutral for a timer to fire in". The
   rejected optimistic-release idea is the same mistake a second time. The ZK
   "proof of absence" route in the discussion would only reintroduce it, so it
   needs its own justification.
3. **A silent payer does not get a mechanical default ruling.** Under
   `agreement-v1`, an unanswered window counts against the non-responder only
   where the terms obliged them, and an unopened commitment is an undelivered
   obligation. The payee must open their commitment in the response phase, and
   the adjudicator rules.
4. **Identity keys cannot go in the escrow.** Base identity keys rotate per
   login (browserid-ng `2026-07-17-label-self-delegation-agent-cert-design.md`
   §5.1). "Browserid is ed25519, so it fits Nightshade" holds for the curve only.
   Each party needs a settlement key that lasts for the agreement.
5. **The co-signer's home is contested.** The discussion landed on a broker API.
   The 2026-11 audit moved pay parameters out of browserid-ng core (S7,
   `browserid-pay-al56`), and the payments draft keeps the money service on a
   separate domain from issuance. See open decision 1.

Also narrower than stated: a Nightshade note is private from the public, not
from its sequencer, which stores note preimages in the clear (`NOTES` table,
`docs/README.md` there).

## Rules

These were settled in discussion, and everything below follows from them.

- **SBO is canonical regardless of rail.** Negotiation, status and dispute
  registration live there. No other layer may become irreplaceable.
- **A rail acts only on positive signatures, never on the absence of
  something.** It cannot know that no dispute was filed, so it must never need
  to.
- **The rail knows nothing about disputes.** All agreement logic stays on SBO;
  the rail carries out signatures produced from it.
- **Simple over layered.** The balance is the ceiling and the co-signer is the
  policy. No note-specific budget rules: they don't generalize to x402 or fiat,
  and they need rail cooperation we may not get.
- **Direct signatures are acceptable long term.** A ZK proof of SBO state proves
  "the adjudicator posted ruling X"; a signature proves "the adjudicator signed
  ruling X". The trust root is the same, and a committee would add a second one.

## Part 1: Escrow on a rail

### What the rail does

| event | signed by | effect |
|---|---|---|
| lock | payer side (co-signed, Part 3) | funds held under conditions committed at lock; no key can spend them alone |
| acknowledgement | payer's settlement key | release to payee, plus contribution and fees |
| ruling | adjudicator's settlement key | pay out as ruled; first valid release wins |
| mutual | both parties' settlement keys | anything both agree, including naming a replacement adjudicator |

There is no timer. An agreement concluding on SBO is the only thing that moves
the money.

**Requirements on a rail:** funds no single key can spend; verification of
signatures against keys committed at lock; several outputs (a split, the
contribution, the adjudicator's fee); and no forced timeout, or one that can be
set far beyond any agreement. Existing escrow contracts tend to fail the last
point. Nightshade's `timeout_l1_block` refunds to `refund_to`, and Base's
AuthCaptureEscrow lets the payer reclaim. Check ERC-8183's expiry behaviour
before assuming it fits.

### Terms and keys

The proposal's named custodian generalizes to an escrow descriptor:

```json
"escrow": { "kind": "custodian", "identity": "escrow@dsp.fyi" }
"escrow": { "kind": "contract", "chain": "eip155:…", "address": "0x…", "token": "…" }
"escrow": { "kind": "note", "rail": "aztec" | "nightshade", "…": "…" }
```

- **Party settlement keys.** A fresh key per agreement, carried in the proposal
  and the acceptance. Those objects are attributed, so the key is bound to its
  party with nothing further, and fresh keys don't link a party's agreements on
  the rail. The agent must persist the key for the agreement's life. If it loses
  the key, the adjudicator path still works.
- **Adjudicator settlement key.** Published in its provider listing, fixed at
  lock. A later rotation doesn't reach live agreements.
- **Curve.** Whichever the rail verifies: secp256k1 on EVM (`ecrecover`; ed25519
  in Solidity is too expensive) and ed25519 on Nightshade. Aztec depends on the
  account contract.

### SBO side

- **Lock evidence.** Only the named custodian may write `lock` today. For other
  kinds the payer posts lock evidence: a transaction reference, or for a note,
  just its commitment. This needs a root-policy change.
- **Who must believe the lock.** Only the performer, before starting work. So
  counterparty verification is the design, not a stopgap. The payer hands over
  the note's contents off chain; the payee recomputes the commitment and checks
  inclusion against a proven root. On Nightshade a designated claimer can also
  fetch the intent (`getOpenIntents`), but that trusts the sequencer's answer.
- **Nothing else flows back.** Once the acknowledgement or ruling is on SBO and
  the lock is known to exist, the payout follows.
- **Order of operations.** Post to SBO, then submit to the rail. The rail can't
  enforce this: a payer could hand over a signed acknowledgement that never
  reaches SBO, and SBO would then show less than happened. The harm is small
  because the signer gave up its own claim, but readers must know that SBO state
  can lag the rail in that one direction.

### Disputes

The adjudicator never needs to see the escrow. It decides from terms and
evidence, exactly as today. Its key, committed in the conditions, makes its
signature effective. It signs over the agreement id and the lock commitment, so
a ruling can't be replayed against another lock, and it never learns the amount.

If the escrow itself is questioned, the payer shows the adjudicator the note's
contents, and the adjudicator recomputes the commitment against the one on SBO.

"I didn't get paid" then reduces to:

| complaint | resolution |
|---|---|
| no lock, or wrong amount | the performer checks before starting; not a dispute |
| acknowledged but unpaid | the acknowledgement is the payment; the payee submits it |
| ruled but unpaid | the payee submits the ruling; any remaining failure is rail liveness, not adjudication |
| payer went silent | the payee disputes on SBO and opens the commitment; the adjudicator rules. Quick when the deliverable is checkable, but it is still a ruling |

### Abandonment

Today's backstop splits the price 50/50 after a window, is suspended by a
dispute, and is run by a custodian sweeper. Its stated motive is partly that
held funds are the custodian's liability, which no longer applies. A rail timer
can't reproduce it, because the rail can't see the suspension.

**Proposal: the split becomes a ruling.** The adjudicator signs a 50/50
"abandoned" ruling when SBO shows the same conditions the sweeper checks today.
The suspension is then trivial, since SBO is readable, and the rule that nobody
profits from attacking the adjudicator survives. A party returning after any
length of time can still dispute. If the adjudicator is gone too, the funds stay
frozen until both parties agree. That is the existing rule from `-6ai6`: a
stalemate nobody profits from is acceptable where a profitable attack is not.

**The cost:** money can stay locked indefinitely, and the consent card must say
so. Adjudicators also take on a duty with no party asking them to perform it, so
who triggers it and who pays is open.

**Replacement** carries over from `-6ai6`: both parties nominate on SBO, and the
mutual path above authorizes the new adjudicator on the rail.

### Fees

The custodian fee disappears for rail escrow. The contribution becomes
enforceable by code where the rail allows it, which is stronger than today's
"a non-paying custodian is provably nonconforming".

### Rails

| rail | privacy | what it needs | state of knowledge |
|---|---|---|---|
| EVM contract on an L2 | none: amount and token transfer are public; a salted id hides only the link | a small new contract | straightforward |
| Aztec private notes, custom Noir if needed | sender, receiver and amount hidden; larger anonymity set expected | an escrow contract | mainnet status, fees and tooling not checked |
| Nightshade escrow notes | private from the public, not the sequencer; small anonymity set today | Avail's cooperation: a new fulfillment type with split outputs, a user-signed adjudicator key (the sequencer fills `oracle_pubkey` today), and no forced refund timeout | read from its docs |
| custodian | terms sealed; custodian sees amounts | exists | built, test money |

Privacy only holds while funds stay in the pool, since shielding in and out is
public. That matches the expected mode of operation: an agent gets a chunk of
funding, such as a monthly budget, and spends it across many agreements.

## Part 2: What this does to reputation

The reputation draft leans on custodian-attested settlement as its costly
signal, and that attester is gone for rail escrow. Three replacements, none
fully equivalent:

- **Contribution receipts.** The recipient attests to contributions received. The
  money is still spent, so this keeps a cost, and it works on private rails.
- **Public rails** can be read directly, with `trusted-signer` verifiers from the
  SBO Bridge spec for readers who won't run RPC.
- **Value bands** have no attester on a private rail. Self-reporting is weak;
  a ZK range proof is possible later.

Expect scores to weaken until this is designed. Don't ship a rail escrow that
silently counts as custodian-grade settlement.

**No escrow at all** (reputation only) stays possible for small amounts, with an
exposure limit rather than a score threshold: outstanding unsecured exposure capped
at a fraction of value already settled, so that defecting earns about what the agent
already put through. It inherits the weakened signals above.

## Part 3: Budgets without custody

### The shape

The agent's key cannot be trusted to enforce its own budget (`-al56`: "an agent's
own wallet cannot bound the agent"). The options surveyed were prefunding alone,
on-chain rules, a co-signer, a TEE and human approval. The choice:

- **Hard ceiling:** the agent wallet's balance, however it is implemented.
- **Policy:** a co-signer that examines a spend against the warrant and signs only
  if it's allowed. It holds no funds and can only refuse.
- **Accepted risk:** co-signer downtime stops the agent. The escape hatch is
  switching provider.

This is what the custodian's cap logic already does, minus the money. The
`pay:`/`contract:` parameters (`cap`, `counterparties`, `max_duration`,
`min_reputation`, and a future `max_per_agreement`) carry over, and it can also
enforce what `2026-09-19-agent-permissions-setup.md` says nothing enforces today.

### Tracking spend with no chain indexing

If no spend can happen without its signature, the co-signer's own log is complete
by construction. Conditions:

1. The agent has no other way to spend. The human's own spends don't count; they
   aren't under the cap.
2. A co-signature counts as spent when issued, not when settled, because the
   co-signer can't tell whether it was submitted. Each is bound to one transaction
   (amount, payee, nonce, expiry). Abandoned transactions eat budget.
3. Money coming back doesn't restore the cap. The cap limits what's committed,
   not net spend.

### What it must understand per rail

A signer of opaque digests enforces nothing: the agent could describe "$5 to X"
and hand over the digest of "$5000 to Y". So each rail needs a **decoder** that
checks amount, payee and asset, plus exchange rates when currencies differ. That's
validation, with no custody, settlement or indexing. It does mean the co-signer
sees amounts and counterparties, as the custodian does now. Blinding that is
possible (a committed running total) but real work.

### How the rail consumes the co-signature

| pattern | the rail sees | fits |
|---|---|---|
| threshold key | one ordinary signature | ed25519/Schnorr via FROST (RFC 9591), so Nightshade needs no changes; two-party ECDSA for EVM addresses and x402's EIP-3009 |
| explicit co-signature | a multisig or account contract checking both | smart accounts, Aztec account contracts |
| authorization token | a provider verifying a signed authorization | fiat, where someone holds the money anyway |

**Threshold keys should be 2-of-3: agent, co-signer, human.** Agent + co-signer is
the normal path. Neither can spend alone. Human + agent bypasses the co-signer,
which is what makes switching providers real: without it, leaving requires the old
provider's cooperation to get funds out. Where the human's share lives is open.

### What one co-signature covers

- **Agreements:** only the lock. Release and refund aren't the agent's spends, so
  today's cap semantics carry over.
- **x402:** each payment.
- **Streams:** once, on the channel or deposit. That also resolves the awkwardness
  of counting at issuance for many tiny payments. See the companion doc.

### Fiat

Agent-to-merchant works: a consumer virtual card with a limit (crude), or
issuer-processor webhooks (Lithic ASA, Stripe Issuing real-time authorization,
Marqeta), the only place an outside authority can plug into cards today. Those
need someone to run a card program, so they are a partnership, not something an
end user can do.

**Agent-to-agent requires crypto rails**, because a recipient can't receive fiat
without becoming a merchant, and a shared regulated platform means licensing or a
bank partner. Fiat lives at the edges: on-ramp, USDC between agents, off-ramp.

## Rejected

| idea | why |
|---|---|
| optimistic release: the rail pays the payee after a deadline | needs proof of absence, and picks a side (`-b1ue`) |
| dispute or freeze signature on the rail | makes the rail the place disputes are registered |
| refund to payer on timeout | "take the work, go quiet, get your money back" (`-ov7g`); can't be suspended by a dispute |
| budget rules inside notes | rail-specific, needs Avail's cooperation, and adds little over a co-signer |
| layered ceiling + note rules + optional co-signer | over-complicated |
| committee attesting SBO state | a second trust root with nothing gained |
| DIY Noir pool | rebuilds Nightshade with a smaller anonymity set; Aztec is the Noir route |
| bridge SBO into the rail now | same trust as signatures, much more machinery |

## Open decisions

1. **Where the co-signer lives.** Dan's direction was an addition to the broker API,
   on the reasoning that the whole broker is already replaceable and browserid.me
   needs no payments machinery. Against that: rail decoders, exchange rates, spend
   counters and a key share are payments machinery, the 2026-11 audit just moved pay
   parameters out of core, and the payments draft says compromise of the money
   service must not reach issuance. **Recommendation:** a separate service, named as
   the `pay:` warrant's audience like the custodian, which browserid.me may also run
   on another domain. That keeps replaceability and reuses the custodian's cap code.
   The cost is that users choose a provider separately from their broker unless we
   default it. Dan's call.
2. **Which rail first.** The EVM contract is cheapest but has the privacy problem Dan
   called a major downside. Aztec needs its status checked. Nightshade needs Avail.
   **Recommendation:** check Aztec first, and build the descriptor and SBO changes to
   be independent of the rail.
3. **Abandonment as a ruling.** Who triggers it and who pays? Is permanent lock
   acceptable if the adjudicator also vanishes?
4. **Threshold keys or explicit co-signatures first?** FROST is simplest where
   ed25519 works, but needs a key-generation ceremony, a home for the human's share,
   and a resharing path.
5. **Reputation signal for rail escrow** (Part 2).

## Market snapshot

A survey from 2026-09-30, already five weeks old. Some dates and adoption figures
came from secondary or promotional sources. The chart is at
https://claude.ai/artifact/8JYqqSB6PzmGVhmw4eJsEW (private; its escrow cell for
browserid-pay should read "a party the user picks", not "one company").

- **No product found lets the user pick a policy authority separate from wallet and
  rail.** That is the opening.
- **Closest prior art:** Guardian Wallet (2-of-3 agent / policy / human; small
  project), Turnkey consensus policies, Privy key quorums, Lit Vincent.
- **Warrant counterparts:** Mastercard Verifiable Intent, AP2 open mandates (now at
  FIDO), Kite's Standing Intent, ERC-7710. They check per transaction; cumulative
  budgets need a stateful party. Translate to them rather than compete.
- **Agreement counterparts:** ERC-8183 / Virtuals ACP (evaluator fixed at job
  creation; closest live match) and GenLayer Internet Court (nearest full stack;
  mainnet was targeted for Q4 2026, so check whether it shipped). Kleros for layered
  appeals. None keeps terms private or gates on reputation.
- **Standards venues:** EMVCo "Intent Services" is the same role as the co-signer
  (its comment window closed 2026-09-30, so check the outcome), plus FIDO's agentic
  working groups and the x402 Foundation.

## Where to start

Nothing here is blocked on a rail decision. In order:

1. Decide 1 and 2 above.
2. Check Aztec's status, and ask Avail whether Nightshade would take a signature-attested
   fulfillment type.
3. Specify the `escrow` descriptor, settlement keys and lock evidence against
   `agreement-v1`. Write the pay-parameters spec (`-al56`) with the co-signer in mind.
4. Prototype the co-signer from the custodian's cap code, on one rail.
