using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Microsoft.Win32;

namespace Sorapods.Launcher;

/// <summary>
/// 原生无黑框启动器：双击 Sorapods.exe 即可启动 Sorapods。
///
/// 职责：
///   1. 定位同目录下的 dist\app\sorapods-winui.exe（单文件发布时 AppContext.BaseDirectory 即 exe 所在目录）。
///   2. 以管理员权限检查 AirPodsBridgeService 状态，在服务未运行时请求启动。
///   3. 单实例防重复：WinUI 前端已在运行时唤起其主窗口（而不是再起第二个托盘图标）。
///   4. 支持 --tray / --minimized（静默常驻托盘）与 --restart（先温和结束旧实例再重启）。
/// 仅使用 .NET 10 BCL + Win32 P/Invoke（advapi32.dll / user32.dll），零外部 NuGet 依赖。
/// </summary>
internal static class Program
{
    // ---- Win32 常量 ------------------------------------------------------
    private const uint SC_MANAGER_CONNECT   = 0x0001;
    private const uint SERVICE_QUERY_STATUS = 0x0004;

    private const uint SERVICE_STOPPED         = 1;
    private const uint SERVICE_START_PENDING   = 2;
    private const uint SERVICE_STOP_PENDING    = 3;
    private const uint SERVICE_RUNNING         = 4;
    private const uint SERVICE_CONTINUE_PENDING = 5;
    private const uint SERVICE_PAUSE_PENDING   = 6;
    private const uint SERVICE_PAUSED          = 7;

    private const int ERROR_SERVICE_DOES_NOT_EXIST = 1060;

    private const uint MB_OK               = 0x00000000;
    private const uint MB_YESNO            = 0x00000004;
    private const uint MB_ICONERROR        = 0x00000010;
    private const uint MB_ICONQUESTION     = 0x00000020;
    private const uint MB_ICONWARNING      = 0x00000030;
    private const uint MB_ICONINFORMATION  = 0x00000040;
    private const int IDYES                = 6;

    private const int SW_SHOW      = 5;
    private const int SW_RESTORE   = 9;

    private const string ServiceName = "AirPodsBridgeService";
    private const string WinUIExeName = "sorapods-winui.exe";
    private const string WinUIProcessName = "sorapods-winui";
    private const string DaemonExeName = "sorapodsd.exe";
    private const string DaemonProcessName = "sorapodsd";
    private const string MainWindowTitle = "Sorapods";
    private const string WinUIWindowClass = "WinUIDesktopWin32WindowClass";
    private const string CommandsPipeName = "Sorapods-cmds";
    private const string BridgeStatusPipeName = "AirPodsBridge.Service";

