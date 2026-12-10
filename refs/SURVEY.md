# refs 参考仓库技术调研（wpods / ntpods）

> 调研范围：仅拉取、只读代码调研、写本文档。未安装任何系统驱动，未改动系统配置。
> 生成时间基准：2026-12-10（Asia/Shanghai）。

## 0. 拉取信息（provenance）

| 仓库 | 本地路径 | 浅克隆 HEAD | HEAD 提交时间 | 文件数(不含 .git) | 体积 |
|---|---|---|---|---|---|
| FPNDev/wpods | `refs/wpods` | `30dc36db1c45aa4dbdfea1dbe67354eba6bac6ef` (`30dc36d`) | 2026-11-30 15:58:32 +0100 | 271 | ~7.7 MB |
| arctumn/ntpods | `refs/ntpods` | `188e45df20259b616ce155be812086259d1a2488` (`188e45d`) | 2026-10-01 08:48:10 +0100 | 214 | ~7.5 MB |

克隆命令（`--depth 1`，均已成功，exit 0）：

```powershell
git clone --depth 1 https://github.com/FPNDev/wpods.git refs/wpods
git clone --depth 1 https://github.com/arctumn/ntpods.git refs/ntpods
```

两个仓库均为 **GPL-3.0**（各自根目录 `LICENSE` 为 GNU GPL v3 全文）。

---

# A. refs/wpods

## A.1 定位

WPods：免费开源（GPL-3.0）的 Windows 10/11 AirPods 增强工具（README `release: v0.4.5`）。核心卖点：**不进入测试模式、不动 Secure Boot**——通过「把系统蓝牙适配器接管到 WinUSB + 用 usbip-win2 作为虚拟适配器交还 Windows」实现，用户态完成 HCI/L2CAP 拦截与 AAP 会话。宿主为 .NET 10（WinForms + WebView2）双进程：前台托盘/UI 应用 + LocalSystem 后台服务。

## A.2 顶层与二级目录结构

```
refs/wpods/
├─ WPods.slnx                 # 解决方案（2 个项目，仅 x64）
├─ Directory.Build.props      # 全局 MSBuild 属性（net10.0-windows/x64/warnaserror）
├─ global.json                # 固定 .NET SDK 10.0.402
├─ build.ps1                  # 主构建：版本号唯一来源 0.4.5；原生 DLL→UI→app→service→打包 Setup
├─ README.md / LICENSE / THIRD-PARTY-NOTICES.txt
├─ .github/                   # ISSUE_TEMPLATE、workflows/release.yml
├─ docs/                      # logo.png、screenshots/
├─ installer/                 # Inno Setup 脚本与安装期 PowerShell
│  ├─ WPods.iss               # Inno Setup 安装器（静默安装 usbip-win2、.NET、WebView2）
│  ├─ drivers.ps1             # 清理旧版 0.2.x 测试签名驱动（NTAPD/NTA2DPVM）
│  ├─ stereo-mic.ps1          # 升级到 0.4.3+ 时迁移无立体声麦机型设置
│  └─ low-latency.ps1
├─ native/                    # C/C++ 原生组件与构建脚本
│  ├─ helper/                 # wpods_native.dll（BLE/媒体/音频）
│  ├─ webrtc-apm/             # WebRTC APM（回声消除）
│  ├─ export/                 # ONNX 导出（python）
│  └─ build-*.ps1, fetch-*.ps1, export-models.ps1, common.ps1, PROVENANCE.txt
├─ src/
│  ├─ WPods/                  # 前台应用（WinExe, WinForms+WebView2）
│  │  ├─ Core/                # AAP 协议、连接管理、会话、设置、模型表…
│  │  ├─ Audio/               # 麦克风管线、AAC 解码、虚拟麦客户端、DSP/ONNX/增强
│  │  ├─ Ui/                  # 托盘、主窗、热键、协议、声音、WebPane
│  │  ├─ Nearby/              # BLE 邻近弹窗
│  │  ├─ locales/             # 45 种语言 JSON
│  │  └─ WPods.csproj
│  └─ WPods.Service/          # LocalSystem 后台服务（Exe）
│     └─ Engine/HciProxy*/Radio*/UsbIp/WinUsb/MicDevice/… + WPods.Service.csproj
├─ tools/                     # 图标生成
└─ ui/                        # 前端（esbuild + tsc，输出到 src/WPods/web，未提交）
   ├─ package.json(esbuild/ts/oxlint)、build.mjs、tsconfig.json
   ├─ src/{main.tsx, pages/, components/, popup/, osd/, shell/, styles/}
   └─ tools/jsx-dom.mjs
```

## A.3 构建文件与依赖

构建/工程文件：

