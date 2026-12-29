# Gap Doctor

独立的 Gap 会话分析工具。无参数运行 `gap-doctor` 打开全屏 TUI。浏览、统计、比较和保存本地报告不需要安装 Gap，也不会启动模型。

## 会话与报告

左栏取会话开头的首条用户请求作为标题，显示最近修改时间、项目名。标题仅在本机展示，不写入审核证据。✓ 表示有模型审核；切回会话或重启自动查看最近一次成功的单会话审核，无单独审核时回看联合报告。日志变化会标记旧报告。右栏优先渲染 Markdown，按 h 查看历史版本。

审核结果、事件与会话关联事务写入数据目录下的 `doctor.sqlite3`，不生成报告 JSON 文件。旧 `reports/*.json` 自动导入一次，原件保留；单会话旧审核须唯一匹配完整时间线和概览才自动关联。CLI 继续以 JSON 输出，旧报告编号不变。

## 执行证据

本地审核识别 `.newText`、失效草稿、范围重叠、导出后查找失败，以及工具未报错但输出含 Rust 测试失败或 PTY 超时的冲突。`signals` 是输出特征，不代表验收通过；`recheck_of` 是同轮去掉管道后再次运行相同命令的候选，`follow_up` 是同轮最近 16 个事件内同路径集合的再次编辑，不证明修复。测试数是单次输出中的通过次数，不跨运行累加。摘要展示最近 24 条特征记录。

仅从匹配已知任务 ID 的标准后台通知提取匿名状态和退出信息，通知不是可信签名。不会发送通知正文、原始路径或命令。新提取的事件会改变新报告的 ref；跨版本请按原日志序号对照。旧快照保持不变，证据投影变化时增量审核回退完整审核。`gap-doctor audit --summary` 可先本地查看，不调用模型。

### 失败恢复与用户反馈

`analysis[].outcomes` 和脱敏概览分别统计未配对工具、待返回调用、未见终态的后台任务（取消也算终态）。同一后台任务只采样一次非空终态尾部；Release TUI 的 PASS 行是观察值，不是完整验收。

恢复率按已恢复链 / 已识别失败链计算，分母为零时未知。按相同命令或近似测试范围分组，不把普通后续操作当恢复。展示最近 8 条链，每条保留首次和最近 5 次观测；reads/writes 是区间内搜索读取与写入次数，不证明相关性。步数和 Token 从首次失败之后至恢复观测，可能包含并行工作；时间用日志时间差，逐步用量未完全对齐时 Token 未知，不能跨链相加。

最近 16 条用户反馈保留日志序号、固定类别（如可读性、性能）、规则依据、置信度与关联 ref，不保留原文。显式新任务重置此前测试与 Release 线索；反馈后的编辑和复验只查到下一条用户消息，编辑自带验证可共用同一 ref。需求变化、缺陷返工候选和中断续跑是时序推测，不证明同一目标、修复或满意。审核优先分别评估工程执行、验证结果和用户目标；旧版反馈报告不作为增量基线。

### 后续验证

`signals.transition` 记录异常和后续操作的关联。仅对简单的 `set -e` 顺序命令或纯 `&&` 链，识别 CLI 导出、同目标 `grep -l` 和后续 Git 阶段。需要输出两次匹配路径，且工具无报错；同轮最近 16 个事件内若出现过导出检查异常，标记部分复核，不认定验证了原 TUI 文件。复杂控制流不推断逐段成功，也不执行日志命令。后台观测之间的编辑/写入计数仅为版本风险提示，不包含所有可能的写入，不能判断进程实际读到的版本。

## 测试、收尾与交付

`audit --summary`、TUI 和 Markdown 分开显示运行状态、末轮是否观测到不带工具的收尾正文、测试摘要和外部验收。`analysis[].delivery` 统计首次/末次 OK 后的助手步数（不等于请求数或浪费）、同命令组从 OK 转失败次数、测试数下降样例（最多 8 条）。按命令文本近似分组，不证明版本和测试范围一致。最后一个摘要不代表整套通过。识别 unittest、pytest、Cargo、Go test 和 Node 原生测试运行器常见文本输出；截断、彩色输出、脚本包装和自定义格式可能漏判，打印历史输出也可能误报。每条工具结果至多保留 32 条摘要，次数不等于唯一测试数。

