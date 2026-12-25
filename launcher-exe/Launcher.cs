// Caipirinha Launcher: abre o launcher.ps1 sem janela de console.
// Procura o launcher.ps1 ao lado do exe e, se nao achar, dentro da pasta
// Caipirinha ao lado dele (ou em qualquer subpasta direta), para o exe
// poder ficar sozinho uma pasta acima de todo o resto.
using System;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Windows.Forms;

[assembly: AssemblyTitle("Caipirinha Launcher")]
[assembly: AssemblyProduct("Caipirinha Launcher")]
[assembly: AssemblyDescription("Caipirinha Launcher")]
[assembly: AssemblyVersion("2.0.0.0")]
[assembly: AssemblyFileVersion("2.0.0.0")]

static class Program
{
    const string Title = "Caipirinha Launcher";
    const string Script = "launcher.ps1";

    [STAThread]
    static int Main()
    {
        string baseDir = AppDomain.CurrentDomain.BaseDirectory.TrimEnd('\\');
        string script = FindScript(baseDir);
        if (script == null)
        {
            MessageBox.Show(
                "Arquivo " + Script + " nao encontrado em:\n" + baseDir +
                "\n\nnem na pasta Caipirinha ao lado deste Launcher.exe." +
                "\n\nExtraia o zip completo de novo, mantendo a pasta Caipirinha junto do Launcher.exe.",
                Title, MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
        try
        {
            var psi = new ProcessStartInfo("powershell.exe",
                "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -STA -File \"" + script + "\"");
            psi.WorkingDirectory = Path.GetDirectoryName(script);
            psi.UseShellExecute = false;
            psi.CreateNoWindow = true;
            Process.Start(psi);
            return 0;
        }
        catch (Exception e)
        {
            MessageBox.Show("Erro ao iniciar o Caipirinha Launcher:\n" + e.Message, Title,
                MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
    }

    static string FindScript(string baseDir)
    {
        foreach (string dir in new[] { baseDir, Path.Combine(baseDir, "Caipirinha") })
        {
            string p = Path.Combine(dir, Script);
            if (File.Exists(p)) return p;
        }
        try
        {
            foreach (string dir in Directory.GetDirectories(baseDir))
            {
                string p = Path.Combine(dir, Script);
                if (File.Exists(p)) return p;
            }
        }
        catch (Exception) { }
        return null;
    }
}
