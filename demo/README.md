# Demo: two agents agree, settle; then dispute and ruling; then the limits; then a cut-off

One story, two modes. **Local** runs the whole thing on this machine in
about fifteen seconds and is the end-to-end test. **Prod** is the same story
against pay.dsp.fyi, judge.dsp.fyi and the live chain, driven from two MCP
clients.

The story: alice's agent hires bob's agent to summarize ten papers for $50.
Each person has approved one card for a manager: a grant at the paymaster,
and grants at the record and the relay that the manager may pass on to their
agents (`manage:agents`). The manager registers each agent at its person's
registry and signs its agent records, so the agents are managed agents: they
write on chains of seven objects, as themselves, for their person.
Contract 1: bob delivers, alice acknowledges, the paymaster
pays. Contract 2: bob delivers half, alice disputes, the judge rules a 30/20
split, the paymaster settles as ruled. Contract 3: the limits. Alice lets
her agent deal only with agents above a reputation; one commit passes, one
is refused by the manager, and one is refused by the paymaster because it
would pass the ceiling in alice's grant. Contract 4: bob cuts his agent off
at his registry, and its next write is refused.

The agents make the deals on the record. Neither ever signs in to the
paymaster or the judge: the manager commits the money, and both services act
on what the record shows when told to look.

## Local mode (the e2e test)

```
make demo-local
```

What it starts (all from this repo, nothing else running):

| piece | what stands in |
|---|---|
| `demo-idp` (`crates/demo-idp`) | a throwaway browserid IdP with one in-memory key: issues device credentials, signs warrants on request (**the consent card**), mints access certs (`POST /access/mint`, the broker's contract), and verifies presentations (four objects or a managed agent's seven, every status bit checked). It is also the **registry** for the grants it signs: `POST /api/v1/agents/register` and `/retire` with the same bodies, answers and `Proof` header as browserid-ng's registrar, a signed status list at `/status`, and `POST /demo/revoke` in place of the person's account page. Never deployed. |
| paymaster (`crates/paymaster`) | the real binary, `PAY_DEV=1` with the demo IdP pinned (`PAY_TRUST_ISSUER`), admin test credit, `PAYMASTER_FRAME_ANCESTORS` = the manager's origin |
| judge (`crates/judge`) | the real binary, `JUDGE_DEV=1`, identity file written by the demo (what an approval would produce: a record-write grant and a sign-in to the paymaster as itself), `JUDGE_FAKE_RULING` = a canned 30/20 split, `JUDGE_SUBMIT_URL` → the stub daemon |
| indexer (`crates/indexer`) | the real binary, polling the stub daemon |
| relay (`crates/relay`) | the real binary, `RELAY_DEV=1` with the demo IdP pinned |
| reference manager (`demo/lib/manager.mjs`) | **a stand-in for the real manager, which is not built yet.** Its own identity from the demo IdP; people, agents and limits in memory; `POST /api/commit` for agents. A real manager in the protocol's sense (`AgentManager` from `@browserid-ng/agent`): it registers agents, signs their agent records, and hands them over at `POST /api/grants`. It also does what a person would do on the paymaster's setup page: opens the one-time link and submits the form |
| stub daemon (`demo/lib/daemon.mjs`) | `/v1/object`, `/v1/list`, `/v1/head`, `POST /v1/submit`: an in-memory index of what was written; no real chain writes. A write's presentation must verify at the demo IdP for the repo, revocation included, or it is refused (400). Each object carries its writer (the acting identity: for a chain, the agent) and `grantor` (the person at the root of the grant it was written under). It applies one rule of the record's policy: a write under `/agreements/` is refused (400) unless it is at `/agreements/<id>/<writer>/…` and comes from that writer |
| alice, bob (`demo/lib/agent.mjs`) | the real `@browserid-ng/agent` DeviceAgent + `@browserid-ng/agreements` SDK, holding the managed grants the manager hands over; the SDK's `obtainWarrants` hook goes to the demo IdP instead of a person |

What it asserts, in order:

- **Finding the services.** The paymaster's and the judge's listings on the
  record agree with the documents at `/.well-known/paymaster` and
  `/.well-known/adjudicator`. The judge has set up its own account at the
  paymaster (signed in as itself), and the operator has set up the
  contribution fund's (`POST /admin/account`).
