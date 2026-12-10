# Sample SaaS App

<!-- auto:cards -->
<!-- /auto:cards -->

## 简报

### 现状
- Starter sample project demonstrating Muninn one-pager budget (`<=200` lines), flat cards, and module pitfall cards.

### 未了事项
等负责人定或亲手做：
- Decide whether annual billing launches with 20% or 25% discount 〔pricing-strategy〕
等开工：
- Add Stripe webhook idempotency regression test
等数据或到期复看：

### 名词表
- **Module Pitfall Card**: `modules/<mod>.md` bound to a source directory prefix; auto-delivered on file read (L1) and enforced via `blind_edit_guard` on un-read writes (L2).
