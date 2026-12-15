using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Windows.Graphics;

namespace Sorapods.WinUI.Popup;

/// <summary>
/// Shared placement helpers for the popup windows: per-display work-area
/// anchoring (excludes the taskbar on any edge, works on any monitor of a
/// multi-monitor desktop — <see cref="DisplayArea.WorkArea"/> is in the same
/// virtual-screen physical pixels as <see cref="Microsoft.UI.Windowing.AppWindow.Move"/>)
/// and DIP → physical-pixel scaling for the window's current DPI.
/// </summary>
internal static class PopupPlacement
{
    /// <summary>Top-left (physical px) for a w×h card anchored to the bottom-right
    /// corner of <paramref name="work"/> with a DIP margin. Clamped into the work
    /// area so a card wider/taller than the display still starts on-screen
    /// (never returns negative coordinates relative to the work area).</summary>
    public static PointInt32 BottomRight(RectInt32 work, int width, int height, double scale, double marginDip)
    {
        int margin = (int)Math.Round(marginDip * scale);
        int x = work.X + work.Width - width - margin;
        int y = work.Y + work.Height - height - margin;
        if (x < work.X) x = work.X;
        if (y < work.Y) y = work.Y;
        return new PointInt32(x, y);
    }

    /// <summary>The work area of the display the window is currently on. The
    /// <see cref="DisplayAreaFallback.Nearest"/> fallback also covers a display
    /// that was removed while the window sat there.</summary>
    public static RectInt32 WorkAreaFor(Window window)
    {
        try
        {
            var area = DisplayArea.GetFromWindowId(window.AppWindow.Id, DisplayAreaFallback.Nearest);
            return area.WorkArea;
        }
        catch
        {
            return new RectInt32(0, 0, 0, 0);
        }
    }

    /// <summary>The window's current DPI scale (1.0 when unavailable). Use the
    /// window's own <see cref="XamlRoot.RasterizationScale"/> — WinUI's per-monitor
    /// DPI value for exactly the display the window is on.</summary>
    public static double ScaleFor(FrameworkElement element)
    {
        try
        {
            double scale = element.XamlRoot?.RasterizationScale ?? 1.0;
            return scale > 0 ? scale : 1.0;
        }
        catch
        {
            return 1.0;
        }
    }
}
