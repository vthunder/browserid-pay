---
# browserid-pay-gchs
title: 'browserid-pay: sibling-checkout cargo patch rewrites Cargo.lock locally; .gitignore lists a tracked lockfile'
status: todo
type: task
tags:
    - browserid-pay
created_at: 2026-11-08T12:36:10Z
updated_at: 2026-11-08T12:36:10Z
---

Found by the rc-pay agent 2026-11-07. Local builds against a sibling browserid-ng checkout dirty Cargo.lock; and .gitignore names a lockfile that is tracked. Both are confusing, neither affects CI.
