# Muninn 命令执行与记忆接口

## IDE 调用约定

```bash
muninn guide
muninn slice SYMBOL_OR_PATH
muninn verify
muninn contract check
muninn impact --commits 10
muninn run --jobs 4 --limit 512 --json -- git status -sb ::: git log -1 --oneline
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
muninn status --short
muninn recall --json test
```

以上命令按需选用。改动位置和验证入口明确时，直接复用项目检查。跨文件关系不明时才用 `muninn slice` 补充实现、类型和调用证据。需要选测时使用 `muninn verify`，只想先看计划时使用 `muninn verify --fast`。无需固定串行运行这几条命令。预检不会执行测试，翻译差异只建议复核。项目契约、点名测试和发布要求仍需落实。

在可信且允许重复执行的项目里，明确要求检验测试能否识别错误时，可用 `muninn verify path/to/file.test.js --mutate`。选择一个已有的 Node 测试文件。常规验证通过后，双鸦最多在两份临时副本中各运行一次。变异未被识别只提示核对断言。诊断不能替代常规测试，不写常规证明，也不要把它加到默认流程。

把命令和参数逐个传给进程。独立的 `:::` 分隔同组并行任务，参数内的 `pkg::test` 不受影响。指定 `--flow` 后，独立的 `:then:` 分隔前后两组。前一组全部完成且成功后才启动下一组。每批共 1 至 16 条命令，`--jobs` 取 1 至 16，默认 4。启动前校验整批结构。子命令共享调用方工作目录、环境和权限。标准输入关闭，超时由宿主控制。逐条检查权限，写入同一文件的命令需分组。

`run --json` 返回 `elapsed_ms` 和按输入顺序排列的 `results`。每项包含从 1 开始的 `index`、`exit`、`elapsed_ms`、原始总字节数 `bytes`、`truncated`、`stdout` 和 `stderr`。开启 `--flow` 后还有 `skipped`，列出未执行的序号。批次退出码取输入顺序中首个非零值，启动失败记 127，子进程没有退出码时记 1。

`--limit` 取 1 至 65,536。每条命令默认保留首尾共 2,048 个 UTF-8 字节。双流同时读到结束，未使用的额度可让给另一侧。非 UTF-8 字节用替代字符显示。预算只算正文，JSON 转义、标题和元数据另计。

用于检查的 `--focus` 默认预算 384 字节。它逐行识别 Rust、TypeScript 诊断和常见测试结果，优先保留错误位置、失败测试和摘要。成功时可能只有退出码。读取数据请省略此选项。单行超过 2,048 字节跳过识别。遇到未知错误可能回退到首尾预览。`truncated=true` 或摘要都只代表部分输出。勿为查看日志重放有副作用的命令。

识别到退出码为 0 却存在编译错误、失败测试或测试全部跳过等矛盾证据时，会标记 `inconclusive: true`，不会据此确认测试命令。**同时使用** `--flow --focus` 时，若本组各子进程均返回 0 却有这类信号，整批返回 3 并跳过后续步骤。原始退出码保留。无法识别的输出仍可能只提供进程退出码。

普通 Git 预览会在标题中显示完整行数与总行数，例如 `truncated 2/69 lines`。JSON 对应 `visible_lines`、`total_lines`。两条流分开按换行统计后相加，重复行按位置计数，截断的行不算。空字符分隔或不可解码时省略两个字段。预览未命中不能证明目标不存在，未经授权不自行重试或扩大范围。

当次前台诊断可显示 Rust 相等断言的左右值。只有同一流、同一断言中可可靠配对的一到三位规范整数（可带负号）和布尔值才允许展示。敏感上下文或空间不足时两侧都省略。不能推断哪侧是期望值。后续记录不含断言值或报错原文。

## 修改后自动测试

从 4.x 切换到 0.5.0 前先暂停新触发，等排队任务和后台进程结束。旧失败记录不迁移，独立修复经验、规则和手写记忆继续可用。每个工作树分别重新试跑和授权。回退时同样先暂停并等待，核对旧授权后再决定是否恢复。

只在可信的 Git 工作树使用。下面每一步都须有对应权限。试跑通过后，把授权选择交给用户。不要把学习记录、试跑成功或一次性执行许可当成持续授权。

| 命令 | 作用 |
| --- | --- |
| `muninn auto list` | 只读查看 Rust 源文件与常规 Cargo 集成测试的共同提交次数、比例和试跑命令 |
| `muninn auto try src/lib.rs` | 按仓库相对路径试跑一次，退出码为零且确认有测试通过才保留试跑结果 |
| `muninn auto enable src/lib.rs` | 用户明确批准后，授权当前工作树的这一对源文件和测试 |
| `muninn auto status` | 查看试跑、排队、执行、暂停和最近一次结果 |
| `muninn auto receipt [--json]` | 按需查看真实执行回执。JSON 逐批列出时间、命令、变化次数和结果 |
| `muninn auto revoke src/lib.rs` | 撤销单项，取消尚未启动的工作 |
| `muninn auto revoke --all` | 清除当前工作树的全部试跑和授权，已启动的测试可以结束 |

