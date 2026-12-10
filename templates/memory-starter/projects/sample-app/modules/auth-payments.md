---
name: auth-payments
description: Red-light invariants for authentication and billing webhooks
metadata:
  type: project
  title: Auth & Payments Pitfall Card
  keywords: [auth, billing, stripe, webhook, idempotency]
  group: 模块
  module: src/billing
  modified: 2026-01-01
---

## 职责与边界
Handles checkout sessions, webhook signature verification, and entitlement state transitions.

## 红灯禁区（🚫 绝不重试）
- Never trust client-supplied prices or plan IDs without server-side catalog verification.
- Never process payment webhooks without verifying raw-body HMAC signatures and enforcing database-level idempotency keys.
- Never grant entitlements before the webhook event transaction commits.

## 必跑验证
- `cm check src/billing --typecheck`

## 关联上下游
- Downstream: subscription table, entitlement cache, customer portal routes.