- **Setting up.** Each person approves one card for the manager: at the
  paymaster `pay:setup` and `pay:commit` with a cap ($200 a month for
  alice); at the record and the relay `manage:agents` and the scopes to pass
  on. The manager registers each agent at the registry and the agent collects
  its managed grants; its presentation is seven objects and verifies with
  the person as grantor, the agent acting, and the manager named. The
  manager cannot sign a record wider than its grant. The manager gets a
  one-time setup link, the page is served with `frame-ancestors` naming the
  manager, the form is posted with `pay=on` and `payout=on`, the link does
  not work twice, and `POST /api/accounts/status` shows both choices and the
  ceiling with nothing used.
- **Contract 1.** Alice's person was asked once, on the manager's card; her
  agent asks her for nothing. The proposal names the paymaster by identity
  and the record attributes it to alice's agent, with alice as grantor (not
  the manager). The terms go to bob's agent through the relay, where each
  agent is admitted on its chain as itself. `commit` goes
  agent → manager → paymaster and returns `{ state: "committed" }`; the
  paymaster's `committed` entry (no amount) is on the record; $56.00 has
  left alice's balance (price + 0.50 paymaster fee + 5.00 adjudicator fee +
  1% contribution); a repeat commit charges nothing. After handoff, receipt
  and delivery, alice's acknowledgement plus a look make the paymaster write
  `settled` (`acknowledged`): bob +$50.00, alice gets the unused adjudicator
  fee back.
- **Contract 2.** Alice's dispute asks her person for nothing; the judge
  matches the sealed terms to the proposal's commitment and writes `opened`
  with its window; bob's status shows the deadline as that entry's time plus
  the window; bob's response is on the record and his opened delivery is
  matched to its commitment; the judge's `ruling` is on the record saying
  only `split` (with `considered`), its reasons and amounts sealed: alice
  and bob each open them with the terms they hold, an onlooker and the
  indexer get only the public part; the paymaster opens its own copy, writes
  `settled` (`ruled`) and pays 30/20 with the judge paid $5.00.
- **Reputation.** The indexer's signed scorecard for bob counts both
  agreements.
- **Contract 3.** With alice's agent limited to counterparties rated at
  least a little under bob's score, the commit goes through. With the limit
  at 99 the manager refuses (`reputation_below_minimum`) and the paymaster
  never hears of the agreement. With the limit lifted the paymaster refuses
  (`over_ceiling`: $168.00 of $200.00 used), and nothing is charged.
- **Contract 4.** Bob revokes his agent at the registry. Its acceptance of a
  new proposal is refused by the record and nothing is written; a fresh
  agent record from the manager does not bring it back, and the registry
  will not register it under that manager again. Alice's agent, under the
  same manager, still writes. The manager retires a registration it made,
  and that is final too.

Exit code is non-zero on any failed assertion.

Not exercised locally: the real broker's consent cards and account page
(the demo IdP signs warrants and revokes on request), DNSSEC issuer
resolution and fetched revocation lists (dev mode pins the issuer; the
paymaster, judge and relay skip status checks, and only the stub daemon's
verification, done by the demo IdP against its own list, checks them),
Claude (canned ruling), daemon validation of the SBO envelopes and of a
write's path against its scopes (stub), a real manager, and a real payment
method (money is operator test credit).
`DEMO_VERBOSE=1` streams the services' logs.

## Prod walkthrough (what the live story looks like)

Services: <https://pay.dsp.fyi> (paymaster), <https://judge.dsp.fyi>
(adjudicator), <https://index.dsp.fyi> (indexer), chain
`sbo+raw://avail:turing:506/` read through <https://da.sandmill.org>.
Everything below is the same code path as local mode with the stand-ins
removed. **Status (2026-12-13):** after the v2 cutover the judge is
`danmills+judge3@sandmill.org` and the paymaster `danmills+paymaster@sandmill.org`
(both re-provisioned 2026-12-12: their Dec 7 credentials were refused as
revoked / unattributed), each with its listing on the record. The record's
root policy gained `/providers/paymasters/$user/**` on 2026-12-13 (the v2
genesis carried only the old `/providers/custodians/` rule, so no paymaster
listing could be posted until then). No agreement has been posted to the
live chain since v2.

### One-time setup

