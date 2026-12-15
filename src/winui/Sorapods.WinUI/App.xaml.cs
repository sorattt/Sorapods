using Sorapods.WinUI.Ipc;
using Sorapods.WinUI.Popup;
using Sorapods.WinUI.Services;
using Sorapods.WinUI.Tray;
using Microsoft.UI.Xaml;

namespace Sorapods.WinUI;

/// The app is primarily a tray client of `sorapodsd`. It starts hidden to the
/// tray: the DaemonClient connects (spawning the daemon if needed), the main
/// window is created but not shown, and the tray icon drives Open/Quit.
public partial class App : Application
{
    public DaemonClient Daemon { get; } = new();

    private MainWindow? _window;
    private TrayController? _tray;

    // The connection "island" popup. A single instance is reused so reconnect
    // spam re-populates it rather than stacking multiple popups; it self-closes
    // after its animation and clears this reference. `_podsConnected` tracks the
    // AirPods connected state so we fire only on the false→true transition.
    private IslandWindow? _island;
    private bool _podsConnected;
    // Last-seen model number (from the 0x1D metadata), so message-mode island
    // popups can show the right device render even without a full Snapshot.
    private string _lastModel = "";

    public App()
    {
        ImportLegacySettings();
        // Subscribe before any initialization so even an App.xaml / InitializeComponent
        // failure is captured to winui-crash.log (unpackaged apps get no Event Log entry
        // for managed exceptions).
        UnhandledException += (_, e) =>
            LogCrash($"App.UnhandledException ({e.Message})", e.Exception);

        // InitializeComponent loads App.xaml, which creates the single Loc instance
        // (<services:Loc x:Key="Loc"/>); its ctor publishes Loc.Instance for code.
        InitializeComponent();
    }

    internal static void LogCrash(string context, Exception? ex)
    {
        try
        {
            var local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            if (string.IsNullOrEmpty(local)) return;
            var dir = System.IO.Path.Combine(local, "Sorapods");
            System.IO.Directory.CreateDirectory(dir);
            var path = System.IO.Path.Combine(dir, "winui-crash.log");
            var line = $"[{DateTime.Now:yyyy-MM-dd HH:mm:ss.fff}] {context}\r\n{ex}\r\n\r\n";
            System.IO.File.AppendAllText(path, line);
        }
        catch { }
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        // The main window is created hidden; closing it hides back to the tray.
        _window = new MainWindow(Daemon);
        _window.LocalOverlayRequested += ShowIslandMessage;

        // The tray icon must never be able to prevent the main window + daemon from
        // starting. Any failure creating or registering it (e.g. a stale tray GUID
        // held by an old elevated instance, or a ForceCreate InvalidOperationException)
        // is logged and swallowed here. TrayController.Show() already retries
        // ForceCreate with a fresh GUID; this try/catch is the final safety net so
        // _window.Activate() and Daemon.Start() below always run.
        try
        {
            _tray = new TrayController(
                onOpen: () => _window.ShowFromTray(),
                onQuit: ExitApp,
                client: Daemon);
            _tray.Show();
        }
        catch (Exception ex)
        {
            LogCrash("OnLaunched: tray initialisation failed — continuing without tray", ex);
        }

        // Register native toast notifications (Windows App SDK AppNotificationManager)
        // before the daemon starts producing overlays. A toast click ("action=open")
        // reactivates the window — marshal to the UI thread, same as the tray "Open".
        Notifier.Register(() =>
            _window.DispatcherQueue.TryEnqueue(() => _window.ShowFromTray()));

        // Surface daemon overlays as the centred floating island (not a Windows
        // toast — the toast was the corner card the user didn't want). Marshalled
        // to the UI thread.
        Daemon.OverlayReceived += (title, body) =>
            _window.DispatcherQueue.TryEnqueue(() => ShowIslandMessage(title, body));

        // Drive the tray's tooltip / menu / icon badge from daemon state. Snapshots
        // arrive on a background thread; marshal to the UI thread (same as the window).
        Daemon.SnapshotReceived += s =>
            _window.DispatcherQueue.TryEnqueue(() => _tray?.UpdateSnapshot(s));

        // Show the connection island on the AirPods connect transition only
        // (Snapshot.Connected false→true). Tracking the snapshot's connected flag
        // — rather than the pipe-level ConnectionChanged — means a daemon pipe
        // reconnect (which re-pushes the same connected=true snapshot) does not
        // re-fire the popup. Marshalled to the UI thread.
        Daemon.SnapshotReceived += s =>
            _window.DispatcherQueue.TryEnqueue(() =>
            {
                if (!string.IsNullOrEmpty(s.Model))
                {
                    _lastModel = s.Model;
                    AppSettings.SetLastModel(s.Model); // survive restarts for the connect island
                }
                var now = s.Connected;
                if (now && !_podsConnected) ShowIsland(s);
                _podsConnected = now;
            });

        // If a previous daemon is still running (an orphan from a crashed or
        // force-killed session), shut it down GRACEFULLY first so THIS app owns a
        // single clean instance — the new daemon then opens the driver fresh,
        // instead of hitting "driver open FAILED" against a leaked handle.
        DaemonClient.ShutdownExistingDaemon();

        // Direct launches skip the root launcher. Request start of the installed
        // bridge only. An already-running service is left untouched.
        try
        {
            using var start = System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo
            {
                FileName = System.IO.Path.Combine(Environment.SystemDirectory, "sc.exe"),
                Arguments = "start AirPodsBridgeService",
                UseShellExecute = false,
                CreateNoWindow = true,
            });
            start?.WaitForExit(1500);
        }
        catch (Exception ex) { LogCrash("Bridge start", ex); }

