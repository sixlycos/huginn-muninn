# Muninn 命令执行与记忆接口

## IDE 调用约定

```bash
muninn guide
muninn run --jobs 4 --limit 512 --json -- git status -sb ::: git log -1 --oneline
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
muninn status --short
muninn recall --json test
```

把命令和参数逐个传给进程。独立的 `:::` 分隔同组并行任务，参数内的 `pkg::test` 不受影响。指定 `--flow` 后，独立的 `:then:` 分隔前后两组。前一组全部完成且成功后才启动下一组。每批共 1 至 16 条命令，`--jobs` 取 1 至 16，默认 4。启动前校验整批结构。子命令共享调用方工作目录、环境和权限。标准输入关闭，超时由宿主控制。逐条检查权限，写入同一文件的命令需分组。

`run --json` 返回 `elapsed_ms` 和按输入顺序排列的 `results`。每项包含从 1 开始的 `index`、`exit`、`elapsed_ms`、原始总字节数 `bytes`、`truncated`、`stdout` 和 `stderr`。开启 `--flow` 后还有 `skipped`，列出未执行的序号。批次退出码取输入顺序中首个非零值，启动失败记 127，子进程没有退出码时记 1。

`--limit` 取 1 至 65,536。每条命令默认保留首尾共 2,048 个 UTF-8 字节。双流同时读到结束，未使用的额度可让给另一侧。非 UTF-8 字节用替代字符显示。预算只算正文，JSON 转义、标题和元数据另计。

用于检查的 `--focus` 默认预算 384 字节。它逐行识别 Rust、TypeScript 诊断和常见测试结果，优先保留错误位置、失败测试和摘要。成功时可能只有退出码。读取数据请省略此选项。单行超过 2,048 字节跳过识别。遇到未知错误可能回退到首尾预览。`truncated=true` 或摘要都只代表部分输出。勿为查看日志重放有副作用的命令。

识别到退出码为 0 却存在编译错误、失败测试或测试全部跳过等矛盾证据时，会标记 `inconclusive: true`，不会据此确认测试命令。**同时使用** `--flow --focus` 时，若本组各子进程均返回 0 却有这类信号，整批返回 3 并跳过后续步骤。原始退出码保留。无法识别的输出仍可能只提供进程退出码。

## 修改后自动测试

只在可信的 Git 工作树使用。下面每一步都须有对应权限。试跑通过后，把授权选择交给用户。不要把学习记录、试跑成功或一次性执行许可当成持续授权。

| 命令 | 作用 |
| --- | --- |
| `muninn auto list` | 只读查看 Rust 源文件与常规 Cargo 集成测试的共同提交次数、比例和试跑命令 |
| `muninn auto try src/lib.rs` | 按仓库相对路径试跑一次，退出码为零且确认有测试通过才保留试跑结果 |
| `muninn auto enable src/lib.rs` | 用户明确批准后，授权当前工作树的这一对源文件和测试 |
| `muninn auto status` | 查看试跑、排队、执行、暂停和最近一次结果 |
| `muninn auto revoke src/lib.rs` | 撤销单项，取消尚未启动的工作 |
| `muninn auto revoke --all` | 清除当前工作树的全部试跑和授权，已启动的测试可以结束 |

需要宿主已接入新版编辑 Hook，并允许它启动后台子进程。仅成功的 `PostToolUse` 文件编辑事件会触发，支持不超过 300 KiB 的 UTF-8 源文件。成功时不注入测试消息。失败或暂停可通过 `muninn status --short` 交接，下一次支持的会话或提示事件也会在预算内提醒。测试文件、分支、相关清单、构建脚本或根目录 Cargo 配置变化时需要重新试跑和授权。在宿主设置 `MUNINN_AUTO=off` 可暂停新触发。卸载 Hook 不清除授权。

## 记忆的生命周期

首次进入项目可在 Git 根目录运行 `muninn init`。只读预览会分析最近最多 300 次提交的文件名，跳过涉及 30 个以上文件的提交，并参考 GitHub Actions 单行检查和根清单。共同提交只说明文件有关联。确认权限和项目脚本后再运行建议。面向人的 `muninn run --receipt -- ...` 启用 `--focus` 并追加一行命令结果和实际展示的历史提示数，与 `--json` 互斥。Agent 正常检查继续用 `--focus`。

### 正常开发时自动学习

