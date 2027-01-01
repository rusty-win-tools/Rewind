using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;
using System.Diagnostics;
using System.Runtime.InteropServices.WindowsRuntime;
using System.Text.Json;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private readonly List<(Grid Bar, TextBlock Message)> progressBars = [];
    private bool archiveBusy;
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? checkpointTimer;

    partial void OnPreviewClosed() => checkpointTimer?.Stop();

    private static string When(JsonElement id) =>
        id.ValueKind == JsonValueKind.Number && id.TryGetInt64(out var ms) && ms is >= 0 and <= 253402300799999
            ? DateTimeOffset.FromUnixTimeMilliseconds(ms).ToLocalTime().ToString("G") : "Unknown date";

    private static string Size(JsonElement size)
    {
        double n = size.GetDouble();
        foreach (var unit in new[] { "B", "KiB", "MiB", "GiB", "TiB" })
        {
            if (n < 1024) return $"{n:N1} {unit}";
            n /= 1024;
        }
        return $"{n:N1} PiB";
    }

    private static TextBlock Detail(string text) =>
        new() { Text = text, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };

    private static TextBlock ArchiveNote(string text)
    {
        var block = Caption(text);
        block.TextWrapping = TextWrapping.Wrap;
        block.TextTrimming = TextTrimming.None;
        return block;
    }

    private FrameworkElement HistoryPages(string summary, int page, bool more, Func<int, Task> change)
    {
        var range = ArchiveNote(summary);
        if (!more && page == 0) return range;
        range.VerticalAlignment = VerticalAlignment.Center;
        var previous = ActionButton("Previous", () => change(page - 1));
        var next = ActionButton("Next", () => change(page + 1));
        previous.IsEnabled = page > 0;
        next.IsEnabled = more;
        var actions = RustyUi.Toolbar(previous, next);
        actions.HorizontalAlignment = HorizontalAlignment.Right;
        return RustyUi.Cells((range, 1.6), (actions, 1));
    }

    private static Grid TimelineLine(FrameworkElement date, string files, string total, string added,
        FrameworkElement actions, bool header = false)
    {
        var line = RustyUi.Cells((date, 3.2), (RustyUi.Cell(files, true, header), .85),
            (RustyUi.Cell(total, true, header), 1.32), (RustyUi.Cell(added, true, header), 1.32), (actions, 2.65));
        line.Padding = new Thickness(8, 6, 8, 6);
        return line;
    }

    private static Grid VersionLine(FrameworkElement selection, FrameworkElement path, string change, string size,
        FrameworkElement action, bool header = false)
    {
        selection.Width = selection.MinWidth = 32;
        action.HorizontalAlignment = HorizontalAlignment.Right;
        var line = Row(selection, RustyUi.Cells((path, 4.5), (RustyUi.Cell(change, muted: header), 1.4),
            (RustyUi.Cell(size, true, header), 1.35)), new Grid { MinWidth = 88, Children = { action } });
        line.Padding = new Thickness(8, 6, 8, 6);
        return line;
    }

    private Grid ArchivePage(StackPanel body, FrameworkElement? footer = null)
    {
        var message = Caption("");
        message.VerticalAlignment = VerticalAlignment.Center;
        message.IsTextTrimmedChanged += (sender, _) => ToolTipService.SetToolTip(sender, sender.IsTextTrimmed ? sender.Text : null);
        var bar = Row(new ProgressRing { Width = 24, Height = 24, IsActive = true }, message,
            ActionButton("Cancel task (Esc)", async () => await CallAsync(new { op = "cancel" })));
        bar.Visibility = Visibility.Collapsed;
        bar.Margin = new(0, 0, 10, 10);
        progressBars.Add((bar, message));
        var scroll = new ScrollViewer { Content = body, Padding = new(0, 0, 10, 0) };
        var grid = new Grid();
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        grid.RowDefinitions.Add(new RowDefinition());
        Grid.SetRow(scroll, 1);
        grid.Children.Add(bar);
        grid.Children.Add(scroll);
        if (footer != null)
        {
            grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            Grid.SetRow(footer, 2);
            grid.Children.Add(footer);
        }
        return grid;
    }

    private async Task<JsonElement> Archive(string description, object request)
    {
        if (archiveBusy) throw new InvalidOperationException("Finish the current archive task first.");
        archiveBusy = true;
        try
        {
            await CallAsync(request);
            foreach (var (bar, text) in progressBars)
            {
                text.Text = description;
                bar.Visibility = Visibility.Visible;
            }
            while (true)
            {
                await Task.Delay(125);
                var status = await CallAsync(new { op = "poll" });
                if (!status.GetProperty("busy").GetBoolean()) return status.GetProperty("data");
                string count = status.GetProperty("total").GetInt32() == 0 ? $"{status.GetProperty("done")}"
                    : $"{status.GetProperty("done")} / {status.GetProperty("total")}";
                foreach (var (_, text) in progressBars)
                    text.Text = $"{description}  ·  {count}  ·  {Size(status.GetProperty("bytes"))} read  ·  {status.GetProperty("file")}";
            }
        }
        finally
        {
            archiveBusy = false;
            foreach (var (bar, _) in progressBars) bar.Visibility = Visibility.Collapsed;
        }
    }

    private void BuildPages()
    {
        Dictionary<string, string> drafts = [];
        HashSet<int> selected = [];
        ulong selectedDate = 0;
        string[] trackedPaths = [], scheduledPaths = [];
        var interval = new NumberBox { Minimum = 5, Maximum = 10080, Value = 60, Width = 126 };
        AutomationProperties.SetName(interval, "Snapshot interval in minutes");
        var scheduleInfo = Detail("Off. The timer runs only while this window is open.");
        var scheduleResult = Detail("");
        var arm = new Button { Content = "Arm schedule…" };
        var timer = checkpointTimer = DispatcherQueue.CreateTimer();
        timer.Interval = TimeSpan.FromSeconds(5);
        var elapsed = new Stopwatch();
        TimeSpan period = default;
        CanClosePreviewAsync = async () =>
        {
            if (archiveBusy)
            {
                Notify("Wait for the archive task or cancel it before closing.");
                return false;
            }
            return (drafts.Count == 0 && !timer.IsRunning && selected.Count == 0) ||
                await ConfirmAsync("Close Rewind?",
                    "Any running schedule will be disarmed. Unsaved notes and recovery selections will be lost. Saved history won’t change.", "Close");
        };
        var history = new StackPanel { Spacing = 8 };
        var folders = new StackPanel { Spacing = 12 };
        var timeline = new StackPanel { Spacing = 10 };
        var snapshots = new StackPanel { Spacing = 8 };
        var compare = new StackPanel { Spacing = 10 };
        var versions = new StackPanel { Spacing = 10 };
        var browser = new StackPanel { Spacing = 8, Visibility = Visibility.Collapsed };
        var compareFooter = new StackPanel();
        var searchFooter = new StackPanel();
        var storage = new StackPanel { Spacing = 10 };
        var estimates = new StackPanel { Spacing = 8 };
        var rows = new StackPanel { Spacing = 8 };
        var recovery = new StackPanel { Spacing = 10 };
        static ComboBox FolderList() => new() { Header = "History folder", HorizontalAlignment = HorizontalAlignment.Stretch };
        var source = FolderList();
        var compareSource = FolderList();
        var findSource = FolderList();
        var date = new ComboBox { Header = "Snapshot", HorizontalAlignment = HorizontalAlignment.Stretch };
        var other = new ComboBox { Header = "Compare to", HorizontalAlignment = HorizontalAlignment.Stretch };
        var timelineFilter = new TextBox { Header = "Filter snapshots", PlaceholderText = "Note or date (Ctrl+F)", MaxLength = 256 };
        var versionQuery = new TextBox { Header = "Saved path", PlaceholderText = "Leave blank for all versions", MaxLength = 512 };
        var filter = new TextBox { PlaceholderText = "Part of a saved path", MaxLength = 512 };
        AutomationProperties.SetName(timelineFilter, "Filter timeline by date or note");
        AutomationProperties.SetName(versionQuery, "Find saved versions by path");
        AutomationProperties.SetName(filter, "Saved path filter");
        var status = new ComboBox { MinWidth = 120, PlaceholderText = "All" };
        AutomationProperties.SetName(status, "Change type");
        var context = ArchiveNote("");
        var controls = new StackPanel { Visibility = Visibility.Collapsed, Spacing = 10,
            Children = { compareSource, RustyUi.Pair(date, other, 580) } };
        var compareEmpty = RustyUi.Empty("\uE8A9", "No snapshots to compare",
            "Take a snapshot in Folders to browse its contents. Save a second one to compare changes.");
        var findEmpty = RustyUi.Empty("\uE721", "No saved versions",
            "Take a snapshot in Folders before looking up a file by its saved path.");
        var selectionCount = ArchiveNote("Nothing selected");
        selectionCount.VerticalAlignment = VerticalAlignment.Center;
        AutomationProperties.SetLiveSetting(selectionCount, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Polite);
        var selectionActions = RustyUi.Toolbar();
        var selectionBar = RustyUi.Inset(RustyUi.Pair(selectionCount, selectionActions, 705, .64));
        selectionBar.Margin = new(0, 8, 10, 0);
        compareFooter.Children.Add(selectionBar);
        var timelineTools = RustyUi.Pair(source, timelineFilter, 630, 1.45);
        var selectedBoxes = new List<(CheckBox Box, ulong Date)>();
        var selectShown = new Button { Content = "Select shown" };
        string visibleFilter = "", visibleStatus = "";
        string StatusFilter() => status.SelectedIndex > 0 ? status.SelectedItem as string ?? "" : "";
        void UpdateSelectShown() => selectShown.IsEnabled = filter.Text == visibleFilter && StatusFilter() == visibleStatus;
        filter.TextChanged += (_, _) => UpdateSelectShown();
        status.SelectionChanged += (_, _) => UpdateSelectShown();
        Dictionary<string, Func<Task>> snapshotActions = [];
        string? activeFolder = null, recovered = null;
        bool searchResults = false, loadingSources = false;
        JsonElement[] dates = [], choices = [], comparisons = [];
        ulong token = 0;
        int revision = 0;
        var pin = new Button { Content = "Pin date" };
        var find = ActionButton("Find versions", () => ListHistory(true), true);
        find.VerticalAlignment = VerticalAlignment.Bottom;
        var searchTools = RustyUi.Pair(findSource, Row(new FontIcon
            { Glyph = "\uE721", FontSize = 16, VerticalAlignment = VerticalAlignment.Bottom, Margin = new(0, 0, 0, 8) }, versionQuery, find), 740);
        pin.Click += async (_, _) => await GuardAsync(() => Pin(Chosen()));

        async Task Pin(JsonElement snapshot)
        {
            RequireNoSelection();
            var id = snapshot.GetProperty("id").GetUInt64();
            var result = await Archive("Updating protection", new { op = "pin", id, pinned = !snapshot.GetProperty("pinned").GetBoolean() });
            await Reload();
            Notify(result.GetProperty("pinned").GetBoolean() ? "Date protected from retention." : "Date unpinned.");
        }

        async Task Verify(JsonElement snapshot)
        {
            var data = await Archive("Verifying SHA-256", new { op = "verify", id = snapshot.GetProperty("id").GetUInt64() });
            Notify($"{data.GetProperty("verified")} files passed verification.", InfoBarSeverity.Success);
        }

        JsonElement Chosen() => date.SelectedIndex >= 0 && date.SelectedIndex < choices.Length
            ? choices[date.SelectedIndex] : throw new InvalidOperationException("Choose a snapshot first.");

        string DateName(JsonElement item) => $"{When(item.GetProperty("id"))}  ·  {item.GetProperty("label")}" +
            (item.GetProperty("pinned").GetBoolean() ? "  ·  Pinned" : "");

        void RequireNoSelection()
        {
            if (selected.Count > 0)
                throw new InvalidOperationException("Recover or clear the selection in Recovery before switching dates.");
        }

        void UpdateSelection()
        {
            bool any = selected.Count > 0;
            if (!any) selectedDate = 0;
            string stamp = selectedDate <= 253402300799999
                ? DateTimeOffset.FromUnixTimeMilliseconds((long)selectedDate).ToLocalTime().ToString("G") : "Unknown date";
            selectionCount.Text = any ? $"{selected.Count:N0} selected  ·  {stamp}" : "Choose entries from a single snapshot.";
            source.IsEnabled = compareSource.IsEnabled = findSource.IsEnabled = date.IsEnabled = other.IsEnabled = !any;
            foreach (var (box, id) in selectedBoxes) box.IsEnabled = !any || selectedDate == id;
        }

        void ClearSelection()
        {
            selected.Clear();
            foreach (var (box, _) in selectedBoxes) box.IsChecked = false;
            UpdateSelection();
        }

        void ResetResults()
        {
            revision++;
            token = 0;
            selectedBoxes.Clear();
            ClearSelection();
            selectionBar.Visibility = Visibility.Collapsed;
            browser.Visibility = Visibility.Collapsed;
            rows.Children.Clear();
            context.Text = "Compare two dates, or search for distinct versions across every snapshot of this folder.";
        }

        void SetComparison()
        {
            ResetResults();
            if (date.SelectedIndex < 0 || date.SelectedIndex >= choices.Length) return;
            int index = date.SelectedIndex;
            comparisons = choices.Where((_, i) => i != index).ToArray();
            other.ItemsSource = new[] { "No comparison" }.Concat(comparisons.Select(DateName)).ToArray();
            other.SelectedIndex = index + 1 < choices.Length ? index + 1 : 0;
            pin.Content = Chosen().GetProperty("pinned").GetBoolean() ? "Unpin date" : "Pin date";
        }

        void Timeline(int page)
        {
            snapshots.Children.Clear();
            string query = timelineFilter.Text.Trim();
            int[] matches = Enumerable.Range(0, choices.Length)
                .Where(i => DateName(choices[i]).Contains(query, StringComparison.CurrentCultureIgnoreCase)).ToArray();
            if (choices.Length == 0)
            {
                snapshots.Children.Add(RustyUi.Empty("\uE81C", "No dates saved yet", "Choose a tracked folder and take a snapshot to start a timeline."));
                return;
            }
            if (matches.Length == 0)
            {
                snapshots.Children.Add(RustyUi.Empty("\uE721", "No matching dates", "Try another date or note, or press Esc to show the full timeline."));
                return;
            }
            FrameworkElement Pager() => HistoryPages($"{matches.Length:N0} of {choices.Length:N0} dates  ·  Newest first  ·  Page {page + 1}",
                page, (page + 1) * 32 < matches.Length, p => { Timeline(p); return Task.CompletedTask; });
            snapshots.Children.Add(Pager());
            var table = new StackPanel { Spacing = 2 };
            var header = RustyUi.Inset(TimelineLine(Caption("Snapshot and note"), "Files", "Size", "New data", Caption("Actions"), true));
            header.Padding = new Thickness(0);
            table.Children.Add(header);
            foreach (int index in matches.Skip(page * 32).Take(32))
            {
                var snapshot = choices[index];
                var open = ActionButton("Compare", async () =>
                {
                    RequireNoSelection();
                    if (archiveBusy || index >= choices.Length || !snapshot.Equals(choices[index])) return;
                    date.SelectedIndex = index;
                    SetComparison();
                    GoTo(2);
                    await ListHistory(false);
                });
                var title = DateName(snapshot);
                AutomationProperties.SetName(open, $"Compare {title}");
                bool pinned = snapshot.GetProperty("pinned").GetBoolean();
                var protect = IconButton(pinned ? "\uE77A" : "\uE718", $"{(pinned ? "Unpin" : "Pin")} {title}");
                protect.Click += async (_, _) => await GuardAsync(() => Pin(snapshot));
                var verify = IconButton("\uE73E", $"Verify all files from {title}");
                verify.Click += async (_, _) => await GuardAsync(() => Verify(snapshot));
                var summary = new StackPanel { Spacing = 2, Children = { Detail(When(snapshot.GetProperty("id"))) } };
                string note = snapshot.GetProperty("label").ToString();
                if (note.Length > 0 || pinned)
                    summary.Children.Add(ArchiveNote(pinned ? (note.Length > 0 ? $"Pinned  ·  {note}" : "Pinned") : note));
                table.Children.Add(TimelineLine(summary, $"{snapshot.GetProperty("files").GetInt32():N0}",
                    Size(snapshot.GetProperty("bytes")), Size(snapshot.GetProperty("added")), RustyUi.Toolbar(open, protect, verify)));
            }
            var listing = Card(table);
            listing.Padding = new Thickness(10, 8, 10, 8);
            snapshots.Children.Add(listing);
            if (matches.Length > 32) snapshots.Children.Add(Pager());
        }

        timelineFilter.TextChanged += (_, _) => Timeline(0);
        compareSource.SelectionChanged += (_, _) =>
        {
            if (!loadingSources && compareSource.SelectedIndex >= 0) source.SelectedIndex = compareSource.SelectedIndex;
        };
        findSource.SelectionChanged += (_, _) =>
        {
            if (!loadingSources && findSource.SelectedIndex >= 0) source.SelectedIndex = findSource.SelectedIndex;
        };
        source.SelectionChanged += (_, _) =>
        {
            compareSource.SelectedIndex = findSource.SelectedIndex = source.SelectedIndex;
            ResetResults();
            date.SelectedIndex = -1;
            choices = dates.Where(s => s.GetProperty("folder").GetString() == source.SelectedItem as string).ToArray();
            date.ItemsSource = choices.Select(DateName).ToArray();
            if (choices.Length > 0) date.SelectedIndex = 0;
            Timeline(0);
        };
        date.SelectionChanged += (_, _) => SetComparison();
        other.SelectionChanged += (_, _) => ResetResults();

        async Task Reload(string? focus = null)
        {
            RequireNoSelection();
            string? previous = source.SelectedItem as string;
            ulong? previousDate = date.SelectedIndex >= 0 && date.SelectedIndex < choices.Length ? Chosen().GetProperty("id").GetUInt64() : null;
            var data = await Archive("Opening local history", new { op = "catalog" });
            trackedPaths = data.GetProperty("tracked").EnumerateArray().Select(p => p.GetString()!).ToArray();
            if (activeFolder != null && !trackedPaths.Contains(activeFolder)) activeFolder = null;
            if (timer.IsRunning && !trackedPaths.SequenceEqual(scheduledPaths))
            {
                Pause();
                scheduleResult.Text = "Tracked folders changed. Review the list before rearming.";
            }
            dates = data.GetProperty("dates").EnumerateArray().ToArray();
            string[] paths = dates.Select(s => s.GetProperty("folder").GetString()!).Distinct().ToArray();
            loadingSources = true;
            try
            {
                source.SelectedIndex = -1;
                source.ItemsSource = compareSource.ItemsSource = findSource.ItemsSource = paths;
                source.SelectedIndex = paths.Length == 0 ? -1 : Math.Max(0, Array.IndexOf(paths, focus ?? previous));
            }
            finally { loadingSources = false; }
            int prior = Array.FindIndex(choices, item => item.GetProperty("id").GetUInt64() == previousDate);
            if (focus == null && previous == source.SelectedItem as string && prior >= 0) date.SelectedIndex = prior;
            controls.Visibility = searchTools.Visibility = timelineTools.Visibility = ShowIf(dates.Length > 0);
            findSource.IsEnabled = versionQuery.IsEnabled = dates.Length > 0;
            compareEmpty.Visibility = findEmpty.Visibility = ShowIf(dates.Length == 0);
            if (focus != null) timelineFilter.Text = "";
            Timeline(0);
            estimates.Children.Clear();
            ResetResults();
            history.Children.Clear();
            folders.Children.Clear();
            snapshotActions.Clear();
            history.Children.Add(Heading($"{trackedPaths.Length:N0} tracked folders  ·  {dates.Length:N0} snapshots"));
            history.Children.Add(Detail("Tracking remembers a path. Taking a snapshot stores unencrypted copies in this PC’s Rewind.WinUI profile."));
            history.Children.Add(ArchiveNote("Use fully local folders. Links and online-only files stop capture."));
            var trackedCards = new List<FrameworkElement>();
            var pastCards = new List<FrameworkElement>();
            foreach (var path in data.GetProperty("roots").EnumerateArray())
            {
                string folder = path.GetString()!;
                bool tracked = trackedPaths.Contains(folder);
                var saved = dates.Where(d => d.GetProperty("folder").GetString() == folder).ToArray();
                var panel = new StackPanel { Spacing = 10, Children = {
                    Row(new FontIcon { Glyph = "\uE8B7", FontSize = 17 }, Detail(folder),
                        RustyUi.Badge(saved.Length == 1 ? "1 snapshot" : $"{saved.Length:N0} snapshots"))
                }};
                var buttons = RustyUi.Toolbar();
                if (saved.Length > 0)
                {
                    panel.Children.Add(RustyUi.Cells((ArchiveNote($"Latest: {DateName(saved[0])}"), 3),
                        (RustyUi.Cell(Size(saved[0].GetProperty("bytes")), true), 1)));
                    var openTimeline = ActionButton("Timeline", () =>
                    {
                        RequireNoSelection();
                        source.SelectedItem = folder;
                        date.SelectedIndex = 0;
                        timelineFilter.Text = "";
                        GoTo(1);
                        return Task.CompletedTask;
                    });
                    AutomationProperties.SetName(openTimeline, $"Timeline for {folder}");
                    buttons.Children.Add(openTimeline);
                }
                if (tracked)
                {
                    var note = new TextBox { PlaceholderText = "Optional snapshot note", MaxLength = 60, Text = drafts.GetValueOrDefault(folder, "") };
                    note.GotFocus += (_, _) => activeFolder = folder;
                    note.TextChanged += (_, _) =>
                    {
                        if (string.IsNullOrWhiteSpace(note.Text)) drafts.Remove(folder);
                        else drafts[folder] = note.Text;
                    };
                    AutomationProperties.SetName(note, $"Snapshot note for {folder}");
                    snapshotActions[folder] = async () =>
                    {
                        RequireNoSelection();
                        if (!await ConfirmAsync("Save an unencrypted copy?", $"{folder}\n\nAll regular files will be read and saved in this PC’s Rewind history. Close editors before starting.", "Save snapshot")) return;
                        string savedNote = note.Text.Trim();
                        var result = await Archive("Saving and verifying", new { op = "capture", folder, note = savedNote });
                        if (note.Text.Trim() == savedNote) drafts.Remove(folder);
                        await Reload(folder);
                        if (hostIndex == 0) GoTo(1);
                        Notify($"Saved and verified {result.GetProperty("files")} files.", InfoBarSeverity.Success);
                    };
                    var capture = ActionButton("Take snapshot", snapshotActions[folder], true);
                    AutomationProperties.SetName(capture, $"Take snapshot of {folder}");
                    ToolTipService.SetToolTip(capture, "Focus the note and press Ctrl+S to take a snapshot.");
                    panel.Children.Add(note);
                    buttons.Children.Insert(0, capture);
                    var stop = ActionButton("Stop tracking", async () =>
                    {
                        RequireNoSelection();
                        if (timer.IsRunning) throw new InvalidOperationException("Pause the schedule before changing tracked folders.");
                        if (!await ConfirmAsync("Stop tracking?", $"{folder}\n\nCurrent files and saved snapshots will be kept. Any draft note for this folder will be discarded.", "Stop tracking")) return;
                        await Archive("Updating folders", new { op = "forget", folder });
                        drafts.Remove(folder);
                        await Reload();
                    });
                    AutomationProperties.SetName(stop, $"Stop tracking {folder}");
                    buttons.Children.Add(stop);
                }
                panel.Children.Add(buttons);
                (tracked ? trackedCards : pastCards).Add(Card(panel));
            }
            if (trackedCards.Count == 0)
                folders.Children.Add(RustyUi.Empty("\uE8B7", "Add or drop local folders",
                    "Choose Add folders (Ctrl+O), then enter an optional note and take a snapshot. No schedule starts automatically."));
            else folders.Children.Add(RustyUi.Tiles(trackedCards, 406, 2));
            if (pastCards.Count > 0)
            {
                folders.Children.Add(Heading("Saved history · no longer tracked"));
                folders.Children.Add(RustyUi.Tiles(pastCards, 360, 2));
            }
        }

        async Task AddFolder()
        {
            if (archiveBusy || timer.IsRunning) throw new InvalidOperationException("Finish active work and pause the schedule before adding folders.");
            RequireNoSelection();
            var picker = new Microsoft.Windows.Storage.Pickers.FolderPicker(AppWindow.Id);
            var chosen = await picker.PickMultipleFoldersAsync();
            if (chosen == null || chosen.Count == 0) return;
            var paths = chosen.Select(folder => folder.Path).ToArray();
            if (paths.Length == 1) await Track(paths);
            else await ReviewInputsAsync(paths);
        }

        async Task Track(string[] paths)
        {
            RequireNoSelection();
            if (timer.IsRunning) throw new InvalidOperationException("Pause the schedule before changing tracked folders.");
            if (paths.Length is < 1 or > 64) throw new InvalidOperationException("Choose up to 64 local folders.");
            var description = paths.Length == 1 ? paths[0] : $"All {paths.Length} reviewed folders";
            if (!await ConfirmAsync("Track these folders?", $"{description}\n\nOnly paths will be remembered. No snapshots will be taken and no schedule will start.", "Add folders")) return;
            var added = await Archive("Checking folder boundaries", new { op = "track", folders = paths });
            activeFolder = added.GetProperty("folder").GetString();
            await Reload();
            GoTo(0);
        }

        ReceivePathsAsync = Track;
        PageSurface.AllowDrop = true;
        PageSurface.DragOver += (_, e) => e.AcceptedOperation =
            !archiveBusy && !timer.IsRunning && selected.Count == 0 && e.DataView.Contains(StandardDataFormats.StorageItems)
                ? DataPackageOperation.Copy : DataPackageOperation.None;
        PageSurface.Drop += async (_, e) =>
        {
            if (archiveBusy || timer.IsRunning || selected.Count > 0 || !e.DataView.Contains(StandardDataFormats.StorageItems)) return;
            e.Handled = true;
            var deferral = e.GetDeferral();
            string[] paths = [];
            try
            {
                await GuardAsync(async () =>
                {
                    var items = await e.DataView.GetStorageItemsAsync();
                    if (items.Count is < 1 or > 64 || items.Any(item => item is not StorageFolder))
                        throw new InvalidOperationException("Drop up to 64 local folders. No files or mixed selections.");
                    paths = items.Select(item => item.Path).ToArray();
                });
            }
            finally { deferral.Complete(); }
            if (paths.Length > 0) await GuardAsync(async () => await ReviewInputsAsync(paths));
        };

        void Pause()
        {
            timer.Stop();
            elapsed.Reset();
            scheduledPaths = [];
            interval.IsEnabled = true;
            arm.Content = "Arm schedule…";
            scheduleInfo.Text = "Off. Closing also disarms the schedule.";
        }

        void ScheduleNext()
        {
            period = TimeSpan.FromMinutes(interval.Value);
            elapsed.Restart();
            var due = DateTimeOffset.Now + period;
            scheduleInfo.Text = $"Armed for {scheduledPaths.Length} folders  ·  Next run {due.LocalDateTime:g}  ·  Closing disarms it.";
        }
        arm.Click += async (_, _) => await GuardAsync(async () =>
        {
            if (timer.IsRunning)
            {
                Pause();
                return;
            }
            if (archiveBusy || trackedPaths.Length == 0 || !double.IsInteger(interval.Value) || interval.Value is < 5 or > 10080)
                throw new InvalidOperationException("Track a folder and choose a whole interval from 5 to 10,080 minutes while idle.");
            var approved = trackedPaths;
            if (!await ConfirmAsync("Arm scheduled snapshots?",
                $"Every {interval.Value:N0} minutes save and verify unencrypted copies of all {approved.Length} tracked folders. This runs while minimized, uses local space, and stops when you close Rewind. First run is after one interval.", "Arm schedule")) return;
            scheduledPaths = approved;
            interval.IsEnabled = false;
            ScheduleNext();
            timer.Start();
            arm.Content = "Pause schedule";
        });
        timer.Tick += async (_, _) =>
        {
            if (!timer.IsRunning || elapsed.Elapsed < period || archiveBusy || hostDialog || hostClosing || hostCheckingClose) return;
            await GuardAsync(async () =>
            {
                try
                {
                    var data = await Archive("Scheduled snapshots", new { op = "scheduled", folders = scheduledPaths });
                    var problems = data.GetProperty("problems").EnumerateArray().Select(p => p.GetString());
                    scheduleResult.Text = $"Last run {DateTime.Now:g}  ·  Saved {data.GetProperty("saved")} of {data.GetProperty("total")}.\n" +
                        string.Join("\n", problems);
                    if (data.GetProperty("saved").GetInt32() != data.GetProperty("total").GetInt32())
                        Notify("Scheduled capture was incomplete. See Folders.", InfoBarSeverity.Warning);
                    estimates.Children.Clear();
                    if (selected.Count == 0) await Reload();
                    else scheduleResult.Text += "Refresh after reviewing your recovery selection.";
                }
                catch
                {
                    Pause();
                    throw;
                }
                finally
                {
                    if (timer.IsRunning) ScheduleNext();
                }
            });
        };

        async Task ReviewRecovery(int page)
        {
            if (archiveBusy) { Notify("Finish the archive task before reviewing this selection."); return; }
            recovery.Children.Clear();
            if (recovered is string path)
                recovery.Children.Add(Card(Row(new FontIcon { Glyph = "\uE73E" },
                    new StackPanel { Spacing = 4, Children = { Heading("Last verified recovery"), Detail(path) } },
                    ActionButton("Show folder", async () =>
                    {
                        var checkedFolder = await CallAsync(new { op = "reveal" });
                        if (path != checkedFolder.GetProperty("path").GetString() || !await Launcher.LaunchFolderPathAsync(path))
                            throw new InvalidOperationException("The recovery folder is no longer available.");
                    }))));
            if (selected.Count == 0)
            {
                recovery.Children.Add(RustyUi.Empty("\uE8FB", "No entries selected",
                    "Choose files or folders from one snapshot. Folders include all saved children, even those hidden by a filter."));
                recovery.Children.Add(RustyUi.Toolbar(
                    ActionButton("Compare dates", () => { GoTo(2); return Task.CompletedTask; }),
                    ActionButton("Find versions", () => { GoTo(3); return Task.CompletedTask; })));
                return;
            }
            var indices = selected.ToArray();
            ulong current = token;
            var data = await CallAsync(new { op = "selection", token = current, indices, page });
            if (current != token || !selected.SetEquals(indices)) return;
            page = data.GetProperty("page").GetInt32();
            string label = $"{indices.Length:N0} entries from {When(data.GetProperty("id"))}";
            var review = new StackPanel { Spacing = 8, Children = {
                Heading(label), Detail("Folders include every saved child. A new recovery folder will be created separately from all sources. Contents are verified before and after writing.")
            }};
            review.Children.Add(RustyUi.Toolbar(ActionButton("Recover to…", async () =>
            {
                if (await OpenFolderAsync() is not string destination) return;
                if (!await ConfirmAsync("Create a separate verified copy?", $"{label}\n\nIncluding all saved folder contents, under:\n{destination}\n\nNo originals will be replaced.", "Recover")) return;
                if (current != token || !selected.SetEquals(indices)) throw new InvalidOperationException("Review the current selection again.");
                try
                {
                    var result = await Archive("Recovering and rechecking", new { op = "recover", token = current,
                        ticket = data.GetProperty("ticket").GetUInt64(), destination, confirmed = true });
                    recovered = result.GetProperty("path").GetString();
                    ClearSelection();
                    Notify($"Verified the new copy in {recovered}", InfoBarSeverity.Success);
                }
                finally { await ReviewRecovery(0); }
            }, true), ActionButton("Change selection", () => { GoTo(searchResults ? 3 : 2); return Task.CompletedTask; }),
                ActionButton("Clear selection", async () =>
                {
                    if (archiveBusy) return;
                    ClearSelection();
                    await ReviewRecovery(0);
                })));
            recovery.Children.Add(Card(review));
            int count = data.GetProperty("count").GetInt32();
            FrameworkElement Pager() => HistoryPages($"Selected paths  ·  Page {page + 1:N0} of {(count + 49) / 50:N0}",
                page, data.GetProperty("more").GetBoolean(), ReviewRecovery);
            recovery.Children.Add(Pager());
            var paths = new StackPanel { Spacing = 8 };
            foreach (var entry in data.GetProperty("names").EnumerateArray())
                paths.Children.Add(Detail(entry.GetString()!));
            recovery.Children.Add(Card(paths));
            if (count > 50) recovery.Children.Add(Pager());
        }

        async Task ShowRows(int page)
        {
            if (archiveBusy) return;
            if (token == 0) throw new InvalidOperationException("Compare dates or search history first.");
            int current = ++revision;
            string pathFilter = filter.Text, typeFilter = StatusFilter();
            var data = await CallAsync(new { op = "rows", token, page, filter = pathFilter, status = typeFilter });
            if (revision != current) return;
            visibleFilter = pathFilter;
            visibleStatus = typeFilter;
            UpdateSelectShown();
            rows.Children.Clear();
            selectedBoxes.Clear();
            page = data.GetProperty("page").GetInt32();
            int count = data.GetProperty("count").GetInt32();
            if (data.GetProperty("truncated").GetBoolean()) rows.Children.Add(Detail("Search limit reached. Narrow the path and search again."));
            if (count == 0)
            {
                rows.Children.Add(RustyUi.Empty("\uE721", "No matching versions",
                    "Try another saved path, change the status filter or choose another date."));
                selectionBar.Visibility = ShowIf(selected.Count > 0);
                UpdateSelection();
                return;
            }
            FrameworkElement Pager() => HistoryPages($"{count:N0} results  ·  Page {page + 1:N0} of {(count + 39) / 40:N0}",
                page, data.GetProperty("more").GetBoolean(), ShowRows);
            rows.Children.Add(Pager());
            var table = new StackPanel { Spacing = 3 };
            var header = RustyUi.Inset(VersionLine(new Grid(), Caption("Saved path and date"), "Change", "Size", Caption("Inspect"), true));
            header.Padding = new Thickness(0);
            table.Children.Add(header);
            foreach (var item in data.GetProperty("entries").EnumerateArray())
            {
                string name = item.GetProperty("name").GetString()!;
                string stamp = When(item.GetProperty("id"));
                bool dir = item.GetProperty("dir").GetBoolean();
                int index = item.GetProperty("index").GetInt32();
                ulong snapshotToken = token;
                var mark = new CheckBox { IsChecked = selected.Contains(index), VerticalAlignment = VerticalAlignment.Center };
                AutomationProperties.SetName(mark, $"Select {name} from {stamp}");
                ToolTipService.SetToolTip(mark, "Select for recovery");
                ulong version = item.GetProperty("id").GetUInt64();
                selectedBoxes.Add((mark, version));
                mark.Click += (_, _) =>
                {
                    if (archiveBusy || token != snapshotToken)
                    {
                        mark.IsChecked = selected.Contains(index);
                        return;
                    }
                    if (mark.IsChecked == true) { selected.Add(index); selectedDate = version; }
                    else selected.Remove(index);
                    UpdateSelection();
                };
                var path = new StackPanel { Spacing = 2, Children = { Detail(name), ArchiveNote(stamp) } };
                string change = item.GetProperty("change").GetString()!;
                if (dir)
                {
                    table.Children.Add(VersionLine(mark, path, change, "Folder", new FontIcon { Glyph = "\uE8B7", FontSize = 17 }));
                    continue;
                }
                var preview = new StackPanel { Spacing = 6 };
                var previewBox = RustyUi.Inset(preview);
                previewBox.Visibility = Visibility.Collapsed;
                var previewLabel = new TextBlock { Text = "Preview" };
                var inspect = ActionButton("Preview", async () =>
                {
                    if (previewBox.Visibility == Visibility.Visible)
                    {
                        previewBox.Visibility = Visibility.Collapsed;
                        preview.Children.Clear();
                        previewLabel.Text = "Preview";
                        return;
                    }
                    var result = await Archive("Verifying file", new { op = "preview", token = snapshotToken, index });
                    ShowPreview(preview, result);
                    previewBox.Visibility = Visibility.Visible;
                    previewLabel.Text = "Hide";
                });
                inspect.Content = previewLabel;
                AutomationProperties.SetName(inspect, $"Toggle preview of {name} from {stamp}");
                var line = VersionLine(mark, path, change, Size(item.GetProperty("bytes")), inspect);
                string metadata = $"Modified: {When(item.GetProperty("modified"))}\nSHA-256: {item.GetProperty("hash")}";
                ToolTipService.SetToolTip(line, metadata);
                AutomationProperties.SetHelpText(inspect, metadata);
                table.Children.Add(line);
                table.Children.Add(previewBox);
            }
            var listing = Card(table);
            listing.Padding = new Thickness(10, 8, 10, 8);
            rows.Children.Add(listing);
            if (count > 40) rows.Children.Add(Pager());
            selectionBar.Visibility = Visibility.Visible;
            UpdateSelection();
        }

        async Task ListHistory(bool search)
        {
            RequireNoSelection();
            int current = revision;
            var id = Chosen().GetProperty("id").GetUInt64();
            ulong? baseline = other.SelectedIndex > 0 ? comparisons[other.SelectedIndex - 1].GetProperty("id").GetUInt64() : null;
            string query = versionQuery.Text;
            var result = search
                ? await Archive("Searching versions", new { op = "search", folder = source.SelectedItem as string, query })
                : await Archive("Comparing contents", new { op = "compare", id, @base = baseline });
            if (revision != current) return;
            token = result.GetProperty("token").GetUInt64();
            if (searchResults != search)
            {
                (searchResults ? versions : compare).Children.Remove(browser);
                (search ? versions : compare).Children.Add(browser);
                (searchResults ? searchFooter : compareFooter).Children.Remove(selectionBar);
                (search ? searchFooter : compareFooter).Children.Add(selectionBar);
                searchResults = search;
            }
            browser.Visibility = Visibility.Visible;
            filter.Text = "";
            selectShown.Visibility = ShowIf(!search);
            status.ItemsSource = search ? new[] { "All", "Older", "Latest", "Earlier", "Removed" } : new[] { "All", "Changes", "Added", "Changed", "Removed", "Unchanged" };
            status.SelectedIndex = 0;
            context.Text = search ? $"Distinct saved versions matching “{query}”. Removed means absent from the latest snapshot."
                : "Select shown uses one date across all matching pages. Apply the Removed filter to select comparison-date copies.";
            await ShowRows(0);
        }

        controls.Children.Add(RustyUi.Toolbar(ActionButton("Compare", () => ListHistory(false), true), pin,
            ActionButton("Verify date", () => Verify(Chosen()))));
        browser.Children.Add(Row(status, filter, ActionButton("Apply filter", () => ShowRows(0))));
        selectShown.Click += async (_, _) => await GuardAsync(async () =>
        {
            if (archiveBusy || token == 0) return;
            int view = revision;
            var result = await CallAsync(new { op = "select_shown", token, id = Chosen().GetProperty("id").GetUInt64(),
                filter = visibleFilter, status = visibleStatus });
            if (view != revision || !selectShown.IsEnabled) return;
            selected = result.GetProperty("indices").EnumerateArray().Select(v => v.GetInt32()).ToHashSet();
            selectedDate = result.GetProperty("id").GetUInt64();
            UpdateSelection();
            await ShowRows(0);
        });
        selectionActions.Children.Add(selectShown);
        selectionActions.Children.Add(ActionButton("Clear selection", () => { if (!archiveBusy) ClearSelection(); return Task.CompletedTask; }));
        selectionActions.Children.Add(ActionButton("Review recovery", () => { GoTo(5); return Task.CompletedTask; }, true));
        selectionBar.Visibility = Visibility.Collapsed;
        browser.Children.Add(context);
        browser.Children.Add(rows);
        timeline.Children.Add(timelineTools);
        timeline.Children.Add(snapshots);
        compare.Children.Add(controls);
        compare.Children.Add(compareEmpty);
        compare.Children.Add(browser);
        versions.Children.Add(findEmpty);
        versions.Children.Add(searchTools);
        versions.Children.Add(ArchiveNote("Search every date in the selected folder. Each distinct version appears at its most recent date."));

        var keep = new NumberBox { Header = "Recent per folder", Value = 10, Minimum = 1, Maximum = 100000, Width = 160 };
        var days = new NumberBox { Header = "Also protect days", Value = 30, Minimum = 0, Maximum = 36500, Width = 160 };
        var policy = new StackPanel { Spacing = 8, Children = {
            Heading("Retention and cleanup"), Detail("Pinned dates and the latest snapshot of each folder are always protected."),
            ArchiveNote("Both protections apply. Set days to zero to use only the count. Manual cleanup affects only saved Rewind history.")
        }};
        var settings = new StackPanel { Spacing = 10, Children = {
            RustyUi.Toolbar(keep, days), ActionButton("Measure & review", async () =>
            {
                if (!double.IsInteger(keep.Value) || !double.IsInteger(days.Value)) throw new InvalidOperationException("Use whole numbers.");
                int recent = (int)keep.Value, protectedDays = (int)days.Value;
                estimates.Children.Clear();
                var data = await Archive("Checking saved objects", new { op = "plan", keep = recent, days = protectedDays });
                if (recent != keep.Value || protectedDays != days.Value) return;
                var expired = data.GetProperty("expired").EnumerateArray().Select(e =>
                    $"{When(e.GetProperty("id"))}  ·  {e.GetProperty("label")}  ·  {e.GetProperty("files")} files\n{e.GetProperty("folder")}").ToArray();
                string totals = $"{expired.Length:N0} eligible dates  ·  {Size(data.GetProperty("reclaim"))} reclaimable";
                estimates.Children.Add(RustyUi.Tiles(new FrameworkElement[] {
                    RustyUi.Metric("Stored on disk", Size(data.GetProperty("disk")), "Content and manifests"),
                    RustyUi.Metric("Across snapshots", Size(data.GetProperty("logical")), "Before sharing content"),
                    RustyUi.Metric("Reclaimable", Size(data.GetProperty("reclaim")), $"{expired.Length:N0} eligible dates")
                }, 190, 3));
                estimates.Children.Add(Detail($"History folder: {data.GetProperty("history")}"));
                double disk = data.GetProperty("disk").GetDouble();
                if (disk > 0)
                {
                    double retained = Math.Clamp(100 * (1 - data.GetProperty("reclaim").GetDouble() / disk), 0, 100);
                    var meter = new ProgressBar { Value = retained };
                    AutomationProperties.SetName(meter, "Storage retained after cleanup");
                    estimates.Children.Add(meter);
                    estimates.Children.Add(ArchiveNote($"{retained:N1}% of stored content and manifests would remain."));
                }
                if (expired.Length == 0 && data.GetProperty("reclaim").GetUInt64() == 0)
                {
                    estimates.Children.Add(RustyUi.Empty("\uE73E", "Nothing to clean up",
                        "All dates are protected and there is no unused content to reclaim."));
                    return;
                }
                if (expired.Length > 0)
                {
                    estimates.Children.Add(Heading("Dates eligible for permanent removal"));
                    var list = new ListView { ItemsSource = expired, MaxHeight = 250, ItemContainerStyle = StyleFor("ResultItem") };
                    var detail = Detail("Select a date to view its full source path.");
                    AutomationProperties.SetName(list, "All dates to permanently remove");
                    list.SelectionChanged += (_, _) => detail.Text = list.SelectedItem as string ?? "";
                    estimates.Children.Add(list);
                    estimates.Children.Add(detail);
                }
                else estimates.Children.Add(Detail("Only unreferenced data is eligible. No saved dates will be removed."));
                const string acknowledgement = "I reviewed the dates and unused data to permanently remove.";
                var ack = new CheckBox { Content = new TextBlock { Text = acknowledgement, TextWrapping = TextWrapping.Wrap } };
                AutomationProperties.SetName(ack, acknowledgement);
                estimates.Children.Add(ack);
                estimates.Children.Add(ActionButton("Review cleanup…", async () =>
                {
                    RequireNoSelection();
                    if (ack.IsChecked != true || recent != keep.Value || protectedDays != days.Value)
                        throw new InvalidOperationException("Review the current affected dates and confirm the checkbox.");
                    if (!await ConfirmAsync("Permanently remove history?", $"{totals}\n\nRemove these snapshots and unreferenced content, including interrupted captures? This cannot be undone. Source files are untouched.", "Remove history")) return;
                    estimates.Children.Clear();
                    try
                    {
                        var result = await Archive("Revalidating and cleaning history", new { op = "prune", ticket = data.GetProperty("ticket").GetUInt64(), confirmed = true });
                        Notify($"Removed {result.GetProperty("removed")} dates and reclaimed unused content.", InfoBarSeverity.Success);
                    }
                    finally { await Reload(); }
                }));
            }, true)
        }};
        storage.Children.Add(Card(RustyUi.Pair(policy, settings, 735)));
        storage.Children.Add(estimates);
        keep.ValueChanged += (_, _) => estimates.Children.Clear();
        days.ValueChanged += (_, _) => estimates.Children.Clear();
        var minutes = Caption("Every (min)");
        minutes.Margin = new Thickness(0, 8, 0, 0);
        var schedule = Card(new StackPanel { Spacing = 8, Children = {
            Heading("Scheduled snapshots"),
            RustyUi.Toolbar(minutes, interval, arm), scheduleInfo,
            ArchiveNote("Runs for all tracked folders, even while minimized. Pause to add or remove folders."),
            new ScrollViewer { Content = scheduleResult, MaxHeight = 120 }
        }});
        var folderPage = new StackPanel { Spacing = 12, Children = {
            RustyUi.Pair(Card(history), schedule, 785, 1.08), folders
        }};
        filter.KeyDown += async (_, e) =>
        {
            if (e.Key != VirtualKey.Enter) return;
            e.Handled = true;
            await GuardAsync(() => ShowRows(0));
        };
        versionQuery.KeyDown += async (_, e) =>
        {
            if (e.Key != VirtualKey.Enter) return;
            e.Handled = true;
            await GuardAsync(() => ListHistory(true));
        };
        AddAccelerator(VirtualKey.O, VirtualKeyModifiers.Control, async () => await GuardAsync(AddFolder));
        AddAccelerator(VirtualKey.S, VirtualKeyModifiers.Control, async () => await GuardAsync(async () =>
        {
            var target = hostIndex is 1 or 2 or 3 ? source.SelectedItem as string :
                activeFolder ?? (trackedPaths.Length == 1 ? trackedPaths[0] : null);
            if (target == null || !snapshotActions.TryGetValue(target, out var capture))
            {
                GoTo(0);
                Notify("Select a tracked folder by focusing its snapshot note.");
                return;
            }
            await capture();
        }));
        AddAccelerator(VirtualKey.F, VirtualKeyModifiers.Control, () =>
        {
            if (hostIndex is not (1 or 2 or 3) || (hostIndex == 2 && (searchResults || token == 0))) GoTo(1);
            var current = hostIndex switch { 2 => filter, 3 => versionQuery, _ => timelineFilter };
            current.Focus(FocusState.Keyboard);
            current.SelectAll();
        });
        AddAccelerator(VirtualKey.Escape, VirtualKeyModifiers.None, async () =>
        {
            if (archiveBusy) await GuardAsync(async () => await CallAsync(new { op = "cancel" }));
            else if (hostIndex == 1) timelineFilter.Text = "";
            else if (hostIndex == 3 && filter.FocusState == FocusState.Unfocused) versionQuery.Text = "";
            else if (token != 0 && hostIndex == (searchResults ? 3 : 2))
            {
                filter.Text = "";
                status.SelectedIndex = 0;
                await GuardAsync(() => ShowRows(0));
            }
        });
        for (int i = 0; i < 5; i++)
        {
            int index = i;
            AddAccelerator(VirtualKey.Number1 + i, VirtualKeyModifiers.Menu, () => GoTo(index));
        }
        AddPage("Folders", "\uE8B7", ArchivePage(folderPage), () => folders.Children.Count == 0 ? Reload() : Task.CompletedTask,
            RustyUi.Toolbar(ActionButton("Refresh", () => Reload()), ActionButton("Add folders", AddFolder, true)));
        AddPage("Timeline", "\uE81C", ArchivePage(timeline), commands:
            ActionButton("Find versions", () => { GoTo(3); return Task.CompletedTask; }));
        AddPage("Compare", "\uE8A9", ArchivePage(compare, compareFooter));
        AddPage("Find versions", "\uE721", ArchivePage(versions, searchFooter));
        AddPage("Storage", "\uEDA2", ArchivePage(storage));
        AddPage("Recovery", "\uE8FB", ArchivePage(recovery), () => ReviewRecovery(0));
    }

    private static void ShowPreview(StackPanel panel, JsonElement preview)
    {
        panel.Children.Add(Detail($"Verified SHA-256: {preview.GetProperty("hash")}"));
        var image = preview.GetProperty("image");
        if (image.ValueKind == JsonValueKind.Object)
        {
            var bitmap = new WriteableBitmap(image.GetProperty("width").GetInt32(), image.GetProperty("height").GetInt32());
            using (var stream = bitmap.PixelBuffer.AsStream()) stream.Write(image.GetProperty("pixels").GetBytesFromBase64());
            bitmap.Invalidate();
            var picture = new Image { Source = bitmap, MaxHeight = 250 };
            AutomationProperties.SetName(picture, "Verified saved image");
            panel.Children.Add(picture);
            return;
        }
        if (preview.GetProperty("truncated").GetBoolean()) panel.Children.Add(Caption("Partial preview. Recovery includes the entire file."));
        string saved = preview.GetProperty("text").GetString()!;
        var content = Detail(saved.Length == 0 ? "(Empty file)" : saved);
        content.FontFamily = new Microsoft.UI.Xaml.Media.FontFamily("Consolas");
        if (preview.GetProperty("diff").GetString() is string diff)
        {
            var toggle = new ToggleSwitch { Header = "Line comparison", IsOn = true };
            content.Text = diff;
            toggle.Toggled += (_, _) => content.Text = toggle.IsOn ? diff : saved;
            panel.Children.Add(toggle);
        }
        panel.Children.Add(new ScrollViewer { Content = content, MaxHeight = 300 });
    }
}
