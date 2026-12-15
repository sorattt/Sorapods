using System;
using Sorapods.WinUI.Ipc;
using Sorapods.WinUI.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Sorapods.WinUI.Pages;

/// The settings view: theme picker, default front-end switch, refresh, and About.
/// Theme changes are surfaced to the host (which owns the themed root) via the
/// ThemeChanged event; everything else is self-contained.
public sealed partial class SettingsPage : UserControl
{
    /// The daemon client, used by "Refresh state".
    public DaemonClient? Client { get; set; }

    /// Raised when the user picks a theme. The host applies it to the window root.
    public event Action<ElementTheme>? ThemeChanged;

    /// Raised when the experimental opt-in changes, so the host can refresh the
    /// DevicePage experimental-card visibility live.
    public event Action? ExperimentalVisibilityChanged;

    /// Raised when the user toggles the Ctrl+Alt+A global hotkey setting.
    public event Action<bool>? GlobalHotkeyChanged;

    private bool _applyingLang;
    private bool _applyingStartup;
    private bool _applyingSwitching;

    public SettingsPage()
    {
        InitializeComponent();

        // Reflect the current "run at Windows login" state without firing the toggle.
        _applyingStartup = true;
        StartupSetting.IsOn = StartupService.IsEnabled();
        _applyingStartup = false;

        // App version in the About card (for bug reports).
        try
        {
            var v = System.Reflection.Assembly.GetExecutingAssembly().GetName().Version;
            if (v is not null) VersionText.Text = $"v{v.Major}.{v.Minor}.{v.Build}";
        }
        catch { }

        InitLanguageCombo();
    }

    /// Select the persisted UI language on load, without firing the restart hint.
    private void InitLanguageCombo()
    {
        _applyingLang = true;
        try
        {
            var tag = AppSettings.LanguageTag;
            foreach (var obj in LanguageCombo.Items)
                if (obj is ComboBoxItem item && (string)(item.Tag ?? "") == tag)
                {
                    LanguageCombo.SelectedItem = item;
                    break;
                }
            if (LanguageCombo.SelectedItem is null)
            {
                // First launch (no saved override): the app resolves to zh-CN unless the
                // system is another shipped culture. Reflect that effective language in
                // the combo instead of showing a misleading "Follow system".
                var effective = Loc.Instance?.CurrentCulture ?? "";
                foreach (var obj in LanguageCombo.Items)
                    if (obj is ComboBoxItem item && (string)(item.Tag ?? "") == effective)
                    {
                        LanguageCombo.SelectedItem = item;
                        break;
                    }
                if (LanguageCombo.SelectedItem is null) LanguageCombo.SelectedIndex = 0; // System
            }
        }
        finally { _applyingLang = false; }
    }

