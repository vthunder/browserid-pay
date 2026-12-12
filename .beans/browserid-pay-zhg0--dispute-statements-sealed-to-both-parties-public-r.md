---
# browserid-pay-zhg0
title: Dispute statements sealed to both parties; public rulings in the clear; sharing asked once per deal
status: completed
type: feature
created_at: 2026-12-12T20:49:37Z
updated_at: 2026-12-12T20:49:37Z
---

Dan, 2026-12-12: the other party must always see the claim being made; the manager sees it when shared; public deals need no sealed ruling; asking the share setting before every send is excessive.

- [x] Notes on private agreements written as note_sealed (parties' key, {note, salt}); clear on public ones
- [x] SDK status opens them (dispute.claim / dispute.answer, evidence[].note) and shares them with the manager
- [x] Judge opens sealed notes for the model (dispute, response, every evidence object)
- [x] Public agreements: judge writes the ruling in the clear (v:1, no salt); indexer serves it whole
- [x] Indexer: evidence rows carry note_commitment, and note on public agreements
- [x] SDK asks /api/deals/sharing once per deal
- [x] agreement-v1 updated; tests (SDK, chain::note, judge, demo)

## Summary of Changes

See the checklist. Legacy clear notes on private agreements stay on the record as written and are not served by the indexer.
