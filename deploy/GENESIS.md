# browserid-pay genesis record — v1 (2026-09-15)

> **SUPERSEDED IN DIRECTION (2026-09-18).** browserid-pay no longer has a chain
> of its own. App **530 is being abandoned** and agreements move onto **app 506,
> alongside mingo** (`browserid-pay-4v59`). Everything below documents the v1
> standalone chain and stays accurate *as a record of what was built and why* —
> the policy section in particular is the reference for what must now be applied
> **on top of mingo**. Start with **"Layering on mingo"** below.

> **Protocol v2 (2026-12).** Keys are typed (`mldsa44:`), evidence is
> `dnssec.v2`, and a genesis pins `/sys/trust/dnssec-bar` and
> `/sys/trust/attester` (`dsp-genesis build --attester-key …`). The record
> below is the v1 chain as it was written, Ed25519 key and all.

The browserid-pay SBO database: agreements, provider listings, attestations
(design: `docs/plans/2026-09-15-agreements-design-draft.md`, "The chain").
Tooling: `crates/genesis` (`dsp-genesis`), Makefile `genesis-*` targets. Modelled
on mingo's `deploy/GENESIS.md`; read that one for the war stories.

---

## Layering on mingo

browserid-pay is now a **layer on mingo's chain**, not a chain. There is no
browserid-pay genesis any more: there is a set of grants, restrictions and
objects that must exist on top of whatever mingo last genesised.

**The dependency runs both ways, and that is the whole point of this section.**
mingo's `deploy/GENESIS.md` carries a matching warning, because a mingo
regenesis silently destroys this layer — the grants below are not in
`mingo-app/src/genesis.rs` and will not be reborn with the new chain.

### What mingo must provide (do not let a regenesis drop these)

| | why browserid-pay needs it |
|---|---|
| `owner: *` on `/u/$owner/**` | attestations live at `/u/<issuer>/attestations/<subject>/`. Note `$owner` is the **`Owner` header**, not the path — an absent Owner leaves the pattern unsubstituted and **fails closed**. `ChainIdentity::sign_write` sets it on every write |
| `/sys/names/*` create + owner-update | identity name claims |
| the DNSSEC self-auth fragment | keeps issuer evidence fresh on our own writes |
| `browserid.me` as trust broker | attribution for `@sandmill.org` / `@dsp.fyi` identities |
| admin `govern` on `/**` (sys key) | without it none of the below can be installed |

### What browserid-pay adds, by governed update from the sys key

No regenesis is needed for any of it — the sys key holds `govern` on `/**`.

**Grants**
```
*   post     /providers/paymasters/$user/**
*   post     /providers/adjudicators/$user/**
*   create   /agreements/*/$user/**
```

**Restrictions**
```
/providers/**      require schema provider.v1, max_size 16384
/agreements/**     require max_size 65536
/agreements/*/*/   id=proposal  require fields:
    /contribution/fn          eq   "max"
    /contribution/amount      min  MIN_CONTRIBUTION_AMOUNT
    /contribution/percentage  min  MIN_CONTRIBUTION_PERCENTAGE
```

**Objects**
- `/sys/contribution` (what agents should offer + the floor actually enforced)
- the paymaster and adjudicator provider listings (each service writes its own
  at startup; shapes under **Provider listings** below)

The exact shapes are in `crates/genesis/src/main.rs` (`pay_policy_layer`, which
`dsp-genesis policy-layer` prints) — see **Policy** below for what each one is
for.

### Who can perform it — read this first

**Chain-level changes need the SHARED CHAIN's admin key**, which lives at
`~/secure-backup/mingo-sys.key`. The file name and its `sys@mingo.place`
identity are historical: since 506 became a shared base chain it is
infrastructure, not mingo's application key. `dsp-sys.key` holds no `govern`
there, so a policy write signed by it is refused — safe, but opaque.

Practically, two keys with different jobs:

| key | what it signs |
|---|---|
| `mingo-sys.key` (chain admin) | the root policy, and anything under `/sys/**` |
| `dsp-sys.key` | nothing on 506 today. It remains browserid-pay's own identity and signed 530 |

Everything else — agreements, provider listings, attestations — is written by
the **service identities** under warrants, not by either sys key.