    private void Language_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_applyingLang) return;
        var tag = (LanguageCombo.SelectedItem as ComboBoxItem)?.Tag as string ?? "";
        AppSettings.SetLanguageTag(tag);
        Loc.Instance.SetCulture(tag); // live — every {StaticResource Loc} binding re-fetches
    }

    /// Set the theme radio to the persisted choice on startup, without re-firing
    /// ThemeChanged (the host applies the saved theme itself).
    public void InitThemeSelector(int index)
    {
        if (index >= 0 && index <= 2) ThemeButtons.SelectedIndex = index;
    }

    /// Set the experimental toggle to the persisted value on startup (without
    /// re-firing the change event).
    public void InitExperimentalSetting() => ExperimentalSetting.IsOn = AppSettings.EnableExperimental;

    private void ExperimentalSetting_Toggled(object sender, RoutedEventArgs e)
    {
        AppSettings.SetEnableExperimental(ExperimentalSetting.IsOn); // persist across restarts
        ExperimentalVisibilityChanged?.Invoke();
    }

    private void StartupSetting_Toggled(object sender, RoutedEventArgs e)
    {
        if (_applyingStartup) return;
        StartupService.SetEnabled(StartupSetting.IsOn);
    }

    /// Initialize the global Ctrl+Alt+A hotkey toggle and conflict status without
    /// firing GlobalHotkeyChanged.
    public void InitSwitchingSettings(bool hotkeyEnabled, bool registered)
    {
        _applyingSwitching = true;
        try
        {
            GlobalHotkeyToggle.IsOn = hotkeyEnabled;
            SetHotkeyConflict(hotkeyEnabled && !registered);
        }
        finally { _applyingSwitching = false; }
    }

    public void SetHotkeyConflict(bool conflict)
    {
        if (HotkeyConflictText is not null)
            HotkeyConflictText.Visibility = conflict ? Visibility.Visible : Visibility.Collapsed;
    }

    /// Sync the daemon-owned switching toggles from the latest Snapshot.
    public void UpdateSwitchingState(Snapshot s)
    {
        _applyingSwitching = true;
        try
        {
            if (PlaybackAutoSwitchToggle.IsOn != s.PlaybackAutoSwitch)
                PlaybackAutoSwitchToggle.IsOn = s.PlaybackAutoSwitch;
            ExperimentalRoutingToggle.IsEnabled = s.ExperimentalRouting.HasValue;
            ExperimentalRoutingToggle.IsOn = s.ExperimentalRouting ?? false;
            if (EarDetectionToggle.IsOn != s.EarDetectionEnabled)
                EarDetectionToggle.IsOn = s.EarDetectionEnabled;
            if (LowLatencyToggle.IsOn != s.LowLatencyMode)
                LowLatencyToggle.IsOn = s.LowLatencyMode;
        }
        finally { _applyingSwitching = false; }
    }

    private void GlobalHotkeyToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_applyingSwitching) return;
        GlobalHotkeyChanged?.Invoke(GlobalHotkeyToggle.IsOn);
    }

    private void PlaybackAutoSwitchToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_applyingSwitching) return;
        Client?.SetPlaybackAutoSwitch(PlaybackAutoSwitchToggle.IsOn);
    }

    private void ExperimentalRoutingToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_applyingSwitching) return;
        Client?.SetExperimentalRouting(ExperimentalRoutingToggle.IsOn);
    }

    private void EarDetectionToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_applyingSwitching) return;
        Client?.SetEarDetection(EarDetectionToggle.IsOn);
    }

    private void LowLatencyToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_applyingSwitching) return;
        Client?.SetLowLatency(LowLatencyToggle.IsOn);
    }

    private void Theme_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        var index = ThemeButtons.SelectedIndex;
        AppSettings.SetThemeIndex(index); // persist across restarts
        ThemeChanged?.Invoke(index switch
        {
            1 => ElementTheme.Light,
            2 => ElementTheme.Dark,
            _ => ElementTheme.Default,
        });
    }

    /// Fill the (hidden-by-default) device-info card from the 0x1D metadata.
    public void UpdateDeviceInfo(Snapshot s)
    {
        ModelText.Text = FriendlyModel(s.Model);
        FirmwareText.Text = string.IsNullOrWhiteSpace(s.Firmware) ? "—" : s.Firmware;
        SerialText.Text = string.IsNullOrWhiteSpace(s.Serial) ? "—" : s.Serial;
    }

    /// Map a known model number to a friendly name, else show the raw number.
    private static string FriendlyModel(string model) => model switch
    {
        "" => "—",
        "A3064" => "AirPods Pro 3 (A3064)",
        "A2968" or "A2931" or "A2699" => $"AirPods Pro 2 ({model})",
        "A2084" or "A2083" => $"AirPods Pro ({model})",
        _ => model,
    };

    // The device info (incl. serial) is covered by a frosted blur; the eye toggles it.
    private void RevealInfo_Toggled(object sender, RoutedEventArgs e)
    {
        if (InfoBlur is not null)
            InfoBlur.Visibility = RevealInfo.IsChecked == true ? Visibility.Collapsed : Visibility.Visible;
    }

}
