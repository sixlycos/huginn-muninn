---
name: huginn
description: >-
  福金（Huginn）双鸦 2.0 认知路由与零配置执行核（cm v3.2）。用于单剧本精准执行、增量测试验证（cm check）、双视口界面视觉验收与改前改后对比（cm ui）、同仓开发服安全复用与秒退诊断（cm server）、并发批处理与 SEO 探测（cm batch / cm http）、去 AI 味初筛（cm unslop），并在验证全绿后向雾尼防伪金库签发 HMAC-SHA256 验证回执。
---

# 福金（Huginn · 认知路由与执行核）

## 1. 五大 `cm` 一行标准口令（90% 会话无需再读 `code-mode.md`）

```powershell
cm check [files...] [--typecheck] [--unslop] [--cwd dir]
cm ui /route [--before|--after] [--act 'fill:sel=val'] [--allow-http-errors] [--browser webkit]
cm server [/a,/b] [--seo] [--ui /a --after] [--check 'cmd']
cm batch --cmd 'label::cmd1' --cmd 'cmd2' [--seq] [--fail-fast] [--grep pat]
cm unslop <files...> [--mode auto|general|reading]   # stdin 管道传 -
```

- 诊断与自检：`cm http <url...> [--seo]`、`cm doctor [dir]`、`cm report [--days 7] [--precheck]`、`cm selftest`。
- **双鸦回执铁律**：修改代码后用 `cm check` / `cm ui --after` / `cm server --ui / --after` 跑绿，福金自动向 `~/.cache/muninn-receipts/` 签发 HMAC-SHA256 凭证；严禁盲猜子命令名（未知词直接 `exit 2`）。
- **Anti-Jobs**：福金绝不修改业务源码（改码必须走宿主原生写文件工具受雾尼追踪）；自启开发服退出必连根杀进程树；不预载多份剧本。

## 2. 八份微剧本单选路由（硬规则：按需最多只读 1 份）

| 任务意图 | 只读这 1 份剧本 |
| --- | --- |
| 需求模糊、指标未量化、先收敛范围 | `playbooks/tame.md` |
| 修 Bug、查报错、复现回归 | `playbooks/bug-fix.md` |
| 新功能开发、端到端交付 | `playbooks/feature.md` |
| 改支付/鉴权/路由/Schema 查影响面 | `playbooks/blast-radius.md` |
| 写/改文档、报告、落地页去 AI 腔 | `playbooks/unslop.md` |
| 同类问题第 2 次出现、纠偏升级护栏 | `playbooks/correct.md` |
| 零测试老仓库建最小冒烟验证闭环 | `playbooks/create-verify.md` |
| `cm` 报 `USAGE_ERROR` 或多步排障细节 | `playbooks/code-mode.md` |

## 3. 工具协同与子代理铁律

- **代码图谱**：仓库含 `.codegraph` 时优先调 `codegraph` 检索调用链与影响面。
- **重改造闸门**：涉及重架构、支付/权限或跨站大改前，停一步提醒负责人评估是否做独立盲审（日常可逆任务免审直出）。
- **视觉与浏览器**：常规双视口与对比用 `cm ui`（Safari/音视频/大发版前加 `--browser webkit`）；LCP/瀑布流深排障按需用零常驻独立调试 CLI，用完即停；严禁自动化访问 Google 后台/搜索。
- **派子代理**：委派独立子任务时，把本目录 `worker.md` 6 条铁律附进 prompt 头部。