    [STAThread]
    private static int Main(string[] args)
    {
        bool isRestart = HasFlag(args, "--restart");
        bool isTray = HasFlag(args, "--tray") || HasFlag(args, "--minimized");

        // ---- 定位前端程序路径 --------------------------------------------
        string baseDir = AppContext.BaseDirectory;
        string appDir = Path.Combine(baseDir, "dist", "app");
        string appExe = Path.Combine(appDir, WinUIExeName);

        if (!File.Exists(appExe))
        {
            ShowMessage(
                "未找到前端程序：\r\n" + appExe + "\r\n\r\n" +
                "请先在仓库根目录运行 scripts\\build.ps1 完成构建，\r\n然后再双击 Sorapods.exe 启动。",
                "Sorapods",
                MB_OK | MB_ICONERROR);
            return 1;
        }

        if (Process.GetProcessesByName("ntpods-winui").Length > 0 ||
            Process.GetProcessesByName("ntpodsd").Length > 0)
        {
            ShowMessage("旧版 NTPods 进程仍在运行。请退出旧版，若托盘图标已消失，请在任务管理器中结束旧版前端。", "Sorapods", MB_OK | MB_ICONERROR);
            return 1;
        }

        // ---- --restart：先强制清理旧实例 --------------------------------
        if (isRestart)
        {
            int cleanupResult = ForceCleanupExistingInstances();
            if (cleanupResult != 0)
            {
                return cleanupResult;
            }
        }

        // ---- 若存在待更新的桥接服务包（dist\bridge-staging）或客户端包（dist\app-staging），
        //      利用当前管理员权限自动热替换 ----
        bool appStaged = HasStagedAppUpdate(baseDir);
        bool bridgeStaged = HasStagedBridgeUpdate(baseDir);
        if ((appStaged || bridgeStaged) && !isRestart)
        {
            // 先温和结束旧客户端，释放 dist\app 文件锁并避免服务重启后托盘停留在旧状态。
            int cleanupResult = ForceCleanupExistingInstances();
            if (cleanupResult != 0)
            {
                return cleanupResult;
            }
        }
        bool appUpdated = appStaged && ApplyStagedAppUpdateIfPresent(baseDir);
        bool bridgeUpdated = bridgeStaged && ApplyStagedBridgeUpdateIfPresent(baseDir);

        // ---- 确保后台服务在运行 ------------------------------------------
        if (!EnsureServiceRunning())
        {
            // 用户在“未检测到服务”提示里选择了“否”：直接退出。
            return 0;
        }
        if (bridgeUpdated)
        {
            // 服务刚热替换并重新拉起：轮询桥接状态管道，进入 Running 即立刻放行（通常 ~250ms），
            // 不再固定 Sleep(3500) 导致 Windows 先于 sorapodsd 自动连上耳机而错过 Apple PnP SDP。
            WaitForBridgeRunningPipe(1500);
        }

        // ---- 单实例防重复（--restart 或刚完成热替换时跳过） --------------
        if (!isRestart && !bridgeUpdated && !appUpdated)
        {
            Process[] running = SafeGetWinUIProcesses();
            if (running.Length > 0)
            {
                if (isTray)
                {
                    // 托盘常驻模式下若已有实例，静默退出，避免多个托盘图标。
                    DisposeAll(running);
                    return 0;
                }

                if (TryActivateMainWindow(running))
                {
                    DisposeAll(running);
                    return 0;
                }

                DisposeAll(running);

                // 进程在后台运行却无法唤起主窗口（托盘图标丢失，或旧进程权限不一致）。
                // 不用死胡同式提示：询问用户是否强制清理残留进程并重启。
                uint answer = MessageBoxW(
                    IntPtr.Zero,
                    "检测到 Sorapods 正在后台运行，但无法唤起窗口（可能托盘图标丢失或旧进程权限不一致）。\r\n\r\n" +
                    "是否自动清理后台残留进程并重新启动 Sorapods？",
                    "Sorapods",
                    MB_YESNO | MB_ICONQUESTION);

                if (answer != IDYES)
                {
                    // 用户选择“否”：直接退出，不动现有进程。
                    return 0;
                }

                // 用户选择“是”：强制清理旧进程，然后正常拉起一个全新的前端。
                int cleanupResult = ForceCleanupExistingInstances();
                if (cleanupResult != 0)
                {
                    return cleanupResult;
                }
            }
        }

        // ---- 启动前端（透传除 --restart 外的参数） ----------------------
        string[] forwardArgs = Array.FindAll(
            args, a => !string.Equals(a, "--restart", StringComparison.OrdinalIgnoreCase));
        return LaunchApp(appExe, appDir, forwardArgs);
    }

    // =====================================================================
    // 启动前端
    // =====================================================================
    private static int LaunchApp(string exePath, string workingDir, string[] forwardArgs)
    {
        try
        {
            // The launcher is already elevated. Start the app directly in this
            // interactive session without a second shell/elevation round trip.
            var psi = new ProcessStartInfo(exePath)
            {
                WorkingDirectory = workingDir,
                UseShellExecute = false,
            };
            foreach (var arg in forwardArgs) psi.ArgumentList.Add(arg);
            Process.Start(psi);
            return 0;
        }
        catch (Exception ex)
        {
            ShowMessage(
                "启动 Sorapods 前端失败：\r\n" + ex.Message,
                "Sorapods",
                MB_OK | MB_ICONERROR);
            return 1;
        }
    }