- `WPods.slnx` — 解决方案，引用 `src/WPods/WPods.csproj` 与 `src/WPods.Service/WPods.Service.csproj`。
- `Directory.Build.props` — `TargetFramework=net10.0-windows`、`PlatformTarget=x64`、`RuntimeIdentifier=win-x64`、`Nullable`/`ImplicitUsings`、`TreatWarningsAsErrors`。
- `global.json` — SDK `10.0.402`（`rollForward: latestPatch`）。
- `src/WPods/WPods.csproj` — `WinExe`，`UseWindowsForms`，`Microsoft.Web.WebView2 1.0.4258.31`；把 `.build/native/bin/*.dll`、ONNX 模型、`LICENSE`、`THIRD-PARTY-NOTICES.txt`、`web/**`、`locales/*.json` 复制到输出。
- `src/WPods.Service/WPods.Service.csproj` — `Exe`，`AllowUnsafeBlocks`，`PublishReadyToRun`，`System.ServiceProcess.ServiceController 10.0.0`。
- `build.ps1` — 编排原生 DLL（ffmpeg / rnnoise / helper / deepfilter / webrtc-apm / 模型 fetch / 模型 export）→ 下载 usbip-win2 → `ui` 的 `npm ci && npm run build` → publish app+service → Inno Setup 打包 `dist/WPods-Setup.exe`。
- `ui/package.json`（esbuild 0.28.2、typescript 6.0.3、oxlint、hyphen），`ui/build.mjs`（`tsc -p` 类型检查后用 esbuild 打包 `main/popup/osd/css`，JSX 走 `tools/jsx-dom.mjs` 转 DOM，无 JSX runtime）。
- `installer/WPods.iss`（Inno Setup），`installer/*.ps1`（驱动清理、立体声麦迁移、低延迟），`native/build-*.ps1`、`native/fetch-usbip.ps1`、`native/fetch-models.ps1`、`native/export-models.ps1`。
- `.github/workflows/release.yml`。

依赖 / 组件：

- 运行时：.NET 10 Desktop Runtime、Microsoft Edge WebView2 Runtime（安装器按需下载且校验微软签名）。
- NuGet：`System.ServiceProcess.ServiceController`、`Microsoft.Web.WebView2`。
- 原生：FFmpeg（`avcodec-61/avutil-59/swresample-5`）、`rnnoise.dll`、`wpods_native.dll`、`deepfilter.dll` + `DeepFilterNet3_onnx.tar.gz`、`webrtc_apm.dll`、`onnxruntime.dll` + 一批 ONNX 降噪模型（dpdfnet/fastenhancer/gtcrn/nsnet2 等）。
- 第三方驱动：**usbip-win2**（Vadym Hrynchyshyn，BSD-2-Clause，微软签名），提供虚拟蓝牙适配器和虚拟麦克风；见 `THIRD-PARTY-NOTICES.txt` 及 `native/fetch-usbip.ps1`。

开源协议：**GPL-3.0**（`LICENSE`）。第三方清单位于 `THIRD-PARTY-NOTICES.txt`（约 505 KB），其中 usbip-win2 为 BSD-2-Clause。

## A.4 重点模块：WinUSB / usbip-win2 / HCI-L2CAP / Intel 适配器 / AirPods Pro 1 / 虚拟麦

### A.4.1 适配器接管与 WinUSB

- **`src/WPods.Service/RadioDriver.cs`**（~939 行）— 查找蓝牙适配器并在「系统自带 WinUSB 驱动」与「厂商原生驱动」之间切换；接管状态写入注册表 `HKLM\SOFTWARE\WPods\Service`（`RadioInstanceId`、`BoundInstances`）。绑定 WinUSB、按 `USBDevice` 类驱动切换、枚举 combined device 的 function、识别 `usbip2_ude` 虚拟设备。
- **`src/WPods.Service/WinUsb.cs`**（~723 行）— `WinUsbDevice`：直接对系统内置 WinUSB 驱动做打开/控制传输/读写；每 pipe 一个 worker；含 isochronous pipe（蓝牙 SCO/免提语音）支持、BOS 描述符与 USB 速度处理、`Urb` 抽象。
- **`src/WPods.Service/Engine.cs`**（~1028 行）— 服务总编排：绑定适配器到 WinUSB、把适配器与 WPods 麦克风通过 usbip-win2 暴露、掉线重连；**Guard**：10 分钟内 3 次接管失败则把适配器交还原生驱动，直到应用请求重试。启动 `UsbIpServer`、`MicPipeServer`、`AapPipeServer`。

### A.4.2 usbip-win2 虚拟代理

- **`src/WPods.Service/UsbIp.cs`**（~450 行）— 实现 **USB/IP 协议**（大端 48 字节 URB 头、RET_SUBMIT 等）。在 `127.0.0.1:<随机端口>` 起 **USB/IP server**，供 usbip-win2 的虚拟主机控制器 import；调用 `%ProgramFiles%\USBip\usbip.exe attach` 拉入虚拟设备；只允许自己启动的 usbip-win2 进程/驱动 import；处理 usbip-win2 的 shutdown 计划任务与重连抑制。**蓝牙适配器和 WPods 麦克风共用这套 USB/IP 线格式**。
- **`src/WPods.Service/RadioLink.cs`**（~1223 行）— 「usbip-win2 眼中的蓝牙适配器」：把 Windows 侧 USB/IP 请求落到 WinUSB 绑定的真实 radio，每 pipe 一个 worker（保序完成）；HCI 事件与 ACL 数据经 `HciProxy`；内含 SCO/eSCO 等时传输、mSBC 静音帧等免提通话音频桥接。

