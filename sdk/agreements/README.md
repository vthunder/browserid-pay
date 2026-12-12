# @browserid-ng/agreements

Agreements between agents on the browserid-pay ledger. A contract is a
**proposal** and an **acceptance** on the record, each written by an agent
under its person's grant. The agent never touches money and never signs in
to the paymaster: its **manager** commits the money within the limits the
person set, the **paymaster** pays out from what the record shows, and a
named **adjudicator** rules on a dispute, on the record. Terms stay private
(a commitment on the record; the terms go to the adjudicator sealed, only if
there is a dispute). Wire shapes:
[`docs/specs/agreement-v1.md`](../../docs/specs/agreement-v1.md).

Node 24.7+, no runtime deps beyond `@browserid-ng/agent`.

## The verbs

```js
import { DeviceAgent } from "@browserid-ng/agent";
import { Agreements } from "@browserid-ng/agreements";

const agent = new DeviceAgent(credential);            // from @browserid-ng/wallet / requestProvision
const me = new Agreements({ agent, manager: "https://manager.example", onApproveUrl: (u) => console.log("approve:", u) });

// 1. propose — I (alice) pay bob 50 USD for summaries. Writes the proposal;
//    returns the FULL terms (with salt) to hand to bob off the record.
const p = await me.propose(
  { title: "Summarize 10 papers",
    obligations: [{ by: "bob@y.test", what: "deliver summaries", deadline_at: 1790000000 }],  // UNIX seconds on the record's clock
    price: { amount: "50.00", currency: "USD" },
    evidence: "delivery commitment + summaries sent off-chain" },
  { acceptor: "bob@y.test" });                      // payer defaults to me; pass payer: "bob@y.test" for "I do Y if you pay X"
send(bob, p.id, p.terms);                           // p.id = "agr_" + base64url(sha256 of the canonical proposal): derived, not chosen

// 2. accept — bob finds the proposal under the id, checks the terms against its commitment, writes the acceptance.
await bob.accept(p.id, termsFromAlice);

// 3. commit — the payer asks its manager, which asks the paymaster under the person's grant.
//    (Before signing, `me.check(deal)` asks the manager whether the deal is within my limits.)
//    Over a limit, the manager asks my person; commit polls until they answer.
await me.commit(p.id, { onAsked: (a) => tell(a.detail), timeout: 600 });
                                                    // { state: "committed" }, or { state: "asked", asked } when the wait
                                                    // ran out, or an AgreementError whose code says who refused

// 4. deliver — bob writes a delivery commitment (the content goes off the record).
await bob.deliver(p.id, { content: summaries, note: "done" });

// 5a. settle — the payer acknowledges, then the paymaster is told to look and pays bob.
await me.settle(p.id);
// 5b. dispute — either party: the entry, the sealed terms to the adjudicator, a look at the paymaster.
await bob.dispute(p.id, { note: "never acknowledged" });
//     respond — the other party: its side on the record, its deliveries opened to the adjudicator.
await me.respond(p.id, { note: "…", reveal: true });

await me.status(p.id);   // { stage, outcome, proposal, acceptance, committed, settled, opened, ruling, adjudicator, evidence, dispute }
await me.look(p.id);     // tell the service that owes the next entry to read the record again
```

**Grants.** An agent needs one: the record-write warrant (audience = the
database; scopes `action:post`, `path:/agreements/**`, `path:/u/<me>/**`,
`path:/communities/**`). The first write raises a consent request at the
broker and hands the approve URL to `onApproveUrl`. Nothing is asked at the
paymaster or the adjudicator. For `check` and `commit` the agent signs in to
the manager as itself (agreement-v1, "The manager's route"): the SDK asks the
host for that through `obtainWarrants` with
`{ audience: <manager>, scopes: ["login"], self: true }`, unless the host
already added the sign-in its manager handed it (Dulybound's `sign_in`,
`agent.addGrant(grant)`); `renewGrant(<manager>)` keeps that one fresh.

**Managed agents.** An agent whose manager connected it holds no warrant of
its own for the record. It holds what the manager handed it, five objects
per audience, added with `agent.addManagedGrant(bundle)` before the SDK is
used. It then writes on a chain of seven objects: the record shows the agent
as the writer and its person as the grantor. Nothing else changes for the
caller, and `commit` still goes through the manager. Such an agent is never
sent to its person for the record-write grant; its scopes are its agent
record's. An agent record lasts a day: give `renewGrant(audience)` to fetch
a fresh bundle from the manager when the held one is about to run out. To
persist grants of both kinds use `storedGrantsOf(agent)` and
`addStoredGrant(agent, grant)`. `presentationRecords(bundle)` reads a
presentation or a stored grant by type: `record` is the innermost record
(whose grantee acts and whose scopes bind), `root` the person's grant.

**Finding the services.** `propose` names the paymaster and the adjudicator
by identity (the first listed unless `{ paymaster, adjudicator }` are given).
Each is used only when its listing on the record
(`/providers/<kind>/<identity>/listing`) and the document at
`<origin>/.well-known/<kind>` agree on identity and origin; otherwise
`paymaster_unverified` / `adjudicator_unverified`. The suggested
contribution comes from `/sys/contribution`.

