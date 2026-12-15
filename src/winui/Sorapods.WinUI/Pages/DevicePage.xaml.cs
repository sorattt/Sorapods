using Sorapods.WinUI.Ipc;
using Sorapods.WinUI.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Sorapods.WinUI.Pages;

/// The device view: header + transient InfoBars + the responsive 2-column card
/// grid. It owns no daemon logic beyond fanning a Snapshot out to each card and
/// rendering the overlay / connect-prompt / bridge-status InfoBars.
public sealed partial class DevicePage : UserControl
{
    private DaemonClient? _client;

    // Last snapshot, kept so card visibility can be recomputed when the
    // experimental opt-in or the UI language changes (without a fresh snapshot).
    private Snapshot? _lastSnapshot;

    // Reused "retry takeover" action button for the bridge banner.
    private Button? _bridgeRetryButton;

    /// The daemon client, propagated to the header + every command-sending card.
    public DaemonClient? Client
    {
        get => _client;
        set
        {
            _client = value;
            Header.Client = value;
            VolumeCard.Client = value;
            StereoLockCard.Client = value;
            AdaptiveNoiseCard.Client = value;
            NoiseControlCard.Client = value;
            FeaturesCard.Client = value;
            MicCard.Client = value;
            HeartRateCard.Client = value;
            HearingAidCard.Client = value;
        }
    }

    public DevicePage()
    {
        InitializeComponent();
        // Cards start hidden/visible per defaults; a snapshot refines this.
        ApplyCardVisibility();

        // Daemon overlays are one-shot strings resolved when they arrive, so one
        // shown before a language change stays in the old language. Dismiss it on a
        // culture switch (the next overlay renders in the new language).
        Services.Loc.Instance.PropertyChanged += (_, _) =>
            DispatcherQueue.TryEnqueue(() =>
            {
                OverlayBar.IsOpen = false;
                if (_lastSnapshot is { } s)
                {
                    ApplyBridge(s);       // re-render the localized banner
                    ApplyCardVisibility();
                }
            });
    }

    /// Re-read the experimental opt-in (call after the Settings toggle changes so the
    /// cards appear/disappear without an app restart).
    public void RefreshExperimentalVisibility() => ApplyCardVisibility();

    /// Whether the snapshot describes an AirPods Pro 1 (A2084 / A2083), or a device
    /// that hasn't yet reported an H2-generation model while the hi-res mic driver is
    /// absent — in which case we simplify the UI to the Pro 1 feature set.
    private static bool IsAirPodsPro1(Snapshot s)
    {
        var m = (s.Model ?? "").Trim().ToUpperInvariant();
        if (m is "A2084" or "A2083") return true;
        // H2-generation identifiers: AirPods Pro 2 / Pro 3 (and the AirPods 4 family).
        bool h2 = m is "A2698" or "A2699" or "A2931" or "A2968"
                   or "A3047" or "A3048" or "A3049" or "A3063" or "A3064";
        return !h2 && !s.MicAvailable;
    }

    /// Show/hide cards for the detected model: on an AirPods Pro 1 the Pro 2 / Pro 3
    /// only cards (adaptive-noise strength, heart rate, hearing aid, hi-res mic,
    /// conversational awareness / adaptive volume) are hidden, leaving just the
    /// useful set (header, battery, noise control, volume, stereo lock, multipoint).
    private void ApplyCardVisibility()
    {
        var s = _lastSnapshot;
        bool pro1 = s is not null && IsAirPodsPro1(s);

        // Hearing aid is gated on the experimental opt-in AND never shown on a Pro 1.
        HearingAidCard.Visibility =
            (!pro1 && AppSettings.EnableExperimental) ? Visibility.Visible : Visibility.Collapsed;

        // Pro 2 / Pro 3 only cards.
        AdaptiveNoiseCard.Visibility = pro1 ? Visibility.Collapsed : Visibility.Visible;
        HeartRateCard.Visibility = pro1 ? Visibility.Collapsed : Visibility.Visible;

        // The hi-res virtual mic is a Pro 2 / Pro 3 feature; hide it when we're on a
        // Pro 1 and the driver isn't available (no point showing dead controls).
        bool micAvailable = s?.MicAvailable ?? true;
        MicCard.Visibility = (pro1 && !micAvailable) ? Visibility.Collapsed : Visibility.Visible;

        // Trim the inner controls of the shared cards.
        NoiseControlCard.SetPro1Mode(pro1);
        FeaturesCard.SetPro1Mode(pro1);
    }

