// Built with the Windows .NET Framework compiler (C# 5).
using System;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Threading;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Markup;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Media.Imaging;

internal sealed class Updater
{
    readonly Window window;
    readonly TextBlock status;
    readonly Button dismiss;
    bool canClose;

    static Brush ColorBrush(string hex)
    {
        if (hex.Length != 7 || hex[0] != '#') throw new FormatException();
        return new SolidColorBrush((Color)ColorConverter.ConvertFromString(hex));
    }

    Updater(string[] args)
    {
        var assembly = Assembly.GetExecutingAssembly();
        using (var xaml = assembly.GetManifestResourceStream("Window.xaml"))
            window = (Window)XamlReader.Load(xaml);
        using (var logo = assembly.GetManifestResourceStream("logo.png"))
            window.Icon = ((Image)window.FindName("Logo")).Source =
                BitmapFrame.Create(logo, BitmapCreateOptions.None, BitmapCacheOption.OnLoad);

        var card = (Border)window.FindName("Card");
        card.Background = ColorBrush(args[4]);
        card.BorderBrush = ColorBrush(args[8]);
        window.Foreground = ColorBrush(args[6]);
        var version = (TextBlock)window.FindName("Version");
        version.Text = "Version " + args[3];
        version.Foreground = ((TextBlock)window.FindName("Detail")).Foreground = ColorBrush(args[7]);
        var track = (Border)window.FindName("Track");
        track.Background = ColorBrush(args[5]);
        var bar = (Border)window.FindName("Bar");
        window.Loaded += delegate {
            if (SystemParameters.ClientAreaAnimation)
                bar.RenderTransform.BeginAnimation(TranslateTransform.XProperty,
                    new DoubleAnimation(0, track.ActualWidth - bar.Width, TimeSpan.FromSeconds(1.1)) {
                        AutoReverse = true, RepeatBehavior = RepeatBehavior.Forever,
                        EasingFunction = new SineEase { EasingMode = EasingMode.EaseInOut }
                    });
            else
                bar.HorizontalAlignment = HorizontalAlignment.Center;
        };
        status = (TextBlock)window.FindName("Status");
        dismiss = (Button)window.FindName("Dismiss");
        dismiss.Click += delegate { window.Close(); };
        window.Closing += (s, e) => e.Cancel = !canClose;
        window.MouseLeftButtonDown += delegate {
            if (Mouse.LeftButton == MouseButtonState.Pressed) window.DragMove();
        };
    }

    void Fail(string message)
    {
        canClose = true;
        window.Topmost = false;
        ((TextBlock)window.FindName("Heading")).Text = "Pax update";
        ((Border)window.FindName("Track")).Visibility = Visibility.Hidden;
        status.Text = message;
        ((TextBlock)window.FindName("Detail")).Text =
            "Open Pax from the Start menu. If it won't open, reinstall Pax.";
        dismiss.Visibility = Visibility.Visible;
        dismiss.Focus();
    }

    async void Install(Process parent, string setup, string version)
    {
        try {
            // Pax waits for this byte before exiting. Keep the window responsive
            // while the old process releases its executable and voice session.
            using (var output = Console.OpenStandardOutput()) output.WriteByte(1);
            if (!await Task.Run(() => parent.WaitForExit(30000))) {
                Fail("Pax is still running. The update was cancelled.");
                return;
            }
            status.Text = "Installing update…";
            using (var ready = new EventWaitHandle(false, EventResetMode.ManualReset,
                                                    @"Local\Pax.Update." + version)) {
                // Tauri's per-user NSIS installer relaunches the installed copy
                // from its actual install directory. Never start a second copy.
                using (var installer = Process.Start(new ProcessStartInfo(setup, "/S /UPDATE /R /ARGS") {
                    UseShellExecute = false
                })) {
                    if (!await Task.Run(() => installer.WaitForExit(180000))) {
                        Fail("Setup is taking longer than expected. It may still be running.");
                        return;
                    }
                    if (installer.ExitCode != 0) {
                        Fail("Installation failed (code " + installer.ExitCode + ").");
                        return;
                    }
                }
                status.Text = "Opening Pax…";
                if (!await Task.Run(() => ready.WaitOne(60000))) {
                    Fail("Pax hasn't confirmed that it opened.");
                    return;
                }
            }
            canClose = true;
            window.Close();
        } catch (Exception ex) {
            Fail(ex.Message);
        }
    }

    [STAThread]
    static int Main(string[] args)
    {
        if (args.Length != 9 || args[1] != Path.GetFileName(args[1]) ||
            !args[1].StartsWith("pax-") || !args[1].EndsWith("-setup.exe")) return 1;
        var setup = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, args[1]);
        try {
            using (var parent = Process.GetProcessById(int.Parse(args[0])))
            using (var file = File.Open(setup, FileMode.Open, FileAccess.Read, FileShare.Read))
            using (var sha = SHA256.Create()) {
                // Keep the checked file locked against replacement until setup exits.
                if (BitConverter.ToString(sha.ComputeHash(file)).Replace("-", "") != args[2]) return 1;
                var updater = new Updater(args);
                EventHandler rendered = null;
                rendered = delegate {
                    updater.window.ContentRendered -= rendered;
                    updater.Install(parent, setup, args[3]);
                };
                updater.window.ContentRendered += rendered;
                updater.window.ShowDialog();
            }
            File.Delete(setup);
            return 0;
        } catch (Exception) {
            // Failure before ContentRendered closes the pipe. Pax stays open.
            return 1;
        }
    }
}
