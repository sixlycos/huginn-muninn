# Hook 协议事实核实记录（阶段 0 · F1–F7）

> 本文保留核实当时的路径与版本。v4 的协议实现在 [muninn-protocol](../crates/muninn-protocol/src/lib.rs)，回放样本在 [muninn-cli/tests/fixtures](../crates/muninn-cli/tests/fixtures)。实际接入请看 [IDE 指南](./ADE_SETUP.md)。

> 核实日期：2026-12-11  
> 核实方法：全部采用各家一手官方文档 Markdown（`.md`）、上游开源仓库 Rust 源码与集成测试、本地内置官方协议文档，以及 Wayback Machine 原版官方 Markdown 存档；**未修改本机任何 `~/.claude`、`~/.codex`、`~/.gemini`、`~/.cursor` 配置**。  
> 关联计划：Muninn v3.1.1 → v4.0 执行计划（阶段 0 事实核实）

---

## 总览表（F1–F7）

| # | 待核实项 | 结论 | 影响任务 | 核心事实摘要 | 一手来源 |
|---|---|---|---|---|---|
| **F1** | Claude Code 对 `hookSpecificOutput.hookEventName` 不一致是否丢弃/报错；`SessionStart` 是否支持 `additionalContext` | **确认** | 1.3 | `SessionStart` 支持 `hookSpecificOutput.additionalContext`（也支持纯文本 stdout）。`hookSpecificOutput` 必须带与当前事件一致的 `hookEventName`（仅 `PreSkillShellCommand` 明确例外可复用 `PreToolUse`）；未通过 schema 校验时 exit 0 会变成 non-blocking error 且字段不生效。Codex `SessionStart` 同样在 JSON Schema 中将 `hookEventName` 锁定为 `"SessionStart"`。 | [Claude Code Hooks Reference](https://code.claude.com/docs/en/hooks.md)（`### JSON output` / `#### Exit code 0` / `### SessionStart`）；[`openai/codex` `schema.rs:421-436`](https://github.com/openai/codex/blob/main/codex-rs/hooks/src/schema.rs) |
| **F2** | Claude Code `PreToolUse` 是否支持 `additionalContext`（非 deny 场景） | **确认** | 3.4 | 支持。`PreToolUse` 的 `hookSpecificOutput.additionalContext` 会随工具结果一起注入模型上下文，可与 `permissionDecision: "allow"` 并用或单独返回。Codex `PreToolUse` 同样支持。 | [Claude Code Hooks Reference](https://code.claude.com/docs/en/hooks.md)（`#### Add context for Claude` / `#### PreToolUse decision control`）；[Codex Hooks Reference](https://developers.openai.com/codex/hooks.md)（`### PreToolUse`） |
| **F3** | Codex `apply_patch` `tool_input` 结构与多文件格式；Codex 是否有 `SessionStart` / `PostToolUseFailure` | **部分否认**（`apply_patch` & `SessionStart` **确认**；`PostToolUseFailure` **否认**） | 1.4、3.3 | `apply_patch` 的 `tool_name` 恒为 `"apply_patch"`，`tool_input` 恒为 `{"command": "<patch_text>"}`。多文件补丁头为 `*** Update File: `（可后接 `*** Move to: `）、`*** Add File: `、`*** Delete File: `。Codex **有** `SessionStart`，但**没有**独立的 `PostToolUseFailure` 事件（Bash 非零退出仍走 `PostToolUse`，但见 F7：`tool_response` 不含 `exit_code`）。 | [Codex Hooks Reference](https://developers.openai.com/codex/hooks.md)；[`apply_patch.rs:373-421,542-545`](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/handlers/apply_patch.rs)；[`apply-patch/src/parser.rs:7-45`](https://github.com/openai/codex/blob/main/codex-rs/apply-patch/src/parser.rs)；[`hooks_intercepted_patch_tests.rs:302-360`](https://github.com/openai/codex/blob/main/codex-rs/core/tests/suite/hooks_intercepted_patch_tests.rs) |
| **F4** | 各家 payload 会话 ID 字段名 | **确认** | 1.1、3.x | Claude Code：`session_id`；Codex：`session_id`；Antigravity：`conversationId`（camelCase）；Cursor：`conversation_id`（`sessionStart`/`sessionEnd` 亦带同值 `session_id`）；Windsurf（Legacy Cascade）：`trajectory_id`（Devin Desktop/CLI 新格式为 `session_id`）。 | 见下文各家官方 schema 引用 |
| **F5** | Cursor `hooks.json` 全部事件及字段；`sessionStart.additional_context`、`stop.followup_message`、`afterFileEdit`、`beforeReadFile` | **确认**（且能力超预期） | 4.1 | 共 21 个事件（18 Agent + 2 Tab + 1 App）。`sessionStart.additional_context`（fire-and-forget）、`stop.followup_message`（默认 `loop_limit=5`）、`afterFileEdit`（含 `file_path` + `edits[{old_string,new_string}]`）、`beforeReadFile`（含 `file_path` + `content` + `attachments`）**全部存在**。**超预期**：现已新增 `preToolUse`（支持 `Write\|Shell\|Read` 改前 `deny` + `agent_message`）、`postToolUse`（支持 `additional_context`）和 `postToolUseFailure`。 | [Cursor Hooks Reference](https://cursor.com/docs/hooks.md)（重定向至 `https://docs.grok.com/build/agents-window/hooks.md`，配置仍为 `~/.cursor/hooks.json` / `.cursor/hooks.json`） |
| **F6** | Windsurf `hooks.json` 用户级路径、事件全集、`pre_write_code` exit 2 回显渠道、有无 stdout 注入能力 | **部分否认**（路径/事件/exit 2 **确认**；stdout 注入 **否认**） | 4.2、4.3 | 原 Windsurf IDE 用户级路径为 `~/.codeium/windsurf/hooks.json`（JetBrains 为 `~/.codeium/hooks.json`，支持 Windows `"powershell"` 字段），共 12 个事件（无 `session_start`）。`pre_write_code` 退出码 `2` 拦截时通过 **`stderr`** 回显给模型。**无任何 stdout JSON/文本上下文注入能力**（stdout 仅在 `show_output: true` 时展示给人类 UI）。另注：`docs.windsurf.com/windsurf/cascade/hooks` 现已重定向至 Cognition Devin Desktop/CLI（新格式 `.devin/hooks.v1.json`，兼容 `~/.claude/settings.json`）。 | [Windsurf Cascade Hooks 原版官方 `.md`（Wayback 2026-05-16）](https://web.archive.org/web/20260516140338/https://docs.windsurf.com/windsurf/cascade/hooks.md)；[Devin Local Customizations](https://docs.devin.ai/desktop/devin-local/customizations.md)；[Devin CLI Hooks](https://docs.devin.ai/cli/extensibility/hooks/overview.md) |
| **F7** | 命令执行结果事件：Claude `PostToolUse`(Bash)、Cursor `afterShellExecution`、Windsurf `post_run_command` 及字段 | **部分否认**（触发 **S1**） | 3.3、4.1、4.2 | **Claude**：`PostToolUse` 仅成功时触发（`tool_response` 无 `exit_code`，含 `stdout`/`stderr`）；失败必须挂 **`PostToolUseFailure`**（`error` 首行 `Exit code N` + 输出；Windows 还需匹配 `PowerShell`）。**Cursor**：`afterShellExecution` 无 `exit_code`（仅 `command`/`output`/`duration`/`sandbox`），但 **`postToolUse`(Shell)** 带 JSON `tool_output`（含 `exitCode`）且有 `postToolUseFailure`。**Windsurf（Legacy Cascade）**：`post_run_command` 的 `tool_info` **只有 `command_line` 和 `cwd`，无 `exit_code` 也无任何输出（否认）**。**Codex**：`PostToolUse`(Bash) 在非零退出时也触发，但源码证实 `tool_response` 仅为纯文本输出、**不含 `exit_code`**。 | 见 F1/F3/F5/F6 来源 + [`openai/codex` `context.rs:539-547`](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/context.rs) |

---

## 逐项详细核实与脱敏 Payload 样本

### F1 · Claude Code `hookEventName` 校验与 `SessionStart.additionalContext`

- **结论**：**确认**
- **核实依据**：
  - 官方文档 `https://code.claude.com/docs/en/hooks.md`：
    - `### JSON output`：*"`hookSpecificOutput` is a nested object for events that need richer control. It requires a `hookEventName` field set to the event name."*
    - `### Exit code output` / `#### Exit code 0`：当 hook 以退出码 `0` 输出无法解析或未通过 schema 校验的 JSON 时，运行变为 **non-blocking error**（字段不被应用，终端显示解析/校验错误提示）。仅 `PreSkillShellCommand` 明确声明可复用 `hookEventName: "PreToolUse"`。
    - `### SessionStart` → `#### SessionStart decision control`：明确支持 `hookSpecificOutput.additionalContext`（同时兼容纯文本 stdout），示例：
      ```json
      {
        "hookSpecificOutput": {
          "hookEventName": "SessionStart",
          "additionalContext": "Current branch: feat/auth-refactor"
        }
      }
      ```
  - Codex 对照（`openai/codex` `codex-rs/hooks/src/schema.rs:421-436, 1136-1146`）：`SessionStartCommandOutputWire` 同样在 JSON Schema 中将 `hookSpecificOutput.hookEventName` 固定为 const `"SessionStart"`。
  - **额外发现（Antigravity）**：本地内置官方协议文档 `agy-customizations/docs/hooks.md` 明确标注 Antigravity 输出采用**严格 protojson 解析**（未知字段会导致整段输出反序列化失败并 fail open）。其中：
    - `SessionStart` 输出仅支持 `{"injectSteps": [{"systemMessage": {"systemMessage": "..."}}]}`，**不含** `terminationBehavior`；
    - `PreInvocation` 输出支持 `{"injectSteps": [...], "terminationBehavior": ""}`。
    - 现有 `crates/cm-protocol/src/lib.rs:151-172` 对 `SessionStart` 仍输出了 `terminationBehavior: ""`（Antigravity）及 `hookEventName: "UserPromptSubmit"`（Claude/Codex），阶段 1.3 需一并修正。

---

### F2 · Claude Code `PreToolUse` 非 deny 场景的 `additionalContext`

- **结论**：**确认**
- **核实依据**：
  - 官方文档 `https://code.claude.com/docs/en/hooks.md`（`#### Add context for Claude`、`#### PreToolUse decision control`）：
    - `PreToolUse` 的 `hookSpecificOutput` 明确包含 `additionalContext` 字段（*"String added to Claude's context alongside the tool result"*）。
    - 官方非 deny 示例：
      ```json
      {
        "hookSpecificOutput": {
          "hookEventName": "PreToolUse",
          "permissionDecision": "allow",
          "additionalContext": "Current environment: production. Proceed with caution."
        }
      }
      ```
    - 注意：如果只希望注入上下文而不跳过用户权限确认，可省略 `permissionDecision` 仅返回 `hookEventName` + `additionalContext`（避免绕过权限审批）。
  - Codex 对照：`https://developers.openai.com/codex/hooks.md`（`### PreToolUse`）与 `codex-rs/hooks/src/events/pre_tool_use.rs:248` 同样支持非 deny 时返回 `hookSpecificOutput.additionalContext`。

---

### F3 · Codex `apply_patch` `tool_input` 结构与事件覆盖

- **结论**：`apply_patch` 结构与 `SessionStart` **确认**；独立 `PostToolUseFailure` 事件 **否认**
- **核实依据**：
  - 官方文档 `https://developers.openai.com/codex/hooks.md`（`### Tool coverage`、`### PreToolUse`、`### PostToolUse`）
  - 上游 Rust 源码：
    - [`codex-rs/core/src/tools/handlers/apply_patch.rs:373-378, 416-418, 542-545`](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/handlers/apply_patch.rs)：无论直接通过 custom tool 调用还是由 shell `exec_command` 拦截 `apply_patch <<'PATCH'`，构造的 `PreToolUsePayload` 与 `PostToolUsePayload` 统一为：
      ```json
      {
        "session_id": "thr_example_001",
        "turn_id": "turn_example_001",
        "transcript_path": "/workspace/.codex/rollout.jsonl",
        "cwd": "/workspace",
        "hook_event_name": "PostToolUse",
        "model": "gpt-5.4",
        "permission_mode": "default",
        "tool_name": "apply_patch",
        "tool_use_id": "call_example_001",
        "tool_input": {
          "command": "*** Begin Patch\n*** Update File: src/a.ts\n@@\n-export function foo() {}\n+export function bar() {}\n*** Add File: src/new.ts\n+export const x = 1;\n*** Update File: src/old.ts\n*** Move to: src/moved.ts\n@@\n-old\n+new\n*** Delete File: src/dead.ts\n*** End Patch"
        },
        "tool_response": "Exit code: 0\nWall time: 0.01 seconds\nOutput:\nSuccess. Updated the following files:\nM src/a.ts\nA src/new.ts\nM src/moved.ts\nD src/dead.ts\n"
      }
      ```
    - [`codex-rs/apply-patch/src/parser.rs:7-45`](https://github.com/openai/codex/blob/main/codex-rs/apply-patch/src/parser.rs) 全部补丁头常量：
      - `*** Begin Patch` / `*** End Patch` / `*** Environment ID: <id>`
      - `*** Update File: <path>`（后可紧跟 `*** Move to: <new_path>`）
      - `*** Add File: <path>`
      - `*** Delete File: <path>`
    - `matcher` 别名：`apply_patch` 也可被 `Edit` 或 `Write` 匹配，但 stdin 中 `tool_name` 始终为 `"apply_patch"`。
  - **事件全集**（共 14 个，见官方文档与 `codex-rs/hooks/src/events/`）：
    - `SessionStart`, `SessionEnd`, `SubagentStart`, `SubagentStop`, `PreToolUse`, `PermissionRequest`, `PostToolUse`, `PreCompact`, `PostCompact`, `UserPromptSubmit`, `Stop`, `Interrupt`, `PreModelRequest`, `PostModelRequest`。
    - **确认有 `SessionStart`**（支持 `source`: `startup|resume|clear|compact|fork` 与 `hookSpecificOutput.additionalContext`）。
    - **确认无 `PostToolUseFailure`**；文档说明 Bash 非零退出也会触发 `PostToolUse`（详述见 F7）。

---

### F4 · 各家 Payload 会话 ID 字段名

- **结论**：**确认**

| Harness | 会话 ID 字段名 | 层级/命名风格 | 备注与来源 |
|---|---|---|---|
| **Claude Code** | `session_id` | 顶层 snake_case | 所有事件通用字段（[Claude Hooks Reference](https://code.claude.com/docs/en/hooks.md)） |
| **OpenAI Codex** | `session_id` | 顶层 snake_case | 所有事件通用字段；子代理复用父 `session_id`（[Codex Hooks Reference](https://developers.openai.com/codex/hooks.md)） |
| **Google Antigravity** | `conversationId` | 顶层 camelCase | 所有事件通用字段（内置文档 `agy-customizations/docs/hooks.md` + 2026-12-11 本机 `agy` 独立临时仓真机抓包确认）。工具事件字段为 `toolCall.name`（如 `write_file`、`edit_file`、`run_command`）、`toolCall.args`（如 `Path`、`Content`、`Target`、`Replacement`）、`toolCall.id`；工作区有 `cwd` 与 `workspacePaths[]`；`PostToolUse` 成功时带 `"error": ""`（空串）与 `"result": "..."`。 |
| **Cursor** | `conversation_id`（`sessionStart`/`sessionEnd` 同值 `session_id`） | 顶层 snake_case | 所有 Agent hooks 通用字段（[Cursor Hooks Reference](https://cursor.com/docs/hooks.md)） |
| **Windsurf（Legacy Cascade）** | `trajectory_id` | 顶层 snake_case | 所有 12 个事件通用字段，另含每轮 `execution_id`（[Wayback 官方文档](https://web.archive.org/web/20260516140338/https://docs.windsurf.com/windsurf/cascade/hooks.md)） |
| **Devin Desktop / CLI**（Windsurf 演进目标） | `session_id` | 顶层 snake_case | 所有事件通用字段，另含每轮 `prompt_id`（[Devin CLI Hooks](https://docs.devin.ai/cli/extensibility/hooks/overview.md)） |

---

### F5 · Cursor `hooks.json` 全部事件与字段

> 注：2026-12-11 范围收缩后已不在支持范围内（仅保留作历史记录，见 `PLAN-muninn-v4.md §0.3`）。

- **结论**：**确认**（且现行版本能力强于原计划预期）
- **核实依据**：`https://cursor.com/docs/hooks.md`（重定向至 `https://docs.grok.com/build/agents-window/hooks.md`，明确说明配置位置仍为 `~/.cursor/hooks.json` 与 `<project>/.cursor/hooks.json`，schema `"version": 1`）。
- **全部事件（21 个）**：
  - **Agent hooks (18)**：`sessionStart`, `sessionEnd`, `preToolUse`, `postToolUse`, `postToolUseFailure`, `subagentStart`, `subagentStop`, `beforeShellExecution`, `afterShellExecution`, `beforeMCPExecution`, `afterMCPExecution`, `beforeReadFile`, `afterFileEdit`, `beforeSubmitPrompt`, `preCompact`, `stop`, `afterAgentResponse`, `afterAgentThought`
  - **Tab hooks (2)**：`beforeTabFileRead`, `afterTabFileEdit`
  - **App lifecycle (1)**：`workspaceOpen`
- **关键事件核实**：
  - **`sessionStart`**：
    - stdin：`{ "conversation_id", "session_id", "is_background_agent", "composer_mode", "workspace_roots", ... }`
    - stdout：`{ "env": {...}, "additional_context": "..." }`（**确认存在**；文档备注为 fire-and-forget，不阻塞会话创建）。
  - **`stop`**：
    - stdin：`{ "conversation_id", "status": "completed|aborted|error", "loop_count": 0, ... }`
    - stdout：`{ "followup_message": "..." }`（**确认存在**，受 `loop_limit` 默认 5 次限制）。
  - **`afterFileEdit`**：
    - stdin：`{ "file_path": "<abs>", "edits": [{ "old_string": "...", "new_string": "..." }], ... }`（**确认带编辑前后片段**；无 stdout 上下文注入字段）。
  - **`beforeReadFile`**：
    - stdin：`{ "file_path": "<abs>", "content": "<full file contents>", "attachments": [{ "type": "file"|"rule", "file_path": "<abs>" }], ... }`（**确认**）。
    - stdout：`{ "permission": "allow"|"deny", "user_message": "..." }`。
  - **超预期能力（值得 4.1 采用）**：
    - **`preToolUse`**（matcher 支持 `Shell|Read|Write|Grep|Delete|Task|MCP:<name>`）：stdout 支持 `{"permission": "allow"|"deny", "user_message": "...", "agent_message": "...", "updated_input": {...}}` —— **Cursor 现已具备改前写文件拦截能力**！
    - **`postToolUse`**：stdout 支持 `{"additional_context": "..."}` —— **Cursor 现已具备改后直接注入能力**！且 `Shell` 的 `tool_output` 为 JSON 字符串（如 `"{\"exitCode\":0,\"stdout\":\"All tests passed\"}"`）。
    - **`postToolUseFailure`**：stdin 含 `error_message`、`failure_type` (`"error"|"timeout"|"permission_denied"`)、`is_interrupt`，stdout 支持 `{"additional_context": "..."}`。

---

### F6 · Windsurf `hooks.json` 路径、事件、拒绝回显与注入能力

> 注：2026-12-11 范围收缩后已不在支持范围内（仅保留作历史记录，见 `PLAN-muninn-v4.md §0.3`）。

- **结论**：路径、事件与 exit 2 `stderr` 回显 **确认**；stdout 注入能力 **否认**；另存在**生态迁移**事实
- **核实依据**：
  - 原版官方 Markdown 存档：[Wayback `docs.windsurf.com/windsurf/cascade/hooks.md` (2026-05-16)](https://web.archive.org/web/20260516140338/https://docs.windsurf.com/windsurf/cascade/hooks.md)
  - 现行重定向页面：[`docs.devin.ai/desktop/devin-local/customizations.md`](https://docs.devin.ai/desktop/devin-local/customizations.md) 与 [`docs.devin.ai/cli/extensibility/hooks/overview.md`](https://docs.devin.ai/cli/extensibility/hooks/overview.md)
- **逐条核实（Legacy Windsurf Cascade Hooks）**：
  1. **用户级路径**：`~/.codeium/windsurf/hooks.json`（Windsurf IDE）；JetBrains 插件为 `~/.codeium/hooks.json`；工作区级 `.windsurf/hooks.json`；Windows 系统级 `C:\ProgramData\Windsurf\hooks.json`。每条配置支持 `"command"`（macOS/Linux `bash -c`，Windows 兜底）与 `"powershell"`（Windows `powershell -Command`）。
  2. **事件全集（12 个）**：
     `pre_read_code`, `post_read_code`, `pre_write_code`, `post_write_code`, `pre_run_command`, `post_run_command`, `pre_mcp_tool_use`, `post_mcp_tool_use`, `pre_user_prompt`, `post_cascade_response`, `post_cascade_response_with_transcript`, `post_setup_worktree`。（**无 `session_start`**）。
  3. **`pre_write_code` 拒绝回显**：
     - stdin：`{ "agent_action_name": "pre_write_code", "trajectory_id": "...", "execution_id": "...", "timestamp": "...", "model_name": "...", "tool_info": { "file_path": "/abs/path", "edits": [{ "old_string": "...", "new_string": "..." }] } }`
     - 退出码 `2` 拦截时，**`stderr` 文本直接回显给 Cascade 模型**（官方文档原话：*"2 | Blocking Error | The Cascade agent will see the error message from stderr. For pre-hooks, this blocks the action."*）。
  4. **stdout 注入能力**：**否认（完全不支持）**。
     - 没有任何事件解析 stdout JSON 注入上下文；stdout 仅在 `"show_output": true` 时显示在人类 UI 中（且 `pre_user_prompt`、`post_cascade_response` 忽略 `show_output`）。
     - 结论：模型可读的唯一 hook 渠道是 pre-hook 的 `exit 2 + stderr`；跨会话黑匣子只能依赖阶段 4.3 的 `--live-rules`（写 `.windsurf/rules/muninn-live.md` + `.git/info/exclude`）。
- **生态变迁说明**：`docs.windsurf.com/windsurf/cascade/hooks` 目前已 301/302 重定向到 Cognition 的 **Devin Desktop** 文档；Devin Desktop / CLI 使用新格式 `.devin/hooks.v1.json` / `~/.config/devin/config.json`（事件为 `PreToolUse`/`PostToolUse`/`UserPromptSubmit`/`SessionStart`/`Stop` 等，支持 `hookSpecificOutput.additionalContext` 和 `tool_response: { success, output, error }`，且默认自动读取 `~/.claude/settings.json`）。

---

### F7 · 命令执行结果事件（影响阶段 3.3 失败命令与重复撞墙）

- **结论**：**部分否认（触发停车点 S1）**

| Harness | 事件 | 带 `exit_code`？ | 带 `stderr` / 输出？ | 判定与对 3.3 的影响 |
|---|---|---|---|---|
| **Claude Code** | `PostToolUse` (`Bash\|PowerShell`) | **否**（仅成功时触发，可作清零信号） | 是（`tool_response.{stdout,stderr}`） | **可行，但须双事件配合**：挂 `PostToolUseFailure` 记录失败（顶层 `error` 首行 `Exit code N` + 交错输出，`is_interrupt` 过滤人工中断），挂 `PostToolUse` 在成功时清除失败记录。Windows 需匹配 `Bash\|PowerShell`。 |
| **Claude Code** | `PostToolUseFailure` (`Bash\|PowerShell`) | **是**（`error` 首行 `Exit code N`） | 是（`error` 正文） | 同上，官方文档明确给出脱敏样本：`"error": "Exit code 1\nError: Cannot find module 'express'"`。 |
| **Cursor** | `afterShellExecution` | **否** | 是（`output` 全量文本，未分 stdout/stderr） | 单独用 `afterShellExecution` 无法可靠判定 exit code。 |
| **Cursor** | `postToolUse` & `postToolUseFailure` (`Shell`) | **是**（`postToolUse.tool_output` 为 JSON 字符串含 `exitCode`；失败走 `postToolUseFailure`） | 是（`tool_output` / `error_message`） | **可行**：改挂 `postToolUse` + `postToolUseFailure` 即可同时拿到精准状态与错误信息。 |
| **OpenAI Codex** | `PostToolUse` (`Bash`) | **否（源码实证！）** | 是（`tool_response` 为截断纯文本字符串） | **触发 S1**：Codex 无 `PostToolUseFailure`；虽然非零退出会触发 `PostToolUse`，但 [`codex-rs/core/src/tools/context.rs:539-547`](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/context.rs) 中 `ExecCommandToolOutput::post_tool_use_response` 仅传 `raw_output.render(...)`（剥离了 `Process exited with code N` 头）。无法靠 exit code 精确判定失败/清零。 |
| **Windsurf（Legacy Cascade）** | `post_run_command` | **否** | **否** | **触发 S1**：`tool_info` 仅含 `{"command_line": "...", "cwd": "..."}`，无退出码、无 stdout/stderr。3.3 在 Windsurf Legacy 上**完全不可行**（`post_cascade_response_with_transcript` 为整轮结束后异步落盘且官方警告格式不稳定）。 |
| **Google Antigravity** | `PostToolUse` (`run_command`) | **是**（失败时带 `"error": "exit status N"`，成功时无） | **否**（无 stdout/stderr） | 可感知某命令非零退出与清零，但拿不到报错 stderr 尾部；仅能按 `(command, error)` 记录，不能提取报错行。 |

---

## 停车点 S1 决议（2026-12-11 已拍板）

以下决议同步自 `PLAN-muninn-v4.md §0.1`（按内容定案）：

| 议题 | 最终决议 | 关键约束 / 补充 |
|---|---|---|
| **Windsurf（旧版 Cascade）** | **降级保留，范围压到最小**：只挂 `pre_write_code`（exit 2 + stderr 拒绝一次）、`post_write_code`（写入记账）、`pre_run_command`（只做本地安全检查）；**不挂 `post_run_command`**。 | 能力表：`can_capture_shell_failure=false`、`can_inject_session=false`、`can_inject_after_edit=false`。黑匣子通过 `--live-rules` 送达。 |
| **Codex 失败命令（3.3）** | **只在有确定退出码的工具上采集**（Claude `PostToolUseFailure`、Cursor `postToolUse`/`postToolUseFailure`、AGY `error` 字段）；Codex **不采集、不清除**，不用文本特征猜。 | 黑匣子仍照常把其他工具记下的失败命令送给 Codex。待上游 Codex 补上 `exit_code` 后再开。 |
| **Cursor（4.1）** | **改用新版通用工具钩子**：`sessionStart` + `preToolUse` + `postToolUse` + `postToolUseFailure`。**不使用 `stop.followup_message`**。 | **单源原则**：写入记账只认 `postToolUse(Write)`（不再同时挂 `afterFileEdit`）；读取哈希在 `preToolUse(Read)` 与 `beforeReadFile` 中二选一。 |
| **跨套 hook 去重（2.1）** | 所有写账本、撞墙计数与"拒绝一次"操作统一按 `(harness, session_id, tool_use_id)` 去重（缺失 `tool_use_id` 时退化为 `(session_id, event, args_hash, 2s)`）。 | 防止 Devin Desktop 自动读取 `~/.claude/settings.json` 或多套 hook 触发导致重复记账与二次拒绝。 |
| **真实抓包门禁（S1'）** | Cursor、Windsurf、Devin 的测试夹具必须来自**真实抓包**（脱敏）；阶段 4 若抓不到真实 payload 则触发停车点 S1'。 | 规避 Cursor 文档重定向至 `docs.grok.com`、Windsurf 依赖 Wayback 存档可能与现行版本漂移的风险。 |
| **AGY `toolCall` 根因修复（1.0）** | 将统一事件解析（`cm-protocol::NormalizedEvent`）最小版提前至阶段 1.0，使 `hook.rs` 与 `local_safety.rs` 共享唯一入口，并修掉 AGY `SessionStart` 误输出 `terminationBehavior`（1.3）。 | 1.0 夹具须包含 AGY 官方文档样例与本机脱敏真实抓包。 |

---

## 阶段 4.1 无头真机抓包与"拒绝一次"端到端验证记录（2026-12-11）

### 1. 文档 vs 真机差异清单

| Harness & 版本 | 实测项目级配置路径 | 已捕获真实事件 | 文档与真机差异 |
|---|---|---|---|
| **Antigravity CLI (`agy 1.5.28`)** | `<repo>/.agents/hooks.json`（顶层命名 key，与 `~/.gemini/config/hooks.json` 顺序合并） | `SessionStart`、`PreInvocation`、`PreToolUse`（`read_file` / `edit_file` / `run_command`）、`PostToolUse`、`Stop`（共 12 条完整样本，已脱敏落盘 `crates/cm-cli/tests/fixtures/agy/`） | **重大差异**：内置文档 `hooks.md` 称 `PostToolUse` 不包含原始工具输出、失败时填 `"error": "exit status N"`；但真机 `agy 1.5.28` 的 `PostToolUse(run_command)` 在命令非零退出时 **`"error": ""` 为空字符串**，反而完整携带了 **`"result": "Command exited with code N.\n\n<output>"`**（且所有 `PostToolUse` 均携带 `result` 及 `rootConversationId` 字段）。已据此新增 `parse_agy_command_result()` 解析 `result` 首行退出码并附红→绿单测。 |
| **Claude Code (`2.1.322`)** | `<repo>/.claude/settings.json` | `SessionStart`、`UserPromptSubmit`（已脱敏落盘 `crates/cm-cli/tests/fixtures/claude/`） | 真机 `UserPromptSubmit` 含 `prompt_id` 与 `permission_mode: "bypassPermissions"`。工具调用阶段受本机登录态过期阻塞（`Failed to authenticate: this login reached its time limit...`），待负责人重新登录后补齐 `PreToolUse` / `PostToolUse` / `PostToolUseFailure` 与拒绝一次真机验证。 |
| **OpenAI Codex (`codex-cli 0.145.0`)** | `<repo>/.codex/hooks.json`（搭配 `--dangerously-bypass-hook-trust --ephemeral` 无需修改 `~/.codex/hooks.json` 或复制 `auth.json`） | `SessionStart`、`UserPromptSubmit`（已脱敏落盘 `crates/cm-cli/tests/fixtures/codex/`） | 证实 Codex 支持项目级 `.codex/hooks.json` 与 `--dangerously-bypass-hook-trust`；`--ephemeral` 下 `transcript_path` 为 `null`，`UserPromptSubmit` 带 `turn_id` 与 `model`。工具调用阶段受自定义 relay 地址 TLS 握手失败阻塞，待网络/代理恢复后补齐 `apply_patch` 与拒绝一次真机验证。 |

### 2. "拒绝一次"端到端真机验证结果（`agy -p`）

- **测试条件**：先用 v4 二进制模拟前序会话写入 `src/hello.ts`，随后施加外部改动（新增 2 行注释与常量 `TIMEOUT_MS = 4200`），再在无头 `-p` 模式运行 `agy --dangerously-skip-permissions -p="Edit src/hello.ts so greet returns 'hi ' + name..."`。
- **实测链路（真实模型 `gemini-4-neon-medium`，`AGY_EXIT=0`）**：
  1. `SessionStart` 注入黑匣子（无 `terminationBehavior`，严格 protojson 生效）：`[Muninn Workspace State]\n- Ext src/hello.ts L1-3: // KEEP_EXTERNAL_COMMENT...`
  2. 模型先 `read_file` → 首次调用 `edit_file` → `PreToolUse` 返回 `{"decision":"deny","reason":"[cm] File changed outside any agent ..."}`（**未中止 `-p` 无头任务**）。
  3. 模型收到拒绝理由后**立即重新调用 `read_file`**，随后**二次调用 `edit_file`** → `PreToolUse` 放行（`{"decision":"allow"}`）→ 写入成功。
  4. 终态 `src/hello.ts` 完成 `hello` → `hi` 修改，且 L1-L3 外部改动完整保留，无循环、无放弃，`Stop` 正常结束（`terminationReason: "NO_TOOL_CALL"`）。
- **结论**：AGY CLI 非交互 `-p` 模式下 `PreToolUse` 返回 `{"decision":"deny"}` 不会触发整轮报错退出，模型能正确重读并保留外部改动，无需降级能力表。