**`/sys/contribution` needs the admin key.** It is browserid-pay's config living
in the chain's `/sys/` namespace, and nothing grants an application write access
there. Deliberately left as-is (Dan, 2026-09-18): it is read by path and no
reader checks the creator, so the only cost is the key you sign with.

```
dsp-genesis contribution-update --repo sbo+raw://avail:turing:506/ \
    --key-file ~/secure-backup/mingo-sys.key
```

**`/sys/**` belongs to the chain, not to an application.** Who may write what:

| object | whose config | who can write it |
|---|---|---|
| `/sys/policies/root` | the chain's | admin key only |
| `/sys/names/*` | anyone's | `*` create, owner update |
| `/sys/dnssec/**` | self-authorizing | `*`, guarded by the proof predicate |
| `/sys/checkpoints/**` | the chain's | the checkpointer key only |
| `/sys/contribution` | **ours** | admin key only |

**Later, not now:** the clean separation is three repos — base chain, mingo,
browserid-pay — so the chain's own concerns stop living inside an application.

### Keep this out of the shared repo

mingo is a **public** repository and browserid-pay is private. Its `GENESIS.md`
deliberately says only that other repositories keep objects on the chain and
that their runbooks must be consulted before a regenesis — it does not name
them or describe what they do. **Everything specific lives here.**

`mingo add-policy-layer` is written generically for the same reason: it merges
"an application's" grants and knows nothing about agreements, escrow or
reputation.

If a regenesis is ever run, the trail back to this file is: the databases the
daemon follows (`mingo/deploy/sbo-daemon/entrypoint.sh`, which names this repo
and app 530 — a pre-existing exposure from 2026-09-15) and `roles.admin` on the
live root policy.

And the update is a **merge, not a replace**. `/sys/policies/root` on 506 is
mingo's policy; writing browserid-pay's over it would remove mingo's community
governance, its checkpointer grant and `/u/$owner/**`. `dsp-genesis
policy-update` does exactly that wholesale replace — correct when browserid-pay
owned 530, wrong here — so **it now refuses any repo that is not 530**.

Use instead:

```
dsp-genesis policy-layer        # prints just browserid-pay's grants + restrictions
```

Merge that fragment into 506's root policy and re-sign the whole thing with
mingo's sys key.

### Strings that must move together (a regenesis hazard)

If a regenesis ever changes the repo URI — a new app id, or a different URI
form — these must all change with it:

| | |
|---|---|
| `chain::DEFAULT_REPO` (`crates/chain/src/lib.rs`) | the one definition every service defaults to |
| `DEFAULTS.repo` (`sdk/agreements`) | the SDK's copy of the same string |
| the daemon's `repos.json` entry | `mingo/deploy/sbo-daemon/entrypoint.sh` |

The repo string **is the audience of every grant to write to the record**: an
agent's, the paymaster's, the adjudicator's. Changing it invalidates those
grants, and a write under a grant for the old string is refused as "no
matching grant", not as "wrong ledger". Each agent's person re-approves its
record-write grant after a repoint, and each service is re-approved once (see
"Redeploying after a repoint").

Grants to commit money are not affected: their audience is the paymaster's
origin, not the repo.

### Order, and the one that bites

1. **Verify the daemon first.** The contribution floor needs the `sbo-pu34`
   object-id and payload-field conditions. **A daemon without them ignores both
   fields silently**: the policy installs, looks right, and enforces nothing.
   Check the deployed rev before publishing it, not after.
2. Install grants and restrictions.
3. Post `/sys/contribution` and the provider listings.
4. Repoint the paymaster, judge, indexer and SDK/MCP config at the repo.
5. Make payable at the paymaster everyone a commit pays besides the payee:
   the adjudicator sets itself up at startup for each origin in
   `JUDGE_PAYMASTERS`; the contribution recipient is set by the operator
   (`POST /admin/account`). A commit is refused while either is missing.
6. Reindex from genesis.
7. Re-run `demo/run-local.mjs` end to end — it is the only thing that exercises
   the whole path.

### Editing mingo's `deploy/sbo-daemon/` restarts the daemon — for BOTH chains