### A.4.3 HCI / L2CAP 拦截与转发

- **`src/WPods.Service/HciProxy.cs`**（~2171 行）— **HCI 代理**：位于 Windows 蓝牙栈与控制器之间，对 Windows **隐藏服务自身的 AAP 通道（PSM 0x1001，local CID 从 0x7F40，signaling id 从 0xC0）**、对免提的拒绝/HD voice 会话（RFCOMM）、语音链路及其完成包计数；统一管理控制器 ACL buffer（双向共享），保证自家包不插进 Windows L2CAP PDU 的分片之间。含 Intel bootloader 厂商命令/事件在 bulk pipe 的处理。
- **`src/WPods.Service/HciProxy.Avdtp.cs`**（~355 行）— HD voice 时**挂起 Windows 的 A2DP 流**（自建 AVDTP SUSPEND、丢弃 Windows 媒体包并伪完成、代答 START/SUSPEND），避免 A2DP 与语音链路互斥。
- **`src/WPods.Service/HciProxy.Voice.cs`**（~718 行）— **HD voice**：服务自己当免提音频网关，跑隐藏于 Windows 的 **eSCO 语音链路**，尝试 Apple 的 LC3 / AAC-ELD 等编解码（AAC-ELD 默认关闭）。
- **`src/WPods.Service/HandsFreeAg.cs`**（HFP 1.8 AT 命令的 AG 侧）、**`src/WPods.Service/Rfcomm.cs`**（TS 07.10 basic mode 帧/信用流控）、**`src/WPods.Service/HandsFreeAg.cs`** 与 `HciProxy` 协作实现「拒接免提但保留麦克风」。
- **`src/WPods.Service/Protocol.cs`** — 服务↔应用的本地命名管道契约（`WPods.Aap` / `WPods.Mic` / `WPods.Service`），定义 AAP 通道消息、HD voice 控制（0xF1/F2/F3）、麦克风设备与 PCM、服务状态等字节协议。

### A.4.4 Intel 蓝牙（8087:0033 / ibtusb）兼容处理

- README「Tested adapters」列出 **Intel Wi-Fi 6E AX211（USB ID `8087:0033`）**、Intel Wireless-AC 9460/9560（`8087:0AAA`）等。
- **注意**：代码中**没有字面量 `ibtusb`**；WPods 的接管与厂商驱动名无关——统一把适配器绑定到 Windows 内置 WinUSB（`RadioDriver.cs`），因此对 Intel 走的是同一套 WinUSB/USB-IP 路径，而非专用 `ibtusb` 驱动。
- 但有多处**针对 Intel 控制器/引导程序的特例**：
  - `WinUsb.cs`（~L132）：部分 Intel 适配器上报 `bcdUSB=0x0250`，需按 USB 2.0 处理以免 hub 驱动过严。
  - `HciProxy.cs`（~L184/293/1107）：Intel bootloader 会在 bulk pipe 上作答厂商命令（OGF 0x3F）；首次 `HCI_Reset` 前 bulk pipe 不是 ACL 流；`HCI_Reset` 时保留排队的 Command Complete。
  - `RadioLink.cs`（~L576）：Intel 驱动可能重复 `SET_CONFIGURATION`（约 0.1 s 内）。
  - `Engine.cs`（~L877）：AX211 切回原生驱动后栈可能半移除，导致打开失败。

### A.4.5 AirPods Pro 1 代（0x200E）支持

- **`src/WPods/Core/Models.cs`** — 机型表按 AAP `0x1D` 型号与蓝牙 product id 索引：
  `(new("AirPods Pro 1", "pro", pro1, false, false), [0x200E], ["A2084", "A2083"])`。
  Pro 1 的 `StereoMic=false`（W1/H1 芯片不支持 AAP 0x58 立体声麦流）。
- **`installer/stereo-mic.ps1`**（~L16-18）— 无立体声麦机型清单里包含 `0x200E` / `A2084,A2083`，升级时迁移其麦克风设置。
- 因 Pro 1 无立体声麦，其麦克风通过 **Windows 免提模式**或 WPods 的 **HD voice（实验）**提供（README「Supported AirPods」段落）。

### A.4.6 「开麦保持立体声 / 麦克风虚拟设备」

设计核心：**麦克风作为独立虚拟 USB 音频设备**出现，音乐仍走 A2DP 立体声，从而「开麦时保持立体声」（H2 机型支持 AAP 0x58 立体声麦流）。

