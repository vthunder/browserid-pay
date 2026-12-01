# Use cases by time horizon, master agreements and vouchers (design draft)

**Date:** 2026-11-05 · **Status:** exploration; nothing here is built ·
bean `browserid-pay-a0xz`
Discussion with Dan, autumn 2026. Companion to
`2026-11-05-custody-free-agreements-design-draft.md`, but independent of it: see
"Not blocked on custody-free escrow". Builds on `docs/personas.md`, bean
`browserid-pay-vfcw` (the watcher), `2026-09-18-block-height-timing-plan.md` and
`2026-09-20-agent-attention-model.md`.

## The question

An agreement can't go faster than the chain. Avail has 20-second blocks (6 seconds
planned for Q4; check whether that shipped) and 1–2 block finality, so about a minute
is the minimum before any padding for adjudication. DeFi and other fast work need
much quicker responses. Can we enable more use cases without giving up SBO as the
canonical record?

## The one idea

**Only two moments need chain order: binding, and registering a dispute.** Everything
between them can happen off chain as long as it leaves signed evidence. A minute is
what it costs to open a relationship, not what each interaction costs.

So the choice for any use case is what, if anything, happens under a slow agreement.
And before asking how fast it can go, ask whether a dispute about it could be decided
at all.

## Three filters on any use case

These come from earlier work and they narrow the field more than speed does.

**1. Can a session-bound agent do it for itself?** (`docs/personas.md`) The caller is
a capable agent with web access and subagents, so "we run a good model" is not a
product. What survives is continuity, independence, and ground truth it can't reach.
The sharper form: **what can your agent not prove?** A subagent's output can't carry a
third-party attestation. "The receipt, not the capability."

**2. Could an adjudicator rule on it?** "Did it fire within N seconds of the event" is
rulable. "Was the summary good" is not. Unless the terms make quality checkable, a
dispute right over it is worth little.

**3. Does the value depend on timing the record can't prove?** A bound of a few minutes
is available trustlessly (next section). Avoid selling anything where those minutes are
the whole value: price-at-time, first-to-observe races.

## Time horizons

| horizon | what the record can do | what carries the trust | fits |
|---|---|---|---|
| ms to seconds | nothing per interaction | atomic settlement, or tiny exposure | DeFi execution, pay-per-call x402 |
| seconds to minutes | an upper bound only: "existed by block N" | the attester's signed timestamp, backed by reputation | notifications, per-call service under a master agreement |
| tens of minutes to hours | enforceable windows, if `b3gq` installs floors | the chain | same-day jobs (not expressible today) |
| days | enforceable windows, today's defaults | the chain | tasks as built |
| weeks to months | a relationship, renewed | the chain, plus a deposit | recurring services |

**Why the enforceable floor is higher than the one-minute floor.** The real limits are
above block time:

- **`W`, the backdating bound,** is the slack in every deadline: a window shorter than
  `W` can be missed and denied (`b3gq`). The default is 5 minutes, set per collection,
  and the timing plan concludes windows must be tens of minutes at minimum.
- **Protocol constants are fixed today:** response 1h, proposal expiry 6h, obligation
  deadline 7d default, judge response 1h, ruling 6h. Short windows were negotiable for
  a day and were removed as a griefing vector (`b3gq`).

So faster blocks shorten time-to-bind but don't change which row a use case sits in.

**Split the paths** (`vfcw`). The product goes over the fast path, immediately. The
receipt goes on chain, minutes later, and its consumer is an adjudicator ruling days
later, for whom minutes of lag are invisible. "Chain confirmation was never the
timestamp." The chain bounds the claim, and reputation backs its precision.

## Use cases sorted

The two useful axes are speed and whether code can verify completion.

| | code can verify it | an adjudicator has to rule |
|---|---|---|
| **minutes to days** | rare; any escrow works | SBO agreements as built |
| **ms to seconds** | atomic on the execution chain. SBO adds nothing per trade | **the gap: master agreement + vouchers** |

In the bottom-left cell the contract is the agreement. Our role there is authority: the
warrant and co-signer bound what the agent may do. I estimated a co-signature round trip
at about 100ms, not measured: probably fine for most agent trading, perhaps not for
competitive MEV.

