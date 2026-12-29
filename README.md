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

## 本地诊断（报告 schema 2）

```sh
gap-doctor audit --last 5 --summary       # 中文摘要，仍保存完整 JSON
gap-doctor reports UUID --event 78       # 引用及同会话前后各两条事件
gap-doctor compare BASE_UUID NEW_UUID    # 两份新版单会话报告，后者减前者
```

`diagnosis` 按优先核实（check）、复查（review）、提示（info）排序，每组最多 10 个 refs。编号从 1 起，指向报告 timeline；sequence 是原日志中非空记录顺序，call_ref 指向模型请求事件。会话编号按本次选择顺序而非永久标识。批量审核可用 sessions 核对顺序。旧报告仍可读，比较前须重新审计。运行中、残尾和未配对均是瞬时观察，不等于崩溃。工具错误按 Harness 文本标记分类；验证失败可能发生在写入之后。相同参数按原字符串匹配，不代表重试无意义。诊断不能替代外部验收。

requests、input、output 等取终态遥测总量（可含子代理，缺轮次字段为 null），observed_tools 按日志结果计数，含中断占位。trace 仅统计 root 的非 summary 追踪记录，不等于 HTTP 请求数；P95 使用 elapsed_ms 最近秩。reported_pct 为有效样本缓存总量 / 对应输入总量，显式 0 有效，缺报和越界不纳入。前缀稳定要求可比消息数一致且 changes 为空，不能据此判断上游路由。比较时请核对状态、样本覆盖及任务是否一致。

此版本不监控正在执行的进程、不自动审核、不应用源码补丁。

## 开发

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

独立仓库不引用 Gap 的源码或编译目录。会话读取与统计从 MIT 授权的 gap-harness 项目抽取，沿用其许可。旧版隔离修复和补丁实验保存在原项目本地归档分支 archive/doctor-integrated-1798445639。
