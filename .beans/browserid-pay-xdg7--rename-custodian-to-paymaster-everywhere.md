---
# browserid-pay-xdg7
title: Rename custodian to paymaster everywhere
status: in-progress
type: task
priority: normal
created_at: 2026-12-11T14:26:45Z
updated_at: 2026-12-11T23:41:46Z
---

Dan, 2026-12-11: custodian, money-holder and payment provider were being used for the same party. The term is **paymaster** (Dan leaned to it over cashier). What Dulybound's screens call it is not settled. The card network or processor behind it is the card processor. Nothing is on the live record yet, so the wire format changed without a compatibility path.

## Done (uncommitted)

- [x] Agreement format: proposal field `paymaster` and `fees.paymaster`
- [x] Current specs and docs (docs/specs, README, demo/README, deploy/GENESIS.md, crate READMEs)
- [x] SDK (agreements, agreements-mcp)
- [x] Crate `crates/paymaster`, image name, Makefile targets, workflows
- [x] Judge and indexer
- [x] Database column `paymaster_fee_minor`, with a rename of the old column at start-up
- [x] Start-up carry-over of `/data/custodian.db` (and its -wal/-shm) and `/data/custodian-credential.json` to the new names
- [x] History left alone: older beans, docs/plans and docs/design keep the old word
- [x] cargo test --workspace, SDK tests (48), `make demo-local`: all pass

## At release (needs Dan's go-ahead; push to main is the release here)

- [ ] Judge host config: `JUDGE_CUSTODIANS` is now `JUDGE_PAYMASTERS` (the default is still https://pay.dsp.fyi)
- [ ] Record policy: listings move from `/providers/custodians/$user/**` to `/providers/paymasters/$user/**`; the live record's policy needs that update before the paymaster can post its listing (deploy/GENESIS.md)
- [ ] The image is now ghcr.io/vthunder/browserid-pay/paymaster: a new package; check the host can pull it
- [ ] Indexer route is now `GET /v1/providers/paymasters`
- [ ] After deploy: confirm the service came up with its old database and identity (the carry-over ran)

## 2026-12-12: the paymaster's address is paymaster@dsp.fyi

Dan's decision from the design pass (the word escrow is not used on screens). PAY_HANDLE now defaults to paymaster and the docs, specs and tests use paymaster@. On the host this is a new identity: provision it, write its listing, and name it in new agreements; escrow@dsp.fyi stays the paymaster of agreements that already name it.
