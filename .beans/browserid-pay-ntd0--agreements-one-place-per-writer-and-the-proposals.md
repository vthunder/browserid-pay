---
# browserid-pay-ntd0
title: 'Agreements: one place per writer, and the proposal''s hash as the id'
status: in-progress
type: feature
priority: normal
created_at: 2026-12-10T13:40:19Z
updated_at: 2026-12-11T21:50:52Z
---

Decided with Dan 2026-12-10 while walking the demo through Dulybound (browserid-ng docs/plans/2026-11-13-managed-agents-design-draft.md, bean browserid-ng-kw2g).

## Why

Today every entry of an agreement sits at `/agreements/<id>/` under a fixed id (`proposal`, `acceptance`, `lock`, `ruling`), the policy lets any attributed identity create there, and the first valid write to a slot is final. Readers ignore an entry whose author is not the party the proposal names, but a stranger who writes junk at `acceptance`, `lock` or `ruling` first blocks the right party from ever writing it. Inferred from the policy and the lock code; not yet reproduced.

## Change

- Each writer gets its own place: `/agreements/<id>/<identity>/` (no `by` segment). Proposal and the proposer's evidence under the proposer; acceptance and its evidence under the acceptor; `lock` under the custodian; `ruling` under the adjudicator.
- Policy: create on `/agreements/*/$user/**` in place of `/agreements/**`.
- `<id>` becomes the hash of the proposal, not a random name, so two different proposals cannot share an id.
- Readers (custodian, indexer, SDK, judge) look only under the identities the proposal names. Strangers can still write under their own name inside an agreement; that is accepted as noise.

## Todo

- [x] Reproduce the blocked-slot case in a test (not needed: Dan accepts the hole exists, 2026-12-10)
- [x] Check the sbo policy matcher accepts `*` and `$user` in one pattern
- [x] agreement-v1.md: paths, id derivation
- [x] SDK, custodian, indexer, judge: write and read the new paths
- [ ] Policy layer in crates/genesis, and the policy update on the live record

## Built 2026-12-11 (not released)

Paths per writer, id = agr_ + base64url(sha256(JCS(proposal))), proposal and terms without id, acceptance without proposal_hash. Policy grant /agreements/*/$user/** in both genesis literals; the contribution floor restriction moved to /agreements/*/*/. Workspace tests, 54 SDK tests and make demo-local pass. Left: the policy update on the live record (a release step), and deploy/GENESIS.md.
