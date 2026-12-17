using System;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Windows.Forms;

internal static class Launcher
{
    private const string AppName = "free-worker";
    private const string SettingsTitle = "free-worker 起動設定";

    [STAThread]
    private static int Main(string[] args)
    {
        string root = AppDomain.CurrentDomain.BaseDirectory;
        string app = Path.Combine(root, "app");
        string option = Path.Combine(app, "terminal.txt");

        try
        {
            if (args.Length == 1 && args[0] == "--settings")
            {
                ShowSettings(option);
                return 0;
            }

            if (args.Length != 0)
                throw new ArgumentException("起動オプションを確認してください。");

            string executable = Path.Combine(app, "free-worker-desktop.exe");
            string data = Path.Combine(root, "business-data");
            string database = Path.Combine(data, "free-worker.sqlite");

            if (!File.Exists(Path.Combine(root, "cutover-ready")) || !File.Exists(executable))
                throw new InvalidOperationException("Windows 版の起動準備を確認できません。");

            CheckDatabase(database);

            var start = new ProcessStartInfo(executable)
            {
                UseShellExecute = false,
                CreateNoWindow = !ShowConsole(option),
                WorkingDirectory = app
            };
            start.EnvironmentVariables["FREE_WORKER_DATA_DIR"] = data;
            using (Process.Start(start)) { }
            return 0;
        }
        catch (Exception error)
        {
            MessageBox.Show(error.Message, AppName, MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
    }

    private static void CheckDatabase(string path)
    {
        if (!File.Exists(path))
            throw new FileNotFoundException("業務データベースが見つかりません。");

        using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read,
            FileShare.ReadWrite | FileShare.Delete))
        using (var reader = new BinaryReader(stream))
        {
            if (stream.Length < 4096 || Encoding.ASCII.GetString(reader.ReadBytes(16)) != "SQLite format 3\0")
                throw new InvalidDataException("業務データベースの形式を確認できません。");
        }
    }

    private static bool ShowConsole(string path)
    {
        if (!File.Exists(path))
            return false;

        using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read,
            FileShare.ReadWrite | FileShare.Delete))
        using (var reader = new StreamReader(stream, Encoding.UTF8, true))
            return reader.ReadToEnd().Trim() == "1";
    }

    private static void ShowSettings(string path)
    {
        string current = ShowConsole(path) ? "表示" : "非表示";
        DialogResult choice = MessageBox.Show(
            "現在は" + current + "です。\n\n起動時にターミナルを表示しますか？\n「はい」で表示、「いいえ」で非表示になります。",
            SettingsTitle, MessageBoxButtons.YesNoCancel, MessageBoxIcon.Question,
            MessageBoxDefaultButton.Button3);

        if (choice == DialogResult.Yes || choice == DialogResult.No)
            SaveSetting(path, choice == DialogResult.Yes ? (byte)'1' : (byte)'0');
    }

    private static void SaveSetting(string path, byte value)
    {
        string temporary = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
        var stream = new FileStream(temporary, FileMode.CreateNew, FileAccess.Write, FileShare.None);
        try
        {
            using (stream)
            {
                stream.WriteByte(value);
                stream.Flush(true);
            }

            if (File.Exists(path))
                File.Replace(temporary, path, null);
            else
                File.Move(temporary, path);
        }
        finally
        {
            File.Delete(temporary);
        }
    }
}