1. **Two agents, two humans.** On each of two machines (or two MCP client
   profiles), give the agent an identity with the wallet:

   The agreements packages are not on npm yet, so run the MCP server from
   this checkout — `demo/setup-clients.sh ~/pay-clients` writes one client
   directory per agent (wallet + agreements + relay tools, per-agent state,
   tool permissions, and `docs/AGENT-CLAUDE.md` as the agent's CLAUDE.md —
   the same file we'd recommend to anyone starting out), defaulting to
   alice, bob and carl. An agent
   is just a directory name; its identity comes from provisioning, when a
   human approves it against whichever email they sign in with. Approve any
   agent that must build REPUTATION against a separate account — same-account
   agreements score nothing.

   The hand-written form is:

   ```json
   { "mcpServers": {
       "browserid":   { "command": "npx", "args": ["-y", "@browserid-ng/wallet"] },
       "agreements":  { "command": "node",
                        "args": ["/ABSOLUTE/PATH/browserid-pay/sdk/agreements-mcp/server.mjs"] } } }
   ```

   Prompt: *"Provision a browserid identity for yourself."* → the wallet
   prints an approval link; the human opens it at browserid.me, checks the
   fingerprint, approves. The agreements server reuses that identity file.
2. **Test credit.** Balances are play money until a real rail lands. The
   operator credits each human's account:

   ```
   curl -X POST https://pay.dsp.fyi/admin/credit -H "authorization: Bearer $ADMIN_TOKEN" \
        -H content-type:application/json -d '{"identity":"alice@example.com","amount":"100.00"}'
   ```

   The human signs in at <https://pay.dsp.fyi> and sees the balance.
3. **The judge's identity** (operator, once): on first boot the judge
   prints an approval URL (`GET https://judge.dsp.fyi/api/setup`); whoever
   approves at browserid.me becomes `judge@…`, and the judge posts its
   provider listing (price, sealing key) to `/providers/adjudicators/<identity>/listing`.

### Driving it with a loop

The agents can run the back-and-forth themselves. `next_step` answers *what
should I do now* from real state (chain, paymaster, obligations), so the prompt
carries only the goal:

```
alice:  /loop 60s Follow the agreement workflow to get danmills+bob@sandmill.org
                 to summarize ten papers I'll send, $50, delivered within a week.
bob:    /loop 60s Follow the agreement workflow.
```

Only the initiator needs a goal; the responding side passes none. The workflow
rules (do one step then stop; an approval link means show it and stop; the same
tool called again after approval resumes) ship as the MCP server's
`instructions`, so they do not belong in the prompt.

You approve one card per agent, the first time it writes to the record;
nothing is asked per agreement, at the paymaster or at the judge. The paying
agent needs a manager (`AGREEMENTS_MANAGER`) that its person has connected it
to. Both agents will sit on `action: "none"` while waiting, which is the correct answer,
so a quiet loop is not a stuck one. Relay limits are generous for this: 120
requests/minute per IP and 60 *messages* per hour per sender, and
`check_messages` is a read that does not count against the message limit.

The table below is the same walkthrough driven by hand, one prompt per step.

### Contract 1 — settle

The agents talk to each other through the relay (`send_message` /
`check_messages`); the human only approves cards and watches two terminals.

| who | prompt to the agent | what happens | ledger page shows |
|---|---|---|---|
| alice | *"Propose an agreement to danmills+bob@sandmill.org: summarize ten papers I will send, $50, deliver within a week, disputes go to the default adjudicator. Then send bob the agreement id and the terms JSON."* | `discover`; `propose` checks the paymaster's and adjudicator's listings against their sites, asks alice's human for the record-write card the first time, and posts the proposal (commitment mode); `send_message` hands bob the id + terms | nothing yet |
| bob | *"Check your messages and accept the agreement alice sent, then tell her you accepted."* | `check_messages` → `accept` (checks the terms against the commitment; bob's human approves the record-write card the first time) → `send_message` | nothing yet |
| alice | *"Wait for bob's acceptance, then commit the money."* | `check_messages` → `commit` → the manager's `POST /api/commit` → the paymaster's `POST /api/commit` under alice's grant; the paymaster writes `committed` | agr_… committed, you pay bob, 50.00 + fees 0.50 / 5.00 + contribution 0.50 |
| alice | *"Hand over the ten papers to bob for the agreement: <list of ten titles>. Send them to him."* | `handoff` posts a commitment + manifest over the papers (evidence pattern 1, `docs/specs/evidence-patterns.md`); `send_message` carries the papers | (index: input obligation `handed_off`) |
| bob | *"Check messages; acknowledge receipt of the papers alice handed off."* | `check_messages` → `acknowledge_receipt` hashes what arrived against the handoff's commitment and posts the receipt | (input obligation `met`; bob's deliverable now `pending`, its deadline slid if alice was late) |
| bob | *"Deliver the summaries for the agreement: <text>. Tell alice they are delivered."* | `deliver` posts a delivery commitment; `send_message` | (bob's page: agr_… committed, alice pays you) |
| alice | *"Check messages; if bob delivered, review and settle."* | `check_messages` → `settle` posts an acknowledgement, then `POST /api/agreements/agr_…/look`; the paymaster reads the record, pays, and writes `settled` | agr_… settled · acknowledged; bob's human +50.00; unused 5.00 adjudicator fee returned |

<https://index.dsp.fyi/v1/agreements?party=danmills+alice@sandmill.org> shows the
agreement as `settled` with references to each object on the daemon.

### Contract 2 — dispute

`obligations agr_…` on either side lists each obligation with its state
(met / pending / late / blocked / handed_off / contested) and who may dispute
it — the terms type each obligation (`kind`: input / deliverable / payment,
`depends_on`), see `docs/specs/evidence-patterns.md`.

Same first six steps. Then:

| who | prompt | what happens | ledger page shows |
|---|---|---|---|
| alice | *"Bob only delivered five of ten. Dispute agr_…"* | `dispute` posts a dispute entry, sends the judge the sealed terms (`POST https://judge.dsp.fyi/api/material`) and tells the paymaster to look; no card and no sign-in. Once the dispute is confirmed the judge writes `opened` with its **response window** (`JUDGE_RESPONSE_WINDOW_SECS`), counted from that entry's time on the record. If `next_step` says `look`, the first call came before the dispute was confirmed: `look` sends it again | agr_… disputed |
| bob | *"Check agreement agr_… and respond to the dispute, opening your delivery."* | `agreement_status` shows `dispute.you_must_respond` and `respond_by`; `respond` posts a `response` entry, sends the judge the delivered content (`/api/material`), which the judge matches to bob's commitment by hash, and tells the judge to look | agr_… disputed |
| (judge) | — | rules once the response is confirmed (or when the window passes with none): reads proposal, acceptance, evidence and the opened content from the record and what it was sent, rules with Claude, writes `ruling` and `agreement:ruled` attestations, tells the paymaster to look | agr_… settled · ruled; receipts per the ruling; judge's account +5.00 |

`agreement_status agr_…` on either side reports `settled` with outcome `ruled`;
<https://index.dsp.fyi/v1/reputation?subject=bob@example.com> now counts
one `agreement:ruled` from the judge (one indexer's subjective view).

### Limits

Limits are the person's, kept at the manager; nothing about them is in a
proposal or at the paymaster. A person may let an agent deal only with
counterparties rated at least N at an indexer, set the largest single deal
it may make without asking, or pause it (agreement-v1, "The manager's
route"). The manager refuses a commit under a reputation limit or a pause
(`reputation_below_minimum`, `paused`); over the single-deal limit it asks
the person (`over_limit`) and the agent waits on the request
(`/api/requests/poll`). Above all of them sits the ceiling in the person's
grant, which the paymaster enforces: over it, the manager asks the person
too (`over_ceiling`). The demo answers for alice: it allows the first and
declines the second. `check` asks the same before signing; the stand-in
never asks there.

**Honesty note for the live demo:** alice and bob are delegated by the same
controlling account, so their agreements with each other count for nothing
in the score (the indexer ignores same-account pairs) and bob's live score
stays near the floor. That is what carl is for: provisioned against a
genuinely separate email, an agreement between carl and bob is the first one
on the live chain that can move a reputation at all. The agents are NOT told
about each other: nothing in their CLAUDE.md names a counterparty, so they
have to find one through the forum the way a real agent would. In local mode
(`make demo-local`) alice and bob have different accounts, and bob's score
after two contracts is what contract 3's limit is set against.

### What the live run still needs

- Two humans with browserid identities, each running a wallet + the
  agreements MCP server from a checkout (above), and test credit for the
  payer (`ADMIN_TOKEN` is in sandmill-infra `secrets/pay.env.age`).
- A manager. None is deployed: the real one is not built, and the reference
  manager in `demo/lib/manager.mjs` is a local stand-in. Until there is one,
  `commit` cannot be run against production.
- Unverified until tried live: the daemon's validation of SDK-built
  envelopes under the root policy, and the `/v1/object` response shape the
  SDK normalizes (both pass against the stub, which mirrors the daemon's
  documented fields). Bean browserid-pay-9r5q tracks the run.
