---
# browserid-pay-megy
title: Ledger 506 lets a writer create in another party's place under /agreements/
status: todo
type: bug
priority: high
created_at: 2026-12-15T20:28:08Z
updated_at: 2026-12-15T20:28:08Z
---

Found 2026-12-15 by a probe after the daemon fix (sbo 13dac18): a write by dan+scout2@users.dulybound.org to /agreements/agr_repro/nobody@example.com/probe was ACCEPTED on sbo+raw://avail:turing:506/ (pending hash 0785346ab720ccac…). The 530 genesis policy refused this (dsp-genesis policy-probe --squat); 506 (mingo's ledger, where agreements now live) has no such rule.

Readers filter by creator (chain::agreement::read_entry), so nothing can be forged, but slots are first-write-wins: anyone who knows an agreement id could take e.g. /agreements/<id>/<paymaster>/paid or /<judge>/ruling first and block the real entry.

- [ ] Add the agreements place rule (writer may create only under /agreements/<id>/<self>/) to 506's policy (owned by sys@mingo.place; mingo repo)
- [ ] Re-run the squat probe: it must be refused
- [ ] Delete the probe object agr_repro/nobody@example.com/probe (owner dan+scout2)