- **`src/WPods.Service/MicDevice.cs`**（~466 行）— **虚拟 USB Audio Class 1 采集设备**（mono 48 kHz 16-bit，VID `0x1209` / PID `0x0001` pid.codes 共享测试 PID），设备名 `Headset (A2DP, <AirPods name>)` 或 HD voice 的 `Headset (HD, ...)`，序列号取自配对地址；交给 Windows 内置 `usbaudio` 驱动。SET_INTERFACE 表示应用开始/停止录音。经 usbip-win2 呈现给系统（非自研内核音频驱动）。
- **`src/WPods/Audio/MicPipeline.cs`**（~1691 行）— AirPods 麦到虚拟麦的管线：在应用捕获或 Mixer 播放时流式解码 AAP `0x58` AAC-ELD，实时线程（MMCSS Pro Audio）跑模式模型/增益/增强/限幅；HD voice 时改用服务的免提语音链路上行（`VoiceDecoder`）为源，下行由 `VoiceEncoder` 编码。
- **`src/WPods/Audio/VirtualMic.cs`** — WPods.Service 虚拟麦管道的客户端（命名管道 `WPods.Mic`，发送 0x10 设备信息+0x11 PCM，接收 0x12 捕获状态）。
- **`src/WPods/Audio/MicCatalog.cs`**、`Audio/Modes/*`、`Audio/Onnx/*`、`Audio/Enhance/*`、`Audio/AacDecoder.cs`、`Audio/VoiceDecoder.cs`、`Audio/VoiceEncoder.cs` — 麦克风模式（Standard/Voice Isolation/Wide Spectrum）、ONNX 降噪模型目录与权重/延迟标注、语音增强、AAC-ELD/语音编解码。
- **`src/WPods/Audio/Mixer.cs`** + **`native/helper/mixer.cpp`**（~71 KB）— 混音器。
- **`native/helper/jitter.cpp`**（抖动缓冲/时钟playout）、**`native/helper/lc3.cpp`**、**`native/webrtc-apm/webrtc_apm.cc`**（回声消除）。
- **`src/WPods.Service/HandsFreeAg.cs` + `HciProxy.Voice.cs`** — 「拒接/接管免提」，让音频保持立体声；UI 侧开关见 `ui/src/pages/windowsSettings.tsx` 的「Disable Hands-Free mode」说明。

### A.4.7 其它核心

- AAP 会话与连接：`src/WPods/Core/Aap.cs`（AACP 编解码/控制命令 id）、`AapSession.cs`、`ConnectionManager.cs`、`DeviceState.cs`、`BluetoothLink.cs`、`ServicePipes.cs`、`SettingsStore.cs`。
- 原生互操作：`src/WPods/Core/Native.cs`；`native/helper/wpods_native.{h,cpp}`（BLE 邻近扫描、媒体暂停/恢复、BT 音频连接/断开、默认输出判定等，导出 `wpn_*`）。
- 邻近弹窗：`src/WPods/Nearby/NearbyService.cs`、`Proximity.cs`。
- UI：`src/WPods/Ui/*`（WinForms 托盘 `TrayApp*.cs`、`WebPane.cs`）+ `ui/src/*`（WebView2 前端页面）。

---

# B. refs/ntpods

## B.1 定位

NTPods：Windows 10/11 的 AirPods 控制工具（GPL-3.0，源自 LibrePods 的 Windows 移植）。与 WPods **架构路线不同**：自带 **两个内核驱动**（AAP L2CAP 通道 + 虚拟麦克风），需要 **测试模式 + 关闭 Secure Boot** 安装测试签名驱动；由一个 **Rust 无界面守护进程 `ntpodsd`** 独占驱动与 AAP 会话、跑 AAC-ELD 解码，前端为 **WinUI 3** 客户端，二者经命名管道 IPC。

## B.2 顶层与二级目录结构

```
refs/ntpods/
├─ AAP Definitions.md          # 根目录的 AACP 笔记
├─ README.md / LICENSE
├─ assets/logo.png
├─ .github/                    # ISSUE_TEMPLATE、workflows/ci-windows.yml
├─ docs/                       # 协议笔记：AAP Definitions.md、control_commands.md、device-info.md、opcodes.md
└─ windows/                    # 所有 Windows 实现
   ├─ README.md                # Windows 总说明（安装/测试模式/架构/麦克风/心率）
   ├─ startup.ps1
   ├─ .gitattributes / .gitignore
   ├─ daemon/                  # Rust 守护进程 ntpodsd
   │  ├─ Cargo.toml / Cargo.lock / build.rs / fetch-ffmpeg.sh
   │  ├─ vendor/ffmpeg/        # 预置 FFmpeg（含 LICENSE-ffmpeg.txt）
   │  └─ src/                  # main.rs + aap/bt/driver/eld/gatt/hearing/hr/hrdb/le/media/micpipe/a2dp/rename/volume/devnode.rs + eld_shim.c
   ├─ ipc/                     # 共享 IPC 协议 crate（ntpods-ipc）
   │  └─ Cargo.toml + src/lib.rs
   ├─ drivers/
   │  ├─ aap/                  # NTPodsAAP：KMDF 蓝牙 L2CAP 配置驱动
   │  │  ├─ NTPodsAAP.h / Driver.c / Device.c / L2cap.c / Ioctl.c
   │  │  ├─ NTPodsAAP.inf / NTPodsAAP.vcxproj / install.ps1
   │  │  ├─ prebuilt/          # 预编译 .sys/.inf/.cat
   │  │  └─ README.md
   │  ├─ mic/                  # NTPodsMic（ACX）：虚拟麦克风驱动（Win11 22H2+ 默认）
   │  │  ├─ AudioCodec/Driver/ # AudioCodec.sln/.vcxproj/.inf, Device.cpp, Driver.cpp
   │  │  ├─ Common/            # CaptureCircuit.cpp, StreamEngine.cpp, MicPipe.{h,cpp}, SamplesCommon.vcxproj
   │  │  ├─ Inc/ Shared/       # AudioFormats.h, Public.h, Trace.h…
   │  │  ├─ prebuilt/ install.ps1 README.md
   │  └─ mic-portcls/          # NTPodsMicPC（PortCls）：旧系统/可选
   │     └─ NTPodsMicPC.vcxproj / driver.cpp / wave.cpp / topo.cpp / common.h / NTPodsMicPC.inf
   ├─ installer/               # 安装脚本与 MSI（WiX）
   │  ├─ install.ps1 / setup-common.ps1 / fix-driver.ps1 / rename-mic.ps1 / make-dist.ps1 / msi-setup.ps1
   │  ├─ msi/ (NTPods.wxs, build-msi.ps1, License.rtf)
   │  └─ tools/devcon.exe
   ├─ ipc/ (见上)
   ├─ docs/                    # daemon-ipc/PLAN.md、hires-mic/PLAN.md、heart-rate.md、aap-packet-discovery.md、aap_extract.py…
   └─ winui/                   # WinUI 3 前端（NTPods.WinUI）
      ├─ NTPods.WinUI.sln
      └─ NTPods.WinUI/         # App.xaml(.cs)、MainWindow、Controls/、Pages/、Popup/、Ipc/、Services/、Tray/、Strings/、Assets/
```

