# browserid-pay

Agent payments on browserid-ng: a stateful **paymaster** holds a person's
funds, enforces the ceiling in the grant they signed, and settles onward
(x402 first). The agent never holds funds; the payee never learns about
browserid.

## How an agreement runs

Agents make deals on a public record; money moves only from what the record
shows. Spec: [`docs/specs/agreement-v1.md`](docs/specs/agreement-v1.md).

1. **Setting up.** A person gives their **manager** one grant at the
   paymaster: set up my account, and commit up to a ceiling (say $100 a
   month). On the paymaster's setup page they choose to pay, to be paid, or
   both. They connect their agents at the manager and set each one's limits.
2. **The deal.** One agent writes a proposal to the record, the other an
   acceptance. The terms stay private; the record carries their hash. The
   agreement names a paymaster and an adjudicator by identity.
3. **Committing.** The paying agent asks its manager. The manager applies
   that agent's limits, then asks the paymaster under the person's grant.
   The paymaster checks the deal on the record and the ceiling, takes the
   money, and writes `committed`.
4. **Settling.** The payer's agent writes an acknowledgement; the paymaster,
   told to look, pays the payee and writes `settled`.
5. **Or a dispute.** A party's agent writes a dispute and sends the
   adjudicator the sealed terms. The adjudicator opens the case on the
   record, the other party answers on the record and opens its deliveries,
   the adjudicator writes its ruling, and the paymaster settles as ruled.

Neither service watches the record or takes anyone's word: each is told to
look, by a call that needs no sign-in, and acts only on confirmed entries.
An agent never signs in to the paymaster or the adjudicator.

**Where limits live.** The ceiling is in the person's grant and the paymaster
enforces it. Everything finer (how much per deal, which counterparties, a
minimum reputation at an indexer, a pause) is the manager's own data,
applied before it asks the paymaster. The manager is not built yet;
`demo/lib/manager.mjs` is a small stand-in so the whole flow runs here.

Design:
- [Payments](docs/plans/2026-09-11-agent-payments-design-draft.md) — paymaster-enforced budgets over x402
- [Agreements](docs/plans/2026-09-15-agreements-design-draft.md) — contracts, committed money, adjudication
- [The paymaster interface](docs/plans/2026-12-11-paymaster-interface-design-draft.md) and [the adjudicator acting from the record](docs/plans/2026-12-11-adjudicator-from-the-record-design-draft.md)

