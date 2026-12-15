using Sorapods.WinUI.Ipc;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Sorapods.WinUI.Controls;

/// Stereo-Lock switch: keeps the AirPods on the stereo A2DP profile and forces the
/// Hands-Free (HFP) profile off, so playback never collapses to mono "telephone"
/// quality during games / voice chat. Renders Snapshot.StereoLock and sends
/// set_stereo_lock on toggle.
public sealed partial class StereoLockCard : UserControl
{
    public DaemonClient? Client { get; set; }

    private bool _applying;

    public StereoLockCard()
    {
        InitializeComponent();
    }

    /// Render the current Stereo-Lock state from a daemon Snapshot.
    public void Update(Snapshot s)
    {
        _applying = true;
        try
        {
            StereoLockSwitch.IsOn = s.StereoLock;
        }
        finally
        {
            _applying = false;
        }
    }

    private void StereoLock_Toggled(object sender, RoutedEventArgs e)
    {
        if (_applying) return;
        Client?.SetStereoLock(StereoLockSwitch.IsOn);
    }
}
