# RunAnvil

RunAnvil 聚合 Windows Coreutils 和 fastsh 的命令，面向本机用户、脚本与 Agent。一个入口提供原样 argv、有限的 POSIX 脚本、机器能力查询和本地 stdio。当前首版独立验证目标为 Windows x64。

```powershell
cargo build --release --locked
.\target\release\runanvil.exe capabilities
.\target\release\runanvil.exe exec -- echo "hello RunAnvil"
```

安装组件后可运行下列命令。详细的本机构建、固化资产和测试方法见[组件来源与分发](docs/03-组件来源与分发.md)。

```powershell
runanvil exec -- find . -name '*.txt' -printf '%f\n'
runanvil run -- "grep ERROR notes.txt | wc -l"
```

- `exec` 进 Coreutils 或 fastsh 的明确注册路由。纯文本 `echo`、无参数 `true`/`false` 可在进程内执行。
- `run` 调用固定版本 fastsh 的 POSIX 子集。复合命令按该方言解释。
- `serve stdio` 面向宿主。`serve mcp` 面向通用 Agent。机器接口默认只供发现。启用执行需经信任的本地客户端显式启动并指定根目录。

Windows 宿主可使用 `exec --host-supervised` 将执行接入已有 Job 和输出流。这个入口供 MiWork 等宿主使用。普通本地脚本继续用 `exec` 或 `run`。

执行使用当前账户的权限。根目录约束工作目录与 fastsh 自身的内建操作，OS 文件和外部进程隔离由宿主提供。

[文档中心](docs/README.md) · [v1 命令和协议](docs/02-接口合同.md) · [实施计划](docs/04-实施计划.md)
