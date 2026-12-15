using System;
using System.Runtime.InteropServices;

namespace Sorapods.WinUI.Services;

/// Registers a system-wide Ctrl+Alt+A hotkey on the WinUI MainWindow's HWND via
/// comctl32 window subclassing (SetWindowSubclass / DefSubclassProc), so it works
/// even while the window is hidden to the tray and never interferes with WinUI's
/// own WndProc.
public sealed class GlobalHotkeyService : IDisposable
{
    private const int HotkeyId = 0x4E54; // "NT"
    private const uint WmHotkey = 0x0312;
    private const uint ModAlt = 0x0001;
    private const uint ModControl = 0x0002;
    private const uint ModNoRepeat = 0x4000;
    private const uint VkA = 0x41;
    private const nuint SubclassId = 0x4E54_0001;

    private delegate nint SubclassProc(
        nint hWnd,
        uint uMsg,
        nuint wParam,
        nint lParam,
        nuint uIdSubclass,
        nuint dwRefData);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool RegisterHotKey(nint hWnd, int id, uint fsModifiers, uint vk);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool UnregisterHotKey(nint hWnd, int id);

    [DllImport("comctl32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetWindowSubclass(
        nint hWnd,
        SubclassProc pfnSubclass,
        nuint uIdSubclass,
        nuint dwRefData);

    [DllImport("comctl32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool RemoveWindowSubclass(
        nint hWnd,
        SubclassProc pfnSubclass,
        nuint uIdSubclass);

    [DllImport("comctl32.dll")]
    private static extern nint DefSubclassProc(
        nint hWnd,
        uint uMsg,
        nuint wParam,
        nint lParam);

    private readonly nint _hwnd;
    // Keep the delegate rooted for the full lifetime of the subclass.
    private readonly SubclassProc _proc;
    private bool _subclassed;
    private bool _registered;
    private bool _disposed;
    private long _lastTriggerTicks;

    public event Action? HotkeyPressed;

    public bool IsRegistered => _registered;

    public GlobalHotkeyService(nint hwnd)
    {
        _hwnd = hwnd;
        _proc = OnSubclassMessage;
        if (_hwnd != 0)
        {
            _subclassed = SetWindowSubclass(_hwnd, _proc, SubclassId, 0);
        }
    }

    /// Enable or disable the Ctrl+Alt+A global hotkey. Returns true if the requested
    /// state succeeded (always true when disabling; true on enable iff RegisterHotKey
    /// succeeded and no other app already owns Ctrl+Alt+A).
    public bool SetEnabled(bool enabled)
    {
        if (_disposed || _hwnd == 0) return false;

        if (!enabled)
        {
            if (_registered)
            {
                UnregisterHotKey(_hwnd, HotkeyId);
                _registered = false;
            }
            return true;
        }

        if (_registered) return true;
        if (!_subclassed)
        {
            _subclassed = SetWindowSubclass(_hwnd, _proc, SubclassId, 0);
            if (!_subclassed) return false;
        }

        _registered = RegisterHotKey(_hwnd, HotkeyId, ModControl | ModAlt | ModNoRepeat, VkA);
        return _registered;
    }

    private nint OnSubclassMessage(
        nint hWnd,
        uint uMsg,
        nuint wParam,
        nint lParam,
        nuint uIdSubclass,
        nuint dwRefData)
    {
        if (uMsg == WmHotkey && (int)wParam == HotkeyId)
        {
            // Light 400 ms debounce so accidental double-taps don't toggle twice.
            var now = Environment.TickCount64;
            if (now - _lastTriggerTicks >= 400)
            {
                _lastTriggerTicks = now;
                try { HotkeyPressed?.Invoke(); } catch { }
            }
            return 0;
        }
        return DefSubclassProc(hWnd, uMsg, wParam, lParam);
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        if (_hwnd != 0)
        {
            if (_registered)
            {
                try { UnregisterHotKey(_hwnd, HotkeyId); } catch { }
                _registered = false;
            }
            if (_subclassed)
            {
                try { RemoveWindowSubclass(_hwnd, _proc, SubclassId); } catch { }
                _subclassed = false;
            }
        }
    }
}