mingo's `Deploy sbo-daemon` workflow triggers on any change under
`deploy/sbo-daemon/`, **including comment-only edits**. The redeploy restarts
the node, which then re-processes from its stored head — and because the sync
loop starts from the MINIMUM head across the repos it follows, a lag on one
database replays blocks for all of them.

While it catches up, `/v1/state-root` keeps reporting the pre-restart head and
**newly submitted writes are accepted into the mempool but never confirm** — on
mingo as well as here. It is self-healing, but a backfill of ~12k blocks takes
over an hour.

Observed 2026-09-18: a comment scrub of `config.toml` and `entrypoint.sh`
restarted the daemon mid-cutover and stalled confirmation on every database it
then followed (530 was still one of them; it has since been retired). If
you only mean to change comments, batch it with work that genuinely needs a
daemon deploy, or expect the outage.

### 2026-12-13: the paymasters grant on 506

The v2 genesis (2026-12-07) re-created 506's root policy with the
pre-rename grant `post /providers/custodians/$user/**` and none for
`/providers/paymasters/$user/**`, so every paymaster listing was refused
("Policy: No matching grant") and agents could not find a paymaster. Added
with `mingo add-policy-layer` (append-only, signed by the v2 sys key;
`HOME=~/secure-backup/v2-keyring`), through an SSH tunnel to the daemon
container because the tool's HTTP client cannot negotiate the hobby host's
post-quantum TLS. The custodians grant is still there, unused. On any future
genesis of 506, check this layer against `policy-fragment`.

### 2026-12-15: one place per writer under /agreements/ on 506

506 still carried the 530-era wide grant `create /agreements/**` and the
proposal floor at `/agreements/*/`, not this layer's `create
/agreements/*/$user/**` and floor at `/agreements/*/*/`. So any writer could
create in another party's place, and take a first-write-wins slot such as a
paymaster's `paid` or a judge's `ruling` (found by a probe, bean
browserid-pay-megy). Appending the narrow grant cannot fix that: grants add
up, so the wide one has to go. `mingo add-policy-layer` now takes a `retire`
list (exact JSON) for exactly this; the layer applied was

```
{ "grants": [ <create /agreements/*/$user/**> ],
  "restrictions": [ <proposal floor at /agreements/*/*/> ],
  "retire": { "grants": [ <create /agreements/**> ],
              "restrictions": [ <proposal floor at /agreements/*/> ] } }
