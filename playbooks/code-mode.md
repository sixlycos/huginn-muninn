# Muninn 命令执行与记忆接口

## IDE 调用约定

```bash
muninn run --jobs 4 --limit 512 --json -- git status -sb ::: git log -1 --oneline
muninn status --short
muninn recall --json test
```

把命令和参数逐个传给进程。独立的 `:::` 是保留分隔符，参数内的 `pkg::test` 不受影响。每批允许 1 至 16 条命令，`--jobs` 取 1 至 16，默认 4。启动前校验参数，所有子命令共享调用方的工作目录、环境和权限。标准输入关闭，没有内置超时，不适合常驻服务或交互命令。请逐条判断子命令权限，不要给整个执行器免审。

`run --json` 返回 `elapsed_ms` 和按输入顺序排列的 `results`。每项包含从 1 开始的 `index`、`exit`、`elapsed_ms`、原始总字节数 `bytes`、`truncated`、`stdout` 和 `stderr`。批次退出码取输入顺序中首个非零值，全部成功返回 0，启动失败记 127，子进程没有退出码时记 1。

`--limit` 取 1 至 65,536，每条命令默认 2,048 个 UTF-8 字节。双流同时读到结束，各自保留首尾，并让另一侧利用剩余空间。非 UTF-8 字节用替代字符显示。预算只算解码后的正文，JSON 转义、标题和元数据另计。输出只作预览，`truncated=true` 时中段可能包含关键错误。可用工具本身的过滤选项缩小范围。请勿为了看日志重放有副作用的命令。

## 记忆的生命周期

### 正常开发时自动学习

在 Git 仓库根目录使用已接入的 IDE，或通过 `muninn run` 运行原本要执行的命令。普通终端中的其他活动不可见。没有证据时查询为空。用 `muninn recall --auto --json` 查看自动经验，`--archived` 查退役记录。无需专门执行命令来训练。

| JSON 的 `evidence` | 证据与用途 |
|---|---|
| `passed` | Claude 成功事件、Antigravity 明确的零退出码或 `run` 成功。兼容项目可复用 |
| `observed` | Codex Shell 只证明命令被使用过。仅本项目可见，不能覆盖已验证的命令 |
| `recovery` | 同一会话一小时内，Rust 或 TypeScript 诊断仅指向一个可识别的源文件，文件内容改变后同一命令通过。记录先后关系，无法断定根因 |
| `recheck` | 两次独立恢复均以相同命令复查同一错误码。其他兼容项目仅能看到错误码和标准命令 |
| `cochange` | 编辑时复用 Git 关联缓存。源文件与测试共同提交至少 5 次，且占该源文件计入统计的提交数至少 60%。只保留本项目的关联路径 |

标准命令来自[固定列表](../crates/muninn-cli/src/memory/recipe.rs)，覆盖 Rust、Go、Python 和 Node.js。复用前再查项目清单。Node.js 还要匹配脚本、包管理器与锁文件。带任意参数或管道的命令不会进入自动记忆。收到建议仍应检查目标仓库的脚本及执行权限。

命令在 30 天内获得两次独立证据才生效。同一会话或同一批次重复只算一次，已知失败清除该命令的待确认记录。新命令确认后替换旧版，重复使用不产生新版本。90 天未刷新或项目条件失效的本地经验只在归档查询中出现。项目与全局分别保留最多 64 条候选、64 条现行和 64 条历史记录，锁忙或数据损坏时跳过采集。

默认在本机兼容项目间共享已验证的命令与复查提示。给 IDE 或命令进程设置 `MUNINN_LEARN=project` 可关闭自动经验的跨项目读写，`MUNINN_LEARN=off` 可停用自动经验。手写笔记和工作树交接独立生效。提示优先匹配错误码，再看文件及任务，歧义时静默。只补一条，自动经验不超过 120 字符，沿用 600 字符交接总预算。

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
