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

    private static StackPanel Strip(params UIElement[] children)
    {
        var panel = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        foreach (var item in children) panel.Children.Add(item);
        return panel;
    }

    private Grid ArchivePage(StackPanel body)
    {
        var message = Caption("");
        message.VerticalAlignment = VerticalAlignment.Center;
        var bar = Row(new ProgressRing { Width = 24, Height = 24, IsActive = true }, message,
            ActionButton("Cancel task", async () => await CallAsync(new { op = "cancel" })));
        bar.Visibility = Visibility.Collapsed;
        progressBars.Add((bar, message));
        var scroll = new ScrollViewer { Content = body, Padding = new(0, 0, 10, 0) };
        var grid = new Grid { RowSpacing = 10 };
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        grid.RowDefinitions.Add(new RowDefinition());
        Grid.SetRow(scroll, 1);
        grid.Children.Add(bar);
        grid.Children.Add(scroll);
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
        var interval = new NumberBox { Header = "Minutes", Minimum = 5, Maximum = 10080, Value = 60, Width = 130 };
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
        var folders = new StackPanel { Spacing = 10 };
        var timeline = new StackPanel { Spacing = 10 };
        var snapshots = new StackPanel { Spacing = 8 };
        var compare = new StackPanel { Spacing = 10 };
        var versions = new StackPanel { Spacing = 10 };
        var browser = new StackPanel { Spacing = 8, Visibility = Visibility.Collapsed };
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
        var timelineFilter = new TextBox { PlaceholderText = "Filter by note or date", MaxLength = 256 };
        var versionQuery = new TextBox { PlaceholderText = "Part of a saved path, or blank for all versions", MaxLength = 512 };
        var filter = new TextBox { PlaceholderText = "Part of a saved path", MaxLength = 512 };
        AutomationProperties.SetName(timelineFilter, "Filter timeline by date or note");
        AutomationProperties.SetName(versionQuery, "Find saved versions by path");
        AutomationProperties.SetName(filter, "Saved path filter");
        var status = new ComboBox { MinWidth = 120, PlaceholderText = "All" };
        AutomationProperties.SetName(status, "Change type");
        var context = Detail("");
        var controls = new StackPanel { Visibility = Visibility.Collapsed, Spacing = 8, Children = { compareSource, date, other } };
        var compareEmpty = Detail("Take a snapshot in Folders before comparing dates.");
        var findEmpty = Detail("Take a snapshot in Folders before looking for older versions.");
        var selectionCount = Caption("Nothing selected");
        var selectionBar = Strip();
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
                snapshots.Children.Add(Detail("Take a snapshot in Folders to start a timeline."));
                return;
            }
            snapshots.Children.Add(Caption($"{matches.Length:N0} of {choices.Length:N0} dates  ·  Newest first"));
            if (matches.Length == 0) snapshots.Children.Add(Detail("No dates match. Clear the timeline filter to see every snapshot."));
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
                }, true);
                var title = DateName(snapshot);
                AutomationProperties.SetName(open, $"Compare {title}");
                snapshots.Children.Add(Card(new StackPanel { Spacing = 7, Children = {
                    Detail(title),
                    Caption($"{snapshot.GetProperty("files")} files  ·  {Size(snapshot.GetProperty("bytes"))}  ·  {Size(snapshot.GetProperty("added"))} new"),
                    Strip(open, ActionButton(snapshot.GetProperty("pinned").GetBoolean() ? "Unpin" : "Pin", () => Pin(snapshot)),
                        ActionButton("Verify", () => Verify(snapshot)))
                }}));
            }
            var pages = Strip();
            if (page > 0) pages.Children.Add(ActionButton("Previous", () => { Timeline(page - 1); return Task.CompletedTask; }));
            if ((page + 1) * 32 < matches.Length)
                pages.Children.Add(ActionButton("Next", () => { Timeline(page + 1); return Task.CompletedTask; }));
            snapshots.Children.Add(pages);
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
            controls.Visibility = ShowIf(dates.Length > 0);
            findSource.IsEnabled = versionQuery.IsEnabled = dates.Length > 0;
            compareEmpty.Visibility = findEmpty.Visibility = ShowIf(dates.Length == 0);
            if (focus != null) timelineFilter.Text = "";
            Timeline(0);
            estimates.Children.Clear();
            ResetResults();
            folders.Children.Clear();
            snapshotActions.Clear();
            folders.Children.Add(Card(new StackPanel
            {
                Spacing = 6, Children = {
                    Heading($"{dates.Length:N0} local snapshots"),
                    Detail("Tracking remembers a folder. Each snapshot stores unencrypted copies in the separate Rewind.WinUI profile. Scheduling is optional."),
                    Caption("Use fully local folders. Links and online-only files stop capture.")
                }
            }));
            foreach (var path in data.GetProperty("roots").EnumerateArray())
            {
                string folder = path.GetString()!;
                bool tracked = data.GetProperty("tracked").EnumerateArray().Any(t => t.GetString() == folder);
                var saved = dates.Where(d => d.GetProperty("folder").GetString() == folder).ToArray();
                var panel = new StackPanel { Spacing = 8, Children = { Detail(folder) } };
                var buttons = Strip();
                if (saved.Length > 0)
                {
                    panel.Children.Add(Caption($"{saved.Length} snapshots  ·  Latest {DateName(saved[0])}  ·  {Size(saved[0].GetProperty("bytes"))}"));
                    buttons.Children.Add(ActionButton("Timeline", () =>
                    {
                        RequireNoSelection();
                        source.SelectedItem = folder;
                        date.SelectedIndex = 0;
                        timelineFilter.Text = "";
                        GoTo(1);
                        return Task.CompletedTask;
                    }));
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
                        if (!await ConfirmAsync("Save an unencrypted copy?", $"{folder}\n\nAll regular files will be read and saved in this PC’s preview history. Close editors before starting.", "Save snapshot")) return;
                        string savedNote = note.Text.Trim();
                        var result = await Archive("Saving and verifying", new { op = "capture", folder, note = savedNote });
                        if (note.Text.Trim() == savedNote) drafts.Remove(folder);
                        await Reload(folder);
                        if (hostIndex == 0) GoTo(1);
                        Notify($"Saved and verified {result.GetProperty("files")} files.", InfoBarSeverity.Success);
                    };
                    panel.Children.Add(Row(new FontIcon { Glyph = "\uE8B7" }, note, ActionButton("Take snapshot", snapshotActions[folder], true)));
                    buttons.Children.Add(ActionButton("Stop tracking", async () =>
                    {
                        RequireNoSelection();
                        if (timer.IsRunning) throw new InvalidOperationException("Pause the schedule before changing tracked folders.");
                        if (!await ConfirmAsync("Stop tracking?", $"{folder}\n\nCurrent files and saved snapshots will be kept. Any draft note for this folder will be discarded.", "Stop tracking")) return;
                        await Archive("Updating folders", new { op = "forget", folder });
                        drafts.Remove(folder);
                        await Reload();
                    }));
                }
                else panel.Children.Add(Caption("Past history only  ·  Not tracked"));
                panel.Children.Add(buttons);
                folders.Children.Add(Card(panel));
            }
            if (folders.Children.Count == 1) folders.Children.Add(Heading("Add a local folder to begin."));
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
                recovery.Children.Add(Card(new StackPanel { Spacing = 8, Children = {
                    Heading("Last verified recovery"),
                    Detail(path),
                    ActionButton("Show folder", async () =>
                    {
                        var checkedFolder = await CallAsync(new { op = "reveal" });
                        if (path != checkedFolder.GetProperty("path").GetString() || !await Launcher.LaunchFolderPathAsync(path))
                            throw new InvalidOperationException("The recovery folder is no longer available.");
                    })
                }}));
            if (selected.Count == 0)
            {
                recovery.Children.Add(Detail("Select entries in Compare or Find versions. Folders include all saved children, even those hidden by a filter."));
                return;
            }
            var indices = selected.ToArray();
            ulong current = token;
            var data = await CallAsync(new { op = "selection", token = current, indices, page });
            if (current != token || !selected.SetEquals(indices)) return;
            page = data.GetProperty("page").GetInt32();
            string label = $"{indices.Length:N0} entries from {When(data.GetProperty("id"))}";
            recovery.Children.Add(Heading(label));
            recovery.Children.Add(Detail("Folders include every saved child. A new recovery folder will be created separately from all sources. Contents are verified before and after writing."));
            recovery.Children.Add(Strip(ActionButton("Recover to…", async () =>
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
            recovery.Children.Add(Caption($"Selected paths  ·  Page {page + 1}"));
            foreach (var entry in data.GetProperty("names").EnumerateArray())
                recovery.Children.Add(Card(Detail(entry.GetString()!)));
            var pages = Strip();
            if (page > 0) pages.Children.Add(ActionButton("Previous", () => ReviewRecovery(page - 1)));
            if (data.GetProperty("more").GetBoolean()) pages.Children.Add(ActionButton("Next", () => ReviewRecovery(page + 1)));
            recovery.Children.Add(pages);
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
            if (data.GetProperty("truncated").GetBoolean()) rows.Children.Add(Label("Search limit reached. Narrow the path and search again."));
            rows.Children.Add(Caption(count > 0 ? $"{count:N0} results  ·  Page {page + 1} of {(count + 39) / 40}" : "No matching versions."));
            foreach (var item in data.GetProperty("entries").EnumerateArray())
            {
                var panel = new StackPanel { Spacing = 8 };
                string name = item.GetProperty("name").GetString()!;
                string stamp = When(item.GetProperty("id"));
                bool dir = item.GetProperty("dir").GetBoolean();
                int index = item.GetProperty("index").GetInt32();
                ulong snapshotToken = token;
                var actions = Strip();
                var preview = new StackPanel { Spacing = 6 };
                if (!dir)
                    actions.Children.Add(ActionButton("Preview", async () =>
                    {
                        if (preview.Children.Count != 0) { preview.Children.Clear(); return; }
                        var result = await Archive("Verifying file", new { op = "preview", token = snapshotToken, index });
                        ShowPreview(preview, result);
                    }));
                var mark = new CheckBox { Content = "Select", IsChecked = selected.Contains(index) };
                AutomationProperties.SetName(mark, $"Select {name} from {stamp}");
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
                actions.Children.Add(mark);
                panel.Children.Add(Row(new FontIcon { Glyph = dir ? "\uE8B7" : "\uE8A5" }, Detail(name), actions));
                var metadata = Caption($"{item.GetProperty("change")}  ·  {stamp}  ·  {(dir ? "Folder" : Size(item.GetProperty("bytes")))}");
                if (!dir) ToolTipService.SetToolTip(metadata, $"Modified: {When(item.GetProperty("modified"))}\nSHA-256: {item.GetProperty("hash")}");
                panel.Children.Add(metadata);
                panel.Children.Add(preview);
                rows.Children.Add(Card(panel));
            }
            var pages = Strip();
            if (page > 0) pages.Children.Add(ActionButton("Previous", () => ShowRows(page - 1)));
            if (data.GetProperty("more").GetBoolean()) pages.Children.Add(ActionButton("Next", () => ShowRows(page + 1)));
            rows.Children.Add(pages);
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

        controls.Children.Add(Strip(ActionButton("Compare", () => ListHistory(false), true), pin,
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
        selectionBar.Children.Add(selectShown);
        selectionBar.Children.Add(ActionButton("Clear selection", () => { if (!archiveBusy) ClearSelection(); return Task.CompletedTask; }));
        selectionBar.Children.Add(ActionButton("Review recovery", () => { GoTo(5); return Task.CompletedTask; }, true));
        selectionBar.Visibility = Visibility.Collapsed;
        browser.Children.Add(selectionBar);
        browser.Children.Add(selectionCount);
        browser.Children.Add(context);
        browser.Children.Add(rows);
        timeline.Children.Add(source);
        timeline.Children.Add(timelineFilter);
        timeline.Children.Add(snapshots);
        compare.Children.Add(controls);
        compare.Children.Add(compareEmpty);
        compare.Children.Add(browser);
        versions.Children.Add(findSource);
        versions.Children.Add(findEmpty);
        versions.Children.Add(Row(new FontIcon { Glyph = "\uE721" }, versionQuery,
            ActionButton("Find versions", () => ListHistory(true), true)));
        versions.Children.Add(Detail("Look through every date in this folder. Each distinct version is shown at its most recent date."));

        var keep = new NumberBox { Header = "Recent per folder", Value = 10, Minimum = 1, Maximum = 100000, Width = 160 };
        var days = new NumberBox { Header = "Also protect days", Value = 30, Minimum = 0, Maximum = 36500, Width = 160 };
        storage.Children.Add(Card(new StackPanel { Spacing = 10, Children = {
            Heading("Retention and cleanup"),
            Detail("Pinned dates and the latest date of each folder are always protected. Set days to zero for a count-only estimate. Cleanup is manual and affects only this preview’s stored history."),
            Strip(keep, days),
            ActionButton("Measure & review", async () =>
            {
                if (!double.IsInteger(keep.Value) || !double.IsInteger(days.Value)) throw new InvalidOperationException("Use whole numbers.");
                int recent = (int)keep.Value, protectedDays = (int)days.Value;
                estimates.Children.Clear();
                var data = await Archive("Checking saved objects", new { op = "plan", keep = recent, days = protectedDays });
                if (recent != keep.Value || protectedDays != days.Value) return;
                var expired = data.GetProperty("expired").EnumerateArray().Select(e =>
                    $"{When(e.GetProperty("id"))}  ·  {e.GetProperty("label")}  ·  {e.GetProperty("files")} files\n{e.GetProperty("folder")}").ToArray();
                string totals = $"{expired.Length:N0} eligible dates  ·  {Size(data.GetProperty("reclaim"))} reclaimable";
                estimates.Children.Add(Detail($"Preview store: {data.GetProperty("history")}"));
                estimates.Children.Add(Heading($"{Size(data.GetProperty("disk"))} stored  ·  {Size(data.GetProperty("logical"))} across snapshots"));
                double disk = data.GetProperty("disk").GetDouble();
                if (disk > 0)
                {
                    double retained = Math.Clamp(100 * (1 - data.GetProperty("reclaim").GetDouble() / disk), 0, 100);
                    var meter = new ProgressBar { Value = retained };
                    AutomationProperties.SetName(meter, "Storage retained after cleanup");
                    estimates.Children.Add(meter);
                    estimates.Children.Add(Caption($"{retained:N1}% of stored content and manifests would remain."));
                }
                estimates.Children.Add(Label(totals));
                if (expired.Length == 0 && data.GetProperty("reclaim").GetUInt64() == 0) return;
                if (expired.Length > 0)
                {
                    var list = new ListView { ItemsSource = expired, MaxHeight = 250 };
                    var detail = Detail("Select a date to view its full source path.");
                    AutomationProperties.SetName(list, "All dates to permanently remove");
                    list.SelectionChanged += (_, _) => detail.Text = list.SelectedItem as string ?? "";
                    estimates.Children.Add(list);
                    estimates.Children.Add(detail);
                }
                var ack = new CheckBox { Content = "I reviewed the dates and unused data to permanently remove." };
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
        }}));
        storage.Children.Add(estimates);
        keep.ValueChanged += (_, _) => estimates.Children.Clear();
        days.ValueChanged += (_, _) => estimates.Children.Clear();
        var folderPage = new StackPanel { Spacing = 10, Children = {
            Card(new StackPanel { Spacing = 8, Children = {
                Heading("Scheduled snapshots"), Detail("All tracked folders, including while minimized. Pause before adding or removing folders."),
                Strip(interval, arm), scheduleInfo, scheduleResult
            }}), folders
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
            Strip(ActionButton("Refresh", () => Reload()), ActionButton("Add folders", AddFolder, true)));
        AddPage("Timeline", "\uE81C", ArchivePage(timeline), commands:
            ActionButton("Find versions", () => { GoTo(3); return Task.CompletedTask; }));
        AddPage("Compare", "\uE8A9", ArchivePage(compare));
        AddPage("Find versions", "\uE721", ArchivePage(versions));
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
