---
# browserid-pay-ss93
title: 'Default adjudicator/paymaster: the first listing that checks out'
status: completed
type: bug
created_at: 2026-12-14T10:24:41Z
updated_at: 2026-12-14T10:24:41Z
---

First deal, 2026-12-14: Scout's propose failed with adjudicator_unverified. The default was the first listing on the record, danmills+judge2@sandmill.org, whose site judge.dsp.fyi now answers as judge3 (re-provisioned 2026-12-13). The stale listing stays on the record.

## Summary of Changes
- propose: with no adjudicator/paymaster named, use the first listed one whose well-known document agrees; one named by the caller must still agree or nothing is proposed.
- Test (fails on the old code with adjudicator_unverified).
- @browserid-ng/agreements 0.2.2.