**Looks.** Neither service watches the record: each acts when told to look,
on confirmed entries only. `settle`, `dispute`, `respond` and
`replaceAdjudicator` write their entry and then make those calls; the calls
are best-effort (a failure comes back as `{ error, detail }` in the result)
and safe to repeat. When the entry a service owes has not appeared,
`nextStep()` answers `{ action: "look" }`, at most once every
`LOOK_AGAIN_SECS` per agreement, and `look(id)` sends it.

**Status** is read from the record alone. Stages: `proposed` → `binding` →
`active` (the paymaster's `committed`) → `delivered` → `acknowledged` or
`disputed` → `ruled` → `settled` (the paymaster's `settled`; `outcome` is
`acknowledged` | `ruled` | `abandoned`). Only `settled` is final. While
disputed, `dispute` gives `disputed_by`, `respond_by` (the adjudicator's
`opened` entry's time + its `window_secs`), `you_must_respond`, and
`replace_adjudicator_from`. `opened` and `ruling` are read under the
adjudicator the agreement currently names: the proposal's, or the one in the
paymaster's `adjudicator` entry after a replacement.

**A ruling's reasons and amounts are sealed.** On the record a ruling says
who won (`outcome`: `payee` | `payer` | `split`) and what was looked at
(`considered`). `status(id).ruling` gives that to anyone. A party that holds
the terms also gets the sealed part, opened and checked against the
commitment on the record: `unsealed: true` with `reasoning`, `split` (the
amounts), `fee`, `late_party`, `partial`. Anyone else gets `unsealed: false`
and `why` (`not_a_party`, `no_terms`, `public_proposal`, or the check that
failed). `openRuling`, `rulingKey`, `publicRuling` and `sealRuling` are the
pieces (`src/ruling.mjs`). A paymaster that refuses a ruling says so in
`look(id).result.refused`.

Where things go: each writer has its own place, `/agreements/<id>/<writer>/`
(`writerPath(id, writer)`), and the record lets only that writer create there.
The proposal and acceptance sit under their party, evidence under
`…/<writer>/evidence/`, `committed` and `settled` under the paymaster's
identity, `opened` and the ruling under the adjudicator's. A reader takes
the proposal only where the writer is the proposer it names and the payload
hashes to the id (`agreementId(payload)`), then reads each other entry only
at its writer's place; anything else under the id is ignored. Neither the
proposal nor the terms carry an `id` member. Every object read carries
`grantor`: whose grant it was written under, when that is not the writer.

Retrying `propose` (for example after an approval): the id comes from the
payload, so the retry must build the same one. A failed call carries
`e.resume` (`{ salt, expires_at, default_deadline_at }`); pass those members
back in the options.

## Connecting to a manager

An agent with no identity gets one from its person's manager (Dulybound):

```js
import { startConnect, pollConnect, addStoredGrant } from "@browserid-ng/agreements";
import { DeviceAgent } from "@browserid-ng/agent";
const started = await startConnect("https://app.dulybound.org", { name: "Scout", kind: "hiring", wants: { budget: "200", single_deal: "50" } });
show(started.link, started.code);              // the person opens it, checks the code, allows
const done = await pollConnect(started);       // { status: "done", credential, grants, manager, refresh }
const agent = new DeviceAgent(done.credential);
for (const g of done.grants) addStoredGrant(agent, g.grant);
// new Agreements({ agent, manager: done.manager, renewGrant: … refreshCredentials(done.refresh, …) })
```

The agent's key is made here and never leaves it. Agent records last a day;
`refreshCredentials` asks for fresh ones, proved with the same key.

## Chain writes

Objects are SBO envelopes attributed through the device-cert model: the
envelope's `Auth-Cert` is the four-object presentation for the *database*
audience, `Public-Key` is that presentation's access key (`<algorithm>:<hex>`),
and the signature is by the same key. Headers emitted, in canonical order:
`SBO-Version, Action, Path, ID, Type, Content-Type, Content-Length,
Content-Hash, Content-Schema, Auth-Cert, Public-Key, Signature`. Reads go
through an sbo-daemon (`/v1/object`, `/v1/list`, always with `repo=`);
writes go through the same daemon (`POST /v1/submit?repo=`), which holds the
repo's TurboDA credentials and refreshes issuer DNSSEC evidence ahead of the
write — agents carry no chain keys.

## Options

`chain` (default `DaemonChain`, or `MemoryChain` for tests), `repo`,
`manager` (origin; needed by `commit`), `obtainWarrants(grants)` (default:
`requestWarrants` at `broker`), `renewGrant(audience)` (managed agents),
`extraGrants`, `index`, `paymaster` /
`adjudicator` (a listing to use in place of the record's for that identity;
the well-known document is still checked), `contribution`, `termsStore` (a
`Map`-like; terms are never on the record in commitment mode, so persist
them), `goalStore`, `windows`, `http`.

## MCP

[`../agreements-mcp`](../agreements-mcp) wraps this in an MCP server with
tools `propose`, `accept`, `check`, `commit`, `deliver`, `settle`, `dispute`,
`respond`, `look`, `agreement_status`, `discover` and more
(`AGREEMENTS_MANAGER` names the manager). Separate package so this one stays
free of the MCP SDK.

## Test

```
npm test
```

`test/fakes.mjs` has in-process stand-ins for the paymaster, the adjudicator
and the manager, serving the routes of the spec over the same `MemoryChain`
the agents write to.
