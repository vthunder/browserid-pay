---
# browserid-pay-m0zt
title: Deadlines as record times, not block heights; make a blockchain optional under the record
status: draft
type: feature
created_at: 2026-12-11T21:08:40Z
updated_at: 2026-12-11T21:08:40Z
---

Dan 2026-12-11: stop using block numbers for deadlines everywhere and use timestamps, so the record can be self-hosted with no blockchain under it.

## Findings (2026-12-11)

- sbo already has the time needed: each block's inclusion time (BlockData.timestamp in sbo-rpc, from Avail's timestamp inherent; the local chain gives the end of the slot). The daemon uses it to judge certificates and warrants at the time of writing. It is not stored per entry (state db keeps received_at_block only) and the HTTP API does not return it.
- browserid-pay is the only user of block-height deadlines. browserid-ng and mingo have none. Fields: deadline_block, latest_deadline_block, expires_block, respond_by_block, response_due_block, since_block, plus locked_block and friends as recorded positions; helpers windowBlocks, blocks_to_secs, NOMINAL_BLOCK_SECS.
- A payload time is still the writer's claim. The time that counts is the one the record assigns to an entry when it is included.

## Shape

- [ ] sbo: keep each entry's inclusion time, return it with every entry, and return the record's current time (the newest final entry time it has processed)
- [ ] sbo spec: say what a record must give its readers (an order, a time per entry, a current time, finality) without naming blocks
- [ ] browserid-pay: deadlines become unix seconds under new names; late means the entry's record time is after the deadline; a window has passed when the record's current time is after it (never the service's own clock)
- [ ] remove the block-to-seconds margins (warrant expiry and max_duration compare directly)
- [ ] separate, later: a record with no chain under it in production (an operator-signed log); the local chain mode is for development only
