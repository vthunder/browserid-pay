---
# browserid-pay-xamg
title: Custodian and adjudicator act from the record, not from presentations
status: in-progress
type: feature
priority: normal
created_at: 2026-12-10T14:10:02Z
updated_at: 2026-12-11T22:49:42Z
---

Direction agreed with Dan 2026-12-10 (custodian: his pick of option 2 in the Dulybound walk-through; adjudicator: he called its public API a weird design, the same treatment was proposed and not objected to, confirm before building). Context: browserid-ng docs/plans/2026-11-13-managed-agents-design-draft.md, section 'Resources that read the record'; bean browserid-ng-kw2g.

## Today

- Custodian: lock, acknowledge, dispute and register each take a presentation whose audience is the agreements collection (or one agreement). That audience names a place on the record, not the custodian, so a second custodian could replay it while it is valid.
- Adjudicator: file-dispute and respond take a presentation at the adjudicator's own origin, used only to check the caller is a party; plus case status endpoints and a push of the ruling to the custodian.
- Each needs its own grant from the person, which a managed agent (one manager grant, signed once) cannot get for a custodian or adjudicator named later.

## Direction

- An agent presents itself only to the record and the relay.
- Commit request, acknowledgement and dispute are entries on the record (the last two already are). The custodian reads them and acts; it reads the agent's limits from the chain stored with the entry and enforces them.
- The adjudicator opens a case from the dispute entry, writes 'case opened, respond by position N' and the ruling to the record; the custodian settles from the ruling entry, no push.
- Private material (price to the custodian; sealed terms and opened work to the adjudicator) travels sealed through the relay. Relay messages are capped at 16 KB today.
- A reveal that does not match its commitment can no longer be pinned on a sender; what counts against a party is listing a hash in its response and never supplying matching content.

## Open

- [x] Confirm the adjudicator half with Dan (confirmed 2026-12-10)
- [x] How the custodian learns which account pays and is paid: the owner at the top of the chain stored with the entry (payer from the commit request, payee from the acceptance); register goes away. The price reaches the custodian sealed through the relay, and its committed entry carries a salted hash of the amount for the seller to check (agreed 2026-12-10)
- [x] Carrying large material: the relay message is a pointer (URL, hash, key sealed to the recipient) to ciphertext stored anywhere; the hash is already on the record. Known gap, accepted for now: nothing proves the content was at the URL when delivery was reported; an availability attestation can come later (agreed 2026-12-10)
- [x] x402 pay:transfer stays an ordinary custodian audience, out of the first Dulybound version (agreed 2026-12-10)
- [x] Write the design; depends on browserid-pay-ntd0 for paths

## Rail (2026-12-10)

Dan prefers a payment provider's marketplace product (Stripe Connect, separate charges and transfers) over our own escrow or crypto for the first real rail. It is still charge-and-hold by the platform, with fees and chargeback exposure, but funding is simple. The custodian becomes the service that checks limits and instructs the provider; the record flow above is unchanged. Unanswered, for Stripe: whether dispute-length holds are acceptable, restricted-business status, and how a bank chargeback interacts with a ruling.