```sh
gap-doctor audit --session SESSION_ID --acceptance 16/16 --summary
```

仅显式传入独立验收通过数/总数，绑定本次单会话快照，不自动读取其他文件、不随下一次审核继承。不可与 `--incremental` 合用；使用 `--review` 时计数会随脱敏概览发给模型。未提供则标为未知，不推断交付成功。旧版或包含外部验收的审核不作为增量基线。

时间统计仅用同轮日志时间戳：单工具助手事件到对应结果、最后工具结果到下次助手事件。`buckets_ms` 依次为 <100、100–999、1000–9999、≥10000 ms；缺失或倒序不计入样本。两类间隔不是工具内部计时或模型推理时间，不包含所有等待。

## 审核用量

完成提示显示本次审核 Token，复用报告时本次为 0。详情、CLI 摘要和导出的 Markdown 显示生成该报告时的用量（`review.usage`），与被审核会话的 Token 分开。总量为输入加输出，缓存已包含在输入中，有正数时单列；缺失计数显示未知。用量不是账单，失败或取消的请求可能没有返回统计。

## 后台审核

审核快捷键仅使用 F2、F3、F4，避免输入法切换时误提交。

审核时可切换会话、滚动、查看历史或启动另一份审核。每个 TUI 最多同时运行两个审核任务；同一会话不能重复提交，联合审核占用所有参与会话。任务使用启动时选定的模型。切换会话后，完成提示不会替换当前详情，按 `h` 查看结果。

在会话页按 `x` 取消选中会话参与的整个审核，退出时取消未提交的审核。已经进入写库阶段的结果会保留。取消本地进程不能撤回已发送的请求，也不保证远端停止计费。

## 增量审核

`F2` 或 `gap-doctor audit --session ID --review --incremental` 首次完整审核，同一审核模型下会话未变则复用成功报告。连续追加时，向同一模型发送上一版标准审核正文、累计脱敏概览与新增事件，要求复核旧问题并生成可独立阅读的新版本。不会发送旧会话原文。增量是模型输入优化，本地仍解析完整日志。事件包有上限，省略数见 `review.omitted_rows`。`review.base` 指向基线报告，`review.delta` 为本次变化。旧版未经标记的历史报告不作为增量正文来源。切换模型、回滚、前缀不匹配、定制问题、上次正文超过 32 KB 等情况下重新完整审核；未提交残尾会暂停增量审核。`--ask` 只能用完整审核。会话页导出过期报告时按 1 导出最新本地诊断、2 导出原快照、3 审核后导出。

## 交接报告

会话或历史页按 Enter 导出当前报告至数据目录的 `exports/`，顶部显示完整路径。未审核时会先生成本地诊断。已有模型审核时会包含审核原文，联合报告涉及多个会话，外发前请核对内容。只需发送 `.md` 文件，不用发送数据库。可用 `gap-doctor export 报告ID -o ./诊断.md` 自选路径，附加 `--local-only` 排除模型正文。仅本地 Agent 需要结构化明细时，可直接执行 `gap-doctor reports 报告ID`。

## 交互