在 Git 仓库根目录使用已接入的 IDE，或通过 `muninn run` 运行原本要执行的命令。普通终端中的其他活动不可见。没有证据时查询为空。用 `muninn recall --auto --json` 查看自动经验，`--archived` 查退役记录。无需专门执行命令来训练。

| JSON 的 `evidence` | 证据与用途 |
|---|---|
| `passed` | Claude 成功事件、Antigravity 明确的零退出码或 `run` 成功。兼容项目可复用 |
| `observed` | Codex Shell 只证明命令被使用过。仅本项目可见，不能覆盖已验证的命令 |
| `recovery` | 一小时内同一检查从失败到通过，其间诊断指向的单个文件发生变化。只在当前项目保存路径和位置 |
| `recheck` | 同一错误码和命令有两次独立恢复，可在兼容项目提示复查命令。两次还确认了相同类型对和改法时，才可复用该改法 |
| `cochange` | 编辑时复用 Git 关联缓存。源文件与测试共同提交至少 5 次，且占该源文件计入统计的提交数至少 60%。只保留本项目的关联路径 |

标准命令来自[固定列表](../crates/muninn-cli/src/memory/recipe.rs)，覆盖 Rust、Go、Python 和 Node.js。复用前再查项目清单。Node.js 还要匹配脚本、包管理器与锁文件。带任意参数或管道的命令不会进入自动记忆。收到建议仍应检查目标仓库的脚本及执行权限。

项目内还支持 `cargo test [-p PACKAGE] --test NAME [--locked]`，只识别根包或显式工作区成员的常规 `tests/NAME.rs`。两次独立通过才确认，只有使用记录不计入。按包和测试名分别保存，不覆盖全量命令，不跨项目共享。新会话点名测试文件、`--test NAME` 或已有测试关联的源文件时，才会尝试提示。目标消失时停止推荐。

命令在 30 天内获得两次独立证据才生效。同一会话或同一批次重复只算一次，已知失败清除该命令的待确认记录。新命令确认后替换旧版，重复使用不产生新版本。90 天未刷新或项目条件失效的本地经验只在归档查询中出现。项目与全局分别保留最多 64 条候选、64 条现行和 64 条历史记录，锁忙或数据损坏时跳过采集。

默认在本机兼容项目间共享确认过的标准命令和复查经验。设置 `MUNINN_LEARN=project` 可关闭自动经验的跨项目读写，`MUNINN_LEARN=off` 可停用自动学习和自动经验召回。手写笔记和工作树交接独立生效。提示优先匹配错误码，再看文件及任务，歧义时静默。每次只补一条，自动经验不超过 120 字符，交接总预算 600 字符。

### 如何验证一次修复

1. `run` 或可信的失败事件提供唯一的编译诊断。雾尼只读取库内的安全相对路径，文件上限 300 KiB。失败记录按工作树、分支、HEAD 和命令隔离，Hook 另区分会话。项目最多保留 16 次近期失败。
2. 文件变化后，同一命令在一小时内通过。直接执行会比较重试前后的内容摘要。Hook 同时有前后事件时也会核对。新会话可接手 `run` 失败，必须有匹配的前后事件。未复查的改动可见于 `status --short`。
3. 只有在诊断所在语法表达式去掉一个[已知插入](../crates/muninn-cli/src/memory/repair.rs)，就能逐字节还原原文件的哈希时，才给改法命名。其他编辑仅建立文件与检查的关联。一次修复只能说明先后关系。
4. 同项目两次独立验证后，兼容项目再遇匹配的诊断时，`--focus` 在预算内补一行，例如 `global history: x.to_owned()`。自动诊断提示要求错误码与常见类型对匹配。单独查询错误码时能看到历史证据。共享记录不含源码、文件路径、原始日志和测试名称。

`recall --auto --json` 中，`repair.types`、`repair.edit` 和 `repair.site` 都是可选字段。`file_state` 只比较关联文件与通过那一刻的内容，取值 `same`、`changed` 或 `unavailable`，不代表整个工作树仍通过。共享记录不含现场位置。

`muninn demo --html demo.html` 用临时项目模拟事件。`muninn recall --html project.html` 将当前项目的活跃编译恢复记录及命令版本导出为离线快照，含归档命令。两者只写全新的 HTML 文件。快照会显示相对路径，请在分享前检查。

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
