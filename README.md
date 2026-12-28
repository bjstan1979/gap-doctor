# Gap Doctor

独立的 Gap 会话分析工具。无参数运行 `gap-doctor` 打开全屏 TUI。浏览、统计、比较和保存本地报告不需要安装 Gap，也不会启动模型。

## 交互

| 按键 | 操作 |
|---|---|
| ↑ ↓ 或 j k | 选择会话、报告或模型 |
| Enter | 保存本地会话报告，或确认模型选择 |
| c | 合并分析最近五份会话，只在本地执行 |
| a / Shift+A | 将当前会话或最近五份会话的脱敏证据发送给审核模型 |
| m | 通过 Gap 查询 CodeBuddy、Codex 和自定义模型目录 |
| h | 浏览已保存的报告 |
| PgUp / PgDn | 滚动分析详情 |
| r / Esc | 刷新并返回会话列表 |
| q | 退出 |

## 命令行

```sh
cargo build --locked --release
gap-doctor sessions
gap-doctor audit --last 5
gap-doctor audit --session my-session
gap-doctor models
gap-doctor model sudocode/gpt-6.2-sol
gap-doctor audit --last 3 --review --ask '比较工具重试及缓存用量'
gap-doctor reports
gap-doctor reports UUID
```

默认分析最新一份会话。最近 N 份按修改时间跨工作区选择，最多 50 份。指定会话需要唯一的文件名（去掉 .jsonl）。同名会话可在 TUI 中按工作区选择。每份会话上限 64 MiB，单次分析上限为 50,000 条证据。损坏的中间批次会被拒绝，未提交的尾部批次会被跳过。原始会话保持只读。

Linux 默认从 `~/.gap-harness/sessions` 读取，Windows 默认从 exe 旁的 `.gap-harness/sessions` 读取。`GAP_HOME` 指向包含 .gap-harness 的目录。报告和模型配置写入 `~/.gap-doctor`，Windows 使用 exe 旁的 .gap-doctor。用 `GAP_DOCTOR_HOME` 可指定独立数据目录。未选择模型时兼容读取已有 .gap-harness/doctor.json。不会修改主模型配置。

## 调查边界

仅查询模型目录和显式远程审核需要兼容的 gap-harness。程序从同目录或 PATH 中寻找，亦可用 `GAP_HARNESS_BIN` 指定可信的可执行文件。通过已有的 auth.json 和 providers.json 复用认证，刷新 OAuth 令牌仍由 Gap 处理。模型目录可用性取决于连接和授权。

审核在临时工作区通过 `--no-tools --max-requests 1` 发起单轮调查。程序只摘取事件类型、匿名编号、计数和状态，时间线过长时提供代表性事件并注明省略数量。用户明确提供的 --ask 问题会原样发送。原始提示、命令、工作区路径和工具输出不会被摘入证据。模型失败仍保存本地报告。使用旧版不支持 --no-tools 的 Gap 会停止审核。

本地检查包括工具结果计数和缓存量越界。统计差异需要结合版本和计量口径核实。缺少逐请求数据时无法反推缓存断点。模型分析不能替代任务验收。此版本不监控正在执行的进程、不自动审核、不应用源码补丁。

## 开发

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

独立仓库不引用 Gap 的源码或编译目录。会话读取与统计从 MIT 授权的 gap-harness 项目抽取，沿用其许可。旧版隔离修复和补丁实验保存在原项目本地归档分支 archive/doctor-integrated-1798445639。