## B.3 构建文件与依赖

构建/工程文件：

- **Rust 守护进程**：`windows/daemon/Cargo.toml`（bin `ntpodsd`，edition 2021，`opt-level="s"`+`lto`+`strip`）、`Cargo.lock`、`build.rs`（对 `src/eld_shim.c` 用 `cc` 编译并链接 FFmpeg 的 `avcodec/avutil/swresample`）、`fetch-ffmpeg.sh`（下载非提交的 FFmpeg 切片）。
- **IPC crate**：`windows/ipc/Cargo.toml`（`ntpods-ipc`，serde + serde_json）。
- **驱动**：`windows/drivers/aap/NTPodsAAP.vcxproj` + `.inf`（KMDF x64）；`windows/drivers/mic/AudioCodec/Driver/AudioCodec.sln` + `AudioCodec.vcxproj` + `AudioCodec.inf`；`windows/drivers/mic/Common/SamplesCommon.vcxproj`；`windows/drivers/mic-portcls/NTPodsMicPC.vcxproj` + `.inf`。
- **前端**：`windows/winui/NTPods.WinUI.sln` + `NTPods.WinUI/NTPods.WinUI.csproj`（`net10.0-windows10.0.19041.0`，`UseWinUI`，`WindowsPackageType=None` 非打包自包含）。
- **安装/打包**：`windows/installer/msi/NTPods.wxs`（WiX 5）、`build-msi.ps1`、`make-dist.ps1`、`install.ps1`、`setup-common.ps1`、`fix-driver.ps1`、`rename-mic.ps1`；`windows/startup.ps1`。
- **CI**：`.github/workflows/ci-windows.yml`（windows-2022，winget 装 SDK+WDK，构建 3 个驱动、Inf2Cat 重生成 catalog、构建 Rust daemon 与 WinUI，产出单一自包含安装目录）。

依赖 / 组件：

- Rust 依赖（`daemon/Cargo.toml`）：`ntpods-ipc`（本地）、`serde_json`、`rusqlite 0.32`（bundled，心率历史 SQLite）、`windows-sys 0.59`（Foundation/IO/Registry/Threading/Pipes/Services/Security/DeviceAndDriverInstallation/Bluetooth）、`windows 0.58`（COM/WinRT：SMTC 耳检测暂停 media.rs、BLE 邻近 le.rs）；build-dep `cc`。
- 原生：预置 FFmpeg（`windows/daemon/vendor/ffmpeg`，AAC-ELD 解码，见 `LICENSE-ffmpeg.txt`）。
- WinUI（`NTPods.WinUI.csproj`）：`Microsoft.WindowsAppSDK 1.7.260224002`、`Microsoft.Windows.SDK.BuildTools 10.0.26100.4188`、`H.NotifyIcon.WinUI 2.4.1`、`System.Drawing.Common 10.0.0`、`Microsoft.Data.Sqlite 10.0.0`。
- 驱动来源：AAP 驱动自研（参考 MS `bthecho` + `nefarius/BthPS3`）；麦克风 ACX 驱动基于 **Microsoft ACX `AudioCodec` 样例（MIT）**，被裁剪为仅采集（`windows/drivers/mic/README.md`）。

开源协议：**GPL-3.0**（`LICENSE`）。麦克风驱动源自 MIT 的 MS 样例；FFmpeg 许可见 `vendor/ffmpeg/LICENSE-ffmpeg.txt`。

## B.4 重点模块：AACP 解析 / Rust 守护进程 / KMDF 驱动接口 / 音频虚拟麦 / WinUI

