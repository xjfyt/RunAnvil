# RunAnvil

把文件搜索、文本处理和常用命令放进一个可搬运的目录。给脚本提供字面 argv 和明确的退出码，给 Agent 提供带输出上限、取消和能力探测的 JSON-RPC / MCP 接口。

## 开始使用

[宿主精简包](docs/03-组件来源与分发.md#宿主运行时-7z-包)使用 `runtime-v` 标签，提供六个平台的 `.7z` 文件。校验 `SHA256SUMS` 后解压，入口在 `runanvil/` 下。0.3.2 起，宿主包只安装一个可执行文件，不解出辅助程序。用 `runanvil --licenses` 查看内嵌声明。Windows 精简包由宿主另行提供 Coreutils。需要完整基础命令、客户端或扩展包时，请选择下述标准发行版。

从 [Releases](https://github.com/xjfyt/RunAnvil/releases) 下载对应平台的基础包 `runanvil-<版本>-<平台>`，校验同一版本的 `SHA256SUMS` 后解压。保留 `components` 子目录。Windows 使用 `.\runanvil.exe`，Linux 和 macOS 使用 `./runanvil`。以下例子假设已把解压目录加入命令搜索路径。

```sh
runanvil capabilities --agent
runanvil exec -- diff --smart old.py new.py
runanvil exec -- files --ext rs --sort path --limit 20 src
runanvil exec -- outline --symbols src/main.rs
runanvil exec -- processes --name node --limit 10 --json
runanvil exec -- slice --batch src/main.rs:1-5 src/main.rs:20-24
runanvil exec -- ripgrep --no-config --json 'fn main' src
runanvil exec --json --max-output-bytes 4096 -- head -n 40 README.md
runanvil exec -- jq -r '.name' package.json
```

| 平台 | 随包工具 | 其他能力 |
| --- | --- | --- |
| Windows x64 / ARM64 | Microsoft Coreutils、fastsh、ripgrep | 91 个基础命令名和 `[`，支持 `run` 脚本、`slice`、`outline`、`compact`、Windows Job 托管 |
| Linux、macOS 的 x64 / ARM64 | ripgrep、fd、jq | 直接调用固定系统目录中可用的注册工具。BSD 与 GNU 参数存在差异，支持字面 argv 和显式 `run --dialect posix` |

[文件与进程检索](docs/12-文件与进程检索.md)提供跨平台的 `files`、`processes`。只关心是否匹配时用 `files --quiet --ext rs src`。先用[代码大纲](docs/14-代码大纲.md)查看声明和行号。在各平台用 `slice --batch` 读取同一 UTF-8 文件的多个区间只扫描一次，`compact` 可折叠重复日志。详见[输入限制](docs/06-命令矩阵.md#文本范围与日志)。跨平台需要原版搜索参数时用 `ripgrep`。Windows 的 `rg` 走 fastsh 子集，可用 `--counts`，不支持原版 JSON 事件。精简查询按后端列出当前可用命令。各平台完整信息见 `capabilities` 的 `registry.commands`、`available`、`backend`、`nativeFastPath`。

### 可选工具

需要按语法结构查代码或读取含引号的 CSV 时，将同版本、同平台的 `runanvil-extras-*` 解压到基础包根目录，使 `extras/` 与 `components/` 并列。重新启动常驻服务，用 `capabilities --compact` 查看可用命令。基础包可以独立运行。

```sh
runanvil exec -- astgrep run --json=stream -l python -p 'print($A)' src
runanvil exec -- goawk -i csv 'NR > 1 { n += $2 } END { print n }' rows.csv
```

Windows 还提供原版 `fdfind` 和 `jqfull`，保留已有 `fd`、`jq` 的用法。详见[扩展包](docs/08-可选组件.md)。

如需精确定位代码变更，可[单独接入 OmniDiff](docs/11-结构化差异.md)。安装后使用 `runanvil exec -- omnidiff --json -- before.py after.py`。普通统一格式补丁继续使用 `diff -u`。

## Agent 接入

给模型提供 [`capabilities --agent`](docs/13-Agent精简入口.md) 即可获取最多六条常用的字面参数示例。模型只需替换路径或搜索词。只关心代码改在哪里时用 [`diff --smart`](docs/11-结构化差异.md)，直接在基础包中执行。需要安装信息和完整选项时，宿主再查询 `capabilities`。

```sh
runanvil serve mcp
runanvil --root . serve stdio --allow-execution
```

连续任务可复用 [Node.js 常驻客户端](docs/09-常驻客户端.md)，无需安装 npm 包。`executeMany` 可在一个连接内执行最多 64 个独立请求，按输入顺序返回逐条结果。打开时传 `agent: true` 可在握手中取得命令示例。Linux 和 macOS 需要开放系统脚本时，同时指定 `--allow-scripts`，详见[执行权限](docs/02-接口合同.md)。

Windows x64 和 ARM64 宿主如果已经通过独占的 Job 管理本机进程，可以使用 [受管常驻服务](docs/02-接口合同.md#windows-受管常驻服务)。每个连接在同一工作区串行处理 `files`、`outline`、`slice`、`compact` 和 `diff` 的只读子集。宿主逐次授权并接收两路输出。前台停止等待时，关闭输入即可让当前命令继续，宿主可在后台收取余下输出和退出码。

已有 Git 权限的 Node.js 宿主可以使用 [Git 状态摘要](docs/15-Git状态摘要.md)，将完整的 `git status --porcelain=v1 -z` 输出转换为计数和有限条路径。模块不启动 Git。

默认只允许发现。需要执行的本地客户端显式指定根目录和 `--allow-execution`。原生 stdio 每行一个 JSON 对象，按 ID 读取响应，可发送以下请求。

```json
{"jsonrpc":"2.0","id":1,"method":"execute","params":{"argv":["ripgrep","-n","TODO","src"],"outputFormat":"compact","maxOutputBytes":4096}}
```

默认不自动换命令。已知可以接受文本差异降级时，使用 `runanvil exec --allow-fallback --json -- omnidiff old.py new.py`。替代只在启动前选择一次，回执说明实际后端。详见[错误与回退](docs/02-接口合同.md#错误与回退)。

**执行具有当前账户的权限。** 根目录用于校验工作目录，并传给 fastsh 的内建操作。外部程序仍可访问其他路径或创建进程。仅把执行接口提供给受信任的客户端，按需在宿主侧提供审批和操作系统隔离。

RunAnvil 自有代码采用 [MIT 许可证](LICENSE)。随包工具与依赖保留各自的许可和版权声明，见解压目录的 `licenses/` 和 `extras/licenses/`。

[文档中心](docs/README.md) · [命令矩阵](docs/06-命令矩阵.md) · [接口合同](docs/02-接口合同.md) · [构建与分发](docs/03-组件来源与分发.md) · [性能实测](docs/05-测试与性能.md)
