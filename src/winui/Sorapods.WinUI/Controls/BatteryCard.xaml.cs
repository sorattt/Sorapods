using System;
using System.Globalization;
using Sorapods.WinUI.Ipc;
using Sorapods.WinUI.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Sorapods.WinUI.Controls;

/// Left/Right/Case battery readout with model-aware device artwork. Pure
/// presentation — renders a Snapshot, sends no commands.
public sealed partial class BatteryCard : UserControl
{
    // The artwork family currently shown, so the part images only reload when the
    // detected model changes (snapshots arrive several times a second).
    private string? _artFamily;

    public BatteryCard()
    {
        InitializeComponent();
    }

    /// Render the battery gauges (+ artwork) from a daemon Snapshot.
    public void Update(Snapshot s)
    {
        var family = DeviceArt.Family(s.Model);
        if (family != _artFamily)
        {
            _artFamily = family;
            SetArt(LeftImg, DeviceArt.LeftImage(s.Model));
            SetArt(RightImg, DeviceArt.RightImage(s.Model));
            SetArt(CaseImg, DeviceArt.CaseImage(s.Model));
            SetArt(HeadphoneImg, DeviceArt.MainImage(s.Model));
        }

        // Issue 08: AirPods Max only reports Headphone battery (Left/Right absent).
        var headphoneOnly = IsHeadphoneOnly(s.Battery);
        BudsGrid.Visibility = headphoneOnly ? Visibility.Collapsed : Visibility.Visible;
        HeadphonePanel.Visibility = headphoneOnly ? Visibility.Visible : Visibility.Collapsed;

        if (headphoneOnly)
        {
            SetBattery(HeadphoneBar, HeadphoneText, s.Battery.Headphone, s.Battery.HeadphoneCharging);
            return;
        }

        SetBattery(LeftBar, LeftText, s.Battery.Left, s.Battery.LeftCharging);
        SetBattery(RightBar, RightText, s.Battery.Right, s.Battery.RightCharging);
        // A cached case level is a stale reading: never claim it is charging now.
        SetBattery(CaseBar, CaseText, s.Battery.Case,
            s.Battery.CaseCharging && !IsCached(s.Battery));
        SetCaseSource(s.Battery);
    }

    internal static bool IsHeadphoneOnly(Battery b)
    {
        var hasHeadphone = b.Headphone is byte hv && hv <= 100;
        var hasBuds = (b.Left is byte lv && lv <= 100) || (b.Right is byte rv && rv <= 100);
        return hasHeadphone && !hasBuds;
    }

    private static bool IsCached(Battery b) =>
        string.Equals(b.CaseSource, "cached", StringComparison.OrdinalIgnoreCase);

    // Compact secondary note under the case percentage describing where the
    // reading came from. No reading (or an unrecognized source) shows nothing.
    private void SetCaseSource(Battery b)
    {
        var note = "";
        // Nullable comparison: null (absent) fails the test, so no note is shown.
        if (b.Case <= 100)
        {
            var stamp = LocalStamp(b.CaseUpdatedAt);
            note = (b.CaseSource ?? "").ToLowerInvariant() switch
            {
                "aap" => stamp is null
                    ? Localize.Get("BatteryCaseSrc_AapNoTime")
                    : Localize.Get("BatteryCaseSrc_Aap", stamp),
                "ble" => Localize.Get("BatteryCaseSrc_Ble"),
                "cached" => stamp is null
                    ? Localize.Get("BatteryCaseSrc_CachedNoTime")
                    : Localize.Get("BatteryCaseSrc_Cached", stamp),
                _ => "",
            };
        }

        CaseSourceText.Text = note;
        CaseSourceText.Visibility = note.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
    }

    // Unix seconds -> short local date-time in the active UI culture.
    private static string? LocalStamp(long? unix)
    {
        if (unix is not long t || t <= 0) return null;
        try
        {
            var culture = new CultureInfo(Loc.Instance.CurrentCulture);
            return DateTimeOffset.FromUnixTimeSeconds(t).ToLocalTime()
                .ToString("g", culture);
        }
        catch { return null; }
    }

    // Show the part image when the model has one; hide it (falling back to just the
    // gauge) otherwise.
    private static void SetArt(Image img, string? uri)
    {
        if (uri is null)
        {
            img.Source = null;
            img.Visibility = Visibility.Collapsed;
        }
        else
        {
            img.Source = new BitmapImage(new Uri(uri));
            img.Visibility = Visibility.Visible;
        }
    }

    private static void SetBattery(ProgressBar bar, TextBlock text, byte? value, bool charging)
    {
        // Treat >100 (e.g. the 0xFF "absent" sentinel) as no reading.
        if (value is byte v and <= 100)
        {
            bar.Value = v;
            bar.IsIndeterminate = false;
            // Append a bolt when charging (status byte 0x01 / 0x05).
            text.Text = charging ? $"{v}%  ⚡" : $"{v}%";
        }
        else
        {
            bar.Value = 0;
            text.Text = "—";
        }
    }
}