    /// Fan a fresh Snapshot out to the header and every card that renders state.
    /// (AdaptiveNoiseCard is stateless — send-only — so it is skipped.)
    public void Update(Snapshot s)
    {
        _lastSnapshot = s;

        Header.Update(s);
        BatteryCard.Update(s);
        VolumeCard.Update(s);
        StereoLockCard.Update(s);
        NoiseControlCard.Update(s);
        FeaturesCard.Update(s);
        MicCard.Update(s);
        MultipointCard.Update(s);
        HeartRateCard.Update(s);

        ApplyBridge(s);
        ApplyCardVisibility();

        // Disable every interactive control while there's no proper connection — a
        // disconnected/desynced link can't apply commands, so the controls shouldn't
        // look actionable (Battery stays as an informational read-out). Use "Repair
        // connection" in the header to force a clean reconnect.
        bool on = s.Connected;
        VolumeCard.IsEnabled = on;
        // The Stereo-Lock preference can be set before a device is connected: the
        // daemon persists it and applies it on the next connect, so keep the switch
        // always interactive (unlike the other command controls).
        StereoLockCard.IsEnabled = true;
        AdaptiveNoiseCard.IsEnabled = on;
        NoiseControlCard.IsEnabled = on;
        FeaturesCard.IsEnabled = on;
        MicCard.IsEnabled = on;
        HeartRateCard.IsEnabled = on;
        HearingAidCard.IsEnabled = on;
    }

    /// Render the bridge-service banner. Hidden entirely ("running" or unknown) so it
    /// takes no space; degraded states show the state name + detail, and the
    /// offline / native_guard / unsupported states offer a "retry takeover" action.
    private void ApplyBridge(Snapshot s)
    {
        var state = (s.BridgeState ?? "").Trim().ToLowerInvariant();
        if (state.Length == 0 || state == "running")
        {
            BridgeBar.IsOpen = false;
            return;
        }

        var (titleKey, messageKey, severity) = state switch
        {
            "starting" => ("Bridge_Starting_Title", "Bridge_Starting_Message", InfoBarSeverity.Informational),
            "native_guard" => ("Bridge_NativeGuard_Title", "Bridge_NativeGuard_Message", InfoBarSeverity.Warning),
            "unsupported" => ("Bridge_Unsupported_Title", "Bridge_Unsupported_Message", InfoBarSeverity.Warning),
            "offline" => ("Bridge_Offline_Title", "Bridge_Offline_Message", InfoBarSeverity.Error),
            _ => ("Bridge_Unknown_Title", "Bridge_Unknown_Message", InfoBarSeverity.Informational),
        };

        BridgeBar.Title = Localize.Get(titleKey);
        BridgeBar.Message = string.IsNullOrWhiteSpace(s.BridgeDetail)
            ? Localize.Get(messageKey)
            : $"{Localize.Get(messageKey)}\n{s.BridgeDetail}";
        BridgeBar.Severity = severity;

        bool canRetry = state is "native_guard" or "unsupported" or "offline";
        if (canRetry)
        {
            _bridgeRetryButton ??= new Button();
            _bridgeRetryButton.Content = Localize.Get("Bridge_Retry");
            _bridgeRetryButton.Click -= BridgeRetry_Click;
            _bridgeRetryButton.Click += BridgeRetry_Click;
            BridgeBar.ActionButton = _bridgeRetryButton;
        }
        else
        {
            BridgeBar.ActionButton = null;
        }

        BridgeBar.IsOpen = true;
    }

    private void BridgeRetry_Click(object sender, RoutedEventArgs e) => _client?.RetryBridge();

    /// Show a transient daemon overlay in the InfoBar.
    public void ShowOverlay(string title, string body)
    {
        OverlayBar.Title = title;
        OverlayBar.Message = body;
        OverlayBar.Severity = InfoBarSeverity.Informational;
        OverlayBar.IsOpen = true;
    }

    /// Show the "nearby — connect?" prompt with a Connect action.
    public void ShowConnectPrompt(string name)
    {
        ConnectPromptBar.Title = Localize.Get("ConnectPrompt_Title", name);
        ConnectPromptBar.Message = Localize.Get("ConnectPrompt_Message");
        var btn = new Button { Content = Localize.Get("Action_Connect") };
        btn.Click += (_, _) =>
        {
            _client?.Connect();
            ConnectPromptBar.IsOpen = false;
        };
        ConnectPromptBar.ActionButton = btn;
        ConnectPromptBar.IsOpen = true;
    }

    /// Hide the "nearby — connect?" prompt (e.g. once the device is connected).
    public void DismissConnectPrompt() => ConnectPromptBar.IsOpen = false;

    /// The events pipe dropped — surface it in the header.
    public void ShowWaitingForDaemon() => Header.ShowWaitingForDaemon();

    /// Responsive layout: two side-by-side columns only when the page is wide
    /// enough (measured on the page's own content width, since the nav pane is
    /// separate); otherwise the right column stacks below the left (one column).
    private void OnSizeChanged(object sender, SizeChangedEventArgs e)
    {
        bool wide = e.NewSize.Width >= 720;
        Grid.SetRow(RightColumn, wide ? 0 : 1);
        Grid.SetColumn(RightColumn, wide ? 1 : 0);
        Col1.Width = wide ? new GridLength(1, GridUnitType.Star) : new GridLength(0);
        // In one-column mode the collapsed Col1 still reserves ColumnSpacing (16px),
        // leaving a phantom gap on the right — drop the spacing when single-column.
        CardsGrid.ColumnSpacing = wide ? 16 : 0;
    }
}
