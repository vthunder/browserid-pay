---
# browserid-pay-megy
title: Ledger 506 lets a writer create in another party's place under /agreements/
status: completed
type: bug
priority: high
created_at: 2026-12-15T20:28:08Z
updated_at: 2026-12-15T21:56:16Z
---

Found 2026-12-15 by a probe after the daemon fix (sbo 13dac18): a write by dan+scout2@users.dulybound.org to /agreements/agr_repro/nobody@example.com/probe was ACCEPTED on sbo+raw://avail:turing:506/ (pending hash 0785346ab720ccac…). The 530 genesis policy refused this (dsp-genesis policy-probe --squat); 506 (mingo's ledger, where agreements now live) has no such rule.

Readers filter by creator (chain::agreement::read_entry), so nothing can be forged, but slots are first-write-wins: anyone who knows an agreement id could take e.g. /agreements/<id>/<paymaster>/paid or /<judge>/ruling first and block the real entry.

- [x] Add the agreements place rule (writer may create only under /agreements/<id>/<self>/) to 506's policy (owned by sys@mingo.place; mingo repo)
- [x] Re-run the squat probe: it must be refused
- [x] Delete the probe object agr_repro/nobody@example.com/probe (owner dan+scout2)

## Summary of Changes

Applied 2026-12-15 with `mingo add-policy-layer` (new `retire` list, mingo e480e0e): retired `create /agreements/**` and the proposal floor at `/agreements/*/`; added `create /agreements/*/$user/**` and the floor at `/agreements/*/*/`. Policy confirmed at block 4279534. Squat probe (probe2) refused with "Policy: No matching grant"; a write in Scout's own place (probe3) accepted. Both junk objects (probe, probe3) deleted with `mingo delete-object`. Runbook: deploy/GENESIS.md, "2026-12-15".