- [x] (dropped, Dan 2026-12-11: not tracked) One-page flow to put in front of Stripe
- [x] (superseded 2026-12-11: per-agent limits are the manager's own state; the grant carries only the ceiling) Limits: per-deal maximum in cap; window and counters keyed on the registration; seller limits as their own parameter
- [x] (superseded 2026-12-11: a one-off approval is the manager's state, no exceptions parameter) One-off approval over the limit: `exceptions: [{ agreement, amount, in_budget }]` inside the contract:agreement entry; agreement is the proposal hash; in_budget is required and says whether the amount is added to the window counter (Dan, 2026-12-10: the schema expresses both even if the dashboard offers one). Spec it and enforce it in the custodian

- [x] (superseded 2026-12-11: no cut-off entry; the manager's limits take effect at once) Cut-off entry: when a limit is lowered, an agent paused or an exception withdrawn, the manager writes 'for this registration, ignore agent records issued before T'; the custodian honours it only from the registration's manager and reads the log in order (2026-12-10; see the managed-agents draft in browserid-ng)

## Revised 2026-12-11

Dan: the party that moves a person's money needs a clear line of consent from that person. With Dulybound as the money-holder (payment provider behind it), limits, one-off approvals and pauses are Dulybound's own account state: not on the record, not in any grant. The agent asks to commit by calling Dulybound directly, signed in as itself. This drops, from the items above: the commit request as a record entry, limits read from the chain, the exceptions parameter, the cut-off entry and limits keyed on the registration as protocol matters. Kept: acknowledgement, dispute and ruling as record entries the money-holder and adjudicator act on; committed/paid/refunded written by the money-holder; the pointer hand-off for large material. A separate custodian would be an ordinary audience the person grants to when funding an account there. See 'Who enforces limits' in the managed-agents draft (browserid-ng).

## Separate money-holder (2026-12-11)

Dan may put the payment provider's account in its own small company, kept apart from Dulybound, and wants Dulybound built for several unrelated money-holders. Shape: the person grants Dulybound (not the agent) a plain warrant at the money-holder to commit money for their deals, optionally with an overall ceiling the money-holder enforces. The agent asks Dulybound; Dulybound checks its own limits and presents that warrant to the money-holder. The money-holder settles from the record (acknowledgement, ruling) and writes committed/paid/refunded. Per-agent limits stay Dulybound's account state.

- [x] Define the money-holder interface (commit call with the manager's warrant; settle from record entries; the proposal names the money-holder)
- [x] (dropped, Dan 2026-12-11: not tracked) Ask Stripe whether the platform account must be a registered business

## Decided 2026-12-11 (Dan)

- The grant to the money-holder carries an overall ceiling, on by default.
- A one-off approval over the limit does not count against the period's budget (the data model can still express either).
- The agreement names the money-holder by location (a URL), not by identity (an email).
- The adjudicator fee is already designed and built (fees in the terms, taken at commit, returned if unused, paid on a ruling, `fee: escrow|payer|payee`); it carries over unchanged.
- The money-holder trusts Dulybound only partly: it must be able to verify what it is asked to do from signed objects, not from Dulybound's say-so.
- Chargebacks are the money-holder's risk, priced into its fee. Not a design question.
- Per-writer paths (browserid-pay-ntd0) and the grants riding in the onboarding request: build, and debug if they fail.

## Proposed, not yet agreed

- Linking a person to the money-holder is a sign-in-and-grant at the money-holder's own page (an OAuth-shaped exchange): Dulybound sends the person there; one wallet dialog signs them in as their handle and grants Dulybound the right to commit, with the ceiling; the page then takes the payment method or payout details; Dulybound collects the grant on return.
- Commit call: Dulybound presents that grant plus the agreement id and the opened terms. The money-holder reads the proposal and acceptance from the record itself and checks: the proposal names its URL; the paying agent's chain ends at the grant's signer; the opened terms match the commitment both agents signed; the total is under the ceiling. Settlement stays driven by record entries only.

## Setup at the money-holder (2026-12-11, Dan's UX; mechanism proposed)

Dan agreed the commit call and its checks above. For setup he wants: a payment providers section in Dulybound's settings (a list, one entry at first; an arbitrary URL later, maybe), the provider's configuration embedded right there with no full-page navigation, bound to the signed-in Dulybound user with no separate sign-in at the provider.

Proposed mechanism: no sign-in at the money-holder at all. The grant to the money-holder stays in the first approval (three grants) and also covers setup. Dulybound presents it server to server and gets back a one-time setup link bound to the grant's signer; the settings screen shows that link in a frame, where the person enters a card or payout details. A provider added later needs one wallet dialog for its grant, then the same frame. The money-holder allows framing only by marketplaces it lists. This replaces the sign-in-and-grant exchange proposed earlier.

## Decided 2026-12-11, later (Dan)

- Term: **payment provider** (was custodian / money-holder). Rename tracked in its own bean; this bean's title and older text keep the old word.
- Commit call and its checks: agreed as proposed above.
- Setup: agreed as proposed (grant presented for a one-time setup link, shown in a frame on Dulybound's settings; no sign-in at the provider). The card processor's or a bank's own window may still open.
- Grants for the common payment providers all ride on the first approval (one today). The settings pane detects a provider with no grant and asks for that one grant.
- The proposal already names the provider by URL (`custodian: <origin>`); only the field name changes.

Term changed again on 2026-12-11: **paymaster**, not payment provider (bean browserid-pay-xdg7, renamed in code). Read 'custodian', 'money-holder' and 'payment provider' above as paymaster.

## Decided 2026-12-11, last round (Dan)

- Dulybound's screens say Paymaster too.
- Ceiling: Dulybound proposes it on its connect screen and the wallet's approval shows it; $100 a month to start, to be revised and later fitted to the person.
- The paymaster refuses a commit whose payee has no payout account with it.
- The direct mode (an agent presenting its own grant to the paymaster: lock, acknowledge, dispute, register, and caps in the person's grant) is deferred and can be removed; only the manager-presents model is in scope for now.
- Next: write the paymaster interface (docs/plans/2026-12-11-paymaster-interface-design-draft.md), then the adjudicator design.

Interface draft written 2026-12-11: docs/plans/2026-12-11-paymaster-interface-design-draft.md (for Dan's review; three open questions at its end).

2026-12-11 review of the interface draft (Dan): name the paymaster by identity (email) in the agreement, not URL; identity -> endpoints via its record listing, origin -> identity via /.well-known/paymaster, both must agree; a custom paymaster can be added by typing its email. One commitment over two salted parts (money, rest) so the paymaster sees only the money part. Ceiling counting as proposed. Backstop-with-card-charges question deferred.

2026-12-11: adjudicator draft written, docs/plans/2026-12-11-adjudicator-from-the-record-design-draft.md. Rule: every input is a record entry or private material whose hash is on the record, so no presentations to or from the adjudicator. Four open questions at its end, awaiting Dan.

2026-12-11 review of the adjudicator draft (Dan): pings direct from the writing agent to adjudicator and paymaster, no authority in them; window starts at opened; response entry kept with note, list of reveals dropped; private material direct; no manager approval to dispute; adjudicator must hold a paymaster account, checked at commit, paid at ruling. Timestamps: browserid-pay-m0zt.

## Built 2026-12-11 (not released)

Both designs are built in three commits' worth of work: deadlines as record times (m0zt), per-writer paths and hash ids (ntd0), then the paymaster interface and the adjudicator from the record.

- Paymaster: accounts (setup link, status), POST /api/commit with the eight checks, look, settlement from confirmed record entries, committed/settled entries, well-known document; /api/escrow/* and the contract:agreement scope removed.
- Adjudicator: POST /api/material and /api/look, opened { window_secs } (the deadline is the entry's record time plus the window), ruling with considered, then it tells the paymaster to look; the case routes removed.
- A service signs in to the paymaster as itself with a grant that is its own or carries login; the account is the acting identity's.
- SDK/MCP: commit via a manager, look, material; status from the record. demo/lib/manager.mjs is a reference manager standing in for Dulybound.
- Workspace tests, 62 SDK tests and make demo-local pass.

Not built: pointers for large material (URL, hash, sealed key); the real manager (Dulybound) and managed agents in browserid-ng (kw2g, still a draft); card processing. Closed 2026-12-11: ceiling windows run on the record's clock; the SDK sends opened deliveries before it writes the response entry, so a ruling cannot start without them. Left as is (Dan): the reference manager does not verify scorecard signatures; the real Dulybound service replaces it.
Release: needs sbo b0be560 or later in the daemon (entry time, /v1/head, grantor), the record policy update, then SDK and services together.
