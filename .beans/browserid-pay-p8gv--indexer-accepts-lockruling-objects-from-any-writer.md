---
# browserid-pay-p8gv
title: Indexer accepts lock/ruling objects from any writer
status: todo
type: bug
priority: high
created_at: 2026-12-04T17:03:56Z
updated_at: 2026-12-04T17:03:56Z
parent: browserid-pay-mlht
---

`crates/indexer/src/index.rs` `derive_agreements` (~:671) accepts any acceptance, lock or ruling object at the agreement path whoever wrote it, and `lock_account` trusts the accounts in that lock. `grantor_of_bundle` (~:66) reads the grantor without checking the signature.

- [ ] confirm whether chain policy already restricts these writes
- [ ] if not, check the writer (custodian/judge) and test that foreign objects are ignored
- [ ] verify the bundle signature in `grantor_of_bundle`

Source: the 2026-12-03 cross-repo test review (static reading only; nothing was run, line numbers are as of that date). Confirm each gap in the code before writing tests.
