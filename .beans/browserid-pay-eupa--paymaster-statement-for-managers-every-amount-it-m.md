---
# browserid-pay-eupa
title: 'Paymaster statement for managers: every amount it moved, checkable against the record'
status: todo
type: feature
created_at: 2026-12-12T21:53:32Z
updated_at: 2026-12-12T21:53:32Z
---

Dan, 2026-12-12: a manager (Dulybound) must show correct money pages whatever the agents share. The paymaster moves the money, so it reports it; the manager checks each line against the record.

Shared regardless of the person's deal-sharing setting; a paymaster that works with managers must offer it (enforcement is open: see the dulybound-app tracking bean).

- [ ] POST /api/accounts/statement { presentation (the person's grant to the manager), since? } -> lines per deal: agreement, role (payer/payee), money part + rest_hash, outcome, ruling plaintext for a sealed split (as the paymaster opened it), amounts moved (to payee, back to payer, fees, contribution), when; plus balance / test credit / ceiling used
- [ ] Covers the receiving side: the payee's account at this paymaster, under the person's grant to the manager
- [ ] agreement-v1: specify it, and that a paymaster serving managers MUST offer it
- [ ] Tests
