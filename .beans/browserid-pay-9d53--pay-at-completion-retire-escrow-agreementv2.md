---
# browserid-pay-9d53
title: 'Pay at completion: retire escrow (agreement.v2)'
status: completed
type: epic
priority: normal
created_at: 2026-12-15T14:53:05Z
updated_at: 2026-12-16T23:20:23Z
---

Design: https://claude.ai/artifact/HTHDaaFLQ9SqGvk2emkqqa. Spec: docs/specs/agreement-v2.md. Branch pay-at-completion in browserid-pay, dulybound-app, browserid-ng. Release order needs Dan's go-ahead (retires escrow on live agreements, changes agent tools).

## Summary of Changes

Escrow is retired: the buyer pays when the work is done (agreement.v2). Built and released 2026-12-15: paymaster (approve, charge at completion, debts, pay:charge/read/fund), judge and indexer for v2, SDK and agreements-mcp (approve, request_changes, accept_delivery). Follow-ups 2026-12-15..16 made the demo run on its own: directory search (find_sellers), waits that never need a loop, sellers that list themselves at a set rate (agreements 0.3.2, agreements-mcp 0.4.5).

On production, Dan ran the plain deal and a deal with changes asked, both paid. A dispute and acceptance by silence are still to run: browserid-pay-yr3y. The real-money drafts (xv0q, sawj) moved to the Real money epic, browserid-pay-bsuq.