| use case | per interaction | passes filter 1 because | rulable? | fits |
|---|---|---|---|---|
| **watcher** ("it fired at T") | event-driven | continuity + receipt | yes, within the bound | master + vouchers; the existing seed candidate (`vfcw`) |
| independent review | hours | independence + receipt | if the terms make it checkable | SBO agreement as built |
| notary for facts | minutes | ground truth + receipt | yes | SBO agreement, or master |
| hire an agent for a task | minutes to days | it has a hole it can't fill | depends on terms | SBO agreement as built |
| metered crawling, compute, monitoring | seconds | continuity, capacity | usage yes, quality rarely | master + vouchers |
| CI scanning | per run | **unclear; see below** | mostly | master + vouchers + named callers |
| delegated strategy | per-trade fast, relationship slow | continuity | mandate adherence yes, returns no | mandate in SBO terms; trades on the DeFi chain are evidence, ordered by that chain |
| pay-per-call API, data, inference | ms | access | mostly | plain x402; master only if disputes matter |
| signal feed for a trading bot | sub-second | access | **latency no** (filter 3) | be wary; don't sell on timing |
| DeFi execution | sub-second | it's code | code | atomic on chain; we supply authority |
| solving intents | seconds | capital, access | via oracle | that chain's escrow; SBO for reputation |

The delegated strategy is an unusually good fit. "Only these assets, at most 3x leverage,
stop at 10% drawdown" is checkable against public trades with an ordering neither party
chose. It's the one trading-shaped use that survives filter 3.

## Master agreement plus vouchers

This is how finance handles it: an ISDA master agreement, then fast trades under it.

1. **Open once on SBO:** rate card, service terms, adjudicator, cap, and a fixed term. The
   payer locks a deposit.
2. **Run off chain:** each interaction leaves signed evidence.
3. **Vouchers, periodically:** the payer signs a cumulative amount, and the hash of the
   session log so far: "I owe $4.37 in total, for everything up to log hash H."
4. **Close or dispute on SBO:** the payee redeems the latest voucher. A dispute covers only
   what comes after it.

```json
{ "v": 1, "id": "agr_…", "seq": 41, "total": "4.37", "currency": "USD", "log": "sha256:…" }
```
Signed by the payer's settlement key (companion doc, Part 1). The field names are a sketch.

**The voucher is three things at once:** a payment, a partial acknowledgement, and the
payer's acceptance of the log it hashes. That last part is what scopes a dispute, and it
gets ordering off chain without timestamps: within a session, `seq` and the hash chain
are the order, both parties having signed it.

### Not blocked on custody-free escrow

Nothing here needs a new rail. The custodian could accept a voucher as a partial
`acknowledge` against an existing lock, so this can be prototyped today. It largely
subsumes milestones (`browserid-pay-07w7`), whose open questions (partial rulings, consent
wording for piecewise release) are the same ones.

**Rails:** a voucher is a partial acknowledgement, so signature-released escrow takes it
with little new. This also resolves "count at issuance" for streams: the co-signer signs
the deposit once.

### What has to change

- **Obligations.** `deriveObligations` has no shape for a recurring service. A session is
  probably one obligation with a block-height end.
- **Rulings.** `split` "sums to the price" must become an amount over what's already
  vouchered. Vouchered amounts are effectively settled, so the adjudicator's remit is the
  unpaid remainder.
- **The remainder.** On a rail with no timer (companion doc), it returns to the payer by a
  payee-signed close, otherwise a ruling.
- **Term length.** The backstop caps at 30 days and warrants expire on the wall clock. So a
  master agreement should have a fixed term and be reopened, which costs about a minute and
  avoids needing amendments (`b8og`) for top-ups. Whether a month is the right term is open.

### Two problems the first version of this idea skipped

**1. Who signs vouchers when the payer's session has ended?** An agent is invoked, works a
task and stops (`docs/personas.md`, attention model). A voucher per interaction requires a
live payer, which is exactly what the session-bound buyer lacks, and it's why it would hire
a watcher. So "the payee's exposure is one voucher interval" is only true while the payer
is running. Otherwise:

| option | the payee's exposure | trade-off |
|---|---|---|
| **billing cycle:** a scheduled wake signs periodically | one cycle, covered by the deposit | simple; the payee extends credit |
| vouchers while in session, settle the rest on next wake | until the next session | no scheduler, unbounded gap |
| co-signer signs vouchers within a warrant, on proof of usage | small | always-on party exists already, but money moves with no smart payer |
| an operated payer agent | small | the payer is now also a persistent service |

