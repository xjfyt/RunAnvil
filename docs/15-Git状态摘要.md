# Git 状态摘要

> [Node.js 模块](../clients/node/git-status.mjs) · [验收脚本](../scripts/test-git-status.mjs) · [Git porcelain v1 格式](https://git-scm.com/docs/git-status#_porcelain_format_version_1)

已有 Git 执行能力的宿主可将 `git status --porcelain=v1 -z` 的完整标准输出交给 `summarizeGitStatus`，只向 Agent 传递计数和前几条路径。这个独立的 Node.js 模块只处理传入的字节，不启动 Git、不读取仓库或配置，也不需要运行 RunAnvil 服务。命令授权、工作目录、Git 配置和输出捕获均由宿主管理。

## 用法

Node.js 24+ 可直接加载解压目录下的 ESM 模块。示例使用自造的原始字节，包含一次重命名后的继续编辑和一个未跟踪目录。

```js
import { summarizeGitStatus } from './clients/node/git-status.mjs';

const bytes = Buffer.from('RM src/new.js\0src/old.js\0?? notes/\0');
const summary = summarizeGitStatus(bytes, { limit: 1 });
console.log(JSON.stringify(summary));
```

```json
{"total":2,"staged":1,"unstaged":1,"conflicts":0,"untracked":1,"ignored":0,"renamed":1,"copied":0,"truncated":true,"entries":[["RM","src/new.js","src/old.js"]]}
```

**先确认 Git 正常退出且退出码为 0，标准输出完整、未经文本解码或截断。** 恰好在记录边界截断的字节与完整的短列表无法区分。空输入只表示没有收到状态记录。Git 的路径范围、未跟踪文件和子模块选项都可能影响结果。

- 输入为 `Buffer` 或 `Uint8Array`，最多 16 MiB。不要合并标准错误流，勿传普通文本格式、分支头或 porcelain v2。
- `limit` 为 0 到 1000 的整数，默认 20。设为 0 时只统计数量。`limit` 约束返回的记录数，长路径仍可能占用较多字节。模块会检查并统计整个输入，包括未展示的记录。
- 输入类型错误抛出 `TypeError`，超出输入或条数范围抛出 `RangeError`。不支持的状态码、空路径、缺少 NUL 结束符或重命名、复制缺少原路径时抛出 `SyntaxError`，不会返回局部摘要。

## 字段

| 字段 | 含义 |
| --- | --- |
| `total` | Git 输出的状态记录总数。目录、重命名、复制各算一条 |
| `staged`、`unstaged` | 已暂存和工作区变动的记录数。两栏都变化时分别计入，例如 `MM`、`RM` |
| `conflicts` | 未合并记录 `DD`、`AU`、`UD`、`UA`、`DU`、`AA`、`UU`，单独计数，不计入前两栏 |
| `untracked`、`ignored` | `??` 和 `!!` 的记录数。默认 Git 可能合并未跟踪目录，使用 `--ignored` 才会列出忽略项 |
| `renamed`、`copied` | Git 已识别的重命名和复制，按记录计数，可能同时计入暂存或工作区变动 |
| `truncated` | 记录总数大于 `limit`。此字段只说明摘要省略了部分条目 |
| `entries` | 按 Git 原顺序保留的 `[XY, path]`，重命名和复制为 `[XY, path, from]`，先目标再来源 |

`XY` 保留两列空格。porcelain v1 会把子模块的变动归为 `M`，仅凭这份输出无法细分子模块内的变动。各分类可能重叠，不能相加推算 `total`。

路径按 NUL 分隔，保留空格、换行、引号、反斜杠及字面 ` -> `。有效 UTF-8 路径返回字符串，其余路径逐个返回 `{"base64":"..."}`，可用 `Buffer.from(value.base64, 'base64')` 还原。向 Agent 传递时使用 JSON 序列化，路径作为数据处理。

## 验证与体积

在源码根目录运行 `node scripts/test-git-status.mjs`。追加解包后的 `runanvil` 或 `runanvil.exe` 路径可改测包内模块。两种方式都只使用自造样本，不需要系统 Git。

Windows x64、Git 2.53.0.windows.2、Node.js 24.16.0 下另用独立临时仓库核对。混合样本包含七种冲突、复制、重命名后编辑、意向添加、普通变动、脏子模块、未跟踪项和忽略项。大样本额外创建 1000 个未跟踪文件。下表比较原始 stdout 和 `JSON.stringify` 的 UTF-8 字节数，不含协议封装。

| Git 状态样本 | 原始字节 | 默认前 20 条摘要字节 | 仅统计字节 |
| --- | ---: | ---: | ---: |
| `--ignored`，15 条 | 247 | 470 | 129 |
| `--ignored -uall`，1015 条 | 36152 | 725 | 134 |

短列表的 JSON 字段会增加体积。大列表主要靠省略明细减少传输量，实际效果取决于路径长度、记录数和上限。该测量不代表 Git 执行耗时或模型 token 数。
