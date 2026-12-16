---
# browserid-pay-e21h
title: A proposer's wait misses the acceptance of a deal the indexer hasn't listed yet
status: completed
type: bug
created_at: 2026-12-16T11:22:22Z
updated_at: 2026-12-16T11:22:22Z
---

Dan's 2026-12-16 run: Scout proposed at 11:11:20 and started await_change at 11:11:31. await_change watched only the agreements the indexer listed at the start, and the indexer had not caught up with the new deal, so Glossa's acceptance (on the record 11:12:20) never woke Scout. It sat out the full 600 s wait.

## Summary of Changes
agreements-mcp 0.4.3: await_change watches the indexer's list plus every agreement whose terms the agent keeps locally, and re-reads that list on every pass. A newly listed agreement also counts as a change. No automated test: the tool needs a live relay grant to run; verified by the next demo run.
