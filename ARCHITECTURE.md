# Sorapods / AirPodsBridge 技术架构与使用手册

> 适用平台：Windows 10/11 x64 · 目标机型：Intel Wi-Fi 6E AX211 蓝牙适配器（USB `8087:0033`）+ AirPods Pro 1（`0x200E`）
> 本手册描述本仓库交付的三层架构、免测试模式的设计取舍、针对本机硬件的定制优化、安装启用、日常使用与一键回滚。

---

## 1. 总览：三大组件与数据流

本方案把参考项目 `wpods`（WinUSB + usbip-win2 + 用户态 HCI 代理）与 `sorapods`（Rust 守护进程 + WinUI 3 前端）的最佳实践融合为**零自研内核驱动**的三层结构：

```
┌──────────────────────────────────────────────────────────────────────────┐
│                             用户态应用层                                    │
│                                                                          │
│   Sorapods.WinUI (sorapods-winui.exe)                                        │
│   ├─ 托盘常驻 / 主窗 / 灵动岛弹窗 / 电量・降噪・听力图等卡片                   │
│   └─ IPC 客户端：\\.\pipe\Sorapods-events / Sorapods-cmds  (NDJSON)            │
└───────────────▲───────────────────────────────────────────┬──────────────┘
                │ 事件 (只写)                                │ 命令 (只读)
                │                                            ▼
┌───────────────┴──────────────────────────────────────────────────────────┐
│                           守护进程层（用户态）                              │
│                                                                          │
│   sorapodsd (sorapodsd.exe)                                                  │
│   ├─ AAP 会话管理（PSM 0x1001）・电池 / 降噪 / 入耳检测 / 心率解析            │
│   ├─ 高清麦 AAC-ELD 解码 → 虚拟麦 PCM 管线                                 │
│   └─ 经命名管道向 AirPodsBridge.Service 请求 L2CAP 代理帧                    │
└───────────────▲──────────────────────────────────────────────────────────┘
                │ 命名管道（AAP L2CAP 代理帧：u16 LE 长度 + 字节）
                ▼
┌──────────────────────────────────────────────────────────────────────────┐
│                      桥接服务层（LocalSystem 服务）                         │
│                                                                          │
│   AirPodsBridge.Service (AirPodsBridge.Service.exe)                      │
│   ├─ RadioDriver：把 Intel AX211 从厂商原生驱动切到内置 WinUSB             │
│   ├─ WinUsb / RadioLink：直接与适配器做控制/批量/等时传输                    │
│   ├─ HciProxy：在 Windows 蓝牙栈与控制器之间拦截/转发 HCI、隐藏自有 PSM       │
│   └─ UsbIpServer：以 USB/IP 协议把适配器与虚拟麦交给 usbip-win2             │
└───────────────▲──────────────────────────────────────────────────────────┘
                │ 本地 127.0.0.1 USB/IP + WinUSB
                ▼
        usbip-win2（微软签名）虚拟 USB 总线  ⟷  物理 USB 蓝牙适配器 (AX211)
                │
                ▼
        Windows 原生蓝牙栈 (BTHUSB / ibtusb) 看到一台「虚拟适配器」，
        AirPods Pro、Joy-Con 等全部蓝牙设备照常配对连接。
```

**关键点**：AirPodsBridge.Service 独占真实适配器并通过 usbip-win2 把一台「虚拟蓝牙适配器」交还给 Windows。于是系统蓝牙栈以为一切正常（AirPods、Joy-Con、键鼠都能用），而 Sorapods 的 AAP 通道与麦克风数据则在用户态被截取、转发。

### 组件职责一览

| 组件 | 产物 | 语言/运行时 | 关键职责 |
|---|---|---|---|
| `AirPodsBridge.Service` | `dist/bridge/AirPodsBridge.Service.exe` | C# / .NET 10，`LocalSystem` 服务 | 适配器接管、WinUSB 读写、HCI/L2CAP 代理、USB/IP 服务、虚拟麦呈现 |
| `sorapodsd` | `dist/app/sorapodsd.exe` | Rust（`opt-level=s` + LTO + strip） | AAP 会话、协议解析、高清麦解码、事件/命令 IPC |
| `Sorapods.WinUI` | `dist/app/sorapods-winui.exe` | C# / WinUI 3（WindowsAppSDK 1.7） | 托盘与主窗 UI、设备控制、设置、历史记录 |

> `sorapodsd.exe` 与 `sorapods-winui.exe` **必须同目录**：托盘按文件名拉起守护进程，二者靠命名管道通信。

---

## 2. 为什么免测试模式、且保持 Secure Boot 开启