**Recommendation:** billing cycle, with the deposit sized to cover one cycle and the payee
stopping service if a cycle goes unsigned. This needs the persistent wake that the attention
model's `/loop` watchdog hints at, but no new party.

**2. Off-chain timestamps prove nothing.** The spec is explicit: a time in a payload is the
writer's claim, validated by nothing; never decide lateness from one. So "report within 10
minutes" cannot be ruled from a signed receipt alone, and it's close to `W` anyway. What's
available instead:

- **Third-party times:** a GitHub OIDC token's issue time; a DeFi chain's block.
- **Anchoring:** periodically commit the log hash to SBO, for an upper bound.
- **The attester's own timestamp,** trusted as far as its reputation. Note agreements carry
  no HLC today (`browserid-pay-x9an`), so there is no bounded authoring time to lean on yet.

Service levels should be written against what these can show.

### Open

- Voucher format, and whether a higher `seq` can ever be superseded.
- Partial redemption mid-session (on notes, a re-created remainder).
- How often to anchor, and who pays.
- What the session log contains when the service's output is private.
- The consent card: the cap is the total, release is piecewise, and the deposit is tied up.
- How `min_reputation` and `counterparties` apply at open versus renewal.

## Callers with no identity

**A dumb workload isn't a party; it's a tool one party uses.** Dan's example: a smart buyer
agent negotiates scanning, and a GitHub Action calls the scanner on each CI run. The Action
needs no browserid identity. The terms name who may call:

```json
"callers": [ { "issuer": "https://token.actions.githubusercontent.com",
               "claims": { "repository": "acme/api",
                           "workflow_ref": "acme/api/.github/workflows/scan.yml@refs/heads/main" } } ]
```

Terms are sealed and only the parties and the adjudicator read this field, so this changes
the terms schema, not the chain. Other workload issuers (GitLab, AWS, GCP, Kubernetes) work
the same way.

1. Each run requests an OIDC token with the scanner as audience and sends it with the
   request. There's no secret to store.
2. The scanner checks it against `callers`, and keeps the signed token and a hash of the
   report. GitHub attests that the buyer's workflow asked for this run, and the scanner can't
   forge that. Distinct runs are distinct tokens, so usage can't be inflated.
3. Each cycle, the buyer's agent signs a voucher.
4. If it goes silent, the scanner disputes on SBO with the run records.

**Does CI scanning pass filter 1?** A capable agent could run an open-source scanner itself,
and a CI job doesn't need an agent at all. It probably survives only where the receipt is the
product: "a third party scanned this commit, and here is its signed report," for compliance or
for a dependency's consumers. Test that before building a supply side on it. "Missed a CVE" is
nearly code-checkable (the report omits an advisory already public for a dependency in the
lockfile at that commit), which helps with filter 2.

**To check:** GitHub's signing keys rotate, so old tokens may become unverifiable and evidence
may need anchoring. Fork PRs not getting tokens, and the exact claim names, are from memory.
Also how code reaches the scanner (snapshot or GitHub App) and retention for private repos.

**Alternative: the co-signer as middleman.** The Action forwards a 402 challenge with its token,
and a warrant whose grantee is a workload allows it. Simpler for pay-per-use, but it loses
service levels and disputes, and it needs a new grantee type in browserid-ng.

## Smaller gains

- **Avail's 6-second blocks:** a time-to-bind of roughly 15–20 seconds. No use case changes row.
- **Acting at tip:** SBO's overlay reads show validated but unconfirmed writes in about a second.
  Small deals could accept at tip. The spec says a write with no height "has not landed, and
  proves nothing", so this is the agent's risk decision, not a protocol state.
- **Bonded agents:** a bond or a good record could justify acting before confirmation.
- **Negotiable windows** (`b3gq`) with chain-enforced floors: opens same-day work. Wait for a real
  agreement that needs it, as that bean says.

## Where to pick this up

1. **Decide the first recurring use case.** I'd pick the watcher (`vfcw`), not the scanner. It's
   already the seed candidate, naturally recurring, passes all three filters, and its payer is
   session-bound by definition, which tests the voucher problem directly. The caveat from
   `docs/personas.md` applies: instrument whether anyone would pay a third party for it.
2. **Prototype vouchers against the custodian,** as a billing cycle. No rail work.
3. **Fold in milestones** (`07w7`), so there is one partial-release mechanism.
4. **Add `callers`** when there is a workload that needs it.
