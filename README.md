# Sorapods

Sorapods 是 Windows 10/11 x64 的 AirPods 托盘助手。你可以查看左右耳和充电仓电量，切换降噪与通透模式，摘下耳机时自动暂停，或在电脑开始播放时自动连接。与 iPhone 自动切换仍属实验功能，默认关闭。

主要适配 Intel AX211 和第一代 AirPods Pro（H1）。其他蓝牙适配器及耳机型号的兼容性尚未确认。发布包自带 .NET 10 x64 运行时，桥接服务仍使用 AirPodsBridge 名称。

## 下载与首次安装

> v0.1.0 更新包使用 Sorapods.exe。升级前请退出旧客户端。新版前端首次启动时会复制旧配置、界面设置和麦克风名称，保留原文件。可用 `scripts\install-shortcut.ps1` 重新创建快捷方式。窗口 × 仅隐藏到托盘，托盘菜单「退出」关闭前端与守护进程，桥接服务继续运行。

> 桥接服务会接管蓝牙适配器，安装和恢复时可能中断蓝牙键鼠。请先准备有线输入设备，并阅读[安装与回滚说明](ARCHITECTURE.md)。

1. 从 [Releases](https://github.com/sorattt/Sorapods/releases/latest) 下载名称以 `win-x64.zip` 结尾的发布包。完整解压到固定目录，保留 `dist` 和 `scripts`。服务注册后请勿移动目录。
2. 如果旧安装包反复弹窗，请关闭旧安装窗口，下载新版并解压到新目录。双击根目录的 **`Install.cmd`** 并允许管理员权限。也可直接双击 **`Sorapods.exe`**，缺少服务时选择“是”进入安装。
3. 首次安装会联网下载并校验 USBip，请按安装向导操作。安装驱动后手动重启，登录同一账号并允许继续安装。如果没有自动继续，再双击 `Install.cmd`。已有 USBip 可跳过驱动安装。新安装的桥接服务位于 `%ProgramFiles%\Sorapods`，已有服务会沿用原路径。
4. 服务启动后会打开客户端。在 Windows 蓝牙设置中配对 AirPods。以后双击 `Sorapods.exe` 并确认管理员提示即可。请保留完整目录，单独复制 EXE 无法运行。

如需交还蓝牙适配器，请在同一目录用管理员 PowerShell 运行 `.\scripts\restore-native.ps1`。

## 使用与维护

[已知问题与验收清单](KNOWN_ISSUES.md) 汇总了自动连接、播放切换及电量显示的 8 项问题，并单独记录短暂断声的排查进度。

1. 新机器请先看 [架构、安装和回滚](ARCHITECTURE.md)。桥接服务会接管蓝牙适配器，安装、恢复和重启服务可能中断其他蓝牙设备。
2. 双击根目录的 `Sorapods.exe`，在 Windows 管理员确认框选择“是”。启动器和 `dist\app\sorapods-winui.exe` 均内嵌 `requireAdministrator`。前端会请求启动已安装的桥接服务，并以相同权限拉起同目录的守护进程。关闭主窗口后仍在托盘运行。启动器还会自动应用 `dist\app-staging` 与 `dist\bridge-staging` 中的待更新包（更新服务包可能短暂中断其他蓝牙连接）。普通权限的登录启动项可能无法自动运行要求管理员权限的应用，本次未更改系统登录设置。
3. 打开「设置 → 快速切换与快捷键」。可开启全局快捷键 `Ctrl+Alt+A` 在连接和断开之间切换。手动断开会阻止播放自动拉回，直到再次主动连接，或耳机离开超过 45 秒后重新出现并唤醒。
4. 守护进程配置和日志分别在 `%LOCALAPPDATA%\Sorapods\config.json` 和 `daemon.log`。日志可能包含蓝牙地址，分享前请脱敏。

从源码构建需要 .NET 10 SDK、Windows 构建工具和 Rust MSVC 工具链。在根目录运行 `cargo test --manifest-path src/daemon/Cargo.toml` 测试守护进程，运行 `.\scripts\build.ps1` 构建桥接服务、守护进程、WinUI 和启动器。构建与安装服务是分开的操作。

## 充电仓电量与提示弹窗

设备页在充电仓百分比下方标明来源。耳机放回盒中时会尝试重新请求状态通知，间隔至少 10 秒。入仓后偶发的 0% 会暂缓至少 2 秒再显示，期间收到新读数就采用新值。若两只耳机都在盒外且耳机未上报仓电量，电脑无法读取盒内实时电量。可开盖并放入一只耳机，观察直报时间是否刷新。

| 显示 | 读数来源 |
| --- | --- |
| 直报 | 当前配对耳机通过 AAP `0x04` 发送的仓电量，附本地时间。断开、明确报告仓不可用或超过 120 秒未收到新仓读数时转为上次读数。 |
| 估算 | 未连接时收到连续一致的 BLE 广播，精度约 10 个百分点。新广播可刷新旧估算。连续 30 秒没有有效更新后回到上次直报，没有直报则显示横线。附近同型号耳机可能干扰估算。 |
| 上次读数 | 最近一次保存的直报，附可用的本地时间。不恢复旧充电标记，不以缓存触发低电量通知。旧版未保存时间时只显示来源。 |

连接卡片和状态消息从当前显示器右下角滑入，停留约 4 秒，按工作区边缘和显示缩放定位。托盘和简短弹窗省略缓存仓电量，估算值带有约等号。

## 与 iPhone 自动切换（实验性）

此功能默认关闭。它沿用已有的蓝牙配对，无需输入 Apple 账户。开启后，守护进程通过 [Windows WSASetService](https://learn.microsoft.com/en-us/windows/win32/bluetooth/bluetooth-and-wsasetservice) 临时发布一条带 Apple 厂商标识的蓝牙 PnP 信息记录。其他附近能查询该服务的蓝牙设备也可能看到它。这不会更改适配器固件或驱动。关闭开关或退出守护进程后撤销记录，耳机可能需要重新连接才会刷新。

### 首次试用

1. 确认同一副 AirPods 已分别与电脑、iPhone 配对，且各自单独播放正常。
2. 在「设置 → 快速切换与快捷键」开启「与 iPhone 自动切换（实验性）」。保留「电脑播放声音时自动拉回耳机」开启，便于从手机切回电脑。所有模式都已移除空闲断开逻辑，旧配置中的 `idle_release_enabled` 不再生效。
3. 若耳机已连接，请在方便时放回充电盒、合盖，再取出佩戴。让 iPhone 正常连接，电脑先保持安静。两个开关都打开时，程序在“两耳仍在充电仓内（含仅开盖）”阶段不会提前抢连；待确认至少一只耳机离仓且未充电后，会让出约 1.2 秒优先窗口给 iPhone 自动回连，随后暂停 BLE 扫描让出 2.4 GHz 射频并以第二主机身份静默补连以建立双连接（若期间耳机放回仓内则取消等待并重武装；若电脑开始播放声音则立即切入连接，不等待 1.2 秒）。没有开盖信号时，连续两次确认有耳机离仓同样会触发。可先用手机播放，再在电脑播放视频，核对预连接期间手机声音是否连续。若已知耳机在附近但预连接失败，仍可由电脑播放触发连接。
4. 保持电脑播放，在手机开始播放媒体。耳机上报另一台设备接管约 300 毫秒后，程序会尝试暂停支持 Windows 系统媒体控制（SMTC）的播放器。比此时间更短的临时音源不会触发媒体暂停，明确的来电事件优先。手机何时开始请求播放权仍由 iOS 和耳机决定。
5. 让电脑暂停约半秒，再点击播放。电脑每 120 毫秒检测一次声音，连续两个有声样本会触发切换尝试。耳机明确报告另一台设备在通话时，程序不发送此请求。两端各暂停 1 分钟再恢复，核对设备仍保持连接。以上时间为软件检测和等待时间，蓝牙重连或系统音频切换需额外时间。
6. 关闭实验开关即可恢复原策略。若仍有切换异常，将耳机放回盒中再取出。不需要卸载桥接服务。

### 手机播放时没有切到耳机

先看 iPhone 的当前音频输出。耳机上报的设备列表里可能同时列出电脑和手机，但手机的第一位状态码为 `00` 时，程序没有手机在线的证据。`01` 表示等待进一步确认。两端均为 `02` 时，日志会出现 `two hosts connected`。这时再看 `source Remote` 判断耳机是否已切到另一台设备。

如果只有电脑在线，先在 iPhone 控制中心的音频输出列表中选择这副 AirPods 并播放，再暂停手机、播放电脑声音，最后直接点手机播放。无需主动断开电脑。排查时应对照本次连接的时间段，旧会话的双向切换记录不能证明当前手机在线。

### 怎么判断是否成功

完成一次电脑 → 手机 → 电脑的播放测试后，在项目根目录运行以下命令。脚本只读最近 3000 行，不回显地址或原始日志。本机 PowerShell 7 已验证可运行。Windows PowerShell 5.1 的当前执行策略会阻止未签名脚本。

```powershell
pwsh -NoProfile -File .\scripts\check-routing.ps1
```

结果按扫描范围内证据最完整的会话汇总。`NONE` 表示没有实验记录，`SDP_FAILURE` 表示设备信息发布或撤销失败，`REGISTRATION_ONLY` 表示还没有双连接证据，`INCONCLUSIVE` 表示证据不全。`DUAL_CONNECTED` 表示确认了双连接，`ONE_WAY` 表示只看到单向变化，`BIDIRECTIONAL` 表示同一次双连接中记录了两个方向的音源变化。即使显示双向，仍需确认耳机确实发声。若有历史测试，可用 `-Tail 500` 缩小范围。

在 PowerShell 中观察切换记录。下面的命令显示实验路由、佩戴状态和默认输出的变化。

```powershell
Get-Content "$env:LOCALAPPDATA\Sorapods\daemon.log" -Tail 150 -Wait | Select-String 'routing:|output:'
```

| 消息 | 含义 |
| --- | --- |
| `preconnect trigger`、`preconnect handshake in … ms` | 电脑在确认耳机出仓并让出约 1.2 秒手机优先窗口后发起连接、完成控制通道握手。握手耗时不包含等待广播与让路窗口的时间，也无法证明已建立双连接。 |
| `PC audible while connected`、`sent PC playback claim` | 已连接时检测到电脑有声、发出接管请求。结合后续 `source Local` 可估算电脑端切换耗时。 |
| `SDP enabled=true` 或 `sent score`、`sent state` | 本机已发布记录或向桥接层发出了初始化数据。仅凭发送成功无法判断耳机是否接受。 |
| `output: ears`、`both in case`、`bud out` | 耳机上报的佩戴和入仓状态。首次收到状态时可能已佩戴一段时间。 |
| `Windows default airpods=…`、`default signal airpods=…` | 默认输出和该设备首次测到的混音信号。后者不能证明用户实际听到声音。 |
| `two hosts connected` | 耳机报告两个已连接的主机，且其中一个地址属于本机。只看到多设备卡片还不足以确认双连接。 |
| `peer pending`、`peer confirmed by audio source` | 前者表示状态表尚未确认双连接。后者表示耳机明确报告该对端正在提供音频，可据此暂停电脑播放。 |
| `source Remote`、`source Local`、`source Idle` | 耳机报告另一台设备、本机或无活动音源。必须同时确认实际听到的声音。 |
| `paused player=true`、`resumed player=true` | Windows 播放器接受了暂停或恢复请求。 |
| `SDP change failed` 或 `SDP unavailable at startup` | 注册或撤销失败，请查看同一行的系统错误。启动时注册失败会暂用普通模式。 |

### 行为与限制

- 电脑从待机恢复时，若桥接仍在启动或离线，程序会暂存通过校验的出仓信号，最长 30 秒。桥接恢复时会重新检查附近状态、连接状态和自动切换设置，并按距离出仓已过时间补足剩余的 1.2 秒手机优先窗口。已放回仓内（无论是否合盖）、手动断开或停用自动切换会取消这次等待。首次预连接因蓝牙设备未就绪而失败时，恢复补连计入同一次尝试，最多补连一次。
- 手机播放或使用麦克风期间，电脑继续记录游戏是否有声。保护结束时，持续的游戏声不会单独触发改选输出。若电脑在此期间发起播放请求，耳机在 2 秒内确认电脑接管后可重新选择耳机。手动切到音响仍优先，耳机输出暂时消失不算手动切走。
- 低延迟模式会改变蓝牙编码，实际换码仍可能短暂断声。程序会等待 200 毫秒合并快速操作。断开请求发出前切回原模式可保留连接，发出后再切换由最后一次设置接手重连。点击手动断开、连接或修复可取消旧任务。
- 游戏建议选择「系统默认」输出。实验切换和电脑播放拉回同时开启时，程序在耳机未连接时记住电脑默认输出。最近 3 秒有声且确认双耳都回仓时，程序尝试提前切回该设备。取出一只后，正在播放或此前由程序切回电脑时，会尝试选回 AirPods。这个操作会改变 Windows 的常规及多媒体默认输出，影响所有跟随默认输出的应用。不会主动设置通信设备、麦克风或音量，也不会要求蓝牙断开。关闭任一开关可停用后续切换，已经选中的输出可在 Windows 中手动调整。
- 只在当前进程内记忆输出。若启动时耳机已经连上，需要等程序在未连接时观察到电脑输出。缺少原设备、两种默认角色不同、当前改选了第三个输出、耳机有多个活动播放端点或系统不支持切换接口时，交给 Windows 处理。耳机麦克风启用或已确认手机正在提供音源时，跳过此次自动改选。
- 游戏可以先开着。检测到附近耳机已唤醒且电脑持续有声时，程序会尝试连接，不要求游戏先暂停。如果应用自己的音量表始终为零，程序会核对同一输出设备的音量表。只有该设备上存在未静音的活跃应用且没有检测到系统提示音干扰时才使用设备读数。日志中的 `meter=Endpoint` 表示采用了该读数。设备音量表反映混音结果，无法精确区分多个同时运行的应用。若游戏锁定了独立输出设备，耳机连上后该游戏仍可能继续使用原输出。
- 双连接期间，电脑与手机同时保持蓝牙连接，耳机一次播放一个音源。暂停不会触发程序断开。预连接仅在电脑无实际声音、未使用耳机麦克风、未手动断开且无连接请求在途时尝试；为避免电脑抢占 Slot #1 导致 iPhone 无法自动回连并在手动接入时触发 `reason 0x14` 踢掉电脑，两耳仍在仓内（即使已开盖）时不再提前预连接，改为在确认取出耳机后等待约 1.2 秒再暂停 BLE 扫描并静默补连。若在等待期间放回充电仓会取消并立即重武装，若电脑开始播放声音则会取消等待并立刻切换连接。蓝牙广播只能作为附近有耳机的提示，电脑始终向已有配对的设备请求连接。Windows 或耳机固件仍可能改变音频输出。
- [smart_routing.rs](src/daemon/src/smart_routing.rs) 在连接时发出 `0x44` 路由信息，只有 `0x2E` 表中本机和另一台设备的状态均为 `02` 才发送 `0x14` 优先列表；单轮未确认切换内最多重试 8 次，每次 `0x0E` 确认切到 `Local` 或 `Remote` 时重置本轮配额。双端均为 `02` 且当前归属手机侧（`Remote`、刚静默双连或 `0x2E` 由手机持 `HOST_PLAYS`）时，守护进程通过桥接命令 `0x2C` 通知 [HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs) 先本地接住 Windows 过早发出的原始 `AVDTP START`，避免在 `AAP Claim` 到达前挂起或触发并发 START 断链；待电脑实际发声先发出 `AAP Claim` 与 `[电脑, 手机]` `0x14` 优先列表，再由 `0x2E` 翻回电脑（或 `60 ms` 后 `claim-wake`）干净发出单次 `AVDTP START`。双端均为 `02` 时，若 `0x2E` 将播放标志（`HOST_PLAYS`，bit 1）明确切给对端（如 `02 03` / `02 05`）且本机无 1 秒内未确认抢权、也不属于刚切到 `Local` 后 1.5 秒内的滞后回包，会立即提前发出 `[手机, 电脑]` 的 `0x14` 优先列表；反过来，电脑在 `Idle` 发出 `Claim` 或 `0x2E` 确认本机拿回 `HOST_PLAYS`（非通话期间）时，也会立即发出 `[电脑, 手机]` 优先列表。若电脑发出 `Claim` 后持续有声却在 `Idle` 停滞超过 1.2 秒，守护进程最多触发一次补救：通过桥接命令 `0x2B` 让 [HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs) 在 Windows 仍在播流且无在途 `Windows AVDTP START` 时透明执行一次 `AVDTP SUSPEND → START`（或 `START`），同时补发 `Claim` 与优先列表，不改动系统默认输出且保留通话保护。根据 `0x0E` 判断音源与通话状态，电脑请求播放权使用控制项 `0x06`。另一台设备可能是 iPad 或其他主机，不能仅凭蓝牙地址确认是 iPhone。
- 手机通话结束或短暂接管（少于 20 秒）后，若耳机报告空闲并持续约 1.5 秒，尝试恢复被程序暂停的同一播放器。电脑已有其他播放或正在使用麦克风时跳过。长时间在手机播放后需要在电脑上主动播放。游戏和部分网页播放器可能不支持 SMTC。
- 实验路由开启时，如果 Windows 因立体声锁定停用了免提，桥接服务会将该耳机的共享路由标记持久化到注册表（关闭实验开关时自动清除），在开机、唤醒或服务重启后虚拟蓝牙适配器就绪时即刻保留免提控制连接并临时发布 Apple PnP SDP 引导记录，待守护进程接管后交回单份 SDP 记录，避免 Windows 先于守护进程自动连上耳机而错过双主机协商；同时“共享设备”卡片仅展示实际已连接的主机（`0x2E` 状态 `02` 或本机无线电），避免将未连接的 `00` 槽位误显示为已共享。若手机已独占耳机，系统断开或耳机主动离线，程序无法保证双连接。完全断开时电脑看不到手机的通话状态。

## 2026-12-14 实验前基线

基线为提交 `eaa3582` 加本次开始时工作区内已有的 15 个修改文件。守护进程清单版本为 `0.1.0`。以下记录源码行为，未核对当时的二进制版本。

| 功能 | 默认行为 |
| --- | --- |
| 播放拉回 | 开启。未连接时，附近耳机的 BLE 状态符合条件，且电脑连续两次检测到实际声音或麦克风活动，就请求连接。轮询间隔约 500 ms，自动连接冷却 20 秒。 |
| 空闲释放 | 关闭。开启后若没有实际声音、媒体播放状态或麦克风活动，约 5 秒后请求断开蓝牙链路。手动连接后从未播放时宽限约 15 秒。 |
| 入耳检测与立体声锁定 | 默认开启。入耳检测可控制媒体暂停和恢复。低延迟模式默认关闭。 |
| 多设备 | 已解析 AAP 的 `0x2E` 连接列表，`0x2B/0x44/0x52` 只作诊断。设备仍在连接列表中不代表正在播放它的音频。 |

电脑释放连接后，iPhone 是否接管由手机和耳机决定。基线不能保证手机播放或来电时自动切换，也没有接入 iCloud。

## 任务记录

每次完成任务后在这里追加日期、改动、验证结果和未验证项。涉及默认值和使用方式的改动同步更新上方说明，保留实验前基线。

### 2026-12-15 缩短出仓佩戴到电脑连上的延迟（预连接寻呼期停扫 BLE + 让路窗缩至 1.2 s + 80 ms 快速接入）

- **上轮实测验证 + 本轮耗时拆解（15:21–15:24 日志）**：
  - 上一轮修复（`0x2C SetPeerAudioHold` + 严格 `WindowsStartPending` 门控 + 自包含发布）**已真机验证通过**：`15:22:15` 建立 `02/02` 双连接后，`15:22:20.523` 电脑首次点击播放音乐由桥接先本地接住 `Windows AVDTP START` → `20.619` WASAPI 仅 `96 ms` 即检出有声 → `20.737` 发 `AAP Claim` + `0x14` → `20.752` `hosts-wake` 发单次 `our AVDTP START` → `21.061` 接收确认（仅丢 24 包，总计 **`0.54 s`**，**0 次扬声器播放、0 次断链**）；随后 2 轮 `电脑 ↔ 手机` 互切也均平稳完成（末轮 `0.89 s`）。
  - 本次“从拿出耳机到电脑连上偏慢”全链路耗时 **`13.23 s`**（`15:22:02.095` → `15:22:15.324`），日志拆解出 3 处可压减的开销：
    1. **静默预连接期间未暂停 BLE 扫描（+5.12 s Page Timeout）**：`AutoAttempt::needs_scan` 仍保留旧版在仓预连接遗留的 `self.passive` 分支（且 [le.rs](src/daemon/src/le.rs) 停扫轮询长达 `500 ms`），导致 Intel AX211 在 Windows 发起 Classic 寻呼（`0x0405`）期间继续占用 2.4 GHz 射频跑 BLE 扫描（`0x2042`），`15:22:04.665` 首次寻呼撞上 `5.12 s` 超时，直到第二次寻呼才在 `200 ms` 内于 `15:22:10.012` 建链。
    2. **手机优先让路窗口 `2500 ms` 偏保守（+1.3 s，并易错过出仓后前 2–3 s 高占空比 Page Scan 窗口）**：Windows 自身 `ks_oneshot` 到 ACL 建链本就需 `~0.7–1.1 s`，改为出仓让路 `1200 ms` 后 ACL 仍稳定落在出仓后 `~1.9–2.3 s`（稳晚于 iPhone `~0.8–1.2 s` 自动回连），同时能命中 AirPods 出仓初期的高占空比寻呼窗。
    3. **建链期 AAP 管道轮询间隔 `250 ms`（本轮浪费 `+237 ms`）**：`15:22:10.012` ACL 已就绪，但 `run_receiver` 睡在 `250 ms` 间隔里直到 `10.249` 才打开 AAP 通道（且 `1167` 日志刷屏）。
- **改动（仅守护进程，桥接服务无需改动）**：
  - **寻呼期间立即暂停 BLE 扫描**（[main.rs](src/daemon/src/main.rs)、[le.rs](src/daemon/src/le.rs)）：`AutoAttempt::needs_scan` 改为 `self.expired(now)`，让被动预连接与主动播放切入在寻呼阶段都将 100% 2.4 GHz 射频让给 Classic Bluetooth 寻呼；同步将 `le::watch_nearby` 启停检查间隔从 `500 ms` 缩至 `100 ms`。
  - **手机优先让路窗口调优至 `1200 ms`**（[main.rs](src/daemon/src/main.rs)）：`PRECONNECT_PHONE_HEAD_START` 从 `2500 ms` 缩至 `1200 ms`，取消检测切片从 `250 ms` 缩至 `100 ms`。
  - **自动建链期 `80 ms` 快速接入与日志收敛**（[main.rs](src/daemon/src/main.rs)、[driver.rs](src/daemon/src/driver.rs)）：`auto_attempt.is_some()` 期间将 `run_receiver` 管道探测间隔从 `250 ms` 缩至 `80 ms`（同时将 `*fails >= 25` 仅限手动连接，自动连接严格以 `5.5 s` 挂钟与 `15 s` 兜底为准，避免 `80 ms × 25 = 2 s` 提前放弃），并按每 15 次收敛重复的 `err=1167` 等待日志。
- **验证与就绪**：`cargo test` **146 项常规测试全部通过、0 失败、0 警告**（2 项环境测试跳过，更新 `automatic_page_pauses_ble_scanning_until_expired` 覆盖主/被动两种寻呼均暂停 BLE 扫描）；`ntpodsd.exe` Release 构建 **0 警告、0 错误**；`git diff --check` 通过。已暂存 `dist\app-staging\ntpodsd.exe`（`3B892E210ABDD131`），未改动桥接服务（`dist\bridge-staging\` 不存在，双击 `NTPods.exe` 仅秒级热替换守护进程不重启蓝牙服务）。尚未在真机实测新出仓建链总耗时与双连接成功率，待用户双击 `NTPods.exe` 热替换后验收。

### 2026-12-15 修复双连接首次电脑播放短暂掉回扬声器（手机归属期拦截原始 AVDTP START + 严控 WindowsStartPending）

- **上轮实测验证 + 本轮根因定位（15:02–15:04 日志）**：
  - 上一轮（禁止在仓抢连 + 出仓让路 `2.5 s`）**已真机验证通过**：`15:02:39` 开盖在仓阶段静默等待、`15:02:40.007` 确认出仓让路 `2500 ms` → `15:02:42.517` 补连 → `15:02:47.675` **首试直接建立 `02/02` 双连接**（`phone=02 03, pc=02 05`）；后续 `15:03:23 → 15:03:28` 双向切换也仅用 **`0.75 s`**（`exiting Sniff Mode` 6 ms 完成 → `our AVDTP START accepted` → `source Local`）。
  - 双连接建立后电脑**首次点击播放音乐**出现约 3 秒扬声器播放的根因由 `15:03:06.208–15:03:11.702` 日志精确还原：
    1. `15:03:06.208` 音乐播放器刚打开输出流，Windows `btha2dp` 即向当前仍归属手机侧（`phone=02 03, pc=02 05`）的 AirPods 直接发出了 `Windows AVDTP START (label=10)`，比守护进程检测到 WASAPI 有声并发出 `AAP Claim`（`15:03:07.088`）早了整整 **880 ms**；AirPods 未在 `AAP Claim` 前应答该 `START`，反而阻塞了 Windows 音频缓冲（令 WASAPI 延迟 `756 ms` 才测到有声）。
    2. 桥接层 [HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs) 在转发 `Windows AVDTP START` 时未等 AirPods 回复 `Accept` 就乐观置 `Streaming = true`，且未跟踪 `WindowsStartPending`。`15:03:08.293` 守护进程触发 `stuck-claim (bounce=true)` 时，桥接误以为流已启动而发出 `our AVDTP SUSPEND (label=3)`，被 AirPods 立刻以 `0x31 BAD_STATE` 拒绝（证实 `SEID 2` 尚未进入 `STREAMING`）；随后 `EndA2dpRestartLocked` 紧接着砸出 `our AVDTP START (label=4)` 与尚未应答的 `Windows AVDTP START (label=10)` 冲突，**7 ms 后**（`15:03:08.312`）AirPods 主动关闭了整个 AVDTP 信令通道 `0x0040/0x0B0C`，导致 Windows 销毁耳机端点（`15:03:09.022 endpoint_active=false`）并回落到笔记本扬声器，直到 `15:03:11.702` 由 `output_route` 重建端点才恢复。
- **改动（桥接 + 守护进程）**：
  - **新增桥接归属提示协议 `0x2C SetPeerAudioHold` 与严格 `WindowsStartPending` 门控**（[Protocol.cs](src/bridge/Protocol.cs)、[Pipes.cs](src/bridge/Pipes.cs)、[Engine.cs](src/bridge/Engine.cs)、[HciProxy.Voice.cs](src/bridge/HciProxy.Voice.cs)、[HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs)）：
    - 当双连接已确认且对端（手机）持有当前音频/优先权（`mode=1`）时，桥接收到 `Windows AVDTP START` 直接本地应答并转入 `PeerA2dpHeld`（Windows 缓冲不再卡顿，WASAPI 立刻出声触发 `AAP Claim`），等守护进程先发 `AAP Claim` 与 `0x14` 优先列表后再由 `RestartA2dp` 干净发出单次 `our AVDTP START`；切回单主机 / 关闭自动拉回 / 开启麦克风 / 管道断开（`mode=0`）时自动释放任何被暂挂的 Windows 流，PC 接管后（`mode=2`）停止拦截后续 `Windows AVDTP START`。
    - 对所有透传的 `Windows AVDTP START`：若处于 Sniff Mode 先发 `0x0804` 唤醒；不再提前置 `Streaming = true`，严格跟踪 `WindowsStartPending` 直到收到 AirPods `Accept (0x02)`（记录 RTT）或 `Reject`/`CLOSE`；在 `WindowsStartPending` 在途期间（最长 `3500 ms`）禁止 `RestartA2dp` 与 `SUSPEND` 回调注入重叠 `SUSPEND`/`START`，彻底杜绝 7 ms AVDTP 断链；同时在 `OwnLabel >= 0` 分支加入 `RoutingA2dpWakeCooldownMs` 去重，避免 `hosts-wake` 与 `claim-wake` 重复入队。
  - **守护进程同步归属状态与顺序化 `claim-wake`**（[driver.rs](src/daemon/src/driver.rs)、[smart_routing.rs](src/daemon/src/smart_routing.rs)、[main.rs](src/daemon/src/main.rs)、[latency_tests.rs](src/daemon/src/smart_routing/latency_tests.rs)）：
    - 新增 `Session::should_hold_windows_start(pull, mic)`、`compute_peer_audio_hold_mode` 与串行去重同步 `sync_peer_audio_hold` / `flush_peer_audio_hold`（在连接建立、`0x0E`/`0x2E`、120 ms 轮询、开关切换、断开及桥接重连时收敛到最新状态）；`Source::Idle` 下发出 `Action::Claim` 后将 `claim-wake` 延后 `60 ms`（若 AirPods 在 ~17 ms 翻 `0x2E` 则 `hosts-wake` 立即先唤醒），确保 `AAP Claim` + `0x14` 始终严格先于 `AVDTP START` 到达 AirPods。
- **验证与就绪**：`AirPodsBridge.Service` Release 自包含发布（`--self-contained true`，并已同步修正 [build.ps1](scripts/build.ps1) 第 109 行防止覆盖掉自包含 `runtimeconfig.json` 导致本地 `hostfxr.dll` 找不到框架）**0 警告、0 错误**；`cargo test` **146 项常规测试全部通过、0 失败、0 警告**（2 项环境测试跳过，新增 `peer_audio_hold_encodes_0x2c_plus_le_mac_and_mode`、Scenario 20 `peer_owned_dual_host_holds_windows_start_until_pc_claims_and_releases_on_single_host` 与 `peer_audio_hold_mode_maps_all_states`）；`ntpodsd.exe` Release 构建 **0 警告、0 错误**；`git diff --check` 通过。已落地 `dist\app\ntpodsd.exe`（`F5AA2589EB5FBBDC`）并重新暂存完整自包含包 `dist\bridge-staging\`（195 文件，`AirPodsBridge.Service.dll` `F3C264AFFCEDB008`），待用户双击 `NTPods.exe` 自动热替换并拉起服务后真机复测“双连接后电脑首次点播音乐”是否全程耳机直出、零扬声器回落。

### 2026-12-15 修复电脑抢先连接导致无法同时双连与手机接入踢掉电脑（禁止在仓抢连 + 出仓让路 2.5 s）

- **上轮实测验证 + 本轮根因定位（14:31–14:34 日志与两天 13 次预连接全量核对）**：
  - 上一轮（Sniff Mode 主动退出 + `MaxOursOutstanding = 2` + `AvdtpAnswerTimeout = 2500 ms` + `Remote` 门控）**已真机验证通过**：`14:32:48` 建立 `02/02` 双连接后，连续完成 2 轮 `电脑 → 手机 → 电脑` 完整往返，切换耗时分别为 `0.77 s` 与 `1.02 s`（含 `14:33:24.600` 从 `448.8 ms` 深度 Sniff 主动退出 → `24.922` Active → `25.622` `our AVDTP START accepted (hex=C207)`，期间平稳丢弃 347 个媒体包），**0 次中途无声、0 次扬声器回落**。
  - 偶发“无法同时双连、电脑先连上后手机手动连就把电脑踢断、放回盒重取即可双连”的根因已由 `14:31:33` 失败样本与 `14:32:39` 成功样本及近两天全部 13 次 `preconnect` 统计 100% 证实：
    1. `14:31:33.221` 仅刚开盖、两耳仍在仓内（`lid_open=true both_in_case=true`），仅 `10 ms` 后 `preconnect.rs` 即触发 `preconnect` 并在 `14:31:33.306`（比真正取出耳机早 `1.14 s`）抢占了 Slot #1（`pc=02 07, phone=00 01`）；iOS 检测到非 iCloud 主机已占住 Slot #1 后不会自动回连，用户于 `14:31:43` 在 iPhone 手动选择耳机触发强制抢占，AirPods 于 `14:31:54.137` 以 `reason 0x14` 踢掉电脑（且随后 `14:32:03` 手动点连接反过来又把手机踢成 `phone=00 01`，证明不能在 `reason 0x14` 后自动反抢）。
    2. 全量统计近两天 13 次预连接：`both_in_case=true` 阶段抢连 4 次中有 **3 次** 抢赢 iPhone 导致单主机与 `reason 0x14`；`both_in_case=false` 0 ms 立即建链 9 次中有 1 次因 2.2 s 过快完成抢赢 iPhone；而让 iPhone 在出仓先完成自动回连、PC 晚约 `2.5 s` 作为 Host #2 补连时，**9/9（100%）直接建立稳定的 `02/02` 双连接**（如 `14:32:39.063` 取出 → `14:32:41.877` PC 补连 → `14:32:48` `phone=02 03, pc=02 05`）。
- **改动（仅守护进程，桥接服务无需变动）**：
  - **禁止在仓抢连与重武装接口**（[preconnect.rs](src/daemon/src/preconnect.rs)）：`Preconnect::observe` 在 `advert.both_in_case == true` 时一律返回 `false`（不再于开盖在仓阶段触发 `Attempt::Lid`），并保持 `lid_was_open = false` 使真正出仓首帧即可触发；新增 `cancel_pending_exit()`（在等待期内放回仓时立即重武装）、`take_deferred_at()` 与 `defer_at()`（保留桥接离线暂存时间戳以便补足手机让路时长）；同时 `observe_for_bridge` 在任意 `both_in_case == true` 时清理暂存。
  - **出仓 2.5 秒手机优先让路窗口与完整取消门控**（[main.rs](src/daemon/src/main.rs)）：新增 `PRECONNECT_PHONE_HEAD_START = 2500 ms`、原子代次 `preconnect_gen` / `preconnect_pending_gen`（`compare_exchange` 无竞态消费）、纯校验函数 `should_fire_delayed_preconnect`、`cancel_delayed_preconnect` 与 `schedule_delayed_preconnect`；出仓静默预连接先让出 `2500 ms`（每 `250 ms` 检查取消），期间若放回仓内自动取消并重武装、若电脑开始播放声音（`SwitchState`）或点击连接/修复/断开/关闭开关则立即取消等待不拖慢主动播放；桥接恢复触发 `take_deferred_at` 时同样补足剩余的手机让路时间；若等待期间桥接离线则自动 `defer_at` 交给桥接恢复继续处理。
  - **回归测试**（[lid_tests.rs](src/daemon/src/preconnect/lid_tests.rs)、[preconnect.rs](src/daemon/src/preconnect.rs)、[main.rs](src/daemon/src/main.rs)）：更新并新增在仓绝不抢连、出仓首帧触发、等待期回仓立即重武装、开盖稳定在仓 3 s 重武装、桥接暂存时间戳恢复以及 `should_fire_delayed_preconnect` 全条件门控测试（注：`dsh-harness` 任务因上游流卡住超过 4 分钟被取消，改由主流程完成测试编写与验收）。
- **验证与就绪**：`cargo test` **143 项常规测试全部通过、0 失败、0 警告**（2 项环境测试跳过）；`ntpodsd.exe` Release 构建 **0 警告、0 错误**；`git diff --check` 通过。已暂存 `dist\app-staging\ntpodsd.exe`（`405DC76BFA2CA42F`），未改动桥接服务（`dist\bridge-staging\` 不存在，双击 `NTPods.exe` 仅热替换 `ntpodsd.exe` 不重启蓝牙服务）。尚未在真机实测多次开盖取出后是否每次均稳定建立 `02/02` 双连接，待用户双击 `NTPods.exe` 热替换后验证。

### 2026-12-15 修复切回电脑中途无声并短暂掉回扬声器（Sniff Mode 唤醒、AVDTP 超时/重试防风暴与 Remote 门控）

- **实测定位（14:01–14:03 日志）**：
  - 上一轮热替换后的双连接建立（`02/02`，UI 正常显示同时连接）、`电脑 → 手机`（自动暂停电脑并切到手机）以及独立硬件读线程全部验证通过：`14:01:57.182`–`14:02:06.249` 期间桥接连续平稳丢弃了 **425 个 Windows AAC 媒体包**，合成 `0x13` 完成事件畅通，未再出现 4 缓冲耗尽。
  - 残留的 `手机 → 电脑` 链路异常（手机已暂停，但电脑先无声 → 回落扬声器约 2.5 s → 再切回耳机正常播放）由 4 个连锁问题共同触发：
    1. **ACL 陷入 448.75 ms 深度 Sniff Mode**：`14:01:57.840`（`PeerA2dpHeld` 丢弃媒体帧 0.66 s 后）控制器通过 `event 0x14` 将链路 `0x100` 置入 Sniff Mode（间隔 `0x02CE` = 718 slots = `448.75 ms`），导致后续每个自发 ACL 包都需等待 1–2 个 Sniff 周期（`449–897 ms`）才能空口确认。
    2. **`MaxOursOutstanding = 1` 引发队头阻塞**：`14:02:04.198` `AAP Claim` 占满唯一自发槽位，把 `AVDTP_START (F00708)` 推迟到 `04.462`（+264 ms）才写入 USB；随后 `04.884` 守护进程发出的 PC 优先 `0x14` 列表又被卡在重发 `AVDTP_START (000708)` 之后，直到 AVDTP 关闭都未能发出。
    3. **`AvdtpAnswerTimeout = 500 ms` 过短叠加重叠重发风暴**：`500 ms` 计时从入队开始而非空口确认开始，`F00708` 写入仅 243 ms（不足 1 个 Sniff 周期）即在 `04.705` 和 `05.205` 连续超时两次、篡改 `OwnLabel` 并向 `deferred` 队列连塞 3 条不同标签的 `AVDTP_START`（`F00708`、`000708`、`100708`）；`05.352` 刚完成第一条立刻紧接着砸出第二条，最终 AirPods 在 `14:02:06.249` 主动发送 L2CAP `0x06` 关闭了 AVDTP 信令通道 `0x0040/0x0B0B`，导致 Windows 卸载耳机端点并回落扬声器，直到 `14:02:09.174` `output_route` 触发 `ks_oneshot_audio` 重建 AVDTP（`0x0045/0x110B`）才恢复耳机出声。
    4. **手机仍在 `Source::Remote` 播流时抢发 `AVDTP_START`**：`14:02:04.199` `Action::Claim` 在手机尚未暂停（早于 `05.332 Source::Idle` 整整 1.13 s）时就立刻发出 `claim-wake`，与手机端的单解码器释放产生冲突。
- **改动**：
  - **桥接主动退出 Sniff Mode 与自适应自发 ACL 额度**（[HciProxy.cs](src/bridge/HciProxy.cs)、[HciProxy.Voice.cs](src/bridge/HciProxy.Voice.cs)）：解析 `HCI_Mode_Change (0x14)` 跟踪 `Link.PowerMode` 并记录 AirPods 链路模式切换；在发送 AAP 路由控制包（`0x14` 优先列表 / `0x09 0x00 0x06` 抢权）、`PeerA2dpHeld` 期间的小 AAP 控制包以及 `RestartA2dp` 唤醒 A2DP 时，若链路处于 Sniff Mode（`PowerMode == 2`）立即通过 `SendOwnCommandLocked` 发送 `HCI_Exit_Sniff_Mode (0x0804)`（500 ms 冷却，其 `Command_Status 0x0F` 由桥接内部吞掉不泄漏给 Windows）；将 `MaxOursOutstanding` 提升至 `2` 并按 `min(2, _aclBuffers / 2)` 自适应上限（本机 4 缓冲 Intel AX211 允许 2 个并发自发包，消除 `Claim`/`0x14`/`AVDTP_START` 队头阻塞同时保留至少 2 个缓冲给 Windows）。
  - **桥接 AVDTP 超时放宽、禁止重叠重试与增强诊断**（[HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs)）：`AvdtpAnswerTimeout` 从 `500 ms` 提升至 `2500 ms`；`MaybeRetryRoutingStartLocked` 改为在收到明确 Reject（如 `BAD_STATE`）后经 `300 ms` 延迟并校验代次（`RetryGeneration`）最多补试 1 次，在 2.5 s 超时后仅当期间收到新的明确唤醒请求（`PendingRoutingStart`）才最多补试 1 次，彻底消除重叠 `AVDTP_START` 风暴；在 `Windows AVDTP START/SUSPEND/CLOSE` 日志补充 `pb` 标志，并记录所有非单包/异常入向 AVDTP 信令帧。
  - **守护进程按 `Remote` 状态门控 A2DP 唤醒**（[smart_routing.rs](src/daemon/src/smart_routing.rs)、[main.rs](src/daemon/src/main.rs)、[latency_tests.rs](src/daemon/src/smart_routing/latency_tests.rs)）：新增 `should_wake_a2dp_on_hosts`（要求 `!remote()`）与 `should_wake_a2dp_on_idle`；`Action::Claim` 在手机仍为 `Remote` 时不再同步触发 `claim-wake`，先让 `AAP Claim`（同步唤醒 Sniff）与 `0x14` 暂停手机，待 `0x0E` 从 `Remote → Idle` 时由 `idle-after-claim` 干净发出单次 `AVDTP_START`（同时若 `0x0E Idle` 早于 `0x2E` 到达也会立即置 `local_handoff = true` 发 `[PC, phone]` 优先列表，保留来电保护）；手机本就 `Idle` 时仍保持 `claim-wake` 即刻唤醒。
- **验证与就绪**：`AirPodsBridge.Service` Release 发布 **0 警告、0 错误**；`dsh-harness` 更新场景 17 并新增场景 19 回归测试，`cargo test` **142 项常规测试全部通过、0 失败**（2 项环境测试跳过）；`ntpodsd.exe` Release 构建通过，`git diff --check` 通过。已暂存 `dist\app-staging\ntpodsd.exe`（`33401B8F733839C9`）与 `dist\bridge-staging\`（`AirPodsBridge.Service.dll` `D151809831388D1D`），根目录 `NTPods.exe`（`9F2DB8F29C9B57F6`）无需重建。尚未在真机完成本轮热替换后的 `手机播放视频 → 电脑点播音乐` 复测，待用户双击 `NTPods.exe` 自动热替换后验证是否消除中途无声与扬声器回落。

### 2026-12-15 修复重启/热替换竞态导致双连接失效（reason 0x14 踢线）与“共享设备”状态过滤

- **实测定位（13:42–13:44 日志，对比 10:49/11:16 日志）**：
  - `ntpods-winui.exe` 与“共享设备”卡片（`MultipointCard`）并未移除；本轮出现“手机和电脑直接断开/重连、UI 看不到同时连接”的直接原因是启动竞态：
    1. `13:42:34.761` 桥接服务热替换完成并进入 `Running`，但 [Program.cs](src/launcher/Program.cs) 随后固定 `Thread.Sleep(3500)`，导致 `ntpods-winui` 直到 `13:42:38`、`ntpodsd` 直到 `13:42:39.660` 才启动；而 Windows 早在 `13:42:35.528` 就向 AirPods 发起自动重连并于 `13:42:37.830` 建链成功（**比 `ntpodsd` 早 1.83 秒**）。
    2. 由于建链时 `ntpodsd` 尚未启动，Apple PnP SDP 记录尚未发布，且桥接 `_routingClients` 仅存内存、重启即清空，桥接在 `13:42:37.833`–`13:42:38.894` 将 AirPods 的免提控制当作普通禁用场景回复 `ERROR` 挂断（`Hands-Free decline`）。AirPods 因此将该条链路识别为非 Apple 单主机连接（`phone flags=00 05, pc flags=02 03`）。
    3. `13:43:31.694` 手机接入时（`phone flags=01 01`），仅 563 ms 后（`13:43:32.257`）AirPods 以 `reason 0x14` 直接踢掉电脑，UI 随即掉回“未连接”并隐藏“共享设备”卡片；5 秒后电脑播音乐触发 `auto-switch` 重新抢回（`13:43:40.059`），表现为“一端连上另一端断开”，且 `13:44:00` 即放回充电仓，上一轮的 `PeerA2dpHeld` / 独立硬件读修复在本次尚未触发过（全过程 0 次 `AirPods AVDTP SUSPEND`）。
  - 同时发现 `13:42:40` 原本 `0x2E` 里的未连接槽位（`phone flags=00`）也会被发往 UI，容易造成单主机与真双主机混淆；且若桥接后续重启或待机唤醒重建虚拟适配器，`ntpodsd` 此前不会重新发布 Apple PnP SDP。
- **改动**：
  - **桥接服务持久化共享路由 + 引导期 Apple PnP SDP**（[ApplePnpSdp.cs](src/bridge/ApplePnpSdp.cs)、[Engine.cs](src/bridge/Engine.cs)、[HciProxy.cs](src/bridge/HciProxy.cs)、[HciProxy.Voice.cs](src/bridge/HciProxy.Voice.cs)、[Pipes.cs](src/bridge/Pipes.cs)）：按设备 MAC 将共享路由标记持久化到 `HKLM\SOFTWARE\AirPodsBridge\Service\SharedRouting`（仅在用户明确关闭实验开关时清除，管道断开仅释放 `PeerA2dpHeld` 不擦除配置），使开机/重启后首条链立即启用免提控制网关不再回 `ERROR`；并在 `Read_BD_ADDR (0x1009)` 完成后且尚无守护进程接管时自动发布引导期 Apple PnP SDP，待 `ntpodsd` 注册自身 SDP 并发送 `SetSharedRouting(true)` 后立即撤回引导句柄避免重复记录。
  - **守护进程 SDP 重试/重建与真实共享列表过滤**（[main.rs](src/daemon/src/main.rs)）：启动时 `bt::find_airpods()` 若遇虚拟适配器刚就绪短暂为空则自动重试（最多 5 s），并打印 `routing: SDP enabled=true (startup)`；追踪 `experimental_routing_wanted`，在启动时无线电未就绪或桥接从非运行状态恢复到 `running`（虚拟蓝牙重建）时自动重试/重发 Apple PnP SDP 并延后发 `SetSharedRouting` 避免误清桥接引导记录；新增 `visible_multipoint_hosts` 过滤，UI“共享设备”卡片仅显示本机及状态为 `02` 的已连接对端（日志仍完整保留原始 `00/01/02` 标志）。
  - **启动器消除 3.5 秒盲等**（[Program.cs](src/launcher/Program.cs)）：将热替换桥接后的固定 `Thread.Sleep(3500)` 改为轮询 `AirPodsBridge.Service` 状态管道（首次收到 `Running` 即放行，通常约 250 ms，上限 1500 ms）。
- **验证与就绪**：`AirPodsBridge.Service` 与 `NTPods.Launcher` Release 构建均 **0 警告、0 错误**；`cargo test` **141 项常规测试全部通过、0 失败**（2 项环境测试跳过，新增 `visible_multipoint_hosts_filters_disconnected_and_pending_peers` 单元测试）；`git diff --check` 通过。已发布根目录 `NTPods.exe`（`9F2DB8F29C9B57F6`），并暂存 `dist\app-staging\ntpodsd.exe`（`50F318726C21BAA5`）及 `dist\bridge-staging\`（`AirPodsBridge.Service.dll` `3526E52A263B7C2A`）。尚未在真机完成本轮热替换后的双连接建立（`02/02`）与双向切换验证（含上一轮 `PeerA2dpHeld` 无声修复的实机验证）。

### 2026-12-15 修复切回电脑时先无声后掉回扬声器（桥接合成完成事件死锁与 AVDTP START 时序修复）

- **实测定位（11:16–11:18 日志）**：
  - `11:16:50.643` 切手机时，桥接成功吸收了 AirPods 发来的 `AVDTP SUSPEND` 并置 `PeerA2dpHeld = true`；`11:17:03.583` 电脑点击播放音乐，手机视频在 `11:17:04.011` 自动暂停。
  - **根因 1（导致“先无声、约 2.5 s 后扬声器播放”）**：[RadioLink.cs](src/bridge/RadioLink.cs) 的 `ReadIn` 在 `_eventPipe`（0x81）与 `_aclIn`（0x82）上直接同步阻塞调用 `WinUsb_ReadPipe`。当 `FilterWindowsAcl` 丢弃 Windows 的 A2DP 媒体包并通过 `CompleteDroppedLocked` 把合成的 `0x13 Number_Of_Completed_Packets` 写入 `_eventsOut` 时，没有任何唤醒机制打断阻塞读；同时 [HciProxy.cs](src/bridge/HciProxy.cs) 的 `FeedEventsLocked` 缺少 `_eventsOut.End()`，也会在偶发真实事件与合成 `0x13` 拼接到同一 USB 中断传输时丢失完成计数。本机 Intel AX211 仅有 **4 个 ACL 缓冲区**（`4 x 1021 bytes`），约 90 ms 后 Windows `bthport.sys` 即认为全部 4 个缓冲区耗尽而冻结 ACL 出流，约 2.5 s 后（`11:17:06.246`）`btha2dp` 超时销毁 AirPods 音频端点（`endpoint_active=false`），系统被迫回落到笔记本扬声器。
  - **根因 2（导致 `our AVDTP START` 连续超时）**：`11:17:03.709` 的首次 `our AVDTP START` 在手机仍处于 `Source::Remote` 时随 `Claim` 同毫秒发出，占住 `OwnLabel` 整整 1 s，导致 `11:17:03.842` 的 `hosts-wake` 被直接丢弃、且 `11:17:04.011` 真正进入 `Idle` 时未再次唤醒，直到 `11:17:04.526` 耳机回弹回手机；此外桥接未跟踪 L2CAP `0x06` 断链，`11:17:06.246` 端点销毁后 `11:17:10.075` 仍向失效通道发送 `START`，且 `AVDTP START/SUSPEND` Reject 错误码误读了第 2 字节（应为第 3 字节 `l2data[3]`）。
- **改动**：
  - **桥接硬件读解耦与事件分帧**（[RadioLink.cs](src/bridge/RadioLink.cs)、[HciProxy.cs](src/bridge/HciProxy.cs)）：为 `_eventPipe`（0x81）与 `_aclIn`（0x82）引入独立的后台硬件读线程（首个 Windows IN URB 时惰性启动，缓冲大小与 Windows URB 对齐，遇非掉线瞬态错误自动重试，取消 URB 时不再调用 `WinUsb_AbortPipe` 避免丢包）；`HciProxy` 新增 `TakeOrWait` / `WakeInWaiters` 并在 `FeedEventsLocked` 补齐 `_eventsOut.End()`、在 `CompleteDroppedLocked` / `AnswerWindowsLocked` / `ForwardInboundPduToWindowsLocked` 后即时唤醒等待线程，让合成 `0x13` 与合成 AVDTP 应答在亚毫秒级送达 Windows，彻底消除 4 缓冲耗尽和端点掉落。
  - **桥接 AVDTP 健壮性与诊断**（[HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs)、[RadioLink.cs](src/bridge/RadioLink.cs)）：跟踪双向 L2CAP `0x06` 关闭事件并清理 `link.Avdtp`；将 `AvdtpAnswerTimeout` 缩短至 `500 ms`、`RoutingA2dpWakeCooldownMs` 缩短至 `150 ms`；在 `OwnLabel >= 0` 时记录 `PendingRoutingStart` 并在超时或拒答后自动使用新 Transaction Label 重试（最多 2 次）；修复 `AVDTP START/SUSPEND` Reject 错误码偏移（`l2data[3]`）并拦截 `General Reject (0x01)`；补充 AVDTP 信令收发十六进制及 `PeerA2dpHeld` 丢包汇总日志。
  - **守护进程唤醒时机**（[smart_routing.rs](src/daemon/src/smart_routing.rs)、[main.rs](src/daemon/src/main.rs)、[latency_tests.rs](src/daemon/src/smart_routing/latency_tests.rs)）：新增 `has_recent_claim` / `is_idle` / `is_local` / `local_plays_only`，在 `0x0E` 从 `Remote → Idle` 且近期有电脑 `Claim` 时立即触发 `idle-after-claim` 唤醒 A2DP，并在 `stuck-claim` 后 `0x2E` 再次翻回 PC 时补发 `hosts-wake`（先发 AAP 抢权再发 A2DP 重启）。
  - **启动器双目录热替换**（[Program.cs](src/launcher/Program.cs)）：在原有 `dist\bridge-staging` 基础上新增 `dist\app-staging` 自动热替换，双击 `NTPods.exe` 一次即可先关闭旧客户端、同时热替换 `ntpodsd.exe` 与 `AirPodsBridge.Service` 并重启。
- **验证与就绪**：`AirPodsBridge.Service` 与 `NTPods.Launcher` Release 构建均 **0 警告、0 错误**；`dsh-harness` 补充场景 17–18 回归测试，`cargo test` **140 项常规测试全部通过、0 失败**（2 项环境测试跳过）；`git diff --check` 通过。已发布根目录 `NTPods.exe`（`75D6ECBBFA6CF445`），并将新版守护进程放入 `dist\app-staging\ntpodsd.exe`（`78040AF629FE9260`）、新版桥接放入 `dist\bridge-staging\`（`AirPodsBridge.Service.dll` `462FF34AEFA906AA`）。尚未在真机上完成本轮修复后的双向切换复测，待用户双击 `NTPods.exe` 自动热替换后验证。

### 2026-12-15 修复切回电脑时耳机无声（桥接吸收 AirPods 远端 AVDTP SUSPEND）

- **实测定位（10:50–10:54 日志）**：
  - 上一轮优化在 `10:50:55`（0.74 s 切回 `Local`）和 `10:53:12`（0.58 s 切回 `Local`）均表现极快，且 `10:53:43` 电脑不暂停切手机时自动暂停并切换成功。
  - `10:53:48` 手机播放视频、电脑点播音乐切回时：电脑已发出 `Claim` 与 `[PC, phone]` 优先列表，手机视频已暂停、耳机 `0x2E` 变为 `PC=[02 03]` 并切到 `Idle`，但耳机无声且笔记本扬声器也无声。新增的 `service.log` AVDTP 日志直接定位到根因：`10:53:43.482` 切手机时 AirPods 主动向 Windows 发了远端 `AirPods AVDTP SUSPEND SEID 2`，而本机音乐播放器在暂停期间保持 WASAPI 句柄未关闭，导致 Windows `btha2dp` / Intel SST 在用户重新点击播放时**不再发送 `Windows AVDTP START`**（停留在 `WindowsStreaming=False, Streaming=False`），因此 `10:53:49.951` 的 `0x2B` 重启跳过。
- **改动**：
  - **桥接服务**（[HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs)、[HciProxy.cs](src/bridge/HciProxy.cs)、[HciProxy.Voice.cs](src/bridge/HciProxy.Voice.cs)、[Protocol.cs](src/bridge/Protocol.cs)、[Pipes.cs](src/bridge/Pipes.cs)、[Engine.cs](src/bridge/Engine.cs)）：在开启双主机实验路由且 Windows 正在播流时，对 AirPods 发来的远端 `AVDTP SUSPEND` 改为由桥接直接向 AirPods 回复 `SUSPEND Accept` 并置 `PeerA2dpHeld = true`、在本地丢弃并完成 Windows 媒体帧，不再把远端 `SUSPEND` 透传给 Windows（避免 `btha2dp`/Intel SST 陷入远端挂起死锁；若 Windows 自己后续发出 `AVDTP SUSPEND` 则本地应答并正常清掉 hold）。同时将 `0x2B` 扩展为支持 `forceBounce` 标志（`0` = 仅在 `PeerA2dpHeld`/未激活时立刻发 `AVDTP START` 唤醒，不打断已活跃的流；`1` = 完整 `SUSPEND → START` 重启）。
  - **守护进程**（[main.rs](src/daemon/src/main.rs)、[driver.rs](src/daemon/src/driver.rs)、[smart_routing.rs](src/daemon/src/smart_routing.rs)）：在电脑 `Claim` 以及 `0x2E` 确认 `local_handoff` 时立刻发 `0x2B (forceBounce=0)` 唤醒被桥接 hold 住的 A2DP 流（无需等到 1.2 s），同时保留 1.2 s 卡死补救的 `forceBounce=1` 兜底。
  - **启动器**（[Program.cs](src/launcher/Program.cs)）：增强 `dist/bridge-staging` 自动热替换——替换前自动清理旧客户端、设置 `KeepAdapterOnStop=1` 快速停服（使用系统目录 `sc.exe` 并校验 20 s 内真正停止）、替换后自动重启 `AirPodsBridgeService`（等待上限提升至 12 s）并拉起新客户端。
  - **全面代码审计补充修复**：
    1. [HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs) / [HciProxy.cs](src/bridge/HciProxy.cs)：补全 `AVDTP ABORT (0x0A)` 状态清理；语音链路 `A2dpHeld` 期间收到远端 `AVDTP SUSPEND` 时只应答不叠加 `PeerA2dpHeld`（防止通话后永久静音）；`PeerA2dpHeld` 期间收到远端 `AVDTP START` 本地应答并解除 hold；自发 `AVDTP START` 在途期间若 Windows 挂起或语音启动，收到 Accept 后立刻补发 `SUSPEND` 同步状态；AirPods 拒绝 Windows `AVDTP START` 时同步复位 `WindowsStreaming`。
    2. [HciProxy.Voice.cs](src/bridge/HciProxy.Voice.cs) / [main.rs](src/daemon/src/main.rs)：切换 `StereoLock` 后 600 ms 自动重同步 `SetSharedRouting`，由桥接即时重检 HFP 网关状态；`service_supervisor` 收到 `Running` 后将 `sync_routing_control` 移入异步线程并消除锁嵌套；`take_local_ack` 窗口放宽至 5 s 且仅在满足输出切换条件时消费，避免单采样音量跌落吞掉确认。
    3. [smart_routing.rs](src/daemon/src/smart_routing.rs) / [latency_tests.rs](src/daemon/src/smart_routing/latency_tests.rs)：`take_stuck_claim_recovery` 改以 `max(last_claim, idle_since)` 计算 1.2 s（避免手机切电脑途中仅进入 `Idle` 240 ms 就误弹 `SUSPEND → START`）；新增 `take_brief_remote_wake` 处理短于 3 s 的手机提示音结束后持续游戏/视频释放 `PeerA2dpHeld`、`Action::Resume` 同步唤醒 A2DP，以及未到达 `Remote` 的 `peer_handoff` 在 `Idle` 下 3 s 自动超时失效。
- **验证与就绪**：`cargo test` **138 项常规测试全部通过、0 失败**（2 项环境测试跳过，新增场景 15–16），`AirPodsBridge.Service` 与 `NTPods.Launcher` Release 发布均 **0 警告、0 错误**，`git diff --check` 通过。已替换 `dist/app/ntpodsd.exe`（`A970C0E38A32...`，旧版备份于 `dist/backup-client-20261215-110333`）、重新发布根目录 `NTPods.exe`（`A4EE0C28E783...`），并将新版桥接放入 `dist/bridge-staging/`（`AirPodsBridge.Service.dll` `221B4C056001...`）；用户只需双击 `NTPods.exe` 一次即可自动完成全部热替换与重启。

### 2026-12-15 修复手机停播后电脑切不回来（双向对称优先 + 配额轮次重置 + 透明 A2DP 拉活）

- **日志复盘（10:21–10:26 实测）**：提前调整手机优先级在配额用完前将切手机从 ~2.9 s（2 次回弹）降至 **0.74 s / 0.82 s（0 次回弹）**；同时暴露出手机停播后电脑切不回来的 4 个叠加根因：（1）`0x14` 列表 8 次硬上限按整次连接累计，2.5 分钟后在 `10:24:04` 耗尽，导致 `10:25:19` 切手机恢复回弹且后续彻底发不出 `0x14`；（2）`0x14` 不对称——电脑发 `Claim` 后 AirPods 36–94 ms 回包 `0x2E PC=[02 03], phone=[02 05]`，但 `source == Idle` 仍沿用 `[手机, 电脑]`；（3）`10:21:31.931 source Local` 后 102 ms 收到滞后 `0x2E` 回包误反转优先级并浪费配额；（4）手机短播约 5 s 后 Windows `btha2dp` 尚未超时挂起流，未发新的 `AVDTP_START`，导致 `10:23:30` 卡在 `Idle` 达 33.4 s、`10:25:25` 彻底失声且 `10:25:30` 因 SMTC 状态未重新武装连第二次 `Claim` 都未发。
- **改动（守护进程 + 桥接双层修复）**：
  - **守护进程**（[smart_routing.rs](src/daemon/src/smart_routing.rs)、[driver.rs](src/daemon/src/driver.rs)、[main.rs](src/daemon/src/main.rs)）：（1）每次 `0x0E` 确认切换至 `Local`/`Remote` 时重置 `lists` 配额（单轮内仍保留 8 次防风暴上限）；（2）电脑在 `Idle` 发 `Claim` 或 `0x2E` 确认 `PC` 拿回 `HOST_PLAYS`（非通话期间）时立即发 `[电脑, 手机]` `0x14`；（3）过滤 `source Local` 后 1.5 秒内、尚未在 `0x2E` 见过 `local_plays=true` 的滞后对端回包；（4）新增单次 `take_stuck_claim_recovery`（`Idle` 下持续有声且距 `Claim` ≥ 1.2 s 时，通过桥接 `0x2B` 透明拉活 A2DP 并补发一次 `Claim`），并在 `Idle` 静音满 8 个采样（约 960 ms）时即使 SMTC 残留 `playing=true` 也允许重新武装（`Remote`/通话期不受影响）。
  - **桥接服务**（[Protocol.cs](src/bridge/Protocol.cs)、[Pipes.cs](src/bridge/Pipes.cs)、[Engine.cs](src/bridge/Engine.cs)、[HciProxy.cs](src/bridge/HciProxy.cs)、[HciProxy.Avdtp.cs](src/bridge/HciProxy.Avdtp.cs)）：新增服务管道命令 `Protocol.RestartA2dp = 0x2B`（`0x2B + u64 LE MAC`），在非通话/非语音链路且 Windows 正在播流时透明执行 `AVDTP SUSPEND → START`（若固件已停流或回 `BAD_STATE 0x31` 则直接补发 `START`，冷却 1.5 s）；同时在 `service.log` 增加 Windows 与 AirPods 双向 `AVDTP START/SUSPEND/CLOSE` 及拒绝码日志。
- **验证与部署**：主助手完成守护进程与桥接核心改动，桌面端 `dsh-harness` 在 [latency_tests.rs](src/daemon/src/smart_routing/latency_tests.rs) 补充 5 项回归测试（场景 10–14：10 轮切换配额重置、对称提前切回电脑与通话保护、102 ms 滞后 `0x2E` 过滤、1.2 s 卡死单次补救及 `Idle` 下 SMTC 残留重武装、1 s 在途 Claim 防误翻），另增 `driver.rs` 的 `0x2B` 编码测试。`cargo test` **136 项常规测试全部通过、0 失败**（2 项环境测试跳过）；`AirPodsBridge.Service` Release 构建 **0 警告、0 错误**。10:49 经用户确认后通过 [apply-routing-update.ps1](scripts/apply-routing-update.ps1)（同时兼容 Windows PowerShell 5.1）完成本机备份与替换，旧版备份于 `dist/backup-20261215-104857`；已核对线上文件与暂存/Release 产物 SHA-256 一致（`dist/app/ntpodsd.exe` `6FE096B40C49...`、`dist/bridge/AirPodsBridge.Service.exe` `0210B1918A48...`、`dist/bridge/AirPodsBridge.Service.dll` `341870C54668...`），`AirPodsBridgeService` 已恢复 `Running` 并正常接管蓝牙适配器。
- **未验证项**：待双击 `NTPods.exe` 启动客户端后，在真机复测连续多轮（>5 轮）`PC ↔ iPhone` 切换、手机短播约 5 秒后切回电脑的耗时，以及 `service.log` 中 `AVDTP START/SUSPEND` 与 `0x2B` 透明拉活表现。

### 2026-12-15 提前调整手机优先级（0x2E 切换信号）

- **改动**：基于 09:31–09:32 实测日志（`phone=[02 03]`、`PC=[02 05]` 比首次 `0x0E Remote` 早约 1.09–1.14 秒），在 [smart_routing.rs](src/daemon/src/smart_routing.rs) 中同时解析 `0x2E` 本机与对端 `flags`。当双端保持 `02/02` 连接且 `HOST_PLAYS`（bit 1）明确切给对端、同时本机无 1 秒内未确认的 `Claim` 在途时，立即发出 `[手机, 电脑]` 的 `0x14` 优先列表并保留双连接；若此时电脑持续出声则解除武装，避免在 `0x2E → Idle → Remote` 间隙误发 `Claim`，仍只由确认后的 `0x0E Remote` 决定是否暂停本机播放器。单凭列表顺序变动（对端无 `HOST_PLAYS` 位）、非 `02/02` 连接均不触发，通话保护与每会话 8 次列表上限保持不变。
- **验证**：主助手完成状态机实现，桌面端 `dsh-harness` 在 [latency_tests.rs](src/daemon/src/smart_routing/latency_tests.rs) 补充 5 项回归测试（覆盖 09:31–09:32 实测序列、静音态切手机、纯列表重排防误触发、非 `02/02` 与通话保护、手机结束后电脑新播放恢复优先）。`cargo test` **130 项常规测试全部通过、0 失败**（2 项环境相关测试跳过）；已构建 Release `ntpodsd.exe`。
- **部署**：10:20 经用户关闭客户端后完成本机替换，旧版 `ntpodsd.exe` 备份于 `dist/backup-client-20261215-102019`；已核对 `dist/app/ntpodsd.exe` 与 Release 产物 SHA-256 一致（`CBEBC2E4E0EC...`），`ntpods-winui` 文件已是最新无需改动，`AirPodsBridgeService` 保持运行未重启。
- **未验证项**：待重新启动客户端后在真机复测切回手机的实际等待耗时，以及此前观察到的两次 `Remote → Idle` 短暂抖动是否随提前发送 `0x14` 而减少或消除。

### 2026-12-15 排查 iPhone 播放未接管

- **首次记录**　北京时间 09:29:34 和 09:30:47 的设备表均显示电脑 `02`、手机 `00`。这段连接内未记录手机音源或电脑主动请求播放权。旧版在 08:23 和 08:57 也出现过相同的设备表状态。
- **复测**　09:31:38 双端均为 `02`。09:31:44 手机接管，09:31:52 电脑接管，09:32:02 再次报告手机音源。09:32:12 和 09:32:23 又记录一次电脑到手机的变化。同一会话中 `check-routing.ps1` 结果为 `BIDIRECTIONAL`，桥接日志未见电脑链路断开。用户确认这轮戴上耳机后 iPhone 自动加入，两端能正常切换，但切回手机较慢。
- **延迟定位**　以设备表中手机标记变成 `02 03`、电脑变成 `02 05` 的时刻为起点，两次到首次 `Remote` 分别为 1.088 和 1.135 秒。其间程序仍保留电脑优先顺序。随后均出现两次短暂的 `Remote → Idle`，到本轮连续的手机音源报告分别为 2.932 和 2.898 秒。两次手机优先列表均在首次 `Remote` 后 0 至 2 毫秒发出，会话当时累计只发出 4 和 6 次，未达到 8 次上限。设备表的变化能否安全用于提前调整顺序还需单独验证。
- **范围**　更新排查说明，未改代码、设置或服务。Windows 日志不能说明第一轮手机没有加入的具体原因，也不能用音源通知测出从手机点播放到实际听见声音的延迟。

### 2026-12-15 修复复核发现的 4 项时序问题并更新本机客户端

- **01 唤醒预连接**　桥接启动期间仅收到一次有效广播也能在恢复后尝试连接。补连沿用已消耗的次数，已结束请求的迟到回调不再触发下一次连接。
- **02 Windows 输出**　区分保护期间持续播放、保护结束后新播放及耳机确认的电脑接管。设备暂时不可用时清除上次端点观察值，保留用户已明确选择音响的记录。
- **04 手机音源**　主机状态从 `02/02` 降为 `02/01` 时保留正在进行的手机播放或通话保护。手机结束播放后撤销旧的双连接确认，保留支持暂停恢复的播放器状态。
- **06 编码切换**　命令不再提前清空界面连接状态和驱动。桥接写入成功后才请求换码断开，连续操作共用一次待恢复连接。音频请求在创建线程前确定顺序，手动断开可以取消尚未执行的重连。

**验收**　Rust 常规测试 125 项通过，2 项默认跳过，其中 Windows 输出接口只读检查单独通过。独立副本 145 项通过，含上述 125 项和 20 项附加回放。模拟桥接另测断开前改回原设置、发出断开后改设置、接收线程已观察到断开后改设置、等待期间手动断开，4 项均通过。Release 构建与 `git diff --check` 通过。桌面端 dsh 提供 02、04 的初步改动和 04 的回归测试。主助手在独立回放发现 02 仍有遗漏后接手，完成集成和验收。

**本机更新**　已退出旧客户端，备份至 `dist/backup-client-20261215-090952`。安装新版守护进程及此前暂存的 WinUI，包括 AirPods Max 电量卡和模式提示。安装目录与两个暂存目录的 5 个更新文件哈希一致。管理员启动后，界面及守护进程各 1 个实例，事件管道可读，桥接状态为 `running`，实验切换和播放自动连接均开启。未重启蓝牙桥接服务，未改动空闲保持连接策略。

**未验证**　启动检查时耳机未连接。尚未实测 Windows 待机唤醒、实际通话及双向切换、SBC/AAC 重协商、AirPods Max 显示和游戏切换时的短暂断声。未运行会修改 SDP 注册的环境测试。

### 2026-12-15 暂存版修复复核

复核 [8 项问题](KNOWN_ISSUES.md) 后，03、05、07、08 在本轮检查范围内通过。01、02、04、06 的原场景有改善，但以下时序在独立副本中仍未通过。以下结论来自状态模拟和代码检查，未在真机上触发断开。

| 编号 | 复现条件与结果 | 后续验收重点 |
| --- | --- | --- |
| 06 | [低延迟模式](src/daemon/src/main.rs#L1565)连续切换两次。第一次已经清空连接状态，第二次只更新模式，旧任务被取消。若第一次尚未发出断开命令，界面会与实际连接不符。若已发出断开命令，两次操作合计没有发出重连请求。 | 区分手动断开与新模式取代旧模式。前者应取消重连，后者应保留连接或由最后一次操作负责恢复。 |
| 01 | 桥接启动期间只收到一次有效开盖广播，[恢复回调](src/daemon/src/main.rs#L352)没有记录可用，未预连接。另一种情况是原请求超时后桥接恢复，[补连](src/daemon/src/main.rs#L279)按首次请求计数，若电脑开始播放且补连再次超时，允许第三次尝试。 | 即使没有第二条广播也应使用仍有效的开盖信息。一次出仓的补连次数应跨超时保留。 |
| 04 | 手机仍在播放时，主机状态从 `02/02` 降至 `02/01`，之后手机报告空闲。此时没有新的双连接证据，[程序](src/daemon/src/smart_routing.rs#L260)仍可请求播放权。 | 对照“先空闲再降级”和“先降级再空闲”两种顺序，均需重新确认。 |
| 02 | [保护期间](src/daemon/src/output_route.rs#L232)持续有声也会清空上一采样的播放标记，保护结束后可能把同一段游戏声当作新播放。另一个场景是 Windows 暂时失去耳机输出，[程序](src/daemon/src/output_route.rs#L286)会记作用户主动切走，设备恢复后仍阻止自动选择。 | 区分持续发声与新播放，并区分设备暂时不可用和用户手动改选。 |

**验证**　项目 Rust 测试 116 项通过，2 项环境测试跳过。独立副本按新版接口重放此前 10 个场景均通过，其中唤醒场景包含桥接恢复后的第二条广播。模拟桥接确认等待期间手动断开会取消旧任务。WinUI Release x64 构建通过，0 警告、0 错误，头戴耳机显示条件的 6 组输入通过。5 份语言资源可解析，新增的头戴耳机标签和两条模式提示在西语、法语、葡语中使用英文回退。

**范围**　桌面端 dsh 两项复核任务均遇到 429 配额限制，由主助手完成复核。暂存目录中的守护进程和 WinUI DLL 分别与本地 Release 产物、复核构建哈希一致，均与安装目录不同。本次仅更新检查记录，未修改产品代码、部署或重启服务。真实待机、手机切换、低延迟编码、AirPods Max 界面和短暂断声仍需实测。

### 2026-12-15 修复 8 项已知问题（含回归测试与暂存发布）

- 依据 [KNOWN_ISSUES.md](KNOWN_ISSUES.md) 完成全部 8 项问题的源码修复：
  - **01 唤醒预连接**：`may_preconnect` 避开桥接 `starting`/`offline` 窗口；若首次自动连接因 Windows 尚未就绪失败，待桥接恢复 `running` 且耳机仍在附近、允许自动切换时最多补连一次（[preconnect.rs](src/daemon/src/preconnect.rs)、[main.rs](src/daemon/src/main.rs)）。
  - **02 延后播放输出切换**：`Output` 跟踪 `was_audible` 与 `user_moved_away`，12 秒窗口过期或保护期解除后，电脑新开始播放重新武装默认输出切换，同时不覆盖用户手动切离 AirPods 的选择（[output_route.rs](src/daemon/src/output_route.rs)）。
  - **03 单耳佩戴断线**：仅当双耳确认回仓时才重置 `Preconnect` 与 `ble_awake`，单耳在仓、一耳佩戴时断线不再让持续游戏误抢回（[main.rs](src/daemon/src/main.rs)）。
  - **04 双连接状态与时序**：`02/02` 降级到 `02/01` 且无远程音源时撤销双连接确认；出仓后持续游戏在手机媒体刚接入的第 1/2 采样间隙不再发出接管请求（[smart_routing.rs](src/daemon/src/smart_routing.rs)）。
  - **05 过渡/未知佩戴状态**：`EarStatus` 新增 `Unknown` 变体不再映射为 `OutOfEar`，`WearRoute::ears` 在过渡或未知帧保持原 `wearing` 保护（[aap.rs](src/daemon/src/aap.rs)、[wear_route.rs](src/daemon/src/wear_route.rs)）。
  - **06 低延迟延时重连**：新增 `low_latency_gen` 代数检查，1.5 秒等待拆分为 100 ms 步进，手动断开或连续切换时旧任务立刻取消；无法立即切码时提示“重连耳机后生效”（[main.rs](src/daemon/src/main.rs)、[OverlayText.cs](src/winui/NTPods.WinUI/Services/OverlayText.cs)）。
  - **07 充电仓明确不可用**：收到 `case_reported=true && case=None` 时同时清除 `CaseSource::Ble` 估算与充电标记，普通缺仓字段包不受影响（[case_battery.rs](src/daemon/src/case_battery.rs)）。
  - **08 AirPods Max 电量卡**：仅上报头戴耳机电量时切换显示头戴耳机电量条、充电标记与型号图（[BatteryCard.xaml](src/winui/NTPods.WinUI/Controls/BatteryCard.xaml)、[BatteryCard.xaml.cs](src/winui/NTPods.WinUI/Controls/BatteryCard.xaml.cs)）。
- **验证结果**：Rust 常规测试 **116 项通过，0 失败**（2 项环境相关测试跳过，较基线 105 项新增 11 项回归测试）；`ntpodsd` Release 与 `NTPods.WinUI` Release x64（0 警告 0 错误）均编译成功；5 份 `.resw` 语言资源全部通过 XML 校验；因当前 `ntpods-winui` 与 `ntpodsd` 正在运行，已将新版客户端与守护进程发布至 `dist/next-app/` 暂存，未强行中止运行中的会话或桥接服务。
- **协作说明**：本次按 [AGENTS.md](AGENTS.md) 尝试将 02/04/05/07 与 08 两批独立文件任务并行派发给桌面端 `dsh-harness`，但其锁定的 `du / auto/deepseek-v4.1-flash` 后端返回 Trae CN `429 rate_limit_error` 额度超限，故由主助手接手完成全部实现与测试验收。
- **未验证项**：真实待机唤醒链路、延后播放与单耳接管真机体验、低延迟切码实机听感、充电仓 0% 实物核对、AirPods Max 真机界面，以及「短暂断声」独立复测均待部署后在真机完成。

### 2026-12-15 整理已知问题与验收清单

新增 [KNOWN_ISSUES.md](KNOWN_ISSUES.md)，按优先级记录 8 项问题的触发条件、代码位置和验收方法。对照原项目测试、独立副本的边界检查和本机日志核对了数据。低延迟模式、AirPods Max 及短暂断声的根因仍需实机验证。本次只更新文档，没有修改程序或重新部署。

### 2026-12-15 自动切换、桥接与电量显示检查

本轮仅做检查。桌面端 dsh 分别检查了电量与界面、桥接与客户端，主助手复核了代码、系统电源事件和两侧日志。未修改运行逻辑，未更新程序或重启蓝牙服务。

**优先处理**

1. [唤醒预连接](src/daemon/src/main.rs#L1755)可能早于蓝牙设备就绪。当地时间 08:23:47.451 发起预连接，48.174 报找不到蓝牙音频设备，51.730 桥接恢复运行，53.925 预连接超时，56.722 系统建链，57.732 控制握手完成。首次请求到握手相隔 10.281 秒。按这次日志模拟首次广播已出仓、电脑静音、尚未建链的情况，[出仓状态](src/daemon/src/preconnect.rs#L33)不允许重试，同一批广播也不会重新触发。不能据此推算实际听到声音的时刻。
2. [默认输出切换](src/daemon/src/output_route.rs#L208)只在佩戴状态变化时开始。若 Windows 默认仍是电脑，出仓后静音超过 12 秒才播放，或出仓时受手机音源、麦克风保护而取消切换，之后的电脑播放不会重新启动默认输出选择。蓝牙接管和 Windows 游戏出声位置可能不一致。
3. [断线处理](src/daemon/src/main.rs#L2631)只要有一只耳机在仓就会按回仓重置。模拟一耳在仓、一耳仍佩戴、游戏持续播放，电脑失去连接后再次收到唤醒广播会重新请求连接，可能干扰手机接管。

**其他复核结果**

- [双主机状态](src/daemon/src/smart_routing.rs#L119)从 `02/02` 退到 `02/01` 时，地址未变会保留原确认状态，仍可能请求播放权。另一个时序是出仓后游戏持续播放，手机媒体信号恰好插入前两个有声采样之间，电脑仍会请求播放权。实际归属取决于耳机，尚未在手机上复测。
- [佩戴检测](src/daemon/src/wear_route.rs#L35)遇到过渡状态会清除佩戴保护，若紧接着收到旧的双充电帧可能提前切回电脑。[未知耳机状态](src/daemon/src/aap.rs#L484)会按已取出处理。这两项均为构造输入，未确认本机发生。
- [充电仓电量](src/daemon/src/case_battery.rs#L90)在蓝牙估算后收到明确的仓不可用报告时，旧估算和充电标记仍可保留到 30 秒有效期结束。另已确认单次 0% 两秒后没有修正就会进入缓存，是否为错误读数需结合实物判断。[电量卡](src/winui/NTPods.WinUI/Controls/BatteryCard.xaml.cs#L36)缺少仅有头戴耳机电量时的显示分支，导航栏已有该分支。未用 AirPods Max 验证。
- [低延迟模式](src/daemon/src/main.rs#L1436)的延时重连未在 1.5 秒后重新检查用户是否已断开。若仅有音频流、控制握手未完成，切换开关也不会主动重建当前音频流。两项均为代码检查结果，未对正在使用的设备强制断开。核对后排除了恢复线程反复主动断开蓝牙的说法。

**验证范围**　原版 Rust 常规测试 105 项通过，2 项环境相关测试跳过。另在独立源码副本运行 10 项边界检查，9 项触发了上述行为，1 项确认单次 0% 的现有缓存规则。检查涵盖状态转换，未向耳机或 Windows 音频设备发出控制命令。五份界面资源均能解析，安装文件与本地 Release 守护进程哈希一致。未实测所有边界场景，也未证实这些问题就是短暂断声的原因。

### 2026-12-14 切换后短暂停顿

- 用户确认两个方向都明显加快，但耳机和电脑都在已经出声后短暂停顿一次。21:21:53.583 至 21:22:11.608 桥接日志只有一条电脑蓝牙链路和一次媒体通道建立，未记录第二次重连。应用的播放检测期间有短暂中断，尚不能确定是设备、游戏还是系统造成。
- Windows 接受常规默认输出切换后，重新查询多媒体输出。若两者已联动则不再写第二次。若两者不同，只有多媒体仍指向原设备时才补写。日志 `output: default role writes` 标明实际写入次数。实验模式下，短于 500 毫秒的音量表中断不再触发降噪模式唤醒指令。该门限仅用于抑制重复唤醒，不给自动切换增加等待。
- 21:27 更新守护进程并核对 Release 哈希，备份位于 `dist\backup-client-20261214-212742`。103 项常规测试和本机只读接口检查通过，覆盖角色联动、单独设置、写入失败回滚、用户改选第三个设备及短暂无声。未重复发布 SDP 记录。
- 21:28:52.637 收到播放触发请求，21:28:59.263 第一次报告时双耳已佩戴，21:29:01.198 守护进程观察到耳机输出信号。21:29:03.718 确认回仓，04.439 电脑有信号。两次目标切换均只写一次。受蓝牙建连波动影响，本次请求到信号为 8.561 秒。独立音量表在 21:29:01.398 和 01.987 观察到约 249、237 毫秒的零峰值区间，01.903 有重复接管。电脑在 08.111 蓝牙链路关闭后出现约 306 毫秒零峰值。
- 21:29:12.480 Windows 已重新连上仍在仓内的耳机。28.935 确认出仓，29.293 耳机输出有信号，耗时 0.358 秒。42.823 确认回仓，43.468 守护进程观察到电脑输出信号，耗时 0.645 秒。独立音量表 30.036 开始读耳机输出，到切回电脑前未观察到超过 28 毫秒的零峰值区间。47.405 耳机蓝牙链路关闭，随后电脑音量表出现约 84、75 毫秒的零峰值，此时未再次设置输出。采样间隔有波动，数字仅为粗测，未录制或保存声音。
- 根据实测的 `Local → Idle` 短暂变化调整 2 秒去重，在手机接管或回仓时重置。21:29:41.295 还观察到双充电状态与一耳仍佩戴的报告冲突，2 毫秒后状态又恢复，现优先采用仍在佩戴的报告。该轮观察到的首次耳机零峰值早于重复接管，尚无证据证明重复请求是全部停顿的起因。蓝牙设备离线时游戏和 Windows 的音频处理仍可能有短暂停顿。
- 21:31 部署本轮最终版，备份位于 `dist\backup-client-20261214-213144`。105 项常规测试和 1 项本机只读接口检查通过，包括上述两种日志时序的回归。Release 与安装文件哈希一致，桥接服务运行正常，两个自动切换开关开启，程序已检测到电脑播放并记住输出。最后两处修复未再做佩戴实测，音响在耳机离线时的中断尚未消除。

### 2026-12-14 游戏佩戴与回仓的输出延迟

- 复核 21:07 的测试，21:07:29.473 双耳还在仓中。此前记录的 10.256 秒包含等待出仓的时间，无法当作从佩戴到听到声音的延迟。
- [佩戴状态判断](src/daemon/src/wear_route.rs) 使用双耳在仓，或未报告入耳时同一帧双耳充电，确认入仓，单耳充电、过渡状态和断连不触发。已知双耳在仓时保留连接，暂停电脑接管请求。出仓后持续游戏可以重新请求播放权。[输出切换](src/daemon/src/output_route.rs) 按配对设备的 ContainerId 匹配音频端点，在回仓和出仓时尝试切换默认设备。补充默认输出、音量表、入耳及回仓时间记录。
- 21:16 更新守护进程，备份位于 `dist\backup-client-20261214-211637`。93 项常规测试及本机只读音频接口检查通过。21:17:11.505 电脑发起连接，13.895 蓝牙建连，16.935 首次上报双耳已佩戴，17.342 确认双主机，18.737 耳机输出检测到信号，18.971 首次报告电脑音源。连接请求到输出信号 7.232 秒，首次收到入耳状态到输出信号 1.802 秒。25.511 确认双耳回仓，25.906 Windows 接受切换，26.202 电脑输出已有信号，相隔 0.691 秒，早于蓝牙断开。以上时间均为本机时间。
- 21:21 第二轮更新，备份位于 `dist\backup-client-20261214-212121`。持续播放发起蓝牙连接期间暂缓 BLE 扫描，静音预连接仍跟踪出仓。抑制等待音源确认时 2 秒内因短暂无声产生的重复接管。等待立体声端点 2 秒后仍不可用且仍有近期播放时，立体声锁定模式下最多补发一次连接请求。保存原输出前复核设备状态，切换失败只在原窗口内再试一次。客户端重新启动，安装文件与 Release 哈希一致，桥接服务保持运行。96 项常规测试和 1 项本机只读音频接口检查通过。未重复执行独立 SDP 发布测试。
- 21:21:53.052 收到开盖广播，53.143 自动请求连接，53.583 建立蓝牙链路，54.622 完成握手，54.740 建立媒体通道，54.839 确认有耳机出仓，55.320 首只入耳，56.757 观察到 Windows 耳机输出可用，57.216 系统接受选回耳机，57.610 耳机输出有信号，57.699 双耳入耳。请求到输出信号 4.467 秒，首只入耳上报到信号 2.290 秒。21:22:06.856 确认双耳回仓，07.165 系统接受切回，07.445 电脑输出有信号，耗时 0.589 秒。11.608 蓝牙链路才关闭。测试中没有手动连接或断开。
- 第二轮 21:21:54.872 确认双连接，55.445 双连接结束，手机状态随后为 `00`，此时尚未调用默认输出切换。未发现程序请求断开，原因未明。两轮的主机连接状态不同，不能用单轮差值推断固定提速。设备音量表不能直接测量听到声音的时刻。未覆盖长时间双连接、来电、独占输出游戏、重启时耳机已连接、其他适配器或系统版本。

### 2026-12-14 游戏持续出声时漏连

- 21:01:03.108 请求预连接，21:01:04.145 建立蓝牙链路，21:01:04.544 链路关闭，原程序将电脑判为静音。现场检测到活跃应用的音量表一直为零，同一输出设备的峰值约为 0.18。旧检测 15 次均漏检。21:03:36.877 通过客户端命令请求连接，21:03:40.393 完成握手。修正后重新取样，15 次均检测到声音。两次采样期间实际音量不同。
- 读取每个输出设备上的会话与设备峰值，保留系统音效和静音保护。自动连接时若握手前链路中断或超时且电脑有声，实验模式下只在近期有唤醒广播时补连一次。已建立的会话由手机接管时不重复抢回。若放回充电仓后断开，游戏持续播放也可在下次开盖时重新触发。
- 82 项常规测试通过，包括使用实测音量的回归、持续游戏时开盖、短暂建连失败、跨设备隔离、系统音效及静音。独立 SDP 发布测试未重复执行。已构建 Release 守护进程。
- 21:06:24 完成更新，旧版备份在 `dist/backup-client-20261214-210623`。核对已安装文件哈希，Bridge 持续运行。21:06:26.848 运行中的新版记录 `meter=Endpoint`，21:06:27.070 恢复控制会话。此时 Windows 已经保持蓝牙连接，主机表为 `02/00`，只能确认电脑一端已连接。
- 21:07 实机复测期间未发手动连接命令。21:07:04.615 检测到入仓，21:07:11.604 链路断开，21:07:28.776 系统自动恢复蓝牙链路，21:07:29.850 耳机确认双连接。21:07:30.182 检测到设备输出有声，21:07:30.304 发出电脑接管请求，21:07:39.015 建立 A2DP 媒体通道，21:07:40.560 确认电脑音源。请求至确认相隔 10.256 秒，包含等待媒体通道的时间。日志没有准确的佩戴和实际出声时刻。此轮验证了系统自动重连后的游戏音频识别与接管，未触发握手前补连。

### 2026-12-14 开盖广播缺少充电仓电量时的首次播放

- 17:25 版实测三次在播放前完成双连接，另一次预连接超时。18:06:46.121 发起预连接，18:06:50.703 确认双连接，18:07:03.924 检测到电脑有声，18:07:03.956 确认电脑音源。32 毫秒是本次已连好后的音源确认间隔，未测量耳机实际出声时间。蓝牙建连本身仍需要数秒。
- 这三次预连接均记录到 `lid_open=true both_in_case=false has_case=false`。其中两次从首次附近提示到预连接请求分别相隔约 1.32 秒和 1.17 秒。旧日志没有首帧的全部字段，无法确定这段时间能缩短多少。新版本收到开盖且确认有耳机出仓的有效广播就直接尝试，不再因缺少仓电量多等一次广播。保留在仓、手动断开、通话和重复请求保护。
- 77 项常规测试通过，新增缺仓读数、耳机充电状态两类回归，未重复执行独立 SDP 发布测试。
- 18:36 日志记录到退出命令，恢复工作时守护进程已停止。20:58 安装新守护进程并重新启动托盘客户端，核对 Release 文件哈希、进程及状态管道，确认 Bridge 和两个切换开关正常。旧程序备份位于 `dist/backup-client-20261214-205832`。

### 2026-12-14 提前到开盖时连接

- 上轮 3.355 秒来自播放触发的完整连接，其中确认电脑播放用了 120 毫秒。把预连接提前到第一条含仓电量与至少一侧耳机电量的开盖广播。电脑暂无实际声音时不再因过期的播放器状态跳过预连接，静音加入仍优先保留手机音源。
- 开盖请求超时后，若检测到耳机已被取出，可补连一次。只开盖不反复尝试。断开前已有耳机入仓报告时，重置出仓检测状态。双连接下的音源切换和暂停保持连接逻辑未改。
- 构建 Release 守护进程，75 项常规测试通过，包含开盖时仍在仓内、重复广播、合盖、连接期间取出耳机和失败补连。未重复执行单独的 SDP 发布测试。

### 2026-12-14 入仓电量与预连接复测

- 17:17:47 的预连接和 17:18:38 的播放连接未建立链路，后一次在 17:18:43.822 收到蓝牙失败事件，守护进程仍重试至 17:18:56.011。17:18:50 至 17:18:56 的附近广播恰好与重试重叠。缩短自动请求等待时间，避免失败请求长时间阻塞下一次出仓事件。守护进程启动初期参考本机前端上次记录的型号，减少不同型号广播误触发。
- 17:19:11.344 电脑有声，17:19:13.377 蓝牙建连，17:19:13.959 确认双连接，17:19:14.699 确认电脑音源。共 3.355 秒，走的是播放触发路径。17:19:27.424 音源空闲，17:19:28.138 切到手机，期间没有断开重连。这 714 毫秒仅代表音源空闲的时长。
- 17:19:39.252 检测到入仓并请求更新，17:19:39.501 仓直报 0%，17:19:40.613 更新为 64% 且正在充电。新版本延迟确认零值，避免瞬间误报及覆盖上次读数。真实零值保留。断开后已确认仓电量显示为上次的 64%，不再显示充电，断开快照也清除旧的双主机列表。
- 复现实测零值间隔并补充自动请求超时测试，69 项常规测试通过。单独的 SDP 注册测试未重复执行。仍需下一次出仓检验是否在播放前完成双连接，以及零值过滤在真机上的表现。
- 17:21 完成修正版部署。已比对守护进程和 WinUI 的文件哈希，Bridge 进程保持运行，实验切换与播放自动拉回均开启。重启后快照为未连接、0 台主机、上次读数 64% 且无充电标记。两次客户端更新前的备份分别位于 `dist/backup-client-20261214-171739` 和 `dist/backup-client-20261214-172122`。

### 2026-12-14 出仓预连接、右下角弹窗和充电仓读数

- 上次实测发现同一条蓝牙链路内有两台已连接主机，双向播放交替时未重建链路。本次沿用双连接。实验切换和播放拉回均开启时，2 秒内两次收到同型号出仓信号且至少一侧有电量、未充电，安静的电脑就尝试预连接。一次出仓只尝试一次，稳定回仓约 3 秒或广播消失超过 45 秒后可重新触发。若约 5.5 秒后仍未建立蓝牙链路，释放自动请求，保留下一次出仓或播放触发连接。手动连接保留原重试时长。静音加入时优先保留手机音源。
- 连接卡、消息和连接提示改在右下角显示，保留滑入、停留和滑出时间。用实际定位函数核对 48 组工作区、卡片高度及 100% 至 200% 缩放组合，包含负坐标副屏。尚未在多台物理显示器上目视验收。
- 充电仓直报优先，广播仅临时估算，缓存附时间且不再显示正在充电。充电仓读数单独过期，耳机电量变化不会延长仓读数的有效期。五种语言资源均通过 XML 检查。
- 66 项常规测试通过，包含出仓防抖、通话保护、预连接失败后播放拉回、充电仓电量更新与过期。未重复执行单独的 SDP 注册测试。守护进程与 WinUI 的 Release 构建成功。待实测新版本出仓到首次播放延迟、手机连续播放是否受影响、不同开合盖状态下的仓电量更新。

### 2026-12-14 新版首次连接与双向切换耗时

- 对齐守护进程和 Bridge 日志，以下均为北京时间。仅更新实测记录，未改程序和配置。日志没有出仓、手机点击播放或耳机实际出声的时间，终点统一取耳机上报的音源变化。
- 首次电脑播放从 16:57:29.865 检测到有声，到 16:57:34.353 确认电脑音源，共 4.488 秒。其间 16:57:29.985 触发连接，16:57:31.522 建立蓝牙链路，16:57:32.043 打开 AAP 控制通道，16:57:33.085 完成握手，16:57:33.271 建立 A2DP 媒体通道。控制和音频协商部分并行。
- 手机播放结束、音源空闲后，电脑两次发出接管请求至确认电脑音源分别为 70 毫秒（16:58:25.042 至 25.112）和 1437 毫秒（16:58:51.559 至 52.996）。这段计时不含电脑检测播放的时间。
- 16:58:13.475 首次确认手机音源，此前已空闲约 21 秒，无法确定手机何时开始播放。第二次 16:58:41.564 设备列表变为手机在前，16:58:42.243 音源空闲，16:58:42.995 确认手机音源。列表变化到确认间隔 1.431 秒，其中空闲 752 毫秒。两轮切换间未见蓝牙重新建连。
- 16:59:05.075 音源空闲后，17:02:36.207 心跳仍正常，期间未见断开。17:02:02.044 列表也曾变为手机在前，但随后未立即出现手机音源事件，不能单凭列表顺序判定手机开始播放。

### 2026-12-14 第二轮实测

- 用户确认可以切换，但播放后有延迟，暂停后电脑会掉线。16:38:32.702 检测到电脑有声，16:38:33.270 发起连接，16:38:36.417 建立蓝牙链路，16:38:42.038 耳机报告本机音源。16:38:56.620 音源空闲，16:39:10.365 蓝牙断开。两次掉线前都有免提控制连接被拒绝的记录，断开原因均为 `0x13`，未见守护进程发送空闲断开。免提请求与掉线之间的因果关系仍需实测。
- 清除空闲释放相关的 WinUI、IPC 和守护进程逻辑。重连时前几秒将控制通道的重试间隔从 1500 毫秒改为 250 毫秒，缩短播放检测和接管等待。根据实际音源更新主机优先顺序，暂停时保持顺序。新增桥接命令 `0x2A`，按设备与服务管道的生命周期管理免提控制连接，保留原有立体声与麦克风偏好。已构建桥接服务与 WinUI。
- 50 项常规测试通过，含 10 分钟双连接暂停模拟、旧主机表与新音源冲突、手机接管、通话保护等。运行中的服务已有 SDP 记录，本轮未重复运行单独的 SDP 发布撤销测试。五种语言资源均可解析，WinUI 仍报告 `IslandView.xaml.cs:59` 的可空性警告。
- 经用户确认后完成本机部署。原文件与之前未安装的服务包保存在 `dist\backup-20261214-165142`。旧更新流程启动辅助进程时卡住，改用 Windows 服务管理器停止并重启服务。使用 [更新脚本](scripts/apply-routing-update.ps1) 需要已备好 `dist/next-app` 和 `dist/next-bridge`，它只适用于此安装布局及这一组构建产物，不是通用构建入口。
- 直接以普通权限启动曾出现 `service pipe unavailable`。已为两个入口绑定管理员权限，并由启动器直接启动 WinUI。核对安装后 EXE 清单、进程及 IPC，16:55 服务报告 `Shared routing control requested: True`，守护进程报告 `bridge_state=running`，双设备切换与播放自动拉回均已启用。此时未检测到电脑播放，尚未验证新版的实际播放延迟和长暂停稳定性。

### 第一版

- 2026-12-14　记录实验前版本。已核对构建脚本、设置页和守护进程的切换逻辑，未修改设备配置。
- 2026-12-14　核对 [EarPort 06ef75b](https://github.com/Anoryth/earport/tree/06ef75b0f348b9eb8d9f0dac98753940103df9fb/daemon/src) 的设备信息发布、双主机列表和音源事件。参考代码为 EarPort Contributors 的 GPL-3.0-or-later 项目。上游的 Pro 2 测试不代表本机 Pro 1 的兼容性。
- 2026-12-14　加入可撤销的 Windows SDP 设备信息记录。已在本机用独立测试连续发布和撤销两次。仅验证 Winsock 接受这条记录，耳机是否读取还需要实测。
- 2026-12-14　接入五种语言的 WinUI 开关、IPC 和配置持久化。核对了命令及状态字段，旧守护进程不提供该字段时禁用开关。实验模式暂停空闲释放，保留用户原有设置。
- 2026-12-14　完成第一版双主机路由与播放器联动。历史日志中两台设备的状态曾为 `02/01`，按上游含义有一台尚未完成连接。测试覆盖这个边界、音源事件顺序、短通知、通话保护、重复请求、暂停和恢复。
- 2026-12-14　通过 46 项常规测试和 1 项本机 SDP 发布撤销测试。运行 `cargo test --locked --manifest-path src/daemon/Cargo.toml -- --include-ignored` 会短暂发布上述设备信息。已完成 Release 构建并更新 `dist/app` 中的守护进程和 WinUI，验证守护进程文件哈希一致、五份本地化 XML 可解析。WinUI 构建仍有原有的 `IslandView.xaml.cs:59` 可空性警告。未更换桥接服务或启动器，未实测耳机与手机。
- 2026-12-14　独立复核后恢复单机播放的音频探测与故障恢复。允许匹配的音源事件补充尚未确认的主机表，单凭 `01` 状态不会暂停电脑。已增加对应回归测试。发现已有 `bridge-staging` 服务包，保留原样。
- 2026-12-14　最终 48 项测试全部通过（含 1 项本机 SDP 测试），重新发布并核对 Release 守护进程。加入 [只读日志检查脚本](scripts/check-routing.ps1)，用 8 组模拟日志复核分类与脱敏，实际日志结果为 `NONE`。尚未在真机上完成双向播放验证。后续任务分工和文档维护约定见 [AGENTS.md](AGENTS.md)。

### 2026-12-15 · Sorapods v0.1.0

补充下载、安装、托盘使用及蓝牙恢复说明，整理 Windows x64 发布包。核对启动器、前端、守护进程和桥接服务文件，守护进程测试通过 146 项、忽略 2 项。未在全新系统上安装，未复测蓝牙硬件与双设备切换。

### 2026-12-15 · Git 联合署名维护

更新联合署名邮箱，使用 `.mailmap` 统一旧提交中的同名署名。已用 `git check-mailmap` 核对映射。未改动程序和发布包，未复测硬件。

### 2026-12-15 · Sorapods 更名与托盘退出

- 启动器、WinUI、守护进程、IPC、脚本及配置目录统一更名。保留上游引用、旧版迁移入口和历史记录。首次启动时若新目录不存在，前端从旧目录复制三个设置文件。
- 托盘退出时解除窗口关闭拦截，停止重连后请求守护进程退出，分别清理通知、托盘和窗口。单击 × 仍然只隐藏主窗口。
- 四个组件构建通过，守护进程测试通过 146 项，忽略 2 项。模拟测试覆盖重复退出、清理异常、退出顺序和配置复制。WinUI 构建仍有 SQLitePCLRaw.lib.e_sqlite3 2.1.11 的 NU1903 警告。
- 未在实际桌面验证新版托盘退出、设备切换或全新安装。回归时分别在主窗打开和隐藏状态点击托盘退出，核对两个客户端进程均结束、桥接服务继续运行。

### 2026-12-15 · 更新 v0.1.0 发布包

同步新版启动器名称和安装步骤。已核对前端、守护进程、启动器和桥接服务的构建产物，未复测全新安装和硬件连接。

### 2026-12-16 · 修复 Windows 资源管理器显示空压缩包

重新打包 v0.1.0，去掉 ZIP 条目开头的 `./`，保持文件内容与下载地址不变。如旧包显示为空，请重新下载。Windows Shell 枚举结果从 0 项恢复到 6 个顶层项目，PowerShell 成功解压 563 个文件，GitHub 附件 SHA-256 与本地一致。未重新安装服务或测试耳机。


### 2026-12-16 · 一键安装与自包含启动器

新增 Install.cmd、驱动安装后登录续装和服务检测。启动器及 WinUI 自带运行时。已构建两个程序，未在干净系统上实测管理员提示、重启续装和蓝牙接管。

### 2026-12-16 · 修复安装窗口反复弹出

改用 Windows 内置管理员角色检测，直接请求一次 PowerShell 提权，失败后停止。增加安装互斥和重启后驱动缺失保护。CMD 使用 ASCII 和 CRLF。验证范围包括脚本解析、包结构与模拟提权分支。未重装驱动或重启电脑。