        // Begin talking to the daemon (background reader + writer loops).
        Daemon.Start();

        // Show the window on launch — unless started hidden. Autostart (startup.ps1)
        // passes "--tray", so at login only the tray icon appears and the window
        // opens on demand (double-click the tray, or "Open"); closing it hides it
        // back to the tray.
        var argv = Environment.GetCommandLineArgs();
        bool startHidden = Array.IndexOf(argv, "--tray") >= 0
                        || Array.IndexOf(argv, "--minimized") >= 0;
        if (!startHidden) _window.Activate();
    }

    /// Create (or reuse) the single island window and play the connect popup.
    /// Must run on the UI thread. Fully guarded — a popup failure never crashes
    /// the app; at worst there is simply no island.
    private void ShowIsland(Snapshot snapshot)
    {
        try
        {
            if (_island is null)
            {
                _island = new IslandWindow();
                // The island hides + reuses itself after each slide-out (it never
                // calls Window.Close, which fail-fasts in WinUI's theme teardown).
                // Keep the Closed handler only as a shutdown safety net.
                _island.Closed += (_, _) => _island = null;
            }
            _island.ShowConnected(snapshot);
        }
        catch
        {
            _island = null;
        }
    }

    /// Show a daemon overlay as the centred floating island (message mode).
    private void ShowIslandMessage(string title, string body)
    {
        try
        {
            if (_island is null)
            {
                _island = new IslandWindow();
                _island.Closed += (_, _) => _island = null;
            }
            _island.ShowMessage(title, body, _lastModel);
        }
        catch
        {
            _island = null;
        }
    }

    /// The tray "Quit": stop the daemon too and exit. On Windows one front-end
    /// runs at a time, and this app spawned the daemon, so quitting it should not
    /// leave a headless sorapodsd lingering. (Closing the *window* only hides to
    /// the tray — the daemon stays; Quit is the full teardown.)
    private bool _exiting;

    public void ExitApp()
    {
        if (_exiting) return;
        _exiting = true;
        // Stop reconnects before sending shutdown through a dedicated pipe.
        void Clean(Action action)
        {
            try { action(); }
            catch (Exception ex) { LogCrash("ExitApp", ex); }
        }

        Clean(() => _window?.Cleanup());
        Clean(() => _window?.AppWindow.Hide());
        Clean(Daemon.Dispose);
        Clean(DaemonClient.ShutdownExistingDaemon);
        Clean(() => _tray?.Dispose());
        Clean(() => Notifier.Unregister());
        Clean(() => _island?.Close());
        Clean(() => _window?.Close());
        Exit();
    }

    private static void ImportLegacySettings()
    {
        string root = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (string.IsNullOrEmpty(root)) return;
        string source = System.IO.Path.Combine(root, "NTPods");
        string target = System.IO.Path.Combine(root, "Sorapods");
        if (!System.IO.Directory.Exists(source) || System.IO.Directory.Exists(target)) return;
        foreach (string name in new[] { "config.json", "winui-settings.json", "micname.txt" })
        {
            try
            {
                string file = System.IO.Path.Combine(source, name);
                if (!System.IO.File.Exists(file)) continue;
                System.IO.Directory.CreateDirectory(target);
                System.IO.File.Copy(file, System.IO.Path.Combine(target, name), overwrite: false);
            }
            catch (Exception ex) when (ex is System.IO.IOException or UnauthorizedAccessException)
            {
                LogCrash("ImportLegacySettings", ex);
            }
        }
    }
}