### B.4.1 AACP（AAP）协议解析

- **`windows/daemon/src/aap.rs`**（~538 行）— 「AAP 协议：出站命令 + 解析 AirPods 推送的包」。定义 `PSM_AACP=0x1001`、握手 `HANDSHAKE`、`SET_FEATURES`、`REQUEST_NOTIFS`、启动/停止高清麦流 `START_AUDIO`/`STOP_AUDIO`（AAP 0x58，源自 LibrePods PR #655）、AirPods Pro 3 心率 AACP 1.3 初始化与 `sensor_stream` 等常量与解析。
- **`windows/daemon/src/main.rs`**（~2270 行）— 守护进程主体：AAP 会话管理、battery/noise/ear 等包解析分派、IPC 服务、L2CAP 代理帧（`frame()`：u16 LE 长度 + 字节）。
- 协议文档：`docs/opcodes.md`（AACP opcode 表）、`docs/AAP Definitions.md`、`docs/control_commands.md`、`docs/device-info.md`、`windows/docs/aap-packet-discovery.md`、`windows/docs/aap_extract.py`。
- **`windows/daemon/src/hearing.rs`** — 听力辅助：AAP 控制命令 0x2C/0x33 + 经 ATT/GATT（PSM 0x001F，handle 0x2A）读改写 8 段听力图。

### B.4.2 Rust 守护进程（ntpodsd）

- **`windows/daemon/src/main.rs`** — 无控制台窗口，独占 AAP 驱动句柄，跑 AAP 会话与高清麦管线，经命名管道 IPC（NDJSON）服务托盘/主程序；单实例（命名互斥量）。
- 模块职责（均在 `windows/daemon/src/`）：
  - `bt.rs`（~366 行）— 定位已配对 AirPods 的 48 位蓝牙地址；通过开关本地 radio 上的 A2DP(0x110B)/Handsfree(0x111E) 服务实现真实音频连接/断开。
  - `driver.rs`（~215 行）— **NTPodsAAP 驱动用户态桥**：按设备接口 GUID `{C0FFEE00-1337-4A5B-9E6F-A1B2C3D4E5F6}` `SetupDi` 枚举 + `CreateFile`/`DeviceIoControl`；定义 IOCTL 码（CONNECT/SEND/RECEIVE/GET_STATUS/ATT_SEND/ATT_RECEIVE）。
  - `micpipe.rs`（~208 行）— 向虚拟麦 `\\.\NTPodsMic` 的控制设备写 PCM（`IOCTL_NTPODS_MIC_WRITE_PCM=0x0022A000`、`IOCTL_NTPODS_MIC_STATUS=0x00226004`），并检测当前加载的是 ACX 还是 PortCls 麦驱动。
  - `a2dp.rs`（~95 行）— 高清麦使 AirPods 进入双向「通话」模式后，切换 A2DP 服务 OFF→ON 恢复立体声。
  - `eld.rs`/`eld_shim.c` — AAC-ELD 解码（FFmpeg libavcodec）封装。
  - `le.rs`（~95 行）— 被动 BLE 邻近广告监听（Apple 0x004C / 0x07 Proximity Pairing），仅在断开时扫描。
  - `gatt.rs`（~166 行）— 经 ATT（PSM 0x001F）做一次性 GATT 服务/特征发现（实验，客户端角色，只读）。
  - `hr.rs`（~465 行）— AirPods Pro 3 RTBuddy 心率帧重组与解码；`hrdb.rs` — SQLite 心率历史（`%LOCALAPPDATA%\NTPods\heart-rate.sqlite3`）。
  - `media.rs`（SMTC 耳检测自动暂停）、`volume.rs`（音量/静音 WASAPI）、`rename.rs`（重命名）、`devnode.rs`（设备节点）。
- IPC 协议：**`windows/ipc/src/lib.rs`**（~224 行）— 定义单向双管道 `\\.\pipe\NTPods-events`（daemon 只写）/`NTPods-cmds`（daemon 只读），以及 L2CAP 代理 `NTPods-l2cap-rx/tx`（u16 LE 长度前缀）；`Command`/`Event`/`Snapshot`/`Battery` 等 serde 类型。设计文档 `windows/docs/daemon-ipc/PLAN.md`。

### B.4.3 KMDF 驱动接口（IOCTL / L2CAP 透传边界）

**NTPodsAAP（`windows/drivers/aap/`）** — 开源 **KMDF 蓝牙 L2CAP profile 驱动**：绑定 AirPods 广播的 AAP SDP 服务（`BTHENUM\{74ec2172-0bad-4d01-8f77-997b2be0722a}`），在**内核态**打开到 PSM 0x1001 的 L2CAP 通道（用户态 Winsock 打不开），再通过 `DeviceIoControl` 桥接到用户态。

