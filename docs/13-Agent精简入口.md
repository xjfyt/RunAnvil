# Agent 精简入口

[接口合同](02-接口合同.md) · [常驻客户端](09-常驻客户端.md) · [示例来源](../src/agent.rs)

给 Agent 的命令清单可以只用这一次查询。基础包最多给出六个常用示例，每项可以直接作为 `execute` 的参数或 MCP `runanvil_run` 的 `arguments`。替换查询词和路径时保留参数数组，一个参数占一个位置。

```sh
runanvil capabilities --agent
```

| 任务 | 示例 |
| --- | --- |
| 列文件 | `{"argv":["files","--limit","20","--ext","rs","src"]}` |
| 按字面搜索文本 | `{"argv":["ripgrep","--no-config","-n","-F","--","TODO","src"]}` |
| 读多段代码 | `{"argv":["slice","--batch","src/main.rs:1-5","src/main.rs:20-24"]}` |
| 折叠重复日志 | `{"argv":["compact","build.log"]}` |
| 看代码变化 | `{"argv":["diff","--smart","old.rs","new.rs"]}` |
| 查本机进程 | `{"argv":["processes","--name","node","--limit","5"]}` |

当 `filesHasMore` 为 `true` 时，当前列表只展示部分匹配，可缩小查询范围。只需判断目录里有没有目标文件，可将第一条改为 `{"argv":["files","--quiet","--ext","rs","src"]}`，根据退出码判断。读多处代码时，把行号区间放在同一次 `slice --batch` 请求中。路径使用当前目录内普通 UTF-8 文件的相对路径。Windows 的 Rust 嵌入方若只配置了 fastsh、没有为运行时指定工作进程，示例仍为普通 `slice`。

还不知道行号时，先用 `{"argv":["outline","--symbols","src/main.rs"]}` 查看[声明和行号](14-代码大纲.md)，再用 `slice --batch` 读取函数上下文。

## 接入

| 入口 | 请求 |
| --- | --- |
| 原生 stdio | `{"jsonrpc":"2.0","id":1,"method":"capabilities","params":{"agent":true}}` |
| MCP | 调用 `runanvil_capabilities`，参数为 `{"agent":true}`，从首个文本内容解析 JSON |
| Node.js | `const view = await client.agentCapabilities()`，默认握手包含完整信息 |

只需上述示例时，原生 stdio 可直接用 `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"agent":true}}`。从 `result.capabilities.runtime` 取示例，从 `result.capabilities.executionEnabled` 判断执行权限。Node.js 用 `openRunAnvil({ executable, root, agent: true })`，随后 `agentCapabilities()` 在当前会话内返回握手快照的独立副本，无需再发请求。若旧服务返回完整命令表，客户端仍发起原有查询。

默认模式下 Node.js 的查询和命令共用队列、并发名额和断连处理。可传 `{signal, deadlineMs}`，总等待默认 10 秒。取消已发出的发现请求时，客户端等原回复回收名额。3 秒内未收到会结束连接。

提交多条独立查询时，可用 [Node.js 批量接口](09-常驻客户端.md#批量执行独立任务) 控制并发并保留输入顺序。先检查每一项是否取到回执，再判断命令退出码。若只需要了解 Git 工作区变动规模，宿主也可用 [Git 状态摘要](15-Git状态摘要.md) 的 `limit: 0` 只返回计数。

## 读取结果

- 当前 `schemaVersion` 为 1。`examples` 只包含该运行时可直接提供的示例，可能为空。示例数据与路径由调用者替换。服务端响应另有 `executionEnabled`，为 `false` 时只允许发现。CLI 查询不含此字段。
- `limits.maxOutputBytesPerStream` 和 `limits.maxTimeoutMs` 给出每条输出流与执行超时的上限。执行时按需传 `maxOutputBytes` 和 `timeoutMs`。原生 stdio 可加 `outputFormat: "compact"` 减少回执字节。
- `exit1` 按命令名解释正常退出码 1。搜索时 `noMatch` 表示没有命中，比较时 `different` 表示存在差异。先检查回执的终止原因与截断标记，勿将超时当成空结果。
- 这份清单只控制展示，宿主仍需按任务限制授权。进程查询涉及本机进程，工作目录约束无法隔离进程或文件。未经授权时不要向 Agent 开放这些操作。

默认查询返回完整信息。`--compact` 按后端列出命令。`--agent` 和 `--compact` 互斥，协议中的 `agent` 和 `compact` 都是布尔值，最多一项为 `true`。两者同时为真时 CLI 返回 2，协议返回 `-32602`。
