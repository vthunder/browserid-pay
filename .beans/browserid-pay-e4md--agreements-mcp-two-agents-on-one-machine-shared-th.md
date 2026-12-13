---
# browserid-pay-e4md
title: 'agreements-mcp: two agents on one machine shared the pending connect'
status: completed
type: bug
created_at: 2026-12-13T23:46:48Z
updated_at: 2026-12-13T23:46:48Z
---

Found by Dan running the first-deal guide (2026-12-14): Scout and Glossa, each with its own AGREEMENTS_IDENTITY, both kept their pending connect in ~/.browserid-agreements/connect-pending.json. Scout's session finished Glossa's approved request and saved dan2+glossa@users.dulybound.org to ~/.dulybound/scout.json. Terms, goals and the relay/forum cursors were shared the same way.

## Summary of Changes
- An identity other than the default one gets its own state folder (~/.browserid-agreements/agents/<file name>-<hash of path>/terms, cursors beside it) unless AGREEMENTS_TERMS_DIR is set. The default identity keeps ~/.browserid-agreements.
- The pending connect file is named after the identity and records the identity path; a connect started for another identity file is never finished, even in a shared folder.
- test/connect.test.mjs: two agents connect at once, only Glossa is allowed (default folders and a shared AGREEMENTS_TERMS_DIR). Fails on 0.2.0, passes now.
- Lockfile committed (against the published SDK); CI and release-check run the MCP tests offline.
- agreements-mcp 0.2.1.