参考项目 `sorapods` 自带两个**自研内核驱动**（KMDF L2CAP 驱动 + ACX/PortCls 虚拟麦驱动），必须对驱动做测试签名，从而要求开启 **Test Mode** 并**关闭 Secure Boot**——这会降低整机安全基线。

本方案刻意**不加载任何自研内核驱动**，因此完全不需要测试模式：

1. **适配器接管走系统内置驱动**：把 Intel AX211 绑定到 Windows 自带的 **WinUSB**（`RadioDriver`），用户态直接做 USB 控制/批量/等时传输，无需写 `.sys`。
2. **虚拟适配器由微软签名的 usbip-win2 提供**：`UsbIpServer` 实现 USB/IP 协议，usbip-win2（BSD-2-Clause、**微软签名**）作为虚拟 USB 主机控制器把适配器交还系统；符合 Secure Boot 的签名要求。
3. **AAP 通道在用户态截取**：`HciProxy` 在系统蓝牙栈与控制器之间拦截 HCI，隐藏服务自用的 PSM `0x1001`/RFCOMM/AVDTP，Windows 侧完全无感，无需内核 L2CAP profile 驱动。

> 结论：因为没有任何未签名的内核组件，**Test Mode 关闭、Secure Boot 可保持开启**，整机安全与系统更新兼容性都不受影响。这也是选择本方案而非纯 `sorapods` 驱动路线的根本原因。

---

## 3. 针对本机硬件的定制优化

### 3.1 Intel AX211（USB `8087:0033`）

`RadioDriver` 把该适配器作为**首选目标**（`PreferredAdapter` 前缀匹配），并针对 Intel 控制器做了多处特化：

- **USB 描述符兼容**：部分 Intel 适配器上报 `bcdUSB=0x0250`，按 USB 2.0 处理，避免集线器/主机控制器驱动过严拒绝。
- **引导程序（bootloader）行为**：Intel bootloader 会在 bulk pipe 上应答厂商命令（OGF `0x3F`）；首次 `HCI_Reset` 前 bulk pipe 尚不是 ACL 流，且需要保留排队中的 Command Complete。
- **重复配置**：Intel 驱动可能在约 0.1 s 内重复 `SET_CONFIGURATION`，链路层做幂等处理。
- **半移除恢复**：从原生驱动切回时，Intel 的驱动栈可能「半移除」导致打开失败——`Engine` 记录失败并重试/交给 `--restore-native`/`--guard` 处理。

### 3.2 AirPods Pro 1（蓝牙 product id `0x200E`，型号码 `A2084/A2083`）

- 机型表按 AAP `0x1D` 型号与 product id `0x200E` 索引为 **AirPods Pro 1**。
- Pro 1 采用 W1/H1 芯片，**不支持 AAP `0x58` 立体声麦流**（`StereoMic=false`）：其麦克风改走 Windows 免提模式或 HD voice 实验路径；升级迁移脚本对无立体声麦机型（含 `0x200E`）单独处理麦克风设置。
- 常规能力（电量、降噪/通透切换、入耳检测、重命名等）走标准 AAP 通道，`sorapodsd` 统一解析。

### 3.3 与 Joy-Con 等其它蓝牙设备共存

- 因为 Windows 看到的是一台**由 usbip-win2 提供的常驻虚拟适配器**，Joy-Con（蓝牙 HID 手柄）、键鼠、耳机等其它设备照常连接、无需任何额外配置。
- 桥接服务只「借用」物理适配器的 HCI/L2CAP 通道并隐藏自己专用的 PSM，对其它蓝牙设备的连接与音频链路不产生干扰；`HciProxy` 统一管理控制器 ACL 缓冲，保证自身数据包不会插入 Windows 侧 L2CAP PDU 的分片之间。
- 蓝牙 SCO/免提语音（`RadioLink` 的等时 pipe）与 A2DP 播放互斥时，`HciProxy.Avdtp` 会妥善挂起/恢复 A2DP 流，避免「一开麦就掉立体声」的副作用。

---

## 4. 首次安装启用（3 步）