```

signed by the v2 sys key (`--sys-key-file ~/secure-backup/mingo-sys-v2.key`,
`HOME=~/secure-backup/v2-keyring`), with `--daemon` pointed at a local HTTP
relay to da.sandmill.org instead of an SSH tunnel. Squat probe refused ("No
matching grant"); a write in the writer's own place accepted. The probe
objects were removed with `mingo delete-object`.

### Redeploying after a repoint — one consent each

Changing the repo changes the **warrant audience**, and a stored credential for
the old ledger still LOADS. Before this was handled, a redeployed service came
up healthy and then failed every write, because an audience miss reads as "no
matching grant" rather than "wrong ledger" — a silent outage on a service that
holds money.

Both services now compare the loaded credential's warranted audiences against
`chain_audience` and re-provision when it does not hold
(`Identity::has_audience`). So the repoint costs **one consent approval per
service**, at the URL each prints on startup and exposes at `/api/setup`. That
cannot be automated; it is the point of the consent card.

Provider listings need no step: `ensure_listing` runs at startup and the
`/providers/<kind>/$user/**` grants are in place.

### What does NOT carry over

**Reputation resets.** Every attestation and scorecard is gone. Accepted
deliberately (Dan, 2026-09-18) — it is test data — but say it out loud, because
reputation is the part of this project that is shipped and credible.

---

**v1 canonical identity:** `avail:turing:530:3885219:sha256:6e36ddae51fcf93557d6be930cda3849ededbdf226241af08f6f7f07e7e86d51`

| Field | Value |
|---|---|
| Chain | `avail:turing` (Avail turing testnet) |
| App ID | `530` |
| **Genesis block (B)** | **3885219** |
| **Genesis hash** | `sha256:6e36ddae51fcf93557d6be930cda3849ededbdf226241af08f6f7f07e7e86d51` |
| Mode | **A** — self-signed `sys`, no domain object (see below) |
| Pinned broker | `browserid.me` (fallback attribution for every identity here) |
| sys pubkey | `ed25519:3464f4e59cfb240f246618094a41c42ec0dbd4ea73f5cf645999c7938fcc62e4` |
| TurboDA submission | `39020467-6852-427c-bd75-905d60269b01` (tx `0x2c6e8b85…`, extrinsic 3, block hash `0x77c97124…`) |
| Genesis wire | `genesis.wire` (6805 bytes, 5 messages, committed alongside this file) |
| Daemon | `da.sandmill.org` (the mingo-deployed `sbo-daemon`, following 506 **and** 530) |

## DNS record (`_sbo.dsp.fyi`) — for Dan to set at Namecheap

```
_sbo.dsp.fyi.  IN  TXT  "v=sbo1 repo=sbo+raw://avail:turing:530@3885219/ genesis=sha256:6e36ddae51fcf93557d6be930cda3849ededbdf226241af08f6f7f07e7e86d51 node=https://da.sandmill.org"
```

`@3885219` is the genesis anchor; `genesis=` the identity hash; `node=` the
`/v1/*` read RPC. Discovery only — never a trust root (Authorization spec: a
warrant audience is always the `sbo+raw://` form).

## What the genesis contains (in block order)

The first two messages are the Mode A genesis itself, in the order the
Genesis Specification fixes; the daemon refuses any other. The rest are
ordinary writes by sys under the root policy, so each names `Owner: sys`.

1. `/sys/names/sys` — self-signed `identity.v1` (Mode A).
2. `/sys/policies/root` — `policy.v2`.
3. `/sys/trust/brokers` — the fallback broker, the on-chain attribution anchor.
4. `/sys/trust/dnssec-bar` — the DNSSEC algorithm bar.
5. `/sys/trust/attester` — the attester keys, when `--attester-key` is given.
6. `/sys/contribution` — `contribution.v1`: the suggested contribution and
   the minimum the root policy enforces.

No `/sys/dnssec/<broker>` is seeded: the daemon posts it ahead of the first
write that needs it.

The daemon needs a name of its own to post that evidence (every write names
an owner). On this self-signed ledger names are first-come: a daemon with a
`[node] key_file` claims `node-<key id>` the first time it refreshes evidence.
The root policy's grant for that is `create` on `/sys/names/` (the container;
`/sys/names/*` matches nothing).

Rehearse a genesis on a local chain before submitting it to Avail (sbo
`docs/local-chain.md`). That is how the previous order (policy last, no
owner on `/sys/contribution`) was found to be refused.

### Why Mode A (no `/sys/domains/dsp.fyi`)

A `domain.v1` does two things: certify T1 names (`*@<repo-domain>`, issued by
a browserid primary the repo runs) and self-certify a repository root of trust
(Identity spec §Domain Objects, Genesis spec §Modes). dsp.fyi runs no primary —
`paymaster@dsp.fyi`, `judge@dsp.fyi`, `fund@dsp.fyi`, and every human and agent
here are T0 emails attributed via the pinned broker — so a domain object would
certify nothing. If dsp.fyi ever publishes a `_browserid` record (hosted primary
at browserid.me, one DNSSEC TXT), that is a **regenesis** to Mode B, not an
update.

### Policy

```
roles:  admin = { key: <sys pubkey> }          // the KEY, never a name
grants:
  *       create            /sys/names/          // first-come name claims
  owner   update, delete    /sys/names/
  *       post, delete      /$user/**            // standalone chain only. On 506 this is the
                                                 // chain's `owner: * on /u/$owner/**`, and
                                                 // attestations sit at
                                                 //   /u/<issuer>/attestations/<subject>/<type>
  *       post              /providers/paymasters/$user/**   // exactly its own listing:
  *       post              /providers/adjudicators/$user/** //   /providers/<kind>/<identity>/listing
  *       create            /agreements/*/$user/**           // its own place in any agreement
  *       create, update    /sys/dnssec/**       // self-authorizing (shared sbo fragment)
  admin   post, transfer, delete, govern   /**   // governance
restrictions:
  /providers/**      schema provider.v1, max_size 16 KiB
  /agreements/**     max_size 64 KiB
  /agreements/*/*/   id `proposal`: contribution floor (see below)
  /sys/dnssec/**     the shared fragment's schema + proof requirement
```

Grant patterns match an object's **path**, never its id, which is why every
identity the policy must tell apart is a path segment.

#### Agreements: one place per writer

An agreement's id is the hash of its proposal: `agr_` + base64url (no padding)
of the SHA-256 of the proposal payload's canonical JSON (keys sorted, no
whitespace). The proposal carries no `id`. Every writer has its own place
inside the agreement, `/agreements/<id>/<identity>/`, and the grant lets an
identity create there and nowhere else under `/agreements/`.

| entry | path | id | payload |
|---|---|---|---|
| proposal | `/agreements/<id>/<proposer>/` | `proposal` | below |
| acceptance | `/agreements/<id>/<acceptor>/` | `acceptance` | `{ v, id }` |
| evidence | `/agreements/<id>/<party>/evidence/` | `ev_…` | `{ v, id, kind, by, … }` |
| committed | `/agreements/<id>/<paymaster>/` | `committed` | `{ v, id }` |
| settled | `/agreements/<id>/<paymaster>/` | `settled` | `{ v, id, outcome }`: `acknowledged`, `ruled` or `abandoned` |
| adjudicator | `/agreements/<id>/<paymaster>/` | `adjudicator` | `{ v, id, from, to, at }`: a replacement the paymaster accepted |
| opened | `/agreements/<id>/<adjudicator>/` | `opened` | `{ v, id, window_secs }` |
| ruling | `/agreements/<id>/<adjudicator>/` | `ruling` | outcome, split, fee, reasoning, `considered` |

```json
{ "v": 1, "mode": "commitment", "commitment": "sha256:…",
  "parties": { "proposer": "a+agent@x", "acceptor": "b+agent@y" },
  "roles": { "payer": "a+agent@x", "payee": "b+agent@y" },
  "adjudicator": "judge@dsp.fyi", "paymaster": "paymaster@dsp.fyi",
  "contribution": { "recipient": "fund@dsp.fyi", "fn": "max", "amount": "0.01", "percentage": 0.5 },
  "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
  "expires_at": 1900000000 }
```

The paymaster and the adjudicator are named by record identity, so a reader
knows from the proposal alone whose place each entry must sit in.

**What the policy enforces and what readers enforce.** The policy guarantees
that whatever sits in `/agreements/<id>/<identity>/` was written by that
identity, once: nothing under an agreement can be updated. It cannot read the
proposal, so it does not know which identities belong to an agreement, or
that `<id>` is the proposal's hash. Readers (the paymaster, the adjudicator,
the indexer, the SDK) do that part: they recompute the id from the proposal,
take the four identities from it, and read each entry only at its writer's own
place. An entry counts only when its payload's `id` is the agreement's and,
for evidence, its `by` is the writer. Anything else under the agreement is
valid paper nobody honours.

#### Provider listings

`/providers/paymasters/<identity>/`, id `listing`:

```json
{ "v": 1, "identity": "paymaster@dsp.fyi", "origin": "https://pay.dsp.fyi",
  "fee": { "amount": "0.50", "currency": "USD" }, "currencies": ["USD"],
  "ruling_window_secs": 21600, "conformance": "browserid-pay-paymaster-v3",
  "holds": { "secs": 604800 }, "card_fee": { "fixed": "0.00", "bps": 0 },
  "deal_limit": { "base": "100.00" }, "test_credit": true }
```

`/providers/adjudicators/<identity>/`, id `listing`:

```json
{ "v": 1, "identity": "judge@dsp.fyi", "origin": "https://judge.dsp.fyi",
  "price": { "amount": "5.00", "currency": "USD" }, "sealing_key": "…",
  "response_window_secs": 3600, "conformance": "browserid-pay-adjudicator-v2" }
```

The policy checks only the schema (`provider.v1`), the size, and that the
writer is the identity in the path. Each service serves the same document at
`<origin>/.well-known/paymaster` / `<origin>/.well-known/adjudicator`; a
client uses a service only when the two agree on `identity` and `origin`.

#### The contribution floor

Every proposal must contribute at least `max(1 cent, 1bp)` to the ecosystem
recipient. Deliberately tiny: it exists so that contributing *nothing* is not
expressible, not to price the ecosystem. The **suggested** contribution, in
`/sys/contribution`, is 0.5%.

```json
{"on": "/agreements/*/*/", "id": "proposal", "require": {"fields": [
  {"pointer": "/contribution/fn", "eq": "max"},
  {"pointer": "/contribution/amount", "min": 0.01},
  {"pointer": "/contribution/percentage", "min": 0.01}
]}}
```

Three things make this work, each load-bearing:

- **`id: proposal`.** `/agreements/*/*/` is every writer's place, and other
  entries sit there too (`acceptance`, `committed`, `settled`, `opened`,
  `ruling`). Without the id the requirement would apply to all of them, and
  every acceptance would be rejected for carrying no contribution. Evidence is
  one level deeper and is not matched.
- **Pinning `fn`.** Contribution is a *formula* on chain —
  `{recipient, fn, amount, percentage}`. Without `fn == "max"` a proposer picks
  `min` and pays the smaller operand.
- **Flooring both operands.** Conservative for a floor on `max()` — stricter
  than strictly necessary, and sound. The chain cannot do better: the exact
  arithmetic needs the *price*, which is sealed in commitment mode. **The
  paymaster does that arithmetic at commit**, from the money part of the terms
  it is given, so enforcement is two-layered.

**Requires daemon support.** Object-id matching and payload-field conditions
arrived in sbo `1eb6d21` (bean `sbo-pu34`). A daemon older than that **ignores
both fields** and silently does not enforce this. Upgrade every validator
*before* publishing the policy — mixed versions would disagree about which
writes are valid. The daemon's rev is `SBO_REV` in mingo
`deploy/sbo-daemon/Dockerfile`.

On a chain browserid-pay owns, publish a policy change with `make
policy-update` (`--dry-run` first); on the shared chain, merge `dsp-genesis
policy-layer` as described under "Layering on mingo". Republish
`/sys/contribution` separately with `dsp-genesis contribution-update` — the two
objects are independent, and changing the floor without the suggestion leaves
them inconsistent.

**A published policy is not an enforced policy until the daemon has synced to
it.** A policy write goes through the daemon's queue (a batch to TurboDA,
finalized a minute or two later), and the daemon validates against its *own
confirmed state* plus the mempool. Between leaving the mempool and being
replayed from the chain, the new policy is in neither, so the OLD one governs.
After a redeploy the daemon replays from its last checkpoint and can be
thousands of blocks behind — watch `Processed block N` in
`dokku logs sbo-daemon` and wait for it to pass the block the write landed in.

Verify enforcement with `dsp-genesis policy-probe`. It writes at the signing
identity's own place, `/agreements/<id>/<identity>/`, under the id its payload
hashes to:

| run | expects |
|---|---|
| `policy-probe` | a proposal that breaches the floor is refused |
| `policy-probe --expect-accept --amount 0.01 --percentage 0.01` | a compliant proposal writes (leaves a junk proposal) |
| `policy-probe --squat` | a compliant proposal under someone else's place is refused |

Read the reason on a refusal: the first run also "passes" when the identity
cannot write at its own place at all, which the second run tells apart. A
refused write never lands, so a passing first or third run leaves nothing
behind — but a probe run against a lagging daemon reports a false failure
*and* leaves a junk proposal on chain.

## Key backup (DO NOT LOSE)

- sys key → `~/secure-backup/dsp-sys.key` (`{"secret_key":"<hex seed>"}`, mode
  600; `dsp-genesis keygen` refuses to overwrite). Copy it to the password
  manager / an offline medium the same day. The sys key is the only governance
  authority (`govern` on `/**`); losing it means a regenesis, exactly what
  happened to mingo v1.
- No domain key, no checkpointer key (this database does not publish
  checkpoints; the daemon's checkpointer is mingo's, keyed to 506).

## Daemon: one node, two databases

`da.sandmill.org` is the daemon mingo deploys (`mingo/deploy/sbo-daemon/`).
The daemon syncs every app id in its `repos.json`, so it indexes 530 next to
506 with **no second instance**. The durable change is in mingo's
`deploy/sbo-daemon/entrypoint.sh` (commit `864229a`, on mingo's main but **not
pushed** at the time of writing): on container start it appends the 530 entry to
`/data/repos.json` if absent (idempotent, keyed on repo id `ec2dbcf61eea9945`).
Pushing that commit triggers mingo's `deploy-daemon` workflow; after the
release the node backfills 530 from B and logs `Genesis verified` (or
`GENESIS VERIFICATION FAILED`). Then `make genesis-verify`.

Reads for 530 pass `repo=sbo+raw://avail:turing:530/` to every `/v1/*` call
(the daemon defaults to "the sole repo", which will no longer be sole).

**Writes** for 530 do **not** go through the daemon: its `[turbo_da]` block is
single-app (506). Every 530 writer — paymaster, adjudicator, SDK, this tool —
submits to TurboDA directly with the app-scoped key (`.env` →
`AVAIL_TURBODA_KEY`). Bean `browserid-pay-lyir` tracks making the daemon per-repo.

Known wart to watch: `sync.rs` takes "the first repo" as representative for the
pre-state root of a block. State DBs are per repo, but the checkpointer /
prover paths were written for one database; if mingo's checkpoints or
snapshots misbehave after 530 is added, that is where to look.

## DNSSEC evidence upkeep

Nothing to run. The daemon posts `/sys/dnssec/<issuer>` itself, ahead of any
write whose attribution needs it (`/v1/submit`).

## Reproduce / regenesis

> **This recipe builds the standalone v1 chain on app 530, which is being
> abandoned.** Kept because it documents how the pieces fit and how the daemon
> is told to follow a repo. For the current world, "regenesis" means *mingo*
> regenesises and this layer is re-applied — see **"Layering on mingo"** at the
> top, and `mingo/deploy/GENESIS.md`.


```sh
# 0. secrets + key
set -a; . ./.env; set +a                 # AVAIL_NETWORK=turing AVAIL_APP_ID=530 AVAIL_TURBODA_KEY=…
make build-genesis
~/.cache/cargo-target/debug/dsp-genesis keygen      # once; refuses to overwrite

# 1. build (ATTESTER_KEY=<typed key> pins the attester)
make genesis-build                        # → genesis.wire + genesis hash

# 2. submit, then poll until "Finalized" (≈30–60 s)
make genesis-submit                       # → submission_id
make genesis-status ID=<submission_id>    # → data.block_number = B

# 3. record identity, DNS record, daemon entry
make genesis-identity BLOCK=<B>

# 4. make the daemon follow it: paste the printed repos.json entry into mingo
#    deploy/sbo-daemon/entrypoint.sh (DSP_ENTRY + DSP_REPO_ID), commit, push →
#    deploy-daemon runs. For a REGENESIS also drop the old 530 state on the
#    host first: the entrypoint's grep is keyed on the repo id, which does not
#    change across regenesis, so bump first_block/head/expected_genesis in the
#    entry AND `rm -rf /data/.sbo/repos/avail_turing_530 /data/repos/dsp` +
#    remove the old entry from /data/repos.json (dokku enter sbo-daemon web).
# 5. update this file (table + DNS record) and ask Dan to update _sbo.dsp.fyi.
# 6. every consumer that pins the genesis (paymaster, SDK discovery) gets the new
#    canonical identity; the old chain stays on app 530 below B and is invisible.
```

The old (pre-regenesis) chain is never deleted — Avail is append-only — it is
simply below the new anchor. A regenesis with a *new* sys key: move
`~/secure-backup/dsp-sys.key` aside first (`keygen` refuses to overwrite).

## History

- **v1 2026-09-15 @3885219** (`6e36ddae…`) — first genesis. Mode A, broker
  browserid.me, contribution suggestion 1% to fund@dsp.fyi.
- **policy update 2026-09-16** — contribution floor `max(1 cent, 1bp)` on
  `/agreements/*/` id `proposal`; suggestion 1% → 0.5%. Governed update, no
  regenesis. Needed the daemon on sbo ≥ `1eb6d21`.
