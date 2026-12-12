# judge — the browserid-pay adjudicator

An AI judge with its own browserid identity (bean `browserid-pay-6rcb`).

Nobody signs in to it, and it carries no ruling to anybody. What it acts on
is either an entry on the record or private material whose hash is on the
record. It does not watch the record: it is told which agreement to look at,
then reads that agreement itself. Only entries that have landed (confirmed,
with the record's time) count.

## Endpoints

| route | what |
|---|---|
| `GET /.well-known/adjudicator` | the listing document, the same one it keeps on the record: `{ v, identity, origin, price: { amount, currency }, sealing_key, sealing_scheme, response_window_secs, conformance: "browserid-pay-adjudicator-v2" }`. `503 not_provisioned` before it has an identity. |
| `POST /api/material` | `{ agreement, sealed }` → `200 { matched: [...], state }`. `sealed` is `sealed-mlkem768-v1` to the listing's key; the plaintext is JSON, `{ "terms": <terms> }` or `{ "content": <string or JSON> }`. Terms match when they hash to the proposal's commitment (`matched: ["terms"]`); a content matches every landed `delivery` or `handoff` entry of either party whose `commitment` is its hash (`matched: [<evidence ids>]`; a string is hashed as it is, JSON in canonical form). What matches is kept; anything else is `422 { error: "no_match" }`. Other refusals are `{ error, detail }`: `400 bad_request`, `404 no_agreement`, `403 wrong_adjudicator`, `502 record_unavailable`; a body over 1 MiB is `413`. It then looks at the agreement, which may open the case. It does not start a ruling: that is left to `/api/look` and the timer, so a party opening several contents is not ruled on after the first. |
| `POST /api/look` | `{ agreement }` → `200 { state }`. Looks at the agreement (below). A ruling that has come due is made in the background; the answer does not wait for it. |
| `GET /api/setup` | provisioning status: identity, warranted audiences, or the pending approval URL / code / fingerprint |
| `GET /`, `GET /healthz` | service page, liveness |

`state` is `none`, `waiting` (it holds the terms and cannot open yet), `open`
or `ruled`. Neither call needs a sign-in and both are safe to repeat.

## Looking at an agreement

It is the adjudicator for an agreement when the agreement currently names
it: the identity in the paymaster's `adjudicator` entry
(`/agreements/<id>/<paymaster>/`, member `to`) when the paymaster has
replaced the original, else the proposal's `adjudicator`.

**It opens the case** when the proposal and the acceptance have landed, one
of the two parties has a landed `dispute` entry, the `committed` entry of
the paymaster the proposal names has landed, and it holds terms that hash to
the proposal's commitment (a public proposal carries its own). It writes
`opened` `{ v, id, window_secs }` at `/agreements/<id>/<judge>/`. The
response window runs from that entry's own time on the record.

**It rules** when its `opened` entry has landed and either the other
party's `response` entry has landed or the record's time is past
`opened.time + window_secs`. A timer (15 s) looks again at its own open
cases; it reads nothing else.

1. Claude (`JUDGE_MODEL`, default `claude-fable-5-1`, effort high,
   server-side refusal fallbacks) gets the terms, the proposal, both
   parties' evidence in the record's order (only entries that name the
   agreement and their own writer), the dispute and response notes, and
   under `opened` every content it was sent that hashes to the commitment
   on a delivery or handoff. A commitment nobody opened is not there and
   counts as not delivered. `llm::validate` rejects anything
   off-vocabulary or a split that does not sum to the price.
2. The ruling is posted to `/agreements/<id>/<judge>/` (ID `ruling`,
   `agreement.ruling.v1`, `v: 2`). In the clear: `outcome` and
   `considered: { through: <record time read through>, opened: [<hashes>] }`.
   Sealed (`sealed-mlkem768-v1`), with the hash of the plaintext beside
   them: the validated ruling (reasons, amounts, fee, findings) and a salt,
   once to the `sealing_key` in the paymaster's listing and once to a key
   derived from the terms' salt, which both parties hold. A public proposal
   gets no parties' copy. No sealing key in the paymaster's listing, no
   ruling: the case is tried again later.
3. `agreement:ruled` attestations are posted on both parties under
   `/u/<judge>/attestations/<party>/agreement:ruled`: the public outcome,
   whether the disputed party answered and opened what it committed to,
   and nothing from the sealed part.
4. Once the ruling has landed it tells the paymaster to look:
   `POST <origin>/api/agreements/<id>/look`, no body, no sign-in. The origin
   comes from the paymaster's own listing on the record
   (`/providers/paymasters/<identity>/listing`), found by the identity in
   the proposal. The timer retries until the paymaster answers.

A ruling that fails (the model, validation, the write) stays on the case and
is tried again after a wait that doubles from a minute to an hour.

## Being paid

The paymaster pays the adjudicator's fee into the adjudicator's own account
and refuses to commit money to an agreement whose adjudicator has none. At
startup, and again from the timer for any that failed, the judge goes to
each origin in `JUDGE_PAYMASTERS`: it signs in as itself,
`POST /api/accounts/setup { presentation }`, and posts the returned
`setup_url` with the form field `payout=on`.

## What it keeps

`cases.db`: one row per agreement it holds something for (state, the terms,
what it has posted, the ruling entry as posted (sealed), any error) and the contents it was sent with
their hashes and the evidence ids they matched. Nothing in it is authority;
the record decides.

## Identity and provisioning (one-time, needs a human)

On first boot with no `judge-credential.json` in `JUDGE_DATA_DIR`, the judge
starts a **merged provisioning request** at `BROKER` (browserid.me) as a
**delegated agent**: `grantee: "*"` (the approver mints/names the judge's
own identity; requested handle `judge`), no grantor pin (the approver picks
which of their identities delegates — grantor = approver, grantee = judge).
It is not an as-you grant and not `grantor: self` (the broker refuses that
pair as contradictory). One approval covers the identity and the bundled
warrants —

- audience `sbo+raw://avail:turing:506/` with scopes `action:post`,
  `path:/agreements/**`, `path:/providers/adjudicators/**`,
  `path:/u/*/attestations/**` (chain writes), and
- one warrant per paymaster origin in `JUDGE_PAYMASTERS` with scope
  `login`, which it uses to sign in there (see "Being paid").

The approval URL, user code, and key fingerprint are logged and served at
`GET /api/setup`. Open the URL signed in as the identity rulings should be
delegate from. The judge's identity string is whatever the approval names
(e.g. `judge@browserid.me`-style handle or a subaddress of the approver); it
is recorded in `judge-credential.json`, shown at `GET /api/setup` and `/`,
and is the path segment of the provider listing `/providers/adjudicators/<identity>/listing` —
proposals must name exactly that string as `adjudicator`. The pickup is persisted (mode 600) and the service provisions the
provider listing `/providers/adjudicators/<identity>/listing` on the chain.

Chain writes are signed with the ephemeral **access key** the IdP certifies
and carry the four-object presentation as `Auth-Cert` (the daemon's
device-attribution path; same as mingo's `sign_as_logged_in_user`). There is
no separate long-lived SBO signing key. The **sealing key** (ML-KEM-768; scheme `sealed-mlkem768-v1`, see the spec) is generated on first boot into `judge-seal-key.json` and published in
the listing.

Adding a paymaster later means a new provisioning (delete the credential
file and re-approve) until a warrant-request flow is added here.

The paymaster takes a service as "signed in as itself" only when the
warrant's grantor and grantee are the same identity. A warrant from this
provisioning names the approver as grantor, so against a paymaster that
holds to that rule the setup call is refused until the judge holds a
warrant it issued to itself for that origin.

## Config

`JUDGE_ORIGIN`, `JUDGE_PORT`, `JUDGE_DATA_DIR`, `BROKER`, `JUDGE_HANDLE`,
`JUDGE_CHAIN_AUDIENCE`, `SBO_DAEMON`, `JUDGE_PAYMASTERS` (comma list of
paymaster origins it is paid at), `JUDGE_RESPONSE_WINDOW_SECS` (default
3600; 60 in dev), `JUDGE_PRICE`, `JUDGE_CURRENCY`, `JUDGE_MODEL`,
`ANTHROPIC_API_KEY`. Chain writes go through the daemon (`SBO_DAEMON`,
`POST /v1/submit?repo=`), which holds the repo's TurboDA credentials and
refreshes issuer DNSSEC evidence ahead of the write — the judge carries no
chain key. Dev only: `JUDGE_DEV=1`, `JUDGE_SUBMIT_URL` (a stub daemon's
submit route), `JUDGE_FAKE_RULING` (a canned ruling instead of the model).
It verifies nobody's presentation, so `JUDGE_ACCEPTED_FALLBACKS` and
`JUDGE_TRUST_ISSUER` are no longer read.

Identity, provisioning, envelope assembly and daemon access are shared with
the paymaster in `crates/chain`.

## Deploy

`ghcr.io/vthunder/browserid-pay/judge` via `.github/workflows/deploy-judge.yml`;
declared in sandmill-infra `apps/hobby/judge.conf` + `secrets/judge.env.age`;
`make release-judge` releases HEAD's image by hand (mini-ops key).
