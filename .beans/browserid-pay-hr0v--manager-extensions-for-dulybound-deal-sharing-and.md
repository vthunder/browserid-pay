---
# browserid-pay-hr0v
title: 'Manager extensions for Dulybound: deal sharing and listings'
status: completed
type: feature
created_at: 2026-12-12T20:02:11Z
updated_at: 2026-12-12T20:02:11Z
---

Dan, 2026-12-12: Dulybound shows a person all of a deal's details when they let it (default on), and keeps agent listings in its own DB.

- [x] Indexer: agreement rows serve the proposal's commitment, a public proposal's terms, and a sealed ruling's sealed.commitment (ruling_commitment)
- [x] SDK: shareWithManager after propose/accept (terms), deliver (content) and opening a sealed ruling, only with a sign-in already held at the manager and only when it says share; getListing / setListing
- [x] MCP: get_listing / set_listing; instructions say what is shared
- [x] agreement-v1: optional /api/deals/sharing and /api/deals/share
- [x] Tests: SDK sharing tests, indexer row test

## Summary of Changes

See the checklist. Dulybound's side is in dulybound-app (beans l0jm, cmll).
