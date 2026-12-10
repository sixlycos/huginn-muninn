# Playbook · Code Mode（`cm` v3.2 进阶排障手册）

仅在遇到 `USAGE_ERROR`、多步交互、自定义框架或排障时按需查阅。

## 命令速查与容错规则
- `cm check [files...] [--files f1,f2] [--cwd dir] [--typecheck] [--unslop] [--report-only]`
  - 无单测时自动按改动后缀降级为静态核验（`tsc --noEmit` / `py_compile` / `node --check` / `go vet` / `json.load`）并签发回执。
- `cm ui <route_or_url> [--before|--after] [--cwd dir] [--port N] [--act 'click:sel' --act 'fill:sel=val'] [--allow-http-errors] [--browser chromium|webkit]`
  - `--before` 恒返 `exit 0` 且 `verified: false`，只写 `%TEMP%/cm-ui-baseline-<sha1>/` 暂存区，绝不污染 Orca `chat-scratch`。
  - `--after` 仅在双视口（`390×844` + `1440×900`）零 console error、零未豁免 `>=400`、零横向溢出（`>2px`）时晋升 `<512KB` 并排对比 HTML 至 `ORCA_CHAT_SCRATCH_DIR` 并签发回执。
  - 选择器支持等号与属性引号（如 `--act 'fill:input[type="password"]=secret'`）。
- `cm server [routes] [--cwd dir] [--port N] [--cmd "..."] [--seo] [--ui /route --after] [--check "..."] [--no-reuse]`
  - 默认安全复用同仓已运行开发服（通过 `~/.cache/huginn-servers/` + macOS/Linux `lsof`/`ps` 或 Windows `netstat`/`CIM` 校验同仓且剔除 `9222/9223/9229/9230`）。
  - 就绪探针秒退：连续 2 次 `4xx` 报 `READY_ROUTE_404`/`4XX`，连续 3 次 `5xx` 报 `COMPILE_OR_RUNTIME_ERROR`。
- `cm batch --cmd 'label::cmd1' --cmd 'cmd2' [--seq] [--fail-fast] [--grep pat] [--cwd dir]`
  - `label::cmd` 仅识别无代码后缀的短标签，完整保留 `pytest a.py::test_b`、`cargo a::b`、`[::1]`。
  - `--fail-fast` 在首个命令失败 `<0.2s` 内通过进程组连根终止兄弟进程树（POSIX `killpg` / Windows `taskkill /F /T`）。
- `cm http <url1,url2> [--seo]`：支持 `?ids=1,2` 不误切；逐跳复查 301/302/307/308 重定向红线；`--seo` 检查 title/description/canonical/noindex/`X-Robots-Tag`。
- `cm unslop <files...> [--mode auto|general|reading]`：读 stdin 传 `-`。
- `cm doctor [dir]` / `cm report [--days 7] [--precheck] [--json]` / `cm selftest`。

## 仓库级 `.cm.json` 可选覆写
```json
{
  "framework": "nextjs",
  "dev_cmd": ["pnpm", "dev"],
  "port": 3000,
  "ready_path": "/",
  "test_cmd": ["pnpm", "test"]
}
```