    // =====================================================================
    // 若 dist\app-staging 存在待替换文件（如 sorapodsd.exe / sorapods-winui.exe），
    // 在旧前端与守护进程已结束之后覆盖到 dist\app\ 并清理 staging 目录。
    // =====================================================================
    private static bool HasStagedAppUpdate(string baseDir)
    {
        string stagingDir = Path.Combine(baseDir, "dist", "app-staging");
        return Directory.Exists(stagingDir) && Directory.GetFiles(stagingDir).Length > 0;
    }

    private static bool ApplyStagedAppUpdateIfPresent(string baseDir)
    {
        string stagingDir = Path.Combine(baseDir, "dist", "app-staging");
        if (!Directory.Exists(stagingDir))
        {
            return false;
        }
        string[] files = Directory.GetFiles(stagingDir);
        if (files.Length == 0)
        {
            return false;
        }
        string appDir = Path.Combine(baseDir, "dist", "app");
        try
        {
            Directory.CreateDirectory(appDir);
            foreach (string src in files)
            {
                string dst = Path.Combine(appDir, Path.GetFileName(src));
                // 给刚退出的旧进程最多 2 秒释放文件句柄。
                for (int attempt = 0; ; attempt++)
                {
                    try
                    {
                        File.Copy(src, dst, overwrite: true);
                        break;
                    }
                    catch (IOException) when (attempt < 10)
                    {
                        Thread.Sleep(200);
                    }
                }
            }
            Directory.Delete(stagingDir, recursive: true);
            return true;
        }
        catch (Exception ex)
        {
            ShowMessage(
                "自动更新 Sorapods 客户端文件失败：\r\n" + ex.Message + "\r\n\r\n请先关闭 Sorapods 后重试。",
                "Sorapods",
                MB_OK | MB_ICONWARNING);
            return false;
        }
    }

    // =====================================================================
    // 若 dist\bridge-staging\AirPodsBridge.Service.exe 存在，利用当前管理员权限
    // 设置 KeepAdapterOnStop=1、停止旧服务、替换 dist\bridge\ 并删除 staging 目录
    // （后续 EnsureServiceRunning 会自动启动新服务）。
    // =====================================================================
    private static bool HasStagedBridgeUpdate(string baseDir)
    {
        string stagedExe = Path.Combine(baseDir, "dist", "bridge-staging", "AirPodsBridge.Service.exe");
        return File.Exists(stagedExe);
    }

