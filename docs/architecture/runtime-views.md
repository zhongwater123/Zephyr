---
{"documentType":"runtime-view","viewStatus":"current","sourceRevision":"b5929f21cee3329d80e732a3fa2ed86ff6035f5c","worktreeState":"dirty","changedPaths":["src-tauri/src/config.rs","src-tauri/src/commands/config.rs","src-tauri/src/shortcut_manager","src-tauri/src/voice_controller","src-tauri/src/voice_trigger.rs","src-tauri/src/state.rs","src-tauri/src/overlay.rs","src/app/AppShellV2.tsx","src/features/shortcut","src/features/settings","src/preinput","docs/architecture/runtime-views.md"],"reviewStatus":"stale","reviewedAt":"2026-08-28","knownDeviations":["源码快照早于当前 main；等待收口者基于合并后的 clean revision 完成语义复核"]}
---

# 运行时与部署视图

## 使用范围与源码核对入口

本页的整体复核状态仍为 `stale`。下方“智能成稿交付链路”局部核对到源码 `98af260f2336b2be2dbd0aafae74eac992dd19e3`（2026-09-23）；其余录音、快捷键、配置和部署图保留为可展开的历史导航。局部源码核对不升级本页为 `reviewed`，也不证明 Windows 目标环境验收通过。

| 要判断的行为 | 源码入口与核对范围 |
| --- | --- |
| Fast、润色失败兜底与最终交付意图 | [finalize workflow](../../src-tauri/src/voice_controller/workflow/finalize.rs)：冻结 final、选择输出、申请提交授权、处理回执 |
| 实际选择哪种交付方式 | [DeliveryService](../../src-tauri/src/delivery.rs)：SmartDictation 请求 ClipboardPaste，Legacy 才沿用 requested mode |
| helper 调用、串行化与安全降级 | [ClipboardTransactionService](../../src-tauri/src/clipboard_transaction.rs)：自检、事务锁、三态仲裁、恢复及受限单行 Unicode 回退 |
| Pending 是否重新润色或自动重试 | [pending workflow](../../src-tauri/src/voice_controller/workflow/pending.rs)：使用保留文本与 intent/provenance，由用户主动交付 |

