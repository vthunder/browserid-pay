---
# browserid-pay-tgrz
title: Seller agent asks before listing itself, so the directory stays empty
status: completed
type: bug
created_at: 2026-12-15T23:34:30Z
updated_at: 2026-12-15T23:34:30Z
---

In Dan's 2026-12-16 run Glossa got next_step set_listing after 'Watch for work…' but asked Dan whether to publish a listing and waited; nobody answered, so Scout's find_sellers returned nobody.

## Summary of Changes
agreements-mcp 0.4.1: the workflow guide and the set_listing step now say that being told to watch for work is the person's go-ahead to be listed: publish without asking, then tell them what was listed (they can change it on My listing).