    private static bool ApplyStagedBridgeUpdateIfPresent(string baseDir)
    {
        string stagingDir = Path.Combine(baseDir, "dist", "bridge-staging");
        string stagedExe = Path.Combine(stagingDir, "AirPodsBridge.Service.exe");
        if (!File.Exists(stagedExe))
        {
            return false;
        }

        string bridgeDir = Path.Combine(baseDir, "dist", "bridge");
        bool keepSet = false;
        try
        {
            // 0) 保留 WinUSB 绑定，避免停止服务时反复切回原生驱动并重启 USB 端口。
            try
            {
                using RegistryKey? key = Registry.LocalMachine.CreateSubKey(@"SOFTWARE\AirPodsBridge\Service");
                if (key is not null)
                {
                    key.SetValue("KeepAdapterOnStop", 1, RegistryValueKind.DWord);
                    keepSet = true;
                }
            }
            catch
            {
                // 非致命：即使写入失败仍可按常规停服替换。
            }

            // 1) 停止旧服务并等待其完全退出（最多 20 秒）。
            var stopPsi = new ProcessStartInfo(
                Path.Combine(Environment.SystemDirectory, "sc.exe"), "stop " + ServiceName)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
            };
            using (Process? p = Process.Start(stopPsi))
            {
                p?.WaitForExit(5000);
            }
            if (!WaitForServiceState(SERVICE_STOPPED, 20000))
            {
                throw new TimeoutException("AirPodsBridgeService 未能在 20 秒内停止。");
            }
            Thread.Sleep(300);

            // 2) 复制新文件覆盖到 dist\bridge\。
            Directory.CreateDirectory(bridgeDir);
            foreach (string src in Directory.GetFiles(stagingDir))
            {
                string dst = Path.Combine(bridgeDir, Path.GetFileName(src));
                File.Copy(src, dst, overwrite: true);
            }

            // 3) 清理 staging 目录。
            Directory.Delete(stagingDir, recursive: true);
            return true;
        }
        catch (Exception ex)
        {
            ShowMessage(
                "自动更新 AirPodsBridgeService 失败：\r\n" + ex.Message + "\r\n\r\n可稍后重试或以管理员运行 scripts\\apply-routing-update.ps1。",
                "Sorapods",
                MB_OK | MB_ICONWARNING);
            return false;
        }
        finally
        {
            if (keepSet)
            {
                try
                {
                    using RegistryKey? key = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\AirPodsBridge\Service", writable: true);
                    key?.SetValue("KeepAdapterOnStop", 0, RegistryValueKind.DWord);
                }
                catch
                {
                }
            }
        }
    }

    private static bool WaitForServiceState(uint targetState, int timeoutMs)
    {
        IntPtr scm = OpenSCManagerW(null, null, SC_MANAGER_CONNECT);
        if (scm == IntPtr.Zero) return false;
        try
        {
            IntPtr svc = OpenServiceW(scm, ServiceName, SERVICE_QUERY_STATUS);
            if (svc == IntPtr.Zero) return true; // 服务未安装，视作已停
            try
            {
                var sw = Stopwatch.StartNew();
                while (sw.ElapsedMilliseconds < timeoutMs)
                {
                    if (QueryServiceStatus(svc, out SERVICE_STATUS st) && st.dwCurrentState == targetState)
                    {
                        return true;
                    }
                    Thread.Sleep(150);
                }
                return false;
            }
            finally
            {
                CloseServiceHandle(svc);
            }
        }
        finally
        {
            CloseServiceHandle(scm);
        }
    }

    // =====================================================================
    // 智能检查 / 拉起 AirPodsBridgeService
    // 返回 false 表示用户选择退出（未安装服务且点了“否”）。
    // =====================================================================
    private static bool EnsureServiceRunning()
    {
        IntPtr scm = OpenSCManagerW(null, null, SC_MANAGER_CONNECT);
        if (scm == IntPtr.Zero)
        {
            // 连 SCM 都打不开（极少见）：不阻塞启动，交给界面里的状态横幅提示。
            return true;
        }

        try
        {
            IntPtr service = OpenServiceW(scm, ServiceName, SERVICE_QUERY_STATUS);
            if (service == IntPtr.Zero)
            {
                int err = Marshal.GetLastWin32Error();
                if (err == ERROR_SERVICE_DOES_NOT_EXIST)
                {
                    if (MessageBoxW(IntPtr.Zero,
                        "尚未安装蓝牙桥接服务。现在打开一键安装程序吗？安装可能暂时中断蓝牙连接。",
                        "Sorapods", MB_YESNO | MB_ICONWARNING) == IDYES)
                    {
                        try
                        {
                            Process.Start(new ProcessStartInfo(Path.Combine(AppContext.BaseDirectory, "Install.cmd"))
                            {
                                UseShellExecute = true,
                                WorkingDirectory = AppContext.BaseDirectory
                            });
                        }
                        catch (Exception ex) { ShowMessage(ex.Message, "Sorapods", MB_OK | MB_ICONERROR); }
                    }
                    return false;
                }

                // 其它错误（如权限不足）：不阻塞，继续进入界面。
                return true;
            }

            try
            {
                if (!QueryServiceStatus(service, out SERVICE_STATUS status))
                {
                    return true;
                }

                switch (status.dwCurrentState)
                {
                    case SERVICE_RUNNING:
                        // 已在运行：零延迟、零弹窗。
                        return true;

                    case SERVICE_START_PENDING:
                        // 正在启动：最多等 12 秒直到 RUNNING。
                        WaitForRunning(service, 12000);
                        return true;

                    case SERVICE_STOPPED:
                    case SERVICE_STOP_PENDING:
                    case SERVICE_PAUSED:
                    case SERVICE_CONTINUE_PENDING:
                    case SERVICE_PAUSE_PENDING:
                        // 以已有管理员权限启动，最多等 12 秒。
                        StartInstalledService();
                        WaitForRunning(service, 12000);
                        return true;

                    default:
                        return true;
                }
            }
            finally
            {
                CloseServiceHandle(service);
            }
        }
        finally
        {
            CloseServiceHandle(scm);
        }
    }

    private static void StartInstalledService()
    {
        try
        {
            using var p = Process.Start(new ProcessStartInfo(
                Path.Combine(Environment.SystemDirectory, "sc.exe"), "start " + ServiceName)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
            });
        }
        catch (Win32Exception) { /* The UI shows the bridge status. */ }
    }

    private static bool WaitForRunning(IntPtr service, int timeoutMs)
    {
        var sw = Stopwatch.StartNew();
        while (sw.ElapsedMilliseconds < timeoutMs)
        {
            if (QueryServiceStatus(service, out SERVICE_STATUS st) &&
                st.dwCurrentState == SERVICE_RUNNING)
            {
                return true;
            }
            Thread.Sleep(150);
        }
        return false;
    }

    /// 等待 AirPodsBridgeService 的状态管道首次报告 Running（状态字节 1），最多等待 timeoutMs。
    private static void WaitForBridgeRunningPipe(int timeoutMs)
    {
        var sw = Stopwatch.StartNew();
        while (sw.ElapsedMilliseconds < timeoutMs)
        {
            int remaining = Math.Max(50, timeoutMs - (int)sw.ElapsedMilliseconds);
            try
            {
                using var pipe = new NamedPipeClientStream(".", BridgeStatusPipeName, PipeDirection.InOut, PipeOptions.Asynchronous);
                pipe.Connect(Math.Min(remaining, 300));
                var buf = new byte[64];
                while (sw.ElapsedMilliseconds < timeoutMs)
                {
                    int readRemaining = Math.Max(50, timeoutMs - (int)sw.ElapsedMilliseconds);
                    using var cts = new CancellationTokenSource(readRemaining);
                    int n = pipe.ReadAsync(buf, 0, buf.Length, cts.Token).GetAwaiter().GetResult();
                    if (n <= 0)
                    {
                        break;
                    }
                    // Protocol.Status = 0x01, ServiceState.Running = 0x01
                    if (n >= 2 && buf[0] == 0x01 && buf[1] == 0x01)
                    {
                        return;
                    }
                }
            }
            catch
            {
                Thread.Sleep(100);
            }
        }
    }

    // =====================================================================
    // 强制清理已有实例（用于「检测到后台运行但无法唤起」优选重启，以及 --restart）
    // 返回 0 表示已清理干净（或本就无实例）；返回 1 表示清理失败（如用户取消 UAC）。
    // =====================================================================
    private static int ForceCleanupExistingInstances()
    {
        // 1) 先让 daemon 通过命令管道优雅退出（300ms 超时）。
        TrySendShutdownCommand();

        // 2) 强制结束 sorapods-winui / sorapodsd。
        //    注意：MainWindow.OnClosing 会拦截关闭并只隐藏到托盘，CloseMainWindow 无法结束它，
        //    因此这里直接 Kill() 并等待退出。
        Process[] procs = SafeGetProcesses(WinUIProcessName, DaemonProcessName);
        foreach (Process p in procs)
        {
            try
            {
                if (!p.HasExited)
                {
                    p.Kill();
                    p.WaitForExit(1500);
                }
            }
            catch (Win32Exception)
            {
                // 权限不足（旧进程可能是管理员权限）：留待下方 UAC taskkill 兜底。
            }
            catch
            {
                // 忽略：进程可能已退出或不可访问。
            }
        }
        DisposeAll(procs);

        // 3) 检查是否仍有残留（典型情况：旧进程是管理员权限，Kill() 抛拒绝访问）。
        Process[] residual = SafeGetProcesses(WinUIProcessName, DaemonProcessName);
        if (residual.Length == 0)
        {
            return 0;
        }
        DisposeAll(residual);

        // 4) 有残留：触发一次 UAC，用 taskkill 强制清理。
        try
        {
            var psi = new ProcessStartInfo("taskkill.exe", $"/F /IM {WinUIExeName} /IM {DaemonExeName}")
            {
                UseShellExecute = true,
                Verb = "runas",
                WindowStyle = ProcessWindowStyle.Hidden,
            };
            using Process? killer = Process.Start(psi);

            // 等待最多 3 秒直到残留进程退出。
            var sw = Stopwatch.StartNew();
            while (sw.ElapsedMilliseconds < 3000)
            {
                Process[] still = SafeGetProcesses(WinUIProcessName, DaemonProcessName);
                if (still.Length == 0)
                {
                    DisposeAll(still);
                    return 0;
                }
                DisposeAll(still);
                Thread.Sleep(150);
            }
        }
        catch (Win32Exception)
        {
            // 用户取消了 UAC：无法清理高权限残留进程，给出中文提示并返回失败。
            ShowMessage(
                "清理后台残留进程失败：需要管理员权限，但用户取消了授权。\r\n\r\n" +
                "请以管理员身份重新运行 Sorapods.exe，或手动结束 sorapods-winui / sorapodsd 进程后重试。",
                "Sorapods",
                MB_OK | MB_ICONERROR);
            return 1;
        }
        catch
        {
            // 其它异常（如 taskkill 无法启动）：不致命，继续尝试启动。
        }

        return 0;
    }

    private static void TrySendShutdownCommand()
    {
        try
        {
            using var pipe = new NamedPipeClientStream(".", CommandsPipeName, PipeDirection.Out);
            pipe.Connect(300);
            byte[] payload = Encoding.UTF8.GetBytes("{\"cmd\":\"shutdown\"}\n");
            pipe.Write(payload, 0, payload.Length);
            pipe.Flush();
        }
        catch
        {
            // 管道不在（daemon 未运行）或超时：忽略，继续按关闭进程处理。
        }
    }

    // =====================================================================
    // 单实例：查找并唤起已有主窗口
    // =====================================================================
    private static Process[] SafeGetWinUIProcesses()
    {
        try
        {
            return FilterAlive(Process.GetProcessesByName(WinUIProcessName));
        }
        catch
        {
            return Array.Empty<Process>();
        }
    }

    /// 按多个进程名安全地获取进程集合（任一名称查询失败都忽略）。
    private static Process[] SafeGetProcesses(params string[] processNames)
    {
        var list = new List<Process>();
        foreach (string name in processNames)
        {
            try
            {
                list.AddRange(Process.GetProcessesByName(name));
            }
            catch
            {
                // 忽略单个名称的查询失败。
            }
        }
        return FilterAlive(list.ToArray());
    }

    /// 过滤掉「0 线程内核僵尸进程」。
    ///
    /// 背景：某些已死亡但残留在内核进程表中的进程（Threads = 0、Handles = 0，
    /// 任务管理器不显示，连管理员 taskkill /F 也无法让其消失，直到重启）仍会被
    /// Process.GetProcessesByName 返回。若把它当成「仍在后台运行」会导致启动器
    /// 弹出无意义的“后台运行”对话框、甚至触发一次无效的 UAC taskkill。
    ///
    /// 判定：对每个进程读取 p.Threads.Count 放进 try/catch——
    ///   · Threads.Count == 0  → 已死内核僵尸进程，Dispose 后跳过（视为不存在）；
    ///   · 抛 Win32Exception（权限不足，读不到线程数）→ 保守视为存活；
    ///   · 其它异常 → 同样保守视为存活（宁可多一次提示，也不误杀正常进程）。
    private static Process[] FilterAlive(Process[] procs)
    {
        var alive = new List<Process>(procs.Length);
        foreach (Process p in procs)
        {
            bool isAlive;
            try
            {
                isAlive = p.Threads.Count > 0;
            }
            catch (Win32Exception)
            {
                // 权限不足无法读取线程数（例如高权限进程）：保守视为存活。
                isAlive = true;
            }
            catch
            {
                // 其它访问异常：保守视为存活。
                isAlive = true;
            }

            if (isAlive)
            {
                alive.Add(p);
            }
            else
            {
                // 已确认死亡（0 线程）：立即释放并跳过。
                try { p.Dispose(); } catch { }
            }
        }
        return alive.ToArray();
    }

    /// 遍历属于这些 PID 的顶层窗口，找到主窗口后显示 / 还原 / 置前。
    /// 返回 true 表示窗口最终可见（已成功唤起）。
    private static bool TryActivateMainWindow(Process[] procs)
    {
        var pidSet = new HashSet<uint>();
        foreach (Process p in procs)
        {
            try
            {
                pidSet.Add((uint)p.Id);
            }
            catch
            {
                // 进程可能已退出。
            }
        }

        if (pidSet.Count == 0)
        {
            return false;
        }

        IntPtr mainWindow = FindMainWindow(pidSet);
        if (mainWindow == IntPtr.Zero)
        {
            return false;
        }

        ShowWindow(mainWindow, SW_SHOW);
        ShowWindow(mainWindow, SW_RESTORE);
        SetForegroundWindow(mainWindow);

        return IsWindowVisible(mainWindow);
    }

    private static IntPtr FindMainWindow(HashSet<uint> pidSet)
    {
        IntPtr found = IntPtr.Zero;

        EnumWindows((hwnd, lParam) =>
        {
            GetWindowThreadProcessId(hwnd, out uint pid);
            if (!pidSet.Contains(pid))
            {
                return true; // 继续枚举
            }

            string title = GetWindowTitle(hwnd);
            string cls = GetWindowClass(hwnd);

            // 主窗口判定：标题精确等于 "Sorapods"，或类名匹配且标题非空（排除托盘菜单 / 灵动岛等无标题辅助窗）。
            if (string.Equals(title, MainWindowTitle, StringComparison.Ordinal))
            {
                found = hwnd;
                return false; // 精确命中，停止枚举
            }

            if (found == IntPtr.Zero &&
                string.Equals(cls, WinUIWindowClass, StringComparison.Ordinal) &&
                !string.IsNullOrEmpty(title))
            {
                found = hwnd; // 记录候选，继续找更精确的标题匹配
            }

            return true;
        }, IntPtr.Zero);

        return found;
    }

    private static string GetWindowTitle(IntPtr hwnd)
    {
        int len = GetWindowTextLengthW(hwnd);
        if (len <= 0)
        {
            return string.Empty;
        }

        var sb = new StringBuilder(len + 1);
        int copied = GetWindowTextW(hwnd, sb, sb.Capacity);
        return copied > 0 ? sb.ToString() : string.Empty;
    }

    private static string GetWindowClass(IntPtr hwnd)
    {
        var sb = new StringBuilder(256);
        int copied = GetClassNameW(hwnd, sb, sb.Capacity);
        return copied > 0 ? sb.ToString() : string.Empty;
    }

    private static void DisposeAll(Process[] procs)
    {
        foreach (Process p in procs)
        {
            try
            {
                p.Dispose();
            }
            catch
            {
                // 忽略。
            }
        }
    }

    private static bool HasFlag(string[] args, string flag)
    {
        return Array.Exists(args, a => string.Equals(a, flag, StringComparison.OrdinalIgnoreCase));
    }

    private static void ShowMessage(string text, string caption, uint type)
    {
        MessageBoxW(IntPtr.Zero, text, caption, type);
    }

    // =====================================================================
    // Win32 P/Invoke
    // =====================================================================

    [StructLayout(LayoutKind.Sequential)]
    private struct SERVICE_STATUS
    {
        public uint dwServiceType;
        public uint dwCurrentState;
        public uint dwControlsAccepted;
        public uint dwWin32ExitCode;
        public uint dwServiceSpecificExitCode;
        public uint dwCheckPoint;
        public uint dwWaitHint;
    }

    private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern IntPtr OpenSCManagerW(string? lpMachineName, string? lpDatabaseName, uint dwDesiredAccess);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern IntPtr OpenServiceW(IntPtr hSCManager, string lpServiceName, uint dwDesiredAccess);

    [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool QueryServiceStatus(IntPtr hService, out SERVICE_STATUS lpServiceStatus);

    [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool CloseServiceHandle(IntPtr hSCObject);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern uint MessageBoxW(IntPtr hWnd, string lpText, string lpCaption, uint uType);

    [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

    [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern int GetWindowTextW(IntPtr hWnd, StringBuilder lpString, int nMaxCount);

    [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern int GetWindowTextLengthW(IntPtr hWnd);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern int GetClassNameW(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);

    [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool IsWindowVisible(IntPtr hWnd);
}
