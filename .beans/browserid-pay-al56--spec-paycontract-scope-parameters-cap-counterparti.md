---
# browserid-pay-al56
title: 'Spec: pay/contract scope parameters (cap, counterparties, max_duration, min_reputation) move here from browserid-ng core §5'
status: todo
type: task
created_at: 2026-11-02T10:27:02Z
updated_at: 2026-11-02T10:27:02Z
---

Decided 2026-11-01 in the browserid-ng security audit (WS1 finding S7, bean browserid-ng-kgjr): browserid-ng core §5 now defines only the generic scope-parameter mechanism (object entries, scope-string identity, stricter-wins, enforcing-role column, relays pass entries verbatim, enforcers fail closed on their own class, unknown-family parameters refused by all) plus the one core parameter mode. The pay:/contract: family parameters were removed from core §5 and request-kinds/warrant.json (commit d221cb3 in browserid-ng) and must be specified here.

- [ ] Write the pay-parameters spec: per parameter a row with family, value shape, stricter-wins order, enforced by = audience (custodian); cap { amount decimal string, currency ISO 4217, window ISO-8601 rolling from iat }, counterparties (exact emails or *@domain, subset is stricter), max_duration (shorter), min_reputation { indexer https origin, score 0-100 } (higher at same indexer; different indexer incomparable).
- [ ] JSON schema for the entry shapes (the shape validation that warrant.json used to carry), referenced from browserid-ng request-kinds/warrant.json.
- [ ] State the custodian's checks per parameter at order time and that a wallet never enforces them (an agent's own wallet cannot bound the agent).
- [ ] Label-table entries for the consent card (per scope family, sourced by the wallet).
