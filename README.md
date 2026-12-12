# RunAnvil

把文件搜索、文本处理和常用命令放进一个可搬运的目录。给脚本提供字面 argv 和明确的退出码，给 Agent 提供带输出上限、取消和能力探测的 JSON-RPC / MCP 接口。

## 开始使用

从 [Releases](https://github.com/xjfyt/RunAnvil/releases) 下载对应平台的归档，校验同一版本的 `SHA256SUMS` 后解压。保留 `components` 子目录。Windows 使用 `.\runanvil.exe`，Linux 和 macOS 使用 `./runanvil`。以下例子假设已把解压目录加入命令搜索路径。

```sh
runanvil capabilities --compact
runanvil exec -- ripgrep --files -g '*.rs' src
runanvil exec -- ripgrep --no-config --json 'fn main' src
runanvil exec --json --max-output-bytes 4096 -- head -n 40 README.md
runanvil exec -- jq -r '.name' package.json
```

| 平台 | 随包工具 | 其他能力 |
| --- | --- | --- |
| Windows x64 / ARM64 | Microsoft Coreutils、fastsh、ripgrep | 89 个命令名和 `[`，支持 `run` 脚本、`slice`、`outline`、`compact`、Windows Job 托管 |
| Linux、macOS 的 x64 / ARM64 | ripgrep、fd、jq | 直接调用固定系统目录中可用的注册工具。BSD 与 GNU 参数存在差异，支持字面 argv |

跨平台需要原版搜索参数时用 `ripgrep`。Windows 的 `rg` 走 fastsh 子集，可用 `--counts`，不支持原版 JSON 事件。精简查询按后端列出当前可用命令。各平台完整信息见 `capabilities` 的 `registry.commands`、`available`、`backend`、`nativeFastPath`。

## Agent 接入

```sh
runanvil serve mcp
runanvil --root . serve stdio --allow-execution
```

默认只允许发现。需要执行的本地客户端显式指定根目录和 `--allow-execution`。原生 stdio 每行一个 JSON 对象，按 ID 读取响应，可发送以下请求。

```json
{"jsonrpc":"2.0","id":1,"method":"execute","params":{"argv":["ripgrep","-n","TODO","src"],"outputFormat":"compact","maxOutputBytes":4096}}
```

**执行具有当前账户的权限。** 根目录用于校验工作目录，并传给 fastsh 的内建操作。外部程序仍可访问其他路径或创建进程。仅把执行接口提供给受信任的客户端，按需在宿主侧提供审批和操作系统隔离。

[文档中心](docs/README.md) · [命令矩阵](docs/06-命令矩阵.md) · [接口合同](docs/02-接口合同.md) · [构建与分发](docs/03-组件来源与分发.md) · [性能实测](docs/05-测试与性能.md)