> 全部脚本位于 `scripts\`。仅 `install-usbip.ps1`、`install-service.ps1`、`restore-native.ps1` 会改动系统；其余为构建/启动脚本。

### 第 1 步：构建全部产物
```powershell
.\scripts\build.ps1          # 或 .\scripts\build.ps1 -Clean 从零重建
```
产出：
- `dist\bridge\AirPodsBridge.Service.exe`
- `dist\app\sorapodsd.exe` 与 `dist\app\sorapods-winui.exe`（同目录）

### 第 2 步：安装 usbip-win2 虚拟总线并重启
```powershell
.\scripts\install-usbip.ps1   # 下载 v0.9.8.1、强制校验 SHA-256、以管理员运行安装器
# 安装完成后【重启电脑】，让虚拟总线初始化
```
> 仅想提前下载校验而不安装时可加 `-DownloadOnly`；已安装需强制重下加 `-Force`。

### 第 3 步：安装并启动服务 + 打开前端
```powershell
.\scripts\install-service.ps1     # 注册 LocalSystem 服务（--install）并打印 --status
.\scripts\start-app.ps1           # 打开 Sorapods.WinUI 托盘前端
```
> 只想装好但暂不启动服务可加 `.\scripts\install-service.ps1 -NoStart`。

---

## 5. 日常使用

- **打开前端**：`.\scripts\start-app.ps1`（或直接运行 `dist\app\sorapods-winui.exe`）。程序常驻托盘，关闭窗口即隐藏。
- **服务状态**：`dist\bridge\AirPodsBridge.Service.exe --status`（服务状态、绑定的适配器实例、是否处于 guard 保护态）。
- **重新构建**：改动代码后再次 `.\scripts\build.ps1`；仅构建某层也可直接调用对应的 `dotnet publish` / `cargo build`。
- **守护进程**：`sorapods-winui.exe` 会在需要时自动拉起 `sorapodsd.exe`，二者通过命名管道 `Sorapods-events` / `Sorapods-cmds` 通信，无需手动启动守护进程。

---

## 6. 一键紧急安全回滚

需要立刻把蓝牙适配器交还 Windows 原生驱动（如服务异常、耳机/手柄异常、准备卸载）时：

```powershell
.\scripts\restore-native.ps1              # 停止服务 + 交还原生驱动 + 展示 AX211 驱动状态
.\scripts\restore-native.ps1 -Uninstall   # 额外彻底卸载 AirPodsBridgeService 服务
```

该脚本会：
1. 校验管理员权限；
2. 停止 `AirPodsBridgeService`（若存在）；
3. 执行 `AirPodsBridge.Service.exe --restore-native`，把适配器从 WinUSB 切回原生驱动；
4. `-Uninstall` 时再执行 `--uninstall` 彻底删除服务；
5. 用 `pnputil /enum-devices /instanceid "USB\VID_8087&PID_0033\*"` 展示 Intel AX211 当前驱动，若出现 `ibtusb` / `BTHUSB` 即表示已安全回归原生蓝牙栈。

> 回滚后建议重启电脑，使蓝牙栈完全恢复到出厂原生状态。usbip-win2 若不再需要，可在「应用和功能」中单独卸载。

---

## 7. 目录结构

```
airpods/
├─ src/
│  ├─ bridge/            AirPodsBridge.Service（C#，LocalSystem 服务）
│  ├─ daemon/            sorapodsd（Rust 守护进程）
│  ├─ ipc/               sorapods-ipc（Rust IPC 协议 crate）
│  └─ winui/Sorapods.WinUI Sorapods.WinUI（C# / WinUI 3 前端）
├─ scripts/
│  ├─ build.ps1          一键构建（-Clean）
│  ├─ install-usbip.ps1  安装 usbip-win2 v0.9.8.1（-Force / -DownloadOnly）
│  ├─ install-service.ps1 安装/启动服务（-NoStart）
│  ├─ restore-native.ps1 一键安全回滚（-Uninstall）
│  └─ start-app.ps1      启动 WinUI 前端
├─ dist/                 构建产物（bridge/ 与 app/）
├─ deps/                 依赖缓存（USBip-0.9.8.1-x64.exe）
└─ ARCHITECTURE.md       本文件
```

---

## 8. 开源协议与致谢

本项目的架构与实现大量参考了以下优秀的开源项目，谨致谢忱：

- **wpods**（<https://github.com/FPNDev/wpods>）—— GPL-3.0。WinUSB + usbip-win2 接管方案、HCI 代理、虚拟麦思路的重要来源。
- **ntpods**（<https://github.com/arctumn/ntpods>）—— GPL-3.0。AAP 协议解析、Rust 守护进程与 WinUI 3 前端的结构参考。
- **usbip-win2**（<https://github.com/vadimgrn/usbip-win2>，Vadym Hrynchyshyn）—— BSD-2-Clause，**微软签名**。提供虚拟 USB 总线与虚拟适配器/麦克风承载能力。

按上述项目的许可要求，本项目整体以 **GPL-3.0** 发布；其中 usbip-win2 组件按其 **BSD-2-Clause** 许可使用，其版权与许可声明保留在依赖来源处。使用与再分发时请遵守相应协议。