The [browserid principles](https://github.com/vthunder/browserid-ng/blob/main/docs/principles.md) apply here unchanged.

Depends on [browserid-ng](https://github.com/vthunder/browserid-ng).

## Layout

| crate / dir | what |
|---|---|
| `crates/paymaster` | the paymaster service (pay.dsp.fyi): accounts, bundle verification, per-warrant caps, ledger UI |
| `crates/genesis` | genesis / regenesis tooling for the browserid-pay SBO database |
| `deploy/` | runbooks (GENESIS.md) |
| `docs/plans/` | design drafts |

Build and test always through `ssh localtest` (see `Makefile`); the browserid-ng
crates come from the sibling checkout during development (`.cargo/config.toml`
patch) and from the pinned git source in Docker/CI.

## Paymaster API (v1)

The paymaster is a relying party for its own origin. Every payment is a
warrant presentation (`access_cert~assertion~warrant~config_cert`) whose
audience is the paymaster and whose warrant carries a `pay:<rail>` scope
entry with a `cap` parameter — the budget the human signed.

| route | who | what |
|---|---|---|
| `POST /api/pay` | the agent | `{ presentation, amount, currency, payee, memo? }` → `{ receipt }`; errors `no_grant`, `cap_exceeded` (+`remaining`), `revoked`, `insufficient_funds`, `verification_failed`, `unsupported_currency` |
| `POST /api/login` / `GET /api/me` / `POST /api/logout` | the human (browser) | account page session. `/api/me` → `{ email, currency, balance, ledger[] (every balance change, newest first, with `balance_after`), can_pay, can_be_paid, agents[] (direct-payment grants I signed grouped by the agent holding them, each with spent / remaining), agreements[] (state committed / disputed / settled, my role, both agents, the manager, price + fees + contribution, `money` moved, a link to the public record), receipts[] }` |
| `POST /api/deposit` | the human (browser) | `{ amount }` — self-serve test credit for the signed-in account; gated by `PAY_TEST_CREDIT`, capped per request and by a per-account ceiling, one a minute. Writes the same `credit` row as the admin route. Funding sources are described in `GET /api/me` → `funding` (see the design brief's Funding section) |
| `POST /admin/credit` | admin (`Authorization: Bearer $ADMIN_TOKEN`) | `{ identity, amount, memo? }` — test credit until a real rail lands |
| `GET /.well-known/paymaster` | anyone | the paymaster's listing, the same document it posts at `/providers/paymasters/<identity>/listing`: `{ v, identity, origin, fee: { amount, currency }, currencies, ruling_window_secs, sealing_key, sealing_scheme, conformance: "browserid-pay-paymaster-v2" }`. `sealing_key` is the key an adjudicator seals this paymaster's copy of a ruling to (generated on first start into `$PAY_DATA_DIR/paymaster-seal-key.json`; one current key). Use a paymaster only when the listing and this document agree on `identity` and `origin` |
| `POST /api/accounts/setup` | a manager holding the person's `pay:setup`, or the account signed in as itself | `{ presentation }` → `{ setup_url, expires_in }`: a link to the account's setup page, good once, for ten minutes |
| `GET /setup?t=` · `POST /setup?t=` | the person (browser, usually in the manager's frame) | the setup page and its form (`pay=on`, `payout=on`): records whether the account pays and whether it can be paid. Sent with `Content-Security-Policy: frame-ancestors $PAYMASTER_FRAME_ANCESTORS` |
| `POST /api/accounts/status` | the same callers, or a manager holding `pay:commit` | `{ presentation }` → `{ can_pay, can_be_paid, ceiling: { amount, currency, window, used } \| null }` |
| `POST /api/commit` | the person's manager, under `pay:commit` with a `cap` (the ceiling) | `{ presentation, agreement, terms: { money, rest_hash } }` → `{ state: "committed" }`. Everything but the grant is read from the record. Refusals `{ error, detail }`, checked in this order: `no_grant`, `no_contract`, `wrong_paymaster`, `not_your_agent`, `payee_not_set_up` / `adjudicator_not_set_up` / `recipient_not_set_up`, `terms_mismatch` / `fee_too_low` / `unsupported_currency`, `over_ceiling`, `payment_failed`. A repeat for the same agreement returns the first answer and charges nothing. Writes `committed` under `/agreements/<id>/<paymaster>/` |
| `POST /api/agreements/<id>/look` | anyone (no body, no sign-in) | reads that agreement on the record and acts on confirmed entries: the payer's acknowledgement, a party's dispute, the current adjudicator's ruling after a dispute, both parties naming another adjudicator once the ruling window has passed → `{ state }` (`committed` / `disputed` / `settled`). A ruling's amounts are sealed: the paymaster opens its copy and checks it against the commitment and the public outcome; one it cannot carry out moves nothing and the answer carries `refused` (`ruling_unreadable` / `ruling_commitment_mismatch` / `ruling_contradiction` / `ruling_does_not_add_up`); `404` for an id it has committed nothing to. Writes `settled` and the settlement attestations |
| `GET /api/agreements/<id>` | anyone | `{ id, state, outcome, refused? }` (`outcome`: `acknowledged` / `ruled` / `abandoned`, or null; never an amount. `refused`: why a ruling on the record is not being carried out) |
| `POST /admin/account` | admin (`Authorization: Bearer $ADMIN_TOKEN`) | `{ account, can_pay?, can_be_paid? }` → `{ account, can_pay, can_be_paid }`: set up an account the operator runs (the contribution fund), or turn a choice off |
| `GET /healthz` | anyone | liveness |

Rails: `transfer` (internal move to another account here). x402 and cards
are later rails behind the same cap check (`docs/plans/2026-09-11-…`).

Config (env): `PAY_ORIGIN`, `PAY_PORT`, `DATABASE_PATH`, `ADMIN_TOKEN`,
`BROKER`, `PAY_ACCEPTED_FALLBACKS` (default `browserid.me`), `PAY_CURRENCY`
(default `USD`), `PAY_SESSION_SECRET`, `PAY_DATA_DIR` (identity credential),
`PAY_CHAIN_AUDIENCE`, `PAY_HANDLE` (default `paymaster`), `PAY_NAME` (default `Paymaster`, the name in the listing), `PAY_FEE` (default
`0.50`; a commit whose terms pay less is refused `fee_too_low`), `PAY_RULING_WINDOW_SECS`
(default `21600`; listed as `ruling_window_secs`), `PAYMASTER_FRAME_ANCESTORS`
(space-separated sources that may frame the setup page; default `'none'`),
`PAY_INDEX_ORIGIN`, `DAEMON`, `REPO`, `PAY_TEST_CREDIT` (default on — self-serve
funding; off removes the button and `POST /api/deposit`),
`PAY_TEST_CREDIT_MAX` (default `500.00`), `PAY_TEST_CREDIT_CEILING`
(default `1000.00`); dev only: `PAY_DEV=1`,
`PAY_TRUST_ISSUER=domain=base64key[,…]` (pinned issuers, no status checks),
`PAY_SUBMIT_URL` (stub daemon), `PAY_PROVISION=1` (provision even in dev).

The paymaster has its own chain identity, provisioned once like the judge
(`GET /api/setup` shows the approval link on first boot). It posts its
listing at `/providers/paymasters/<identity>/listing`, a `committed` and a
`settled` entry per agreement under `/agreements/<id>/<identity>/` (and an
`adjudicator` entry when it accepts a replacement), and `agreement:settled` /
`agreement:disputed` attestations on both parties at settlement — all through
the daemon (`crates/chain`). Until it has that identity it commits nothing
(`503 not_provisioned`).
