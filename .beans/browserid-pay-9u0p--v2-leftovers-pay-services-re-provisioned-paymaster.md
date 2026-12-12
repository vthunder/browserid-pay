---
# browserid-pay-9u0p
title: 'v2 leftovers: pay services re-provisioned, paymasters grant on 506, daemon to sbo main'
status: completed
type: bug
created_at: 2026-12-12T23:12:01Z
updated_at: 2026-12-12T23:12:01Z
---

Found 2026-12-12 investigating what was not migrated for v2 (Dan asked).

- [x] Paymaster and judge held Dec 7 credentials refused as revoked / unattributed: set aside on the host (*.pre-v2-revoked.json), re-provisioned with Dan's approval (danmills+paymaster@, danmills+judge3@)
- [x] 506's root policy had /providers/custodians/ but no /providers/paymasters/ grant: added with mingo add-policy-layer (Dan's go-ahead); paymaster listing now on the record
- [x] Production daemon lacked /v1/head (record clock), grantors, managed agents: mingo pins bumped, staged, promoted
- [x] Docs: demo/README status, GENESIS note

## Summary of Changes

See the checklist. Not done: an end-to-end deal on production (needs two people's approvals).