需要宿主已接入新版编辑 Hook，并允许它启动后台子进程。仅成功的 `PostToolUse` 文件编辑事件会触发，支持不超过 300 KiB 的 UTF-8 源文件。成功时不注入测试消息。失败或暂停可通过 `muninn status --short` 交接，下一次支持的会话或提示事件也会在预算内提醒。测试文件、分支、相关清单、构建脚本或根目录 Cargo 配置变化时需要重新试跑和授权。在宿主设置 `MUNINN_AUTO=off` 可暂停新触发。卸载 Hook 不清除授权。

同一命令关联的多个已授权文件共享 500 毫秒的后台等待窗口。内容相同的重复事件不会延长等待。新修改会取代旧的排队版本，已经启动的测试可以结束，过期结果不再交接。等待期间仍可撤销。

`muninn auto status` 中的 `reused` 表示在新测试启动前撤回修改，复用了最近一次自动测试的通过结果。工作树的 HEAD、授权输入和同一命令关联的已授权源码必须匹配。Hook 观察到组外编辑后会放弃复用。未被观察到的外部依赖变化仍需手动验证。看到 `unverified` 时，当前版本尚无有效结果。

回执按工作树保留最近最多 32 批，反复查看不会清零，也不会在成功时推送给 Agent。一个文件内容发生一次变化计一次，多文件共用同一条测试命令只计一次实际启动。每批第一处变化以外的变化计入合并，复用通过结果单列。试跑、相同内容、启动前取消和启动失败都不计入执行。历史通过与当前覆盖分开，过期或已撤销的运行不计通过。用 `muninn auto revoke --all` 会同时清除该工作树的记录和授权。

### Codex 的任务回执

在 Git 根目录先运行 `muninn init` 查看建议。用户选择项目接入后，运行 `muninn init --codex-workflow`，在 Codex 的 `/hooks` 审核三个处理器。生成的 `.codex/hooks.json` 含本机路径，请留在本机。已有全量记录 Hook 时应先核对是否重复。安装不会替用户试跑、授权测试或改动全局信任设置。

- Codex 发起的单条检查通过清单核对后，由福金接手执行一次。程序保留原参数和退出码，成功时收起输出，失败和空测试保留诊断。管道、重定向、组合命令、构建和显式调用的 `muninn run` 沿用原路径。
- 本地 `apply_patch` 成功后只检查已授权源文件。跳过 Git 忽略规则命中的文件、常见密钥路径、识别到的凭据、链接和越界路径。这个入口不写撤销快照。仍然有效的失败或暂停可以在下一次命令前给 Agent 一条短提示。
- 任务有记录时，`Stop` 通过 `systemMessage` 交给宿主一条回执。显示方式取决于客户端。用 `muninn receipt [--json]` 查看最近一次有记录的任务和时间。空任务保持安静，首次没有记录时 JSON 返回 `null`。
- `checks.hidden_bytes` 只累计成功时实际收起的输出字节。任务结束时仍在排队或执行的测试列为待验证，后续结果见 `muninn auto status`。不同任务合并的批次只进入工作树历史。用 `muninn uninstall --codex-workflow` 移除项目接入，单项测试授权仍可独立撤销。

## 记忆的生命周期

首次进入项目可在 Git 根目录运行 `muninn init`。只读预览会分析最近最多 300 次提交的文件名，跳过涉及 30 个以上文件的提交，并参考 GitHub Actions 单行检查和根清单。共同提交只说明文件有关联。确认权限和项目脚本后再运行建议。面向人的 `muninn run --receipt -- ...` 启用 `--focus` 并追加一行命令结果和实际展示的历史提示数，与 `--json` 互斥。Agent 正常检查继续用 `--focus`。

### Markdown 记忆库与自动模式索引

声明式项目与全局事实统一写入纯 Rust [Markdown 记忆库](../crates/muninn-vault/src/store.rs)（`muninn remember` / `muninn recall` / `muninn archive` 与 `muninn memory` 共享同一卡片真相源），终端与 Hook 失败到恢复的跨项目错误免疫走 `muninn cortex`（[`cortex.rs`](../crates/muninn-cli/src/cortex.rs)）。标准检查命令来自[固定列表](../crates/muninn-cli/src/memory/recipe.rs)，覆盖 Rust、Go、Python 和 Node.js；项目内单测目标识别 `cargo test [-p PACKAGE] --test NAME [--locked]`。设置 `MUNINN_LEARN=project` 可将自动模式索引限制在当前仓库，`MUNINN_LEARN=off` 停用自动模式记录。