| 按键 | 操作 |
|---|---|
| ↑ ↓ 或 j k | 选择会话、报告或模型 |
| Enter | 导出当前报告为独立 Markdown 文件，或确认模型选择 |
| c | 合并分析最近五份会话，只在本地执行 |
| F2 / F3 | 当前会话增量审核 / 强制完整审核 |
| v | 当前会话的审核版本，最新在前 |
| F4 | 联合审核最近五份会话 |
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
gap-doctor audit --last 5 --summary       # 中文摘要，完整报告写入 SQLite
gap-doctor reports UUID --event 78       # 引用及同会话前后各两条事件
gap-doctor compare BASE_UUID NEW_UUID    # 两份新版单会话报告，后者减前者
```

`diagnosis` 按优先核实（check）、复查（review）、提示（info）排序，每组最多 10 个 refs。编号从 1 起，指向报告 timeline；sequence 是原日志中非空记录顺序，call_ref 指向模型请求事件。会话编号按本次选择顺序而非永久标识。批量审核可用 sessions 核对顺序。旧报告仍可读，比较前须重新审计。运行中、残尾和未配对均是瞬时观察，不等于崩溃。工具错误按 Harness 文本标记分类；验证失败可能发生在写入之后。相同参数按原字符串匹配，不代表重试无意义。诊断不能替代外部验收。

requests、input、output 等取终态遥测总量（可含子代理，缺轮次字段为 null），observed_tools 按日志结果计数，含中断占位。trace 仅统计 root 的非 summary 追踪记录，不等于 HTTP 请求数；P95 使用 elapsed_ms 最近秩。reported_pct 为有效样本缓存总量 / 对应输入总量，显式 0 有效，缺报和越界不纳入。前缀稳定要求可比消息数一致且 changes 为空，不能据此判断上游路由。比较时请核对状态、样本覆盖及任务是否一致。

## 执行分析与资源采样

`gap-doctor audit --summary` 或 TUI 预览展示摘要；完整报告的 `analysis` 数组按 `overview.sessions` 顺序一一对应。旧报告没有此字段，需要重新审核。分析在本地完成，不加入远程审核包；不自动修改会话或应用补丁。

```sh
gap-doctor audit --session SESSION_ID | jq '.analysis[0] | {corrections,repeat_cost,recoveries,compactions}'
gap-doctor reports REPORT_UUID | jq '.analysis[0].steps[] | select(.paired == false)'
gap-doctor monitor --pid 12345 --session SESSION_ID --samples 60 --interval-ms 1000 > samples.jsonl
```

- 执行链：`steps` 按助手消息排序，包含所属启动序号、最近 user 记录序号、调用数、配对结果及随后自动验证的 ref。user 可能是系统生成的通知，验证按时间邻近关联。`corrections` 只关联显式草稿 ID 或同次运行中出错后同工具、相同原始参数的后续调用；`ok` 指工具未报错，不代表目标完成。
- 成本：`repeats` 还包含同次运行同参数重复读写；不把同一并行批次视为先后重试。`repeat_result_bytes` 是重复结果长度，`repeat_cost` 是涉及的模型步骤整步成本，每步只计一次，不是可节省量。只按顺序对齐数量匹配且成功的 root 非摘要追踪，不对缺失数据插值。`covered` 表示三项成本都可得的步骤数。
- 恢复：`recoveries` 从 interrupted 或未结束的 running 到下一次 running，按 turn_id 区分同轮续跑、新轮及未知；`gap_ms` 是两个标记间隔，`first_assistant_ms` 是同轮重启至首条助手记录，均非纯启动耗时。`budget_alerts` 检查额度回退、放宽、超限和恢复后快照缺失；无快照无法证明预算正常。`effect_alerts` 检查结果未知后和同轮恢复后再次出现的同参数调用，不证明实际副作用重复。
- 压缩：`compactions` 检查保留边界、最近移出窗口的 user 文本是否逐字出现，以及压缩后 10 步内的同参数重读和读视图错误。仅对 Key Decisions 和 Inherited Key Decisions 中简单 `- key=value` 记录同摘要冲突、跨摘要变化及缺失数。重读可能是正常刷新，改写、决策更新也可能合理，不等于语义丢失。缺少依据时不能判断自然语言矛盾。
- 资源：`resources.growth` 每 100 条及末条记录已提交字节与相对时间；`doctor_parse_us` 为 Doctor 本地读取解析耗时。`monitor` 仅支持 Linux /proc，独立采样指定 PID 的 RSS、线程、FD 与指定日志大小，输出逐样本及汇总 NDJSON。请自行核实 PID 与会话对应；不含子进程，不跟随重启。历史文件不能恢复过去的内存使用。

## 开发

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

独立仓库不引用 Gap 的源码或编译目录。会话读取与统计从 MIT 授权的 gap-harness 项目抽取，沿用其许可。旧版隔离修复和补丁实验保存在原项目本地归档分支 archive/doctor-integrated-1798445639。