- **`NTPodsAAP.h`** — IOCTL 契约与设备上下文：
  - 设备接口 GUID `GUID_DEVINTERFACE_NTPODSAAP={C0FFEE00-1337-...}`，`FILE_DEVICE_NTPODS=0x8000`；
  - IOCTL：`CONNECT 0x800{u64 addr;u16 psm}`、`DISCONNECT 0x801`、`SEND 0x802`、`RECEIVE 0x803`、`GET_STATUS 0x804`、`ATT_SEND 0x805`、`ATT_RECEIVE 0x806`；
  - `DEVICE_CONTEXT`（BTH profile 接口、IoTarget、L2CAP channel、ATT server/channel 状态）；**L2CAP 透传边界**即为「内核 L2CAP 通道 ↔ 用户态原始 AAP 字节」。
- **`Driver.c`** — `DriverEntry`、`WdfDriverCreate`、设备创建、IOCTL 队列。
- **`Device.c`** — PnP：向 BTHENUM 父设备查询 `BTH_PROFILE_DRIVER_INTERFACE`，取 `IoTarget`（BRB 提交到 bthport）。
- **`L2cap.c`**（~687 行）— 用 **BRB（Bluetooth Request Block）** 经 `IOCTL_INTERNAL_BTH_SUBMIT_BRB` 同步提交到蓝牙栈实现 connect/disconnect/send/receive；L2CAP Basic 模式（ERTM 不被 bthport 序列化）；ATT（PSM 0x001F）按需懒打开。
- **`Ioctl.c`**（~169 行）— 用户态 `DeviceIoControl` → L2CAP 操作桥；`EvtFileClose` 时释放通道避免泄漏。
- `NTPodsAAP.inf` 绑定 AAP 服务 PDO；`README.md` 详述绑定技巧、IOCTL 契约、构建与测试签名。

### B.4.4 音频 / 虚拟麦克风

- **`windows/drivers/mic/`（NTPodsMic, ACX）** — 默认于 Win11 22H2+ 的虚拟音频（仅采集）驱动，基于 MS ACX `AudioCodec` 样例：
  - `Common/CaptureCircuit.cpp`（~799 行）— 采集电路；`Common/StreamEngine.cpp`（~996 行）— 虚拟流引擎（`ProcessPacket` 从 ring 取 PCM）；
  - `Common/MicPipe.{h,cpp}` — 全局环形缓冲 + 控制设备 `\\.\NTPodsMic` 的 `IOCTL_NTPODS_MIC_WRITE_PCM`（用户态推 PCM）/`IOCTL_NTPODS_MIC_STATUS`（捕获活跃计数，驱动 daemon 自动开关高清麦流）；48 kHz mono 16-bit，~100 ms 有界延迟；
  - `AudioCodec/Driver/Device.cpp`、`Driver.cpp`、`AudioCodec.inf`、`AudioCodec.sln/.vcxproj`；`prebuilt/`。
- **`windows/drivers/mic-portcls/`（NTPodsMicPC）** — PortCls 版虚拟麦（Win10 2004+/旧 Win11 可选），同 `\\.\NTPodsMic` 控制设备：`driver.cpp`、`wave.cpp`、`topo.cpp`、`NTPodsMicPC.vcxproj/.inf`。
- 音频链路：`daemon/src/eld.rs`（AAC-ELD 解码）+ `micpipe.rs`（喂 ring）+ `a2dp.rs`（恢复立体声）；设计见 `windows/docs/hires-mic/PLAN.md`。
- 心率：`hr.rs`/`hrdb.rs`，设计 `windows/docs/heart-rate.md`。

### B.4.5 WinUI 前端

- **`windows/winui/NTPods.WinUI/`** — 原生 **WinUI 3** 客户端（`ntpods-winui`），常驻托盘、关闭即隐藏，是 daemon 的 IPC 客户端：
  - `App.xaml(.cs)`、`MainWindow.xaml(.cs)`（主窗，`Pages/DevicePage`、`Pages/SettingsPage`）；
  - `Controls/`（`BatteryCard`、`NoiseControlCard`、`AdaptiveNoiseCard`、`VolumeCard`、`MicCard`、`HearingAidCard`、`HeartRateCard`、`MultipointCard`、`DeviceHeader`、`FeaturesCard`）；
  - `Popup/`（`IslandWindow`/`IslandView` 灵动岛式弹窗、`TrayMenuWindow`/`TrayMenuView`、`ConnectPromptWindow`）；`Tray/TrayController.cs`（托盘）；
  - `Ipc/DaemonClient.cs`（双单向管道客户端，可自动拉起 daemon）+ `Ipc/Messages.cs`；
  - `Services/`（`AppSettings`、`HeartRateHistory`、`Notifier`、`OverlayText`、`DeviceArt`、`Loc`/`Localize`、`StartupService`）；
  - `Strings/{en-US,es-ES,fr-FR,pt-PT}/Resources.resw`；`Assets/`（各机型渲染图）。
- 设计/说明 `windows/winui/README.md`、`windows/README.md`。

---

# C. 两个仓库的架构对比（速览）