### 可选的手写决策

```bash
muninn remember test "cargo test --lib"
muninn remember test "cargo test --workspace"
muninn recall test
muninn recall --archived test
muninn archive test
```

- 主题名最多 48 个字符，首字符为字母或数字，其余可包含点、短横线、下划线。支持中文，大小写归一。正文合并空白后最多 160 个字符。
- 默认写入 Git 项目。同名更新自动归档旧版。要跨项目共享，写入和归档时把 `--global` 放在主题名前。归档项目记录后，同名全局记录会重新可见。
- `recall` 搜索主题名和正文，多个词须全部命中。默认 3 条，`--limit` 取 1 至 20。加 `--global` 只查全局，加 `--archived` 只查归档。JSON 返回数组，每项含 `scope`、`key`、`text`、作用域版本号 `revision` 和毫秒时间戳 `at`。
- 安装 Hook 后，提问前 4,096 个字符出现完整主题名时最多补一条。先查项目，再查全局。相同作用域选更长的主题，长度相同选较新版本。最近 64 条会话投递记录用于去重。没有匹配时不增加提示文本。只需手动查询时无需安装 Hook。

## 复测方法

最新 release 构建的 token 用量、四条并发 Git 查询和复测步骤见[实测记录](../docs/BENCHMARKS.md)。以下保留早期版本的对照数据。

在 Windows x86_64 上以 `7077a57` 为基线，两版 release 各预热一次后交替运行 31 轮。临时 Git 仓库仅含一个 Cargo 工作区，回放 Claude Hook，每次新建进程。已学会 `cargo test --workspace` 后，命令事件中位数由 7.68 ms 变为 8.16 ms，无关提问由 5.31 ms 变为 5.40 ms，首次相关提问由 5.24 ms 变为 6.26 ms。重复采集未重写两份自动记忆文件。

单独计算 `additionalContext` 的 `o200k_base` token。示例 `[project passed] rust.test: cargo test --workspace` 和同内容的全局提示各 11 个。采集、无关提问、同会话重复提问和不兼容项目均为 0。此处未计 IDE 协议和其他工作树提醒，不代表每种命中都只用 11 个 token。可用 `cargo test --locked --test learning` 重跑行为测试。

Windows x86_64，Rust 1.94.1，Git 2.44.0，release 构建。下列 4 条查询固定在仓库提交 `a8cd4a9`，可从仓库根目录复跑。

```bash
muninn run --jobs 4 --limit 256 -- git log -50 --oneline a8cd4a9 ::: git ls-tree -r --name-only a8cd4a9 ::: git diff --stat a8cd4a9~10 a8cd4a9 ::: git grep -n "pub fn" a8cd4a9 -- crates/muninn-recorder/src
```

预热 1 次，交替测量 11 轮，每轮都启动新进程，计时包含启动。直接逐条执行 Git 的中位数为 122.0 ms（119.7 至 133.3），`--jobs 1` 为 130.4 ms（128.5 至 146.4），`--jobs 4` 为 66.0 ms（64.5 至 80.9）。四条均退出 0，并核对原始字节数与首尾。并发缩短了这组独立命令的等待时间。

以 `o200k_base` 分别计算原始标准输出拼接文本和完整 CLI 文本预览。原始 18,691 字节、5,837 个 token，预览 1,152 字节、369 个 token。这个数字包含预览标题，未计入输入指令、宿主工具协议或模型内部开销。工具本身不加载分词器。

同机另测打包后的 Git 仓库。16 条记录均分为已提交且换行变化、未提交、未跟踪、外部修改四类。对照构建为 `a8cd4a9`，每版预热后交替测 9 轮。每轮核对除时间戳外的状态输出、只读账本字节和会话清理结果。

| 操作 | 原版中位数 | 新版中位数 |
|---|---:|---:|
| `status --json`，16 条，打包对象 | 565.60 ms | 31.50 ms |
| Claude `SessionStart` 协议回放，同一组数据 | 567.82 ms | 32.52 ms |
| `status --json`，16 条，松散对象 | 331.90 ms | 37.45 ms |
| `status --json`，仅 1 条松散对象 | 26.04 ms | 26.22 ms |

Git Trace2 记录的打包对象查询从 28 个 `cat-file` 进程减至 1 个。单条记录没有显著改善。协议回放未连接在线模型。结果随硬件、Git 对象布局、命令耗时与输出内容变化。