产品完成判断见[智能成稿验证状态](../features/smart-dictation.md#验证状态)。`Submitted` 是输入事件提交回执，不证明目标应用内部的编辑控件已插入文字；[浏览器输入缺陷 #13](https://github.com/zhongwater123/Zephyr/issues/13)仍需目标环境验证。

## 智能成稿交付链路

[component:backend.services] [component:backend.delivery] [component:backend.voice-controller]

```mermaid
sequenceDiagram
    participant FIN as Finalize workflow
    participant LLM as Text processor
    participant ACT as Voice Actor
    participant DEL as DeliveryService
    participant TX as ClipboardTransactionService
    participant HELP as Paste helper
    participant STORE as History / Pending
    opt 首次进入录音
        ACT->>TX: 异步自检，不传入目标或文本
        TX->>HELP: SelfCheck
    end
    opt Fast 等待最后一个 ASR final
        FIN->>TX: 预启动本次会话的 helper，保持 stdin 为空
    end
    FIN->>FIN: 冻结完整 ASR final
    alt Fast
        FIN->>FIN: 保留原文 / asr_direct
    else 三档润色
        FIN->>TX: 预启动本次会话的 helper，保持 stdin 为空
        FIN->>FIN: 首次校验内置 Prompt 并复用，目录来源每次重新校验
        FIN->>LLM: 冻结原文与处理计划
        LLM->>LLM: 按用途核验授权，读取部署凭据或异步等待系统凭据
        Note over LLM: 系统读取期间并行组装请求，返回后复核授权。HTTP 状态非 200 时无需等待正文。
        LLM-->>FIN: 最终文本或处理错误
        FIN->>FIN: 非取消错误选择原文 / asr_fallback
    end
    FIN->>DEL: 校验文本与原目标
    FIN->>ACT: ReadyToInject
    ACT-->>FIN: 授权或取消
    opt 校验通过且获准提交
        FIN->>DEL: inject_with_intent(SmartDictation)
        DEL->>TX: ClipboardPaste 请求
        TX->>TX: 取得事务锁并确认自检通过
        TX->>HELP: Deliver
        Note over HELP: 剪贴板路径先加密保存原内容，覆盖前在锁内复核序号与目标，提交前再复核目标
        HELP-->>TX: 阶段事件，观察到 paste_submitted 时单独计时
        HELP-->>TX: 终态回执
        TX-->>DEL: 提交状态与恢复状态
        DEL-->>FIN: 回执或错误
        alt Submitted
            FIN->>STORE: 按策略提交历史与 provenance
            STORE-->>FIN: 写入成功、失败或按策略跳过
            Note over FIN,STORE: 写入成功且开启自动整理时，后台检查可学习记录数量。会话结束无需等待整理。
        else NotSubmitted 或错误
            FIN->>STORE: Pending / Retryable
        else Unknown
            FIN->>STORE: Pending / MayHaveBeenSubmitted
            Note over FIN,STORE: 禁止自动重放，由用户检查目标
        end
    end
```

Windows 首次进入录音时异步自检，使用空快照和消息窗口，不读取剪贴板。交付仍须在同一事务锁下确认自检成功。在等待 ASR final（Fast）或润色结果（其余三档）时，当前会话可提前启动一个进程。进程在标准输入上等待，不持有事务锁，也没有目标或正文。取消、校验失败、授权被拒或空等 3 秒后关闭标准输入，未收到请求的进程直接退出。预启动过期后，交付按需启动新进程。正式请求仍有独立的 3 秒超时。

Finalize 在申请授权前及收到授权回执后检查取消，只有通过授权和取消检查才提交交付请求。捕获明确失败且尚未写入剪贴板时，单行文本才可能通过 helper 改走 Unicode。helper 无法启动时没有独立进程内回退。恢复失败或被并发复制打断不意味着可以再次输入。

首次交付和用户主动重投共用一个按需打开的历史写连接。每条历史独立提交，写入失败时丢弃连接，不重放该条记录。数据库继续采用 WAL、NORMAL 同步和 3 秒忙等待，写连接在事务提交后请求被动检查点。历史编辑、删除、清空、关闭历史或应用退出时释放空闲写连接。提交回执只表明输入事件已提交，无法确认编辑器显示时间。

Windows helper 在覆盖前发现剪贴板序号变化或不可确认时，以 `clipboard_changed` 进入待处理区，不自动改走 Unicode。初次编码超过 4 KiB 的快照将原数据一次写入 `.ztxn`，后续阶段原子更新与原快照摘要绑定的 `.zstage`。两个文件都由 DPAPI 保护。小快照沿用单文件更新。恢复需要匹配的事务、序号、标记和载荷摘要，缺失或损坏的阶段记录不能授权恢复大快照。正常提交后的 500 ms 仍用于保留载荷。

<details>
<summary>历史全链路视图：录音、快捷键、Pending、配置、部署与异常恢复（尚未整体复核）</summary>


## 语音输入主链路

[component:backend.shortcut] [component:backend.voice-controller] [component:backend.streaming] [component:frontend.overlay] [component:backend.delivery]

```mermaid
sequenceDiagram
    actor User as 用户
    participant HK as Shortcut Adapter
    participant VC as Voice Actor
    participant RT as Actor-owned VoiceRuntime
    participant START as Start Workflow
    participant AUD as AudioSessionActor
    participant WIN as Windows Target Adapter
    participant ASR as Streaming ASR
    participant PRE as Presenter / Overlay
    participant FIN as Finalize Workflow
    participant DEL as DeliveryService
    participant APP as 目标应用
    participant DB as History / Hotwords

    User->>HK: Pressed
    HK->>HK: 读取权威模式并创建 ActivationId
    alt Hold
        HK->>HK: 固化 PushToTalk
    else Toggle
        HK->>HK: 固化 PressToToggle
    end
    HK->>VC: VoiceTriggerPort.begin(activation)
    VC->>RT: reducer 接受 Activation / Starting / 固定 config revision
    VC-->>HK: BeginReceipt -> Accepted(completion)/Rejected
    VC->>PRE: begin + Starting
    VC->>START: StartJob(sessionId, config snapshot)
    START->>WIN: 捕获 HWND/PID/创建时间/EXE
    START->>AUD: Start(sessionId, 200ms, data capacity=32)
    Note over AUD: AudioSessionActor mailbox 容量 4，每次录音独占一个新设备流
    AUD-->>START: AudioStreamInfo / error
    START->>START: 成功且未取消时，按本次配置构造 Provider 和延迟读取热词的任务
    START-->>VC: StartFinished(sessionId, PreparedSession)
    VC->>ASR: 校验当前会话后启动 Provider task
    VC->>RT: reducer -> Recording
    VC->>PRE: Recording + 模式化结束提示
    par 建立连接
        ASR->>ASR: 并行准备系统信任证书和 TCP 连接，随后完成 TLS 与 WebSocket 握手
    and 启用热词时
        ASR->>DB: 后台只读查询已提交的热词和本次目标应用上下文
        DB-->>ASR: 会话提示，读取失败时为空
    end
    ASR->>ASR: 连接和提示就绪后发送首个配置请求
    loop 录音期间
        AUD->>ASR: PCM chunk（有界背压）
        ASR-->>PRE: PresentationEvent（非权威字符进度）
    end
    alt Hold
        User->>HK: Released
    else Toggle
        User->>HK: 第二次 Pressed
    end
    HK->>VC: VoiceTriggerPort.finish(same ActivationId)
    alt 仍在 Starting
        VC->>RT: 清除当前会话并回到 Idle
        VC->>START: cancel token
        VC->>AUD: Cancel(sessionId)
        Note over VC,AUD: 迟到 StartFinished 被丢弃并再次请求取消；不进入 ASR 或 Delivery
    else Recording
        VC->>RT: reducer -> Stopping
        VC->>VC: 关闭本会话的音频入口并记录结束时间
        VC->>AUD: Stop(sessionId)
    end
    opt 已进入 Stopping
        AUD->>ASR: 分离回调缓冲区，发送本次剩余 PCM 和结束标记
        AUD-->>VC: AudioStopped(sessionId, duration)
        Note over AUD: 在阻塞线程池释放设备，完成后才可打开下一条流
        VC->>RT: reducer -> Transcribing
        VC->>FIN: move FinalizationJob（不含 Runtime）
        FIN->>ASR: 等待 final（有超时与取消）
        Note over ASR: 有界队列按顺序处理数据帧与断线。已确认分句仅用于预览，尾包发送后才接受完整定稿。
        ASR-->>FIN: 非空结束包中的完整文本，空结束包返回 NoSpeech
        FIN->>DEL: validate(text, captured target)
        DEL->>WIN: 复验身份 + 当前前台 HWND
        alt 目标和文本有效
            FIN->>VC: ReadyToInject(sessionId)
            VC->>RT: 校验当前 session / enabled / cancellation
            VC-->>FIN: authorize + Pasting
            DEL->>APP: Unicode SendInput 或显式兼容模式
            APP-->>DEL: 注入成功
            DEL->>DB: 按策略写入历史，成功后按配置异步检查热词批次
            FIN->>VC: FinalizationFinished(Delivered)
            VC->>RT: metrics + complete
        else 目标变化、文本无效或注入失败
            DEL-->>FIN: delivery failure
            FIN->>VC: FinalizationFinished(Pending/Failed)
            VC->>RT: Pending（内存，5 条，TTL 10 分钟）+ complete/error
            Note over APP,DB: 不写目标应用、不写历史、不学习热词
        end
    end
    VC->>PRE: hide current session
    VC-->>HK: completion（所有正常结束、取消、超时、失败、禁用或关闭）
    HK->>HK: 仅按匹配 ActivationId 复位
    Note over VC,FIN: reducer 是唯一控制状态迁移入口；过期结果无副作用
```

以下解释属于本图绑定的历史源码快照。`VoiceRuntime` 只保存 desired state、availability、阶段、当前 Session/Activation、revision、取消状态和指标，不保存 Recorder、Injector、Provider task 或 SessionResources。Runtime 由 Voice Actor mailbox task 按值持有，纯 reducer 产生 Effects；start/finalize/pending 和 Streaming worker 均不能访问 Runtime。Presenter 是唯一 Tauri 状态事件与 Overlay 出口，流式字符数只是展示进度，权威 `VoiceStatusSnapshot` 只由 Actor 发布。

### 快捷键录入与提交

- View status: `current`
- Feature: [FEAT-SHORTCUT-BINDING](../features/shortcut-binding.md)
- Decisions: [ADR-0010](adr/0010-separate-focused-shortcut-editing.md), [ADR-0011](adr/0011-capability-aware-effective-validation.md)
- Validation: `partial`

```mermaid
sequenceDiagram
    actor U as 用户
    participant FE as 有焦点的设置录入
    participant M as ShortcutManager
    participant RT as 全局运行时监听
    participant CFG as 配置存储

    U->>FE: 点击快捷键字段
    FE-->>U: 立即进入录入并显示本地观察到的按键
    FE->>M: 开始编辑（异步）
    M->>RT: 暂停旧绑定触发
    U->>FE: 输入、取消或完成候选
    FE-->>U: 持续显示完整候选或恢复旧显示
    alt 用户取消
        FE->>M: 取消编辑
        M->>RT: 恢复旧绑定
        M-->>FE: 原绑定未变化
    else 提交候选
        FE->>M: 提交候选与预期配置 revision
        M->>M: 校验候选
        M->>RT: 应用候选绑定
        M->>CFG: 以预期 revision 持久化
        alt 运行时与持久化均成功
            M-->>FE: 新绑定已生效或已保存待启用
            FE-->>U: 保留新值并反馈成功
        else 任一步失败
            M->>RT: 恢复权威旧绑定
            M-->>FE: 返回失败与恢复结果
            FE-->>U: 保留失败候选信息并恢复权威显示
        end
    end
```

设置录入负责即时反馈；后端负责校验、运行时应用、持久化和回滚；全局监听器只触发已提交绑定。具体 DOM 状态机、IPC 字段、Hook 恢复和日志排查见[非规范性 Implementation Guide](shortcut-editing.md)。

### 并发与终止条件

- 120 秒 deadline 和匹配当前 Activation 的模式化 finish（Hold 的真实 Released 或 Toggle 的第二次 Pressed）进入相同的幂等 finalize 路径；迟到或其他 Activation 的 finish/cancel 被忽略。
- Starting 阶段收到匹配 finish 时立即从 runtime 移除会话，触发启动取消令牌和 AudioSessionActor cancel，并丢弃迟到的 StartFinished；该路径不进入 ASR、智能成稿或 Delivery。
- 每次启动时重新选择默认输入设备，并在设备协商和启动前后检查取消。音频回调只写入本次录音的缓冲区。结束时不保留跨会话的预录数据，下一次录音也不会复用旧设备流。
- 语音控制器接受停止请求时关闭本次音频入口。已经进入处理的回调可以完成，后续回调不再采纳。录音时长以首次关闭入口的时间为准，停止命令排队和设备释放不计入最短时长判断。音频执行器同时监听会话取消令牌，取消命令因队列满而未入队时仍能释放设备。
- 音频队列 Full、用户取消、provider 拒绝或控制通道失败都会取消当前会话并禁止交付。录音超时和溢出共用一个监视任务，录音结束或取消时退出。停止录音时再次检查是否曾溢出，避免队列排空后误交付。
- 旧 session 的 provider 完成只能记录，不能修改当前状态或产生文本副作用。
- provider final 最长等待路径由 preview 是否存在决定；取消令牌可提前终止等待。
- 每个已接受会话固定开始时的配置 revision、Provider 和注入策略快照；配置变更只影响后续会话。
- `desired_enabled`、Actor availability 与 shortcut health 是三个独立投影；Hook 错误不能把 Actor 改为 Disabled。
- 最后一个 Handle 释放后强 sender 消失，Worker 的 WeakSender 不维持 mailbox；应用退出另外显式 Shutdown Voice Actor，再由其 Shutdown Audio Actor。

## Pending 手动交付

```mermaid
sequenceDiagram
    actor User as 用户
    participant UI as Pending Panel
    participant CMD as Session Command
    participant ACT as VoiceSessionActor
    participant PEND as PendingOutputService
    participant WF as Pending Delivery Workflow
    participant DEL as DeliveryService
    participant WIN as Windows Target Adapter
    participant APP as 原目标应用

    User->>UI: 发送到原窗口
    UI->>CMD: deliver_pending_output(id)
    CMD->>ACT: DeliverPending(id)
    ACT->>ACT: 与 Begin 串行，确认无活动会话
    ACT->>PEND: reserve lease(id)
    ACT->>WF: move lease + immutable config
    WF->>DEL: validate + inject(activate=true)
    DEL->>WIN: 重新验证目标身份
    alt 目标仍有效
        WIN->>APP: 激活原窗口
        DEL->>APP: 按应用策略注入
        WF->>ACT: PendingDeliveryFinished(Delivered, lease)
        ACT->>PEND: complete(lease)
        ACT-->>UI: 成功并移除 Pending
    else 目标失效或注入失败
        WF->>ACT: PendingDeliveryFinished(Retained, lease)
        ACT->>PEND: drop lease / release(id)
        ACT-->>UI: 结构化错误；Pending 保留
    end
```

“复制文本”是用户主动替换剪贴板，不自动恢复，也不自动写历史；“丢弃”只移除内存项。复制、丢弃和重新交付共享同一租约，不能重复消费同一 Pending。

## 配置与凭据事务

[component:backend.commands] [component:backend.services] [component:backend.repositories] [component:storage.local]

```mermaid
sequenceDiagram
    participant UI as Main WebView
    participant CMD as Config Command
    participant NATIVE as NativeConfirmation
    participant CFG as ConfigService
    participant VCS as VoiceControlService
    participant ACT as Voice Actor
    participant HK as ShortcutManager
    participant KEY as CredentialStore
    participant JSON as ConfigRepository

    UI->>CMD: save_config / set_enabled(expectedRevision)
    CMD->>CMD: 验证 window label == main
    opt 自定义 endpoint 首次授权
        CMD->>NATIVE: Windows 原生确认（带父窗口）
        NATIVE-->>CMD: allow / deny
    end
    CMD->>CFG: commit(expectedRevision, next, credentialUpdates)
    CFG->>CFG: 串行化 mutation + revision CAS
    alt revision 冲突
        CFG-->>UI: config_conflict + currentConfig
    else revision 匹配
        CFG->>KEY: 快照并事务式更新
        CFG->>JSON: 临时文件 + flush + sync_all + 原子替换
        alt JSON 保存失败
            CFG->>KEY: 恢复旧快照
            CFG-->>UI: structured storage error
        else 成功
            CFG-->>VCS: committed config + revision
            VCS->>ACT: SetAvailability(desired, committedRevision)
            opt 禁用且存在活动会话
                ACT->>ACT: reducer 拒绝新 Begin + 取消资源
                ACT->>ACT: 音频 Cancel 已进入 Audio Actor 邮箱
            end
            ACT-->>VCS: availability acknowledgment + desiredRevision
            alt Actor 未确认
                VCS-->>UI: voice_reconciliation_failed + committedRevision
                Note over UI,VCS: 配置不回滚；前端保留已提交意图，后续配置操作重试
            else Actor 已确认
                VCS->>HK: 协调 Hook enabled 状态
                alt Hook 安装失败
                    HK-->>ACT: shortcut health error
                    VCS-->>UI: 新配置与新 revision
                    Note over ACT,HK: Actor 仍 Available，其他触发入口不受影响
                else Hook 正常
                    VCS-->>UI: 新配置与新 revision
                end
            end
        end
    end
```

网络测试、录音和热词整理都必须在读取 Keyring 前重新确认 `scheme + host + effective port + purpose` 已授权。

## 部署视图

[component:system.zephyr] [component:platform.windows] [component:storage.local] [component:external.asr] [component:external.hotword-agent]

```mermaid
flowchart LR
    subgraph pc["Deployment Node: Windows 用户会话"]
        exe["gy-typing.exe<br/><small>Tauri + Rust + Tokio</small>"]
        webview["WebView2 Runtime<br/><small>Main + Preinput</small>"]
        cfg[("App config dir<br/>config.json / .bak")]
        db[("App config dir<br/>history.db + WAL")]
        incident[("LocalAppData/gy-typing/incidents<br/>incident.db + artifacts")]
        cred[("Windows Credential Manager")]
        apps["目标桌面应用"]
        exe <--> webview
        exe --> cfg
        exe --> db
        exe --> incident
        exe --> cred
        exe --> apps
    end
    exe -->|"TLS / WSS"| asr["Volcengine-compatible ASR"]
    exe -->|"TLS / HTTPS，可选"| agent["DeepSeek-compatible Agent"]
```

本部署图仅覆盖历史 Windows 路径，未表示当前 macOS bootstrap 或隔离 paste helper；平台状态见 [macOS Dossier](../features/macos-runnable-slice.md)。开发时 Vite 运行在 localhost:1420；生产包只加载本地前端资源。

## 异常恢复旁路

[component:backend.incident-vault] [fact:incident.control-queue-capacity] [fact:incident.audio-queue-capacity] [fact:incident.audio-gap-queue-capacity]

```mermaid
sequenceDiagram
    participant Audio as Audio callback
    participant ASR as ASR queue
    participant Sink as IncidentSink
    participant Gap as Gap marker queue
    participant Vault as Vault OS thread
    participant DB as incident.db/artifacts
    Audio->>ASR: try_send(Bytes clone)
    Audio->>Sink: try_emit(AudioChunk, capacity=64)
    alt audio queue accepted
        Sink-->>Audio: Accepted
    else audio queue full
        Sink->>Gap: push Arc<str> attempt ID, capacity=64
        Sink-->>Audio: Dropped + atomic counter
    end
    Vault->>Gap: drain completeness markers
    Vault->>DB: SQLite WAL events + sequential PCM append
    Note over Audio,ASR: no file, SQLite, JSON, wait, or Vault mutex on the voice path
```

partial checkpoint 最多每 500ms 一次；provider canonical final 在成功终止事件之前单独保存。Writer 在处理 `AttemptEnded` 前先排空 gap 与已接收音频，正常退出最多等待 500ms；writer panic 被自身线程捕获并只更新 health。

新事件、固定状态变更、删除和退出请求都可唤醒写线程。活跃期间、容量超限或维护报错时按秒检查，空闲时按未固定记录和聚合数据的最近到期时间安排维护，最长等待 60 秒。写线程利用数据库已有的会话与序号索引分配下一个事件序号，结束后无需在内存中保留每个会话的计数器。

写线程收到结束事件并排空音频后，先释放本次采集授权，避免收尾报错时迟到的内容再次落盘。成功交付且正式历史提交成功或被策略关闭时，直接删除临时音频并清理其他恢复材料。如果临时音频无法直接删除，仍走封存、建索引和删除流程。正式历史写入失败则保留材料并记录 `history_write_failed`。

失败材料默认保留 7 天，内容无关聚合默认保留 30 天。启动时未结束会话转为 `interrupted`。只有持久化音频子授权的 `.pcm.part` 会封存为 `truncated`，孤儿和未授权文件被删除。panic emergency 合法行导入后移除，坏行或失败行留待重试。

前端 History Dialog 通过独立 `incidentApi` 聚合恢复项。复制与导出按指定 ID 查询，沿用列表的可见性条件。音频以二进制 IPC 转 WAV，Blob URL 在替换和卸载时撤销。默认导出诊断 ZIP 不读取恢复文本、音频文件或普通日志，勾选文本只加入 partial/final，不隐式加入 target app。普通日志选项当前截取最近日志尾部、上限 256KB，并统一脱敏。

</details>