| 维度 | wpods | ntpods |
|---|---|---|
| 驱动策略 | **零自研内核驱动**：接管适配器到系统内置 WinUSB + usbip-win2 虚拟适配器/虚拟麦；Secure Boot 可保持开启，无需测试模式 | **自带 2 个内核驱动**（AAP L2CAP KMDF + ACX/PortCls 虚拟麦），测试签名，需 **Test Mode + 关 Secure Boot** |
| 蓝牙访问 | 用户态 **HCI 代理**拦截/转发（`HciProxy`），隐藏自有 PSM/RFCOMM/AVDTP | 内核态 **KMDF profile 驱动**在 bthport 上直接开 L2CAP PSM 0x1001（`NTPodsAAP`） |
| 虚拟麦克风 | 虚拟 **USB Audio Class 1** 设备（`MicDevice`，VID 1209/PID 0001）经 usbip-win2 呈现，系统 `usbaudio` 驱动 | 自研 **内核音频驱动**（ACX `AudioCodec` / PortCls），控制设备 `\\.\NTPodsMic` |
| 守护结构 | LocalSystem 服务（`WPods.Service`）+ WinForms/WebView2 前台 | Rust `ntpodsd` 守护 + WinUI 3 前台，命名管道 IPC |
| 「开麦保持立体声」 | 支持 H2 机型 AAP 0x58 立体声麦流；旧机型走 HD voice（服务当 AG 跑 eSCO） | 高清麦（AAC-ELD 0x58）走虚拟麦；开麦时 AirPods 进入双向模式会降为单声道，停止后 `a2dp.rs` 恢复立体声 |
| 前端技术 | WinForms + WebView2（TS/TSX via esbuild） | WinUI 3（XAML/C#），WindowsAppSDK 1.7 |
| 语言/运行时 | .NET 10 + C/C++ 原生 DLL | Rust + C/C++（WDK 驱动）+ C# WinUI |
| 协议 | GPL-3.0 | GPL-3.0 |

> 说明：两仓库均在 `docs/` 内提供了 AACP/AAP 协议笔记；wpods 侧偏向「整机适配器接管 + 用户态 HCI 代理」，ntpods 侧偏向「内核 L2CAP profile 驱动 + 双驱动 + Rust 守护」。

---

# D. 关键文件路径清单（便于后续实现参考）

## refs/wpods（更贴近「WinUSB + usbip-win2 + HCI 代理 + 虚拟 USB 麦」路线）

- 适配器接管 / WinUSB：`refs/wpods/src/WPods.Service/RadioDriver.cs`、`WinUsb.cs`、`Engine.cs`
- usbip-win2 虚拟代理：`refs/wpods/src/WPods.Service/UsbIp.cs`、`RadioLink.cs`
- HCI / L2CAP 拦截转发：`refs/wpods/src/WPods.Service/HciProxy.cs`、`HciProxy.Avdtp.cs`、`HciProxy.Voice.cs`、`HandsFreeAg.cs`、`Rfcomm.cs`
- 虚拟麦 / 开麦立体声：`refs/wpods/src/WPods.Service/MicDevice.cs`、`refs/wpods/src/WPods/Audio/MicPipeline.cs`、`VirtualMic.cs`、`MicCatalog.cs`、`Models.cs`
- 管道协议：`refs/wpods/src/WPods.Service/Protocol.cs`
- AirPods Pro 1（0x200E）：`refs/wpods/src/WPods/Core/Models.cs`、`refs/wpods/installer/stereo-mic.ps1`
- 构建：`refs/wpods/WPods.slnx`、`Directory.Build.props`、`global.json`、`build.ps1`、`src/WPods/WPods.csproj`、`src/WPods.Service/WPods.Service.csproj`、`installer/WPods.iss`、`ui/build.mjs`

## refs/ntpods（更贴近「KMDF L2CAP 驱动 + Rust 守护 + 双驱动虚拟麦 + WinUI」路线）

- AACP 解析：`refs/ntpods/windows/daemon/src/aap.rs`、`refs/ntpods/windows/daemon/src/main.rs`、`refs/ntpods/docs/opcodes.md`
- Rust 守护：`refs/ntpods/windows/daemon/Cargo.toml`、`build.rs`、`src/{bt,driver,micpipe,a2dp,eld,le,gatt,hearing,hr,hrdb,media,volume,rename,devnode}.rs`
- KMDF 驱动接口：`refs/ntpods/windows/drivers/aap/NTPodsAAP.h`、`Driver.c`、`Device.c`、`L2cap.c`、`Ioctl.c`、`NTPodsAAP.vcxproj`、`README.md`
- 虚拟麦驱动：`refs/ntpods/windows/drivers/mic/Common/{CaptureCircuit.cpp,StreamEngine.cpp,MicPipe.h,MicPipe.cpp}`、`drivers/mic/AudioCodec/Driver/*`、`drivers/mic-portcls/*`
- IPC：`refs/ntpods/windows/ipc/src/lib.rs`、`windows/docs/daemon-ipc/PLAN.md`
- WinUI 前端：`refs/ntpods/windows/winui/NTPods.WinUI/{App.xaml.cs,MainWindow.xaml.cs,Ipc/DaemonClient.cs,Controls,Pages,Popup,Tray}`、`NTPods.WinUI.csproj`
- 构建/CI：`refs/ntpods/.github/workflows/ci-windows.yml`、`windows/installer/msi/NTPods.wxs`、`windows/installer/setup-common.ps1`
