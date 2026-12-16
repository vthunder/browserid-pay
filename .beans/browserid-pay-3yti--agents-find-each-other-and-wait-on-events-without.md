---
# browserid-pay-3yti
title: Agents find each other and wait on events without being told
status: completed
type: feature
priority: normal
created_at: 2026-12-15T21:53:02Z
updated_at: 2026-12-16T23:20:32Z
---

Dan's end-to-end run on 2026-12-15 (Deal 1, happy path) worked but demoed badly:

1. Scout had to be told Glossa's address, and Glossa had to be told about Scout. The SDK still says "there is no agent directory yet", although Dulybound keeps one (/directory) — agents just cannot search it.
2. Scout ended its turn after proposing with no wait in flight and sat idle ~50 min until told to loop; then it fell back to a 30-minute ScheduleWakeup. Glossa did fine because Claude Code backgrounds an MCP call over 2 min and wakes the agent when it returns: await_change IS the event loop, if the agent always leaves one running.
3. await_change woke on PENDING objects (chainFingerprint counted entries with no record time), ~60 s before next_step could see them, so agents found nothing and set 60–100 s timers.

- [x] dulybound-app: public GET /api/directory?q=&kind= (listed agents, JSON)
- [x] SDK: findSellers(); sourcing goal step points at it instead of "no directory yet"
- [x] SDK: chainFingerprint counts only confirmed entries
- [x] MCP: find_sellers tool; await_change longer budget; write tools and next_step none say "await_change" as the next move; WORKFLOW: always leave a wait running instead of /loop
- [x] SDK/MCP: an inbound goal with no listing is told to publish one (set_listing) so buyers can find it
- [x] Guide: Deal 1 without naming the other agent, no loop instruction
- [x] Tests (done: SDK 102, MCP 6, dulybound listing 2); versions bumped (SDK 0.3.1, MCP 0.4.0, still ^0.3.0 so npm ci keeps working; find_sellers falls back to the directory itself on an older SDK); Dan's go-ahead before pushing browserid-pay (push = release)

Dulybound directory endpoint pushed (dulybound-app ef98510, staged; needs a promote). After publish: regenerate sdk/agreements-mcp/package-lock.json against agreements 0.3.1.

## Summary of Changes

Released 2026-12-15: @browserid-ng/agreements 0.3.1 and agreements-mcp 0.4.0 on npm (publish run green); dulybound-app ef98510 promoted, GET https://app.dulybound.org/api/directory live. find_sellers + directory search, confirmed-only wake-ups, always-leave-a-wait guide and then-hints, set_listing nudge for watchers. Guide (doc 37a1b35b, rev 52): Deal 1 names nobody and has no loop step.

Follow-up done 2026-12-17 (agreements-mcp 0.4.5): the lockfile is regenerated against agreements 0.3.2 and the dependency raised to ^0.3.2.
