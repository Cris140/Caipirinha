param(
    [switch]$DirectPlay
)

# ==============================================================================
# CONFIGURACAO DO TITULO E ICONE PADRAO DO JOGO (edite aqui!)
# ==============================================================================
$DEFAULT_GAME_TITLE = "Caipirinha"            # <-- Altere aqui o nome padrao do jogo!
$CUSTOM_ICON_FILE   = "icon.png"     # <-- Coloque icon.png (ou icon.ico) na pasta do Launcher!
# Discord: o ID de um aplicativo seu, criado em https://discord.com/developers/applications
# (o NOME do aplicativo e o que aparece como "Jogando ..."; o icone dele aparece no card).
# Escreva so o numero no arquivo discord-id.txt, ao lado deste. Sem ele, nada aparece no Discord.
$DISCORD_APP_ID     = ""
if (-not $DISCORD_APP_ID -and (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'discord-id.txt'))) {
    $DISCORD_APP_ID = ([string](Get-Content -LiteralPath (Join-Path $PSScriptRoot 'discord-id.txt') -TotalCount 1)).Trim()
}
$DISCORD_IMAGE      = ""             # opcional: nome de uma imagem em "Rich Presence > Art Assets"
# Musica de fundo do launcher: assets\music.mp3 (sem o arquivo, nao toca nada).
$MUSIC_VOLUME       = 0.12           # 0.0 (mudo) a 1.0 (volume cheio)
$LAUNCHER_VERSION   = "v2.3.3"
$GITHUB_REPO        = "Cris140/Caipirinha"
# Pagina de apoio ao autor (ultima etapa do assistente)
$SUPPORT_URL        = "https://streamvip.com/cris140"
# ==============================================================================

Add-Type -AssemblyName PresentationFramework
Add-Type -AssemblyName PresentationCore
Add-Type -AssemblyName WindowsBase
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$ErrorActionPreference = 'Stop'

$LauncherRoot  = $PSScriptRoot
$CaipiRoot      = Join-Path $LauncherRoot 'Caipi'
$BinDir        = Join-Path $CaipiRoot 'bin'
$CaipiExeNvidia = Join-Path $BinDir 'caipi.exe'
$CaipiExeAmd    = Join-Path $BinDir 'caipi-amd.exe'
$CaipiExe       = $CaipiExeNvidia
$DefaultCache  = Join-Path $CaipiRoot 'cache'
$DataDir       = Join-Path $CaipiRoot 'data'
$LogsDir       = Join-Path $CaipiRoot 'logs'
$ConfigFile    = Join-Path $LauncherRoot 'launcher-config.json'
$PgoBuilder    = Join-Path $LauncherRoot 'pgo-builder.ps1'
$DirectPlayCmd = Join-Path $LauncherRoot 'Jogar-Direto.cmd'
$HeroBannerImg = Join-Path $LauncherRoot 'assets\banner.png'
$ControlsIniFile = Join-Path $CaipiRoot 'controls.ini'
$BindingsIniFile = Join-Path $BinDir 'bindings.ini'
$NativePack      = Join-Path $BinDir 'native\render.pack'
$NativePrepLog   = Join-Path $LogsDir 'native-prep.log'

New-Item -ItemType Directory -Force -Path $DataDir, $LogsDir | Out-Null

# ------------------------------------------------------------------------------
# Barra de tarefas: sem uma identidade propria, a janela aparece com o icone do
# PowerShell (o programa que roda este arquivo) e agrupada com ele.
# ------------------------------------------------------------------------------
$APP_USER_MODEL_ID = 'Caipirinha.Launcher'

function Initialize-TaskbarIdentity {
    try {
        if (-not ('CaipiTaskbar' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class CaipiTaskbar {
    [StructLayout(LayoutKind.Sequential, Pack = 4)] struct Key { public Guid Set; public uint Id; }
    [StructLayout(LayoutKind.Sequential)] struct Value { public ushort Type; public ushort R1, R2, R3; public IntPtr Text; public IntPtr Rest; }
    [ComImport, Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IStore {
        [PreserveSig] int GetCount(out uint count);
        [PreserveSig] int GetAt(uint index, out Key key);
        [PreserveSig] int GetValue(ref Key key, out Value value);
        [PreserveSig] int SetValue(ref Key key, ref Value value);
        [PreserveSig] int Commit();
    }
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern int SetCurrentProcessExplicitAppUserModelID(string id);
    [DllImport("shell32.dll")] static extern int SHGetPropertyStoreForWindow(IntPtr window, ref Guid iid, out IStore store);
    static readonly Guid AppModel = new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3");

    public static int SetProcess(string id) { return SetCurrentProcessExplicitAppUserModelID(id); }

    static int Put(IStore store, uint id, string text) {
        var key = new Key { Set = AppModel, Id = id };
        var value = new Value { Type = 31, Text = Marshal.StringToCoTaskMemUni(text) };
        try { return store.SetValue(ref key, ref value); } finally { Marshal.FreeCoTaskMem(value.Text); }
    }

    // Identidade da janela e o que "Fixar na barra de tarefas" guarda: comando, nome e icone (o ID vai por ultimo).
    public static int SetWindow(IntPtr window, string id, string command, string name, string icon) {
        var iid = new Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99");
        IStore store;
        int hr = SHGetPropertyStoreForWindow(window, ref iid, out store);
        if (hr < 0) return hr;
        try {
            if ((hr = Put(store, 2, command)) < 0) return hr;
            if ((hr = Put(store, 4, name)) < 0) return hr;
            if ((hr = Put(store, 3, icon)) < 0) return hr;
            if ((hr = Put(store, 5, id)) < 0) return hr;
            return store.Commit();
        } finally { Marshal.ReleaseComObject(store); }
    }
}
'@
        }
        [void][CaipiTaskbar]::SetProcess($APP_USER_MODEL_ID)
    } catch {}
}

# O Launcher.exe fica ao lado deste arquivo ou uma pasta acima (como no zip).
function Get-LauncherExe {
    foreach ($dir in @($LauncherRoot, (Split-Path $LauncherRoot -Parent))) {
        if (-not $dir) { continue }
        $exe = Join-Path $dir 'Launcher.exe'
        if (Test-Path -LiteralPath $exe) { return $exe }
    }
    return ''
}

function Set-WindowTaskbarIdentity($win) {
    try {
        $exe = Get-LauncherExe
        if (-not $exe -or -not ('CaipiTaskbar' -as [type])) { return }
        $handle = (New-Object System.Windows.Interop.WindowInteropHelper($win)).Handle
        [void][CaipiTaskbar]::SetWindow($handle, $APP_USER_MODEL_ID, "`"$exe`"", 'Caipirinha Launcher', "$exe,0")
    } catch {}
}

Initialize-TaskbarIdentity

# Abrir o jogo reescreve o play.log: o da sessao anterior vai antes para logs\anteriores
# (ficam os 20 mais novos). Qualquer falha aqui e ignorada, para nunca impedir o jogo de abrir.
function Save-PreviousPlayLog([string]$logFile) {
    try {
        $f = Get-Item -LiteralPath $logFile -ErrorAction Stop
        if ($f.Length -eq 0) { return }
        $dir = Join-Path $f.DirectoryName 'anteriores'
        New-Item -ItemType Directory -Force -Path $dir -ErrorAction Stop | Out-Null
        Copy-Item -LiteralPath $logFile -Destination (Join-Path $dir ('play-{0:yyyy-MM-dd_HH-mm-ss}.log' -f $f.LastWriteTime)) -Force -ErrorAction Stop
        Get-ChildItem -LiteralPath $dir -Filter 'play-????-??-??_??-??-??.log' -File -ErrorAction Stop |
            Sort-Object Name -Descending | Select-Object -Skip 20 |
            Remove-Item -Force -Confirm:$false -ErrorAction SilentlyContinue
    } catch {}
}

# ------------------------------------------------------------------------------
# Deteccao de Hardware (GPU, VRAM real >4GB, CPU, RAM, Preset DLSS, SSD/NVMe)
# ------------------------------------------------------------------------------
function Get-GpuInfo {
    $gpus = @()
    try {
        $regPaths = Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*' -ErrorAction SilentlyContinue
        if (-not $regPaths) {
            $regPaths = Get-ChildItem 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*' -ErrorAction SilentlyContinue
        }
        foreach ($rp in $regPaths) {
            $props = Get-ItemProperty $rp.PSPath -ErrorAction SilentlyContinue
            if ($props -and $props.DriverDesc) {
                $vramBytes = 0L
                if ($props.'HardwareInformation.qwMemorySize') {
                    $vramBytes = [int64]$props.'HardwareInformation.qwMemorySize'
                } elseif ($props.'HardwareInformation.MemorySize') {
                    $raw = $props.'HardwareInformation.MemorySize'
                    if ($raw -is [byte[]] -and $raw.Length -ge 4) {
                        $vramBytes = [int64][BitConverter]::ToUInt32($raw, 0)
                    } else {
                        $vramBytes = [int64]$raw
                    }
                }
                $gpus += [PSCustomObject]@{
                    Name          = [string]$props.DriverDesc
                    VramGB        = [math]::Round($vramBytes / 1GB, 1)
                    DriverVersion = [string]$props.DriverVersion
                }
            }
        }
    } catch {}

    if ($gpus.Count -eq 0) {
        try {
            $cim = Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue
            foreach ($c in $cim) {
                $gpus += [PSCustomObject]@{
                    Name          = [string]$c.Name
                    VramGB        = [math]::Round(([double]$c.AdapterRAM) / 1GB, 1)
                    DriverVersion = [string]$c.DriverVersion
                }
            }
        } catch {}
    }

    $best = $gpus | Where-Object { $_.Name -match 'NVIDIA|RTX|GTX|Radeon RX|Arc' } | Sort-Object VramGB -Descending | Select-Object -First 1
    if (-not $best) { $best = $gpus | Sort-Object VramGB -Descending | Select-Object -First 1 }
    if (-not $best) {
        $best = [PSCustomObject]@{ Name = 'GPU nao detectada'; VramGB = 0.0; DriverVersion = '' }
    }

    $isNvidia = ($best.Name -match 'NVIDIA|GeForce|RTX|GTX|Quadro')
    $isAmd    = (-not $isNvidia -and ($best.Name -match 'AMD|Radeon'))
    $isIntel  = (-not $isNvidia -and -not $isAmd -and ($best.Name -match 'Intel.*Arc|Arc\s*\(?TM\)?'))
    $vendor   = if ($isNvidia) { 'nvidia' } elseif ($isAmd) { 'amd' } elseif ($isIntel) { 'intel' } else { 'other' }

    $series = 'other'
    if ($isNvidia) {
        if ($best.Name -match 'RTX\s*50\d\d') { $series = 'rtx50' }
        elseif ($best.Name -match 'RTX\s*40\d\d|RTX\s*\d{4}\s*Ada') { $series = 'rtx40' }
        elseif ($best.Name -match 'RTX\s*30\d\d|RTX\s*A\d{4}') { $series = 'rtx30' }
        elseif ($best.Name -match 'RTX\s*20\d\d|Quadro\s*RTX') { $series = 'rtx20' }
        elseif ($best.Name -match 'GTX\s*16\d\d') { $series = 'gtx16' }
        elseif ($best.Name -match 'GTX\s*10\d\d') { $series = 'gtx10' }
    } elseif ($isAmd) {
        if ($best.Name -match 'RX\s*9\d{3}') { $series = 'rx9000' }
        elseif ($best.Name -match 'RX\s*7\d{3}') { $series = 'rx7000' }
        elseif ($best.Name -match 'RX\s*6\d{3}') { $series = 'rx6000' }
        elseif ($best.Name -match 'RX\s*5\d{3}') { $series = 'rx5000' }
    } elseif ($isIntel) {
        if ($best.Name -match '\bB\d{3}\b') { $series = 'arc-b' }
        else { $series = 'arc-a' }
    }

    $hasHwRt = ($series -in @('rtx50', 'rtx40', 'rtx30', 'rtx20', 'rx9000', 'rx7000', 'rx6000', 'arc-b', 'arc-a')) -or ($isNvidia -and $best.Name -match 'RTX')

    $autoPreset = 'NONE'
    $autoReason = if ($isAmd) {
        'GPU AMD Radeon: esta versao tem foco em NVIDIA RTX; aqui o jogo abre no modo traduzido, com FSR.'
    } elseif ($isIntel) {
        'GPU Intel Arc detectada: usando XeSS como upscaler padrão.'
    } else {
        'GPU nao-NVIDIA: recomenda-se usar FSR 3.1 no jogo.'
    }
    if ($isNvidia) {
        if ($series -in @('rtx40', 'rtx50')) {
            $autoPreset = 'K'
            $autoReason = 'RTX 40/50 detectada: Preset K (Transformer v1) oferece excelente nitidez e otimo desempenho.'
        } elseif ($series -in @('rtx20', 'rtx30')) {
            $autoPreset = 'E'
            $autoReason = 'RTX 20/30 detectada: Preset E (CNN) e bem mais leve que o padrao Transformer (M/K) nesta geracao.'
        } elseif ($best.Name -match 'RTX') {
            $autoPreset = 'E'
            $autoReason = 'NVIDIA RTX detectada: Preset E selecionado por seguranca e leveza.'
        } else {
            $autoPreset = 'NONE'
            $autoReason = 'NVIDIA sem Tensor Cores (GTX): usando FSR em vez de DLSS.'
        }
    }

    $nvHeapMb = if ($best.VramGB -ge 20.0) { 3072 } elseif ($best.VramGB -gt 0 -and $best.VramGB -le 8.5) { 1024 } else { 2048 }

    return [PSCustomObject]@{
        Name          = $best.Name
        VramGB        = $best.VramGB
        DriverVersion = $best.DriverVersion
        Vendor        = $vendor
        Series        = $series
        IsNvidia      = $isNvidia
        IsAmd         = $isAmd
        IsIntel       = $isIntel
        IsRtx         = ($isNvidia -and $best.Name -match 'RTX')
        HasHwRt       = $hasHwRt
        LowVram       = ($best.VramGB -gt 0 -and $best.VramGB -le 8.5)
        VeryLowVram   = ($best.VramGB -gt 0 -and $best.VramGB -le 6.5)
        HighVram      = ($best.VramGB -ge 11.5)
        AutoPreset    = $autoPreset
        AutoReason    = $autoReason
        NvHeapMb      = $nvHeapMb
    }
}

# Tamanho do monitor principal em pixels de verdade (sem a escala do Windows).
function Get-ScreenSize {
    $w = 0; $h = 0
    try {
        foreach ($c in @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue)) {
            if ([int]$c.CurrentVerticalResolution -gt $h) { $w = [int]$c.CurrentHorizontalResolution; $h = [int]$c.CurrentVerticalResolution }
        }
    } catch {}
    if ($h -le 0) {
        try { $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds; $w = $b.Width; $h = $b.Height } catch {}
    }
    return [PSCustomObject]@{ Width = $w; Height = $h }
}

function Get-CpuInfo {
    $name = ''
    $cores = 0
    $threads = 0
    try {
        $procs = @(Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue)
        foreach ($p in $procs) {
            if (-not $name -and $p.Name) { $name = ([string]$p.Name).Trim() }
            $cores += [int]$p.NumberOfCores
            $threads += [int]$p.NumberOfLogicalProcessors
        }
    } catch {}
    if ($threads -le 0) { $threads = [Environment]::ProcessorCount }
    if ($cores -le 0) { $cores = [math]::Max(1, [int][math]::Floor($threads / 2)) }
    if (-not $name) { $name = "CPU $($cores)C/$($threads)T" }
    $isIntel  = ($name -match 'Intel')
    $isAmd    = ($name -match 'AMD|Ryzen')
    $isX3D    = ($name -match 'X3D')
    $isHybrid = ($isIntel -and (($threads -gt $cores -and $threads -lt (2 * $cores)) -or ($name -match 'Core\(TM\)\s*Ultra')))
    $pThreads = if ($isHybrid) { [math]::Max(2, 2 * ($threads - $cores)) } else { $threads }
    return [PSCustomObject]@{
        Name     = $name
        Cores    = $cores
        Threads  = $threads
        IsIntel  = $isIntel
        IsAmd    = $isAmd
        IsX3D    = $isX3D
        IsHybrid = $isHybrid
        PThreads = $pThreads
    }
}

function Get-RamInfo {
    $ramGB = 0
    $commitGB = 0
    try {
        $cs = Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($cs -and $cs.TotalPhysicalMemory -gt 0) {
            $ramGB = [int][math]::Round(([double]$cs.TotalPhysicalMemory) / 1GB)
        }
    } catch {}
    if ($ramGB -le 0) {
        try {
            $mems = @(Get-CimInstance Win32_PhysicalMemory -ErrorAction SilentlyContinue)
            $sum = 0L
            foreach ($m in $mems) { $sum += [int64]$m.Capacity }
            if ($sum -gt 0) { $ramGB = [int][math]::Round(([double]$sum) / 1GB) }
        } catch {}
    }
    try {
        $os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($os -and $os.TotalVirtualMemorySize -gt 0) {
            $commitGB = [int][math]::Round(([double]$os.TotalVirtualMemorySize) / 1048576.0)
        }
    } catch {}
    return [PSCustomObject]@{ TotalGB = $ramGB; CommitGB = $commitGB }
}

function Get-OsEnvInfo {
    $build = 0
    $devMode = $false
    try {
        $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue
        if ($cv -and $cv.CurrentBuild) { $build = [int]$cv.CurrentBuild }
    } catch {}
    try {
        $am = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock' -ErrorAction SilentlyContinue
        if ($am -and [int]$am.AllowDevelopmentWithoutDevLicense -eq 1) { $devMode = $true }
    } catch {}
    return [PSCustomObject]@{
        Build        = $build
        HasGpuUpload = ($build -ge 26100)
        DevMode      = $devMode
    }
}

# Resolucao de saida para quem ainda nao escolheu uma no F10: a do monitor, ate onde a placa vai bem.
# (Sem isto o jogo sai em 4K no modo Series X, mesmo num monitor 1080p.)
function Get-AutoResolution($gpu, $screen) {
    $sizes = @('3840x2160', '2560x1440', '1920x1080', '1664x936', '1280x720')
    $most = if ($gpu.VramGB -gt 0 -and $gpu.VramGB -le 8.5) { 1080 }
            elseif ($gpu.VramGB -ge 15 -and $gpu.Name -match 'RTX\s*(4080|4090|5080|5090)') { 2160 }
            else { 1440 }
    $height = if ($screen -and $screen.Height -gt 0) { [int]$screen.Height } else { 1080 }
    # (1080, 1050, 1200...: vale a maior que cabe na altura da tela, com uma folga pequena.)
    $limit = [math]::Min($most, [int]($height * 1.03))
    foreach ($s in $sizes) { if ([int]($s.Split('x')[1]) -le $limit) { return $s } }
    return '1280x720'
}

# ------------------------------------------------------------------------------
# Renderizador: nativo (escrito para o Direct3D 12 do PC; e o padrao) ou traduzido
# (os comandos do console traduzidos um a um: mais pesado para a CPU, aceita mais placas).
# ------------------------------------------------------------------------------
# So o nativo tem o que falta aqui dito em texto; '' = pode usar.
function Get-NativeObstacle($cfg, $gpu) {
    if (-not (Test-Path -LiteralPath $NativePack)) { return 'falta o arquivo Caipi\bin\native\render.pack (extraia o zip completo de novo)' }
    $isGtx16 = ($gpu.Series -eq 'gtx16')
    if (-not ($gpu.IsRtx -or $isGtx16)) { return 'ele precisa de uma NVIDIA RTX (20, 30, 40 ou 50) ou GTX 16 (1650/1660)' }
    $minVram = if ($isGtx16) { 3.5 } else { 4.5 }
    if ($gpu.VramGB -gt 0 -and $gpu.VramGB -le $minVram) { return "a placa tem so $($gpu.VramGB) GB de VRAM" }
    # O proprio jogo avisou, nesta versao e com este driver, que a placa nao serve (Update-NativeRefusal).
    $no = [string]$cfg.NativeRefused
    $prefix = "$LAUNCHER_VERSION|$($gpu.DriverVersion)|"
    if ($no -and $no.StartsWith($prefix)) { return $no.Substring($prefix.Length) }
    return ''
}

function Test-UseNative($cfg, $gpu) {
    if ($cfg.Renderer -eq 'translated') { return $false }
    # O Modo Batata desliga o Ray Tracing, e isso so existe no modo traduzido.
    if ($cfg.ConsoleModel -eq 'potato') { return $false }
    return ((Get-NativeObstacle $cfg $gpu) -eq '')
}

# Detalhe das texturas conforme a VRAM. No nativo, uma placa de 8 GB fica com ele completo: la quem
# segura a memoria e o alvo de cenario do proprio jogo, que tira detalhe so do que esta longe ou importa
# menos; 1 nivel abaixo tirava de tudo, ate da rua embaixo do carro.
function Get-TextureDetailForVram($gpu, [bool]$Native) {
    if ($gpu.VramGB -le 0 -or $gpu.VramGB -gt 8.5) { return 'full' }
    if ($gpu.VramGB -le 6.5) { return '2 levels down' }
    if ($Native) { return 'full' }
    return '1 level down'
}

# Threads do modo nativo conforme a CPU. Com 16 threads e o que ganhou nas medidas (Ryzen 7 5700X);
# para CPUs menores e a mesma conta, deixando threads livres para o jogo.
#   Record: threads de gravacao do jogo; Relay: threads que entregam os comandos ao driver;
#   Ranks: quem passa na frente de quem (so com mais de 12 threads).
function Get-NativeThreads($cpu) {
    $t = [int]$cpu.Threads
    $relay = if ($t -ge 16) { '6/2500/1250' } elseif ($t -ge 12) { '4/2500/1250' } elseif ($t -ge 8) { '2/2500/1250' } else { '0' }
    return [PSCustomObject]@{
        Record = if ($t -ge 16) { 8 } elseif ($t -ge 12) { 7 } else { 5 }
        Relay  = $relay
        Ranks  = if ($t -gt 12) { '3' } else { '0' }
    }
}

function Get-NativeCacheDir($cfg) {
    return (Join-Path (Resolve-EffectiveCacheDir $cfg) 'native')
}

# As pipelines do modo nativo estao prontas? O jogo deixa um ready-*.bin quando nao falta nenhuma; a
# chave guarda o driver e o pacote de shaders de quando o launcher preparou (outro driver = de novo).
function Get-NativeReadyFile($cfg) {
    $dir = Join-Path (Get-NativeCacheDir $cfg) 'pipelines\pc'
    return (Get-ChildItem -LiteralPath $dir -Filter 'ready-*.bin' -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1)
}

function Test-NativeReadyFile($cfg) { return [bool](Get-NativeReadyFile $cfg) }

function Get-NativeReadyKey($cfg, $gpu) {
    $len = 0L
    try { $len = (Get-Item -LiteralPath $NativePack -ErrorAction Stop).Length } catch {}
    $f = Get-NativeReadyFile $cfg
    $at = if ($f) { $f.LastWriteTimeUtc.Ticks } else { 0 }
    return "$($gpu.DriverVersion)|$len|$($CaipiExe.ToLowerInvariant())|$at"
}

function Test-NativeReady($cfg, $gpu) {
    if (-not (Test-NativeReadyFile $cfg)) { return $false }
    $key = Get-NativeReadyKey $cfg $gpu
    $known = [string]$cfg.NativeReadyKey
    if ($known -eq $key) { return $true }
    # Escrito de novo depois da ultima vez que o launcher olhou: foi o jogo, ao abrir, que
    # preparou tudo para o driver de agora.
    if (-not $known -or $known.Split('|')[-1] -ne $key.Split('|')[-1]) {
        $cfg.NativeReadyKey = $key
        Save-Config $cfg
        return $true
    }
    return $false
}

# O jogo escreve no log quando o modo nativo nao serve nesta placa (e abre no traduzido sozinho).
# Lembrar disso poupa a tentativa nas proximas vezes; com outro driver ele tenta de novo.
function Update-NativeRefusal($cfg, $gpu, [string]$Log) {
    try {
        if (-not (Test-Path -LiteralPath $Log)) { return $false }
        # (Cada log conta uma vez: um antigo nao pode recusar um driver que veio depois dele.)
        $at = [string](Get-Item -LiteralPath $Log).LastWriteTimeUtc.Ticks
        if ([string]$cfg.NativeRefusedLog -eq $at) { return $false }
        $m = Select-String -LiteralPath $Log -Pattern '^native\s+not possible here: (.+)$' -Encoding UTF8 | Select-Object -First 1
        if (-not $m) { return $false }
        $new = "$LAUNCHER_VERSION|$($gpu.DriverVersion)|$($m.Matches[0].Groups[1].Value.Trim())"
        $cfg.NativeRefused = $new
        $cfg.NativeRefusedLog = $at
        Save-Config $cfg
        return $true
    } catch { return $false }
}

function Get-AutoHardwareProfile($gpu, $cpu, $ram, $osEnv = $null, $diskInfo = $null, $screen = $null, [bool]$Native = $false) {
    $cores    = [int]$cpu.Cores
    $threads  = [int]$cpu.Threads
    $vram     = [double]$gpu.VramGB
    $ramGB    = [int]$ram.TotalGB
    $commitGB = if ($ram.PSObject.Properties['CommitGB']) { [int]$ram.CommitGB } else { 0 }

    $envSet      = [ordered]@{}
    $envRemove   = New-Object 'System.Collections.Generic.List[string]'
    $iniRequired = [ordered]@{}
    $iniDefaults = [ordered]@{}
    $notes       = New-Object 'System.Collections.Generic.List[string]'
    $warnings    = New-Object 'System.Collections.Generic.List[string]'

    # 1. Modo do console: Series X apenas com >= 12 GB VRAM, >= 6C/12T e suporte a RT por hardware
    $consoleArg = if ($vram -ge 11.5 -and $cores -ge 6 -and $threads -ge 12 -and $gpu.HasHwRt) { 'series-x' } else { 'series-s' }
    $consoleLabel = if ($consoleArg -eq 'series-x') { 'Series X' } else { 'Series S' }

    # 2. CPU: tradutores, workers do DirectStorage, prioridades, hibridos e densidade em CPUs fracas
    # (4 e o que ficou depois das medidas num 8C/16T; 6 so onde sobram nucleos.)
    $dstorageWorkers = if ($threads -le 6 -or ($ramGB -gt 0 -and $ramGB -lt 14)) {
        '3'
    } elseif ($cores -gt 8 -and $threads -ge 20 -and ($ramGB -eq 0 -or $ramGB -ge 22)) {
        '6'
    } else {
        '4'
    }
    # Modo traduzido: threads de gravacao do jogo (5 = as do proprio jogo).
    $envSet['CAIPI_SUBRENDER_WORKERS'] = if ($threads -ge 12) { '6' } else { '5' }
    $envSet['CAIPI_DSTORAGE_WORKERS']  = $dstorageWorkers
    $envSet['CAIPI_OPT_FENCE_WAIT']    = '1'
    $envSet['CAIPI_AUDIO_ABOVE_NORMAL']= '1'
    $envSet['CAIPI_DSTORAGE_PRIORITY'] = 'normal'
    $envSet['CAIPI_DSTORAGE_WAKE_ONE'] = '1'
    $envSet['CAIPI_JOB_FUTEX']         = '1'
    $envSet['CAIPI_JOIN_WAKE']         = '1'
    $envSet['CAIPI_SUBRENDER_LPT']     = 'top4'

    if ($cpu.IsHybrid -and $cpu.PThreads -lt 8) {
        $envSet['CAIPI_CORES'] = 'free'
        $notes.Add("CPU híbrida com poucos P-cores ($($cpu.PThreads)T P): CAIPI_CORES=free para usar todos os núcleos")
    }

    $deferThreads = '7'
    $densityLabel = ''
    if ($cores -le 4 -and $threads -le 6) {
        $deferThreads = '3'
        $envRemove.Add('CAIPI_OPT_RECORD_PRIORITY')
        $envRemove.Add('CAIPI_OPT_RECORD_PRIORITY_OLD')
        $iniRequired['crowd_density']   = '40%'
        $iniRequired['traffic_density'] = '40%'
        $iniRequired['draw_scale']      = '60%'
        $densityLabel = 'densidade 40%'
        $notes.Add("CPU $($cores)C/$($threads)T (entrada): $deferThreads tradutores, $dstorageWorkers workers, multidão/trânsito 40% e distância 60%")
        $warnings.Add("CPU com $threads threads está abaixo do console (8C/16T): densidade e distância foram reduzidas para manter o jogo jogável.")
    } elseif ($cores -le 4 -or $threads -le 8) {
        $deferThreads = '4'
        $envRemove.Add('CAIPI_OPT_RECORD_PRIORITY')
        $envRemove.Add('CAIPI_OPT_RECORD_PRIORITY_OLD')
        if ($cores -le 4) {
            $iniRequired['crowd_density']   = '50%'
            $iniRequired['traffic_density'] = '50%'
            $iniRequired['draw_scale']      = '75%'
            $densityLabel = 'densidade 50%'
            $notes.Add("CPU $($cores)C/$($threads)T: $deferThreads tradutores, $dstorageWorkers workers, multidão/trânsito 50% e distância 75%")
        } else {
            $iniRequired['crowd_density']   = '65%'
            $iniRequired['traffic_density'] = '65%'
            $iniRequired['draw_scale']      = '85%'
            $densityLabel = 'densidade 65%'
            $notes.Add("CPU $($cores)C/$($threads)T: $deferThreads tradutores, $dstorageWorkers workers, multidão/trânsito 65% e distância 85%")
        }
    } elseif ($cores -le 6) {
        $deferThreads = '5'
        $envSet['CAIPI_OPT_RECORD_PRIORITY']     = '1'
        $envSet['CAIPI_OPT_RECORD_PRIORITY_OLD'] = '1'
        $iniRequired['crowd_density']   = '85%'
        $iniRequired['traffic_density'] = '85%'
        $iniRequired['draw_scale']      = '90%'
        $densityLabel = 'densidade 85%'
        $notes.Add("CPU $($cores)C/$($threads)T: $deferThreads tradutores, $dstorageWorkers workers, ajuste leve de densidade (85%) e distância (90%)")
    } elseif ($cores -le 8) {
        # 23/12: 5 ganha de 7 no 5700X (19,99 contra 20,84 ms por quadro girando a câmera na cidade; 4 trava). Era 7.
        $deferThreads = '5'
        $envSet['CAIPI_OPT_RECORD_PRIORITY']     = '1'
        $envSet['CAIPI_OPT_RECORD_PRIORITY_OLD'] = '1'
        $x3dTag = if ($cpu.IsX3D) { ' (3D V-Cache)' } else { '' }
        $notes.Add("CPU $($cores)C/$($threads)T${x3dTag}: $deferThreads tradutores (sweet spot), $dstorageWorkers workers, densidade 100%")
    } else {
        $deferThreads = '8'
        $envSet['CAIPI_OPT_RECORD_PRIORITY']     = '1'
        $envSet['CAIPI_OPT_RECORD_PRIORITY_OLD'] = '1'
        $x3dTag = if ($cpu.IsX3D) { ' (3D V-Cache)' } else { '' }
        $notes.Add("CPU $($cores)C/$($threads)T${x3dTag}: $deferThreads tradutores (máximo), $dstorageWorkers workers, densidade 100%")
    }
    $envSet['CAIPI_DEFER_THREADS'] = $deferThreads
    if ($Native) {
        $nt = Get-NativeThreads $cpu
        $handOn = $nt.Relay.Split('/')[0]
        $notes.Add("Modo nativo: $($nt.Record) threads de gravação, $handOn de repasse ao driver" + $(if ($nt.Ranks -ne '0') { ', prioridades por quadro' } else { '' }))
    }

    # 3. GPU VRAM + Arquitetura + Suporte a RT + Upscaler
    $upscalerDefault = if ($gpu.IsRtx) { 'dlss' } elseif ($gpu.IsIntel) { 'xess' } else { 'fsr' }
    $iniDefaults['upscaler'] = $upscalerDefault
    $autoResolution = Get-AutoResolution $gpu $screen
    $iniDefaults['resolution'] = $autoResolution

    $rtVramLabel = ''
    $texLabel = 'texturas no máximo'
    if (-not $gpu.HasHwRt) {
        $iniRequired['disable_ray_tracing'] = 'on'
        foreach ($k in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_RT_PARALLEL', 'CAIPI_RT_UPDATE_EVERY', 'CAIPI_RT_REUSE', 'CAIPI_RT_DEFER_RECORD', 'CAIPI_RT_DEFER_COPY')) {
            $envRemove.Add($k)
        }
        $warnings.Add("GPU sem Ray Tracing por hardware ($($gpu.Name)): Ray Tracing desativado automaticamente.")
    }

    if ($vram -gt 0 -and $vram -le 4.5) {
        foreach ($k in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_PIECES_WHOLE', 'CAIPI_PIECES_GPU_UPLOAD', 'CAIPI_TEX_GPU_UPLOAD', 'CAIPI_BUFOBJ_MAPPED', 'CAIPI_FED_MAPPED', 'CAIPI_CARD_COPIES_MB', 'CAIPI_KEPT_MIPS_MB', 'CAIPI_DETILE_GPU')) {
            $envRemove.Add($k)
        }
        $iniRequired['texture_detail']      = '2 levels down'
        $iniRequired['disable_ray_tracing'] = 'on'
        $iniDefaults['resolution']          = '1280x720'
        $iniDefaults['upscaler_mode']       = 'performance'
        $rtVramLabel = 'sem RT'
        $texLabel = 'texturas 2 níveis abaixo'
        $notes.Add("GPU $vram GB: RT desligado, texturas 2 níveis abaixo, 720p + $($upscalerDefault.ToUpper()) Desempenho")
        $warnings.Add("VRAM de $vram GB é muito baixa para este jogo: considere usar o Modo Batata se houver engasgos.")
    } elseif ($vram -gt 0 -and $vram -le 6.5) {
        foreach ($k in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_PIECES_WHOLE', 'CAIPI_PIECES_GPU_UPLOAD', 'CAIPI_TEX_GPU_UPLOAD', 'CAIPI_BUFOBJ_MAPPED', 'CAIPI_CARD_COPIES_MB', 'CAIPI_KEPT_MIPS_MB', 'CAIPI_DETILE_GPU')) {
            $envRemove.Add($k)
        }
        $iniRequired['texture_detail'] = '2 levels down'
        $iniDefaults['upscaler_mode']  = 'performance'
        if ($gpu.HasHwRt) { $envSet['CAIPI_RT_UPDATE_EVERY'] = '2' }
        $rtVramLabel = if ($gpu.HasHwRt) { 'sem RT na VRAM' } else { 'sem RT' }
        $texLabel = 'texturas 2 níveis abaixo'
        $notes.Add("GPU $vram GB: $rtVramLabel, texturas 2 níveis abaixo, $($upscalerDefault.ToUpper()) Desempenho")
    } elseif ($vram -gt 0 -and $vram -le 8.5) {
        foreach ($k in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_PIECES_WHOLE', 'CAIPI_TEX_GPU_UPLOAD', 'CAIPI_BUFOBJ_MAPPED', 'CAIPI_CARD_COPIES_MB', 'CAIPI_KEPT_MIPS_MB', 'CAIPI_DETILE_GPU')) {
            $envRemove.Add($k)
        }
        if (-not $gpu.IsAmd) { $envSet['CAIPI_PIECES_GPU_UPLOAD'] = '1' }
        if ($gpu.HasHwRt) { $envSet['CAIPI_RT_UPDATE_EVERY'] = '2' }
        $iniRequired['texture_detail'] = Get-TextureDetailForVram $gpu $Native
        $iniDefaults['upscaler_mode']  = 'balanced'
        $rtVramLabel = if ($gpu.HasHwRt) { 'sem RT na VRAM' } else { 'sem RT' }
        $texLabel = if ($Native) { 'texturas no máximo' } else { 'texturas 1 nível abaixo' }
        $notes.Add("GPU $vram GB: $rtVramLabel, $texLabel, $($upscalerDefault.ToUpper()) Equilibrado")
    } elseif ($vram -gt 0 -and $vram -lt 11.5) {
        foreach ($k in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_PIECES_WHOLE', 'CAIPI_KEPT_MIPS_MB')) {
            $envRemove.Add($k)
        }
        $envSet['CAIPI_BUFOBJ_MAPPED']     = '1'
        if (-not $gpu.IsAmd) { $envSet['CAIPI_PIECES_GPU_UPLOAD'] = '1' }
        $envSet['CAIPI_CARD_COPIES_MB']    = '1536'
        $iniDefaults['upscaler_mode']     = 'balanced'
        $rtVramLabel = 'sem RT na VRAM'
        $texLabel = 'texturas no máximo'
        $notes.Add("GPU $vram GB: sem RT na VRAM, texturas no máximo, buffers 1.5 GB")
    } elseif ($vram -ge 11.5 -and $vram -lt 13.5) {
        $envRemove.Add('CAIPI_PIECES_WHOLE')
        if ($gpu.HasHwRt) {
            $envSet['CAIPI_RT_WHOLE']           = '1'
            $envSet['CAIPI_PIECES_ON_GRAPHICS'] = '0'
        }
        $envSet['CAIPI_BUFOBJ_MAPPED']      = '1'
        if (-not $gpu.IsAmd) {
            $envSet['CAIPI_PIECES_GPU_UPLOAD'] = '1'
            $envSet['CAIPI_TEX_GPU_UPLOAD']    = '1'
        }
        $envSet['CAIPI_CARD_COPIES_MB']     = '2048'
        $envSet['CAIPI_KEPT_MIPS_MB']       = '1024'
        $iniDefaults['upscaler_mode']      = 'quality'
        $rtVramLabel = if ($gpu.HasHwRt) { 'RT na VRAM' } else { 'sem RT' }
        $texLabel = 'texturas no máximo'
        $notes.Add("GPU $vram GB: $rtVramLabel, texturas no máximo, mips 1 GB / cópias 2 GB")
    } elseif ($vram -ge 13.5 -and $vram -lt 20.0) {
        if ($gpu.HasHwRt) {
            $envSet['CAIPI_RT_WHOLE']           = '1'
            $envSet['CAIPI_PIECES_ON_GRAPHICS'] = '0'
        }
        $envSet['CAIPI_PIECES_WHOLE']       = '1'
        $envSet['CAIPI_BUFOBJ_MAPPED']      = '1'
        if (-not $gpu.IsAmd) {
            $envSet['CAIPI_PIECES_GPU_UPLOAD'] = '1'
            $envSet['CAIPI_TEX_GPU_UPLOAD']    = '1'
        }
        $envSet['CAIPI_CARD_COPIES_MB']     = '3072'
        $envSet['CAIPI_KEPT_MIPS_MB']       = '2048'
        $iniDefaults['upscaler_mode']      = 'quality'
        $rtVramLabel = if ($gpu.HasHwRt) { 'RT + geometria na VRAM' } else { 'geometria na VRAM' }
        $texLabel = 'texturas no máximo'
        $notes.Add("GPU $vram GB: $rtVramLabel, texturas no máximo, mips 2 GB / cópias 3 GB")
    } elseif ($vram -ge 20.0) {
        if ($gpu.HasHwRt) {
            $envSet['CAIPI_RT_WHOLE']           = '1'
            $envSet['CAIPI_PIECES_ON_GRAPHICS'] = '0'
        }
        $envSet['CAIPI_PIECES_WHOLE']       = '1'
        $envSet['CAIPI_BUFOBJ_MAPPED']      = '1'
        if (-not $gpu.IsAmd) {
            $envSet['CAIPI_PIECES_GPU_UPLOAD'] = '1'
            $envSet['CAIPI_TEX_GPU_UPLOAD']    = '1'
            $envSet['CAIPI_DETILE_GPU']        = '1'
        }
        $envSet['CAIPI_CARD_COPIES_MB']     = '4096'
        $envSet['CAIPI_KEPT_MIPS_MB']       = '4096'
        $iniDefaults['upscaler_mode']      = 'quality'
        $rtVramLabel = 'RT + geometria na VRAM'
        $texLabel = 'texturas no máximo'
        $notes.Add("GPU $vram GB: RT + geometria + 4 GB mips na VRAM, texturas no máximo")
    } else {
        foreach ($k in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_PIECES_WHOLE', 'CAIPI_KEPT_MIPS_MB', 'CAIPI_CARD_COPIES_MB')) {
            $envRemove.Add($k)
        }
        $rtVramLabel = 'VRAM conservadora'
    }

    # 3b. Regras especificas de GPU AMD (evita chaves NVIDIA-only ou de risco no driver AMD)
    if ($gpu.IsAmd) {
        $envSet['CAIPI_PACK_COPIES'] = 'auto'
        foreach ($k in @('CAIPI_W32_BARRIER_OPT', 'CAIPI_MESH_HOIST', 'CAIPI_FLOAT_LITE', 'CAIPI_SAME_STATE_SKIP', 'CAIPI_DRIVER_BACKGROUND', 'CAIPI_DETILE_GPU', 'CAIPI_PIECES_GPU_UPLOAD', 'CAIPI_TEX_GPU_UPLOAD', 'CAIPI_LATE_MOST', 'CAIPI_CVV')) {
            $envRemove.Add($k)
        }
        $notes.Add("AMD Radeon: modo traduzido, sem as chaves que são só de NVIDIA")
    } elseif ($osEnv) {
        # Desligado o tempo todo ganhou na ultima medida (centro da cidade, 1440p com RR: -1,1 ms por
        # quadro); desligar so em parte do tempo perdia. Sem o Modo de Desenvolvedor o Windows recusa.
        if ($osEnv.DevMode) {
            $envSet['CAIPI_DRIVER_BACKGROUND'] = 'off'
        } else {
            $envRemove.Add('CAIPI_DRIVER_BACKGROUND')
        }
    }

    # 4. RAM e Commit Limit
    if ($ramGB -ge 30) {
        $envSet['CAIPI_UPLOAD_HEAPS_MIN']  = '6'
        $envSet['MIMALLOC_PURGE_DELAY']   = '15000'
    } elseif ($ramGB -ge 22) {
        $envSet['CAIPI_UPLOAD_HEAPS_MIN']  = '4'
        $envSet['MIMALLOC_PURGE_DELAY']   = '10000'
    } elseif ($ramGB -ge 14) {
        $envSet['CAIPI_UPLOAD_HEAPS_MIN']  = '3'
        $envSet['MIMALLOC_PURGE_DELAY']   = '5000'
        # (Com 16 GB a compilacao em segundo plano volta a deixar uma folga de RAM.)
        $envRemove.Add('CAIPI_PRELOAD_MEMORY_RESERVE_MB')
    } elseif ($ramGB -gt 0) {
        foreach ($k in @('CAIPI_UPLOAD_HEAPS_MIN', 'CAIPI_PRELOAD_MEMORY_RESERVE_MB', 'MIMALLOC_RESERVE_OS_MEMORY')) { $envRemove.Add($k) }
        $envSet['CAIPI_KEEP_DRAWN_PIPELINES'] = '0'
        $envSet['CAIPI_DSTORAGE_STAGING_MB']  = '64'
        $envSet['MIMALLOC_PURGE_DELAY']      = '2000'
        $notes.Add("RAM $ramGB GB: economizando RAM (pipelines residentes desligados, staging 64 MB)")
        $warnings.Add("Menos de 16 GB de RAM ($ramGB GB): feche navegador e outros apps ao jogar.")
    }
    if ($commitGB -gt 0 -and $commitGB -lt 40) {
        $warnings.Add("Memória virtual (RAM + paginação) em $commitGB GB (recomendado >= 40 GB para evitar crashes na compilação).")
    }

    # 5. Disco (cache zlib conforme tipo de disco e espaco livre)
    if ($diskInfo -and $diskInfo.Drive -ne '?') {
        $roomGB = [double]$diskInfo.FreeGB + [double]$diskInfo.StoreGB
        if (-not $diskInfo.IsSsd) {
            $envRemove.Add('CAIPI_DSTORAGE_CACHE_ZLIB')
            $warnings.Add("Cache em HD mecânico ($($diskInfo.Drive)): cache zlib desligado; SSD/NVMe é altamente recomendado.")
        } elseif ($roomGB -ge 85) {
            $envSet['CAIPI_DSTORAGE_CACHE_ZLIB'] = '40'
            $notes.Add("Disco $($diskInfo.Drive) ($($diskInfo.Media), $($diskInfo.FreeGB) GB livres): cache zlib 40 GB")
        } elseif ($roomGB -ge 60) {
            $envSet['CAIPI_DSTORAGE_CACHE_ZLIB'] = '20'
            $notes.Add("Disco $($diskInfo.Drive) ($($diskInfo.Media), $($diskInfo.FreeGB) GB livres): cache zlib 20 GB")
        } elseif ($roomGB -ge 35) {
            $envSet['CAIPI_DSTORAGE_CACHE_ZLIB'] = '10'
            $notes.Add("Disco $($diskInfo.Drive) ($($diskInfo.Media), $($diskInfo.FreeGB) GB livres): cache zlib 10 GB")
        } else {
            $envRemove.Add('CAIPI_DSTORAGE_CACHE_ZLIB')
            $notes.Add("Disco $($diskInfo.Drive) com pouco espaço ($($diskInfo.FreeGB) GB livres): cache zlib desligado")
        }
    }

    $parts = if ($Native) { @('renderizador nativo', $consoleLabel, $texLabel) } else { @($consoleLabel, $rtVramLabel, $texLabel) }
    if ($densityLabel) { $parts += $densityLabel }
    $parts += "saída $($iniDefaults['resolution'])"
    $parts += if ($Native) { "$($nt.Record)+$handOn threads" } else { "$deferThreads tradutores" }
    $hwHead = "$($cores)C/$($threads)T"
    if ($vram -gt 0) { $hwHead += " · $vram GB VRAM" }
    if ($ramGB -gt 0) { $hwHead += " · $ramGB GB RAM" }

    $detailLines = New-Object 'System.Collections.Generic.List[string]'
    foreach ($n in $notes) { $detailLines.Add("• $n") }
    foreach ($w in $warnings) { $detailLines.Add("⚠ $w") }

    return [PSCustomObject]@{
        ConsoleArg    = $consoleArg
        ConsoleLabel  = $consoleLabel
        DeferThreads  = $deferThreads
        EnvSet        = $envSet
        EnvRemove     = @($envRemove)
        IniSettings   = $iniRequired
        IniDefaults   = $iniDefaults
        Notes         = @($notes)
        Warnings      = @($warnings)
        SummaryShort  = "Detectado ($hwHead): $($parts -join ', ')."
        SummaryDetail = ($detailLines -join "`n")
    }
}

# ------------------------------------------------------------------------------
# Janela de erro (mostra o erro na tela com botao "Copiar log")
# ------------------------------------------------------------------------------
function Remove-Ansi([string]$Text) {
    if (-not $Text) { return '' }
    return ($Text -replace "\x1b\[[0-9;]*[A-Za-z]", '')
}

function Get-LogTail([string]$Path, [int]$Lines = 150) {
    if (-not $Path -or -not (Test-Path $Path)) { return "(log nao encontrado: $Path)" }
    try {
        $fs = [System.IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite')
        $sr = New-Object System.IO.StreamReader($fs)
        $all = $sr.ReadToEnd()
        $sr.Close()
        $arr = $all -split "`r?`n"
        $start = [math]::Max(0, $arr.Count - $Lines)
        return (Remove-Ansi (($arr[$start..($arr.Count - 1)]) -join "`r`n"))
    } catch {
        return "(nao foi possivel ler $Path : $($_.Exception.Message))"
    }
}

function Write-LauncherErrorLog([string]$Text) {
    try {
        $f = Join-Path $LogsDir 'launcher-errors.log'
        [System.IO.File]::AppendAllText($f, "==== $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') ====`r`n$Text`r`n`r`n")
    } catch {}
}

function Show-ErrorDialog([string]$Title, [string]$Message, [string]$Log = '') {
    $gpuLine = if ($script:gpu) { "GPU: $($script:gpu.Name) ($($script:gpu.VramGB) GB) driver $($script:gpu.DriverVersion)" } else { '' }
    $osLine = "Windows: " + [System.Environment]::OSVersion.VersionString
    $full = "Caipirinha Launcher - $Title`r`n$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')`r`n$gpuLine`r`n$osLine`r`n`r`n$Message"
    if ($Log) { $full += "`r`n`r`n---------------- LOG ----------------`r`n$Log" }
    Write-LauncherErrorLog $full

    try {
        $dlgXaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="Erro - Caipirinha Launcher" Width="760" Height="560" MinWidth="520" MinHeight="380"
        WindowStartupLocation="CenterScreen" Background="#14161A" Foreground="#E6EAF0" FontFamily="Segoe UI" Topmost="True">
    <Grid Margin="16">
        <Grid.RowDefinitions>
            <RowDefinition Height="Auto"/>
            <RowDefinition Height="Auto"/>
            <RowDefinition Height="*"/>
            <RowDefinition Height="Auto"/>
        </Grid.RowDefinitions>
        <TextBlock x:Name="ErrTitle" Grid.Row="0" FontSize="18" FontWeight="Bold" Foreground="#FF6B6B" TextWrapping="Wrap"/>
        <TextBlock x:Name="ErrMsg" Grid.Row="1" FontSize="13" Foreground="#E6EAF0" TextWrapping="Wrap" Margin="0,8,0,10"/>
        <TextBox x:Name="ErrLog" Grid.Row="2" IsReadOnly="True" FontFamily="Consolas" FontSize="11.5" Background="#0E1014" Foreground="#C9D1D9"
                 BorderBrush="#363D4D" TextWrapping="NoWrap" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Auto" Padding="6"/>
        <StackPanel Grid.Row="3" Orientation="Horizontal" HorizontalAlignment="Right" Margin="0,12,0,0">
            <TextBlock x:Name="ErrCopied" Text="" Foreground="#7EE787" VerticalAlignment="Center" Margin="0,0,12,0"/>
            <Button x:Name="ErrCopy" Content="Copiar log" Width="130" Height="34" Margin="0,0,10,0" Background="#22364A" Foreground="#FFFFFF" BorderBrush="#365A7D" FontWeight="SemiBold"/>
            <Button x:Name="ErrOpen" Content="Abrir pasta de logs" Width="150" Height="34" Margin="0,0,10,0" Background="#252A34" Foreground="#E6EAF0" BorderBrush="#3A4252"/>
            <Button x:Name="ErrClose" Content="Fechar" Width="100" Height="34" Background="#252A34" Foreground="#E6EAF0" BorderBrush="#3A4252"/>
        </StackPanel>
    </Grid>
</Window>
'@
        $dlg = [Windows.Markup.XamlReader]::Parse($dlgXaml)
        $dlg.FindName('ErrTitle').Text = $Title
        $dlg.FindName('ErrMsg').Text = $Message
        $dlg.FindName('ErrLog').Text = $full
        $script:ErrDialogText = $full
        $script:ErrDialog = $dlg
        $dlg.FindName('ErrCopy').Add_Click({
            try {
                [System.Windows.Clipboard]::SetText($script:ErrDialogText)
                $script:ErrDialog.FindName('ErrCopied').Text = 'Copiado!'
            } catch {
                $script:ErrDialog.FindName('ErrCopied').Text = 'Falha ao copiar - selecione o texto e use Ctrl+C'
            }
        })
        $dlg.FindName('ErrOpen').Add_Click({ try { Start-Process explorer.exe -ArgumentList "`"$LogsDir`"" } catch {} })
        $dlg.FindName('ErrClose').Add_Click({ $script:ErrDialog.Close() })
        if ($script:window -and $script:window.IsLoaded) { $dlg.Owner = $script:window; $dlg.Topmost = $false }
        $dlg.ShowDialog() | Out-Null
    } catch {
        [System.Windows.MessageBox]::Show("$Title`n`n$Message`n`n(O log completo foi salvo em Caipi\logs\launcher-errors.log)", "Erro", "OK", "Error") | Out-Null
    }
}

function Invoke-Guarded([string]$Context, [scriptblock]$Action) {
    try {
        & $Action
    } catch {
        $e = $_
        $detail = "$($e.Exception.GetType().FullName): $($e.Exception.Message)`r`n`r`n$($e.ScriptStackTrace)`r`n`r`n$($e.InvocationInfo.PositionMessage)"
        Show-ErrorDialog "Erro inesperado ($Context)" $e.Exception.Message $detail
    }
}

function Get-DriveInfo([string]$PathToCheck) {
    $result = [PSCustomObject]@{ Drive = '?'; FreeGB = 0.0; Media = 'Desconhecido'; IsSsd = $true }
    try {
        $root = [System.IO.Path]::GetPathRoot($PathToCheck)
        if (-not $root) { return $result }
        $letter = $root.Substring(0, 1).ToUpper()
        $result.Drive = "${letter}:"
        $di = New-Object System.IO.DriveInfo($letter)
        $result.FreeGB = [math]::Round($di.AvailableFreeSpace / 1GB, 1)

        try {
            $part = Get-Partition -DriveLetter $letter -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($part) {
                $disk = Get-PhysicalDisk -ErrorAction SilentlyContinue | Where-Object { $_.DeviceId -eq [string]$part.DiskNumber } | Select-Object -First 1
                if ($disk) {
                    if ($disk.BusType -eq 'NVMe') {
                        $result.Media = 'NVMe SSD'
                        $result.IsSsd = $true
                    } elseif ($disk.MediaType -eq 'SSD') {
                        $result.Media = 'SSD'
                        $result.IsSsd = $true
                    } elseif ($disk.MediaType -eq 'HDD') {
                        $result.Media = 'HD Mecanico (HDD)'
                        $result.IsSsd = $false
                    }
                }
            }
        } catch {}
    } catch {}
    return $result
}

function Convert-PngToIco([string]$PngPath, [string]$IcoPath) {
    try {
        $src = [System.Drawing.Image]::FromFile($PngPath)
        $size = 256
        $bmp = New-Object System.Drawing.Bitmap($size, $size)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.Clear([System.Drawing.Color]::Transparent)
        $g.DrawImage($src, 0, 0, $size, $size)
        $g.Dispose()
        $src.Dispose()

        $ms = New-Object System.IO.MemoryStream
        $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
        $pngBytes = $ms.ToArray()
        $ms.Dispose()

        $parent = Split-Path $IcoPath -Parent
        if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }

        $fs = [System.IO.File]::Open($IcoPath, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
        $bw = New-Object System.IO.BinaryWriter($fs)
        $bw.Write([uint16]0)
        $bw.Write([uint16]1)
        $bw.Write([uint16]1)
        $bw.Write([byte]0)
        $bw.Write([byte]0)
        $bw.Write([byte]0)
        $bw.Write([byte]0)
        $bw.Write([uint16]1)
        $bw.Write([uint16]32)
        $bw.Write([uint32]$pngBytes.Length)
        $bw.Write([uint32]22)
        $bw.Write($pngBytes)
        $bw.Flush()
        $bw.Close()
        $fs.Close()
        return $IcoPath
    } catch {
        return ''
    }
}

function Resolve-IconForGame([string]$IconPath) {
    if (-not $IconPath -or -not (Test-Path $IconPath)) { return '' }
    $full = [System.IO.Path]::GetFullPath($IconPath)
    if ($full -match '\.ico$') { return $full }
    $cachedIco = Join-Path $LauncherRoot 'assets\icon-auto.ico'
    $needConvert = (-not (Test-Path $cachedIco)) -or ((Get-Item $full).LastWriteTimeUtc -gt (Get-Item $cachedIco).LastWriteTimeUtc)
    if ($needConvert) {
        return (Convert-PngToIco $full $cachedIco)
    }
    return $cachedIco
}

function Get-DefaultIconPath {
    foreach ($rel in @($CUSTOM_ICON_FILE, 'icon.png', 'icon.ico', 'assets\icon.png', 'assets\icon.ico')) {
        if (-not $rel) { continue }
        $candidate = Join-Path $LauncherRoot $rel
        if (Test-Path $candidate) { return $candidate }
    }
    return ''
}

function Load-BitmapSafe([string]$ImagePath) {
    if (-not $ImagePath -or -not (Test-Path $ImagePath)) { return $null }
    try {
        $bmp = New-Object System.Windows.Media.Imaging.BitmapImage
        $bmp.BeginInit()
        $bmp.CacheOption = [System.Windows.Media.Imaging.BitmapCacheOption]::OnLoad
        $bmp.UriSource = New-Object System.Uri([System.IO.Path]::GetFullPath($ImagePath))
        $bmp.EndInit()
        $bmp.Freeze()
        return $bmp
    } catch {
        return $null
    }
}

function Load-Config {
    $default = [ordered]@{
        GameDir             = ''
        CacheDir            = ''
        DStorageDir         = ''
        WindowTitle         = $DEFAULT_GAME_TITLE
        WindowIcon          = (Get-DefaultIconPath)
        HideTerminal        = $true
        DlssPreset          = 'Auto'
        ConsoleModel        = 'auto'
        FrameGen            = 'GameDefault'
        FrameRate           = '60'
        FrameRateApplied    = ''
        TextureDetailApplied = ''
        ResidentPipelines   = $true
        PipelineWaitBudget  = $true
        SkipReflexSleep     = $true
        NvapiCvv            = $true
        NvProfileApplied    = $false
        PotatoActive        = $false
        PotatoBackup        = ''
        PresetApplied       = ''
        PresetBackup        = ''
        ControlsMode        = 'auto'
        ControlsBackend     = 'caipi'
        PromptsStyle        = 'auto'
        DiscordPresence     = $true
        SetupDone           = $false
        MusicMuted          = $false
        UiMode              = 'Simple'
        Renderer            = 'auto'
        NativeReadyKey      = ''
        NativeRefused       = ''
        NativeRefusedLog    = ''
    }
    if (Test-Path $ConfigFile) {
        try {
            $loaded = Get-Content $ConfigFile -Raw -Encoding UTF8 | ConvertFrom-Json
            foreach ($k in @($default.Keys)) {
                if ($null -ne $loaded.$k) { $default[$k] = $loaded.$k }
            }
        } catch {}
    }
    if (-not $default['WindowTitle'] -or $default['WindowTitle'].Trim().Length -eq 0) {
        $default['WindowTitle'] = $DEFAULT_GAME_TITLE
    }
    if (-not $default['WindowIcon'] -or -not (Test-Path $default['WindowIcon'])) {
        $default['WindowIcon'] = (Get-DefaultIconPath)
    }
    return [PSCustomObject]$default
}

function Save-Config($cfg) {
    $cfg | ConvertTo-Json -Depth 4 | Set-Content -Path $ConfigFile -Encoding UTF8
}

function Resolve-EffectiveCacheDir($cfg) {
    if ($cfg.CacheDir -and $cfg.CacheDir.Trim().Length -gt 0) {
        return $cfg.CacheDir.Trim()
    }
    return $DefaultCache
}

function Ensure-CacheJunction([string]$TargetCache) {
    if (-not (Test-Path $TargetCache)) {
        New-Item -ItemType Directory -Force -Path $TargetCache | Out-Null
    }
    $normDefault = [System.IO.Path]::GetFullPath($DefaultCache).TrimEnd('\')
    $normTarget  = [System.IO.Path]::GetFullPath($TargetCache).TrimEnd('\')
    if ($normDefault -ieq $normTarget) { return }

    if (Test-Path $DefaultCache) {
        $item = Get-Item $DefaultCache -Force
        if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            cmd /c "rmdir `"$DefaultCache`"" | Out-Null
        } else {
            $hasFiles = (Get-ChildItem $DefaultCache -Force -ErrorAction SilentlyContinue | Measure-Object).Count -gt 0
            if ($hasFiles) {
                $backup = "${DefaultCache}.backup-" + (Get-Date -Format 'yyyyMMdd-HHmmss')
                Rename-Item -Path $DefaultCache -NewName (Split-Path $backup -Leaf)
            } else {
                Remove-Item $DefaultCache -Force
            }
        }
    }
    cmd /c "mklink /J `"$DefaultCache`" `"$TargetCache`"" | Out-Null
}

# Pasta das texturas do DStorage (~16 GB). Por padrao fica dentro do cache
# (<cache>\dstorage); com outra escolhida, <cache>\dstorage vira uma juncao
# para ela e o caipi grava la sem saber (nos dois exes, sem flag nova).
function Get-DStorageLinkPath($cfg) {
    return (Join-Path (Resolve-EffectiveCacheDir $cfg) 'dstorage')
}

function Resolve-DStorageDir($cfg) {
    if ($cfg.DStorageDir -and $cfg.DStorageDir.Trim().Length -gt 0) { return $cfg.DStorageDir.Trim().TrimEnd('\') }
    return (Get-DStorageLinkPath $cfg)
}

function Test-DirHasItems([string]$Path) {
    return ((Get-ChildItem -LiteralPath $Path -Force -ErrorAction SilentlyContinue | Measure-Object).Count -gt 0)
}

function Test-IsJunction([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    return [bool]($item -and ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint))
}

# Deixa <cache>\dstorage apontando para a pasta escolhida. Retorna '' se deu
# certo, ou o motivo. Sem pasta escolhida nao mexe em nada.
function Ensure-DStorageLink($cfg) {
    $custom = if ($cfg.DStorageDir) { $cfg.DStorageDir.Trim().TrimEnd('\') } else { '' }
    if (-not $custom) { return '' }
    $link = Get-DStorageLinkPath $cfg
    $customFull = [System.IO.Path]::GetFullPath($custom).TrimEnd('\')
    if ($customFull -ieq [System.IO.Path]::GetFullPath($link).TrimEnd('\')) { return '' }
    try {
        New-Item -ItemType Directory -Force -Path $customFull -ErrorAction Stop | Out-Null
    } catch {
        return "A pasta escolhida para as texturas não está acessível:`n$customFull`n`n$($_.Exception.Message)"
    }
    if (Test-Path -LiteralPath $link) {
        if (Test-IsJunction $link) {
            # (Get-RealPath ainda nao existe no modo -DirectPlay)
            $cur = @((Get-Item -LiteralPath $link -Force).Target)[0]
            if ($cur -and ([System.IO.Path]::GetFullPath($cur).TrimEnd('\') -ieq $customFull)) { return '' }
            cmd /c "rmdir `"$link`"" | Out-Null
        } else {
            $hasFiles = (Get-ChildItem -LiteralPath $link -Force -ErrorAction SilentlyContinue | Measure-Object).Count -gt 0
            if ($hasFiles) {
                return "A pasta padrão das texturas ainda tem arquivos:`n$link`n`nPor isso o atalho para $customFull não foi criado. Use 'Trocar pasta' de novo para mover as texturas."
            }
            Remove-Item -LiteralPath $link -Force
        }
    }
    $parent = Split-Path $link -Parent
    if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    cmd /c "mklink /J `"$link`" `"$customFull`"" | Out-Null
    if (-not (Test-IsJunction $link)) { return "Não foi possível criar o atalho:`n$link -> $customFull" }
    return ''
}

function Ensure-DirectPlayCmd {
    $cmdContent = "@echo off`r`nsetlocal`r`npowershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -STA -File `"%~dp0launcher.ps1`" -DirectPlay`r`nendlocal`r`n"
    [System.IO.File]::WriteAllText($DirectPlayCmd, $cmdContent, [System.Text.Encoding]::ASCII)
    return $DirectPlayCmd
}

function New-DesktopShortcut($cfg) {
    $cmdPath = Ensure-DirectPlayCmd
    $title = if ($cfg.WindowTitle -and $cfg.WindowTitle.Trim().Length -gt 0) { $cfg.WindowTitle.Trim() } else { 'Caipirinha' }
    $safeName = ($title -replace '[\\/:*?"<>|]', '_').Trim()
    if (-not $safeName) { $safeName = 'Caipi Game' }
    $desktop = [Environment]::GetFolderPath('Desktop')
    $lnkPath = Join-Path $desktop "$safeName.lnk"

    $wsh = New-Object -ComObject WScript.Shell
    $sc = $wsh.CreateShortcut($lnkPath)
    $sc.TargetPath = $cmdPath
    $sc.WorkingDirectory = $LauncherRoot
    $sc.WindowStyle = 7
    $sc.Description = "Iniciar $title (Caipirinha Launcher)"
    $ico = Resolve-IconForGame $cfg.WindowIcon
    if ($ico -and (Test-Path $ico)) {
        $sc.IconLocation = "$ico,0"
    } elseif (Test-Path $CaipiExe) {
        $sc.IconLocation = "$CaipiExe,0"
    }
    $sc.Save()
    return $lnkPath
}

function Build-LaunchEnv($cfg, $gpu, [string]$CacheDir, $autoProfile = $null) {
    $envMap = @{}
    $envMap['CAIPI_CACHE_DIR']          = $CacheDir
    $envMap['CAIPI_DATA_DIR']           = $DataDir
    $envMap['CAIPI_DLSS_PATH']          = (Join-Path $BinDir 'dlss')
    $envMap['CAIPI_FSR_PATH']           = (Join-Path $BinDir 'fsr')
    $envMap['CAIPI_DS_TRIGGERS']        = '1'
    $envMap['CAIPI_CONTROLS']           = if ($cfg.ControlsMode -in @('auto', 'mnk', 'pad')) { $cfg.ControlsMode } else { 'auto' }
    $envMap['CAIPI_CONTROLS_BACKEND']   = if ($cfg.ControlsBackend -eq 'pc') { 'pc' } else { 'caipi' }
    if ($cfg.ControlsBackend -eq 'pc') {
        $envMap['CAIPI_MNK_BINDINGS']   = $BindingsIniFile
        $envMap['CAIPI_MNK']            = if ($cfg.ControlsMode -eq 'pad') { '0' } else { '1' }
    }
    $envMap['CAIPI_PROMPTS']            = if ($cfg.PromptsStyle -in @('auto', 'keys', 'xbox', 'playstation')) { $cfg.PromptsStyle } else { 'auto' }
    $envMap['CAIPI_TRAINER']            = '1'
    $envMap['CAIPI_DSTORAGE_WORKERS']   = if ($autoProfile -and $autoProfile.EnvSet.Contains('CAIPI_DSTORAGE_WORKERS')) { $autoProfile.EnvSet['CAIPI_DSTORAGE_WORKERS'] } else { '6' }
    $envMap['CAIPI_DSTORAGE_STAGING_MB']= '128'
    # Otimizacoes testadas (traducao adiada, uploads e upload do fed heap pela fila de copia):
    # iguais em qualquer PC, sem depender de variaveis do Windows.
    $envMap['CAIPI_DEFER_LISTS']         = '1'
    if (-not $autoProfile -or -not ($autoProfile.EnvRemove -contains 'CAIPI_OPT_RECORD_PRIORITY')) {
        $envMap['CAIPI_OPT_RECORD_PRIORITY'] = '1'
    }
    if ($autoProfile -and $autoProfile.EnvSet.Contains('CAIPI_DEFER_THREADS')) {
        $envMap['CAIPI_DEFER_THREADS'] = $autoProfile.EnvSet['CAIPI_DEFER_THREADS']
    }
    $envMap['CAIPI_HEAP_SCATTER']        = '0'

    $preset = $cfg.DlssPreset
    if ($preset -eq 'Auto') {
        if ($gpu.IsNvidia -and $gpu.AutoPreset -ne 'NONE') {
            $envMap['CAIPI_DLSS_PRESET'] = $gpu.AutoPreset
        }
    } elseif ($preset -in @('E', 'K', 'M')) {
        $envMap['CAIPI_DLSS_PRESET'] = $preset
    }

    if ($cfg.FrameGen -eq 'DLSS2x') {
        $envMap['CAIPI_FRAME_GENERATOR'] = 'dlss'
        $envMap['CAIPI_FRAME_GENERATION'] = '2'
    } elseif ($cfg.FrameGen -eq 'MVFG2x') {
        $envMap['CAIPI_FRAME_GENERATOR'] = 'mvfg'
        $envMap['CAIPI_FRAME_GENERATION'] = '2'
        $envMap['CAIPI_FG_HUDLESS'] = '0'
    } elseif ($cfg.FrameGen -eq 'FSR2x') {
        $envMap['CAIPI_FRAME_GENERATOR'] = 'fsr'
        $envMap['CAIPI_FRAME_GENERATION'] = '2'
    } elseif ($cfg.FrameGen -eq 'Off') {
        $envMap['CAIPI_FRAME_GENERATION'] = 'off'
    }

    # O limite de FPS nao vai mais pelo env (CAIPI_FRAME_RATE trava a linha do F10): o
    # Sync-GameSettings grava frame_rate no settings.ini e o F10 continua mudando ao vivo.

    # Pipelines ja desenhados em sessoes anteriores ficam residentes (drawn-pipelines.txt).
    # CAIPI_PREWARM_DRAWN_MAX e CAIPI_BG_PREWARM nao sao lidos pelo caipi.exe.
    if ($cfg.ResidentPipelines) {
        $envMap['CAIPI_KEEP_DRAWN_PIPELINES'] = '1'
    } else {
        $envMap['CAIPI_KEEP_DRAWN_PIPELINES'] = '0'
    }

    if ($cfg.PipelineWaitBudget) {
        $envMap['CAIPI_PIPELINE_WAIT_MS'] = '2'
    } else {
        $envMap['CAIPI_PIPELINE_WAIT_MS'] = '0'
    }

    if ($cfg.SkipReflexSleep) {
        $envMap['CAIPI_REFLEX_SLEEP'] = '0'
    }
    if ($cfg.NvapiCvv -and $gpu.IsNvidia) {
        $envMap['CAIPI_CVV'] = '1'
    }

    if ($cfg.WindowTitle -and $cfg.WindowTitle.Trim().Length -gt 0) {
        $envMap['CAIPI_WINDOW_TITLE'] = $cfg.WindowTitle.Trim()
    }

    # Discord: mostra "Jogando" enquanto o jogo estiver aberto (o caipi.exe fala com o Discord).
    if ($cfg.DiscordPresence -and ($DISCORD_APP_ID -match '^\d{15,22}$')) {
        $envMap['CAIPI_DISCORD_APP_ID'] = $DISCORD_APP_ID
        $envMap['CAIPI_DISCORD_DETAILS'] = switch ($cfg.ConsoleModel) {
            'auto'     { if ($autoProfile) { "Modo Automático ($($autoProfile.ConsoleLabel))" } else { 'Modo Automático' } }
            'series-x' { 'Modo Series X' }
            'ps5-pro'  { 'Modo PS5 Pro' }
            'potato'   { 'Modo Batata' }
            'default'  { 'Configuração própria' }
            default    { 'Modo Series S' }
        }
        $envMap['CAIPI_DISCORD_STATE'] = 'Jogando no PC'
        if ($DISCORD_IMAGE) {
            $envMap['CAIPI_DISCORD_IMAGE'] = $DISCORD_IMAGE
            $envMap['CAIPI_DISCORD_IMAGE_TEXT'] = if ($cfg.WindowTitle) { $cfg.WindowTitle.Trim() } else { $DEFAULT_GAME_TITLE }
        }
    }
    if ($cfg.WindowIcon -and (Test-Path $cfg.WindowIcon)) {
        $icoForGame = Resolve-IconForGame $cfg.WindowIcon
        if ($icoForGame -and (Test-Path $icoForGame)) {
            $envMap['CAIPI_WINDOW_ICON'] = $icoForGame
        }
    }

    # Ajustes para testes: caipi-env.txt na pasta do launcher, uma linha NOME=valor por
    # variavel CAIPI_* (linhas com # sao ignoradas; "-CAIPI_X" ou "CAIPI_X=" remove a chave).
    # "!CAIPI_X=valor" (ou "!-CAIPI_X") vale ate por cima do Modo Automatico. Valor que comeca
    # com bin\ e uma pasta ou arquivo de Caipi\bin; se nao existir, a chave fica de fora.
    $envFile = Join-Path $LauncherRoot 'caipi-env.txt'
    $forced = [ordered]@{}
    if (Test-Path $envFile) {
        foreach ($line in (Get-Content $envFile -Encoding UTF8 -ErrorAction SilentlyContinue)) {
            $t = ("$line" -replace '\s+#.*$', '').Trim()
            if ($t -notmatch '^(!?)(-?)((?:CAIPI|MIMALLOC)_[A-Za-z0-9_]+)\s*(?:=\s*(.*))?$') { continue }
            $over = ($matches[1] -eq '!'); $key = $matches[3]
            $val = if ($matches[2] -eq '-' -or -not $matches[4]) { '' } else { $matches[4].Trim() }
            if ($val -match '^bin\\') {
                $val = Join-Path $CaipiRoot $val
                if (-not (Test-Path -LiteralPath $val)) { $val = '' }
            }
            if ($over) { $forced[$key] = $val }
            elseif ($val -eq '') { $envMap.Remove($key) }
            else { $envMap[$key] = $val }
        }
    }

    # Modo Automatico: garante que o perfil detectado de CPU/VRAM/RAM prevaleca sobre
    # valores fixos do caipi-env.txt (ex.: RT na VRAM ou 7 tradutores em PCs menores).
    if ($autoProfile -and $cfg.ConsoleModel -eq 'auto') {
        foreach ($rk in $autoProfile.EnvRemove) { $envMap.Remove($rk) }
        foreach ($sk in $autoProfile.EnvSet.Keys) { $envMap[$sk] = $autoProfile.EnvSet[$sk] }
    } else {
        # Em qualquer outro modo (Series X, Series S, PS5 Pro, Batata, padrao), a distribuicao
        # de threads ainda precisa seguir a CPU real do PC para evitar gargalo ou contencao.
        if ($autoProfile) {
            $cpuThreadKeys = @(
                'CAIPI_SUBRENDER_WORKERS', 'CAIPI_DSTORAGE_WORKERS', 'CAIPI_DEFER_THREADS',
                'CAIPI_CORES', 'CAIPI_OPT_RECORD_PRIORITY', 'CAIPI_OPT_RECORD_PRIORITY_OLD'
            )
            foreach ($ck in $cpuThreadKeys) {
                if ($autoProfile.EnvRemove -contains $ck) { $envMap.Remove($ck) }
                if ($autoProfile.EnvSet.Contains($ck)) { $envMap[$ck] = $autoProfile.EnvSet[$ck] }
            }
        }
        if ($cfg.ConsoleModel -eq 'potato') {
            # No Modo Batata o RT esta desligado: nunca reservar VRAM extra para RT/mips/copias.
            foreach ($rk in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_PIECES_WHOLE', 'CAIPI_KEPT_MIPS_MB', 'CAIPI_CARD_COPIES_MB')) {
                $envMap.Remove($rk)
            }
        }
    }

    # Protecao de seguranca de VRAM em qualquer modo: GPU <= 8 GB nunca deve colocar RT na VRAM.
    if ($gpu.LowVram) {
        foreach ($rk in @('CAIPI_RT_WHOLE', 'CAIPI_PIECES_ON_GRAPHICS', 'CAIPI_PIECES_WHOLE', 'CAIPI_KEPT_MIPS_MB', 'CAIPI_CARD_COPIES_MB')) {
            $envMap.Remove($rk)
        }
    }

    # Renderizador nativo: vale em qualquer modo de jogo, menos no Modo Batata.
    $envMap['CAIPI_NATIVE_RENDER'] = '0'
    if (Test-UseNative $cfg $gpu) {
        $nt = Get-NativeThreads $cpu
        $envMap['CAIPI_NATIVE_RENDER']     = '1'
        $envMap['CAIPI_NATIVE_CACHE_DIR']  = (Get-NativeCacheDir $cfg)
        $envMap['CAIPI_SUBRENDER_WORKERS'] = [string]$nt.Record
        $envMap['CAIPI_PC_RAISE']          = '0'
        $envMap['CAIPI_PC_RELAY']          = $nt.Relay
        $envMap['CAIPI_PC_RANKS']          = $nt.Ranks
    }

    # Linhas com "!" do caipi-env.txt: por cima de tudo.
    foreach ($k in $forced.Keys) { if ($forced[$k] -eq '') { $envMap.Remove($k) } else { $envMap[$k] = $forced[$k] } }

    # Chaves de uma sessao de teste do Perfil-GPU.ps1 (NOME=valor separadas por ;): valem
    # so para esta abertura do jogo. Ficam por ultimo: antes, o Modo Automatico as desfazia.
    foreach ($t in "$env:PERFIL_CAIPI_ENV".Split(';')) {
        if ($t.Trim() -match '^((?:CAIPI|MIMALLOC)_[A-Za-z0-9_]+)=(.+)$') { $envMap[$matches[1]] = $matches[2] }
    }

    return $envMap
}

function Sync-Sm86Int8Proxy($gpu) {
    # Aceleracao INT8 de Ray Reconstruction (RR) e DLSS Super Resolution (SR) via dlssg_for_sm86
    # v0.4.3-bugfix2 (winmm.dll + dlssg_sm86.ini + dlssg_sm86\).
    # - Em RTX 20 (SM75) e RTX 30 (SM86): instala winmm.dll ao lado do caipi.exe automaticamente.
    # - Em RTX 40/50, GTX, AMD ou Intel: remove winmm.dll para manter o pipeline 100% nativo.
    # Limpa tambem sobras do proxy antigo (version.dll / dlssg-sm86) salvo manter-dlssg-sm86.txt.
    if (Test-Path (Join-Path $BinDir 'manter-dlssg-sm86.txt')) { return }
    foreach ($oldName in @('version.dll', 'dlssg-sm86')) {
        $p = Join-Path $BinDir $oldName
        if (Test-Path $p) { Remove-Item $p -Recurse -Force -ErrorAction SilentlyContinue }
    }
    $masterProxy = Join-Path $BinDir 'dlssg_sm86\winmm.dll'
    $liveProxy   = Join-Path $BinDir 'winmm.dll'
    $wantsSm86   = ($gpu -and $gpu.IsNvidia -and ($gpu.Series -in @('rtx20', 'rtx30')) -and (Test-Path $masterProxy))
    if ($wantsSm86) {
        $needCopy = (-not (Test-Path $liveProxy))
        if (-not $needCopy) {
            try { $needCopy = ((Get-Item $liveProxy).Length -ne (Get-Item $masterProxy).Length) } catch { $needCopy = $true }
        }
        if ($needCopy) {
            try { Copy-Item -Path $masterProxy -Destination $liveProxy -Force } catch {}
        }
    } else {
        if (Test-Path $liveProxy) { Remove-Item $liveProxy -Force -ErrorAction SilentlyContinue }
    }
}

# ------------------------------------------------------------------------------
# settings.ini do jogo (as mesmas opcoes do menu F10)
# ------------------------------------------------------------------------------
$PotatoSettings = [ordered]@{
    'resolution'                  = '1280x720'
    'upscaler'                    = 'fsr'            # vira 'dlss' em placas RTX
    'upscaler_mode'               = 'performance'
    'texture_detail'              = '2 levels down'
    'disable_ray_tracing'         = 'on'
    'motion_blur'                 = 'off'
    'directional_shadow_quality'  = 'low'
    'local_shadow_quality'        = 'low'
    'global_illumination_quality' = 'low'
    'reflection_quality'          = 'low'
    'mirror_quality'              = 'low'
    'volumetrics_quality'         = 'low'
    'particle_quality'            = 'low'
    'water_quality'               = 'low'
    'shadow_soft_shadows'         = 'low'
    'decal_quality'               = 'low'
    'grass_lod'                   = '0.5'
    'lod_scale'                   = '0.75'
}
# Preset PS5 Pro (58 chaves suportadas pelo caipi.exe; foco 60 FPS RTX).
$Ps5ProBaseSettings = [ordered]@{
    'upscaler'                                   = 'dlss'
    'upscaler_mode'                              = 'quality'
    'ray_reconstruction'                         = 'on'
    'frame_generation'                           = 'off'
    'frame_generator'                            = 'dlss'
    # frame_rate fora do preset (21/12): o limite vem da escolha de FPS do launcher / F10
    'first_person'                               = 'off'
    'motion_blur'                                = 'off'
    'reflex'                                     = 'on'
    'draw_scale'                                 = '100%'
    'bvh_quality'                                = 'high'
    'rt_directional_shadows'                     = 'low'
    'rt_lod_light_shadows'                       = 'off'
    'rt_dynamic_shadows'                         = 'on'
    'global_illumination_quality'                = 'high'
    'reflection_quality'                         = 'high'
    'mirror_quality'                             = 'high'
    'directional_shadow_quality'                 = 'high'
    'local_shadow_quality'                       = 'high'
    'shadow_soft_shadows'                        = 'high'
    'directional_screen_space_shadow_quality'    = '0'
    'desired_fps'                                = '60'
    'lighting_quality'                           = 'high'
    'particle_quality'                           = 'high'
    'subsurface_scatter_quality'                 = 'high'
    'tessellation'                               = 'high'
    'texture_quality'                            = 'high'
    'volumetrics_quality'                        = 'medium'
    'water_quality'                              = 'high'
    'async_compute_enabled'                      = 'off'
    'damage_models_enabled'                      = 'on'
    'decal_quality'                              = 'high'
    'decoration_resolution_shift'                = '0'
    'deepsurface_quality'                        = 'high'
    'fur_display_quality'                        = 'high'
    'hair_gpu_memory_budget'                     = 'high'
    'hair_simulation_quality'                    = 'high'
    'texture_streaming_quality'                  = 'high'
    'ped_max_texture_quality'                    = 'high'
    'ped_prop_max_texture_quality'               = 'high'
    'pom_quality'                                = 'high'
    'shadow_alpha_shadow_quality'                = 'high'
    'shadow_alpha_tinted_shadows'                = 'on'
    'shadow_grass_shadows'                       = 'high'
    'shadow_long_shadows'                        = 'off'
    'shadow_particle_shadows'                    = 'on'
    'tree_tessellation_enabled'                  = 'off'
    'vehicle_max_texture_quality'                = 'ultra'
    'vehicle_hd_count'                           = '2'
    'volumetrics_lighting_quality'               = 'medium'
    'volumetrics_raymarch_resolution_unclamped'  = 'off'
    'water_lighting_quality'                     = 'high'
    'water_simulation_quality'                   = 'high'
    'water_surface_wave_sim_quality'             = 'high'
    'weapon_max_texture_quality'                 = 'medium'
    'map_msaa'                                   = 'on'
    'vrs_enabled'                                = 'off'
    'timecycle_quality'                          = 'medium'
}

function Get-Ps5ProSettingsForGpu($gpuInfo) {
    $out = [ordered]@{}
    foreach ($k in $Ps5ProBaseSettings.Keys) { $out[$k] = $Ps5ProBaseSettings[$k] }
    $vram = if ($gpuInfo) { [double]$gpuInfo.VramGB } else { 0 }
    if ($vram -lt 13.5) {
        $out['texture_streaming_quality'] = 'medium'
    }
    if ($gpuInfo -and $gpuInfo.IsNvidia) {
        if ($vram -lt 11.5) { $out['ray_reconstruction'] = 'off' }
    } elseif ($gpuInfo -and $gpuInfo.IsAmd) {
        $out['upscaler'] = 'fsr'
        $out['frame_generator'] = 'fsr'
        $out['reflex'] = 'off'
        $out['ray_reconstruction'] = 'off'
    } else {
        $out['upscaler'] = 'fsr'
        $out['frame_generator'] = 'fsr'
        $out['reflex'] = 'off'
        $out['ray_reconstruction'] = 'off'
    }
    return $out
}

function Get-Ps5ProBackupPath($cfgObj) {
    return (Join-Path (Join-Path $DataDir (Get-TitleId $cfgObj.GameDir)) 'settings-antes-ps5pro.ini')
}

function Test-Ps5ProPresetActive($cfgObj, $gpuInfo) {
    $ini = Get-SettingsIniPath $cfgObj
    if (-not (Test-Path $ini)) { return $false }
    $lines = New-Object 'System.Collections.Generic.List[string]'
    foreach ($l in ([System.IO.File]::ReadAllText($ini) -split "`r?`n")) { $lines.Add($l) }
    $expected = Get-Ps5ProSettingsForGpu $gpuInfo
    foreach ($k in @('bvh_quality', 'rt_directional_shadows', 'volumetrics_quality', 'vehicle_max_texture_quality', 'shadow_long_shadows', 'tree_tessellation_enabled', 'timecycle_quality')) {
        $cur = Get-IniValue $lines $k
        if ($cur -ne $expected[$k]) { return $false }
    }
    return $true
}

function Apply-Ps5ProPresetDirect($cfgObj, $gpuInfo) {
    $ini = Get-SettingsIniPath $cfgObj
    $dir = Split-Path $ini -Parent
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $bak = Get-Ps5ProBackupPath $cfgObj
    if ((Test-Path $ini) -and -not (Test-Ps5ProPresetActive $cfgObj $gpuInfo)) {
        Copy-Item $ini $bak -Force
    }
    $lines = New-Object 'System.Collections.Generic.List[string]'
    if (Test-Path $ini) {
        foreach ($l in ([System.IO.File]::ReadAllText($ini) -split "`r?`n")) { $lines.Add($l) }
        while ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') { $lines.RemoveAt($lines.Count - 1) }
    }
    $preset = Get-Ps5ProSettingsForGpu $gpuInfo
    foreach ($k in $preset.Keys) {
        Set-IniValue $lines $k $preset[$k]
    }
    [System.IO.File]::WriteAllText($ini, (($lines -join "`r`n") + "`r`n"), (New-Object System.Text.UTF8Encoding $false))
}

function Restore-Ps5ProPresetDirect($cfgObj) {
    $ini = Get-SettingsIniPath $cfgObj
    $bak = Get-Ps5ProBackupPath $cfgObj
    if (-not (Test-Path $bak)) { return $false }
    Copy-Item $bak $ini -Force
    Remove-Item $bak -Force -ErrorAction SilentlyContinue
    return $true
}

# Modos que gravam opcoes no settings.ini (o console de cada um fica em Start-CaipiGame).
# O Modo Automatico usa o perfil dinamico gerado por Get-AutoHardwareProfile.
$PresetSettings = @{
    'potato'  = $PotatoSettings
    'ps5-pro' = $Ps5ProBaseSettings
}
$PictureKeys = @('language', 'resolution', 'frame_rate', 'upscaler', 'upscaler_mode', 'dlss_preset', 'upscaler_sharpening',
    'hud_placement', 'hud_scale', 'exposure', 'frame_generation', 'frame_generator', 'reflex', 'frame_warp', 'texture_detail', 'nvapi_cvv',
    'first_person', 'disable_ray_tracing', 'scaling_mode', 'taa', 'motion_blur', 'motion_blur_limit', 'motion_blur_scale',
    'gamma', 'sync_interval', 'dlss_g', 'ray_reconstruction', 'neural_rendering', 'neural_rendering_scale',
    'depth_of_field', 'vignette', 'aim_vignette', 'dark_edges', 'heat_haze',
    'draw_scale', 'crowd_density', 'traffic_density')

function Get-TitleId([string]$GameDir) {
    try {
        $mgc = Join-Path $GameDir 'MicrosoftGame.Config'
        if (Test-Path $mgc) {
            $m = [regex]::Match((Get-Content $mgc -Raw), '<TitleId>\s*([0-9A-Fa-f]+)\s*</TitleId>')
            if ($m.Success) { return $m.Groups[1].Value.ToUpper() }
        }
    } catch {}
    $dir = @(Get-ChildItem -LiteralPath $DataDir -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^[0-9A-Fa-f]{8}$' })[0]
    if ($dir) { return $dir.Name }
    return '00000000'
}

function Get-SettingsIniPath($cfg) {
    return (Join-Path (Join-Path $DataDir (Get-TitleId $cfg.GameDir)) 'settings.ini')
}

function Get-IniKeyIndex([System.Collections.Generic.List[string]]$Lines, [string]$Key) {
    $pat = '^\s*' + [regex]::Escape($Key) + '\s*='
    for ($i = $Lines.Count - 1; $i -ge 0; $i--) {
        if ($Lines[$i] -match $pat) { return $i }
    }
    return -1
}

function Get-IniValue([System.Collections.Generic.List[string]]$Lines, [string]$Key) {
    $i = Get-IniKeyIndex $Lines $Key
    if ($i -lt 0) { return $null }
    $v = ($Lines[$i] -split '=', 2)[1]
    $v = ($v -split '[;#]', 2)[0]
    return $v.Trim()
}

function Set-IniValue([System.Collections.Generic.List[string]]$Lines, [string]$Key, [string]$Value) {
    $line = "$Key = $Value"
    $i = Get-IniKeyIndex $Lines $Key
    if ($i -ge 0) {
        $rest = ($Lines[$i] -split '=', 2)[1]
        $ci = $rest.IndexOfAny([char[]]@(';', '#'))
        if ($ci -ge 0) { $line = "$line $($rest.Substring($ci))" }
        $Lines[$i] = $line
        return
    }
    $section = if ($PictureKeys -contains $Key) { '[picture]' } else { '[untested]' }
    $start = -1
    for ($j = 0; $j -lt $Lines.Count; $j++) { if ($Lines[$j].Trim() -eq $section) { $start = $j; break } }
    if ($start -lt 0) {
        $Lines.Add('')
        $Lines.Add($section)
        $Lines.Add($line)
        return
    }
    $end = $Lines.Count
    for ($j = $start + 1; $j -lt $Lines.Count; $j++) { if ($Lines[$j].Trim().StartsWith('[')) { $end = $j; break } }
    $after = $start
    for ($j = $end - 1; $j -gt $start; $j--) { if ($Lines[$j] -match '^\s*[^;#\[\s][^=]*=') { $after = $j; break } }
    $Lines.Insert($after + 1, $line)
}

# Aplica antes de cada inicio do jogo:
#  - Modo Batata / Modo Automatico: grava as opcoes do modo no settings.ini (guardando os valores
#    antigos) e devolve os valores antigos quando o usuario sai do modo;
#  - GPU com 6 GB ou menos: "Detalhe da textura" padrao fica 2 niveis abaixo; 8 GB: 1 nivel abaixo no
#    renderizador traduzido, completo no nativo.
function Sync-GameSettings($cfg, $gpu, $autoProfile = $null) {
    $ini = Get-SettingsIniPath $cfg
    $lines = New-Object 'System.Collections.Generic.List[string]'
    if (Test-Path $ini) {
        foreach ($l in ([System.IO.File]::ReadAllText($ini) -split "`r?`n")) { $lines.Add($l) }
        while ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') { $lines.RemoveAt($lines.Count - 1) }
    }
    $before = ($lines -join "`n")
    $cfgChanged = $false

    # Configs antigas so tinham o Modo Batata.
    if (-not $cfg.PresetApplied -and $cfg.PotatoActive) {
        $cfg.PresetApplied = 'potato'
        $cfg.PresetBackup = $cfg.PotatoBackup
        $cfgChanged = $true
    }
    $cfg.PotatoActive = $false
    $cfg.PotatoBackup = ''
    $want = if ($cfg.ConsoleModel -eq 'auto') {
        if ($autoProfile -and ($autoProfile.IniSettings.Count -gt 0 -or ($autoProfile.PSObject.Properties['IniDefaults'] -and $autoProfile.IniDefaults.Count -gt 0))) { 'auto' } else { '' }
    } elseif ($PresetSettings.ContainsKey([string]$cfg.ConsoleModel)) {
        [string]$cfg.ConsoleModel
    } else {
        ''
    }
    $have = [string]$cfg.PresetApplied
    if ($have -and $have -ne $want) {
        # Saiu do modo (ou trocou de um modo para outro): devolve o que o usuario tinha antes.
        $backup = $null
        try { if ($cfg.PresetBackup) { $backup = $cfg.PresetBackup | ConvertFrom-Json } } catch {}
        $keys = if ($PresetSettings.ContainsKey($have)) {
            @($PresetSettings[$have].Keys)
        } elseif ($backup) {
            @($backup.PSObject.Properties.Name)
        } else {
            @()
        }
        foreach ($k in $keys) {
            $old = if ($backup) { $backup.$k } else { $null }
            if ($null -eq $old -or [string]$old -eq '') { $old = 'default' }
            Set-IniValue $lines $k ([string]$old)
        }
        $cfg.PresetApplied = ''
        $cfg.PresetBackup = ''
        $have = ''
        $cfgChanged = $true
    }
    if ($want -eq 'auto' -and $autoProfile) {
        $preset = $autoProfile.IniSettings
        $defaults = if ($autoProfile.PSObject.Properties['IniDefaults']) { $autoProfile.IniDefaults } else { @{} }
        $entering = ($have -ne 'auto')
        if ($entering -and $preset.Count -gt 0) {
            $backup = [ordered]@{}
            foreach ($k in $preset.Keys) { $backup[$k] = Get-IniValue $lines $k }
            $cfg.PresetBackup = ($backup | ConvertTo-Json -Compress)
            $cfg.PresetApplied = 'auto'
            $cfgChanged = $true
        }
        foreach ($k in $preset.Keys) {
            $cur = Get-IniValue $lines $k
            # Aplica ao entrar no Modo Automatico ou quando ainda estiver em default/vazio
            # (respeita ajustes manuais feitos depois no F10).
            if ($entering -or $null -eq $cur -or $cur -eq '' -or $cur -eq 'default') {
                Set-IniValue $lines $k $preset[$k]
            }
        }
        foreach ($dk in $defaults.Keys) {
            $cur = Get-IniValue $lines $dk
            if ($null -eq $cur -or $cur -eq '' -or $cur -eq 'default') {
                Set-IniValue $lines $dk $defaults[$dk]
            }
        }
    } elseif ($want) {
        $preset = if ($want -eq 'ps5-pro') { Get-Ps5ProSettingsForGpu $gpu } else { $PresetSettings[$want] }
        if ($have -ne $want) {
            $backup = [ordered]@{}
            foreach ($k in $preset.Keys) { $backup[$k] = Get-IniValue $lines $k }
            $cfg.PresetBackup = ($backup | ConvertTo-Json -Compress)
            $cfg.PresetApplied = $want
            $cfgChanged = $true
            if ($want -eq 'ps5-pro') {
                $bak = Get-Ps5ProBackupPath $cfg
                if ((Test-Path $ini) -and -not (Test-Path $bak)) { Copy-Item $ini $bak -Force -ErrorAction SilentlyContinue }
            }
        }
        $enteringPreset = ($have -ne $want)
        foreach ($k in $preset.Keys) {
            $v = $preset[$k]
            if ($want -eq 'potato' -and $k -eq 'upscaler') { $v = if ($gpu.IsRtx) { 'dlss' } else { 'fsr' } }
            # PS5 Pro (21/12): o preset vale ao entrar no modo; depois disso o que o usuario mudar
            # no F10 fica (so preenche opcao que ainda nem existe no settings.ini).
            if ($want -eq 'ps5-pro' -and -not $enteringPreset) {
                $cur = Get-IniValue $lines $k
                if ($null -ne $cur -and [string]$cur -ne '') { continue }
            }
            Set-IniValue $lines $k $v
        }
    }

    # Detalhe das texturas: troca so o que ainda esta no padrao ou o que o proprio launcher gravou antes (a
    # regra muda com o renderizador). O que o usuario escolher no F10 fica.
    if ($gpu.LowVram -and $cfg.ConsoleModel -ne 'potato') {
        $tex = [string](Get-IniValue $lines 'texture_detail')
        $targetTex = Get-TextureDetailForVram $gpu (Test-UseNative $cfg $gpu)
        # (Ate a v2.0 o launcher nao anotava: numa placa de 8 GB, '1 level down' era dele.)
        $mine = if ($cfg.TextureDetailApplied) { [string]$cfg.TextureDetailApplied } else { '1 level down' }
        if ($tex -eq '' -or $tex -eq 'default' -or ($tex -eq $mine -and $mine -ne $targetTex)) {
            Set-IniValue $lines 'texture_detail' $targetTex
        }
        if ([string]$cfg.TextureDetailApplied -ne $targetTex) {
            $cfg.TextureDetailApplied = $targetTex
            $cfgChanged = $true
        }
    }

    # Limite de FPS: so quando a escolha do launcher muda ele grava frame_rate no settings.ini.
    # Fora isso vale o que o F10 guardou (ex.: 30 + FG 2x = 60 na tela).
    if ($cfg.FrameRate -in @('30', '60')) {
        if ([string]$cfg.FrameRateApplied -ne [string]$cfg.FrameRate) {
            Set-IniValue $lines 'frame_rate' ([string]$cfg.FrameRate)
            $cfg.FrameRateApplied = [string]$cfg.FrameRate
            $cfgChanged = $true
        }
    } elseif ($cfg.FrameRateApplied) {
        $cfg.FrameRateApplied = ''
        $cfgChanged = $true
    }

    $after = ($lines -join "`n")
    if ($after -ne $before) {
        New-Item -ItemType Directory -Force -Path (Split-Path $ini -Parent) | Out-Null
        [System.IO.File]::WriteAllText($ini, $after + "`n", (New-Object System.Text.UTF8Encoding($false)))
    }
    if ($cfgChanged) { Save-Config $cfg }
}

# ------------------------------------------------------------------------------
# A primeira compilacao das pipelines ja rodou?
#  - created-pipelines.bin precisa ter as ~83 mil criacoes do titulo (menu + mundo);
#  - e precisa existir a pasta de blobs compilados para o driver ATUAL da GPU
#    (o nome da pasta leva a versao do driver: trocar de driver = compilar de novo).
# ------------------------------------------------------------------------------
function Get-DriverHex($gpu) {
    $parts = ([string]$gpu.DriverVersion).Split('.')
    if ($parts.Count -ne 4) { return $null }
    try {
        return ('{0:x4}{1:x4}{2:x4}{3:x4}' -f [int]$parts[0], [int]$parts[1], [int]$parts[2], [int]$parts[3])
    } catch { return $null }
}

function Get-CreatedPipelineCount([string]$File) {
    if (-not (Test-Path $File)) { return 0 }
    $n = 0
    $fs = $null
    try {
        $fs = [System.IO.File]::Open($File, 'Open', 'Read', 'ReadWrite')
        $len = $fs.Length
        if ($len -lt 12) { return 0 }
        $br = New-Object System.IO.BinaryReader($fs)
        $pos = 8L
        while ($pos + 4 -le $len) {
            $fs.Position = $pos
            $rec = [int64]$br.ReadUInt32()
            $pos += 4 + $rec
            if ($pos -gt $len) { break }
            $n++
        }
    } catch {
    } finally {
        if ($fs) { $fs.Close() }
    }
    return $n
}

function Get-PipelineState($cfg, $gpu) {
    $pipeDir = Join-Path (Resolve-EffectiveCacheDir $cfg) 'pipelines'
    $count = Get-CreatedPipelineCount (Join-Path $pipeDir 'created-pipelines.bin')
    $hex = Get-DriverHex $gpu
    $allDirs = @(Get-ChildItem $pipeDir -Directory -Filter 'blobs-*' -ErrorAction SilentlyContinue)
    $blobDirs = $allDirs
    if ($hex) {
        # So a pasta do driver atual conta; se nenhuma bater (driver lido de outra placa,
        # por exemplo a integrada), usa as que existirem em vez de concluir "nada compilado".
        $match = @($allDirs | Where-Object { $_.Name -like "*-$hex-*" })
        if ($match.Count -gt 0) { $blobDirs = $match }
    }
    # Cada pipeline compilada e um arquivo na pasta de blobs (o warm-manifest .bin nao conta).
    $built = 0
    $blobMb = 0
    foreach ($bd in $blobDirs) {
        $n = 0
        $sum = 0L
        try {
            $di = New-Object System.IO.DirectoryInfo $bd.FullName
            foreach ($f in $di.EnumerateFiles('*', [System.IO.SearchOption]::AllDirectories)) {
                if ($f.Extension -ne '.bin') { $n++ }
                $sum += $f.Length
            }
        } catch {}
        if ($n -gt $built) { $built = $n; $blobMb = [math]::Round(([double]$sum) / 1MB) }
    }
    $compiled = ($built -ge 80000) -or ($count -ge 50000 -and $built -ge [math]::Floor($count * 0.95))
    return [PSCustomObject]@{
        Created  = $count
        Built    = $built
        BlobMb   = $blobMb
        Compiled = $compiled
    }
}

function Start-CaipiGame($cfg, $gpu, [switch]$PassThru, [switch]$ForceShowTerminal, [switch]$ForceHidden, [string]$PgoProfilePattern, [switch]$CompileAll, [switch]$PrepareOnly) {
    Sync-Sm86Int8Proxy $gpu
    if (-not (Test-Path $CaipiExe)) {
        Show-ErrorDialog "Executavel nao encontrado" "O executavel do Caipi nao foi encontrado em:`n$CaipiExe`n`nExtraia o launcher completo novamente."
        return $null
    }
    $gameExe = Join-Path $cfg.GameDir 'game_scarlett_master.exe'
    if (-not $cfg.GameDir -or -not (Test-Path $gameExe)) {
        [System.Windows.MessageBox]::Show("Selecione primeiro a pasta do jogo contendo 'game_scarlett_master.exe'.", "Pasta do jogo", "OK", "Warning") | Out-Null
        return $null
    }
    # Sem estes arquivos o titulo vira "00000000", fica sem o construtor de ray tracing e
    # fecha poucos segundos depois de abrir (pasta errada ou copia do jogo incompleta).
    $missingGameFiles = @('MicrosoftGame.Config', 'XboxBvhBuilder.dll') | Where-Object { -not (Test-Path (Join-Path $cfg.GameDir $_)) }
    if ($missingGameFiles) {
        $ans = [System.Windows.MessageBox]::Show("A pasta do jogo parece incompleta. Faltam:`n`n- $($missingGameFiles -join "`n- ")`n`nPasta: $($cfg.GameDir)`n`nSem esses arquivos o jogo fecha poucos segundos depois de abrir. Confira se escolheu a pasta certa (a que tem o game_scarlett_master.exe junto com esses arquivos) ou se a copia do jogo esta completa.`n`nAbrir mesmo assim?", "Pasta do jogo incompleta", "YesNo", "Warning")
        if ($ans -ne 'Yes') { return $null }
    }

    $cacheDir = Resolve-EffectiveCacheDir $cfg
    Ensure-CacheJunction $cacheDir
    $dsErr = Ensure-DStorageLink $cfg
    if ($dsErr) {
        Show-ErrorDialog "Pasta das texturas indisponível" "$dsErr`n`nTroque a pasta das texturas no launcher (Etapa 3 ou modo avançado) e tente de novo."
        return $null
    }
    Sync-GameSettings $cfg $gpu $autoProfile

    $envMap = Build-LaunchEnv $cfg $gpu $cacheDir $autoProfile
    if ($PgoProfilePattern) {
        $envMap['LLVM_PROFILE_FILE'] = $PgoProfilePattern
    }
    # So na etapa de compilar pipelines do PGO: todos os threads compilam o tempo todo, em
    # prioridade normal. Em qualquer outra sessao (inclusive a primeira vez) o caipi segue com
    # 2 compiladores durante o jogo, para nao atrapalhar a gameplay.
    if ($CompileAll) {
        $envMap['CAIPI_PRELOAD_ALL'] = '1'
        $envMap['CAIPI_PRELOAD_THREADS'] = 'max'
    }
    if ($PrepareOnly) {
        # So as pipelines do modo nativo: com esta chave o jogo nao e aberto. Ela so existe no
        # nativo; sem ele o jogo abriria.
        if ($envMap['CAIPI_NATIVE_RENDER'] -ne '1') { return $null }
        $envMap['CAIPI_NATIVE_CHECK'] = '1'
        $logFile = $NativePrepLog
        Remove-Item -LiteralPath $logFile -Force -ErrorAction SilentlyContinue
    } else {
        $logFile = Join-Path $LogsDir 'play.log'
        Save-PreviousPlayLog $logFile
    }
    $consoleArg = switch ($cfg.ConsoleModel) {
        'auto'    { if ($autoProfile) { $autoProfile.ConsoleArg } else { 'series-s' } }
        'potato'  { 'series-s' }
        'ps5-pro' { 'series-x' }
        default   { $cfg.ConsoleModel }
    }
    $consoleFlag = if ($consoleArg -in @('series-x', 'series-s')) { " --console $consoleArg" } else { '' }
    $runArgs = "run `"$gameExe`" --execute$consoleFlag"

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $CaipiExe
    $psi.WorkingDirectory = $CaipiRoot
    $psi.Arguments = $runArgs
    $psi.UseShellExecute = $false

    foreach ($k in $envMap.Keys) {
        $psi.EnvironmentVariables[$k] = $envMap[$k]
    }

    $hideTerm = (($cfg.HideTerminal -or $ForceHidden) -and -not $ForceShowTerminal)
    if ($hideTerm) {
        $psi.FileName = 'cmd.exe'
        $psi.Arguments = "/c `"`"$CaipiExe`" $runArgs > `"$logFile`" 2>&1`""
        $psi.CreateNoWindow = $true
        $psi.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Hidden
    } else {
        $psi.CreateNoWindow = $false
        $psi.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Normal
    }

    $proc = [System.Diagnostics.Process]::Start($psi)
    if ($PassThru) { return $proc }
    return $true
}

# NVIDIA Shader Heap (nv-profile). Precisa de Administrador (o Windows mostra o UAC),
# mas roda sem nenhuma janela de terminal; a saida vai para Caipi\logs\nv-profile.log.
$NvProfileLog = Join-Path $LogsDir 'nv-profile.log'
function Start-NvProfileProcess($gpu) {
    if (-not (Test-Path $CaipiExe)) { throw "caipi.exe nao encontrado em $CaipiExe" }
    Remove-Item $NvProfileLog -Force -ErrorAction SilentlyContinue
    $cmdArgs = "/c `"`"$CaipiExe`" nv-profile --mb $($gpu.NvHeapMb) > `"$NvProfileLog`" 2>&1`""
    $p = Start-Process cmd.exe -Verb RunAs -ArgumentList $cmdArgs -WindowStyle Hidden -PassThru
    if ($p) { $null = $p.Handle }
    return $p
}

function Complete-NvProfile($cfg, $proc) {
    $code = -1
    try { $code = $proc.ExitCode } catch {}
    if ($code -eq 0) {
        $cfg.NvProfileApplied = $true
        Save-Config $cfg
        return $true
    }
    Show-ErrorDialog "Falha ao aplicar o NVIDIA Shader Heap" "O comando 'caipi.exe nv-profile --mb $($gpu.NvHeapMb)' terminou com codigo $code. O launcher vai tentar de novo na proxima vez que voce clicar em Jogar." (Get-LogTail $NvProfileLog 80)
    return $false
}

function Invoke-ApplyNvProfileAuto($cfg, $gpu) {
    if (-not $gpu.IsNvidia) { return $true }
    try {
        $p = Start-NvProfileProcess $gpu
        $p.WaitForExit()
        return (Complete-NvProfile $cfg $p)
    } catch {
        # Usuario recusou o UAC: nao e erro, so fica pendente para a proxima vez
        Write-LauncherErrorLog "nv-profile nao aplicado: $($_.Exception.Message)"
    }
    return $false
}

function Test-HasPipelineCache([string]$cDir) {
    $pipeDir = Join-Path $cDir 'pipelines'
    if (-not (Test-Path $pipeDir)) { return $false }
    $createdBin = Join-Path $pipeDir 'created-pipelines.bin'
    if ((Test-Path $createdBin) -and ((Get-Item $createdBin -ErrorAction SilentlyContinue).Length -gt 1024)) {
        return $true
    }
    $blobDirs = Get-ChildItem $pipeDir -Directory -Filter 'blobs*' -ErrorAction SilentlyContinue
    foreach ($bd in $blobDirs) {
        if ($null -ne (Get-ChildItem $bd.FullName -ErrorAction SilentlyContinue | Select-Object -First 1)) {
            return $true
        }
    }
    $topFiles = (Get-ChildItem $pipeDir -File -ErrorAction SilentlyContinue | Measure-Object).Count
    return ($topFiles -ge 10)
}

function Confirm-FirstRunPipelineWarning($cfg) {
    $cDir = Resolve-EffectiveCacheDir $cfg
    if (-not (Test-HasPipelineCache $cDir)) {
        $ansFirst = [System.Windows.MessageBox]::Show(
            "PRIMEIRA EXECUCAO DETECTADA (sem cache de pipelines pronto):`n`nO jogo vai compilar os pipelines e shaders pela primeira vez. Isso usa 100% da CPU e bastante RAM, podendo levar varios minutos.`n`nRECOMENDACAO: feche navegador, Discord e outros programas pesados antes de continuar para terminar muito mais rapido!`n`n(Se voce ja tem um cache antigo, clique em Cancelar e importe no Launcher.)",
            "Compilacao Inicial de Pipelines", "OKCancel", "Warning"
        )
        return ($ansFirst -eq 'OK')
    }
    return $true
}

# Qualquer erro nao tratado aparece na tela (com botao de copiar o log) em vez de sumir.
trap {
    $e = $_
    $detail = "$($e.Exception.GetType().FullName): $($e.Exception.Message)`r`n`r`n$($e.ScriptStackTrace)`r`n`r`n$($e.InvocationInfo.PositionMessage)"
    Show-ErrorDialog "Erro inesperado no launcher" $e.Exception.Message $detail
    exit 1
}

$gpu = Get-GpuInfo
$cpu = Get-CpuInfo
$ram = Get-RamInfo
$osEnv = Get-OsEnvInfo
$IsAmdBuild    = ($gpu.IsAmd -and (Test-Path $CaipiExeAmd))
$CaipiExe       = if ($IsAmdBuild) { $CaipiExeAmd } else { $CaipiExeNvidia }
$PgoVariant    = if ($IsAmdBuild) { 'Amd' } else { 'Nvidia' }
$cfg = Load-Config
if ($cfg.ConsoleModel -notin @('auto', 'series-s', 'series-x', 'ps5-pro', 'potato', 'default')) { $cfg.ConsoleModel = 'auto' }
$autoDisk = Get-DriveInfo (Resolve-EffectiveCacheDir $cfg)
# O que o cache de texturas ja ocupa nesse disco conta como espaco dele: sem isto, o limite
# encolhia conforme o cache enchia.
$autoStoreGB = 0.0
try {
    $autoStore = Join-Path (Resolve-DStorageDir $cfg) 'data.bin'
    if ("$([System.IO.Path]::GetPathRoot($autoStore))".StartsWith($autoDisk.Drive, [System.StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $autoStore)) {
        $autoStoreGB = [math]::Round((Get-Item -LiteralPath $autoStore).Length / 1GB, 1)
    }
} catch {}
$autoDisk | Add-Member -NotePropertyName StoreGB -NotePropertyValue $autoStoreGB -Force
if ($cfg.Renderer -notin @('auto', 'translated')) { $cfg.Renderer = 'auto' }
Update-NativeRefusal $cfg $gpu (Join-Path $LogsDir 'play.log') | Out-Null
$screenSize = Get-ScreenSize
$autoProfile = Get-AutoHardwareProfile $gpu $cpu $ram $osEnv $autoDisk $screenSize (Test-UseNative $cfg $gpu)
if ($cfg.ControlsMode -notin @('auto', 'mnk', 'pad')) { $cfg.ControlsMode = 'auto' }
if ($cfg.ControlsBackend -notin @('caipi', 'pc')) { $cfg.ControlsBackend = 'caipi' }
if ($cfg.PromptsStyle -notin @('auto', 'keys', 'xbox', 'playstation')) { $cfg.PromptsStyle = 'auto' }

# ------------------------------------------------------------------------------
# MODO DIRETO (-DirectPlay): usado pelo Jogar-Direto.cmd e atalho do Desktop
# ------------------------------------------------------------------------------
if ($DirectPlay) {
    if ($cfg.GameDir -and (Test-Path (Join-Path $cfg.GameDir 'game_scarlett_master.exe'))) {
        if ($gpu.IsNvidia -and -not $cfg.NvProfileApplied) {
            Invoke-ApplyNvProfileAuto $cfg $gpu | Out-Null
        }
        # (No modo nativo o proprio jogo mostra uma janela com o progresso, se faltar pipeline.)
        if ((Test-UseNative $cfg $gpu) -or (Confirm-FirstRunPipelineWarning $cfg)) {
            Start-CaipiGame $cfg $gpu | Out-Null
        }
        exit 0
    }
    # Se ainda nao estiver configurado, abre o Launcher normalmente
}

# ------------------------------------------------------------------------------
# Interface WPF (Modo Simples por Etapas + Modo Avancado Completo)
# ------------------------------------------------------------------------------
[xml]$xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="Caipirinha - Launcher"
        Width="1050" Height="768" MinWidth="920" MinHeight="640"
        WindowStartupLocation="CenterScreen"
        WindowStyle="None" ResizeMode="CanResize"
        Background="#0B0915" Foreground="#F5F2FF"
        FontFamily="Segoe UI Variable Text, Segoe UI"
        UseLayoutRounding="True" SnapsToDevicePixels="True"
        TextOptions.TextFormattingMode="Display"
        TextOptions.TextRenderingMode="ClearType">

    <WindowChrome.WindowChrome>
        <WindowChrome CaptionHeight="42" ResizeBorderThickness="6" GlassFrameThickness="0" CornerRadius="0" UseAeroCaptionButtons="False"/>
    </WindowChrome.WindowChrome>

    <Window.Resources>
        <!-- Paleta Sunset Dusk -->
        <SolidColorBrush x:Key="BgRoot"          Color="#0B0915"/>
        <SolidColorBrush x:Key="BgSidebar"       Color="#100D1E"/>
        <SolidColorBrush x:Key="BgWorkspace"     Color="#0E0C1A"/>
        <SolidColorBrush x:Key="BgSurface"       Color="#161327"/>
        <SolidColorBrush x:Key="BgSurfaceHover"  Color="#1E1935"/>
        <SolidColorBrush x:Key="BgInput"         Color="#0C0A17"/>
        <SolidColorBrush x:Key="BgFooter"        Color="#110E20"/>
        <SolidColorBrush x:Key="BorderSubtle"    Color="#272042"/>
        <SolidColorBrush x:Key="BorderControl"   Color="#342A58"/>
        <SolidColorBrush x:Key="BorderHover"     Color="#58468C"/>
        <SolidColorBrush x:Key="FgPrimary"       Color="#F5F2FF"/>
        <SolidColorBrush x:Key="FgSecondary"     Color="#C8C0DE"/>
        <SolidColorBrush x:Key="FgMuted"         Color="#978CB5"/>
        <SolidColorBrush x:Key="AccentMagenta"   Color="#FF3B9A"/>
        <SolidColorBrush x:Key="AccentCoral"     Color="#FF7A45"/>
        <SolidColorBrush x:Key="AccentGold"      Color="#FFBE4F"/>
        <SolidColorBrush x:Key="AccentCyan"      Color="#5CC4FF"/>
        <SolidColorBrush x:Key="AccentSuccess"   Color="#3CE398"/>
        <SolidColorBrush x:Key="AccentDanger"    Color="#FF5E7E"/>

        <!-- Gradientes Assinatura -->
        <LinearGradientBrush x:Key="SunsetRimGradient" StartPoint="0,0" EndPoint="1,0">
            <GradientStop Color="#2D6BE4" Offset="0.00"/>
            <GradientStop Color="#8A3FD8" Offset="0.28"/>
            <GradientStop Color="#FF3B9A" Offset="0.62"/>
            <GradientStop Color="#FF8345" Offset="0.86"/>
            <GradientStop Color="#FFBE4F" Offset="1.00"/>
        </LinearGradientBrush>

        <LinearGradientBrush x:Key="PlayCtaBrush" StartPoint="0,0" EndPoint="1,0.35">
            <GradientStop Color="#CC1A6F" Offset="0.0"/>
            <GradientStop Color="#DF3157" Offset="0.52"/>
            <GradientStop Color="#E35435" Offset="1.0"/>
        </LinearGradientBrush>
        <LinearGradientBrush x:Key="PlayCtaHoverBrush" StartPoint="0,0" EndPoint="1,0.35">
            <GradientStop Color="#E62480" Offset="0.0"/>
            <GradientStop Color="#F24368" Offset="0.52"/>
            <GradientStop Color="#F56A42" Offset="1.0"/>
        </LinearGradientBrush>
        <LinearGradientBrush x:Key="PlayCtaPressBrush" StartPoint="0,0" EndPoint="1,0.35">
            <GradientStop Color="#A8135A" Offset="0.0"/>
            <GradientStop Color="#BC2446" Offset="0.52"/>
            <GradientStop Color="#C44126" Offset="1.0"/>
        </LinearGradientBrush>

        <LinearGradientBrush x:Key="ToggleOnBrush" StartPoint="0,0.5" EndPoint="1,0.5">
            <GradientStop Color="#D61F74" Offset="0.0"/>
            <GradientStop Color="#FF6A48" Offset="1.0"/>
        </LinearGradientBrush>

        <LinearGradientBrush x:Key="BannerFallbackBrush" StartPoint="0,0" EndPoint="1,0.9">
            <GradientStop Color="#121028" Offset="0.0"/>
            <GradientStop Color="#2D1B54" Offset="0.45"/>
            <GradientStop Color="#A82A78" Offset="0.78"/>
            <GradientStop Color="#E87A45" Offset="1.0"/>
        </LinearGradientBrush>

        <!-- ScrollBar Dark Minimalista -->
        <Style TargetType="ScrollBar">
            <Setter Property="Width" Value="8"/>
            <Setter Property="MinWidth" Value="8"/>
            <Setter Property="Background" Value="Transparent"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="ScrollBar">
                        <Grid Background="Transparent" Margin="2,4,2,4">
                            <Track x:Name="PART_Track" IsDirectionReversed="True">
                                <Track.DecreaseRepeatButton>
                                    <RepeatButton Command="ScrollBar.PageUpCommand" Opacity="0" IsTabStop="False"/>
                                </Track.DecreaseRepeatButton>
                                <Track.Thumb>
                                    <Thumb>
                                        <Thumb.Template>
                                            <ControlTemplate TargetType="Thumb">
                                                <Border x:Name="ThumbBorder" Background="#362C58" CornerRadius="3" Width="5" HorizontalAlignment="Center"/>
                                                <ControlTemplate.Triggers>
                                                    <Trigger Property="IsMouseOver" Value="True">
                                                        <Setter TargetName="ThumbBorder" Property="Background" Value="#63519A"/>
                                                    </Trigger>
                                                    <Trigger Property="IsDragging" Value="True">
                                                        <Setter TargetName="ThumbBorder" Property="Background" Value="#FF3B9A"/>
                                                    </Trigger>
                                                </ControlTemplate.Triggers>
                                            </ControlTemplate>
                                        </Thumb.Template>
                                    </Thumb>
                                </Track.Thumb>
                                <Track.IncreaseRepeatButton>
                                    <RepeatButton Command="ScrollBar.PageDownCommand" Opacity="0" IsTabStop="False"/>
                                </Track.IncreaseRepeatButton>
                            </Track>
                        </Grid>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Botao Padrao Secundario -->
        <Style TargetType="Button" x:Key="BaseBtn">
            <Setter Property="Background" Value="#1E1936"/>
            <Setter Property="Foreground" Value="#F2EEFF"/>
            <Setter Property="BorderBrush" Value="#3A3061"/>
            <Setter Property="BorderThickness" Value="1"/>
            <Setter Property="Padding" Value="14,7"/>
            <Setter Property="FontSize" Value="12.5"/>
            <Setter Property="FontWeight" Value="SemiBold"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd"
                                Background="{TemplateBinding Background}"
                                BorderBrush="{TemplateBinding BorderBrush}"
                                BorderThickness="{TemplateBinding BorderThickness}"
                                CornerRadius="7"
                                Padding="{TemplateBinding Padding}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center" RecognizesAccessKey="True"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#2A234B"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#6A56A6"/>
                            </Trigger>
                            <Trigger Property="IsPressed" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#18132C"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FF3B9A"/>
                            </Trigger>
                            <Trigger Property="IsKeyboardFocused" Value="True">
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FF3B9A"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter TargetName="Bd" Property="Opacity" Value="0.42"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>
        <Style TargetType="Button" BasedOn="{StaticResource BaseBtn}"/>

        <!-- Botao de destaque (azul/violeta) -->
        <Style TargetType="Button" x:Key="AccentBtn" BasedOn="{StaticResource BaseBtn}">
            <Setter Property="Background" Value="#241D48"/>
            <Setter Property="BorderBrush" Value="#5C449E"/>
            <Setter Property="Foreground" Value="#FFFFFF"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd"
                                Background="{TemplateBinding Background}"
                                BorderBrush="{TemplateBinding BorderBrush}"
                                BorderThickness="1"
                                CornerRadius="7"
                                Padding="{TemplateBinding Padding}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#312661"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FF4D9E"/>
                            </Trigger>
                            <Trigger Property="IsPressed" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#1C153B"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter TargetName="Bd" Property="Opacity" Value="0.42"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Botao Acao Esmeralda (BCPack / Sucesso) -->
        <Style TargetType="Button" x:Key="EmeraldBtn" BasedOn="{StaticResource BaseBtn}">
            <Setter Property="Background" Value="#103329"/>
            <Setter Property="BorderBrush" Value="#257058"/>
            <Setter Property="Foreground" Value="#C8FFE5"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd"
                                Background="{TemplateBinding Background}"
                                BorderBrush="{TemplateBinding BorderBrush}"
                                BorderThickness="1"
                                CornerRadius="7"
                                Padding="{TemplateBinding Padding}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#164739"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#3CE398"/>
                            </Trigger>
                            <Trigger Property="IsPressed" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#0C261E"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter TargetName="Bd" Property="Opacity" Value="0.42"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Botao Acao Ambar (NVIDIA Heap) -->
        <Style TargetType="Button" x:Key="AmberBtn" BasedOn="{StaticResource BaseBtn}">
            <Setter Property="Background" Value="#302210"/>
            <Setter Property="BorderBrush" Value="#8F6324"/>
            <Setter Property="Foreground" Value="#FFE3AD"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd"
                                Background="{TemplateBinding Background}"
                                BorderBrush="{TemplateBinding BorderBrush}"
                                BorderThickness="1"
                                CornerRadius="7"
                                Padding="{TemplateBinding Padding}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#422F16"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FFBE4F"/>
                            </Trigger>
                            <Trigger Property="IsPressed" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#261B0C"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter TargetName="Bd" Property="Opacity" Value="0.42"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Botao Assinatura JOGAR (Sunset) -->
        <Style TargetType="Button" x:Key="PlayCtaBtn">
            <Setter Property="Background" Value="{StaticResource PlayCtaBrush}"/>
            <Setter Property="Foreground" Value="#FFFFFF"/>
            <Setter Property="FontFamily" Value="Bahnschrift, Segoe UI"/>
            <Setter Property="FontSize" Value="15.5"/>
            <Setter Property="FontWeight" Value="Bold"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd"
                                Background="{TemplateBinding Background}"
                                BorderBrush="#FF8AB5"
                                BorderThickness="1"
                                CornerRadius="8"
                                Padding="18,0">
                            <Border.Effect>
                                <DropShadowEffect Color="#FF2E88" BlurRadius="16" ShadowDepth="2" Direction="270" Opacity="0.34"/>
                            </Border.Effect>
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="{StaticResource PlayCtaHoverBrush}"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FFD29B"/>
                            </Trigger>
                            <Trigger Property="IsPressed" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="{StaticResource PlayCtaPressBrush}"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter TargetName="Bd" Property="Opacity" Value="0.45"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Botoes da Barra de Titulo Customizada -->
        <Style TargetType="Button" x:Key="TitleBarBtn">
            <Setter Property="Width" Value="42"/>
            <Setter Property="Height" Value="38"/>
            <Setter Property="Background" Value="Transparent"/>
            <Setter Property="Foreground" Value="#B9B0D4"/>
            <Setter Property="BorderThickness" Value="0"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="WindowChrome.IsHitTestVisibleInChrome" Value="True"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd" Background="{TemplateBinding Background}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#221C3A"/>
                                <Setter Property="Foreground" Value="#FFFFFF"/>
                            </Trigger>
                            <Trigger Property="IsPressed" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#2E254D"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <Style TargetType="Button" x:Key="TitleBarCloseBtn" BasedOn="{StaticResource TitleBarBtn}">
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd" Background="{TemplateBinding Background}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#D92D4E"/>
                                <Setter Property="Foreground" Value="#FFFFFF"/>
                            </Trigger>
                            <Trigger Property="IsPressed" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#B5203C"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- TextBox Dark Moderno -->
        <Style TargetType="TextBox">
            <Setter Property="Background" Value="#0C0A17"/>
            <Setter Property="Foreground" Value="#F5F2FF"/>
            <Setter Property="CaretBrush" Value="#FF3B9A"/>
            <Setter Property="SelectionBrush" Value="#66FF3B9A"/>
            <Setter Property="BorderBrush" Value="#322854"/>
            <Setter Property="BorderThickness" Value="1"/>
            <Setter Property="Padding" Value="10,0,10,0"/>
            <Setter Property="FontSize" Value="12.5"/>
            <Setter Property="VerticalContentAlignment" Value="Center"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="TextBox">
                        <Border x:Name="Bd"
                                Background="{TemplateBinding Background}"
                                BorderBrush="{TemplateBinding BorderBrush}"
                                BorderThickness="{TemplateBinding BorderThickness}"
                                CornerRadius="7"
                                SnapsToDevicePixels="True">
                            <ScrollViewer x:Name="PART_ContentHost" Margin="2,0" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#54428A"/>
                            </Trigger>
                            <Trigger Property="IsKeyboardFocused" Value="True">
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FF3B9A"/>
                                <Setter TargetName="Bd" Property="Background" Value="#100D1E"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter TargetName="Bd" Property="Opacity" Value="0.5"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- ComboBox Dark Customizado (Sem Chrome Branco do Windows) -->
        <Style TargetType="ComboBoxItem">
            <Setter Property="Foreground" Value="#EAE4FA"/>
            <Setter Property="Background" Value="Transparent"/>
            <Setter Property="Padding" Value="11,8"/>
            <Setter Property="FontSize" Value="12.5"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="ComboBoxItem">
                        <Border x:Name="Bd"
                                Background="{TemplateBinding Background}"
                                Padding="{TemplateBinding Padding}"
                                CornerRadius="5"
                                Margin="3,1.5">
                            <ContentPresenter VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsHighlighted" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#2A214A"/>
                                <Setter Property="Foreground" Value="#FFFFFF"/>
                            </Trigger>
                            <Trigger Property="IsSelected" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#381C4A"/>
                                <Setter Property="Foreground" Value="#FF9ECA"/>
                                <Setter Property="FontWeight" Value="SemiBold"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <Style TargetType="ComboBox">
            <Setter Property="Foreground" Value="#F5F2FF"/>
            <Setter Property="Background" Value="#0C0A17"/>
            <Setter Property="BorderBrush" Value="#322854"/>
            <Setter Property="BorderThickness" Value="1"/>
            <Setter Property="FontSize" Value="12.5"/>
            <Setter Property="Height" Value="36"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="ScrollViewer.CanContentScroll" Value="True"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="ComboBox">
                        <Grid>
                            <ToggleButton x:Name="ToggleButton"
                                          Focusable="False"
                                          IsChecked="{Binding Path=IsDropDownOpen, Mode=TwoWay, RelativeSource={RelativeSource TemplatedParent}}"
                                          ClickMode="Press">
                                <ToggleButton.Template>
                                    <ControlTemplate TargetType="ToggleButton">
                                        <Border x:Name="ToggleBd"
                                                Background="#0C0A17"
                                                BorderBrush="#322854"
                                                BorderThickness="1"
                                                CornerRadius="7">
                                            <Grid>
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="32"/>
                                                </Grid.ColumnDefinitions>
                                                <Path x:Name="Arrow" Grid.Column="1"
                                                      Data="M 0,0 L 4.5,4.5 L 9,0"
                                                      Stroke="#A89CC9" StrokeThickness="1.7"
                                                      StrokeStartLineCap="Round" StrokeEndLineCap="Round" StrokeLineJoin="Round"
                                                      HorizontalAlignment="Center" VerticalAlignment="Center"/>
                                            </Grid>
                                        </Border>
                                        <ControlTemplate.Triggers>
                                            <Trigger Property="IsMouseOver" Value="True">
                                                <Setter TargetName="ToggleBd" Property="BorderBrush" Value="#5C4896"/>
                                                <Setter TargetName="ToggleBd" Property="Background" Value="#120E21"/>
                                                <Setter TargetName="Arrow" Property="Stroke" Value="#FF6EB4"/>
                                            </Trigger>
                                            <Trigger Property="IsChecked" Value="True">
                                                <Setter TargetName="ToggleBd" Property="BorderBrush" Value="#FF3B9A"/>
                                                <Setter TargetName="Arrow" Property="Stroke" Value="#FF3B9A"/>
                                            </Trigger>
                                        </ControlTemplate.Triggers>
                                    </ControlTemplate>
                                </ToggleButton.Template>
                            </ToggleButton>

                            <ContentPresenter x:Name="ContentSite"
                                              IsHitTestVisible="False"
                                              Content="{TemplateBinding SelectionBoxItem}"
                                              ContentTemplate="{TemplateBinding SelectionBoxItemTemplate}"
                                              ContentTemplateSelector="{TemplateBinding ItemTemplateSelector}"
                                              Margin="12,0,34,0"
                                              VerticalAlignment="Center"
                                              HorizontalAlignment="Left"
                                              TextElement.Foreground="#F5F2FF"/>

                            <Popup x:Name="Popup"
                                   Placement="Bottom"
                                   VerticalOffset="4"
                                   IsOpen="{TemplateBinding IsDropDownOpen}"
                                   AllowsTransparency="True"
                                   Focusable="False"
                                   PopupAnimation="Fade">
                                <Grid x:Name="DropDown"
                                      SnapsToDevicePixels="True"
                                      MinWidth="{TemplateBinding ActualWidth}"
                                      MaxHeight="{TemplateBinding MaxDropDownHeight}">
                                    <Border Background="#161228"
                                            BorderBrush="#463775"
                                            BorderThickness="1"
                                            CornerRadius="8"
                                            Padding="2,4">
                                        <Border.Effect>
                                            <DropShadowEffect Color="#000000" BlurRadius="18" ShadowDepth="5" Opacity="0.55"/>
                                        </Border.Effect>
                                        <ScrollViewer VerticalScrollBarVisibility="Auto">
                                            <StackPanel IsItemsHost="True" KeyboardNavigation.DirectionalNavigation="Contained"/>
                                        </ScrollViewer>
                                    </Border>
                                </Grid>
                            </Popup>
                        </Grid>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Toggle Switch Moderno (CheckBox) -->
        <Style TargetType="CheckBox" x:Key="ToggleSwitch">
            <Setter Property="Foreground" Value="#F5F2FF"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="VerticalAlignment" Value="Center"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="CheckBox">
                        <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                            <Border x:Name="Track" Width="42" Height="23" CornerRadius="11.5"
                                    Background="#221C3A" BorderBrush="#3E3363" BorderThickness="1"
                                    VerticalAlignment="Center">
                                <Border x:Name="Thumb" Width="17" Height="17" CornerRadius="8.5"
                                        Background="#9B90B8" Margin="2,0,0,0" HorizontalAlignment="Left" VerticalAlignment="Center">
                                    <Border.Effect>
                                        <DropShadowEffect Color="#000000" BlurRadius="4" ShadowDepth="1" Opacity="0.35"/>
                                    </Border.Effect>
                                </Border>
                            </Border>
                            <ContentPresenter Margin="10,0,0,0" VerticalAlignment="Center" RecognizesAccessKey="True"/>
                        </StackPanel>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Track" Property="BorderBrush" Value="#6956A3"/>
                            </Trigger>
                            <Trigger Property="IsChecked" Value="True">
                                <Setter TargetName="Track" Property="Background" Value="{StaticResource ToggleOnBrush}"/>
                                <Setter TargetName="Track" Property="BorderBrush" Value="#FF7EB9"/>
                                <Setter TargetName="Thumb" Property="HorizontalAlignment" Value="Right"/>
                                <Setter TargetName="Thumb" Property="Margin" Value="0,0,2,0"/>
                                <Setter TargetName="Thumb" Property="Background" Value="#FFFFFF"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter Property="Opacity" Value="0.45"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Toggle Switch Compacto sem label (para linhas de configuracao com texto a esquerda) -->
        <Style TargetType="CheckBox" x:Key="ToggleSwitchOnly" BasedOn="{StaticResource ToggleSwitch}">
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="CheckBox">
                        <Border x:Name="Track" Width="44" Height="24" CornerRadius="12"
                                Background="#221C3A" BorderBrush="#3E3363" BorderThickness="1"
                                VerticalAlignment="Center">
                            <Border x:Name="Thumb" Width="18" Height="18" CornerRadius="9"
                                    Background="#9B90B8" Margin="2,0,0,0" HorizontalAlignment="Left" VerticalAlignment="Center">
                                <Border.Effect>
                                    <DropShadowEffect Color="#000000" BlurRadius="4" ShadowDepth="1" Opacity="0.35"/>
                                </Border.Effect>
                            </Border>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Track" Property="BorderBrush" Value="#6E5AA8"/>
                            </Trigger>
                            <Trigger Property="IsChecked" Value="True">
                                <Setter TargetName="Track" Property="Background" Value="{StaticResource ToggleOnBrush}"/>
                                <Setter TargetName="Track" Property="BorderBrush" Value="#FF85BE"/>
                                <Setter TargetName="Thumb" Property="HorizontalAlignment" Value="Right"/>
                                <Setter TargetName="Thumb" Property="Margin" Value="0,0,2,0"/>
                                <Setter TargetName="Thumb" Property="Background" Value="#FFFFFF"/>
                            </Trigger>
                            <Trigger Property="IsEnabled" Value="False">
                                <Setter Property="Opacity" Value="0.45"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- RadioButton de Navegacao da Sidebar -->
        <Style TargetType="RadioButton" x:Key="SidebarNavBtn">
            <Setter Property="Foreground" Value="#B4AACD"/>
            <Setter Property="Background" Value="Transparent"/>
            <Setter Property="BorderBrush" Value="Transparent"/>
            <Setter Property="FontSize" Value="13"/>
            <Setter Property="FontWeight" Value="SemiBold"/>
            <Setter Property="Height" Value="42"/>
            <Setter Property="Margin" Value="0,0,0,4"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="RadioButton">
                        <Border x:Name="Bd" Background="{TemplateBinding Background}"
                                BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="1"
                                CornerRadius="8" Padding="10,0,12,0">
                            <Grid>
                                <Grid.ColumnDefinitions>
                                    <ColumnDefinition Width="4"/>
                                    <ColumnDefinition Width="*"/>
                                </Grid.ColumnDefinitions>
                                <Border x:Name="ActiveBar" Grid.Column="0" Width="3" Height="20" CornerRadius="1.5"
                                        Background="Transparent" HorizontalAlignment="Left" VerticalAlignment="Center"/>
                                <ContentPresenter Grid.Column="1" Margin="8,0,0,0" HorizontalAlignment="Stretch" VerticalAlignment="Center"/>
                            </Grid>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#1A1530"/>
                                <Setter Property="Foreground" Value="#F5F2FF"/>
                            </Trigger>
                            <Trigger Property="IsChecked" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#221A3D"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#43326F"/>
                                <Setter TargetName="ActiveBar" Property="Background" Value="#FF3B9A"/>
                                <Setter Property="Foreground" Value="#FFFFFF"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- RadioButton Card de Selecao de Console (Wizard Etapa 5) -->
        <Style TargetType="RadioButton" x:Key="ConsoleCardRadio">
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="RadioButton">
                        <Border x:Name="CardBd" Background="#120F22" BorderBrush="#2E264D" BorderThickness="1.5"
                                CornerRadius="9" Padding="14,12">
                            <Grid>
                                <Grid.ColumnDefinitions>
                                    <ColumnDefinition Width="Auto"/>
                                    <ColumnDefinition Width="*"/>
                                </Grid.ColumnDefinitions>
                                <Border x:Name="RadioOuter" Grid.Column="0" Width="18" Height="18" CornerRadius="9"
                                        BorderBrush="#5B4D85" BorderThickness="1.5" VerticalAlignment="Top" Margin="0,2,12,0">
                                    <Ellipse x:Name="RadioInner" Width="8" Height="8" Fill="Transparent"/>
                                </Border>
                                <StackPanel Grid.Column="1">
                                    <TextBlock Text="{TemplateBinding Content}" FontSize="13.5" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                    <TextBlock Text="{TemplateBinding Tag}" FontSize="11.5" Foreground="#A297BF" TextWrapping="Wrap" Margin="0,3,0,0"/>
                                </StackPanel>
                            </Grid>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="CardBd" Property="Background" Value="#191430"/>
                                <Setter TargetName="CardBd" Property="BorderBrush" Value="#5C4994"/>
                            </Trigger>
                            <Trigger Property="IsChecked" Value="True">
                                <Setter TargetName="CardBd" Property="Background" Value="#23173D"/>
                                <Setter TargetName="CardBd" Property="BorderBrush" Value="#FF3B9A"/>
                                <Setter TargetName="RadioOuter" Property="BorderBrush" Value="#FF3B9A"/>
                                <Setter TargetName="RadioInner" Property="Fill" Value="#FF3B9A"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- ProgressBar Sunset Gradient (Wizard) -->
        <Style TargetType="ProgressBar" x:Key="SunsetProgressBar">
            <Setter Property="Height" Value="6"/>
            <Setter Property="Background" Value="#221C3A"/>
            <Setter Property="Foreground" Value="{StaticResource SunsetRimGradient}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="ProgressBar">
                        <Grid x:Name="TemplateRoot">
                            <Border x:Name="PART_Track" Background="{TemplateBinding Background}" CornerRadius="3"/>
                            <Border x:Name="PART_Indicator" Background="{TemplateBinding Foreground}" CornerRadius="3" HorizontalAlignment="Left"/>
                        </Grid>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Sub-abas Segmentadas (Controles) -->
        <Style TargetType="RadioButton" x:Key="SubTabPill">
            <Setter Property="Foreground" Value="#A89DC4"/>
            <Setter Property="Background" Value="Transparent"/>
            <Setter Property="BorderBrush" Value="Transparent"/>
            <Setter Property="FontSize" Value="12"/>
            <Setter Property="FontWeight" Value="SemiBold"/>
            <Setter Property="Padding" Value="14,6"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="RadioButton">
                        <Border x:Name="Bd" Background="{TemplateBinding Background}" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="1" CornerRadius="6" Padding="{TemplateBinding Padding}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#1E1838"/>
                                <Setter Property="Foreground" Value="#F5F2FF"/>
                            </Trigger>
                            <Trigger Property="IsChecked" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#2B1F4E"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FF3B9A"/>
                                <Setter Property="Foreground" Value="#FFFFFF"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Slider Dark Sunset -->
        <Style TargetType="Slider" x:Key="SunsetSlider">
            <Setter Property="Height" Value="22"/>
            <Setter Property="IsMoveToPointEnabled" Value="True"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Slider">
                        <Grid VerticalAlignment="Center">
                            <Border Height="5" CornerRadius="2.5" Background="#251E40" VerticalAlignment="Center"/>
                            <Track x:Name="PART_Track">
                                <Track.DecreaseRepeatButton>
                                    <RepeatButton Command="Slider.DecreaseLarge" Focusable="False">
                                        <RepeatButton.Template>
                                            <ControlTemplate TargetType="RepeatButton">
                                                <Border Height="5" CornerRadius="2.5" Background="{StaticResource ToggleOnBrush}" VerticalAlignment="Center"/>
                                            </ControlTemplate>
                                        </RepeatButton.Template>
                                    </RepeatButton>
                                </Track.DecreaseRepeatButton>
                                <Track.IncreaseRepeatButton>
                                    <RepeatButton Command="Slider.IncreaseLarge" Focusable="False">
                                        <RepeatButton.Template>
                                            <ControlTemplate TargetType="RepeatButton">
                                                <Border Height="5" Background="Transparent"/>
                                            </ControlTemplate>
                                        </RepeatButton.Template>
                                    </RepeatButton>
                                </Track.IncreaseRepeatButton>
                                <Track.Thumb>
                                    <Thumb>
                                        <Thumb.Template>
                                            <ControlTemplate TargetType="Thumb">
                                                <Border x:Name="ThumbCircle" Width="15" Height="15" CornerRadius="7.5"
                                                        Background="#FFFFFF" BorderBrush="#FF3B9A" BorderThickness="2">
                                                    <Border.Effect>
                                                        <DropShadowEffect Color="#FF3B9A" BlurRadius="8" ShadowDepth="0" Opacity="0.45"/>
                                                    </Border.Effect>
                                                </Border>
                                                <ControlTemplate.Triggers>
                                                    <Trigger Property="IsMouseOver" Value="True">
                                                        <Setter TargetName="ThumbCircle" Property="BorderBrush" Value="#FF85C0"/>
                                                        <Setter TargetName="ThumbCircle" Property="Width" Value="17"/>
                                                        <Setter TargetName="ThumbCircle" Property="Height" Value="17"/>
                                                        <Setter TargetName="ThumbCircle" Property="CornerRadius" Value="8.5"/>
                                                    </Trigger>
                                                </ControlTemplate.Triggers>
                                            </ControlTemplate>
                                        </Thumb.Template>
                                    </Thumb>
                                </Track.Thumb>
                            </Track>
                        </Grid>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Botao Keycap para Rebind de Teclas -->
        <Style TargetType="Button" x:Key="KeycapBtn">
            <Setter Property="Background" Value="#110E22"/>
            <Setter Property="Foreground" Value="#F5F2FF"/>
            <Setter Property="BorderBrush" Value="#3E3266"/>
            <Setter Property="BorderThickness" Value="1,1,1,2"/>
            <Setter Property="FontFamily" Value="Cascadia Mono, Consolas"/>
            <Setter Property="FontSize" Value="11.5"/>
            <Setter Property="FontWeight" Value="SemiBold"/>
            <Setter Property="Height" Value="28"/>
            <Setter Property="MinWidth" Value="96"/>
            <Setter Property="Padding" Value="10,0"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd" Background="{TemplateBinding Background}"
                                BorderBrush="{TemplateBinding BorderBrush}"
                                BorderThickness="{TemplateBinding BorderThickness}"
                                CornerRadius="6" Padding="{TemplateBinding Padding}">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#211A3D"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#FF4D9E"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>

        <!-- Botao Limpar Tecla (x) -->
        <Style TargetType="Button" x:Key="KeyClearBtn">
            <Setter Property="Width" Value="24"/>
            <Setter Property="Height" Value="28"/>
            <Setter Property="Background" Value="Transparent"/>
            <Setter Property="Foreground" Value="#7A6E9E"/>
            <Setter Property="BorderBrush" Value="Transparent"/>
            <Setter Property="BorderThickness" Value="1"/>
            <Setter Property="FontSize" Value="12"/>
            <Setter Property="FontWeight" Value="Bold"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
            <Setter Property="Template">
                <Setter.Value>
                    <ControlTemplate TargetType="Button">
                        <Border x:Name="Bd" Background="{TemplateBinding Background}" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="1" CornerRadius="5">
                            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                        </Border>
                        <ControlTemplate.Triggers>
                            <Trigger Property="IsMouseOver" Value="True">
                                <Setter TargetName="Bd" Property="Background" Value="#2E1626"/>
                                <Setter TargetName="Bd" Property="BorderBrush" Value="#7A2D4F"/>
                                <Setter Property="Foreground" Value="#FF6B8B"/>
                            </Trigger>
                        </ControlTemplate.Triggers>
                    </ControlTemplate>
                </Setter.Value>
            </Setter>
        </Style>
    </Window.Resources>

    <!-- Container Raiz com Borda Externa Fina e Linha Superior Sunset -->
    <Border x:Name="RootContainer" Background="{StaticResource BgRoot}" BorderBrush="#2E254D" BorderThickness="1">
        <Grid>
            <Grid.RowDefinitions>
                <RowDefinition Height="2"/>
                <RowDefinition Height="40"/>
                <RowDefinition Height="*"/>
            </Grid.RowDefinitions>

            <!-- Faixa de assinatura Sunset no topo (2px) -->
            <Rectangle Grid.Row="0" Fill="{StaticResource SunsetRimGradient}"/>

            <!-- Barra de Titulo Customizada (Arrastavel via WindowChrome) -->
            <Grid Grid.Row="1" Background="#0C0A17">
                <Grid.ColumnDefinitions>
                    <ColumnDefinition Width="*"/>
                    <ColumnDefinition Width="Auto"/>
                </Grid.ColumnDefinitions>

                <StackPanel Grid.Column="0" Orientation="Horizontal" VerticalAlignment="Center" Margin="14,0,0,0">
                    <Image x:Name="ImgTitleBarIcon" Width="18" Height="18" RenderOptions.BitmapScalingMode="HighQuality" Margin="0,0,9,0"/>
                    <TextBlock x:Name="TxtTitleBarLabel" Text="CAIPIRINHA" FontFamily="Bahnschrift, Segoe UI" FontSize="12.5" FontWeight="SemiBold" Foreground="#F2EEFF" VerticalAlignment="Center"/>
                    <TextBlock Text="·" Foreground="#5E5282" FontSize="13" Margin="8,0" VerticalAlignment="Center"/>
                    <TextBlock Text="Caipirinha Launcher" FontSize="11.5" Foreground="#9A8FB8" VerticalAlignment="Center"/>
                </StackPanel>

                <StackPanel Grid.Column="1" Orientation="Horizontal" VerticalAlignment="Center">
                    <Button x:Name="BtnMusic" Style="{StaticResource TitleBarBtn}" ToolTip="Música: clique para desligar">
                        <Path x:Name="PathMusicIcon" Data="M 1,4.5 L 3.5,4.5 L 6.5,1.5 L 6.5,10.5 L 3.5,7.5 L 1,7.5 Z" Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=Button}}" StrokeThickness="1.3" StrokeLineJoin="Round" StrokeStartLineCap="Round" StrokeEndLineCap="Round" Width="14" Height="12"/>
                    </Button>
                    <Button x:Name="BtnWinMin" Style="{StaticResource TitleBarBtn}" ToolTip="Minimizar">
                        <Path Data="M 1,6 L 11,6" Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=Button}}" StrokeThickness="1.4" Width="12" Height="12"/>
                    </Button>
                    <Button x:Name="BtnWinMax" Style="{StaticResource TitleBarBtn}" ToolTip="Maximizar / Restaurar">
                        <Path x:Name="PathWinMaxIcon" Data="M 1.5,1.5 L 10.5,1.5 L 10.5,10.5 L 1.5,10.5 Z" Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=Button}}" StrokeThickness="1.3" Width="12" Height="12"/>
                    </Button>
                    <Button x:Name="BtnWinClose" Style="{StaticResource TitleBarCloseBtn}" ToolTip="Fechar">
                        <Path Data="M 2,2 L 10,10 M 10,2 L 2,10" Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=Button}}" StrokeThickness="1.4" StrokeStartLineCap="Round" StrokeEndLineCap="Round" Width="12" Height="12"/>
                    </Button>
                </StackPanel>

                <Border Grid.ColumnSpan="2" VerticalAlignment="Bottom" Height="1" Background="#221C3A"/>
            </Grid>

            <!-- Corpo Principal: Sidebar Esquerda + Workspace Direita -->
            <Grid Grid.Row="2">
                <Grid.ColumnDefinitions>
                    <ColumnDefinition Width="236"/>
                    <ColumnDefinition Width="*"/>
                </Grid.ColumnDefinitions>

                <!-- ========================================================== -->
                <!-- SIDEBAR RAIL (NAVEGACAO + TELEMETRIA + MODO)               -->
                <!-- ========================================================== -->
                <Border Grid.Column="0" Background="{StaticResource BgSidebar}" BorderBrush="#241D3D" BorderThickness="0,0,1,0">
                    <Grid Margin="14,16,14,14">
                        <Grid.RowDefinitions>
                            <RowDefinition Height="*"/>
                            <RowDefinition Height="Auto"/>
                            <RowDefinition Height="Auto"/>
                        </Grid.RowDefinitions>

                        <!-- Navegacao Modo Avancado -->
                        <StackPanel x:Name="NavAdvancedPanel" Grid.Row="0" Visibility="Visible">
                            <TextBlock Text="NAVEGAÇÃO" FontFamily="Bahnschrift, Segoe UI" FontSize="10.5" FontWeight="SemiBold" Foreground="#7E72A3" Margin="10,0,0,10"/>

                            <RadioButton x:Name="NavTab0" GroupName="MainNav" Style="{StaticResource SidebarNavBtn}" IsChecked="True">
                                <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                    <Path Data="M 2,4 C 2,3.1 2.7,2.5 3.5,2.5 L 7.2,2.5 L 8.7,4.2 L 13.5,4.2 C 14.3,4.2 15,4.9 15,5.7 L 15,12.5 C 15,13.3 14.3,14 13.5,14 L 3.5,14 C 2.7,14 2,13.3 2,12.5 Z"
                                          Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=RadioButton}}" StrokeThickness="1.4" StrokeLineJoin="Round" Width="16" Height="16" Margin="0,0,10,0"/>
                                    <TextBlock Text="Jogar e Pastas" VerticalAlignment="Center"/>
                                </StackPanel>
                            </RadioButton>

                            <RadioButton x:Name="NavTab1" GroupName="MainNav" Style="{StaticResource SidebarNavBtn}">
                                <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                    <Path Data="M 9.2,1.5 L 3.2,9 L 8,9 L 6.8,14.5 L 12.8,7 L 8,7 Z"
                                          Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=RadioButton}}" StrokeThickness="1.4" StrokeLineJoin="Round" Width="16" Height="16" Margin="0,0,10,0"/>
                                    <TextBlock Text="Desempenho" VerticalAlignment="Center"/>
                                </StackPanel>
                            </RadioButton>

                            <RadioButton x:Name="NavTab2" GroupName="MainNav" Style="{StaticResource SidebarNavBtn}">
                                <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                    <Path Data="M 3.2,5.2 C 2.1,5.2 1.4,6.4 1.5,8.0 L 2.2,11.6 C 2.4,12.7 3.3,13.2 4.2,12.5 L 5.8,11 L 10.2,11 L 11.8,12.5 C 12.7,13.2 13.6,12.7 13.8,11.6 L 14.5,8.0 C 14.6,6.4 13.9,5.2 12.8,5.2 Z M 5.0,6.9 L 5.0,9.3 M 3.8,8.1 L 6.2,8.1 M 10.5,7.4 L 10.5,7.6 M 11.9,8.7 L 11.9,8.9"
                                          Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=RadioButton}}" StrokeThickness="1.35" StrokeStartLineCap="Round" StrokeEndLineCap="Round" StrokeLineJoin="Round" Width="16" Height="16" Margin="0,0,10,0"/>
                                    <TextBlock Text="Controles" VerticalAlignment="Center"/>
                                </StackPanel>
                            </RadioButton>

                            <RadioButton x:Name="NavTab3" GroupName="MainNav" Style="{StaticResource SidebarNavBtn}">
                                <Grid>
                                    <Grid.ColumnDefinitions>
                                        <ColumnDefinition Width="Auto"/>
                                        <ColumnDefinition Width="*"/>
                                        <ColumnDefinition Width="Auto"/>
                                    </Grid.ColumnDefinitions>
                                    <Path Grid.Column="0"
                                          Data="M 5,5 L 11,5 L 11,11 L 5,11 Z M 6.5,2 L 6.5,4.5 M 9.5,2 L 9.5,4.5 M 6.5,11.5 L 6.5,14 M 9.5,11.5 L 9.5,14 M 2,6.5 L 4.5,6.5 M 2,9.5 L 4.5,9.5 M 11.5,6.5 L 14,6.5 M 11.5,9.5 L 14,9.5"
                                          Stroke="{Binding Foreground, RelativeSource={RelativeSource AncestorType=RadioButton}}" StrokeThickness="1.35" StrokeStartLineCap="Round" StrokeEndLineCap="Round" Width="16" Height="16" Margin="0,0,10,0" VerticalAlignment="Center"/>
                                    <TextBlock Grid.Column="1" Text="Build PGO" VerticalAlignment="Center"/>
                                </Grid>
                            </RadioButton>
                        </StackPanel>

                        <!-- Stepper Vertical Modo Simples (Assistente de 6 etapas) -->
                        <StackPanel x:Name="NavWizardPanel" Grid.Row="0" Visibility="Collapsed">
                            <TextBlock Text="ASSISTENTE DE CONFIGURAÇÃO" FontFamily="Bahnschrift, Segoe UI" FontSize="10.5" FontWeight="SemiBold" Foreground="#7E72A3" Margin="6,0,0,12"/>

                            <Border x:Name="WizNavRow1" CornerRadius="8" Padding="8,8" Margin="0,0,0,5" Background="#221A3D" BorderBrush="#43326F" BorderThickness="1">
                                <StackPanel Orientation="Horizontal">
                                    <Border x:Name="WizNavDot1" Width="22" Height="22" CornerRadius="11" Background="#FF3B9A" Margin="0,0,10,0">
                                        <TextBlock x:Name="WizNavNum1" Text="1" FontSize="11.5" FontWeight="Bold" Foreground="#FFFFFF" HorizontalAlignment="Center" VerticalAlignment="Center"/>
                                    </Border>
                                    <TextBlock x:Name="WizNavTxt1" Text="Pasta do Jogo" FontSize="12.5" FontWeight="SemiBold" Foreground="#FFFFFF" VerticalAlignment="Center"/>
                                </StackPanel>
                            </Border>

                            <Border x:Name="WizNavRow2" CornerRadius="8" Padding="8,8" Margin="0,0,0,5" Background="Transparent" BorderBrush="Transparent" BorderThickness="1">
                                <StackPanel Orientation="Horizontal">
                                    <Border x:Name="WizNavDot2" Width="22" Height="22" CornerRadius="11" Background="#1D1733" BorderBrush="#3A305E" BorderThickness="1" Margin="0,0,10,0">
                                        <TextBlock x:Name="WizNavNum2" Text="2" FontSize="11.5" FontWeight="SemiBold" Foreground="#9A8FB8" HorizontalAlignment="Center" VerticalAlignment="Center"/>
                                    </Border>
                                    <TextBlock x:Name="WizNavTxt2" Text="Versão Anterior" FontSize="12.5" Foreground="#A59AC2" VerticalAlignment="Center"/>
                                </StackPanel>
                            </Border>

                            <Border x:Name="WizNavRow3" CornerRadius="8" Padding="8,8" Margin="0,0,0,5" Background="Transparent" BorderBrush="Transparent" BorderThickness="1">
                                <StackPanel Orientation="Horizontal">
                                    <Border x:Name="WizNavDot3" Width="22" Height="22" CornerRadius="11" Background="#1D1733" BorderBrush="#3A305E" BorderThickness="1" Margin="0,0,10,0">
                                        <TextBlock x:Name="WizNavNum3" Text="3" FontSize="11.5" FontWeight="SemiBold" Foreground="#9A8FB8" HorizontalAlignment="Center" VerticalAlignment="Center"/>
                                    </Border>
                                    <TextBlock x:Name="WizNavTxt3" Text="Pré-aquecimento" FontSize="12.5" Foreground="#A59AC2" VerticalAlignment="Center"/>
                                </StackPanel>
                            </Border>

                            <Border x:Name="WizNavRow4" CornerRadius="8" Padding="8,8" Margin="0,0,0,5" Background="Transparent" BorderBrush="Transparent" BorderThickness="1">
                                <StackPanel Orientation="Horizontal">
                                    <Border x:Name="WizNavDot4" Width="22" Height="22" CornerRadius="11" Background="#1D1733" BorderBrush="#3A305E" BorderThickness="1" Margin="0,0,10,0">
                                        <TextBlock x:Name="WizNavNum4" Text="4" FontSize="11.5" FontWeight="SemiBold" Foreground="#9A8FB8" HorizontalAlignment="Center" VerticalAlignment="Center"/>
                                    </Border>
                                    <TextBlock x:Name="WizNavTxt4" Text="Pipelines" FontSize="12.5" Foreground="#A59AC2" VerticalAlignment="Center"/>
                                </StackPanel>
                            </Border>

                            <Border x:Name="WizNavRow5" CornerRadius="8" Padding="8,8" Margin="0,0,0,5" Background="Transparent" BorderBrush="Transparent" BorderThickness="1">
                                <StackPanel Orientation="Horizontal">
                                    <Border x:Name="WizNavDot5" Width="22" Height="22" CornerRadius="11" Background="#1D1733" BorderBrush="#3A305E" BorderThickness="1" Margin="0,0,10,0">
                                        <TextBlock x:Name="WizNavNum5" Text="5" FontSize="11.5" FontWeight="SemiBold" Foreground="#9A8FB8" HorizontalAlignment="Center" VerticalAlignment="Center"/>
                                    </Border>
                                    <TextBlock x:Name="WizNavTxt5" Text="Build PGO" FontSize="12.5" Foreground="#A59AC2" VerticalAlignment="Center"/>
                                </StackPanel>
                            </Border>

                            <Border x:Name="WizNavRow6" CornerRadius="8" Padding="8,8" Margin="0,0,0,5" Background="Transparent" BorderBrush="Transparent" BorderThickness="1">
                                <StackPanel Orientation="Horizontal">
                                    <Border x:Name="WizNavDot6" Width="22" Height="22" CornerRadius="11" Background="#1D1733" BorderBrush="#3A305E" BorderThickness="1" Margin="0,0,10,0">
                                        <TextBlock x:Name="WizNavNum6" Text="6" FontSize="11.5" FontWeight="SemiBold" Foreground="#9A8FB8" HorizontalAlignment="Center" VerticalAlignment="Center"/>
                                    </Border>
                                    <TextBlock x:Name="WizNavTxt6" Text="Pronto para Jogar" FontSize="12.5" Foreground="#A59AC2" VerticalAlignment="Center"/>
                                </StackPanel>
                            </Border>
                        </StackPanel>

                        <!-- Telemetria de Hardware na Sidebar -->
                        <Border Grid.Row="1" Background="#151126" BorderBrush="#292145" BorderThickness="1" CornerRadius="10" Padding="12,11" Margin="0,10,0,10">
                            <StackPanel>
                                <Grid Margin="0,0,0,8">
                                    <Grid.ColumnDefinitions>
                                        <ColumnDefinition Width="*"/>
                                        <ColumnDefinition Width="Auto"/>
                                    </Grid.ColumnDefinitions>
                                    <TextBlock Text="HARDWARE" FontFamily="Bahnschrift, Segoe UI" FontSize="10" FontWeight="SemiBold" Foreground="#8377A8" VerticalAlignment="Center"/>
                                    <StackPanel Grid.Column="1" Orientation="Horizontal" VerticalAlignment="Center">
                                        <Ellipse x:Name="DotSideGameState" Width="7" Height="7" Fill="#FFBE4F" Margin="0,0,5,0" VerticalAlignment="Center"/>
                                        <TextBlock x:Name="TxtSideGameState" Text="Configurar" FontSize="10.5" FontWeight="SemiBold" Foreground="#FFBE4F"/>
                                    </StackPanel>
                                </Grid>

                                <TextBlock x:Name="TxtSideGpu" Text="Detectando GPU..." FontFamily="Cascadia Mono, Consolas" FontSize="11" Foreground="#F0ECFF" TextTrimming="CharacterEllipsis" Margin="0,0,0,5"/>
                                <TextBlock x:Name="TxtSideVramBuild" Text="VRAM · Build" FontFamily="Cascadia Mono, Consolas" FontSize="10.5" Foreground="#A69BC4" TextTrimming="CharacterEllipsis" Margin="0,0,0,5"/>
                                <Border Height="1" Background="#251E3F" Margin="0,3,0,7"/>
                                <TextBlock x:Name="TxtSideDrive" Text="Cache: verificando disco..." FontFamily="Cascadia Mono, Consolas" FontSize="10.5" Foreground="#5CC4FF" TextTrimming="CharacterEllipsis"/>
                            </StackPanel>
                        </Border>

                        <!-- Alternador Modo Simples / Avancado -->
                        <Button x:Name="BtnToggleMode" Grid.Row="2" Style="{StaticResource AccentBtn}" Height="38" Padding="12,0" HorizontalContentAlignment="Center">
                            <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                <Path Data="M 2,5 L 14,5 M 11,2 L 14,5 L 11,8 M 14,11 L 2,11 M 5,8 L 2,11 L 5,14"
                                      Stroke="#FF72B6" StrokeThickness="1.4" StrokeStartLineCap="Round" StrokeEndLineCap="Round" StrokeLineJoin="Round"
                                      Width="15" Height="15" Margin="0,0,8,0"/>
                                <TextBlock x:Name="TxtToggleModeLabel" Text="Modo Simples" FontSize="12.5" FontWeight="SemiBold" VerticalAlignment="Center"/>
                            </StackPanel>
                        </Button>
                    </Grid>
                </Border>

                <!-- ========================================================== -->
                <!-- WORKSPACE PRINCIPAL (BANNER HERO + CONTEUDO + RODAPE)      -->
                <!-- ========================================================== -->
                <Grid Grid.Column="1" Background="{StaticResource BgWorkspace}">
                    <Grid.RowDefinitions>
                        <RowDefinition Height="144"/>
                        <RowDefinition Height="*"/>
                        <RowDefinition Height="64"/>
                    </Grid.RowDefinitions>

                    <!-- HERO BANNER TEMATICO -->
                    <Grid Grid.Row="0" ClipToBounds="True">
                        <!-- Imagem de fundo (carregada em runtime com fallback de gradiente) -->
                        <Border Background="{StaticResource BannerFallbackBrush}">
                            <Border x:Name="BannerImageHost">
                                <Border.Background>
                                    <ImageBrush x:Name="HeroBannerBrush" Stretch="UniformToFill" AlignmentX="Right" AlignmentY="Bottom"/>
                                </Border.Background>
                            </Border>
                        </Border>

                        <!-- Scrim horizontal para alto contraste a esquerda -->
                        <Rectangle>
                            <Rectangle.Fill>
                                <LinearGradientBrush StartPoint="0,0.5" EndPoint="1,0.5">
                                    <GradientStop Color="#EE0E0C1A" Offset="0.00"/>
                                    <GradientStop Color="#C40E0C1A" Offset="0.38"/>
                                    <GradientStop Color="#380E0C1A" Offset="0.68"/>
                                    <GradientStop Color="#140E0C1A" Offset="1.00"/>
                                </LinearGradientBrush>
                            </Rectangle.Fill>
                        </Rectangle>

                        <!-- Fade suave para o fundo da workspace na base -->
                        <Rectangle>
                            <Rectangle.Fill>
                                <LinearGradientBrush StartPoint="0.5,0" EndPoint="0.5,1">
                                    <GradientStop Color="#000E0C1A" Offset="0.52"/>
                                    <GradientStop Color="#BD0E0C1A" Offset="0.88"/>
                                    <GradientStop Color="#FF0E0C1A" Offset="1.00"/>
                                </LinearGradientBrush>
                            </Rectangle.Fill>
                        </Rectangle>

                        <!-- Conteudo do Hero Banner -->
                        <Grid Margin="22,12,20,14">
                            <Grid.ColumnDefinitions>
                                <ColumnDefinition Width="Auto"/>
                                <ColumnDefinition Width="*"/>
                                <ColumnDefinition Width="Auto"/>
                            </Grid.ColumnDefinitions>

                            <!-- Logo -->
                            <Border Grid.Column="0" Width="82" Height="70" VerticalAlignment="Center" Margin="0,0,16,0">
                                <Image x:Name="ImgHeroLogo" Stretch="Uniform" RenderOptions.BitmapScalingMode="HighQuality">
                                    <Image.Effect>
                                        <DropShadowEffect Color="#000000" BlurRadius="14" ShadowDepth="2" Opacity="0.75"/>
                                    </Image.Effect>
                                </Image>
                            </Border>

                            <!-- Titulo + Hardware Summary -->
                            <StackPanel Grid.Column="1" VerticalAlignment="Center" Margin="0,0,14,0">
                                <TextBlock x:Name="TxtHeaderTitle" Text="Caipirinha"
                                           FontFamily="Bahnschrift, Segoe UI" FontSize="27" FontWeight="Bold" Foreground="#FFFFFF"
                                           TextTrimming="CharacterEllipsis">
                                    <TextBlock.Effect>
                                        <DropShadowEffect Color="#000000" BlurRadius="10" ShadowDepth="1" Opacity="0.7"/>
                                    </TextBlock.Effect>
                                </TextBlock>
                                <TextBlock x:Name="TxtGpuSummary" Text="Detectando GPU..."
                                           FontSize="12" Foreground="#E4DCF5" TextTrimming="CharacterEllipsis" Margin="0,4,0,0">
                                    <TextBlock.Effect>
                                        <DropShadowEffect Color="#000000" BlurRadius="6" ShadowDepth="1" Opacity="0.7"/>
                                    </TextBlock.Effect>
                                </TextBlock>
                            </StackPanel>

                            <!-- Pill de Status NVIDIA Heap (Topo direito para deixar o boulevard/carro livres abaixo) -->
                            <Border x:Name="BadgeNvHeap" Grid.Column="2"
                                    Background="#E62B1F10" BorderBrush="#C88B2E" BorderThickness="1"
                                    CornerRadius="16" Padding="12,5.5"
                                    VerticalAlignment="Top" Cursor="Hand"
                                    ToolTip="Status do NVIDIA Shader Heap (clique para aplicar se estiver pendente)">
                                <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                    <Ellipse x:Name="DotNvHeapBadge" Width="8" Height="8" Fill="#FFBE4F" Margin="0,0,8,0" VerticalAlignment="Center"/>
                                    <TextBlock x:Name="TxtNvHeapBadge" Text="NVIDIA Heap: Verificando..." FontSize="11.5" FontWeight="SemiBold" Foreground="#FFE1A8"/>
                                </StackPanel>
                            </Border>
                        </Grid>
                    </Grid>

                    <!-- ====================================================== -->
                    <!-- MODO SIMPLES (ASSISTENTE 5 ETAPAS)                     -->
                    <!-- ====================================================== -->
                    <Grid x:Name="PanelSimpleMode" Grid.Row="1" Margin="22,4,22,10" Visibility="Collapsed">
                        <Grid.RowDefinitions>
                            <RowDefinition Height="Auto"/>
                            <RowDefinition Height="*"/>
                        </Grid.RowDefinitions>

                        <!-- Cabecalho de progresso das etapas -->
                        <StackPanel Grid.Row="0" Margin="0,0,0,14">
                            <TextBlock x:Name="TxtWizStepLabel" Text="Etapa 1 de 6 - Pasta do Jogo"
                                       FontFamily="Bahnschrift, Segoe UI" FontSize="17" FontWeight="Bold" Foreground="#FFFFFF"/>
                            <ProgressBar x:Name="PbWizard" Style="{StaticResource SunsetProgressBar}" Minimum="0" Maximum="6" Value="1" Margin="0,8,0,0"/>
                        </StackPanel>

                        <ScrollViewer Grid.Row="1" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="0,0,6,0">
                            <Grid>
                                <!-- ETAPA 1: PASTA DO JOGO -->
                                <StackPanel x:Name="WizStep1" Visibility="Visible">
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,16" Margin="0,0,0,14">
                                        <StackPanel>
                                            <TextBlock Text="Pasta de instalação do jogo" FontSize="14" FontWeight="SemiBold" Foreground="#F5F2FF" Margin="0,0,0,4"/>
                                            <TextBlock Text="O launcher procura sozinho a pasta onde o jogo está instalado (game_scarlett_master.exe). Se não encontrar, ele pede para você escolher a pasta." FontSize="12" Foreground="#A79CC4" TextWrapping="Wrap" Margin="0,0,0,12"/>
                                            <Grid Margin="0,0,0,10">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <TextBox x:Name="TxtWizGameDir" Grid.Column="0" Height="36" FontFamily="Cascadia Mono, Consolas" FontSize="12" Margin="0,0,10,0" IsReadOnly="True"/>
                                                <Button x:Name="BtnWizBrowseGame" Grid.Column="1" Style="{StaticResource AccentBtn}" Content="Procurar Pasta..." MinWidth="136" Height="36"/>
                                            </Grid>
                                            <ProgressBar x:Name="PbWizSearch" Height="4" IsIndeterminate="False" Visibility="Collapsed" Margin="0,0,0,8" Foreground="#FF3B9A" Background="#221C3A" BorderThickness="0"/>
                                            <TextBlock x:Name="TxtWizGameStatus" Text="Nenhuma pasta selecionada ainda." FontSize="12" FontWeight="SemiBold" Foreground="#FFBE4F" TextWrapping="Wrap"/>
                                        </StackPanel>
                                    </Border>

                                    <Border Background="#131022" BorderBrush="#261F40" BorderThickness="1" CornerRadius="10" Padding="18,14">
                                        <StackPanel>
                                            <TextBlock Text="Pré-configurado automaticamente para você" FontSize="13" FontWeight="SemiBold" Foreground="#E5DFF7" Margin="0,0,0,10"/>
                                            <UniformGrid Columns="2">
                                                <StackPanel Margin="0,0,12,8">
                                                    <TextBlock Text="Renderizador nativo" FontSize="12.5" FontWeight="SemiBold" Foreground="#FF82BE"/>
                                                    <TextBlock Text="Gráficos escritos para o Direct3D 12 do PC: bem menos CPU por quadro. Precisa de uma NVIDIA RTX; nas outras placas o jogo usa o modo traduzido." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <StackPanel Margin="0,0,0,8">
                                                    <TextBlock Text="Menos engasgos" FontSize="12.5" FontWeight="SemiBold" Foreground="#3CE398"/>
                                                    <TextBlock Text="Texturas e pipelines são preparadas aqui, com o jogo fechado, antes da primeira vez." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <StackPanel Margin="0,0,12,0">
                                                    <TextBlock Text="DLSS / FSR Inteligente" FontSize="12.5" FontWeight="SemiBold" Foreground="#5CC4FF"/>
                                                    <TextBlock Text="Preset ajustado para a sua placa. Nas RTX 20 e 30, um mod incluído acelera o DLSS e o Ray Reconstruction (INT8); nas RTX 40 e 50 fica tudo original." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <StackPanel>
                                                    <TextBlock Text="Ajustado ao seu PC" FontSize="12.5" FontWeight="SemiBold" Foreground="#FFBE4F"/>
                                                    <TextBlock Text="Threads, VRAM, texturas e resolução escolhidas pela sua CPU, placa, RAM e monitor." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                            </UniformGrid>
                                        </StackPanel>
                                    </Border>
                                </StackPanel>

                                <!-- ETAPA 2: VERSÃO ANTERIOR (SAVE, SHADERS E CACHE) -->
                                <StackPanel x:Name="WizStep2" Visibility="Collapsed">
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="#342859" BorderThickness="1" CornerRadius="10" Padding="18,16">
                                        <StackPanel>
                                            <TextBlock Text="Recuperar o save e o que der da última versão" FontSize="14" FontWeight="SemiBold" Foreground="#F5F2FF" Margin="0,0,0,4"/>
                                            <TextBlock Text="Selecione a pasta da última versão que você usou. O launcher traz o seu save e as configurações do jogo e, se as texturas dela já estiverem prontas, oferece usar as mesmas. As pipelines do modo nativo são novas e são feitas na etapa 4." FontSize="12" Foreground="#A79CC4" TextWrapping="Wrap" Margin="0,0,0,14"/>
                                            <Button x:Name="BtnWizPickOldVersion" Style="{StaticResource AccentBtn}" Content="Selecionar pasta da última versão..." HorizontalAlignment="Left" Height="38" Padding="18,0"/>
                                            <ProgressBar x:Name="PbWizImport" Height="4" IsIndeterminate="False" Visibility="Collapsed" Margin="0,12,0,0" Foreground="#FF3B9A" Background="#221C3A" BorderThickness="0"/>
                                            <TextBlock x:Name="TxtWizCacheInfo" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#5CC4FF" TextWrapping="Wrap" Margin="0,10,0,0"/>
                                            <TextBlock x:Name="TxtWizSaveStatus" Text="" FontSize="11.5" Foreground="#3CE398" TextWrapping="Wrap" Margin="0,4,0,0"/>
                                        </StackPanel>
                                    </Border>
                                    <TextBlock Text="Nunca usou outra versão? Clique em 'Pular' no canto inferior direito." FontSize="12" Foreground="#9B90BA" Margin="2,10,0,0" TextWrapping="Wrap"/>
                                </StackPanel>

                                <!-- ETAPA 3: PRE-AQUECIMENTO DE TEXTURAS (AUTOMATICO) -->
                                <StackPanel x:Name="WizStep3" Visibility="Collapsed">
                                    <Border Background="#211A12" BorderBrush="#755320" BorderThickness="1" CornerRadius="10" Padding="18,16" Margin="0,0,0,14">
                                        <StackPanel>
                                            <TextBlock Text="Aviso" FontWeight="Bold" FontSize="14" Foreground="#FFBE4F"/>
                                            <TextBlock Text="Será feito o pré-aquecimento de texturas, é necessário 15 GB de espaço livre no disco escolhido abaixo para descompactar as texturas do jogo." FontSize="12.5" Foreground="#FFE1A8" TextWrapping="Wrap" Margin="0,6,0,0"/>
                                            <Grid Margin="0,12,0,0">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0" Margin="0,0,12,0" VerticalAlignment="Center">
                                                    <TextBlock Text="Onde as texturas ficam salvas:" FontSize="12" FontWeight="SemiBold" Foreground="#FFBE4F"/>
                                                    <TextBlock x:Name="TxtWizDsDir" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#FFE1A8" TextWrapping="Wrap" Margin="0,3,0,0"/>
                                                </StackPanel>
                                                <Button x:Name="BtnWizDsDir" Grid.Column="1" Style="{StaticResource AccentBtn}" Content="Trocar pasta..." MinWidth="130" Height="34" VerticalAlignment="Center"/>
                                            </Grid>
                                        </StackPanel>
                                    </Border>
                                    <Border Background="#11211E" BorderBrush="#235C49" BorderThickness="1" CornerRadius="10" Padding="18,16">
                                        <StackPanel>
                                            <TextBlock x:Name="TxtWizBcpackHeader" Text="Pré-aquecendo texturas..." FontWeight="Bold" FontSize="14" Foreground="#3CE398" TextWrapping="Wrap"/>
                                            <ProgressBar x:Name="PbWizPrewarm" Height="10" Minimum="0" Maximum="100" Value="0" Margin="0,12,0,8" Foreground="#3CE398" Background="#16302A" BorderThickness="0"/>
                                            <TextBlock x:Name="TxtWizBcpackStatus" Text="" FontSize="12" Foreground="#B5D9CD" TextWrapping="Wrap"/>
                                            <Button x:Name="BtnWizPrewarmRetry" Style="{StaticResource EmeraldBtn}" Content="Tentar novamente" HorizontalAlignment="Left" Height="34" Margin="0,12,0,0" Visibility="Collapsed"/>
                                        </StackPanel>
                                    </Border>
                                    <TextBlock Text="Quando terminar, o launcher avança sozinho para a próxima etapa." FontSize="12" Foreground="#9B90BA" Margin="2,10,0,0" TextWrapping="Wrap"/>
                                </StackPanel>

                                <!-- ETAPA 4: PIPELINES DO MODO NATIVO (COM O JOGO FECHADO) -->
                                <StackPanel x:Name="WizStep4" Visibility="Collapsed">
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,16" Margin="0,0,0,14">
                                        <StackPanel>
                                            <TextBlock Text="Preparar as pipelines com o jogo fechado" FontSize="14" FontWeight="SemiBold" Foreground="#F5F2FF" Margin="0,0,0,4"/>
                                            <TextBlock FontSize="12" Foreground="#A79CC4" TextWrapping="Wrap"
                                                       Text="As pipelines são os programas gráficos do jogo, compilados pelo driver da sua placa. Prontas de antemão, o jogo abre direto e não engasga compilando no meio da partida. É feito uma vez, e de novo quando o driver da placa for atualizado."/>
                                        </StackPanel>
                                    </Border>
                                    <Border Background="#11211E" BorderBrush="#235C49" BorderThickness="1" CornerRadius="10" Padding="18,16">
                                        <StackPanel>
                                            <TextBlock x:Name="TxtWizNativeHeader" Text="" FontWeight="Bold" FontSize="14" Foreground="#FFFFFF" TextWrapping="Wrap"/>
                                            <ProgressBar x:Name="PbWizNative" Height="10" Minimum="0" Maximum="100" Value="0" Margin="0,12,0,8" Foreground="#3CE398" Background="#16302A" BorderThickness="0"/>
                                            <TextBlock x:Name="TxtWizNativeStatus" Text="" FontSize="12" Foreground="#B5D9CD" TextWrapping="Wrap"/>
                                            <Button x:Name="BtnWizNative" Style="{StaticResource EmeraldBtn}" Content="Preparar agora" HorizontalAlignment="Left" Height="36" Padding="18,0" Margin="0,12,0,0" Visibility="Collapsed"/>
                                        </StackPanel>
                                    </Border>
                                    <TextBlock Text="A CPU trabalha no máximo durante a preparação, em prioridade baixa: dá para usar o PC para coisas leves. Quando terminar, o launcher avança sozinho." FontSize="12" Foreground="#9B90BA" Margin="2,10,0,0" TextWrapping="Wrap"/>
                                </StackPanel>

                                <!-- ETAPA 5: BUILD PGO OTIMIZADA -->
                                <StackPanel x:Name="WizStep5" Visibility="Collapsed">
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,16" Margin="0,0,0,12">
                                        <StackPanel>
                                            <TextBlock Text="Build PGO otimizada para o seu PC (opcional)" FontFamily="Bahnschrift, Segoe UI" FontWeight="Bold" FontSize="15" Foreground="#FFFFFF"/>
                                            <TextBlock FontSize="12.5" Foreground="#C4BBD9" TextWrapping="Wrap" Margin="0,8,0,0"
                                                       Text="Gera um executável do Caipi compilado sob medida para o SEU processador (PGO + AVX2 + LTO): mais FPS e menos engasgos causados pela CPU. Não é obrigatório para jogar."/>
                                            <TextBlock FontSize="12" Foreground="#A79CC4" TextWrapping="Wrap" Margin="0,10,0,0"
                                                       Text="Como funciona (tudo automático, sem janelas de terminal):&#x0a;1. Instala as ferramentas de compilação, se faltarem (Visual Studio Build Tools + Rust, cerca de 6 GB; pede permissão de Administrador uma vez).&#x0a;2. Se as pipelines ainda não foram compiladas, elas vêm primeiro: no modo nativo o launcher prepara sozinho (Etapa 4); no modo traduzido o jogo abre para compilá-las: carregue seu save, espere o mundo aparecer e feche o jogo.&#x0a;3. É gerada uma build de TESTE (perfilação) e o jogo abre com ela. Ela roda MAIS LENTA que o normal - isso é esperado, ela está medindo como o seu hardware se comporta.&#x0a;4. Jogue de 5 a 7 minutos nas áreas mais pesadas e feche o jogo. A build final otimizada é gerada e instalada sozinha."/>
                                            <Border Background="#11211E" BorderBrush="#235C49" BorderThickness="1" CornerRadius="7" Padding="11,8" Margin="0,12,0,0">
                                                <TextBlock Text="Dica: tenha um save na CIDADE antes de começar. As áreas mais pesadas geram um perfil melhor, e a build final fica mais rápida justamente onde o FPS mais cai." FontSize="12" Foreground="#3CE398" TextWrapping="Wrap"/>
                                            </Border>
                                            <TextBlock Text="Tempo total estimado: 30 a 60 minutos, dependendo da CPU e da internet." FontSize="11.5" Foreground="#9B90BA" Margin="0,8,0,0"/>
                                            <Button x:Name="BtnWizRunPgo" Style="{StaticResource EmeraldBtn}" Content="Gerar build PGO otimizada" HorizontalAlignment="Left" Height="40" Padding="22,0" Margin="0,14,0,0"/>
                                        </StackPanel>
                                    </Border>
                                    <Border x:Name="BoxWizPgoProgress" Background="#131022" BorderBrush="#342859" BorderThickness="1" CornerRadius="10" Padding="16,14" Visibility="Collapsed">
                                        <StackPanel>
                                            <TextBlock x:Name="TxtWizPgoStatus" Text="" FontWeight="SemiBold" FontSize="13" Foreground="#FFFFFF" TextWrapping="Wrap"/>
                                            <ProgressBar x:Name="PbWizPgo" Height="4" IsIndeterminate="True" Margin="0,8,0,6" Foreground="#FF3B9A" Background="#221C3A" BorderThickness="0"/>
                                            <TextBlock x:Name="TxtWizPgoDetail" Text="" FontSize="11.5" FontFamily="Cascadia Mono, Consolas" Foreground="#A69BC4" TextWrapping="Wrap"/>
                                        </StackPanel>
                                    </Border>
                                </StackPanel>

                                <!-- ETAPA 6: TUDO PRONTO + APOIO + CONSOLE + ATALHO -->
                                <StackPanel x:Name="WizStep6" Visibility="Collapsed">
                                    <Border Background="#112420" BorderBrush="#256B53" BorderThickness="1" CornerRadius="10" Padding="18,14" Margin="0,0,0,14">
                                        <StackPanel>
                                            <TextBlock Text="Tudo pronto para jogar!" FontFamily="Bahnschrift, Segoe UI" FontSize="17" FontWeight="Bold" Foreground="#3CE398"/>
                                            <TextBlock x:Name="TxtWizFinalSummary" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#D8F3E8" TextWrapping="Wrap" Margin="0,8,0,0"/>
                                        </StackPanel>
                                    </Border>

                                    <!-- Apoio ao autor -->
                                    <Border Background="#24122A" BorderBrush="#7A2B63" BorderThickness="1" CornerRadius="10" Padding="18,14" Margin="0,0,0,14">
                                        <Grid>
                                            <Grid.ColumnDefinitions>
                                                <ColumnDefinition Width="*"/>
                                                <ColumnDefinition Width="Auto"/>
                                            </Grid.ColumnDefinitions>
                                            <StackPanel Grid.Column="0" Margin="0,0,16,0" VerticalAlignment="Center">
                                                <TextBlock Text="&#x2665;  Gostou? Me dá uma força!" FontSize="14.5" FontWeight="Bold" Foreground="#FF82BE"/>
                                                <TextBlock Text="Passei muitas noites em claro para deixar o jogo rodando assim no seu PC. Se ele te ajudou e você puder apoiar, qualquer valor faz diferença. Obrigado de verdade!" FontSize="12" Foreground="#E3CFE0" TextWrapping="Wrap" Margin="0,4,0,0"/>
                                                <TextBlock x:Name="TxtWizSupportUrl" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#FF82BE" Cursor="Hand" TextDecorations="Underline" Margin="0,6,0,0" HorizontalAlignment="Left"/>
                                            </StackPanel>
                                            <Button x:Name="BtnWizSupport" Grid.Column="1" Style="{StaticResource AccentBtn}" Content="Apoiar" Height="38" MinWidth="124" VerticalAlignment="Center"/>
                                        </Grid>
                                    </Border>

                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,14" Margin="0,0,0,14">
                                        <StackPanel>
                                            <TextBlock Text="Modo de jogo" FontSize="13.5" FontWeight="SemiBold" Foreground="#FFFFFF" Margin="0,0,0,10"/>
                                            <Grid>
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="12"/>
                                                    <ColumnDefinition Width="*"/>
                                                </Grid.ColumnDefinitions>
                                                <Grid.RowDefinitions>
                                                    <RowDefinition Height="Auto"/>
                                                    <RowDefinition Height="12"/>
                                                    <RowDefinition Height="Auto"/>
                                                    <RowDefinition Height="12"/>
                                                    <RowDefinition Height="Auto"/>
                                                </Grid.RowDefinitions>
                                                <RadioButton x:Name="RbWizAuto" Grid.Row="0" Grid.Column="0" GroupName="WizConsole" Style="{StaticResource ConsoleCardRadio}"
                                                             Content="Modo Automático (Recomendado)" Tag="Ajusta CPU, VRAM, Ray Tracing na VRAM, texturas e densidade automaticamente para o seu PC."/>
                                                <RadioButton x:Name="RbWizSeriesS" Grid.Row="0" Grid.Column="2" GroupName="WizConsole" Style="{StaticResource ConsoleCardRadio}"
                                                             Content="Modo Series S" Tag="Melhor FPS e menor consumo de VRAM."/>
                                                <RadioButton x:Name="RbWizSeriesX" Grid.Row="2" Grid.Column="0" GroupName="WizConsole" Style="{StaticResource ConsoleCardRadio}"
                                                             Content="Modo Series X" Tag="Maior resolução e fidelidade visual."/>
                                                <RadioButton x:Name="RbWizPs5Pro" Grid.Row="2" Grid.Column="2" GroupName="WizConsole" Style="{StaticResource ConsoleCardRadio}"
                                                             Content="★ Preset PS5 Pro (60 FPS RTX)" Tag="Preset balanceado: DLSS Qualidade + RR, GI/Reflexos/Sombras High, Veículos Ultra, Volumétricos Medium."/>
                                                <RadioButton x:Name="RbWizPotato" Grid.Row="4" Grid.Column="0" Grid.ColumnSpan="3" GroupName="WizConsole" Style="{StaticResource ConsoleCardRadio}"
                                                             Content="Modo Batata (PC fraco)" Tag="Sem Ray Tracing, texturas e gráficos baixos, DLSS/FSR Desempenho e 720p. Iluminação mais simples."/>
                                            </Grid>
                                            <Border x:Name="BoxWizAutoDetails" Background="#131022" BorderBrush="#2E2550" BorderThickness="1" CornerRadius="8" Padding="12,10" Margin="0,10,0,0" Visibility="Collapsed">
                                                <StackPanel>
                                                    <TextBlock Text="Ajustes automáticos para o seu PC" FontSize="12" FontWeight="SemiBold" Foreground="#3CE398" Margin="0,0,0,4"/>
                                                    <TextBlock x:Name="TxtWizAutoDetails" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11" Foreground="#D4CCE8" TextWrapping="Wrap"/>
                                                </StackPanel>
                                            </Border>
                                            <TextBlock Text="Dá para ajustar tudo depois no menu F10 do jogo. Ao trocar de modo, o launcher devolve as opções que você tinha antes." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,10,0,0"/>
                                        </StackPanel>
                                    </Border>

                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,14" Margin="0,0,0,14">
                                        <StackPanel>
                                            <TextBlock Text="Controles de Teclado e Mouse" FontSize="13.5" FontWeight="SemiBold" Foreground="#FFFFFF" Margin="0,0,0,10"/>
                                            <Grid>
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="12"/>
                                                    <ColumnDefinition Width="*"/>
                                                </Grid.ColumnDefinitions>
                                                <RadioButton x:Name="RbWizCtrlCaipi" Grid.Column="0" GroupName="WizCtrlBackend" Style="{StaticResource ConsoleCardRadio}" IsChecked="True"
                                                             Content="Padrão (Atual)" Tag="Esquema atual do Caipi (controls.ini). Mantém seus atalhos e câmera exatamente como estavam."/>
                                                <RadioButton x:Name="RbWizCtrlPc" Grid.Column="2" GroupName="WizCtrlBackend" Style="{StaticResource ConsoleCardRadio}"
                                                             Content="Estilo PC" Tag="Configuração estilo PC (bindings.ini): W/S aceleram e freiam, mouse nos menus, ações nativas PC e F5/F6/F8."/>
                                            </Grid>
                                        </StackPanel>
                                    </Border>

                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,14">
                                        <Grid>
                                            <Grid.ColumnDefinitions>
                                                <ColumnDefinition Width="*"/>
                                                <ColumnDefinition Width="Auto"/>
                                            </Grid.ColumnDefinitions>
                                            <StackPanel Grid.Column="0" Margin="0,0,14,0">
                                                <TextBlock Text="Atalho direto na Área de Trabalho" FontWeight="SemiBold" FontSize="13.5" Foreground="#FFFFFF"/>
                                                <TextBlock Text="Abre o jogo instantaneamente via Jogar-Direto.cmd sem passar pelo launcher ou abrir terminal." FontSize="12" Foreground="#A297BF" TextWrapping="Wrap" Margin="0,3,0,0"/>
                                                <TextBlock x:Name="TxtWizShortcutStatus" Text="" FontSize="11.5" FontWeight="SemiBold" Foreground="#3CE398" Margin="0,6,0,0"/>
                                            </StackPanel>
                                            <Button x:Name="BtnWizCreateShortcut" Grid.Column="1" Style="{StaticResource AccentBtn}" Content="Criar Atalho" Height="36" VerticalAlignment="Center" MinWidth="124"/>
                                        </Grid>
                                    </Border>
                                </StackPanel>
                            </Grid>
                        </ScrollViewer>
                    </Grid>

                    <!-- ====================================================== -->
                    <!-- MODO AVANCADO (3 PAINEIS CONTROLADOS PELA SIDEBAR)     -->
                    <!-- ====================================================== -->
                    <TabControl x:Name="PanelAdvancedMode" Grid.Row="1" Background="Transparent" BorderThickness="0" Padding="0" Margin="22,2,16,8">
                        <TabControl.ItemContainerStyle>
                            <Style TargetType="TabItem">
                                <Setter Property="Visibility" Value="Collapsed"/>
                            </Style>
                        </TabControl.ItemContainerStyle>

                        <!-- ABA 0: JOGAR E PASTAS -->
                        <TabItem Header="Jogar e Pastas">
                            <ScrollViewer VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="0,2,8,8">
                                <StackPanel>
                                    <!-- Secao 1: Diretorios -->
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,11" Margin="0,0,0,9">
                                        <StackPanel>
                                            <TextBlock Text="Diretórios do Jogo e Cache" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,8"/>

                                            <!-- Pasta do Jogo -->
                                            <Grid Margin="0,0,0,4">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <TextBlock Text="Pasta do Jogo (onde fica game_scarlett_master.exe)" FontSize="12.5" FontWeight="SemiBold" Foreground="#DCD4F0"/>
                                                <TextBlock x:Name="TxtAdvGameStatus" Grid.Column="1" Text="Pendente" FontSize="11.5" FontWeight="SemiBold" Foreground="#FFBE4F"/>
                                            </Grid>
                                            <Grid Margin="0,0,0,9">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <TextBox x:Name="TxtGameDir" Grid.Column="0" Height="31" FontFamily="Cascadia Mono, Consolas" FontSize="12" Margin="0,0,10,0"/>
                                                <Button x:Name="BtnBrowseGame" Grid.Column="1" Content="Procurar..." MinWidth="112" Height="31"/>
                                            </Grid>

                                            <!-- Pasta de Cache -->
                                            <TextBlock Text="Pasta de Cache (Pipelines, Shaders e Texturas BCPack)" FontSize="12.5" FontWeight="SemiBold" Foreground="#DCD4F0" Margin="0,0,0,4"/>
                                            <Grid Margin="0,0,0,4">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <TextBox x:Name="TxtCacheDir" Grid.Column="0" Height="31" FontFamily="Cascadia Mono, Consolas" FontSize="12" Margin="0,0,10,0"/>
                                                <Button x:Name="BtnBrowseCache" Grid.Column="1" Content="Procurar..." MinWidth="112" Height="31"/>
                                            </Grid>
                                            <TextBlock x:Name="TxtCacheDriveInfo" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#5CC4FF" Margin="2,0,0,8"/>

                                            <!-- Pasta das texturas do DStorage -->
                                            <TextBlock Text="Pasta das Texturas BCPack / DStorage (~16 GB)" FontSize="12.5" FontWeight="SemiBold" Foreground="#DCD4F0" Margin="0,0,0,4"/>
                                            <Grid Margin="0,0,0,4">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <TextBox x:Name="TxtDsDir" Grid.Column="0" Height="31" FontFamily="Cascadia Mono, Consolas" FontSize="12" Margin="0,0,10,0" IsReadOnly="True"/>
                                                <Button x:Name="BtnBrowseDs" Grid.Column="1" Content="Trocar..." MinWidth="112" Height="31"/>
                                            </Grid>
                                            <TextBlock x:Name="TxtDsDriveInfo" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#5CC4FF" Margin="2,0,0,8"/>

                                            <!-- Faixa Importar Cache Antigo -->
                                            <Border Background="#110E20" BorderBrush="#2E254D" BorderThickness="1" CornerRadius="8" Padding="13,8">
                                                <Grid>
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="Auto"/>
                                                    </Grid.ColumnDefinitions>
                                                    <StackPanel Grid.Column="0" Margin="0,0,14,0">
                                                        <TextBlock Text="Já jogou antes e tem shaders compilados?" FontSize="12.5" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <TextBlock Text="Importe sua pasta antiga do Caipi\cache (vincular via Junction sem espaço extra ou copiar para o SSD)." TextWrapping="Wrap" FontSize="11.5" Foreground="#9B90BA" Margin="0,2,0,0"/>
                                                    </StackPanel>
                                                    <Button x:Name="BtnImportCache" Grid.Column="1" Style="{StaticResource AccentBtn}" Content="Importar Cache Antigo" Height="31" VerticalAlignment="Center"/>
                                                </Grid>
                                            </Border>
                                        </StackPanel>
                                    </Border>

                                    <!-- Secao 2: Personalizacao e Atalho -->
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,11">
                                        <StackPanel>
                                            <TextBlock Text="Personalização da Janela e Atalho Direto" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,8"/>

                                            <Grid Margin="0,0,0,7">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="136"/>
                                                    <ColumnDefinition Width="*"/>
                                                </Grid.ColumnDefinitions>
                                                <TextBlock Grid.Column="0" Text="Título na barra:" VerticalAlignment="Center" FontSize="12.5" Foreground="#C8C0DE"/>
                                                <TextBox x:Name="TxtWindowTitle" Grid.Column="1" Height="31"/>
                                            </Grid>

                                            <Grid Margin="0,0,0,9">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="136"/>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <TextBlock Grid.Column="0" Text="Ícone (.png / .ico):" VerticalAlignment="Center" FontSize="12.5" Foreground="#C8C0DE"/>
                                                <TextBox x:Name="TxtWindowIcon" Grid.Column="1" Height="31" FontFamily="Cascadia Mono, Consolas" FontSize="12" Margin="0,0,10,0"/>
                                                <Button x:Name="BtnBrowseIcon" Grid.Column="2" Content="Escolher Ícone" MinWidth="126" Height="31"/>
                                            </Grid>

                                            <Border Height="1" Background="#251F3E" Margin="0,0,0,8"/>

                                            <Grid Margin="0,0,0,9">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0" Margin="0,0,16,0">
                                                    <TextBlock Text="Não mostrar janela de terminal" FontSize="12.5" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                    <TextBlock Text="Abre o jogo diretamente sem o console preto. Logs continuam gravados em Caipi\logs\play.log." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <CheckBox x:Name="ChkHideTerminal" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}" VerticalAlignment="Center"/>
                                            </Grid>

                                            <Grid Margin="0,0,0,9">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0" Margin="0,0,16,0">
                                                    <TextBlock Text="Mostrar no Discord que estou jogando" FontSize="12.5" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                    <TextBlock x:Name="TxtDiscordNote" Text="Seu status no Discord mostra o jogo, há quanto tempo você está jogando, a região do mapa, o veículo e o nível de procurado, enquanto o jogo estiver aberto." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <CheckBox x:Name="ChkDiscordPresence" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}" VerticalAlignment="Center"/>
                                            </Grid>

                                            <Button x:Name="BtnAdvCreateShortcut" Style="{StaticResource AccentBtn}" HorizontalAlignment="Left" Height="33" Padding="15,0">
                                                <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                                    <Path Data="M 9.5,2.5 L 13.5,2.5 L 13.5,6.5 M 7.5,8.5 L 13.5,2.5 M 11.5,9.5 L 11.5,13 L 3,13 L 3,4.5 L 6.5,4.5"
                                                          Stroke="#FF78BA" StrokeThickness="1.4" StrokeStartLineCap="Round" StrokeEndLineCap="Round" StrokeLineJoin="Round"
                                                          Width="15" Height="15" Margin="0,0,9,0"/>
                                                    <TextBlock Text="Criar Atalho Direto na Área de Trabalho (Jogar-Direto.cmd)" VerticalAlignment="Center"/>
                                                </StackPanel>
                                            </Button>
                                        </StackPanel>
                                    </Border>
                                </StackPanel>
                            </ScrollViewer>
                        </TabItem>

                        <!-- ABA 1: DESEMPENHO E OTIMIZACOES -->
                        <TabItem Header="Desempenho e Otimizações">
                            <ScrollViewer VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="0,2,8,8">
                                <StackPanel>
                                    <!-- Card NVIDIA Shader Heap -->
                                    <Border x:Name="PanelNvHeap" Background="#201912" BorderBrush="#755320" BorderThickness="1" CornerRadius="10" Padding="16,13" Margin="0,0,0,12">
                                        <Grid>
                                            <Grid.ColumnDefinitions>
                                                <ColumnDefinition Width="*"/>
                                                <ColumnDefinition Width="Auto"/>
                                            </Grid.ColumnDefinitions>
                                            <StackPanel Grid.Column="0" Margin="0,0,14,0">
                                                <TextBlock x:Name="TxtNvHeapTitle" Text="NVIDIA Shader Heap (nv-profile)" FontSize="13.5" FontWeight="SemiBold" Foreground="#FFE1A8"/>
                                                <TextBlock Text="Configura o Shader Heap da NVIDIA uma única vez (2048 MB para &gt;8 GB VRAM, 1024 MB para 8 GB). Solicita permissão de Administrador." FontSize="11.5" Foreground="#CBBAA2" TextWrapping="Wrap" Margin="0,3,0,0"/>
                                            </StackPanel>
                                            <Button x:Name="BtnApplyNvHeap" Grid.Column="1" Style="{StaticResource AmberBtn}" Content="Aplicar Agora (Admin)" Height="36" VerticalAlignment="Center"/>
                                        </Grid>
                                    </Border>

                                    <!-- Card Perfil Grafico & Upscaling (Grid 2x2) -->
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,15" Margin="0,0,0,12">
                                        <StackPanel>
                                            <TextBlock Text="Perfil Gráfico e Upscaling" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,12"/>

                                            <Grid Margin="0,0,0,12">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="14"/>
                                                    <ColumnDefinition Width="*"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0">
                                                    <TextBlock Text="Modelo DLSS (Preset)" FontSize="12" FontWeight="SemiBold" Foreground="#D4CCE8" Margin="0,0,0,5"/>
                                                    <ComboBox x:Name="CmbDlssPreset">
                                                        <ComboBoxItem Tag="Auto" Content="Automático por GPU (Recomendado)"/>
                                                        <ComboBoxItem Tag="E" Content="Preset E (CNN &#x2014; Leve p/ RTX 20/30)"/>
                                                        <ComboBoxItem Tag="K" Content="Preset K (Transformer v1 &#x2014; RTX 40/50)"/>
                                                        <ComboBoxItem Tag="M" Content="Preset M (Transformer v2 &#x2014; Pesado)"/>
                                                    </ComboBox>
                                                </StackPanel>
                                                <StackPanel Grid.Column="2">
                                                    <TextBlock Text="Modo de Jogo" FontSize="12" FontWeight="SemiBold" Foreground="#D4CCE8" Margin="0,0,0,5"/>
                                                    <ComboBox x:Name="CmbConsoleModel">
                                                        <ComboBoxItem Tag="auto" Content="Modo Automático (ajusta CPU, VRAM, texturas e densidade ao seu PC)"/>
                                                        <ComboBoxItem Tag="series-s" Content="Modo Series S (Mais FPS)"/>
                                                        <ComboBoxItem Tag="series-x" Content="Modo Series X (Maior qualidade)"/>
                                                        <ComboBoxItem Tag="ps5-pro" Content="★ Preset PS5 Pro (60 FPS RTX)"/>
                                                        <ComboBoxItem Tag="potato" Content="Modo Batata (sem Ray Tracing, 720p, DLSS/FSR Desempenho)"/>
                                                        <ComboBoxItem Tag="default" Content="Usar configuração do menu do jogo"/>
                                                    </ComboBox>
                                                </StackPanel>
                                            </Grid>

                                            <Grid Margin="0,0,0,10">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="14"/>
                                                    <ColumnDefinition Width="*"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0">
                                                    <TextBlock Text="Frame Generation" FontSize="12" FontWeight="SemiBold" Foreground="#D4CCE8" Margin="0,0,0,5"/>
                                                    <ComboBox x:Name="CmbFrameGen">
                                                        <ComboBoxItem Tag="GameDefault" Content="Usar configuração do menu do jogo"/>
                                                        <ComboBoxItem Tag="DLSS2x" Content="DLSS Frame Generation 2x (RTX 40 ou mais nova)"/>
                                                        <ComboBoxItem Tag="MVFG2x" Content="MVFG 2x (Menor CPU, hudless otimizado)"/>
                                                        <ComboBoxItem Tag="FSR2x" Content="FSR 3.1 (2x)"/>
                                                        <ComboBoxItem Tag="Off" Content="Desligado"/>
                                                    </ComboBox>
                                                </StackPanel>
                                                <StackPanel Grid.Column="2">
                                                    <TextBlock Text="Limite de FPS Alvo" FontSize="12" FontWeight="SemiBold" Foreground="#D4CCE8" Margin="0,0,0,5"/>
                                                    <ComboBox x:Name="CmbFrameRate">
                                                        <ComboBoxItem Tag="60" Content="60 FPS (Recomendado)"/>
                                                        <ComboBoxItem Tag="30" Content="30 FPS (Estável)"/>
                                                        <ComboBoxItem Tag="Default" Content="Padrão do jogo"/>
                                                    </ComboBox>
                                                </StackPanel>
                                            </Grid>

                                            <Border Background="#111C2D" BorderBrush="#234269" BorderThickness="1" CornerRadius="7" Padding="11,8">
                                                <TextBlock x:Name="TxtDlssAutoNote" Text="" FontSize="11.5" Foreground="#8AD0FF" TextWrapping="Wrap"/>
                                            </Border>
                                        </StackPanel>
                                    </Border>

                                    <!-- Card Otimizacoes de Engine (Toggles com divisores limpos) -->
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,15" Margin="0,0,0,12">
                                        <StackPanel>
                                            <TextBlock Text="Otimizações de Engine e Anti-Stutter" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,10"/>

                                            <!-- Toggle 1 -->
                                            <Grid Margin="0,4,0,10">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0" Margin="0,0,16,0">
                                                    <StackPanel Orientation="Horizontal">
                                                        <TextBlock Text="Pipelines quentes residentes" FontSize="13" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <Border Background="#112E24" BorderBrush="#23634C" BorderThickness="1" CornerRadius="4" Padding="6,1" Margin="8,0,0,0" VerticalAlignment="Center">
                                                            <TextBlock Text="ANTI-STUTTER" FontSize="9.5" FontWeight="Bold" Foreground="#3CE398"/>
                                                        </Border>
                                                    </StackPanel>
                                                    <TextBlock Text="Mantém em RAM os pipelines usados (drawn-pipelines.txt). Downside: usa ~1,5&#x2013;3 GB extras de RAM e +5&#x2013;10s no menu." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <CheckBox x:Name="ChkResidentPipelines" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}"/>
                                            </Grid>
                                            <Border Height="1" Background="#241E3D" Margin="0,0,0,10"/>

                                            <!-- Toggle 2 -->
                                            <Grid Margin="0,0,0,10">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0" Margin="0,0,16,0">
                                                    <StackPanel Orientation="Horizontal">
                                                        <TextBlock Text="Limite de espera por pipeline inédito" FontSize="13" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <Border Background="#221A3B" BorderBrush="#41326E" BorderThickness="1" CornerRadius="4" Padding="6,1" Margin="8,0,0,0" VerticalAlignment="Center">
                                                            <TextBlock Text="WAIT 2ms" FontFamily="Cascadia Mono, Consolas" FontSize="9.5" Foreground="#C4B6E8"/>
                                                        </Border>
                                                    </StackPanel>
                                                    <TextBlock Text="Evita congelamentos longos em shaders novos (CAIPI_PIPELINE_WAIT_MS=2). Um objeto inédito pode piscar 1&#x2013;3 frames na 1ª vez." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <CheckBox x:Name="ChkPipelineWait" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}"/>
                                            </Grid>
                                            <Border Height="1" Background="#241E3D" Margin="0,0,0,10"/>

                                            <!-- Toggle 3 -->
                                            <Grid Margin="0,0,0,10">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0" Margin="0,0,16,0">
                                                    <StackPanel Orientation="Horizontal">
                                                        <TextBlock Text="Pular Reflex CPU Sleep" FontSize="13" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <Border Background="#221A3B" BorderBrush="#41326E" BorderThickness="1" CornerRadius="4" Padding="6,1" Margin="8,0,0,0" VerticalAlignment="Center">
                                                            <TextBlock Text="REFLEX=0" FontFamily="Cascadia Mono, Consolas" FontSize="9.5" Foreground="#C4B6E8"/>
                                                        </Border>
                                                    </StackPanel>
                                                    <TextBlock Text="Remove espera artificial na CPU antes de cada quadro. Pode elevar levemente o input lag apenas se a GPU ficar em 99%." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <CheckBox x:Name="ChkReflexSleep" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}"/>
                                            </Grid>
                                            <Border Height="1" Background="#241E3D" Margin="0,0,0,10"/>

                                            <!-- Toggle 4 -->
                                            <Grid Margin="0,0,0,10">
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0" Margin="0,0,16,0">
                                                    <StackPanel Orientation="Horizontal">
                                                        <TextBlock Text="NVAPI CPU-Visible VRAM (CVV / Auto ReBAR)" FontSize="13" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <Border Background="#132238" BorderBrush="#2A4E7C" BorderThickness="1" CornerRadius="4" Padding="6,1" Margin="8,0,0,0" VerticalAlignment="Center">
                                                            <TextBlock Text="CAIPI_CVV=1" FontFamily="Cascadia Mono, Consolas" FontSize="9.5" Foreground="#7CC8FF"/>
                                                        </Border>
                                                    </StackPanel>
                                                    <TextBlock Text="Mapeamento direto de VRAM em GPUs NVIDIA com ReBAR (&gt;256 MB BAR1). Ignorado com segurança se indisponível ou já ativo via D3D12." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                </StackPanel>
                                                <CheckBox x:Name="ChkNvapiCvv" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}"/>
                                            </Grid>

                                        </StackPanel>
                                    </Border>

                                    <!-- Card do renderizador (nativo ou traduzido) -->
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,13" Margin="0,0,0,12">
                                        <StackPanel>
                                            <Grid>
                                                <Grid.ColumnDefinitions>
                                                    <ColumnDefinition Width="*"/>
                                                    <ColumnDefinition Width="14"/>
                                                    <ColumnDefinition Width="Auto"/>
                                                </Grid.ColumnDefinitions>
                                                <StackPanel Grid.Column="0">
                                                    <TextBlock Text="Renderizador" FontSize="12" FontWeight="SemiBold" Foreground="#D4CCE8" Margin="0,0,0,5"/>
                                                    <ComboBox x:Name="CmbRenderer">
                                                        <ComboBoxItem Tag="auto" Content="Nativo (recomendado: bem menos CPU; precisa de NVIDIA RTX)"/>
                                                        <ComboBoxItem Tag="translated" Content="Traduzido (compatibilidade: outras placas, sem Ray Tracing)"/>
                                                    </ComboBox>
                                                </StackPanel>
                                                <Button x:Name="BtnAdvNative" Grid.Column="2" Style="{StaticResource EmeraldBtn}" Content="Preparar pipelines" Height="36" MinWidth="150" VerticalAlignment="Bottom"/>
                                            </Grid>
                                            <ProgressBar x:Name="PbAdvNative" Height="6" Minimum="0" Maximum="100" Value="0" Margin="0,10,0,0" Foreground="#3CE398" Background="#16302A" BorderThickness="0" Visibility="Collapsed"/>
                                            <TextBlock x:Name="TxtAdvNativeStatus" Text="" FontSize="11.5" Foreground="#B5D9CD" TextWrapping="Wrap" Margin="0,8,0,0"/>
                                        </StackPanel>
                                    </Border>

                                    <!-- Card BCPack Prewarm -->
                                    <Border Background="#11221E" BorderBrush="#235E4A" BorderThickness="1" CornerRadius="10" Padding="16,13">
                                        <Grid>
                                            <Grid.ColumnDefinitions>
                                                <ColumnDefinition Width="*"/>
                                                <ColumnDefinition Width="Auto"/>
                                            </Grid.ColumnDefinitions>
                                            <StackPanel Grid.Column="0" Margin="0,0,14,0">
                                                <TextBlock x:Name="TxtBCPackTitle" Text="Pré-aquecer texturas BCPack (prewarm-dstorage) &#x2014; RESOLVE STUTTERS" FontSize="13" FontWeight="SemiBold" Foreground="#3CE398" TextWrapping="Wrap"/>
                                                <TextBlock Text="Descomprime antecipadamente todas as texturas no cache. Ocupa ~15,65 GB em disco (altamente recomendável SSD/NVMe)." FontSize="11.5" Foreground="#B5D9CD" TextWrapping="Wrap" Margin="0,3,0,0"/>
                                            </StackPanel>
                                            <Button x:Name="BtnPrewarmBCPack" Grid.Column="1" Style="{StaticResource EmeraldBtn}" Content="Pré-aquecer Agora" Height="36" VerticalAlignment="Center"/>
                                        </Grid>
                                    </Border>
                                </StackPanel>
                            </ScrollViewer>
                        </TabItem>

                        <!-- ABA 2: CONTROLES (controls.ini) -->
                        <TabItem Header="Controles">
                            <Grid Margin="0,2,8,4">
                                <Grid.RowDefinitions>
                                    <RowDefinition Height="Auto"/>
                                    <RowDefinition Height="*"/>
                                </Grid.RowDefinitions>

                                <!-- Barra de Sub-navegacao + Acoes do controls.ini -->
                                <Grid Grid.Row="0" Margin="0,0,0,10">
                                    <Grid.ColumnDefinitions>
                                        <ColumnDefinition Width="Auto"/>
                                        <ColumnDefinition Width="*"/>
                                        <ColumnDefinition Width="Auto"/>
                                    </Grid.ColumnDefinitions>

                                    <Border Grid.Column="0" Background="#120E21" BorderBrush="#2A2247" BorderThickness="1" CornerRadius="8" Padding="3">
                                        <StackPanel Orientation="Horizontal">
                                            <RadioButton x:Name="RbCtrlSubGeneral" GroupName="CtrlSubNav" Style="{StaticResource SubTabPill}" Content="Mouse e Perfil" IsChecked="True" Margin="0,0,3,0"/>
                                            <RadioButton x:Name="RbCtrlSubOnFoot" GroupName="CtrlSubNav" Style="{StaticResource SubTabPill}" Content="A pé e Ações" Margin="0,0,3,0"/>
                                            <RadioButton x:Name="RbCtrlSubVehicle" GroupName="CtrlSubNav" Style="{StaticResource SubTabPill}" Content="Veículos e Voo"/>
                                        </StackPanel>
                                    </Border>

                                    <StackPanel Grid.Column="2" Orientation="Horizontal" VerticalAlignment="Center">
                                        <Button x:Name="BtnCtrlOpenIni" Content="Abrir INI" Height="32" Padding="11,0" FontSize="12" Margin="0,0,7,0" ToolTip="Abrir Caipi\controls.ini no editor padrão"/>
                                        <Button x:Name="BtnCtrlReset" Content="Restaurar Padrão" Height="32" Padding="11,0" FontSize="12" Margin="0,0,7,0"/>
                                        <Button x:Name="BtnCtrlSave" Style="{StaticResource AccentBtn}" Content="Salvar Controles" Height="32" Padding="13,0" FontSize="12"/>
                                    </StackPanel>
                                </Grid>

                                <!-- SUB-ABA 1: MOUSE, PERFIL E EXTRAS -->
                                <ScrollViewer x:Name="PanelCtrlGeneral" Grid.Row="1" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="0,0,4,4" Visibility="Visible">
                                    <StackPanel>
                                        <!-- Sistema de Controles (CAIPI_CONTROLS_BACKEND) -->
                                        <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,12" Margin="0,0,0,10">
                                            <StackPanel>
                                                <Grid Margin="0,0,0,9">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="Auto"/>
                                                    </Grid.ColumnDefinitions>
                                                    <TextBlock Text="Sistema de Controles (Teclado e Mouse)" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" VerticalAlignment="Center"/>
                                                    <Button x:Name="BtnCtrlOpenBindings" Grid.Column="1" Content="Abrir bindings.ini (Estilo PC)" Height="28" Padding="10,0" FontSize="11.5" ToolTip="Abrir Caipi\bin\bindings.ini no editor padrão"/>
                                                </Grid>
                                                <Grid>
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="12"/>
                                                        <ColumnDefinition Width="*"/>
                                                    </Grid.ColumnDefinitions>
                                                    <RadioButton x:Name="RbCtrlBackendCaipi" Grid.Column="0" GroupName="AdvCtrlBackend" Style="{StaticResource ConsoleCardRadio}" IsChecked="True"
                                                                 Content="Padrão (Atual)" Tag="Usa Caipi\controls.ini e o editor de teclas abaixo."/>
                                                    <RadioButton x:Name="RbCtrlBackendPc" Grid.Column="2" GroupName="AdvCtrlBackend" Style="{StaticResource ConsoleCardRadio}"
                                                                 Content="Estilo PC" Tag="Usa Caipi\bin\bindings.ini (mouse nos menus, ações nativas PC, dirigir no teclado e recarga ao vivo)."/>
                                                </Grid>
                                            </StackPanel>
                                        </Border>

                                        <!-- Entrada e Icones na Tela (CAIPI_CONTROLS / CAIPI_PROMPTS) -->
                                        <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,12" Margin="0,0,0,10">
                                            <StackPanel>
                                                <TextBlock Text="Entrada e Ícones na Tela" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,9"/>

                                                <Grid Margin="0,0,0,8">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="16"/>
                                                        <ColumnDefinition Width="*"/>
                                                    </Grid.ColumnDefinitions>

                                                    <StackPanel Grid.Column="0">
                                                        <StackPanel Orientation="Horizontal" Margin="0,0,0,5">
                                                            <TextBlock Text="Modo de Entrada" FontSize="12" FontWeight="SemiBold" Foreground="#DCD4F0" VerticalAlignment="Center"/>
                                                            <Border Background="#221A3B" BorderBrush="#41326E" BorderThickness="1" CornerRadius="4" Padding="5,1" Margin="7,0,0,0" VerticalAlignment="Center">
                                                                <TextBlock Text="CAIPI_CONTROLS" FontFamily="Cascadia Mono, Consolas" FontSize="9" Foreground="#C4B6E8"/>
                                                            </Border>
                                                        </StackPanel>
                                                        <ComboBox x:Name="CmbCtrlInputMode" Height="34">
                                                            <ComboBoxItem Tag="auto" Content="Automático (Teclado+Mouse e Controle)"/>
                                                            <ComboBoxItem Tag="mnk" Content="Somente Teclado + Mouse (MnK)"/>
                                                            <ComboBoxItem Tag="pad" Content="Somente Controle / Gamepad"/>
                                                        </ComboBox>
                                                    </StackPanel>

                                                    <StackPanel Grid.Column="2">
                                                        <StackPanel Orientation="Horizontal" Margin="0,0,0,5">
                                                            <TextBlock Text="Ícones / Prompts na Tela" FontSize="12" FontWeight="SemiBold" Foreground="#DCD4F0" VerticalAlignment="Center"/>
                                                            <Border Background="#132238" BorderBrush="#2A4E7C" BorderThickness="1" CornerRadius="4" Padding="5,1" Margin="7,0,0,0" VerticalAlignment="Center">
                                                                <TextBlock Text="CAIPI_PROMPTS" FontFamily="Cascadia Mono, Consolas" FontSize="9" Foreground="#7CC8FF"/>
                                                            </Border>
                                                        </StackPanel>
                                                        <ComboBox x:Name="CmbCtrlPrompts" Height="34">
                                                            <ComboBoxItem Tag="auto" Content="Automático (segue o último controle usado)"/>
                                                            <ComboBoxItem Tag="keys" Content="Teclado PC (Keycaps do controls.ini)"/>
                                                            <ComboBoxItem Tag="xbox" Content="Xbox (A / B / X / Y)"/>
                                                            <ComboBoxItem Tag="playstation" Content="PlayStation (× / ○ / □ / △)"/>
                                                        </ComboBox>
                                                    </StackPanel>
                                                </Grid>

                                                <TextBlock Text="No modo Automático, os ícones mudam na hora para o último controle usado: Teclado e Mouse &#x2192; teclas do PC; DualSense/DS4 &#x2192; PlayStation; outro controle &#x2192; Xbox. Funciona com o Modo de Entrada em Automático."
                                                           FontSize="11" Foreground="#9B90BA" TextWrapping="Wrap"/>
                                            </StackPanel>
                                        </Border>

                                        <!-- Perfil de Controles -->
                                        <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,13" Margin="0,0,0,10">
                                            <StackPanel>
                                                <Grid Margin="0,0,0,10">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="Auto"/>
                                                    </Grid.ColumnDefinitions>
                                                    <TextBlock Text="Perfil de Layout (Caipi\controls.ini)" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF"/>
                                                    <TextBlock x:Name="TxtCtrlFileState" Grid.Column="1" Text="controls.ini carregado" FontFamily="Cascadia Mono, Consolas" FontSize="11" Foreground="#5CC4FF" VerticalAlignment="Center"/>
                                                </Grid>
                                                <Grid>
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="10"/>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="10"/>
                                                        <ColumnDefinition Width="*"/>
                                                    </Grid.ColumnDefinitions>
                                                    <RadioButton x:Name="RbCtrlProfModern" Grid.Column="0" GroupName="CtrlProfile" Style="{StaticResource ConsoleCardRadio}" IsChecked="True"
                                                                 Content="Modern PC (Padrão)" Tag="Layout nativo do Caipi (Shift corre, Space pula, Ctrl agacha)."/>
                                                    <RadioButton x:Name="RbCtrlProfClassic" Grid.Column="2" GroupName="CtrlProfile" Style="{StaticResource ConsoleCardRadio}"
                                                                 Content="Classic PC" Tag="Esquema clássico PC + voo no teclado/numpad e puzzle drag."/>
                                                    <RadioButton x:Name="RbCtrlProfCustom" Grid.Column="4" GroupName="CtrlProfile" Style="{StaticResource ConsoleCardRadio}"
                                                                 Content="Personalizado" Tag="Ativado automaticamente ao reatribuir qualquer tecla."/>
                                                </Grid>
                                            </StackPanel>
                                        </Border>

                                        <!-- Mouse e Camera -->
                                        <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,13" Margin="0,0,0,10">
                                            <StackPanel>
                                                <TextBlock Text="Mouse e Câmera" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,10"/>

                                                <Grid Margin="0,0,0,12">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="18"/>
                                                        <ColumnDefinition Width="*"/>
                                                    </Grid.ColumnDefinitions>

                                                    <!-- Sensibilidade Geral -->
                                                    <StackPanel Grid.Column="0">
                                                        <Grid Margin="0,0,0,4">
                                                            <TextBlock Text="Sensibilidade do Mouse" FontSize="12" FontWeight="SemiBold" Foreground="#DCD4F0"/>
                                                            <TextBlock x:Name="TxtCtrlSensVal" Text="1.00x" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" FontWeight="SemiBold" Foreground="#FF78BA" HorizontalAlignment="Right"/>
                                                        </Grid>
                                                        <Slider x:Name="SldCtrlSens" Style="{StaticResource SunsetSlider}" Minimum="0.10" Maximum="4.00" Value="1.00" TickFrequency="0.05" IsSnapToTickEnabled="True"/>
                                                    </StackPanel>

                                                    <!-- Sensibilidade ADS -->
                                                    <StackPanel Grid.Column="2">
                                                        <Grid Margin="0,0,0,4">
                                                            <TextBlock Text="Sensibilidade ao Mirar (ADS)" FontSize="12" FontWeight="SemiBold" Foreground="#DCD4F0"/>
                                                            <TextBlock x:Name="TxtCtrlAdsSensVal" Text="1.00x" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" FontWeight="SemiBold" Foreground="#FF78BA" HorizontalAlignment="Right"/>
                                                        </Grid>
                                                        <Slider x:Name="SldCtrlAdsSens" Style="{StaticResource SunsetSlider}" Minimum="0.10" Maximum="2.00" Value="1.00" TickFrequency="0.05" IsSnapToTickEnabled="True"/>
                                                    </StackPanel>
                                                </Grid>

                                                <Grid Margin="0,0,0,12">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="18"/>
                                                        <ColumnDefinition Width="*"/>
                                                    </Grid.ColumnDefinitions>
                                                    <StackPanel Grid.Column="0">
                                                        <TextBlock Text="Auto-centralizar câmera em veículos" FontSize="12" FontWeight="SemiBold" Foreground="#DCD4F0" Margin="0,0,0,5"/>
                                                        <ComboBox x:Name="CmbCtrlAutoCenter" Height="34">
                                                            <ComboBoxItem Tag="auto" Content="Automático (livre por 1,5s após mover mouse)"/>
                                                            <ComboBoxItem Tag="1" Content="Ligado (Padrão original do jogo)"/>
                                                            <ComboBoxItem Tag="0" Content="Desligado (Câmera totalmente livre)"/>
                                                        </ComboBox>
                                                    </StackPanel>
                                                    <StackPanel Grid.Column="2" VerticalAlignment="Bottom">
                                                        <CheckBox x:Name="ChkCtrlEnabled" Style="{StaticResource ToggleSwitch}" IsChecked="True" FontSize="12.5" FontWeight="SemiBold" Content="Ativar Mouse e Teclado (MnK)" Margin="0,0,0,6"/>
                                                    </StackPanel>
                                                </Grid>

                                                <Border Height="1" Background="#241E3D" Margin="0,0,0,10"/>

                                                <Grid>
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="18"/>
                                                        <ColumnDefinition Width="*"/>
                                                    </Grid.ColumnDefinitions>
                                                    <CheckBox x:Name="ChkCtrlInvertY" Grid.Column="0" Style="{StaticResource ToggleSwitch}" FontSize="12.5" Content="Inverter eixo Y do mouse"/>
                                                    <CheckBox x:Name="ChkCtrlWheelInvert" Grid.Column="2" Style="{StaticResource ToggleSwitch}" FontSize="12.5" Content="Inverter direção do scroll"/>
                                                </Grid>
                                            </StackPanel>
                                        </Border>

                                        <!-- Direcao, Combate e Extras -->
                                        <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="16,13">
                                            <StackPanel>
                                                <TextBlock Text="Direção, Combate e Ajustes Extras" FontFamily="Bahnschrift, Segoe UI" FontSize="14.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,10"/>

                                                <Grid Margin="0,0,0,9">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="Auto"/>
                                                    </Grid.ColumnDefinitions>
                                                    <StackPanel Grid.Column="0" Margin="0,0,14,0">
                                                        <TextBlock Text="Dirigir pelo teclado (keyboard_driving)" FontSize="12.5" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <TextBlock Text="Em veículos: W/S aceleram e freiam, Shift/Ctrl inclinam e Mouse Dir/Esq atuam como LB/RB." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                    </StackPanel>
                                                    <CheckBox x:Name="ChkCtrlKbDriving" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}"/>
                                                </Grid>
                                                <Border Height="1" Background="#241E3D" Margin="0,0,0,9"/>

                                                <Grid Margin="0,0,0,9">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="Auto"/>
                                                    </Grid.ColumnDefinitions>
                                                    <StackPanel Grid.Column="0" Margin="0,0,14,0">
                                                        <TextBlock Text="Soco com botão esquerdo desarmado (lmb_melee)" FontSize="12.5" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <TextBlock Text="A pé e sem arma equipada, o botão esquerdo do mouse também golpeia (Xbox X)." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                    </StackPanel>
                                                    <CheckBox x:Name="ChkCtrlLmbMelee" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}"/>
                                                </Grid>
                                                <Border Height="1" Background="#241E3D" Margin="0,0,0,9"/>

                                                <Grid Margin="0,0,0,12">
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="Auto"/>
                                                    </Grid.ColumnDefinitions>
                                                    <StackPanel Grid.Column="0" Margin="0,0,14,0">
                                                        <TextBlock Text="Voar com o mouse no assento de piloto (flight_mouse)" FontSize="12.5" FontWeight="SemiBold" Foreground="#F5F2FF"/>
                                                        <TextBlock Text="Quando houver teclas de voo atribuídas, o mouse controla pitch/roll em vez da câmera." FontSize="11.5" Foreground="#9B90BA" TextWrapping="Wrap" Margin="0,2,0,0"/>
                                                    </StackPanel>
                                                    <CheckBox x:Name="ChkCtrlFlightMouse" Grid.Column="1" Style="{StaticResource ToggleSwitchOnly}"/>
                                                </Grid>

                                                <Grid>
                                                    <Grid.ColumnDefinitions>
                                                        <ColumnDefinition Width="*"/>
                                                        <ColumnDefinition Width="18"/>
                                                        <ColumnDefinition Width="*"/>
                                                    </Grid.ColumnDefinitions>
                                                    <StackPanel Grid.Column="0">
                                                        <Grid Margin="0,0,0,4">
                                                            <TextBlock Text="Velocidade ao caminhar (walk_scale)" FontSize="12" FontWeight="SemiBold" Foreground="#DCD4F0"/>
                                                            <TextBlock x:Name="TxtCtrlWalkScaleVal" Text="0.40" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#5CC4FF" HorizontalAlignment="Right"/>
                                                        </Grid>
                                                        <Slider x:Name="SldCtrlWalkScale" Style="{StaticResource SunsetSlider}" Minimum="0.10" Maximum="0.95" Value="0.40" TickFrequency="0.05" IsSnapToTickEnabled="True"/>
                                                    </StackPanel>
                                                    <StackPanel Grid.Column="2">
                                                        <Grid Margin="0,0,0,4">
                                                            <TextBlock Text="Alcance Puzzle Drag (stick_drag_range)" FontSize="12" FontWeight="SemiBold" Foreground="#DCD4F0"/>
                                                            <TextBlock x:Name="TxtCtrlDragRangeVal" Text="400" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#5CC4FF" HorizontalAlignment="Right"/>
                                                        </Grid>
                                                        <Slider x:Name="SldCtrlDragRange" Style="{StaticResource SunsetSlider}" Minimum="50" Maximum="2000" Value="400" TickFrequency="25" IsSnapToTickEnabled="True"/>
                                                    </StackPanel>
                                                </Grid>
                                            </StackPanel>
                                        </Border>
                                    </StackPanel>
                                </ScrollViewer>

                                <!-- SUB-ABA 2: TECLAS A PE E ACOES -->
                                <Grid x:Name="PanelCtrlOnFoot" Grid.Row="1" Visibility="Collapsed">
                                    <Grid.RowDefinitions>
                                        <RowDefinition Height="Auto"/>
                                        <RowDefinition Height="*"/>
                                    </Grid.RowDefinitions>
                                    <Border Grid.Row="0" Background="#121B2E" BorderBrush="#24426B" BorderThickness="1" CornerRadius="8" Padding="12,8" Margin="0,0,4,10">
                                        <TextBlock x:Name="TxtCtrlCaptureHint1" Text="Clique em uma tecla para reatribuir (teclado ou Mouse1&#x2013;Mouse5). Pressione Esc para cancelar ou × para desvincular." FontSize="11.5" Foreground="#8CD0FF" TextWrapping="Wrap"/>
                                    </Border>
                                    <ScrollViewer Grid.Row="1" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="0,0,6,6">
                                        <StackPanel x:Name="ListCtrlOnFoot"/>
                                    </ScrollViewer>
                                </Grid>

                                <!-- SUB-ABA 3: TECLAS VEICULOS E VOO -->
                                <Grid x:Name="PanelCtrlVehicle" Grid.Row="1" Visibility="Collapsed">
                                    <Grid.RowDefinitions>
                                        <RowDefinition Height="Auto"/>
                                        <RowDefinition Height="*"/>
                                    </Grid.RowDefinitions>
                                    <Border Grid.Row="0" Background="#121B2E" BorderBrush="#24426B" BorderThickness="1" CornerRadius="8" Padding="12,8" Margin="0,0,4,10">
                                        <TextBlock x:Name="TxtCtrlCaptureHint2" Text="Teclas opcionais de veículos, Puzzle Drag e assento de piloto (aviões e helicópteros). Teclas do Numpad exigem NumLock ligado." FontSize="11.5" Foreground="#8CD0FF" TextWrapping="Wrap"/>
                                    </Border>
                                    <ScrollViewer Grid.Row="1" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="0,0,6,6">
                                        <StackPanel x:Name="ListCtrlVehicle"/>
                                    </ScrollViewer>
                                </Grid>
                            </Grid>
                        </TabItem>

                        <!-- ABA 3: BUILD PGO OTIMIZADA -->
                        <TabItem Header="Build PGO otimizada">
                            <ScrollViewer VerticalScrollBarVisibility="Auto" Margin="0,2,8,8">
                                <StackPanel>
                                    <Border Background="{StaticResource BgSurface}" BorderBrush="{StaticResource BorderSubtle}" BorderThickness="1" CornerRadius="10" Padding="18,15" Margin="0,0,0,12">
                                        <StackPanel>
                                            <TextBlock Text="Build PGO otimizada para a sua CPU (PGO + AVX2 + Fat LTO)" FontFamily="Bahnschrift, Segoe UI" FontSize="15.5" FontWeight="Bold" Foreground="#FFFFFF" Margin="0,0,0,6"/>
                                            <TextBlock Text="Mesmo processo da Etapa 5 do modo simples: instala as ferramentas se faltarem, compila as pipelines se preciso, abre a build de perfilação (roda mais lenta, é normal) e, quando você fechar o jogo, gera e instala a build final sozinha." TextWrapping="Wrap" FontSize="12" Foreground="#A79CC4" Margin="0,0,0,14"/>
                                            <StackPanel Orientation="Horizontal" Margin="0,0,0,10">
                                                <Button x:Name="BtnRunPgo" Style="{StaticResource EmeraldBtn}" Content="Gerar build PGO otimizada" Height="36" Padding="16,0" Margin="0,0,10,0"/>
                                                <Button x:Name="BtnRestoreBak" Content="Restaurar caipi.exe anterior" Height="36" Padding="14,0"/>
                                            </StackPanel>
                                            <TextBlock x:Name="TxtAdvPgoStatus" Text="" FontFamily="Cascadia Mono, Consolas" FontSize="11.5" Foreground="#A69BC4" TextWrapping="Wrap"/>
                                        </StackPanel>
                                    </Border>
                                </StackPanel>
                            </ScrollViewer>
                        </TabItem>
                    </TabControl>

                    <!-- ====================================================== -->
                    <!-- RODAPE UNIFICADO DE ACOES                              -->
                    <!-- ====================================================== -->
                    <Border Grid.Row="2" Background="{StaticResource BgFooter}" BorderBrush="#261F3E" BorderThickness="0,1,0,0" Padding="22,0">
                        <Grid>
                            <Grid.ColumnDefinitions>
                                <ColumnDefinition Width="*"/>
                                <ColumnDefinition Width="Auto"/>
                            </Grid.ColumnDefinitions>

                            <!-- Status a esquerda -->
                            <Grid Grid.Column="0" VerticalAlignment="Center" Margin="0,0,14,0">
                                <Grid.ColumnDefinitions>
                                    <ColumnDefinition Width="Auto"/>
                                    <ColumnDefinition Width="*"/>
                                </Grid.ColumnDefinitions>
                                <Ellipse x:Name="DotFooterStatus" Grid.Column="0" Width="8" Height="8" Fill="#3CE398" Margin="0,0,9,0" VerticalAlignment="Center"/>
                                <TextBlock x:Name="TxtStatusFooter" Grid.Column="1" Text="Pronto." Foreground="#C4BBD9" FontSize="12" VerticalAlignment="Center" TextTrimming="CharacterEllipsis"/>
                            </Grid>

                            <!-- Acoes a direita (Alternam entre Modo Avancado e Assistente) -->
                            <StackPanel Grid.Column="1" Orientation="Horizontal" VerticalAlignment="Center">
                                <!-- Modo Avancado -->
                                <Button x:Name="BtnPs5ProPreset" Height="40" Margin="0,0,6,0" Padding="14,0"
                                        ToolTip="Aplica o preset PS5 Pro no settings.ini fazendo backup automático antes. Acende quando ativo.">
                                    <TextBlock x:Name="TxtPs5ProPreset" Text="★ PS5 Pro" VerticalAlignment="Center" FontWeight="SemiBold"/>
                                </Button>
                                <Button x:Name="BtnPs5ProRestore" Height="40" Margin="0,0,10,0" Padding="11,0" Visibility="Collapsed"
                                        ToolTip="Restaura o settings.ini anterior ao preset PS5 Pro em 1 clique.">
                                    <TextBlock Text="↺ Restaurar" VerticalAlignment="Center" FontSize="12"/>
                                </Button>
                                <Button x:Name="BtnSaveOnly" Height="40" Margin="0,0,10,0" Padding="16,0">
                                    <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                        <Path Data="M 3,2.5 L 11,2.5 L 13.5,5 L 13.5,13.5 L 3,13.5 Z M 5.5,2.5 L 5.5,6 L 10,6 L 10,2.5 M 5.5,13.5 L 5.5,9.5 L 11,9.5 L 11,13.5"
                                              Stroke="#C8C0DE" StrokeThickness="1.35" StrokeLineJoin="Round" Width="15" Height="15" Margin="0,0,8,0"/>
                                        <TextBlock Text="Salvar Config" VerticalAlignment="Center"/>
                                    </StackPanel>
                                </Button>
                                <Button x:Name="BtnPlay" Style="{StaticResource PlayCtaBtn}" Width="168" Height="42">
                                    <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                        <Path Data="M 3,2 L 13,8 L 3,14 Z" Fill="#FFFFFF" Width="15" Height="15" Margin="0,0,9,0"/>
                                        <TextBlock Text="JOGAR" VerticalAlignment="Center"/>
                                    </StackPanel>
                                </Button>

                                <!-- Modo Simples (Wizard) -->
                                <Button x:Name="BtnWizBack" Content="&lt; Voltar" Width="110" Height="40" Margin="0,0,10,0" Visibility="Collapsed"/>
                                <Button x:Name="BtnWizNext" Style="{StaticResource PlayCtaBtn}" Content="Avançar &gt;" Width="146" Height="40" Visibility="Collapsed"/>
                                <Button x:Name="BtnWizPlayNow" Style="{StaticResource PlayCtaBtn}" Width="196" Height="42" Visibility="Collapsed">
                                    <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                                        <Path Data="M 3,2 L 13,8 L 3,14 Z" Fill="#FFFFFF" Width="15" Height="15" Margin="0,0,9,0"/>
                                        <TextBlock Text="JOGAR AGORA" VerticalAlignment="Center"/>
                                    </StackPanel>
                                </Button>
                            </StackPanel>
                        </Grid>
                    </Border>
                </Grid>
            </Grid>
        </Grid>
    </Border>
</Window>
'@

$reader = New-Object System.Xml.XmlNodeReader $xaml
$window = [Windows.Markup.XamlReader]::Load($reader)

# Controles de Moldura / Chrome / Branding
$RootContainer        = $window.FindName('RootContainer')
$BtnMusic             = $window.FindName('BtnMusic')
$PathMusicIcon        = $window.FindName('PathMusicIcon')
$BtnWinMin            = $window.FindName('BtnWinMin')
$BtnWinMax            = $window.FindName('BtnWinMax')
$BtnWinClose          = $window.FindName('BtnWinClose')
$PathWinMaxIcon       = $window.FindName('PathWinMaxIcon')
$ImgTitleBarIcon      = $window.FindName('ImgTitleBarIcon')
$TxtTitleBarLabel     = $window.FindName('TxtTitleBarLabel')
$HeroBannerBrush      = $window.FindName('HeroBannerBrush')
$ImgHeroLogo          = $window.FindName('ImgHeroLogo')

# Sidebar & Navegacao
$NavAdvancedPanel     = $window.FindName('NavAdvancedPanel')
$NavWizardPanel       = $window.FindName('NavWizardPanel')
$NavTab0              = $window.FindName('NavTab0')
$NavTab1              = $window.FindName('NavTab1')
$NavTab2              = $window.FindName('NavTab2')
$NavTab3              = $window.FindName('NavTab3')
$WizNavRows           = @(1..6 | ForEach-Object { $window.FindName("WizNavRow$_") })
$WizNavDots           = @(1..6 | ForEach-Object { $window.FindName("WizNavDot$_") })
$WizNavNums           = @(1..6 | ForEach-Object { $window.FindName("WizNavNum$_") })
$WizNavTxts           = @(1..6 | ForEach-Object { $window.FindName("WizNavTxt$_") })
$TxtSideGpu           = $window.FindName('TxtSideGpu')
$TxtSideVramBuild     = $window.FindName('TxtSideVramBuild')
$TxtSideDrive         = $window.FindName('TxtSideDrive')
$TxtSideGameState     = $window.FindName('TxtSideGameState')
$DotSideGameState     = $window.FindName('DotSideGameState')
$TxtToggleModeLabel   = $window.FindName('TxtToggleModeLabel')

# Controles Gerais
$TxtHeaderTitle       = $window.FindName('TxtHeaderTitle')
$TxtGpuSummary        = $window.FindName('TxtGpuSummary')
$BadgeNvHeap          = $window.FindName('BadgeNvHeap')
$TxtNvHeapBadge       = $window.FindName('TxtNvHeapBadge')
$DotNvHeapBadge       = $window.FindName('DotNvHeapBadge')
$BtnToggleMode        = $window.FindName('BtnToggleMode')
$PanelSimpleMode      = $window.FindName('PanelSimpleMode')
$PanelAdvancedMode    = $window.FindName('PanelAdvancedMode')
$TxtStatusFooter      = $window.FindName('TxtStatusFooter')
$DotFooterStatus      = $window.FindName('DotFooterStatus')
$BtnSaveOnly          = $window.FindName('BtnSaveOnly')
$BtnPlay              = $window.FindName('BtnPlay')

# Controles Modo Simples (Wizard)
$TxtWizStepLabel      = $window.FindName('TxtWizStepLabel')
$PbWizard             = $window.FindName('PbWizard')
$WizSteps             = @(
    $window.FindName('WizStep1'),
    $window.FindName('WizStep2'),
    $window.FindName('WizStep3'),
    $window.FindName('WizStep4'),
    $window.FindName('WizStep5'),
    $window.FindName('WizStep6')
)
$TxtWizNativeHeader   = $window.FindName('TxtWizNativeHeader')
$TxtWizNativeStatus   = $window.FindName('TxtWizNativeStatus')
$PbWizNative          = $window.FindName('PbWizNative')
$BtnWizNative         = $window.FindName('BtnWizNative')
$CmbRenderer          = $window.FindName('CmbRenderer')
$BtnAdvNative         = $window.FindName('BtnAdvNative')
$PbAdvNative          = $window.FindName('PbAdvNative')
$TxtAdvNativeStatus   = $window.FindName('TxtAdvNativeStatus')
$TxtWizSupportUrl     = $window.FindName('TxtWizSupportUrl')
$BtnWizSupport        = $window.FindName('BtnWizSupport')
$TxtWizGameDir        = $window.FindName('TxtWizGameDir')
$BtnWizBrowseGame     = $window.FindName('BtnWizBrowseGame')
$TxtWizGameStatus     = $window.FindName('TxtWizGameStatus')
$PbWizSearch          = $window.FindName('PbWizSearch')
$BtnWizPickOldVersion    = $window.FindName('BtnWizPickOldVersion')
$PbWizImport          = $window.FindName('PbWizImport')
$TxtWizCacheInfo      = $window.FindName('TxtWizCacheInfo')
$TxtWizSaveStatus     = $window.FindName('TxtWizSaveStatus')
$TxtWizBcpackHeader   = $window.FindName('TxtWizBcpackHeader')
$PbWizPrewarm         = $window.FindName('PbWizPrewarm')
$TxtWizBcpackStatus   = $window.FindName('TxtWizBcpackStatus')
$TxtWizDsDir          = $window.FindName('TxtWizDsDir')
$BtnWizDsDir          = $window.FindName('BtnWizDsDir')
$BtnWizPrewarmRetry   = $window.FindName('BtnWizPrewarmRetry')
$BtnWizRunPgo         = $window.FindName('BtnWizRunPgo')
$BoxWizPgoProgress    = $window.FindName('BoxWizPgoProgress')
$TxtWizPgoStatus      = $window.FindName('TxtWizPgoStatus')
$PbWizPgo             = $window.FindName('PbWizPgo')
$TxtWizPgoDetail      = $window.FindName('TxtWizPgoDetail')
$TxtWizFinalSummary   = $window.FindName('TxtWizFinalSummary')
$RbWizSeriesS         = $window.FindName('RbWizSeriesS')
$RbWizSeriesX         = $window.FindName('RbWizSeriesX')
$RbWizPs5Pro          = $window.FindName('RbWizPs5Pro')
$RbWizPotato          = $window.FindName('RbWizPotato')
$BtnPs5ProPreset      = $window.FindName('BtnPs5ProPreset')
$TxtPs5ProPreset      = $window.FindName('TxtPs5ProPreset')
$BtnPs5ProRestore     = $window.FindName('BtnPs5ProRestore')
$RbWizAuto            = $window.FindName('RbWizAuto')
$BoxWizAutoDetails    = $window.FindName('BoxWizAutoDetails')
$TxtWizAutoDetails    = $window.FindName('TxtWizAutoDetails')
$RbWizCtrlCaipi        = $window.FindName('RbWizCtrlCaipi')
$RbWizCtrlPc       = $window.FindName('RbWizCtrlPc')
$BtnWizCreateShortcut = $window.FindName('BtnWizCreateShortcut')
$TxtWizShortcutStatus = $window.FindName('TxtWizShortcutStatus')
$BtnWizPlayNow        = $window.FindName('BtnWizPlayNow')
$BtnWizBack           = $window.FindName('BtnWizBack')
$BtnWizNext           = $window.FindName('BtnWizNext')

# Controles Modo Avancado
$TxtGameDir           = $window.FindName('TxtGameDir')
$BtnBrowseGame        = $window.FindName('BtnBrowseGame')
$TxtCacheDir          = $window.FindName('TxtCacheDir')
$BtnBrowseCache       = $window.FindName('BtnBrowseCache')
$TxtCacheDriveInfo    = $window.FindName('TxtCacheDriveInfo')
$BtnImportCache       = $window.FindName('BtnImportCache')
$TxtDsDir             = $window.FindName('TxtDsDir')
$BtnBrowseDs          = $window.FindName('BtnBrowseDs')
$TxtDsDriveInfo       = $window.FindName('TxtDsDriveInfo')
$TxtWindowTitle       = $window.FindName('TxtWindowTitle')
$TxtWindowIcon        = $window.FindName('TxtWindowIcon')
$BtnBrowseIcon        = $window.FindName('BtnBrowseIcon')
$ChkHideTerminal      = $window.FindName('ChkHideTerminal')
$ChkDiscordPresence   = $window.FindName('ChkDiscordPresence')
$TxtDiscordNote       = $window.FindName('TxtDiscordNote')
$BtnAdvCreateShortcut = $window.FindName('BtnAdvCreateShortcut')
$PanelNvHeap          = $window.FindName('PanelNvHeap')
$TxtNvHeapTitle       = $window.FindName('TxtNvHeapTitle')
$BtnApplyNvHeap       = $window.FindName('BtnApplyNvHeap')
$CmbDlssPreset        = $window.FindName('CmbDlssPreset')
$CmbConsoleModel      = $window.FindName('CmbConsoleModel')
$TxtDlssAutoNote      = $window.FindName('TxtDlssAutoNote')
$CmbFrameGen          = $window.FindName('CmbFrameGen')
$CmbFrameRate         = $window.FindName('CmbFrameRate')
$ChkResidentPipelines = $window.FindName('ChkResidentPipelines')
$ChkPipelineWait      = $window.FindName('ChkPipelineWait')
$ChkReflexSleep       = $window.FindName('ChkReflexSleep')
$ChkNvapiCvv          = $window.FindName('ChkNvapiCvv')
$TxtBCPackTitle       = $window.FindName('TxtBCPackTitle')
$BtnPrewarmBCPack     = $window.FindName('BtnPrewarmBCPack')
$BtnRunPgo            = $window.FindName('BtnRunPgo')
$BtnRestoreBak        = $window.FindName('BtnRestoreBak')
$TxtAdvPgoStatus      = $window.FindName('TxtAdvPgoStatus')
$TxtAdvGameStatus     = $window.FindName('TxtAdvGameStatus')

# Controles da Aba Controles (controls.ini)
$RbCtrlSubGeneral     = $window.FindName('RbCtrlSubGeneral')
$RbCtrlSubOnFoot      = $window.FindName('RbCtrlSubOnFoot')
$RbCtrlSubVehicle     = $window.FindName('RbCtrlSubVehicle')
$PanelCtrlGeneral     = $window.FindName('PanelCtrlGeneral')
$PanelCtrlOnFoot      = $window.FindName('PanelCtrlOnFoot')
$PanelCtrlVehicle     = $window.FindName('PanelCtrlVehicle')
$ListCtrlOnFoot       = $window.FindName('ListCtrlOnFoot')
$ListCtrlVehicle      = $window.FindName('ListCtrlVehicle')
$BtnCtrlOpenIni       = $window.FindName('BtnCtrlOpenIni')
$BtnCtrlReset         = $window.FindName('BtnCtrlReset')
$BtnCtrlSave          = $window.FindName('BtnCtrlSave')
$TxtCtrlFileState     = $window.FindName('TxtCtrlFileState')
$CmbCtrlInputMode     = $window.FindName('CmbCtrlInputMode')
$CmbCtrlPrompts       = $window.FindName('CmbCtrlPrompts')
$RbCtrlBackendCaipi    = $window.FindName('RbCtrlBackendCaipi')
$RbCtrlBackendPc   = $window.FindName('RbCtrlBackendPc')
$BtnCtrlOpenBindings  = $window.FindName('BtnCtrlOpenBindings')
$RbCtrlProfModern     = $window.FindName('RbCtrlProfModern')
$RbCtrlProfClassic    = $window.FindName('RbCtrlProfClassic')
$RbCtrlProfCustom     = $window.FindName('RbCtrlProfCustom')
$SldCtrlSens          = $window.FindName('SldCtrlSens')
$TxtCtrlSensVal       = $window.FindName('TxtCtrlSensVal')
$SldCtrlAdsSens       = $window.FindName('SldCtrlAdsSens')
$TxtCtrlAdsSensVal    = $window.FindName('TxtCtrlAdsSensVal')
$CmbCtrlAutoCenter    = $window.FindName('CmbCtrlAutoCenter')
$ChkCtrlEnabled       = $window.FindName('ChkCtrlEnabled')
$ChkCtrlInvertY       = $window.FindName('ChkCtrlInvertY')
$ChkCtrlWheelInvert   = $window.FindName('ChkCtrlWheelInvert')
$ChkCtrlKbDriving     = $window.FindName('ChkCtrlKbDriving')
$ChkCtrlLmbMelee      = $window.FindName('ChkCtrlLmbMelee')
$ChkCtrlFlightMouse   = $window.FindName('ChkCtrlFlightMouse')
$SldCtrlWalkScale     = $window.FindName('SldCtrlWalkScale')
$TxtCtrlWalkScaleVal  = $window.FindName('TxtCtrlWalkScaleVal')
$SldCtrlDragRange     = $window.FindName('SldCtrlDragRange')
$TxtCtrlDragRangeVal  = $window.FindName('TxtCtrlDragRangeVal')

# Carrega imagem do banner Hero (se existir em assets\banner.png)
$bannerBmp = Load-BitmapSafe $HeroBannerImg
if ($bannerBmp) {
    $HeroBannerBrush.ImageSource = $bannerBmp
}

# ------------------------------------------------------------------------------
# Musica de fundo (baixinho, em loop; pausa enquanto o jogo da perfilacao PGO roda)
# ------------------------------------------------------------------------------
$MusicFile = @((Join-Path $LauncherRoot 'assets\music.mp3'), (Join-Path $LauncherRoot 'music.mp3')) |
    Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
$script:Music = $null
$script:MusicPausedForGame = $false
$MusicIconOn  = 'M 1,4.5 L 3.5,4.5 L 6.5,1.5 L 6.5,10.5 L 3.5,7.5 L 1,7.5 Z M 8.8,4 Q 10,6 8.8,8 M 10.8,2.4 Q 13.3,6 10.8,9.6'
$MusicIconOff = 'M 1,4.5 L 3.5,4.5 L 6.5,1.5 L 6.5,10.5 L 3.5,7.5 L 1,7.5 Z M 9,4 L 13,8 M 13,4 L 9,8'

function Start-LauncherMusic {
    if (-not $MusicFile -or $script:Music) { return }
    try {
        $mp = New-Object System.Windows.Media.MediaPlayer
        $mp.Volume = [math]::Min(1.0, [math]::Max(0.0, [double]$MUSIC_VOLUME))
        $mp.Add_MediaEnded({ try { $script:Music.Position = [TimeSpan]::Zero; $script:Music.Play() } catch {} })
        $mp.Add_MediaFailed({ param($s, $e) Write-LauncherErrorLog "Musica do launcher nao tocou ($MusicFile): $($e.ErrorException.Message)" })
        $mp.Open((New-Object System.Uri($MusicFile)))
        $script:Music = $mp
        if (-not $cfg.MusicMuted) { $mp.Play() }
    } catch {
        Write-LauncherErrorLog "Musica do launcher: $($_.Exception.Message)"
    }
}

function Update-MusicButton {
    if (-not $MusicFile) { $BtnMusic.Visibility = 'Collapsed'; return }
    $PathMusicIcon.Data = [System.Windows.Media.Geometry]::Parse($(if ($cfg.MusicMuted) { $MusicIconOff } else { $MusicIconOn }))
    $BtnMusic.ToolTip = if ($cfg.MusicMuted) { 'Música desligada: clique para ligar' } else { 'Música: clique para desligar' }
}

function Switch-LauncherMusic {
    $cfg.MusicMuted = -not $cfg.MusicMuted
    Save-Config $cfg
    if ($script:Music) {
        if ($cfg.MusicMuted) { $script:Music.Pause() } elseif (-not $script:MusicPausedForGame) { $script:Music.Play() }
    }
    Update-MusicButton
}

# Chamado a cada tick dos watchers: o jogo aberto pela perfilacao PGO cala a musica.
function Sync-MusicWithGame {
    if (-not $script:Music) { return }
    $gameUp = $false
    foreach ($w in @($script:Watchers)) {
        if ($w.Proc -and ($w.Name -in @('pgo-pipelines', 'pgo-profile'))) {
            try { if (-not $w.Proc.HasExited) { $gameUp = $true } } catch {}
        }
    }
    if ($gameUp -and -not $script:MusicPausedForGame) {
        $script:MusicPausedForGame = $true
        $script:Music.Pause()
    } elseif (-not $gameUp -and $script:MusicPausedForGame) {
        $script:MusicPausedForGame = $false
        if (-not $cfg.MusicMuted) { $script:Music.Play() }
    }
}

$script:WizStep = 1
$script:IsSimpleMode = ($cfg.UiMode -ne 'Advanced')
$script:Busy = $false
$script:GameSearchStarted = $false
$script:PrewarmRunning = $false
$script:PrewarmDone = $false
$script:NvRunning = $false
$script:NativeRunning = $false
$script:NativeStopped = $false
$script:NativeOffered = $false   # a etapa 4 comeca sozinha so na primeira vez
$script:NativeNext = ''          # o que fazer quando a preparacao terminar: '', 'play' ou 'pgo'
$script:NativeFirst = $null
$script:NativeTried = $false
$script:PgoRunning = $false
$script:SaveImportedFrom = $null
$script:SyncingText = $false

$PrewarmLog   = Join-Path $LogsDir 'prewarm.log'
$ImportLog    = Join-Path $LogsDir 'import-cache.log'
$DsMoveLog    = Join-Path $LogsDir 'mover-texturas.log'
$PgoBuildLog  = Join-Path $LogsDir 'pgo-build.log'
$PgoDepsLog   = Join-Path $LogsDir 'pgo-deps.log'
$PlayLog      = Join-Path $LogsDir 'play.log'
$PgoDataDir   = Join-Path $BinDir 'pgo-data'
$PgoInstrFlag = Join-Path $PgoDataDir ("instrumented-{0}.flag" -f $PgoVariant)
# Perfil de cada variante na sua pasta (o pgo-builder.ps1 usa a mesma).
$PgoVariantData = Join-Path $PgoDataDir $PgoVariant
$PgoReportFile  = Join-Path $PgoVariantData 'use-report.json'

function Select-ComboByTag($combo, [string]$tagVal) {
    foreach ($item in $combo.Items) {
        if ([string]$item.Tag -eq $tagVal) {
            $combo.SelectedItem = $item
            return
        }
    }
    if ($combo.Items.Count -gt 0) { $combo.SelectedIndex = 0 }
}

function Test-GameDir([string]$Dir) {
    if (-not $Dir) { return $false }
    try { return [System.IO.File]::Exists((Join-Path $Dir 'game_scarlett_master.exe')) } catch { return $false }
}

function Format-Elapsed([datetime]$Since) {
    $t = (Get-Date) - $Since
    return ('{0:00}:{1:00}' -f [int][math]::Floor($t.TotalMinutes), $t.Seconds)
}

function Read-LogTailText([string]$Path, [int]$Bytes = 4096) {
    if (-not $Path -or -not (Test-Path $Path)) { return '' }
    try {
        $fs = [System.IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite')
        try {
            $len = $fs.Length
            $start = [math]::Max(0, $len - $Bytes)
            $fs.Position = $start
            $buf = New-Object byte[] ([int]($len - $start))
            [void]$fs.Read($buf, 0, $buf.Length)
            return (Remove-Ansi ([System.Text.Encoding]::UTF8.GetString($buf)))
        } finally { $fs.Close() }
    } catch { return '' }
}

function Get-LastLogLine([string]$Path) {
    $lines = @((Read-LogTailText $Path 4096) -split "`r?`n" | Where-Object { $_.Trim() -ne '' })
    if ($lines.Count -eq 0) { return '' }
    $l = $lines[$lines.Count - 1].Trim()
    if ($l.Length -gt 170) { $l = $l.Substring(0, 167) + '...' }
    return $l
}

function Get-ExitCodeSafe($Proc) {
    try {
        $c = $Proc.ExitCode
        if ($null -eq $c) { return -1 }
        return [int]$c
    } catch { return -1 }
}

function Start-HiddenProcess([string]$File, [string]$Arguments, [string]$WorkDir = $LauncherRoot) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $File
    $psi.Arguments = $Arguments
    $psi.WorkingDirectory = $WorkDir
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Hidden
    return [System.Diagnostics.Process]::Start($psi)
}

function Get-DirSizeGB([string]$Dir) {
    if (-not (Test-Path $Dir)) { return 0.0 }
    $sum = (Get-ChildItem $Dir -Recurse -File -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum
    return [math]::Round(([double]$sum) / 1GB, 2)
}

function Get-RealPath([string]$Path) {
    try {
        $full = [System.IO.Path]::GetFullPath($Path).TrimEnd('\')
        $item = Get-Item -LiteralPath $full -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -and $item.Target) {
            $t = @($item.Target)[0]
            if ($t) { return [System.IO.Path]::GetFullPath($t).TrimEnd('\') }
        }
        return $full
    } catch { return $Path }
}

function Show-NoticeDialog([string]$Title, [string]$Text, [string]$ButtonText = 'Entendi') {
    $nXaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="Caipirinha Launcher" Width="640" SizeToContent="Height" WindowStartupLocation="CenterOwner"
        Background="#14161A" Foreground="#E6EAF0" FontFamily="Segoe UI" ResizeMode="NoResize">
    <StackPanel Margin="22">
        <TextBlock x:Name="NTitle" FontSize="19" FontWeight="Bold" Foreground="#F5C451" TextWrapping="Wrap"/>
        <TextBlock x:Name="NText" FontSize="14" Foreground="#E6EAF0" TextWrapping="Wrap" Margin="0,12,0,18" LineHeight="21"/>
        <Button x:Name="NOk" HorizontalAlignment="Right" Height="40" Padding="22,0" Background="#238636" BorderBrush="#2EA043" Foreground="#FFFFFF" FontWeight="Bold" FontSize="14"/>
    </StackPanel>
</Window>
'@
    $d = [Windows.Markup.XamlReader]::Parse($nXaml)
    $d.FindName('NTitle').Text = $Title
    $d.FindName('NText').Text = $Text
    $btn = $d.FindName('NOk')
    $btn.Content = $ButtonText
    $script:NoticeDialog = $d
    $btn.Add_Click({ $script:NoticeDialog.DialogResult = $true; $script:NoticeDialog.Close() })
    if ($window.IsLoaded) { $d.Owner = $window } else { $d.WindowStartupLocation = 'CenterScreen' }
    return [bool]$d.ShowDialog()
}

# Janela com ate tres botoes: devolve 'A' (verde), 'B' ou $null (Cancelar / fechou).
function Show-ChoiceDialog([string]$Title, [string]$Text, [string]$AText, [string]$BText, [string]$CancelText = 'Cancelar') {
    $cXaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="Caipirinha Launcher" Width="660" SizeToContent="Height" WindowStartupLocation="CenterOwner"
        Background="#14161A" Foreground="#E6EAF0" FontFamily="Segoe UI" ResizeMode="NoResize">
    <StackPanel Margin="22">
        <TextBlock x:Name="CTitle" FontSize="19" FontWeight="Bold" Foreground="#F5C451" TextWrapping="Wrap"/>
        <TextBlock x:Name="CText" FontSize="14" Foreground="#E6EAF0" TextWrapping="Wrap" Margin="0,12,0,18" LineHeight="21"/>
        <StackPanel Orientation="Horizontal" HorizontalAlignment="Right">
            <Button x:Name="CCancel" Height="40" Padding="18,0" Margin="0,0,10,0" Background="#2A2F37" BorderBrush="#3A404A" Foreground="#E6EAF0" FontSize="14"/>
            <Button x:Name="CB" Height="40" Padding="18,0" Margin="0,0,10,0" Background="#1F3A5F" BorderBrush="#2A4E7C" Foreground="#FFFFFF" FontWeight="Bold" FontSize="14"/>
            <Button x:Name="CA" Height="40" Padding="18,0" Background="#238636" BorderBrush="#2EA043" Foreground="#FFFFFF" FontWeight="Bold" FontSize="14"/>
        </StackPanel>
    </StackPanel>
</Window>
'@
    $d = [Windows.Markup.XamlReader]::Parse($cXaml)
    $d.FindName('CTitle').Text = $Title
    $d.FindName('CText').Text = $Text
    $d.FindName('CA').Content = $AText
    $d.FindName('CB').Content = $BText
    $d.FindName('CCancel').Content = $CancelText
    $script:ChoiceDialog = $d
    $script:ChoiceResult = $null
    $d.FindName('CA').Add_Click({ $script:ChoiceResult = 'A'; $script:ChoiceDialog.Close() })
    $d.FindName('CB').Add_Click({ $script:ChoiceResult = 'B'; $script:ChoiceDialog.Close() })
    $d.FindName('CCancel').Add_Click({ $script:ChoiceResult = $null; $script:ChoiceDialog.Close() })
    if ($window.IsLoaded) { $d.Owner = $window } else { $d.WindowStartupLocation = 'CenterScreen' }
    [void]$d.ShowDialog()
    return $script:ChoiceResult
}

# ------------------------------------------------------------------------------
# Tarefas em segundo plano (a janela nunca congela e nenhum terminal aparece)
# ------------------------------------------------------------------------------
$script:Watchers = New-Object System.Collections.ArrayList
$script:InTick = $false
$script:Ticker = New-Object System.Windows.Threading.DispatcherTimer
$script:Ticker.Interval = [TimeSpan]::FromMilliseconds(800)
$script:Ticker.Add_Tick({
    if ($script:InTick) { return }
    $script:InTick = $true
    try {
        Invoke-WatcherTick
    } catch {
        $e = $_
        $script:PrewarmRunning = $false
        $script:NativeRunning = $false
        $script:PgoRunning = $false
        Set-WizBusy $false
        $detail = "$($e.Exception.GetType().FullName): $($e.Exception.Message)`r`n`r`n$($e.ScriptStackTrace)"
        Show-ErrorDialog "Erro inesperado (tarefa em segundo plano)" $e.Exception.Message $detail
    } finally {
        $script:InTick = $false
    }
})

function Add-Watcher([hashtable]$W) {
    $W.Started = Get-Date
    [void]$script:Watchers.Add($W)
    if (-not $script:Ticker.IsEnabled) { $script:Ticker.Start() }
}

function Invoke-WatcherTick {
    foreach ($w in @($script:Watchers)) {
        $done = $false
        if ($w.Proc) {
            try { $done = $w.Proc.HasExited } catch { $done = $true }
        } elseif ($w.Handle) {
            $done = $w.Handle.IsCompleted
        }
        if (-not $done -and $w.OnTick) { & $w.OnTick $w }
        if ($done) {
            [void]$script:Watchers.Remove($w)
            if ($w.OnDone) { & $w.OnDone $w }
        }
    }
    Sync-MusicWithGame
    if ($script:Watchers.Count -eq 0) { $script:Ticker.Stop() }
}

function Set-WizBusy([bool]$IsBusy) {
    $script:Busy = $IsBusy
    $BtnWizBack.IsEnabled = -not $IsBusy
    $BtnWizNext.IsEnabled = -not $IsBusy
    $BtnWizPlayNow.IsEnabled = -not $IsBusy
    $BtnToggleMode.IsEnabled = -not $IsBusy
    $BtnPlay.IsEnabled = -not $IsBusy
}

# ------------------------------------------------------------------------------
# Status na tela
# ------------------------------------------------------------------------------
function Set-FooterStatus([string]$Text, [string]$Tone = 'ok') {
    $TxtStatusFooter.Text = $Text
    $color = switch ($Tone) {
        'warn'  { '#FFBE4F' }
        'info'  { '#5CC4FF' }
        'error' { '#FF5E7E' }
        default { '#3CE398' }
    }
    $DotFooterStatus.Fill = $color
}

function Set-GameStateUI([string]$Wiz, [string]$Adv, [string]$Side, [string]$Color) {
    $TxtWizGameStatus.Text = $Wiz
    $TxtWizGameStatus.Foreground = $Color
    $TxtAdvGameStatus.Text = $Adv
    $TxtAdvGameStatus.Foreground = $Color
    $TxtSideGameState.Text = $Side
    $TxtSideGameState.Foreground = $Color
    $DotSideGameState.Fill = $Color
}

function Update-GameStatusUI {
    $gDir = $TxtGameDir.Text.Trim()
    $script:SyncingText = $true
    if ($TxtWizGameDir.Text -ne $gDir) { $TxtWizGameDir.Text = $gDir }
    $script:SyncingText = $false
    if (Test-GameDir $gDir) {
        Set-GameStateUI "OK $([char]0x2014) game_scarlett_master.exe encontrado!" "Executável encontrado" "Pronto" '#3CE398'
    } elseif ($gDir) {
        Set-GameStateUI "Atenção: 'game_scarlett_master.exe' não encontrado nesta pasta." "Executável não encontrado" "Pasta inválida" '#FFBE4F'
    } else {
        Set-GameStateUI "Selecione a pasta do jogo para continuar." "Selecione a pasta" "Sem pasta" '#FFBE4F'
    }
}

function Update-CacheStatusUI {
    $cDir = if ($TxtCacheDir.Text.Trim().Length -gt 0) { $TxtCacheDir.Text.Trim() } else { $DefaultCache }
    $di = Get-DriveInfo $cDir
    $warn = if (-not $di.IsSsd) { '  [ATENÇÃO: HD mecânico! Recomenda-se SSD/NVMe]' } else { '' }
    $driveColor = if ($di.IsSsd) { '#5CC4FF' } else { '#FFBE4F' }
    $TxtCacheDriveInfo.Text = "Disco $($di.Drive) ($($di.Media)) $([char]0x2014) $($di.FreeGB) GB livres$warn"
    $TxtCacheDriveInfo.Foreground = $driveColor
    $TxtSideDrive.Text = "Cache: $($di.Drive) $($di.Media) · $($di.FreeGB) GB"
    $TxtSideDrive.Foreground = $driveColor
    $dsDir = if ($cfg.DStorageDir) { $cfg.DStorageDir } else { Join-Path $cDir 'dstorage' }
    $dsReady = (Get-DirSizeGB $dsDir) -ge 10
    if ($dsReady) {
        $TxtBCPackTitle.Text = "Pré-aquecer texturas BCPack (prewarm-dstorage) $([char]0x2014) CACHE PRONTO!"
    } else {
        $TxtBCPackTitle.Text = "Pré-aquecer texturas BCPack (prewarm-dstorage) $([char]0x2014) RESOLVE STUTTERS"
    }
    Update-DStorageUI
}

function Update-NvHeapUI {
    if (-not $gpu.IsNvidia) {
        $TxtNvHeapBadge.Text = if ($gpu.IsAmd) { "Modo traduzido · FSR" } else { "NVIDIA Heap: N/A" }
        $TxtNvHeapBadge.Foreground = '#D4CCE8'
        $DotNvHeapBadge.Fill = '#5CC4FF'
        $BadgeNvHeap.Background = '#D8141C2E'
        $BadgeNvHeap.BorderBrush = '#315482'
        $PanelNvHeap.Visibility = 'Collapsed'
        return
    }
    $TxtNvHeapTitle.Text = "NVIDIA Shader Heap (nv-profile --mb $($gpu.NvHeapMb)) $([char]0x2014) $($gpu.VramGB) GB VRAM"
    if ($cfg.NvProfileApplied) {
        $TxtNvHeapBadge.Text = "NVIDIA Heap: Aplicado ($($gpu.NvHeapMb) MB)"
        $TxtNvHeapBadge.Foreground = '#B9F7DA'
        $DotNvHeapBadge.Fill = '#3CE398'
        $BadgeNvHeap.Background = '#DE0E261E'
        $BadgeNvHeap.BorderBrush = '#257058'
    } else {
        $TxtNvHeapBadge.Text = "NVIDIA Heap: Pendente ($($gpu.NvHeapMb) MB)"
        $TxtNvHeapBadge.Foreground = '#FFE1A8'
        $DotNvHeapBadge.Fill = '#FFBE4F'
        $BadgeNvHeap.Background = '#E02B1F10'
        $BadgeNvHeap.BorderBrush = '#C88B2E'
    }
}

function Update-WindowBranding {
    $t = if ($TxtWindowTitle.Text.Trim().Length -gt 0) { $TxtWindowTitle.Text.Trim() } else { $DEFAULT_GAME_TITLE }
    $window.Title = "$t - Launcher"
    $TxtHeaderTitle.Text = $t
    $TxtTitleBarLabel.Text = $t.ToUpper()

    $iconPath = $TxtWindowIcon.Text.Trim()
    if (-not $iconPath -or -not (Test-Path $iconPath)) {
        $iconPath = Get-DefaultIconPath
    }
    if ($iconPath -and (Test-Path $iconPath)) {
        $iconBmp = Load-BitmapSafe $iconPath
        if ($iconBmp) {
            # O icone padrao tem um .ico com desenhos proprios para os tamanhos pequenos da barra de tarefas.
            $winIcon = $iconBmp
            $ico = if ($iconPath -ieq (Get-DefaultIconPath)) { Join-Path $LauncherRoot 'launcher-exe\launcher.ico' } elseif ($iconPath -like '*.ico') { $iconPath } else { '' }
            if ($ico -and (Test-Path -LiteralPath $ico)) {
                try {
                    $winIcon = [System.Windows.Media.Imaging.BitmapFrame]::Create((New-Object System.Uri([System.IO.Path]::GetFullPath($ico))), [System.Windows.Media.Imaging.BitmapCreateOptions]::None, [System.Windows.Media.Imaging.BitmapCacheOption]::OnLoad)
                } catch { $winIcon = $iconBmp }
            }
            $window.Icon = $winIcon
            $ImgTitleBarIcon.Source = $iconBmp
            $ImgHeroLogo.Source = $iconBmp
        }
    }
}

function Pull-UiToConfig {
    $cfg.GameDir            = $TxtGameDir.Text.Trim()
    $cfg.CacheDir           = $TxtCacheDir.Text.Trim()
    $cfg.WindowTitle        = $TxtWindowTitle.Text.Trim()
    $cfg.WindowIcon         = $TxtWindowIcon.Text.Trim()
    $cfg.HideTerminal       = [bool]$ChkHideTerminal.IsChecked
    $cfg.DiscordPresence    = [bool]$ChkDiscordPresence.IsChecked
    $cfg.DlssPreset         = [string]$CmbDlssPreset.SelectedItem.Tag
    $cfg.ConsoleModel       = [string]$CmbConsoleModel.SelectedItem.Tag
    $cfg.Renderer           = [string]$CmbRenderer.SelectedItem.Tag
    $cfg.FrameGen           = [string]$CmbFrameGen.SelectedItem.Tag
    $cfg.FrameRate          = [string]$CmbFrameRate.SelectedItem.Tag
    $cfg.ResidentPipelines  = [bool]$ChkResidentPipelines.IsChecked
    $cfg.PipelineWaitBudget = [bool]$ChkPipelineWait.IsChecked
    $cfg.SkipReflexSleep    = [bool]$ChkReflexSleep.IsChecked
    $cfg.NvapiCvv           = [bool]$ChkNvapiCvv.IsChecked
    $cfg.ControlsMode       = [string]$CmbCtrlInputMode.SelectedItem.Tag
    $cfg.ControlsBackend    = if ($RbCtrlBackendPc.IsChecked) { 'pc' } else { 'caipi' }
    $cfg.PromptsStyle       = [string]$CmbCtrlPrompts.SelectedItem.Tag
    $cfg.UiMode             = if ($script:IsSimpleMode) { 'Simple' } else { 'Advanced' }
}

# ------------------------------------------------------------------------------
# Assistente (modo simples)
# ------------------------------------------------------------------------------
function Update-WizardStepperUI([int]$step) {
    for ($i = 0; $i -lt $WizNavRows.Count; $i++) {
        $idx = $i + 1
        if ($idx -lt $step) {
            $WizNavRows[$i].Background = '#151228'
            $WizNavRows[$i].BorderBrush = '#282047'
            $WizNavRows[$i].Cursor = 'Hand'
            $WizNavDots[$i].Background = '#143B2E'
            $WizNavDots[$i].BorderBrush = '#3CE398'
            $WizNavNums[$i].Text = [string][char]0x2713
            $WizNavNums[$i].Foreground = '#3CE398'
            $WizNavTxts[$i].Foreground = '#C8F5E1'
            $WizNavTxts[$i].FontWeight = 'SemiBold'
        } elseif ($idx -eq $step) {
            $WizNavRows[$i].Background = '#221A3D'
            $WizNavRows[$i].BorderBrush = '#4B3780'
            $WizNavRows[$i].Cursor = 'Arrow'
            $WizNavDots[$i].Background = '#FF3B9A'
            $WizNavDots[$i].BorderBrush = '#FF82BE'
            $WizNavNums[$i].Text = "$idx"
            $WizNavNums[$i].Foreground = '#FFFFFF'
            $WizNavTxts[$i].Foreground = '#FFFFFF'
            $WizNavTxts[$i].FontWeight = 'SemiBold'
        } else {
            $WizNavRows[$i].Background = 'Transparent'
            $WizNavRows[$i].BorderBrush = 'Transparent'
            $WizNavRows[$i].Cursor = 'Arrow'
            $WizNavDots[$i].Background = '#1B1630'
            $WizNavDots[$i].BorderBrush = '#352B58'
            $WizNavNums[$i].Text = "$idx"
            $WizNavNums[$i].Foreground = '#8F84B0'
            $WizNavTxts[$i].Foreground = '#9C91BA'
            $WizNavTxts[$i].FontWeight = 'Normal'
        }
    }
}

function Show-WizardStep([int]$step) {
    $script:WizStep = $step
    $PbWizard.Value = $step
    $titles = @(
        "Etapa 1 de 6 - Pasta do Jogo",
        "Etapa 2 de 6 - Recuperar o save da versão anterior",
        "Etapa 3 de 6 - Pré-aquecimento de texturas",
        "Etapa 4 de 6 - Pipelines do modo nativo",
        "Etapa 5 de 6 - Build PGO otimizada (opcional)",
        "Etapa 6 de 6 - Pronto para jogar!"
    )
    $TxtWizStepLabel.Text = $titles[$step - 1]
    for ($i = 0; $i -lt $WizSteps.Count; $i++) {
        $WizSteps[$i].Visibility = if (($i + 1) -eq $step) { 'Visible' } else { 'Collapsed' }
    }
    Update-WizardStepperUI $step
    if (-not $script:IsSimpleMode) { return }
    $BtnWizBack.Visibility = if ($step -gt 1) { 'Visible' } else { 'Collapsed' }
    if ($step -eq 6) {
        $BtnWizNext.Visibility = 'Collapsed'
        $BtnWizPlayNow.Visibility = 'Visible'
        $cfg.SetupDone = $true
        Pull-UiToConfig
        Save-Config $cfg
        Ensure-DirectPlayCmd | Out-Null
        switch ($cfg.ConsoleModel) {
            'auto'     { $RbWizAuto.IsChecked = $true }
            'series-x' { $RbWizSeriesX.IsChecked = $true }
            'ps5-pro'  { $RbWizPs5Pro.IsChecked = $true }
            'potato'   { $RbWizPotato.IsChecked = $true }
            default    { $RbWizSeriesS.IsChecked = $true }
        }
        if ($cfg.ControlsBackend -eq 'pc') {
            $RbWizCtrlPc.IsChecked = $true
        } else {
            $RbWizCtrlCaipi.IsChecked = $true
        }
        Update-WizFinalSummary
    } else {
        $BtnWizNext.Visibility = 'Visible'
        $BtnWizPlayNow.Visibility = 'Collapsed'
        $BtnWizNext.Content = switch ($step) {
            2 { "Pular >" }
            4 { if ((Test-UseNative $cfg $gpu) -and -not (Test-NativeReady $cfg $gpu)) { "Pular >" } else { "Avançar >" } }
            5 { "Pular >" }
            default { "Avançar >" }
        }
    }
    if ($step -eq 1 -and -not $script:GameSearchStarted -and $window.IsLoaded) { Start-GameSearch }
    if ($step -eq 3 -and -not $script:PrewarmDone -and -not $script:PrewarmRunning) { Start-WizPrewarm }
    if ($step -eq 4 -and -not $script:NativeRunning) {
        Update-NativeUI
        if (-not $script:NativeOffered -and $window.IsLoaded -and (Test-UseNative $cfg $gpu) -and -not (Test-NativeReady $cfg $gpu)) {
            [void](Start-NativePrep)
        }
    }
}

function Update-WizFinalSummary {
    $cDir = Resolve-EffectiveCacheDir $cfg
    $consoleLabel = switch ($cfg.ConsoleModel) {
        'auto'     { "Modo Automático ($($autoProfile.ConsoleLabel))" }
        'series-x' { 'Modo Series X' }
        'ps5-pro'  { 'Preset PS5 Pro (60 FPS RTX)' }
        'potato'   { 'Modo Batata (720p, sem Ray Tracing, DLSS/FSR Desempenho)' }
        'default'  { 'Configuração do menu do jogo' }
        default    { 'Modo Series S' }
    }
    $ctrlLabel = if ($cfg.ControlsBackend -eq 'pc') { 'Estilo PC' } else { 'Padrão (Atual)' }
    $extra = "`n- Gráficos: $(Get-RendererLabel)"
    if ($cfg.ConsoleModel -eq 'auto') {
        $extra += "`n- Perfil automático: $($autoProfile.SummaryShort)"
        $BoxWizAutoDetails.Visibility = 'Visible'
        $TxtWizAutoDetails.Text = $autoProfile.SummaryDetail
    } else {
        $BoxWizAutoDetails.Visibility = 'Collapsed'
        if ($gpu.VeryLowVram) {
            $extra += "`n- GPU com $($gpu.VramGB) GB: sem RT na VRAM e texturas (F10) padrão 2 níveis abaixo"
        } elseif ($gpu.LowVram) {
            $texWord = if (Test-UseNative $cfg $gpu) { 'completas' } else { 'padrão 1 nível abaixo' }
            $extra += "`n- GPU com $($gpu.VramGB) GB: sem RT na VRAM e texturas (F10) $texWord"
        }
    }
    $TxtWizFinalSummary.Text = "- Jogo: $($cfg.GameDir)`n- Cache: $cDir`n- Modo: $consoleLabel | DLSS: $($cfg.DlssPreset) | Controles: $ctrlLabel$extra`n- Atalho direto gerado: Jogar-Direto.cmd"
}

function Update-Ps5ProPresetUI {
    $active = Test-Ps5ProPresetActive $cfg $gpu
    $hasBak = Test-Path (Get-Ps5ProBackupPath $cfg)
    $conv = New-Object System.Windows.Media.BrushConverter
    if ($active) {
        $TxtPs5ProPreset.Text = '★ PS5 Pro (Ativo)'
        $TxtPs5ProPreset.Foreground = $conv.ConvertFromString('#FFFFFF')
        $BtnPs5ProPreset.Background = $conv.ConvertFromString('#3E1433')
        $BtnPs5ProPreset.BorderBrush = $conv.ConvertFromString('#FF3B9A')
        $BtnPs5ProPreset.BorderThickness = (New-Object System.Windows.Thickness 1.5)
    } else {
        $TxtPs5ProPreset.Text = '★ PS5 Pro'
        $TxtPs5ProPreset.Foreground = $conv.ConvertFromString('#E2DAF5')
        $BtnPs5ProPreset.Background = $conv.ConvertFromString('#1B1630')
        $BtnPs5ProPreset.BorderBrush = $conv.ConvertFromString('#3A2E63')
        $BtnPs5ProPreset.BorderThickness = (New-Object System.Windows.Thickness 1)
    }
    if (-not $script:IsSimpleMode -and $hasBak) {
        $BtnPs5ProRestore.Visibility = 'Visible'
    } else {
        $BtnPs5ProRestore.Visibility = 'Collapsed'
    }
}

function Apply-UiMode {
    if ($script:IsSimpleMode) {
        $PanelSimpleMode.Visibility = 'Visible'
        $PanelAdvancedMode.Visibility = 'Collapsed'
        $NavWizardPanel.Visibility = 'Visible'
        $NavAdvancedPanel.Visibility = 'Collapsed'
        $BtnPs5ProPreset.Visibility = 'Collapsed'
        $BtnPs5ProRestore.Visibility = 'Collapsed'
        $BtnSaveOnly.Visibility = 'Collapsed'
        $BtnPlay.Visibility = 'Collapsed'
        $TxtToggleModeLabel.Text = 'Modo Avançado'
        Show-WizardStep $script:WizStep
    } else {
        $PanelSimpleMode.Visibility = 'Collapsed'
        $PanelAdvancedMode.Visibility = 'Visible'
        $NavWizardPanel.Visibility = 'Collapsed'
        $NavAdvancedPanel.Visibility = 'Visible'
        $BtnWizBack.Visibility = 'Collapsed'
        $BtnWizNext.Visibility = 'Collapsed'
        $BtnWizPlayNow.Visibility = 'Collapsed'
        $BtnPs5ProPreset.Visibility = 'Visible'
        $BtnSaveOnly.Visibility = 'Visible'
        $BtnPlay.Visibility = 'Visible'
        $TxtToggleModeLabel.Text = 'Modo Simples'
        Update-Ps5ProPresetUI
    }
}

# ------------------------------------------------------------------------------
# Etapa 1: busca inteligente da pasta do jogo (em segundo plano)
# ------------------------------------------------------------------------------
$GameSearchScript = {
    param([string]$LauncherRoot, [string[]]$Known)
    $exe = 'game_scarlett_master.exe'
    $skip = @('windows', 'windows.old', '$recycle.bin', 'system volume information', 'programdata', 'appdata',
        'recovery', 'perflogs', 'config.msi', '$winreagent', '$sysreset', 'windowsapps', 'winsxs', 'msocache',
        'node_modules', '.git', '.cargo', '.rustup', 'target', 'target-pgo-gen', 'target-pgo-use', 'target-native',
        'onedrivetemp', 'pipelines', 'dstorage', 'shader-replace')
    $hit = {
        param($d)
        try { return [System.IO.File]::Exists([System.IO.Path]::Combine($d, $exe)) } catch { return $false }
    }
    foreach ($k in @($Known)) { if ($k -and (& $hit $k)) { return $k } }

    $deadline = (Get-Date).AddSeconds(45)
    $visited = 0
    $budget = 400000
    $level = New-Object 'System.Collections.Generic.List[string]'

    # Perto do launcher primeiro (pasta pai e irmas)
    $parent = Split-Path $LauncherRoot -Parent
    if ($parent) { $level.Add($parent) }
    try {
        foreach ($drv in [System.IO.DriveInfo]::GetDrives()) {
            try {
                if ($drv.IsReady -and ($drv.DriveType -eq 'Fixed' -or $drv.DriveType -eq 'Removable')) {
                    $level.Add($drv.RootDirectory.FullName)
                }
            } catch {}
        }
    } catch {}

    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    for ($depth = 0; $depth -le 6 -and $level.Count -gt 0; $depth++) {
        $next = New-Object 'System.Collections.Generic.List[string]'
        foreach ($dir in $level) {
            if (-not $seen.Add($dir)) { continue }
            if ((Get-Date) -gt $deadline -or $visited -gt $budget) { return '' }
            $visited++
            if (& $hit $dir) { return $dir }
            try {
                $di = New-Object System.IO.DirectoryInfo($dir)
                foreach ($sub in $di.EnumerateDirectories()) {
                    try {
                        $attr = $sub.Attributes
                        if ($attr -band [System.IO.FileAttributes]::ReparsePoint) { continue }
                        if (($attr -band [System.IO.FileAttributes]::System) -and ($attr -band [System.IO.FileAttributes]::Hidden)) { continue }
                        if ($skip -contains $sub.Name.ToLowerInvariant()) { continue }
                        $next.Add($sub.FullName)
                    } catch {}
                }
            } catch {}
        }
        $level = $next
    }
    return ''
}

function Start-GameSearch {
    $script:GameSearchStarted = $true
    $current = $TxtGameDir.Text.Trim()
    if (Test-GameDir $current) {
        Complete-GameFound $current
        return
    }
    $PbWizSearch.Visibility = 'Visible'
    $PbWizSearch.IsIndeterminate = $true
    $TxtWizGameStatus.Text = "Procurando a pasta do jogo nos seus discos... (pode levar alguns segundos)"
    $TxtWizGameStatus.Foreground = '#8CC4FF'
    Set-WizBusy $true
    $known = @($cfg.GameDir, $LauncherRoot, (Split-Path $LauncherRoot -Parent)) | Where-Object { $_ }
    $ps = [PowerShell]::Create()
    [void]$ps.AddScript($GameSearchScript.ToString()).AddArgument($LauncherRoot).AddArgument([string[]]$known)
    $h = $ps.BeginInvoke()
    Add-Watcher @{ Name = 'game-search'; Ps = $ps; Handle = $h; OnDone = 'Complete-GameSearch' }
}

function Complete-GameSearch($w) {
    $found = ''
    try {
        $out = $w.Ps.EndInvoke($w.Handle)
        foreach ($o in $out) { if ($o -and [string]$o -ne '') { $found = [string]$o } }
    } catch {
        Write-LauncherErrorLog "Busca automatica do jogo falhou: $($_.Exception.Message)"
    }
    try { $w.Ps.Dispose() } catch {}
    $PbWizSearch.Visibility = 'Collapsed'
    $PbWizSearch.IsIndeterminate = $false
    Set-WizBusy $false
    if (Test-GameDir $found) {
        Complete-GameFound $found
        return
    }
    $TxtWizGameStatus.Text = "Nao encontramos o jogo automaticamente. Escolha a pasta onde o jogo esta (onde fica o game_scarlett_master.exe)."
    $TxtWizGameStatus.Foreground = '#F5C451'
    [System.Windows.MessageBox]::Show("Nao encontramos a pasta do jogo automaticamente.`n`nNa proxima janela, selecione a pasta onde o jogo esta instalado (a que contem o arquivo game_scarlett_master.exe).", "Pasta do jogo", "OK", "Information") | Out-Null
    Do-BrowseGame
}

function Complete-GameFound([string]$Dir) {
    $TxtGameDir.Text = $Dir
    Update-GameStatusUI
    Pull-UiToConfig
    Save-Config $cfg
    $TxtWizGameStatus.Text = "[OK] Jogo encontrado em: $Dir"
    $TxtWizGameStatus.Foreground = '#7EE787'
    $TxtStatusFooter.Text = "Jogo encontrado em: $Dir"
    if ($script:IsSimpleMode -and $script:WizStep -eq 1) { Show-WizardStep 2 }
}

function Resolve-GameDirFromPick([string]$Picked) {
    if (Test-GameDir $Picked) { return $Picked }
    # Aceita tambem a pasta "de cima" (ex.: XboxGames\Jogo -> XboxGames\Jogo\Content)
    foreach ($sub in @(Get-ChildItem -LiteralPath $Picked -Directory -ErrorAction SilentlyContinue)) {
        if (Test-GameDir $sub.FullName) { return $sub.FullName }
        foreach ($sub2 in @(Get-ChildItem -LiteralPath $sub.FullName -Directory -ErrorAction SilentlyContinue)) {
            if (Test-GameDir $sub2.FullName) { return $sub2.FullName }
        }
    }
    return $null
}

function Do-BrowseGame {
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = "Selecione a pasta do jogo (onde fica game_scarlett_master.exe)"
    if ($dlg.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) { return }
    $dir = Resolve-GameDirFromPick $dlg.SelectedPath
    if (-not $dir) {
        $TxtGameDir.Text = $dlg.SelectedPath
        Update-GameStatusUI
        [System.Windows.MessageBox]::Show("A pasta selecionada nao contem o arquivo 'game_scarlett_master.exe':`n$($dlg.SelectedPath)`n`nSelecione a pasta onde o jogo esta instalado.", "Pasta do jogo", "OK", "Warning") | Out-Null
        return
    }
    Complete-GameFound $dir
}

# ------------------------------------------------------------------------------
# Etapa 2: recuperar o save (e o que servir) da versão anterior
# ------------------------------------------------------------------------------
function Find-OldDataDir([string]$basePath) {
    if (-not $basePath -or -not (Test-Path $basePath)) { return $null }
    $currentNorm = [System.IO.Path]::GetFullPath($DataDir).TrimEnd('\')
    $candidates = @(
        (Join-Path $basePath 'Caipi\data'),
        (Join-Path $basePath 'data')
    )
    # Versoes antigas guardavam em outra subpasta: serve qualquer uma que tenha 'data'.
    $candidates += @(Get-ChildItem -LiteralPath $basePath -Directory -ErrorAction SilentlyContinue | ForEach-Object { Join-Path $_.FullName 'data' })
    $parent = Split-Path $basePath -Parent
    if ($parent) {
        $candidates += (Join-Path $parent 'data')
    }
    foreach ($cand in $candidates) {
        if (-not (Test-Path $cand)) { continue }
        try {
            $candNorm = [System.IO.Path]::GetFullPath($cand).TrimEnd('\')
            if ($candNorm -ieq $currentNorm) { continue }
        } catch { continue }
        $subDirs = Get-ChildItem $cand -Directory -ErrorAction SilentlyContinue
        foreach ($sd in $subDirs) {
            if ((Test-Path (Join-Path $sd.FullName 'saves')) -or
                (Test-Path (Join-Path $sd.FullName 'storage')) -or
                (Test-Path (Join-Path $sd.FullName 'settings.ini'))) {
                return $cand
            }
        }
    }
    return $null
}

function Import-OldSaveData([string]$basePath) {
    $srcData = Find-OldDataDir $basePath
    if (-not $srcData) { return 0 }
    $copied = 0
    # O que ja existe aqui nao e apagado: vai para Caipi\data-antes-da-importacao\<data>.
    $keepDir = Join-Path $CaipiRoot ('data-antes-da-importacao\{0:yyyy-MM-dd_HH-mm-ss}' -f (Get-Date))
    $subDirs = Get-ChildItem $srcData -Directory -ErrorAction SilentlyContinue
    foreach ($sd in $subDirs) {
        $dstTitle = Join-Path $DataDir $sd.Name
        New-Item -ItemType Directory -Force -Path $dstTitle | Out-Null
        foreach ($folder in @('saves', 'storage')) {
            $srcSub = Join-Path $sd.FullName $folder
            if (Test-Path $srcSub) {
                $dstSub = Join-Path $dstTitle $folder
                if (Test-DirHasItems $dstSub) {
                    $keepTitle = Join-Path $keepDir $sd.Name
                    New-Item -ItemType Directory -Force -Path $keepTitle | Out-Null
                    Move-Item -LiteralPath $dstSub -Destination (Join-Path $keepTitle $folder)
                } elseif (Test-Path $dstSub) { Remove-Item $dstSub -Recurse -Force -ErrorAction SilentlyContinue }
                Copy-Item -Path $srcSub -Destination $dstSub -Recurse -Force -ErrorAction SilentlyContinue
                $copied += (Get-ChildItem $srcSub -Recurse -File -ErrorAction SilentlyContinue | Measure-Object).Count
            }
        }
        $srcIni = Join-Path $sd.FullName 'settings.ini'
        if (Test-Path $srcIni) {
            Copy-Item -Path $srcIni -Destination (Join-Path $dstTitle 'settings.ini') -Force -ErrorAction SilentlyContinue
            $copied++
        }
    }
    if ($copied -gt 0) {
        $script:SaveImportedFrom = $srcData
        $TxtWizSaveStatus.Text = "[OK] Save importado de: $srcData ($copied arquivo(s))."
        $TxtWizSaveStatus.Foreground = '#7EE787'
    }
    return $copied
}

function Find-OldCacheDir([string]$Picked) {
    $cands = New-Object System.Collections.ArrayList
    foreach ($cfgPath in @((Join-Path $Picked 'launcher-config.json'), (Join-Path (Split-Path $Picked -Parent) 'launcher-config.json'))) {
        if (-not (Test-Path $cfgPath)) { continue }
        try {
            $old = Get-Content $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($old.CacheDir) { [void]$cands.Add([string]$old.CacheDir) }
        } catch {}
    }
    [void]$cands.Add((Join-Path $Picked 'Caipi\cache'))
    [void]$cands.Add((Join-Path $Picked 'cache'))
    foreach ($sub in @(Get-ChildItem -LiteralPath $Picked -Directory -ErrorAction SilentlyContinue)) { [void]$cands.Add((Join-Path $sub.FullName 'cache')) }
    [void]$cands.Add($Picked)
    $parent = Split-Path $Picked -Parent
    if ($parent) { [void]$cands.Add((Join-Path $parent 'cache')) }
    foreach ($c in $cands) {
        if (-not $c) { continue }
        $pipes = Join-Path $c 'pipelines'
        if (-not (Test-Path $pipes)) { continue }
        $hasCatalog = Test-Path (Join-Path $pipes 'created-pipelines.bin')
        $hasBlobs = [bool](Get-ChildItem $pipes -Directory -Filter 'blobs*' -ErrorAction SilentlyContinue | Select-Object -First 1)
        if ($hasCatalog -or $hasBlobs) { return (Get-RealPath $c) }
    }
    return $null
}

function Test-TextureStoreFits([string]$Dir) {
    $ErrorActionPreference = 'Continue'
    try {
        $out = (@(& $CaipiExe check-dstorage $Dir 2>$null) -join "`n")
        return [bool]($LASTEXITCODE -eq 0 -and $out -match '(?m)^fits [1-9]')
    } catch { return $false }
}

# As texturas prontas da versao anterior, se este programa as aproveita (ele so olha; uma pasta
# de outro decodificador seria esvaziada ao abrir, por isso a pergunta vai para o caipi.exe).
function Find-OldTextureStore([string]$Picked, [string]$OldCache) {
    $cands = New-Object System.Collections.ArrayList
    foreach ($cfgPath in @((Join-Path $Picked 'launcher-config.json'), (Join-Path (Split-Path $Picked -Parent) 'launcher-config.json'))) {
        if (-not (Test-Path -LiteralPath $cfgPath)) { continue }
        try {
            $old = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($old.DStorageDir) { [void]$cands.Add([string]$old.DStorageDir) }
            if ($old.CacheDir) { [void]$cands.Add((Join-Path ([string]$old.CacheDir) 'dstorage')) }
        } catch {}
    }
    if ($OldCache) { [void]$cands.Add((Join-Path $OldCache 'dstorage')) }
    [void]$cands.Add((Join-Path $Picked 'dstorage'))
    foreach ($c in $cands) {
        $data = Join-Path $c 'data.bin'
        if (-not (Test-Path -LiteralPath $data) -or -not (Test-Path -LiteralPath (Join-Path $c 'index.bin'))) { continue }
        $real = Get-RealPath $c
        $gb = [math]::Round((Get-Item -LiteralPath (Join-Path $real 'data.bin')).Length / 1GB, 1)
        if ($gb -lt 1) { continue }
        if (Test-TextureStoreFits $real) { return [pscustomobject]@{ Dir = $real; GB = $gb } }
    }
    return $null
}

# Oferece usar as texturas da versao anterior onde estao, sem copiar nem descompactar de novo.
function Use-OldTextures([string]$Picked, [string]$OldCache) {
    if ($script:PrewarmRunning -or $script:DsMoving) { return '' }
    $mine = Resolve-DStorageDir $cfg
    if (Test-Path -LiteralPath (Join-Path $mine 'data.bin')) { return '' }
    $store = Find-OldTextureStore $Picked $OldCache
    if (-not $store) { return '' }
    if (-not (Confirm-DsQuestion "A versão anterior já tem as texturas descompactadas ($($store.GB) GB):`n$($store.Dir)`n`nUsar essas mesmas, sem copiar nada? Assim a próxima etapa termina na hora.`n`n(As duas versões passam a usar a mesma pasta: não apague ela depois.)")) { return '' }
    $script:ResumePrewarm = $false
    Complete-DStorageChange $store.Dir
    return " Texturas: usando as que já estavam prontas em $($store.Dir)."
}

function Do-PickOldVersion {
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = "Selecione a pasta da ultima versao que voce usou"
    if ($dlg.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) { return }
    Import-OldVersion $dlg.SelectedPath.TrimEnd('\')
}

function Import-OldVersion([string]$picked) {
    Pull-UiToConfig
    Save-Config $cfg

    $nSave = Import-OldSaveData $picked
    if ($nSave -eq 0) {
        $TxtWizSaveStatus.Text = "Nenhum save encontrado nessa pasta (o save atual foi mantido)."
        $TxtWizSaveStatus.Foreground = '#9AA6B8'
    }

    $src = Find-OldCacheDir $picked
    $dst = Resolve-EffectiveCacheDir $cfg
    Ensure-CacheJunction $dst
    $texNote = Use-OldTextures $picked $src
    if (Test-UseNative $cfg $gpu) {
        # As pipelines da versao traduzida (varios GB) nao servem para o renderizador nativo.
        $TxtWizCacheInfo.Text = "[OK] As pipelines do modo nativo são outras e são feitas na etapa 4: não há o que copiar.$texNote"
        $TxtWizCacheInfo.Foreground = '#7EE787'
        Show-WizardStep 3
        return
    }
    if (-not $src) {
        $TxtWizCacheInfo.Text = "Nenhum cache de shaders/pipelines encontrado nessa pasta. As pipelines serao compiladas na primeira vez que o jogo abrir."
        $TxtWizCacheInfo.Foreground = '#F5C451'
        Show-WizardStep 3
        return
    }
    if ((Get-RealPath $src) -ieq (Get-RealPath $dst)) {
        $TxtWizCacheInfo.Text = "[OK] Esse cache ja e o que o launcher usa: $src"
        $TxtWizCacheInfo.Foreground = '#7EE787'
        Show-WizardStep 3
        return
    }

    $TxtWizCacheInfo.Text = "Copiando shaders e pipelines de $src ... (pode levar alguns minutos)"
    $TxtWizCacheInfo.Foreground = '#8CC4FF'
    $PbWizImport.Visibility = 'Visible'
    $PbWizImport.IsIndeterminate = $true
    $BtnWizPickOldVersion.IsEnabled = $false
    Set-WizBusy $true
    $srcPipes = (Join-Path $src 'pipelines').TrimEnd('\')
    $dstPipes = (Join-Path $dst 'pipelines').TrimEnd('\')
    $script:ImportSrc = $src
    $rcArgs = "`"$srcPipes`" `"$dstPipes`" /E /MT:16 /R:1 /W:1 /NP /NFL /NDL /LOG:`"$ImportLog`""
    $p = Start-HiddenProcess 'robocopy.exe' $rcArgs
    Add-Watcher @{ Name = 'import'; Proc = $p; OnTick = 'Update-ImportProgress'; OnDone = 'Complete-OldVersionImport' }
}

function Update-ImportProgress($w) {
    $TxtWizCacheInfo.Text = "Copiando shaders e pipelines de $($script:ImportSrc) ... ($(Format-Elapsed $w.Started))"
}

function Complete-OldVersionImport($w) {
    $code = Get-ExitCodeSafe $w.Proc
    $PbWizImport.Visibility = 'Collapsed'
    $PbWizImport.IsIndeterminate = $false
    $BtnWizPickOldVersion.IsEnabled = $true
    Set-WizBusy $false
    if ($code -ge 8 -or $code -lt 0) {
        $TxtWizCacheInfo.Text = "[ERRO] Falha ao copiar o cache (codigo $code)."
        $TxtWizCacheInfo.Foreground = '#FF6B6B'
        Show-ErrorDialog "Falha ao copiar shaders/pipelines da versão anterior" "O robocopy terminou com codigo $code ao copiar de:`n$($script:ImportSrc)`n`nVoce pode tentar de novo ou clicar em 'Pular' (as pipelines serao compiladas no primeiro inicio)." (Get-LogTail $ImportLog 120)
        return
    }
    $TxtWizCacheInfo.Text = "[OK] Shaders e pipelines recuperados de: $($script:ImportSrc)"
    $TxtWizCacheInfo.Foreground = '#7EE787'
    Update-CacheStatusUI
    if ($script:IsSimpleMode -and $script:WizStep -eq 2) { Show-WizardStep 3 }
}

# ------------------------------------------------------------------------------
# Etapa 3: pre-aquecimento de texturas + NVIDIA Shader Heap (automaticos)
# ------------------------------------------------------------------------------
function Start-WizPrewarm {
    if ($script:PrewarmRunning -or $script:DsMoving) { return }
    Pull-UiToConfig
    Save-Config $cfg
    $BtnWizPrewarmRetry.Visibility = 'Collapsed'
    if (-not (Test-GameDir $cfg.GameDir)) {
        $TxtWizBcpackHeader.Text = "Pasta do jogo nao configurada."
        $TxtWizBcpackStatus.Text = "Volte para a Etapa 1 e selecione a pasta do jogo."
        $BtnWizPrewarmRetry.Visibility = 'Visible'
        return
    }
    if (-not (Test-Path $CaipiExe)) {
        Show-ErrorDialog "Executavel nao encontrado" "O executavel do Caipi nao foi encontrado em:`n$CaipiExe"
        $BtnWizPrewarmRetry.Visibility = 'Visible'
        return
    }
    $cDir = Resolve-EffectiveCacheDir $cfg
    Ensure-CacheJunction $cDir
    $dsErr = Ensure-DStorageLink $cfg
    if ($dsErr) {
        $TxtWizBcpackHeader.Text = "Pasta das texturas indisponível"
        $TxtWizBcpackHeader.Foreground = '#FF6B6B'
        $TxtWizBcpackStatus.Text = "Troque a pasta das texturas (botão 'Trocar pasta...' acima) e clique em 'Tentar novamente'."
        $BtnWizPrewarmRetry.Visibility = 'Visible'
        Show-ErrorDialog "Pasta das texturas indisponível" $dsErr
        return
    }
    $dsDir = Resolve-DStorageDir $cfg

    # Espaco livre: ~15,65 GB descontando o que ja foi descompactado antes
    $have = Get-DirSizeGB $dsDir
    $need = [math]::Max(0, [math]::Round(16 - $have, 1))
    $di = Get-DriveInfo $dsDir
    if ($need -gt 0 -and $di.FreeGB -gt 0 -and $di.FreeGB -lt $need) {
        $TxtWizBcpackHeader.Text = "Espaco insuficiente no disco $($di.Drive)"
        $TxtWizBcpackHeader.Foreground = '#FF6B6B'
        $TxtWizBcpackStatus.Text = "Livre: $($di.FreeGB) GB | Necessario: ~$need GB. Libere espaco ou troque a pasta das texturas para outro disco ('Trocar pasta...' acima) e clique em 'Tentar novamente' (ou em 'Avancar' para pular - o jogo tera mais engasgos)."
        $BtnWizPrewarmRetry.Visibility = 'Visible'
        Show-ErrorDialog "Espaco insuficiente para o pre-aquecimento de texturas" "O pre-aquecimento precisa de cerca de $need GB livres no disco $($di.Drive) ($dsDir), mas so ha $($di.FreeGB) GB livres.`n`nLibere espaco ou troque a pasta das texturas para outro disco ('Trocar pasta...') e clique em 'Tentar novamente'."
        return
    }

    $script:PrewarmRunning = $true
    Set-WizBusy $true
    $TxtWizBcpackHeader.Text = "Pré-aquecendo texturas..."
    $TxtWizBcpackHeader.Foreground = '#FFFFFF'
    $TxtWizBcpackStatus.Text = "Lendo os arquivos do jogo..."
    $TxtWizBcpackStatus.Foreground = '#9AA6B8'
    $PbWizPrewarm.IsIndeterminate = $true
    $PbWizPrewarm.Value = 0
    $TxtStatusFooter.Text = "Pre-aquecendo texturas..."

    $gArg = $cfg.GameDir.TrimEnd('\')
    $cArg = if ($cDir.Length -gt 3) { $cDir.TrimEnd('\') } else { $cDir }
    Remove-Item $PrewarmLog -Force -ErrorAction SilentlyContinue
    $cmdArgs = "/c `"`"$CaipiExe`" prewarm-dstorage --game-dir `"$gArg`" --cache-dir `"$cArg`" > `"$PrewarmLog`" 2>&1`""
    $p = Start-HiddenProcess 'cmd.exe' $cmdArgs $CaipiRoot
    Add-Watcher @{ Name = 'prewarm'; Proc = $p; OnTick = 'Update-PrewarmProgress'; OnDone = 'Complete-WizPrewarm' }

    # NVIDIA Shader Heap: automatico e sem mostrar nada (so o UAC do Windows, que e obrigatorio)
    if ($gpu.IsNvidia -and -not $cfg.NvProfileApplied -and -not $script:NvRunning) {
        try {
            $np = Start-NvProfileProcess $gpu
            $script:NvRunning = $true
            Add-Watcher @{ Name = 'nv-profile'; Proc = $np; OnDone = 'Complete-WizNvProfile' }
        } catch {
            Write-LauncherErrorLog "nv-profile nao aplicado (UAC recusado?): $($_.Exception.Message)"
        }
    }
}

function Update-PrewarmProgress($w) {
    $txt = Read-LogTailText $PrewarmLog 8192
    $ms = [regex]::Matches($txt, '\[(\d+)/(\d+)\]\s*([\d\.,]+)\s*GiB')
    if ($ms.Count -gt 0) {
        $m = $ms[$ms.Count - 1]
        $a = [double]$m.Groups[1].Value
        $b = [double]$m.Groups[2].Value
        if ($b -gt 0) {
            $pct = [math]::Min(100, [math]::Round($a * 100 / $b))
            $PbWizPrewarm.IsIndeterminate = $false
            $PbWizPrewarm.Value = $pct
            $TxtWizBcpackStatus.Text = "$pct% - $($m.Groups[3].Value) GB descompactados ($(Format-Elapsed $w.Started))"
            $TxtStatusFooter.Text = "Pre-aquecendo texturas: $pct%"
            return
        }
    }
    $mh = [regex]::Match($txt, '(\d+) already cached, (\d+) to decode, ([\d\.,]+) GiB output')
    if ($mh.Success) {
        $TxtWizBcpackStatus.Text = "$($mh.Groups[2].Value) blocos de textura para descompactar ($($mh.Groups[3].Value) GB)... ($(Format-Elapsed $w.Started))"
    } else {
        $TxtWizBcpackStatus.Text = "Lendo os arquivos do jogo... ($(Format-Elapsed $w.Started))"
    }
}

function Complete-WizPrewarm($w) {
    $code = Get-ExitCodeSafe $w.Proc
    $script:PrewarmRunning = $false
    Set-WizBusy $false
    $txt = Read-LogTailText $PrewarmLog 16384
    if ($code -ne 0 -or -not ($txt -match 'prewarm DONE|already 100% complete')) {
        $PbWizPrewarm.IsIndeterminate = $false
        $TxtWizBcpackHeader.Text = "Falha no pré-aquecimento de texturas"
        $TxtWizBcpackHeader.Foreground = '#FF6B6B'
        $TxtWizBcpackStatus.Text = "Veja o erro na janela que abriu. Clique em 'Tentar novamente' ou em 'Avançar' para pular."
        $BtnWizPrewarmRetry.Visibility = 'Visible'
        $TxtStatusFooter.Text = "Falha no pre-aquecimento de texturas."
        Show-ErrorDialog "Falha no pre-aquecimento de texturas" "O comando 'caipi.exe prewarm-dstorage' terminou com codigo $code." (Get-LogTail $PrewarmLog 120)
        return
    }
    $script:PrewarmDone = $true
    $PbWizPrewarm.IsIndeterminate = $false
    $PbWizPrewarm.Value = 100
    $TxtWizBcpackHeader.Text = "[OK] Texturas pré-aquecidas!"
    $TxtWizBcpackHeader.Foreground = '#7EE787'
    $mErr = [regex]::Match($txt, '(\d+) decode errors')
    $errNote = if ($mErr.Success -and [int]$mErr.Groups[1].Value -gt 0) { " ($($mErr.Groups[1].Value) blocos com erro foram ignorados)" } else { '' }
    $TxtWizBcpackStatus.Text = "Concluido em $(Format-Elapsed $w.Started).$errNote"
    $TxtStatusFooter.Text = "Pre-aquecimento de texturas concluido."
    Update-CacheStatusUI
    Try-AdvanceFromStep3
}

function Complete-WizNvProfile($w) {
    $script:NvRunning = $false
    Complete-NvProfile $cfg $w.Proc | Out-Null
    Update-NvHeapUI
    Try-AdvanceFromStep3
}

function Try-AdvanceFromStep3 {
    if ($script:PrewarmDone -and -not $script:NvRunning -and $script:IsSimpleMode -and $script:WizStep -eq 3) {
        Show-WizardStep 4
    }
}

# ------------------------------------------------------------------------------
# Etapa 4: pipelines do modo nativo, com o jogo fechado
# ------------------------------------------------------------------------------
# O perfil automatico depende do renderizador: refeito quando ele muda.
function Update-AutoProfile {
    $script:autoProfile = Get-AutoHardwareProfile $gpu $cpu $ram $osEnv $autoDisk $screenSize (Test-UseNative $cfg $gpu)
    $RbWizAuto.Tag = $script:autoProfile.SummaryShort
}

function Get-RendererLabel {
    if (Test-UseNative $cfg $gpu) {
        if (Test-NativeReady $cfg $gpu) { return 'renderizador nativo, pipelines prontas' }
        return 'renderizador nativo (pipelines ainda não preparadas: Etapa 4)'
    }
    if ($cfg.Renderer -eq 'translated') { return 'modo traduzido (escolhido por você)' }
    if ($cfg.ConsoleModel -eq 'potato') { return 'modo traduzido (o Modo Batata desliga o Ray Tracing)' }
    return "modo traduzido ($(Get-NativeObstacle $cfg $gpu))"
}

function Set-NativeStatus([string]$Header, [string]$Text = '', [string]$Tone = 'info', [double]$Percent = 0, [string]$Button = '') {
    $color = switch ($Tone) { 'ok' { '#3CE398' } 'warn' { '#FFBE4F' } 'error' { '#FF6B6B' } default { '#FFFFFF' } }
    $TxtWizNativeHeader.Text = $Header
    $TxtWizNativeHeader.Foreground = $color
    $TxtWizNativeStatus.Text = $Text
    $TxtAdvNativeStatus.Text = if ($Text) { "$Header`n$Text" } else { $Header }
    # Percent menor que zero: ainda sem numero (a barra corre).
    foreach ($bar in @($PbWizNative, $PbAdvNative)) {
        $bar.IsIndeterminate = ($Percent -lt 0)
        $bar.Value = [math]::Max(0, $Percent)
    }
    $PbAdvNative.Visibility = if ($script:NativeRunning) { 'Visible' } else { 'Collapsed' }
    foreach ($b in @($BtnWizNative, $BtnAdvNative)) {
        $b.Visibility = if ($Button) { 'Visible' } else { 'Collapsed' }
        if ($Button) { $b.Content = $Button }
    }
}

# Minutos em texto: "menos de 1 min", "12 min", "1 h 10 min".
function Format-Minutes([double]$Minutes) {
    $m = [int][math]::Ceiling($Minutes)
    if ($m -le 1) { return 'menos de 1 min' }
    if ($m -lt 60) { return "$m min" }
    if ($m % 60 -eq 0) { return "$($m / 60) h" }
    return "$([math]::Floor($m / 60)) h $($m % 60) min"
}

# Quanto a preparacao inteira deve levar nesta CPU, antes de comecar. Medido: uns 14 min num
# 8C/16T (14 threads compilando); durante a preparacao vale o tempo medido na hora.
function Get-NativePrepGuess {
    return (Format-Minutes (200.0 / [math]::Max(2, [int]$cpu.Threads - 2)))
}

# Como esta agora (com nada em andamento).
function Update-NativeUI {
    if ($script:NativeRunning) { return }
    if (Test-UseNative $cfg $gpu) {
        if (Test-NativeReady $cfg $gpu) {
            Set-NativeStatus "[OK] Pipelines prontas!" "O jogo já abre com tudo compilado para o seu driver." 'ok' 100
        } else {
            Set-NativeStatus "Pipelines ainda não preparadas" "Neste PC deve levar uns $(Get-NativePrepGuess), e usa uns 5 GB de disco. O tempo que falta aparece aqui durante a preparação. Dá para parar e continuar depois." 'warn' 0 'Preparar agora'
        }
        return
    }
    $first = "O jogo compila as pipelines na primeira vez que abrir: carregue o save e espere o mundo aparecer."
    if ($cfg.Renderer -eq 'translated') {
        Set-NativeStatus "Modo traduzido escolhido" "$first Para usar o renderizador nativo, troque em Modo Avançado > Renderizador."
    } elseif ($cfg.ConsoleModel -eq 'potato') {
        Set-NativeStatus "O Modo Batata usa o modo traduzido" "Ele desliga o Ray Tracing, e isso só existe no modo traduzido. $first"
    } else {
        $focus = if ($gpu.IsRtx -or $gpu.Series -eq 'gtx16') { '' } else { ' Esta versão foi feita com foco nas NVIDIA RTX e GTX 16 (Turing).' }
        Set-NativeStatus "Nesta placa o jogo usa o modo traduzido" "O renderizador nativo não pode ser usado aqui: $(Get-NativeObstacle $cfg $gpu).$focus $first" 'warn'
    }
}

# Devolve $true se comecou.
function Start-NativePrep([string]$Next = '') {
    if ($script:NativeRunning -or $script:PrewarmRunning) { return $false }
    $script:NativeOffered = $true
    Pull-UiToConfig
    Save-Config $cfg
    if (-not (Test-UseNative $cfg $gpu)) { Update-NativeUI; return $false }
    if (-not (Test-GameDir $cfg.GameDir)) {
        Set-NativeStatus "Pasta do jogo não configurada" "Volte para a Etapa 1 e selecione a pasta do jogo." 'warn' 0 'Tentar novamente'
        return $false
    }
    if ((Get-CaipiProcesses).Count -gt 0) {
        Set-NativeStatus "O jogo está aberto" "Feche o jogo e tente de novo: a preparação é feita com ele fechado." 'warn' 0 'Tentar novamente'
        return $false
    }
    $di = Get-DriveInfo (Resolve-EffectiveCacheDir $cfg)
    if ($di.FreeGB -gt 0 -and $di.FreeGB -lt 6) {
        Set-NativeStatus "Espaço insuficiente no disco $($di.Drive)" "Livre: $($di.FreeGB) GB. A preparação precisa de uns 6 GB na pasta de cache (dá para trocar a pasta no Modo Avançado)." 'error' 0 'Tentar novamente'
        return $false
    }
    $p = Start-CaipiGame $cfg $gpu -PassThru -ForceHidden -PrepareOnly
    if (-not $p) {
        Set-NativeStatus "Não foi possível começar a preparação" "Confira a pasta do jogo e o arquivo caipi-env.txt e tente de novo." 'error' 0 'Tentar novamente'
        return $false
    }
    $script:NativeRunning = $true
    $script:NativeStopped = $false
    $script:NativeNext = $Next
    $script:NativeFirst = $null
    Set-WizBusy $true
    Set-NativeStatus "Preparando as pipelines..." "Vendo o que falta..." 'info' -1 'Parar e continuar depois'
    Set-FooterStatus "Preparando as pipelines..." 'info'
    Add-Watcher @{ Name = 'native-prep'; Proc = $p; OnTick = 'Update-NativePrep'; OnDone = 'Complete-NativePrep' }
    return $true
}

# O programa escreve "native         preparing pipelines: 12 % (13000 of 110959)" a cada 1 %.
function Update-NativePrep($w) {
    if ($script:NativeStopped) { return }
    $ms = [regex]::Matches((Read-LogTailText $NativePrepLog 4096), 'preparing pipelines: (\d+) % \((\d+) of (\d+)\)')
    if ($ms.Count -eq 0) {
        Set-NativeStatus "Preparando as pipelines..." "Vendo o que falta... ($(Format-Elapsed $w.Started))" 'info' -1 'Parar e continuar depois'
        return
    }
    $m = $ms[$ms.Count - 1]
    $pct = [int]$m.Groups[1].Value
    if (-not $script:NativeFirst) { $script:NativeFirst = @{ At = (Get-Date); Pct = $pct } }
    # O tempo que falta, medido quando a porcentagem anda (ela conta o trabalho, nao a quantidade:
    # as mais pesadas vem primeiro) e descontado a cada segundo ate a proxima medida.
    $gone = ((Get-Date) - $script:NativeFirst.At).TotalMinutes
    $made = $pct - $script:NativeFirst.Pct
    if ($made -ge 1 -and $gone -gt 0.3 -and $script:NativeFirst.Last -ne $pct) {
        $script:NativeFirst.Last = $pct
        $script:NativeFirst.Ends = (Get-Date).AddMinutes($gone / $made * (100 - $pct))
    }
    $left = if ($script:NativeFirst.Ends) {
        "faltam uns $(Format-Minutes ($script:NativeFirst.Ends - (Get-Date)).TotalMinutes)" -replace 'faltam uns menos', 'falta menos'
    } else { 'calculando o tempo que falta...' }
    Set-NativeStatus "Preparando as pipelines: $left" "$pct% pronto - tempo até agora: $(Format-Elapsed $w.Started)" 'info' $pct 'Parar e continuar depois'
    Set-FooterStatus "Pipelines: $pct% - $left" 'info'
}

# O que ja foi compilado fica guardado: a proxima preparacao continua dali.
function Stop-NativePrep {
    $w = @($script:Watchers | Where-Object { $_.Name -eq 'native-prep' }) | Select-Object -First 1
    if (-not $w) { return }
    $script:NativeStopped = $true
    try { cmd /c "taskkill /T /F /PID $($w.Proc.Id) >nul 2>nul" | Out-Null } catch {}
}

function Complete-NativePrep($w) {
    $code = Get-ExitCodeSafe $w.Proc
    $next = $script:NativeNext
    $script:NativeNext = ''
    $script:NativeRunning = $false
    Set-WizBusy $false
    $going = $true
    if ($script:NativeStopped) {
        $going = $false
        Set-NativeStatus "Preparação pausada" "O que já foi feito está guardado: ela continua de onde parou. Se você jogar antes de terminar, o próprio jogo prepara o resto ao abrir." 'warn' $PbWizNative.Value 'Continuar'
        Set-FooterStatus "Preparação das pipelines pausada." 'warn'
    } elseif ($code -eq 3) {
        if (-not (Update-NativeRefusal $cfg $gpu $NativePrepLog)) {
            $cfg.NativeRefused = "$($gpu.DriverVersion)|motivo em Caipi\logs\native-prep.log"
            Save-Config $cfg
        }
        Update-AutoProfile
        Update-NativeUI
        Set-FooterStatus "O jogo vai usar o modo traduzido." 'warn'
        [void](Show-NoticeDialog "O renderizador nativo não funciona neste PC" "O motivo: $(Get-NativeObstacle $cfg $gpu).`n`nO jogo vai abrir no modo traduzido, que aceita mais placas. Se for driver antigo, atualize o driver da NVIDIA: o launcher tenta o nativo de novo sozinho.")
    } elseif ($code -ne 0) {
        $going = $false
        Set-NativeStatus "A preparação parou com erro" "O que já foi feito está guardado. Tente de novo; se repetir, copie o log da janela que abriu." 'error' 0 'Tentar novamente'
        Set-FooterStatus "A preparação das pipelines parou com erro." 'error'
        Show-ErrorDialog "A preparação das pipelines parou com erro" "O programa terminou com código $code." (Get-LogTail $NativePrepLog 120)
    } elseif (Test-NativeReadyFile $cfg) {
        $cfg.NativeReadyKey = Get-NativeReadyKey $cfg $gpu
        Save-Config $cfg
        Update-NativeUI
        Set-FooterStatus "Pipelines prontas." 'ok'
    } else {
        Set-NativeStatus "Quase tudo pronto" "Algumas pipelines não puderam ser guardadas (o log está em Caipi\logs\native-prep.log). O jogo funciona assim mesmo e compila essas ao abrir." 'warn' 100 'Tentar novamente'
        Set-FooterStatus "Pipelines quase prontas." 'warn'
    }
    if ($next -eq 'pgo') {
        if ($going) {
            if ($script:IsSimpleMode) { Show-WizardStep 5 }
            Set-PgoRunning $true
            Pgo-DecideStage
        } else {
            Set-PgoRunning $false
            Set-PgoStatus "A build PGO espera pelas pipelines." "Termine a preparação (Etapa 4) e clique em 'Gerar build PGO otimizada' de novo."
        }
        return
    }
    if (-not $going) { return }
    if ($next -eq 'play') { Do-PlayNow -NoPrep; return }
    if ($script:IsSimpleMode -and $script:WizStep -eq 4) { Show-WizardStep 5 }
}

# O botao comeca ou para.
function Switch-NativePrep {
    if ($script:NativeRunning) { Stop-NativePrep } else { [void](Start-NativePrep) }
}

# ------------------------------------------------------------------------------
# Etapa 5: build PGO otimizada (tudo sem terminal, erros na tela)
# ------------------------------------------------------------------------------
function Set-PgoStatus([string]$Text, [string]$Detail = '') {
    $BoxWizPgoProgress.Visibility = 'Visible'
    $TxtWizPgoStatus.Text = $Text
    $TxtWizPgoDetail.Text = $Detail
    $TxtAdvPgoStatus.Text = if ($Detail) { "$Text`n$Detail" } else { $Text }
    $TxtStatusFooter.Text = $Text
}

function Set-PgoRunning([bool]$Running) {
    $script:PgoRunning = $Running
    Set-WizBusy $Running
    $BtnWizRunPgo.IsEnabled = -not $Running
    $BtnRunPgo.IsEnabled = -not $Running
    $BtnRestoreBak.IsEnabled = -not $Running
    $PbWizPgo.Visibility = if ($Running) { 'Visible' } else { 'Collapsed' }
}

function Start-PgoBuilder([string]$Mode, [switch]$Elevated, [string]$OutFile = '') {
    $a = "-NoProfile -ExecutionPolicy Bypass -File `"$PgoBuilder`" -Mode $Mode -Variant $PgoVariant"
    if ($OutFile) { $a += " -OutFile `"$OutFile`"" }
    if ($Elevated) {
        $p = Start-Process powershell.exe -Verb RunAs -ArgumentList $a -WindowStyle Hidden -PassThru
        if ($p) { $null = $p.Handle }
        return $p
    }
    return (Start-HiddenProcess 'powershell.exe' $a $LauncherRoot)
}

function Get-ProfrawFiles {
    # A pasta da variante, e a pasta antiga (coletas de antes dela).
    return @(foreach ($d in @($PgoVariantData, $PgoDataDir)) {
        Get-ChildItem -Path $d -Filter '*.profraw' -ErrorAction SilentlyContinue | Where-Object { $_.Length -gt 0 }
    })
}

function Pgo-Fail([string]$Title, [string]$Message, [string]$LogPath) {
    Set-PgoRunning $false
    Set-PgoStatus "[ERRO] $Title" "Clique em 'Gerar build PGO otimizada' para tentar de novo (ou em 'Pular' para seguir sem a build PGO)."
    $log = if ($LogPath) { Get-LogTail $LogPath 200 } else { '' }
    Show-ErrorDialog $Title $Message $log
}

function Pgo-TickElapsed($w) {
    $TxtWizPgoDetail.Text = "Tempo: $(Format-Elapsed $w.Started)"
}

function Pgo-TickBuild($w) {
    $last = Get-LastLogLine $PgoBuildLog
    $TxtWizPgoDetail.Text = "Tempo: $(Format-Elapsed $w.Started)  |  $last"
}

function Pgo-TickDeps($w) {
    $last = Get-LastLogLine $PgoDepsLog
    $TxtWizPgoDetail.Text = "Tempo: $(Format-Elapsed $w.Started)  |  $last"
}

function Pgo-TickProfile($w) {
    $TxtWizPgoDetail.Text = "Sessão $($script:PgoSessions) - tempo: $(Format-Elapsed $w.Started) (recomendado: 5 a 7 minutos jogando de fato). Depois feche o jogo normalmente."
}

function Start-PgoFlow {
    if ($script:PgoRunning) { return }
    Pull-UiToConfig
    Save-Config $cfg
    if (-not (Test-GameDir $cfg.GameDir)) {
        [System.Windows.MessageBox]::Show("Selecione primeiro a pasta do jogo (Etapa 1).", "Pasta do jogo", "OK", "Warning") | Out-Null
        return
    }
    if (-not (Test-Path $PgoBuilder)) {
        Show-ErrorDialog "pgo-builder.ps1 nao encontrado" "O arquivo pgo-builder.ps1 nao esta na pasta do launcher:`n$PgoBuilder`n`nExtraia o launcher completo novamente."
        return
    }
    $srcDir = if ($PgoVariant -eq 'Amd') { Join-Path $LauncherRoot 'src-amd' } else { Join-Path $LauncherRoot 'src' }
    if (-not (Test-Path (Join-Path $srcDir 'Cargo.toml'))) {
        Show-ErrorDialog "Codigo-fonte nao encontrado" "A build PGO precisa do codigo-fonte do Caipi em:`n$srcDir`n`nExtraia o launcher completo (com a pasta '$(Split-Path $srcDir -Leaf)') novamente."
        return
    }
    New-Item -ItemType Directory -Force -Path $PgoDataDir | Out-Null
    Set-PgoRunning $true
    $script:PgoStarted = Get-Date
    Set-PgoStatus "Verificando as ferramentas de compilacao..." ""
    $script:PgoDepsJson = Join-Path $env:TEMP "caipi-pgo-deps-$PID.json"
    Remove-Item $script:PgoDepsJson -Force -ErrorAction SilentlyContinue
    $p = Start-PgoBuilder 'CheckDeps' -OutFile $script:PgoDepsJson
    Add-Watcher @{ Name = 'pgo-check'; Proc = $p; OnTick = 'Pgo-TickElapsed'; OnDone = 'Pgo-AfterCheck' }
}

function Pgo-AfterCheck($w) {
    $deps = $null
    try { $deps = Get-Content $script:PgoDepsJson -Raw | ConvertFrom-Json } catch {}
    if (-not $deps) {
        Pgo-Fail "Falha ao verificar as ferramentas de compilacao" "O pgo-builder.ps1 (modo CheckDeps) terminou com codigo $(Get-ExitCodeSafe $w.Proc) sem gerar o resultado." $PgoDepsLog
        return
    }
    $script:PgoDeps = $deps
    Pgo-InstallNext
}

function Pgo-InstallNext {
    $d = $script:PgoDeps
    if ($d.NeedVs) {
        $d.NeedVs = $false
        Set-PgoStatus "Instalando Visual Studio C++ Build Tools + Windows SDK..." "Pode levar de 10 a 30 minutos. O Windows vai pedir permissao de Administrador."
        $p = $null
        try { $p = Start-PgoBuilder 'InstallVs' -Elevated } catch {}
        if (-not $p) {
            Pgo-Fail "Instalacao cancelada" "E preciso permitir o acesso de Administrador para instalar o Visual Studio C++ Build Tools (necessario para compilar a build PGO)." $null
            return
        }
        Add-Watcher @{ Name = 'pgo-vs'; Proc = $p; OnTick = 'Pgo-TickDeps'; OnDone = 'Pgo-AfterInstall' }
        return
    }
    if ($d.NeedRust) {
        $d.NeedRust = $false
        Set-PgoStatus "Instalando Rust + LLVM tools..." "Pode levar alguns minutos (download de algumas centenas de MB)."
        $p = Start-PgoBuilder 'InstallRust'
        Add-Watcher @{ Name = 'pgo-rust'; Proc = $p; OnTick = 'Pgo-TickDeps'; OnDone = 'Pgo-AfterInstall' }
        return
    }
    Pgo-DecideStage
}

function Pgo-AfterInstall($w) {
    $code = Get-ExitCodeSafe $w.Proc
    if ($code -ne 0) {
        Pgo-Fail "Falha ao instalar as ferramentas de compilacao" "O instalador terminou com codigo $code. Verifique a conexao com a internet e o espaco livre no disco C: (~6 GB)." $PgoDepsLog
        return
    }
    Pgo-InstallNext
}

function Pgo-DecideStage {
    # Retomar de onde parou (launcher fechado no meio, ou build final que falhou)
    if (Test-Path $PgoInstrFlag) {
        if ((Get-ProfrawFiles).Count -gt 0) {
            $ans = [System.Windows.MessageBox]::Show("Encontramos uma perfilacao feita anteriormente.`n`nSim = gerar a build final otimizada com ela agora.`nNao = abrir o jogo de novo para perfilar mais.", "Build PGO", "YesNo", "Question")
            if ($ans -eq 'Yes') { Pgo-StartUse; return }
            $script:PgoSessions = (Get-ProfrawFiles).Count
            Pgo-StartProfiling -Again
            return
        }
        Pgo-StartProfiling
        return
    }
    Set-PgoStatus "Verificando se as pipelines ja foram compiladas..." ""
    if (Test-UseNative $cfg $gpu) {
        # (Preparada e ainda sem o arquivo: poucas nao puderam ser guardadas; nao vale repetir.)
        if ((Test-NativeReady $cfg $gpu) -or $script:NativeTried) { Pgo-StartGen; return }
        $script:NativeTried = $true
        if ($script:IsSimpleMode) { $script:NativeOffered = $true; Show-WizardStep 4 }
        Set-PgoStatus "Primeiro: preparar as pipelines do modo nativo." "Quando terminar, a build PGO continua sozinha."
        if (-not (Start-NativePrep 'pgo')) {
            $script:NativeTried = $false
            Set-PgoRunning $false
            Set-PgoStatus "A build PGO espera pelas pipelines." $TxtWizNativeStatus.Text
        }
        return
    }
    $st = Get-PipelineState $cfg $gpu
    if (-not $st.Compiled) {
        # A contagem as vezes nao bate (driver novo, cache importado, outra versao do caipi):
        # quem ja compilou pode seguir direto.
        $msg = "Pela contagem do launcher, as pipelines ainda nao parecem compiladas ($($st.Built) compiladas de $($st.Created) registradas).`n`nEssa contagem nem sempre bate (driver atualizado, cache importado, versao diferente do caipi). Se voce ja jogou com este cache ate o mundo carregar e o jogo nao fica mais compilando, as pipelines ja estao prontas.`n`nAs pipelines ja foram compiladas?"
        $ans = Show-ChoiceDialog "As pipelines ja foram compiladas?" $msg "Sim, seguir para o PGO" "Nao, abrir o jogo para compilar"
        if ($ans -eq 'A') { Pgo-StartGen; return }
        if ($ans -eq 'B') { Pgo-StartPipelineRun $st $false; return }
        Set-PgoRunning $false
        Set-PgoStatus "Cancelado." ""
        return
    }
    Pgo-StartGen
}

function Pgo-StartPipelineRun($St, [bool]$Again) {
    if (-not $Again) {
        $msg = "Antes de gerar a build PGO, as pipelines do jogo precisam estar compiladas (senao a compilacao delas atrapalha a perfilacao).`n`nO jogo vai abrir agora NORMALMENTE para compilar. Isso usa 100% da CPU e pode levar varios minutos.`n`n1. Espere o menu e carregue seu save (de preferencia na cidade).`n2. Espere o mundo aparecer e o jogo ficar fluido.`n3. Feche o jogo.`n`nDepois que voce fechar, o launcher continua sozinho."
        $ok = Show-NoticeDialog "Primeiro: compilar as pipelines" $msg "Abrir o jogo"
        if (-not $ok) {
            Set-PgoRunning $false
            Set-PgoStatus "Cancelado." ""
            return
        }
    }
    Set-PgoStatus "Compilando as pipelines: carregue o save, espere o mundo aparecer e feche o jogo." "Pipelines compiladas ate agora: $($St.Built) de $($St.Created) registradas"
    $p = Start-CaipiGame $cfg $gpu -PassThru -ForceHidden -CompileAll
    if (-not $p) {
        Set-PgoRunning $false
        Set-PgoStatus "Nao foi possivel abrir o jogo." ""
        return
    }
    Add-Watcher @{ Name = 'pgo-pipelines'; Proc = $p; OnTick = 'Pgo-TickElapsed'; OnDone = 'Pgo-AfterPipelineRun' }
}

function Pgo-AfterPipelineRun($w) {
    $code = Get-ExitCodeSafe $w.Proc
    $st = Get-PipelineState $cfg $gpu
    if ($st.Compiled) { Pgo-StartGen; return }
    if ($code -ne 0) {
        Pgo-Fail "O jogo fechou com erro durante a compilacao das pipelines" "Codigo de saida do jogo: $code`nPipelines compiladas: $($st.Built) de $($st.Created) registradas." $PlayLog
        return
    }
    $msg = "Pela contagem, as pipelines ainda nao terminaram de compilar ($($st.Built) compiladas de $($st.Created) registradas).`n`nLembre de carregar o save e esperar o mundo aparecer antes de fechar o jogo.`n`nSe o mundo ja carregou e o jogo nao estava mais compilando, a contagem e que nao bateu: pode seguir para o PGO."
    $ans = Show-ChoiceDialog "Pipelines" $msg "Abrir o jogo de novo" "Ja foram, seguir para o PGO"
    if ($ans -eq 'A') {
        Pgo-StartPipelineRun $st $true
    } elseif ($ans -eq 'B') {
        Pgo-StartGen
    } else {
        Set-PgoRunning $false
        Set-PgoStatus "Cancelado: as pipelines ainda nao foram compiladas." ""
    }
}

function Pgo-StartGen {
    Set-PgoStatus "Etapa 1/3: Compilando a build de perfilacao..." "Leva de 5 a 15 minutos. Pode usar o PC, mas nao feche o launcher."
    $p = Start-PgoBuilder 'Gen'
    Add-Watcher @{ Name = 'pgo-gen'; Proc = $p; OnTick = 'Pgo-TickBuild'; OnDone = 'Pgo-AfterGen' }
}

function Pgo-AfterGen($w) {
    $code = Get-ExitCodeSafe $w.Proc
    if ($code -ne 0) {
        Pgo-Fail "Falha ao compilar a build de perfilacao" "O pgo-builder.ps1 (modo Gen) terminou com codigo $code. O seu caipi.exe original nao foi alterado." $PgoBuildLog
        return
    }
    Pgo-StartProfiling
}

function Pgo-StartProfiling([switch]$Again) {
    if ($Again) {
        $script:PgoSessions++
        $msg = "Sessão $($script:PgoSessions) de coleta. Os dados desta sessão serão somados aos da anterior.`n`n" +
               "Desta vez, priorize o que você menos fez na sessão anterior (por exemplo: se dirigiu muito, ande a pé pelo centro e entre em lugares fechados; se ficou no centro, vá para outra região).`n`n" +
               "Mesmas regras: carregue o save, jogue de fato por 5 a 7 minutos, evite ficar parado em menus e feche o jogo normalmente."
        Show-NoticeDialog "Mais uma sessão de perfilação" $msg "Abrir o jogo" | Out-Null
    } else {
        $script:PgoSessions = 1
        $msg = "Essa build que está rodando vai perfilar o seu hardware: ela vai rodar mais lenta, é normal. No final ela vai gerar um executável com maior aproveitamento do seu PC.`n`n" +
               "Antes de abrir: use as MESMAS configurações com que você joga (resolução, DLSS/FSR, geração de quadros e ray tracing ligado). O perfil vale para o que for executado aqui.`n`n" +
               "O que fazer (5 a 7 minutos jogando de fato):`n" +
               "1. Carregue seu save (de preferência na cidade).`n" +
               "2. Dirija rápido pelo centro, onde há mais trânsito, prédios e pedestres.`n" +
               "3. Gire a câmera rápido em volta do carro e do personagem.`n" +
               "4. Entre e saia de lugares fechados (interior/exterior).`n" +
               "5. Evite ficar parado no menu de pausa, no mapa ou no F10: esse tempo não ajuda a otimizar o jogo.`n" +
               "6. Feche o jogo normalmente (não pelo Gerenciador de Tarefas).`n`n" +
               "Ao fechar, você pode jogar mais uma sessão para deixar o perfil mais completo, ou já gerar a build otimizada. Não feche o launcher."
        Show-NoticeDialog "Perfilação do seu hardware" $msg "Entendi, abrir o jogo" | Out-Null
    }
    Set-PgoStatus "Etapa 2/3: Perfilando (sessão $($script:PgoSessions)) - jogue de 5 a 7 minutos nas áreas mais pesadas e depois feche o jogo." "A build de perfilação roda mais lenta - é normal."
    New-Item -ItemType Directory -Force -Path $PgoVariantData | Out-Null
    # %p (processo) e %m (assinatura do binário): cada sessão grava o seu arquivo; a build final soma todos.
    $pat = Join-Path $PgoVariantData 'caipi-run-%p-%m.profraw'
    $p = Start-CaipiGame $cfg $gpu -PassThru -ForceHidden -PgoProfilePattern $pat
    if (-not $p) {
        Set-PgoRunning $false
        Set-PgoStatus "Nao foi possivel abrir o jogo." ""
        return
    }
    Add-Watcher @{ Name = 'pgo-profile'; Proc = $p; OnTick = 'Pgo-TickProfile'; OnDone = 'Pgo-AfterProfiling' }
}

function Pgo-AfterProfiling($w) {
    $code = Get-ExitCodeSafe $w.Proc
    $mins = ((Get-Date) - $w.Started).TotalMinutes
    $profraws = Get-ProfrawFiles
    if ($profraws.Count -eq 0) {
        Pgo-Fail "Nenhum dado de perfilacao foi gerado" "O jogo fechou (codigo $code) depois de $([math]::Round($mins, 1)) min sem gravar arquivos .profraw em:`n$PgoVariantData`n`nJogue pelo menos 2 minutos antes de fechar e tente de novo." $PlayLog
        return
    }
    if ($code -ne 0) {
        Show-ErrorDialog "O jogo fechou com erro durante a perfilacao" "Codigo de saida: $code. Os dados coletados ate o erro serao usados para gerar a build final." (Get-LogTail $PlayLog 150)
    } elseif ($mins -lt 3) {
        $ans = [System.Windows.MessageBox]::Show("Voce jogou so $([math]::Round($mins, 1)) minuto(s). Com 5 a 7 minutos nas areas pesadas a build fica melhor.`n`nSim = gerar a build final assim mesmo.`nNao = abrir o jogo de novo para jogar mais (os dados desta sessao sao mantidos).", "Perfilacao curta", "YesNo", "Question")
        if ($ans -ne 'Yes') { Pgo-StartProfiling -Again; return }
    } else {
        $ans = [System.Windows.MessageBox]::Show("Sessão $($script:PgoSessions) concluída ($([math]::Round($mins, 1)) min).`n`nQuer jogar mais uma sessão de coleta? Somar duas sessões em situações diferentes deixa o perfil mais representativo do seu jeito de jogar.`n`nSim = abrir o jogo para mais uma sessão.`nNão = gerar a build otimizada agora.", "Perfilação", "YesNo", "Question")
        if ($ans -eq 'Yes') { Pgo-StartProfiling -Again; return }
    }
    Pgo-StartUse
}

function Pgo-StartUse {
    Set-PgoStatus "Etapa 3/3: Gerando a build final otimizada (PGO + AVX2 + Fat LTO)..." "E a parte mais demorada (10 a 30 minutos). Nao feche o launcher."
    $p = Start-PgoBuilder 'Use'
    Add-Watcher @{ Name = 'pgo-use'; Proc = $p; OnTick = 'Pgo-TickBuild'; OnDone = 'Pgo-AfterUse' }
}

function Pgo-AfterUse($w) {
    $code = Get-ExitCodeSafe $w.Proc
    if ($code -ne 0) {
        Pgo-Fail "Falha ao gerar a build final otimizada" "O pgo-builder.ps1 (modo Use) terminou com codigo $code.`n`nA build de perfilacao (mais lenta) continua instalada. Clique em 'Gerar build PGO otimizada' para tentar gerar a final de novo, ou use 'Restaurar caipi.exe anterior' no Modo Avancado." $PgoBuildLog
        return
    }
    Set-PgoRunning $false
    Set-PgoStatus "[OK] Build PGO otimizada instalada!" "Tempo total: $(Format-Elapsed $script:PgoStarted)"
    $quality = ''
    try {
        $r = Get-Content $PgoReportFile -Raw -ErrorAction Stop | ConvertFrom-Json
        $match = switch ($r.SourceMatch) {
            'match'    { "Código idêntico ao da coleta: o perfil foi aproveitado em todas as funções." }
            'mismatch' { "Atenção: o código mudou depois da coleta. As partes alteradas ficaram sem otimização; para aproveitamento total, gere a build PGO de novo." }
            default    { "Coleta feita por uma versão antiga do launcher: não foi possível confirmar que o código é o mesmo." }
        }
        $quality = "`n`nPerfil: $($r.Sessions) sessão(ões), $($r.Functions) funções medidas.`n$match"
    } catch {}
    [System.Windows.MessageBox]::Show("Pronto! A build PGO otimizada para o seu PC foi gerada e instalada.$quality`n`nDaqui pra frente o jogo ja abre com ela.", "Build PGO concluida", "OK", "Information") | Out-Null
    if ($script:IsSimpleMode -and $script:WizStep -eq 5) { Show-WizardStep 6 }
}

function Do-RestoreBackup {
    $bak = "$CaipiExe.pre-pgo.bak"
    if (-not (Test-Path $bak)) {
        [System.Windows.MessageBox]::Show("Nenhum backup ($([System.IO.Path]::GetFileName($bak))) encontrado.", "Backup", "OK", "Information") | Out-Null
        return
    }
    Copy-Item $bak $CaipiExe -Force
    Remove-Item $PgoInstrFlag -Force -ErrorAction SilentlyContinue
    [System.Windows.MessageBox]::Show("Executavel anterior restaurado com sucesso!", "Restaurado", "OK", "Information") | Out-Null
}

# ------------------------------------------------------------------------------
# Pasta das texturas do DStorage (~16 GB)
# ------------------------------------------------------------------------------
function Get-CaipiProcesses {
    return @(Get-CimInstance Win32_Process -Filter "Name='caipi.exe' OR Name='caipi-amd.exe'" -ErrorAction SilentlyContinue)
}

function Show-DsMessage([string]$Text, [string]$Icon = 'Warning') {
    [System.Windows.MessageBox]::Show($Text, "Pasta das texturas", "OK", $Icon) | Out-Null
}

function Confirm-DsQuestion([string]$Text) {
    return ([System.Windows.MessageBox]::Show($Text, "Pasta das texturas", "YesNo", "Question") -eq 'Yes')
}

function Update-DStorageUI {
    if ($script:DsMoving) { return }
    $dsDir = Resolve-DStorageDir $cfg
    $di = Get-DriveInfo $dsDir
    $have = Get-DirSizeGB $dsDir
    $where = if ($cfg.DStorageDir) { $dsDir } else { "$dsDir  (padrão, dentro do cache)" }
    $info = "Disco $($di.Drive) ($($di.Media)) $([char]0x2014) $($di.FreeGB) GB livres $([char]0x2014) $have GB de texturas prontas"
    $TxtWizDsDir.Text = "$where`n$info"
    $TxtDsDir.Text = $where
    $TxtDsDriveInfo.Text = $info
    $TxtDsDriveInfo.Foreground = if ($di.IsSsd) { '#5CC4FF' } else { '#FFBE4F' }
}

# Para o pre-aquecimento em andamento (o arquivo de texturas aguenta ser
# interrompido; o proximo continua de onde este parou).
function Stop-PrewarmForChange {
    $w = @($script:Watchers | Where-Object { $_.Name -eq 'prewarm' }) | Select-Object -First 1
    if ($w) {
        [void]$script:Watchers.Remove($w)
        try { cmd /c "taskkill /T /F /PID $($w.Proc.Id) >nul 2>nul" | Out-Null } catch {}
        try { [void]$w.Proc.WaitForExit(10000) } catch {}
    }
    $deadline = (Get-Date).AddSeconds(15)
    while (@(Get-CaipiProcesses | Where-Object { $_.CommandLine -match 'prewarm-dstorage' }).Count -gt 0 -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
    }
    $script:PrewarmRunning = $false
    Set-WizBusy $false
    $PbWizPrewarm.IsIndeterminate = $false
    $TxtWizBcpackHeader.Text = "Pré-aquecimento pausado (trocando a pasta das texturas)..."
    $TxtWizBcpackHeader.Foreground = '#FFBE4F'
}

function Do-ChangeDStorageDir {
    if ($script:DsMoving) { return }
    if ($script:Busy -and -not $script:PrewarmRunning) {
        Show-DsMessage "Espere a tarefa atual terminar para trocar a pasta das texturas." 'Information'
        return
    }
    if (@(Get-CaipiProcesses | Where-Object { $_.CommandLine -notmatch 'prewarm-dstorage' }).Count -gt 0) {
        Show-DsMessage "Feche o jogo antes de trocar a pasta das texturas."
        return
    }
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = "Escolha onde guardar as texturas pré-aquecidas do DStorage (~16 GB, de preferência num SSD). O launcher cria a pasta 'Caipi-DStorage' dentro da escolhida."
    if ($dlg.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) { return }
    Set-DStorageDirFromPick $dlg.SelectedPath
}

# A pasta escolhida: move as texturas que ja existem e troca o atalho.
function Set-DStorageDirFromPick([string]$SelectedPath) {
    $picked = [System.IO.Path]::GetFullPath($SelectedPath).TrimEnd('\')
    if ($picked.StartsWith('\\')) {
        Show-DsMessage "Escolha uma pasta de um disco deste PC (pastas de rede não funcionam)."
        return
    }
    $link = [System.IO.Path]::GetFullPath((Get-DStorageLinkPath $cfg)).TrimEnd('\')
    $cacheReal = Get-RealPath (Resolve-EffectiveCacheDir $cfg)
    if ($picked -ieq $cacheReal -or $picked -ieq $link) {
        # De volta ao padrao, dentro do cache
        $newDir = ''
        $dst = $link
    } elseif ((Test-Path -LiteralPath (Join-Path $picked 'data.bin')) -or ((Split-Path $picked -Leaf) -in @('dstorage', 'Caipi-DStorage'))) {
        $newDir = $picked
        $dst = $picked
    } else {
        $newDir = Join-Path $picked 'Caipi-DStorage'
        $dst = $newDir
    }
    try {
        $root = [System.IO.Path]::GetPathRoot($dst)
        $fmt = (New-Object System.IO.DriveInfo($root)).DriveFormat
        if ($fmt -match '^FAT') {
            Show-DsMessage "O disco $root usa $fmt, que não aceita arquivos acima de 4 GB. Escolha um disco NTFS."
            return
        }
    } catch {}

    $curReal = if ($cfg.DStorageDir) {
        [System.IO.Path]::GetFullPath($cfg.DStorageDir.Trim()).TrimEnd('\')
    } elseif (Test-IsJunction $link) {
        Get-RealPath $link
    } else {
        $link
    }
    if ($dst -ieq $curReal) {
        if ([string]$cfg.DStorageDir -ne $newDir) { $cfg.DStorageDir = $newDir; Save-Config $cfg }
        Update-DStorageUI
        $TxtStatusFooter.Text = "As texturas já estão nessa pasta: $dst"
        return
    }
    if ($dst.StartsWith($curReal + '\', [System.StringComparison]::OrdinalIgnoreCase) -or
        $curReal.StartsWith($dst + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        Show-DsMessage "A nova pasta não pode ficar dentro da pasta atual das texturas (nem o contrário):`n$curReal"
        return
    }

    $haveGB = Get-DirSizeGB $curReal
    $hasData = Test-DirHasItems $curReal
    $dstHasStore = if ($newDir) {
        Test-Path -LiteralPath (Join-Path $dst 'data.bin')
    } else {
        (Test-Path -LiteralPath $link) -and -not (Test-IsJunction $link) -and (Test-Path -LiteralPath (Join-Path $link 'data.bin'))
    }
    $sameVol = [System.IO.Path]::GetPathRoot($curReal) -ieq [System.IO.Path]::GetPathRoot($dst)
    $wasPrewarming = [bool]$script:PrewarmRunning
    $pauseNote = if ($wasPrewarming) { "`n`nO pré-aquecimento em andamento é pausado e continua de onde parou, já na nova pasta." } else { '' }
    $keep = $false
    if ($dstHasStore) {
        if ($newDir -and -not (Test-TextureStoreFits $dst)) {
            Show-DsMessage "As texturas dessa pasta são de outra versão e este programa não consegue usá-las (ele apagaria todas para fazer de novo):`n$dst`n`nEscolha outra pasta."
            return
        }
        $dstGB = Get-DirSizeGB $dst
        $msg = "A pasta escolhida já tem texturas pré-aquecidas ($dstGB GB):`n$dst`n`nUsar essas?"
        if ($hasData) { $msg += "`n`nAs $haveGB GB da pasta atual não são apagadas: ficam em`n$curReal`n(pode apagar depois, se quiser)." }
        if (-not (Confirm-DsQuestion ($msg + $pauseNote))) { return }
        $keep = $true
    } elseif ($hasData) {
        $how = if ($sameVol) { "`n`n(Mesmo disco: é instantâneo.)" } else { "`n`nIsso pode levar alguns minutos." }
        $msg = "As $haveGB GB de texturas já pré-aquecidas serão movidas de:`n$curReal`npara:`n$dst$how$pauseNote`n`nContinuar?"
        if (-not (Confirm-DsQuestion $msg)) { return }
    } elseif ($wasPrewarming) {
        if (-not (Confirm-DsQuestion "As texturas passam a ficar em:`n$dst$pauseNote`n`nContinuar?")) { return }
    }

    if ($wasPrewarming) { Stop-PrewarmForChange }
    $script:ResumePrewarm = $wasPrewarming
    if ($keep) {
        # A pasta padrao com texturas sai do caminho (renomeada) para virar o atalho
        if (-not $cfg.DStorageDir -and (Test-Path -LiteralPath $link) -and -not (Test-IsJunction $link) -and $newDir) {
            Rename-Item -LiteralPath $link -NewName ("dstorage-antigo-" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
        }
        Complete-DStorageChange $newDir
        return
    }
    # O pre-aquecimento pode ter escrito mais desde a pergunta
    $haveGB = Get-DirSizeGB $curReal
    if (-not (Test-DirHasItems $curReal)) {
        Complete-DStorageChange $newDir
        return
    }
    if (-not $sameVol) {
        $di = Get-DriveInfo $dst
        if ($di.FreeGB -gt 0 -and $di.FreeGB -lt ($haveGB + 0.5)) {
            Show-DsMessage "Espaço insuficiente no disco $($di.Drive): livre $($di.FreeGB) GB, as texturas ocupam $haveGB GB."
            if ($script:ResumePrewarm) { $script:ResumePrewarm = $false; Start-WizPrewarm }
            return
        }
    }
    Start-DStorageMove $curReal $dst $newDir
}

function Start-DStorageMove([string]$Src, [string]$Dst, [string]$NewDir) {
    $script:DsMoveSrc = $Src
    $script:DsMoveDst = $Dst
    $script:DsMoveNew = $NewDir
    if (-not $NewDir) {
        # De volta ao padrao: a juncao sai e vira uma pasta comum
        $link = Get-DStorageLinkPath $cfg
        if (Test-IsJunction $link) { cmd /c "rmdir `"$link`"" | Out-Null }
    }
    New-Item -ItemType Directory -Force -Path $Dst | Out-Null
    if ([System.IO.Path]::GetPathRoot($Src) -ieq [System.IO.Path]::GetPathRoot($Dst)) {
        # Mesmo disco: so renomeia, instantaneo
        try {
            foreach ($item in @(Get-ChildItem -LiteralPath $Src -Force)) {
                Move-Item -LiteralPath $item.FullName -Destination (Join-Path $Dst $item.Name) -Force
            }
            Complete-DStorageMove $null
            return
        } catch {
            Write-LauncherErrorLog "mover texturas no mesmo disco falhou, usando robocopy: $($_.Exception.Message)"
        }
    }
    $script:DsMoving = $true
    Set-WizBusy $true
    $TxtStatusFooter.Text = "Movendo as texturas para $Dst ..."
    $TxtWizDsDir.Text = "Movendo as texturas para $Dst ..."
    $TxtDsDriveInfo.Text = "Movendo as texturas para $Dst ..."
    Remove-Item $DsMoveLog -Force -ErrorAction SilentlyContinue
    $rcArgs = "`"$($Src.TrimEnd('\'))`" `"$($Dst.TrimEnd('\'))`" /MOVE /E /R:1 /W:1 /NP /NFL /NDL /LOG:`"$DsMoveLog`""
    $p = Start-HiddenProcess 'robocopy.exe' $rcArgs
    Add-Watcher @{ Name = 'ds-move'; Proc = $p; OnTick = 'Update-DStorageMoveProgress'; OnDone = 'Complete-DStorageMove' }
}

function Update-DStorageMoveProgress($w) {
    $t = "Movendo as texturas para $($script:DsMoveDst) ... ($(Format-Elapsed $w.Started))"
    $TxtStatusFooter.Text = $t
    $TxtWizDsDir.Text = $t
    $TxtDsDriveInfo.Text = $t
}

function Complete-DStorageMove($w) {
    $script:DsMoving = $false
    Set-WizBusy $false
    if ($w) {
        $code = Get-ExitCodeSafe $w.Proc
        if ($code -ge 8 -or $code -lt 0) {
            $script:ResumePrewarm = $false
            Update-DStorageUI
            Show-ErrorDialog "Falha ao mover as texturas" "O robocopy terminou com código $code ao mover de:`n$($script:DsMoveSrc)`npara:`n$($script:DsMoveDst)`n`nA pasta das texturas não foi trocada." (Get-LogTail $DsMoveLog 120)
            return
        }
    }
    Complete-DStorageChange $script:DsMoveNew
    # A pasta antiga, vazia, sai (a padrao ja virou o atalho)
    $src = $script:DsMoveSrc
    if ($src -and (Test-Path -LiteralPath $src) -and -not (Test-IsJunction $src)) {
        if ((Get-ChildItem -LiteralPath $src -Force -ErrorAction SilentlyContinue | Measure-Object).Count -eq 0) {
            Remove-Item -LiteralPath $src -Force -ErrorAction SilentlyContinue
        }
    }
}

function Complete-DStorageChange([string]$NewDir) {
    $link = Get-DStorageLinkPath $cfg
    $cfg.DStorageDir = $NewDir
    Save-Config $cfg
    if (-not $NewDir -and (Test-IsJunction $link)) { cmd /c "rmdir `"$link`"" | Out-Null }
    $err = Ensure-DStorageLink $cfg
    Update-CacheStatusUI
    if ($err) {
        $script:ResumePrewarm = $false
        Show-ErrorDialog "Pasta das texturas" $err
        return
    }
    $TxtStatusFooter.Text = "Texturas do DStorage agora em: $(Resolve-DStorageDir $cfg)"
    if ($script:ResumePrewarm) {
        $script:ResumePrewarm = $false
        Start-WizPrewarm
    }
}

# ------------------------------------------------------------------------------
# Modo avancado (cache / importacao)
# ------------------------------------------------------------------------------
function Resolve-PickedCacheDir([string]$picked) {
    if (-not $picked) { return $DefaultCache }
    $p = $picked.Trim().TrimEnd('\')
    if (Test-Path (Join-Path $p 'Caipi\cache\pipelines')) { return (Join-Path $p 'Caipi\cache') }
    if (Test-Path (Join-Path $p 'Caipi\cache'))           { return (Join-Path $p 'Caipi\cache') }
    if (Test-Path (Join-Path $p 'cache\pipelines'))      { return (Join-Path $p 'cache') }
    if (Test-Path (Join-Path $p 'cache'))                { return (Join-Path $p 'cache') }
    if ((Split-Path $p -Leaf) -ieq 'pipelines') {
        $parent = Split-Path $p -Parent
        if ($parent -and (Test-Path $parent)) { return $parent }
    }
    return $p
}

function Do-BrowseCache {
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = "Selecione a pasta da build anterior do Caipi ou onde guardar o cache (o launcher identifica a pasta 'cache' automaticamente)"
    if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        $resolved = Resolve-PickedCacheDir $dlg.SelectedPath
        $TxtCacheDir.Text = $resolved
        Update-CacheStatusUI
        Pull-UiToConfig
        Save-Config $cfg
        if ($resolved -ne $dlg.SelectedPath) {
            $TxtStatusFooter.Text = "Pasta 'cache' detectada automaticamente em: $resolved"
        }
    }
}

function Do-ImportCache {
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = "Selecione a pasta antiga do Caipi ou diretamente a pasta 'cache' antiga"
    if ($dlg.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) { return }

    $picked = $dlg.SelectedPath
    $srcCache = Find-OldCacheDir $picked
    if (-not $srcCache) {
        [System.Windows.MessageBox]::Show("Nenhuma pasta 'pipelines' encontrada em:`n$picked`n`nSelecione a pasta raiz antiga do Caipi ou a pasta 'cache'.", "Cache nao encontrado", "OK", "Warning") | Out-Null
        return
    }

    $hasPipes = Test-HasPipelineCache $srcCache
    $hasDs = Test-Path (Join-Path $srcCache 'dstorage')
    $hasDrawn = Test-Path (Join-Path $srcCache 'pipelines\drawn-pipelines.txt')
    $oldDataDir = Find-OldDataDir $picked
    if (-not $oldDataDir) { $oldDataDir = Find-OldDataDir $srcCache }
    $saveNote = if ($oldDataDir) { "`n- Save antigo detectado: Sim (sera importado para Caipi\data)" } else { "" }
    $summary = "Cache encontrado em:`n$srcCache`n`n- Cache de pipelines/shaders: $(if ($hasPipes) {'Sim (pronto!)'} else {'Vazio'})`n- BCPack pre-aquecido: $(if ($hasDs) {'Sim'} else {'Nao'})`n- drawn-pipelines.txt: $(if ($hasDrawn) {'Sim'} else {'Nao'})$saveNote`n`nDeseja VINCULAR direto (SIM = instantaneo, 0 GB extra, ideal se ja esta no SSD) ou COPIAR para a pasta de cache atual (NAO = copia em segundo plano)?"

    $ans = [System.Windows.MessageBox]::Show($summary, "Importar Cache Antigo", "YesNoCancel", "Question")
    if ($ans -eq 'Cancel') { return }

    if ($ans -eq 'Yes') {
        $TxtCacheDir.Text = $srcCache
        Pull-UiToConfig
        Save-Config $cfg
        Ensure-CacheJunction $srcCache
        if ($oldDataDir) { Import-OldSaveData $picked | Out-Null; if (-not $script:SaveImportedFrom) { Import-OldSaveData $srcCache | Out-Null } }
        Update-CacheStatusUI
        $TxtStatusFooter.Text = "Cache antigo vinculado instantaneamente: $srcCache"
    } elseif ($ans -eq 'No') {
        $dstCache = if ($TxtCacheDir.Text.Trim().Length -gt 0) { $TxtCacheDir.Text.Trim() } else { $DefaultCache }
        New-Item -ItemType Directory -Force -Path $dstCache | Out-Null
        if ($oldDataDir) { Import-OldSaveData $picked | Out-Null; if (-not $script:SaveImportedFrom) { Import-OldSaveData $srcCache | Out-Null } }
        $TxtStatusFooter.Text = "Copiando cache antigo para $dstCache ..."
        $script:ImportSrc = $srcCache
        Set-WizBusy $true
        $rcArgs = "`"$($srcCache.TrimEnd('\'))`" `"$($dstCache.TrimEnd('\'))`" /E /MT:16 /R:1 /W:1 /NP /NFL /NDL /LOG:`"$ImportLog`""
        $p = Start-HiddenProcess 'robocopy.exe' $rcArgs
        Add-Watcher @{ Name = 'import-adv'; Proc = $p; OnDone = 'Complete-AdvImport' }
    }
}

function Complete-AdvImport($w) {
    Set-WizBusy $false
    $code = Get-ExitCodeSafe $w.Proc
    if ($code -ge 8 -or $code -lt 0) {
        Show-ErrorDialog "Falha ao copiar o cache antigo" "O robocopy terminou com codigo $code." (Get-LogTail $ImportLog 120)
        return
    }
    Update-CacheStatusUI
    $TxtStatusFooter.Text = "Cache antigo copiado de: $($script:ImportSrc)"
}

function Do-PlayNow([switch]$NoPrep) {
    Pull-UiToConfig
    Save-Config $cfg
    if ($script:ControlsDirty) { Save-ControlsIni | Out-Null }
    Ensure-DirectPlayCmd | Out-Null
    Update-WindowBranding

    if (-not (Test-GameDir $cfg.GameDir)) {
        [System.Windows.MessageBox]::Show("Selecione primeiro a pasta do jogo (com game_scarlett_master.exe).", "Pasta do jogo", "OK", "Warning") | Out-Null
        return
    }

    if (Test-Path $PgoInstrFlag) {
        $ans = [System.Windows.MessageBox]::Show("A build de PERFILACAO (mais lenta) ainda esta instalada, porque a build PGO nao foi concluida.`n`nSim = voltar para o executavel normal antes de jogar.`nNao = jogar assim mesmo.", "Build de perfilacao instalada", "YesNo", "Question")
        if ($ans -eq 'Yes') { Do-RestoreBackup }
    }

    if ($gpu.IsNvidia -and -not $cfg.NvProfileApplied) {
        Invoke-ApplyNvProfileAuto $cfg $gpu | Out-Null
        Update-NvHeapUI
    }

    if (Test-UseNative $cfg $gpu) {
        if (-not $NoPrep -and -not (Test-NativeReady $cfg $gpu)) {
            $msg = "As pipelines do renderizador nativo ainda não foram preparadas para o seu driver (é feito uma vez, e de novo quando o driver muda).`n`nPreparar agora: deve levar uns $(Get-NativePrepGuess), com o jogo fechado; quando terminar, o jogo abre sozinho.`n`nJogar assim mesmo: o próprio jogo prepara antes de começar, com uma janela de progresso. Se você cancelar, ele abre assim que o essencial estiver pronto (alguns minutos) e o que faltar é compilado quando aparecer."
            $ans = Show-ChoiceDialog "Preparar as pipelines antes de jogar?" $msg "Preparar agora" "Jogar assim mesmo"
            if ($ans -eq 'A') {
                if ($script:IsSimpleMode) { $script:NativeOffered = $true; Show-WizardStep 4 }
                [void](Start-NativePrep 'play')
                return
            }
            if ($ans -ne 'B') { return }
        }
    } elseif (-not (Confirm-FirstRunPipelineWarning $cfg)) { return }

    $TxtStatusFooter.Text = "Iniciando jogo..."
    $ok = Start-CaipiGame $cfg $gpu
    if ($ok) {
        $TxtStatusFooter.Text = "Jogo iniciado! Fechando launcher..."
        $window.Close()
    }
}

# ------------------------------------------------------------------------------
# Gerenciador completo de Caipi\controls.ini (Perfis, Mouse, Extras e Keybinds)
# ------------------------------------------------------------------------------
$script:InvCulture        = [System.Globalization.CultureInfo]::InvariantCulture
$script:ControlsDirty     = $false
$script:ControlsLoading   = $false
$script:ControlsProfile   = 'modern'
$script:CtrlBindings      = @{}
$script:CtrlKeyButtons    = @{}
$script:CapturingCtrlKey  = $null
$script:CaptureStartedAt  = [DateTime]::MinValue

$script:ControlsKeyDefs = @(
    # --- A pe e Acoes: Movimento ---
    @{ Key='move_up';      Aliases=@('moveup');     Cat='OnFoot';  Group='Movimento';        Label='Andar para frente / Acelerar'; Pad="LS$([char]0x2191)";   Modern='W';         Classic='W';          Tip='Mover para frente a pé ou acelerar em veículos.' }
    @{ Key='move_down';    Aliases=@('movedown');   Cat='OnFoot';  Group='Movimento';        Label='Andar para trás / Frear';      Pad="LS$([char]0x2193)";   Modern='S';         Classic='S';          Tip='Mover para trás a pé ou frear/ré em veículos.' }
    @{ Key='move_left';    Aliases=@('moveleft');   Cat='OnFoot';  Group='Movimento';        Label='Mover à esquerda / Virar';     Pad='LS←';   Modern='A';         Classic='A';          Tip='Deslocar à esquerda a pé ou virar à esquerda.' }
    @{ Key='move_right';   Aliases=@('moveright');  Cat='OnFoot';  Group='Movimento';        Label='Mover à direita / Virar';      Pad="LS$([char]0x2192)";   Modern='D';         Classic='D';          Tip='Deslocar à direita a pé ou virar à direita.' }
    @{ Key='walk';         Aliases=@();             Cat='OnFoot';  Group='Movimento';        Label='Caminhar devagar (segurar)';   Pad='Walk';  Modern='none';      Classic='G';          Tip='Segure para caminhar devagar (usa walk_scale).' }

    # --- A pe e Acoes: Acoes Principais ---
    @{ Key='sprint';       Aliases=@('a');          Cat='OnFoot';  Group='Ações Principais'; Label='Correr / Freio de Mão';        Pad='A';     Modern='Shift';     Classic='Space';      Tip='Botão Xbox A (Modern: correr/freio; Classic: pular/freio).' }
    @{ Key='jump';         Aliases=@('x','melee');  Cat='OnFoot';  Group='Ações Principais'; Label='Pular / Corpo a Corpo';        Pad='X';     Modern='Space';     Classic='Mouse3, B';  Tip='Botão Xbox X (Modern: pular/golpear; Classic: corpo a corpo).' }
    @{ Key='reload';       Aliases=@('b');          Cat='OnFoot';  Group='Ações Principais'; Label='Recarregar / Cancelar';        Pad='B';     Modern='R';         Classic='Ctrl';       Tip='Botão Xbox B (recarregar, agachar/cancelar conforme esquema).' }
    @{ Key='enter_vehicle';Aliases=@('y');          Cat='OnFoot';  Group='Ações Principais'; Label='Entrar / Sair de Veículo';     Pad='Y';     Modern='F';         Classic='F, E';       Tip='Botão Xbox Y (entrar, roubar ou sair de veículos).' }
    @{ Key='interact';     Aliases=@();             Cat='OnFoot';  Group='Ações Principais'; Label='Interagir (Contexto)';         Pad='D-Dir'; Modern='E';         Classic='none';       Tip='Ação contextual (também envia D-Pad Direita).' }
    @{ Key='weapon_wheel'; Aliases=@('lb');         Cat='OnFoot';  Group='Ações Principais'; Label='Roda de Armas / Itens';        Pad='LB';    Modern='Tab';       Classic='Tab';        Tip='Left Bumper: segure para abrir a roda de armas.' }
    @{ Key='cover';        Aliases=@('rb');         Cat='OnFoot';  Group='Ações Principais'; Label='Cobertura / Atirar do Carro';  Pad='RB';    Modern='Q';         Classic='Q';          Tip='Right Bumper: pegar cobertura ou atirar do veículo.' }
    @{ Key='crouch';       Aliases=@('ls');         Cat='OnFoot';  Group='Ações Principais'; Label='Agachar / Furtividade';        Pad='L3';    Modern='Ctrl';      Classic='Shift';      Tip='Clique do analógico esquerdo (L3).' }
    @{ Key='look_behind';  Aliases=@('rs');         Cat='OnFoot';  Group='Ações Principais'; Label='Olhar para Trás';              Pad='R3';    Modern='C';         Classic='C';          Tip='Clique do analógico direito (R3; botão do meio também ativa).' }
    @{ Key='focus';        Aliases=@();             Cat='OnFoot';  Group='Ações Principais'; Label='Foco / Habilidade Especial';   Pad='L3+R3'; Modern='CapsLock';  Classic='CapsLock';   Tip='Pressiona L3 + R3 simultaneamente.' }
    @{ Key='view';         Aliases=@('back','select'); Cat='OnFoot'; Group='Ações Principais'; Label='Câmera / Alternar Visão';    Pad='View';  Modern='V';         Classic='V, M';       Tip='Alterna distância da câmera / visão (Botão View).' }
    @{ Key='menu';         Aliases=@('start');      Cat='OnFoot';  Group='Ações Principais'; Label='Menu / Pausa';                 Pad='Menu';  Modern='Esc';       Classic='Esc';        Tip='Abre o menu de pausa (Botão Menu/Start).' }
    @{ Key='shoot_key';    Aliases=@('rt');         Cat='OnFoot';  Group='Ações Principais'; Label='Atirar / Acelerar (Teclado)';  Pad='RT';    Modern='X';         Classic='X';          Tip='Alternativa de teclado ao gatilho direito (LMB já dispara).' }
    @{ Key='aim_key';      Aliases=@('lt');         Cat='OnFoot';  Group='Ações Principais'; Label='Mirar / Frear (Teclado)';      Pad='LT';    Modern='Z';         Classic='Z';          Tip='Alternativa de teclado ao gatilho esquerdo (RMB já mira).' }

    # --- A pe e Acoes: D-Pad e Menus ---
    @{ Key='dpad_up';      Aliases=@('dpadup');     Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='D-Pad Cima (Celular)';         Pad="D-$([char]0x2191)";   Modern='Up';        Classic='Up, T';      Tip='D-Pad Cima (abrir celular / navegar menu).' }
    @{ Key='dpad_down';    Aliases=@('dpaddown');   Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='D-Pad Baixo (Personagem)';     Pad="D-$([char]0x2193)";   Modern='Down';      Classic='Down';       Tip='D-Pad Baixo (troca de personagem / menu).' }
    @{ Key='dpad_left';    Aliases=@('dpadleft');   Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='D-Pad Esquerda';               Pad='D-←';   Modern='Left';      Classic='Left';       Tip='D-Pad Esquerda (ação contextual / menu).' }
    @{ Key='dpad_right';   Aliases=@('dpadright');  Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='D-Pad Direita';                Pad="D-$([char]0x2192)";   Modern='Right';     Classic='Right';      Tip='D-Pad Direita (interação / menu).' }
    @{ Key='confirm';      Aliases=@();             Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='Confirmar em Menus';           Pad='A';     Modern='Enter';     Classic='Enter';      Tip='Tecla extra de confirmação em menus (Xbox A).' }
    @{ Key='cancel';       Aliases=@();             Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='Voltar / Cancelar em Menus';   Pad='B';     Modern='Backspace'; Classic='Backspace';  Tip='Tecla extra de voltar/cancelar (Xbox B).' }
    @{ Key='pause';        Aliases=@();             Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='Atalho de Pausa';              Pad='Menu';  Modern='P';         Classic='P';          Tip='Tecla alternativa para pausar.' }
    @{ Key='map';          Aliases=@();             Cat='OnFoot';  Group='D-Pad e Atalhos';  Label='Atalho do Mapa';               Pad='Menu';  Modern='M';         Classic='none';       Tip='Tecla alternativa de mapa/menu.' }

    # --- Veiculos e Puzzle Drag ---
    @{ Key='handbrake';        Aliases=@();                  Cat='Vehicle'; Group='Veículos e Minigames (Puzzle Drag)'; Label='Freio de Mão (keyboard_driving)'; Pad='A';     Modern='Space'; Classic='Space';  Tip='Freio de mão ao dirigir pelo teclado.' }
    @{ Key='horn';             Aliases=@();                  Cat='Vehicle'; Group='Veículos e Minigames (Puzzle Drag)'; Label='Buzina no Veículo';               Pad='L3';    Modern='none';  Classic='G';      Tip='Buzina ao dirigir (requer keyboard_driving=1).' }
    @{ Key='radio_wheel';      Aliases=@();                  Cat='Vehicle'; Group='Veículos e Minigames (Puzzle Drag)'; Label='Rádio / Menu do Veículo';         Pad='D-←';   Modern='none';  Classic='Q';      Tip='Rádio / menu do veículo ao dirigir.' }
    @{ Key='headlights';       Aliases=@();                  Cat='Vehicle'; Group='Veículos e Minigames (Puzzle Drag)'; Label='Faróis do Veículo';               Pad='B';     Modern='none';  Classic='H';      Tip='Alterna faróis ao dirigir (requer keyboard_driving=1).' }
    @{ Key='right_stick_mouse';Aliases=@('rightstickmouse'); Cat='Vehicle'; Group='Veículos e Minigames (Puzzle Drag)'; Label='Mouse -> Analógico Direito';      Pad='RS';    Modern='Alt';   Classic='Alt';    Tip='Segure no modo direct para mover o analógico direito em minigames.' }
    @{ Key='left_stick_drag';  Aliases=@();                  Cat='Vehicle'; Group='Veículos e Minigames (Puzzle Drag)'; Label='Puzzle Drag: Analógico Esq.';     Pad='L-Drg'; Modern='none';  Classic='Mouse4'; Tip='Segure e mova o mouse para segurar o analógico esquerdo em puzzles.' }
    @{ Key='right_stick_drag'; Aliases=@();                  Cat='Vehicle'; Group='Veículos e Minigames (Puzzle Drag)'; Label='Puzzle Drag: Analógico Dir.';     Pad='R-Drg'; Modern='none';  Classic='Mouse5'; Tip='Segure e mova o mouse para girar dials/fechaduras no analógico direito.' }

    # --- Aeronaves e Helicopteros ---
    @{ Key='flight_throttle_up';   Aliases=@('flightthrottleup');   Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Acelerar / Subir';          Pad='RT';  Modern='none'; Classic='NumAdd';      Tip='Potência do avião ou subida do helicóptero (LMB também acelera).' }
    @{ Key='flight_throttle_down'; Aliases=@('flightthrottledown'); Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Frear / Descer';            Pad='LT';  Modern='none'; Classic='NumSubtract'; Tip='Reduzir potência / descer helicóptero (RMB também freia).' }
    @{ Key='flight_pitch_down';    Aliases=@('flightpitchdown');    Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Inclinar Nariz p/ Baixo';   Pad="LS$([char]0x2191)"; Modern='none'; Classic='W, Num8';     Tip='Pitch para frente (nariz para baixo).' }
    @{ Key='flight_pitch_up';      Aliases=@('flightpitchup');      Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Inclinar Nariz p/ Cima';    Pad="LS$([char]0x2193)"; Modern='none'; Classic='S, Num5';     Tip='Pitch para trás (decolar / subir nariz).' }
    @{ Key='flight_roll_left';     Aliases=@('flightrollleft');     Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Rolar para Esquerda';       Pad='LS←'; Modern='none'; Classic='A, Num4';     Tip='Inclinar asas para a esquerda.' }
    @{ Key='flight_roll_right';    Aliases=@('flightrollright');    Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Rolar para Direita';        Pad="LS$([char]0x2192)"; Modern='none'; Classic='D, Num6';     Tip='Inclinar asas para a direita.' }
    @{ Key='flight_yaw_left';      Aliases=@('flightyawleft');      Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Leme / Guinada Esquerda';   Pad='X';   Modern='none'; Classic='Q, Num7';     Tip='Virar o leme à esquerda.' }
    @{ Key='flight_yaw_right';     Aliases=@('flightyawright');     Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Leme / Guinada Direita';    Pad='B';   Modern='none'; Classic='E, Num9';     Tip='Virar o leme à direita.' }
    @{ Key='flight_fire';          Aliases=@('flightfire');         Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Disparar Armas da Aeronave';Pad='RB';  Modern='none'; Classic='Space, Num0'; Tip='Dispara armamento da aeronave.' }
    @{ Key='flight_gear';          Aliases=@('flightgear');         Cat='Vehicle'; Group='Aeronaves e Helicópteros (Assento de Piloto)'; Label='Trem de Pouso';             Pad='L3';  Modern='none'; Classic='G';           Tip='Recolher / baixar trem de pouso.' }
)

function Read-ControlsIniText([string]$Path) {
    if (-not (Test-Path $Path)) { return '' }
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) {
        return [System.Text.Encoding]::Unicode.GetString($bytes, 2, $bytes.Length - 2)
    }
    if ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFE -and $bytes[1] -eq 0xFF) {
        return [System.Text.Encoding]::BigEndianUnicode.GetString($bytes, 2, $bytes.Length - 2)
    }
    if ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) {
        return [System.Text.Encoding]::UTF8.GetString($bytes, 3, $bytes.Length - 3)
    }
    return [System.Text.Encoding]::UTF8.GetString($bytes)
}

function Parse-ControlsIni([string]$Text) {
    $map = @{}
    if (-not $Text) { return $map }
    foreach ($rawLine in ($Text -split "`r?`n")) {
        $code = ($rawLine -split '[;#]', 2)[0].Trim()
        if (-not $code -or $code.StartsWith('[')) { continue }
        $idx = $code.IndexOf('=')
        if ($idx -gt 0) {
            $k = $code.Substring(0, $idx).Trim().TrimStart([char]0xFEFF).ToLowerInvariant()
            $v = $code.Substring($idx + 1).Trim()
            if ($k -and $v) { $map[$k] = $v }
        }
    }
    return $map
}

function Upsert-ControlsIniKey([string]$Text, [string]$Key, [string[]]$Aliases, [string]$Value) {
    $targets = @($Key.ToLowerInvariant())
    foreach ($a in $Aliases) { if ($a) { $targets += $a.ToLowerInvariant() } }
    $lines = if ($Text) { @($Text.TrimStart([char]0xFEFF) -split "`r?`n") } else { @() }
    # Remove trailing empty line from split
    if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') {
        $lines = if ($lines.Count -gt 1) { $lines[0..($lines.Count - 2)] } else { @() }
    }
    $out = New-Object System.Collections.Generic.List[string]
    $replaced = $false
    foreach ($rawLine in $lines) {
        $code = ($rawLine -split '[;#]', 2)[0].Trim()
        $matched = $false
        if ($code -and -not $code.StartsWith('[')) {
            $eq = $code.IndexOf('=')
            if ($eq -gt 0) {
                $lhs = $code.Substring(0, $eq).Trim().ToLowerInvariant()
                if ($targets -contains $lhs) { $matched = $true }
            }
        }
        if ($matched) {
            if (-not $replaced) {
                $out.Add("$Key = $Value")
                $replaced = $true
            }
            continue
        }
        $out.Add($rawLine)
    }
    if (-not $replaced) {
        if ($out.Count -eq 0) {
            $out.Add('# Mouse & Keyboard controls for caipi (editable live via F10 -> Controls)')
        }
        $out.Add("$Key = $Value")
    }
    return (($out -join "`r`n") + "`r`n")
}

function Remove-ControlsIniKeys([string]$Text, [string[]]$Names) {
    if (-not $Text) { return '' }
    $lowerNames = @($Names | ForEach-Object { $_.ToLowerInvariant() })
    $lines = @($Text.TrimStart([char]0xFEFF) -split "`r?`n")
    if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') {
        $lines = if ($lines.Count -gt 1) { $lines[0..($lines.Count - 2)] } else { @() }
    }
    $out = New-Object System.Collections.Generic.List[string]
    foreach ($rawLine in $lines) {
        $code = ($rawLine -split '[;#]', 2)[0].Trim()
        $drop = $false
        if ($code -and -not $code.StartsWith('[')) {
            $eq = $code.IndexOf('=')
            if ($eq -gt 0) {
                $lhs = $code.Substring(0, $eq).Trim().ToLowerInvariant()
                if ($lowerNames -contains $lhs) { $drop = $true }
            }
        }
        if (-not $drop) { $out.Add($rawLine) }
    }
    if ($out.Count -eq 0) { return '' }
    return (($out -join "`r`n") + "`r`n")
}

function Convert-WpfKeyToCaipiName([System.Windows.Input.KeyEventArgs]$e) {
    $k = if ($e.Key -eq [System.Windows.Input.Key]::System) { $e.SystemKey } else { $e.Key }
    $s = $k.ToString()
    if ($s -match '^[A-Z]$') { return $s }
    if ($s -match '^D([0-9])$') { return $Matches[1] }
    if ($s -match '^NumPad([0-9])$') { return "Num$($Matches[1])" }
    if ($s -match '^F([1-9]|1[0-2])$') { return $s }
    switch ($s) {
        'LeftShift'        { return 'Shift' }
        'RightShift'       { return 'Shift' }
        'LeftCtrl'         { return 'Ctrl' }
        'RightCtrl'        { return 'Ctrl' }
        'LeftAlt'          { return 'Alt' }
        'RightAlt'         { return 'Alt' }
        'Space'            { return 'Space' }
        'Tab'              { return 'Tab' }
        'Return'           { return 'Enter' }
        'Back'             { return 'Backspace' }
        'Capital'          { return 'CapsLock' }
        'Up'               { return 'Up' }
        'Down'             { return 'Down' }
        'Left'             { return 'Left' }
        'Right'            { return 'Right' }
        'Insert'           { return 'Insert' }
        'Delete'           { return 'Delete' }
        'Home'             { return 'Home' }
        'End'              { return 'End' }
        'PageUp'           { return 'PageUp' }
        'PageDown'         { return 'PageDown' }
        'Add'              { return 'NumAdd' }
        'Subtract'         { return 'NumSubtract' }
        'Multiply'         { return 'NumMultiply' }
        'Divide'           { return 'NumDivide' }
        'Decimal'          { return 'NumDecimal' }
        'OemMinus'         { return 'Minus' }
        'OemPlus'          { return 'Equals' }
        'OemComma'         { return 'Comma' }
        'OemPeriod'        { return 'Period' }
        'OemQuestion'      { return 'Slash' }
        'OemSemicolon'     { return 'Semicolon' }
        'OemOpenBrackets'  { return 'LBracket' }
        'OemCloseBrackets' { return 'RBracket' }
        'OemPipe'          { return 'Backslash' }
        'Oem3'             { return 'Grave' }
        'OemQuotes'        { return 'Quote' }
        default            { return $null }
    }
}

function Update-KeycapVisual([string]$KeyName) {
    $btn = $script:CtrlKeyButtons[$KeyName]
    if (-not $btn) { return }
    $val = [string]$script:CtrlBindings[$KeyName]
    if ($script:CapturingCtrlKey -eq $KeyName) {
        $btn.Content     = 'Pressione...'
        $btn.Background  = '#3B164D'
        $btn.BorderBrush = '#FF3B9A'
        $btn.Foreground  = '#FFE2F2'
    } elseif (-not $val -or $val -ieq 'none' -or $val -ieq 'unbound') {
        $btn.Content     = [string][char]0x2014
        $btn.Background  = '#0D0B18'
        $btn.BorderBrush = '#282142'
        $btn.Foreground  = '#70658F'
    } else {
        $btn.Content     = $val
        $btn.Background  = '#151129'
        $btn.BorderBrush = '#3E3266'
        $btn.Foreground  = '#F5F2FF'
    }
}

function Stop-ControlsKeyCapture {
    if ($script:CapturingCtrlKey) {
        $prev = $script:CapturingCtrlKey
        $script:CapturingCtrlKey = $null
        Update-KeycapVisual $prev
    }
}

function Start-ControlsKeyCapture([string]$KeyName) {
    if ($script:CapturingCtrlKey -and $script:CapturingCtrlKey -ne $KeyName) {
        Stop-ControlsKeyCapture
    }
    $script:CapturingCtrlKey = $KeyName
    $script:CaptureStartedAt = [DateTime]::UtcNow
    Update-KeycapVisual $KeyName
    Set-FooterStatus "Aguardando tecla ou botão do mouse para '$KeyName' (Esc cancela)..." 'info'
}

function Set-ControlsDirty([bool]$IsDirty) {
    $script:ControlsDirty = $IsDirty
    if ($IsDirty) {
        $TxtCtrlFileState.Text = 'Alterações não salvas'
        $TxtCtrlFileState.Foreground = '#FFBE4F'
    } else {
        $TxtCtrlFileState.Text = if (Test-Path $ControlsIniFile) { 'Caipi\controls.ini sincronizado' } else { 'Padrão (sem controls.ini)' }
        $TxtCtrlFileState.Foreground = '#3CE398'
    }
}

function Apply-ControlsBindingValue([string]$KeyName, [string]$NewValue) {
    $script:CtrlBindings[$KeyName] = $NewValue
    $script:CapturingCtrlKey = $null
    Update-KeycapVisual $KeyName
    $script:ControlsProfile = 'custom'
    $script:ControlsLoading = $true
    $RbCtrlProfCustom.IsChecked = $true
    $script:ControlsLoading = $false
    Set-ControlsDirty $true
    $shown = if ($NewValue -ieq 'none') { 'desvinculada' } else { $NewValue }
    Set-FooterStatus "Tecla '$KeyName' definida para $shown. Clique em Salvar Controles para gravar." 'info'
}

function Apply-ControlsProfile([string]$ProfileName) {
    Stop-ControlsKeyCapture
    $script:ControlsProfile = $ProfileName
    if ($ProfileName -eq 'modern') {
        foreach ($d in $script:ControlsKeyDefs) {
            $script:CtrlBindings[$d.Key] = $d.Modern
            Update-KeycapVisual $d.Key
        }
    } elseif ($ProfileName -eq 'classic') {
        foreach ($d in $script:ControlsKeyDefs) {
            $script:CtrlBindings[$d.Key] = $d.Classic
            Update-KeycapVisual $d.Key
        }
    }
    if (-not $script:ControlsLoading) {
        Set-ControlsDirty $true
        $pLabel = switch ($ProfileName) { 'classic' { 'Classic PC' } 'custom' { 'Personalizado' } default { 'Modern PC (Padrão)' } }
        Set-FooterStatus "Perfil '$pLabel' aplicado. Clique em Salvar Controles para gravar em controls.ini." 'info'
    }
}

function Build-ControlsKeybindLists {
    $ListCtrlOnFoot.Children.Clear()
    $ListCtrlVehicle.Children.Clear()
    $script:CtrlKeyButtons.Clear()

    $keycapStyle = $window.FindResource('KeycapBtn')
    $clearStyle  = $window.FindResource('KeyClearBtn')
    $bgSurface   = $window.FindResource('BgSurface')
    $borderSub   = $window.FindResource('BorderSubtle')
    $fontDisp    = New-Object System.Windows.Media.FontFamily('Bahnschrift, Segoe UI')
    $fontMono    = New-Object System.Windows.Media.FontFamily('Cascadia Mono, Consolas')

    foreach ($cat in @('OnFoot', 'Vehicle')) {
        $hostPanel = if ($cat -eq 'OnFoot') { $ListCtrlOnFoot } else { $ListCtrlVehicle }
        $catItems  = @($script:ControlsKeyDefs | Where-Object { $_.Cat -eq $cat })
        $groups    = @($catItems | ForEach-Object { $_.Group } | Select-Object -Unique)

        foreach ($grp in $groups) {
            $card = New-Object System.Windows.Controls.Border
            $card.Background = $bgSurface
            $card.BorderBrush = $borderSub
            $card.BorderThickness = New-Object System.Windows.Thickness(1)
            $card.CornerRadius = New-Object System.Windows.CornerRadius(10)
            $card.Padding = New-Object System.Windows.Thickness(15, 12, 15, 10)
            $card.Margin = New-Object System.Windows.Thickness(0, 0, 0, 10)

            $cardStack = New-Object System.Windows.Controls.StackPanel
            $hdr = New-Object System.Windows.Controls.TextBlock
            $hdr.Text = $grp
            $hdr.FontFamily = $fontDisp
            $hdr.FontSize = 14
            $hdr.FontWeight = 'Bold'
            $hdr.Foreground = '#FFFFFF'
            $hdr.Margin = New-Object System.Windows.Thickness(0, 0, 0, 10)
            $cardStack.Children.Add($hdr) | Out-Null

            $grid = New-Object System.Windows.Controls.Primitives.UniformGrid
            $grid.Columns = 2

            $grpItems = @($catItems | Where-Object { $_.Group -eq $grp })
            foreach ($item in $grpItems) {
                $rowBox = New-Object System.Windows.Controls.Border
                $rowBox.Background = '#110E20'
                $rowBox.BorderBrush = '#241D3D'
                $rowBox.BorderThickness = New-Object System.Windows.Thickness(1)
                $rowBox.CornerRadius = New-Object System.Windows.CornerRadius(7)
                $rowBox.Padding = New-Object System.Windows.Thickness(10, 6, 6, 6)
                $rowBox.Margin = New-Object System.Windows.Thickness(0, 0, 8, 7)
                $rowBox.ToolTip = $item.Tip

                $rowGrid = New-Object System.Windows.Controls.Grid
                $c0 = New-Object System.Windows.Controls.ColumnDefinition; $c0.Width = New-Object System.Windows.GridLength(1, [System.Windows.GridUnitType]::Star)
                $c1 = New-Object System.Windows.Controls.ColumnDefinition; $c1.Width = [System.Windows.GridLength]::Auto
                $c2 = New-Object System.Windows.Controls.ColumnDefinition; $c2.Width = [System.Windows.GridLength]::Auto
                $rowGrid.ColumnDefinitions.Add($c0)
                $rowGrid.ColumnDefinitions.Add($c1)
                $rowGrid.ColumnDefinitions.Add($c2)

                $lblStack = New-Object System.Windows.Controls.StackPanel
                $lblStack.VerticalAlignment = 'Center'
                $lblStack.Margin = New-Object System.Windows.Thickness(0, 0, 8, 0)

                $lblTxt = New-Object System.Windows.Controls.TextBlock
                $lblTxt.Text = $item.Label
                $lblTxt.FontSize = 12
                $lblTxt.FontWeight = 'SemiBold'
                $lblTxt.Foreground = '#ECE7FA'
                $lblTxt.TextTrimming = 'CharacterEllipsis'
                $lblStack.Children.Add($lblTxt) | Out-Null

                $subRow = New-Object System.Windows.Controls.StackPanel
                $subRow.Orientation = 'Horizontal'
                $subRow.Margin = New-Object System.Windows.Thickness(0, 2, 0, 0)

                $padBadge = New-Object System.Windows.Controls.Border
                $padBadge.Background = '#211A3A'
                $padBadge.BorderBrush = '#3B2E66'
                $padBadge.BorderThickness = New-Object System.Windows.Thickness(1)
                $padBadge.CornerRadius = New-Object System.Windows.CornerRadius(3)
                $padBadge.Padding = New-Object System.Windows.Thickness(4, 0.5, 4, 0.5)
                $padBadge.Margin = New-Object System.Windows.Thickness(0, 0, 6, 0)
                $padTxt = New-Object System.Windows.Controls.TextBlock
                $padTxt.Text = $item.Pad
                $padTxt.FontFamily = $fontMono
                $padTxt.FontSize = 9.5
                $padTxt.Foreground = '#FF8AC5'
                $padBadge.Child = $padTxt
                $subRow.Children.Add($padBadge) | Out-Null

                $iniKeyTxt = New-Object System.Windows.Controls.TextBlock
                $iniKeyTxt.Text = $item.Key
                $iniKeyTxt.FontFamily = $fontMono
                $iniKeyTxt.FontSize = 9.5
                $iniKeyTxt.Foreground = '#7E72A3'
                $iniKeyTxt.VerticalAlignment = 'Center'
                $subRow.Children.Add($iniKeyTxt) | Out-Null

                $lblStack.Children.Add($subRow) | Out-Null
                [System.Windows.Controls.Grid]::SetColumn($lblStack, 0)
                $rowGrid.Children.Add($lblStack) | Out-Null

                $btnKey = New-Object System.Windows.Controls.Button
                $btnKey.Style = $keycapStyle
                $btnKey.Tag = $item.Key
                $btnKey.Content = $item.Modern
                $btnKey.ToolTip = "Clique para capturar nova tecla ou botão do mouse ($($item.Key))"
                $btnKey.Add_Click({
                    param($sender, $e)
                    Start-ControlsKeyCapture ([string]$sender.Tag)
                })
                [System.Windows.Controls.Grid]::SetColumn($btnKey, 1)
                $rowGrid.Children.Add($btnKey) | Out-Null
                $script:CtrlKeyButtons[$item.Key] = $btnKey

                $btnClr = New-Object System.Windows.Controls.Button
                $btnClr.Style = $clearStyle
                $btnClr.Tag = $item.Key
                $btnClr.Content = '×'
                $btnClr.Margin = New-Object System.Windows.Thickness(4, 0, 0, 0)
                $btnClr.ToolTip = 'Desvincular (none)'
                $btnClr.Add_Click({
                    param($sender, $e)
                    Stop-ControlsKeyCapture
                    Apply-ControlsBindingValue ([string]$sender.Tag) 'none'
                })
                [System.Windows.Controls.Grid]::SetColumn($btnClr, 2)
                $rowGrid.Children.Add($btnClr) | Out-Null

                $rowBox.Child = $rowGrid
                $grid.Children.Add($rowBox) | Out-Null
            }

            $cardStack.Children.Add($grid) | Out-Null
            $card.Child = $cardStack
            $hostPanel.Children.Add($card) | Out-Null
        }
    }
}

function Load-ControlsIniToUI {
    $script:ControlsLoading = $true
    Stop-ControlsKeyCapture

    $raw = Read-ControlsIniText $ControlsIniFile
    $map = Parse-ControlsIni $raw

    $parseBool = {
        param([string]$k, [bool]$def)
        if (-not $map.ContainsKey($k)) { return $def }
        $v = $map[$k].Trim().ToLowerInvariant()
        if ($v -in @('1','true','on','yes'))  { return $true }
        if ($v -in @('0','false','off','no')) { return $false }
        return $def
    }
    $parseNum = {
        param([string]$k, [double]$def, [double]$min, [double]$max)
        if (-not $map.ContainsKey($k)) { return $def }
        [double]$n = 0
        if ([double]::TryParse($map[$k].Trim(), [System.Globalization.NumberStyles]::Float, $script:InvCulture, [ref]$n)) {
            if ($n -lt $min) { $n = $min }
            if ($n -gt $max) { $n = $max }
            return $n
        }
        return $def
    }

    # Mouse, Camera e Extras
    $sensKey = if ($map.ContainsKey('sensitivity')) { 'sensitivity' } elseif ($map.ContainsKey('mouse_sensitivity')) { 'mouse_sensitivity' } else { 'sensitivity' }
    $sensVal = & $parseNum $sensKey 1.0 0.10 4.00
    $adsVal  = & $parseNum 'ads_sensitivity' 1.0 0.10 2.00
    $walkVal = & $parseNum 'walk_scale' 0.40 0.10 0.95
    $dragVal = & $parseNum 'stick_drag_range' 400 50 2000

    $SldCtrlSens.Value = $sensVal
    $TxtCtrlSensVal.Text = $sensVal.ToString('0.00', $script:InvCulture) + 'x'
    $SldCtrlAdsSens.Value = $adsVal
    $TxtCtrlAdsSensVal.Text = $adsVal.ToString('0.00', $script:InvCulture) + 'x'
    $SldCtrlWalkScale.Value = $walkVal
    $TxtCtrlWalkScaleVal.Text = $walkVal.ToString('0.00', $script:InvCulture)
    $SldCtrlDragRange.Value = $dragVal
    $TxtCtrlDragRangeVal.Text = ([int][Math]::Round($dragVal)).ToString($script:InvCulture)

    $acTag = '1'
    if ($map.ContainsKey('vehicle_auto_center')) {
        $acRaw = $map['vehicle_auto_center'].Trim().ToLowerInvariant()
        if ($acRaw -in @('auto','delay','pc')) { $acTag = 'auto' }
        elseif ($acRaw -in @('0','off','false','no')) { $acTag = '0' }
        else { $acTag = '1' }
    }
    Select-ComboByTag $CmbCtrlAutoCenter $acTag

    $ChkCtrlEnabled.IsChecked     = & $parseBool 'enabled' $true
    $ChkCtrlInvertY.IsChecked     = & $parseBool 'invert_y' $false
    $ChkCtrlWheelInvert.IsChecked = & $parseBool 'wheel_invert' $false
    $ChkCtrlKbDriving.IsChecked   = & $parseBool 'keyboard_driving' $false
    $ChkCtrlLmbMelee.IsChecked    = & $parseBool 'lmb_melee' $false
    $ChkCtrlFlightMouse.IsChecked = & $parseBool 'flight_mouse' $false

    # Perfil (modern / classic / custom)
    $prof = ''
    if ($map.ContainsKey('profile')) {
        $pRaw = $map['profile'].Trim().ToLowerInvariant()
        if ($pRaw -in @('modern','default')) { $prof = 'modern' }
        elseif ($pRaw -eq 'classic') { $prof = 'classic' }
        elseif ($pRaw -eq 'custom')  { $prof = 'custom' }
    }
    if (-not $prof) {
        $hasAnyBind = $false
        foreach ($d in $script:ControlsKeyDefs) {
            if ($map.ContainsKey($d.Key)) { $hasAnyBind = $true; break }
            foreach ($a in $d.Aliases) { if ($map.ContainsKey($a)) { $hasAnyBind = $true; break } }
            if ($hasAnyBind) { break }
        }
        $prof = if ($hasAnyBind) { 'custom' } else { 'modern' }
    }
    $script:ControlsProfile = $prof
    $RbCtrlProfModern.IsChecked  = ($prof -eq 'modern')
    $RbCtrlProfClassic.IsChecked = ($prof -eq 'classic')
    $RbCtrlProfCustom.IsChecked  = ($prof -eq 'custom')

    # Carrega keybinds com fallback para o perfil ativo
    foreach ($d in $script:ControlsKeyDefs) {
        $foundVal = $null
        if ($map.ContainsKey($d.Key)) {
            $foundVal = $map[$d.Key]
        } else {
            foreach ($a in $d.Aliases) {
                if ($map.ContainsKey($a)) { $foundVal = $map[$a]; break }
            }
        }
        if ($null -ne $foundVal) {
            $script:CtrlBindings[$d.Key] = $foundVal
        } else {
            $script:CtrlBindings[$d.Key] = if ($prof -eq 'classic') { $d.Classic } else { $d.Modern }
        }
        Update-KeycapVisual $d.Key
    }

    $script:ControlsLoading = $false
    Set-ControlsDirty $false
}

function Save-ControlsIni {
    Stop-ControlsKeyCapture
    $raw = Read-ControlsIniText $ControlsIniFile
    $existing = Parse-ControlsIni $raw
    $text = $raw

    $text = Upsert-ControlsIniKey $text 'profile' @() $script:ControlsProfile

    $sensStr = ([double]$SldCtrlSens.Value).ToString('0.00', $script:InvCulture)
    $adsStr  = ([double]$SldCtrlAdsSens.Value).ToString('0.00', $script:InvCulture)
    $walkStr = ([double]$SldCtrlWalkScale.Value).ToString('0.00', $script:InvCulture)
    $dragStr = ([int][Math]::Round([double]$SldCtrlDragRange.Value)).ToString($script:InvCulture)
    $acTag   = [string]$CmbCtrlAutoCenter.SelectedItem.Tag

    $text = Upsert-ControlsIniKey $text 'sensitivity' @('mouse_sensitivity') $sensStr
    $text = Upsert-ControlsIniKey $text 'vehicle_auto_center' @() $acTag
    $text = Upsert-ControlsIniKey $text 'invert_y' @() $(if ($ChkCtrlInvertY.IsChecked) { '1' } else { '0' })
    $text = Upsert-ControlsIniKey $text 'wheel_invert' @() $(if ($ChkCtrlWheelInvert.IsChecked) { '1' } else { '0' })
    $text = Upsert-ControlsIniKey $text 'keyboard_driving' @() $(if ($ChkCtrlKbDriving.IsChecked) { '1' } else { '0' })

    if (-not $ChkCtrlEnabled.IsChecked -or $existing.ContainsKey('enabled')) {
        $text = Upsert-ControlsIniKey $text 'enabled' @() $(if ($ChkCtrlEnabled.IsChecked) { '1' } else { '0' })
    }
    if ($ChkCtrlLmbMelee.IsChecked -or $existing.ContainsKey('lmb_melee')) {
        $text = Upsert-ControlsIniKey $text 'lmb_melee' @() $(if ($ChkCtrlLmbMelee.IsChecked) { '1' } else { '0' })
    }
    if ($ChkCtrlFlightMouse.IsChecked -or $existing.ContainsKey('flight_mouse')) {
        $text = Upsert-ControlsIniKey $text 'flight_mouse' @() $(if ($ChkCtrlFlightMouse.IsChecked) { '1' } else { '0' })
    }
    if ([Math]::Abs([double]$SldCtrlAdsSens.Value - 1.0) -gt 0.001 -or $existing.ContainsKey('ads_sensitivity')) {
        $text = Upsert-ControlsIniKey $text 'ads_sensitivity' @() $adsStr
    }
    if ([Math]::Abs([double]$SldCtrlWalkScale.Value - 0.40) -gt 0.001 -or $existing.ContainsKey('walk_scale')) {
        $text = Upsert-ControlsIniKey $text 'walk_scale' @() $walkStr
    }
    if ([int][Math]::Round([double]$SldCtrlDragRange.Value) -ne 400 -or $existing.ContainsKey('stick_drag_range')) {
        $text = Upsert-ControlsIniKey $text 'stick_drag_range' @() $dragStr
    }

    # Keybinds conforme o perfil
    $allBindNames = New-Object System.Collections.Generic.List[string]
    foreach ($d in $script:ControlsKeyDefs) {
        $allBindNames.Add($d.Key)
        foreach ($a in $d.Aliases) { $allBindNames.Add($a) }
    }

    if ($script:ControlsProfile -eq 'modern') {
        $text = Remove-ControlsIniKeys $text ($allBindNames.ToArray())
    } elseif ($script:ControlsProfile -eq 'classic') {
        $text = Remove-ControlsIniKeys $text ($allBindNames.ToArray())
        foreach ($d in $script:ControlsKeyDefs) {
            $text = Upsert-ControlsIniKey $text $d.Key $d.Aliases $d.Classic
        }
    } else {
        foreach ($d in $script:ControlsKeyDefs) {
            $curVal = [string]$script:CtrlBindings[$d.Key]
            $hadKey = $existing.ContainsKey($d.Key)
            if (-not $hadKey) {
                foreach ($a in $d.Aliases) { if ($existing.ContainsKey($a)) { $hadKey = $true; break } }
            }
            if (($curVal -ine $d.Modern) -or $hadKey) {
                $text = Upsert-ControlsIniKey $text $d.Key $d.Aliases $curVal
            }
        }
    }

    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $parent = Split-Path $ControlsIniFile -Parent
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    [System.IO.File]::WriteAllText($ControlsIniFile, $text, $utf8NoBom)
    Set-ControlsDirty $false
    return $true
}

# Preenche UI inicial
$buildTag = if ($gpu.IsNvidia) { "$LAUNCHER_VERSION · DLSS $($gpu.AutoPreset)" } else { $LAUNCHER_VERSION }
$shortGpu = ($gpu.Name -replace 'NVIDIA GeForce\s*', '' -replace 'AMD Radeon\s*', '').Trim()
if (-not $shortGpu) { $shortGpu = $gpu.Name }
$ramTxt = if ($ram.TotalGB -gt 0) { " · $($ram.TotalGB) GB RAM" } else { '' }
$TxtGpuSummary.Text    = "$($gpu.Name) ($($gpu.VramGB) GB VRAM) · $($cpu.Cores)C/$($cpu.Threads)T$ramTxt  ·  $buildTag"
$TxtSideGpu.Text       = $shortGpu
$TxtSideVramBuild.Text = "$($gpu.VramGB) GB VRAM · $($cpu.Cores)C/$($cpu.Threads)T"
$RbWizAuto.Tag         = $autoProfile.SummaryShort
$TxtDlssAutoNote.Text  = $gpu.AutoReason
$TxtGameDir.Text = $cfg.GameDir
$TxtCacheDir.Text = if ($cfg.CacheDir) { $cfg.CacheDir } else { $DefaultCache }
$TxtWindowTitle.Text = $cfg.WindowTitle
$TxtWindowIcon.Text = $cfg.WindowIcon
$ChkHideTerminal.IsChecked = [bool]$cfg.HideTerminal
$ChkDiscordPresence.IsChecked = [bool]$cfg.DiscordPresence
if ($DISCORD_APP_ID -notmatch '^\d{15,22}$') {
    $ChkDiscordPresence.IsEnabled = $false
    $ChkDiscordPresence.IsChecked = $false
    $TxtDiscordNote.Text = 'Opcional: crie um aplicativo com o nome que quiser em discord.com/developers/applications e escreva o ID dele no arquivo discord-id.txt, na pasta do launcher. Seu status mostra há quanto tempo você está jogando, a região do mapa e o veículo.'
}
Select-ComboByTag $CmbDlssPreset $cfg.DlssPreset
Select-ComboByTag $CmbConsoleModel $cfg.ConsoleModel
Select-ComboByTag $CmbRenderer $cfg.Renderer
$TxtWizSupportUrl.Text = $SUPPORT_URL -replace '^https?://', ''
Select-ComboByTag $CmbFrameGen $cfg.FrameGen
Select-ComboByTag $CmbFrameRate $cfg.FrameRate
$ChkResidentPipelines.IsChecked = [bool]$cfg.ResidentPipelines
$ChkPipelineWait.IsChecked = [bool]$cfg.PipelineWaitBudget
$ChkReflexSleep.IsChecked = [bool]$cfg.SkipReflexSleep
$ChkNvapiCvv.IsChecked    = [bool]$cfg.NvapiCvv
Select-ComboByTag $CmbCtrlInputMode $cfg.ControlsMode
Select-ComboByTag $CmbCtrlPrompts $cfg.PromptsStyle
if ($cfg.ControlsBackend -eq 'pc') {
    $RbCtrlBackendPc.IsChecked = $true
    $RbWizCtrlPc.IsChecked = $true
} else {
    $RbCtrlBackendCaipi.IsChecked = $true
    $RbWizCtrlCaipi.IsChecked = $true
}

Build-ControlsKeybindLists
Load-ControlsIniToUI

Update-GameStatusUI
Update-NvHeapUI
Update-CacheStatusUI
Update-WindowBranding
Update-MusicButton
Update-Ps5ProPresetUI
# Quem ja passou pelo assistente (ou ja tem o jogo e as pipelines no cache) abre direto
# na ultima etapa; as outras continuam a um clique na barra de etapas.
if ($script:IsSimpleMode -and (Test-GameDir $cfg.GameDir) -and ($cfg.SetupDone -or (Test-NativeReadyFile $cfg) -or
        (Test-Path -LiteralPath (Join-Path (Resolve-EffectiveCacheDir $cfg) 'pipelines\created-pipelines.bin')))) {
    $script:WizStep = 6
}
Update-NativeUI
Apply-UiMode

# ------------------------------------------------------------------------------
# Eventos (todo erro aparece na tela com botao de copiar o log)
# ------------------------------------------------------------------------------
# ------------------------------------------------------------------------------
# Eventos de Janela e Navegacao
# ------------------------------------------------------------------------------
$BtnMusic.Add_Click({ Invoke-Guarded 'musica' { Switch-LauncherMusic } })
$BtnWinMin.Add_Click({ $window.WindowState = 'Minimized' })
$BtnWinMax.Add_Click({
    if ($window.WindowState -eq 'Maximized') {
        $window.WindowState = 'Normal'
    } else {
        $window.WindowState = 'Maximized'
    }
})
$BtnWinClose.Add_Click({ $window.Close() })

$window.Add_StateChanged({
    if ($window.WindowState -eq 'Maximized') {
        $RootContainer.Margin = New-Object System.Windows.Thickness(7)
        $PathWinMaxIcon.Data = [System.Windows.Media.Geometry]::Parse('M 3.5,1.5 L 10.5,1.5 L 10.5,8.5 M 1.5,3.5 L 8.5,3.5 L 8.5,10.5 L 1.5,10.5 Z')
    } else {
        $RootContainer.Margin = New-Object System.Windows.Thickness(0)
        $PathWinMaxIcon.Data = [System.Windows.Media.Geometry]::Parse('M 1.5,1.5 L 10.5,1.5 L 10.5,10.5 L 1.5,10.5 Z')
    }
})

$NavTab0.Add_Checked({ Stop-ControlsKeyCapture; $PanelAdvancedMode.SelectedIndex = 0 })
$NavTab1.Add_Checked({ Stop-ControlsKeyCapture; $PanelAdvancedMode.SelectedIndex = 1 })
$NavTab2.Add_Checked({ Stop-ControlsKeyCapture; $PanelAdvancedMode.SelectedIndex = 2 })
$NavTab3.Add_Checked({ Stop-ControlsKeyCapture; $PanelAdvancedMode.SelectedIndex = 3 })

# Sub-abas e eventos da aba Controles (controls.ini)
$RbCtrlSubGeneral.Add_Checked({
    Stop-ControlsKeyCapture
    $PanelCtrlGeneral.Visibility = 'Visible'
    $PanelCtrlOnFoot.Visibility  = 'Collapsed'
    $PanelCtrlVehicle.Visibility = 'Collapsed'
})
$RbCtrlSubOnFoot.Add_Checked({
    Stop-ControlsKeyCapture
    $PanelCtrlGeneral.Visibility = 'Collapsed'
    $PanelCtrlOnFoot.Visibility  = 'Visible'
    $PanelCtrlVehicle.Visibility = 'Collapsed'
})
$RbCtrlSubVehicle.Add_Checked({
    Stop-ControlsKeyCapture
    $PanelCtrlGeneral.Visibility = 'Collapsed'
    $PanelCtrlOnFoot.Visibility  = 'Collapsed'
    $PanelCtrlVehicle.Visibility = 'Visible'
})

$RbCtrlProfModern.Add_Checked({ if (-not $script:ControlsLoading) { Apply-ControlsProfile 'modern' } })
$RbCtrlProfClassic.Add_Checked({ if (-not $script:ControlsLoading) { Apply-ControlsProfile 'classic' } })
$RbCtrlProfCustom.Add_Checked({ if (-not $script:ControlsLoading) { Apply-ControlsProfile 'custom' } })

$SldCtrlSens.Add_ValueChanged({
    $TxtCtrlSensVal.Text = ([double]$SldCtrlSens.Value).ToString('0.00', $script:InvCulture) + 'x'
    if (-not $script:ControlsLoading) { Set-ControlsDirty $true }
})
$SldCtrlAdsSens.Add_ValueChanged({
    $TxtCtrlAdsSensVal.Text = ([double]$SldCtrlAdsSens.Value).ToString('0.00', $script:InvCulture) + 'x'
    if (-not $script:ControlsLoading) { Set-ControlsDirty $true }
})
$SldCtrlWalkScale.Add_ValueChanged({
    $TxtCtrlWalkScaleVal.Text = ([double]$SldCtrlWalkScale.Value).ToString('0.00', $script:InvCulture)
    if (-not $script:ControlsLoading) { Set-ControlsDirty $true }
})
$SldCtrlDragRange.Add_ValueChanged({
    $TxtCtrlDragRangeVal.Text = ([int][Math]::Round([double]$SldCtrlDragRange.Value)).ToString($script:InvCulture)
    if (-not $script:ControlsLoading) { Set-ControlsDirty $true }
})
$CmbCtrlInputMode.Add_SelectionChanged({ if (-not $script:ControlsLoading) { Set-ControlsDirty $true } })
$CmbCtrlPrompts.Add_SelectionChanged({ if (-not $script:ControlsLoading) { Set-ControlsDirty $true } })
$CmbCtrlAutoCenter.Add_SelectionChanged({ if (-not $script:ControlsLoading) { Set-ControlsDirty $true } })
foreach ($ctrlChk in @($ChkCtrlEnabled, $ChkCtrlInvertY, $ChkCtrlWheelInvert, $ChkCtrlKbDriving, $ChkCtrlLmbMelee, $ChkCtrlFlightMouse)) {
    $ctrlChk.Add_Click({ if (-not $script:ControlsLoading) { Set-ControlsDirty $true } })
}

$BtnCtrlSave.Add_Click({
    Pull-UiToConfig
    Save-Config $cfg
    Save-ControlsIni | Out-Null
    Set-FooterStatus "Controles salvos em Caipi\controls.ini e launcher-config.json!" 'ok'
})

$BtnCtrlReset.Add_Click({
    $ans = [System.Windows.MessageBox]::Show("Restaurar todas as teclas, modo de entrada, ícones e opções de mouse para o padrão?", "Restaurar Controles", "YesNo", "Question")
    if ($ans -ne 'Yes') { return }
    $script:ControlsLoading = $true
    Select-ComboByTag $CmbCtrlInputMode 'auto'
    Select-ComboByTag $CmbCtrlPrompts 'auto'
    $SldCtrlSens.Value = 1.0
    $SldCtrlAdsSens.Value = 1.0
    $SldCtrlWalkScale.Value = 0.40
    $SldCtrlDragRange.Value = 400
    Select-ComboByTag $CmbCtrlAutoCenter 'auto'
    $ChkCtrlEnabled.IsChecked     = $true
    $ChkCtrlInvertY.IsChecked     = $false
    $ChkCtrlWheelInvert.IsChecked = $false
    $ChkCtrlKbDriving.IsChecked   = $false
    $ChkCtrlLmbMelee.IsChecked    = $false
    $ChkCtrlFlightMouse.IsChecked = $false
    $RbCtrlProfModern.IsChecked   = $true
    $script:ControlsLoading = $false
    Apply-ControlsProfile 'modern'
    Pull-UiToConfig
    Save-Config $cfg
    Save-ControlsIni | Out-Null
    Set-FooterStatus "Controles restaurados para o padrão e salvos!" 'ok'
})

$BtnCtrlOpenIni.Add_Click({
    if (-not (Test-Path $ControlsIniFile)) {
        Save-ControlsIni | Out-Null
    }
    try {
        Start-Process notepad.exe -ArgumentList "`"$ControlsIniFile`""
        Set-FooterStatus "Abrindo Caipi\controls.ini no Bloco de Notas." 'info'
    } catch {
        [System.Windows.MessageBox]::Show("Não foi possível abrir:`n$ControlsIniFile`n$_", "Abrir INI", "OK", "Warning") | Out-Null
    }
})

# Captura ao vivo de Teclado e Mouse para rebind de teclas
$window.Add_PreviewKeyDown({
    param($sender, $e)
    if (-not $script:CapturingCtrlKey) { return }
    $k = if ($e.Key -eq [System.Windows.Input.Key]::System) { $e.SystemKey } else { $e.Key }
    if ($k -eq [System.Windows.Input.Key]::Escape) {
        Stop-ControlsKeyCapture
        Set-FooterStatus "Captura de tecla cancelada." 'ok'
        $e.Handled = $true
        return
    }
    $caipiKey = Convert-WpfKeyToCaipiName $e
    if ($caipiKey) {
        Apply-ControlsBindingValue $script:CapturingCtrlKey $caipiKey
        $e.Handled = $true
    }
})

$window.Add_PreviewMouseDown({
    param($sender, $e)
    if (-not $script:CapturingCtrlKey) { return }
    if (([DateTime]::UtcNow - $script:CaptureStartedAt).TotalMilliseconds -lt 140) { return }
    $mbName = switch ($e.ChangedButton.ToString()) {
        'Middle'   { 'Mouse3' }
        'XButton1' { 'Mouse4' }
        'XButton2' { 'Mouse5' }
        'Right'    { 'Mouse2' }
        'Left'     {
            $activeBtn = $script:CtrlKeyButtons[$script:CapturingCtrlKey]
            if ($activeBtn -and $activeBtn.IsMouseOver) { 'Mouse1' } else { $null }
        }
        default    { $null }
    }
    if ($mbName) {
        Apply-ControlsBindingValue $script:CapturingCtrlKey $mbName
        $e.Handled = $true
    } else {
        Stop-ControlsKeyCapture
        Set-FooterStatus "Captura de tecla cancelada." 'ok'
    }
})

# Permite clicar em etapas ja concluidas no stepper da sidebar para voltar rapidamente
for ($s = 0; $s -lt $WizNavRows.Count; $s++) {
    $targetStep = $s + 1
    $WizNavRows[$s].Tag = $targetStep
    $WizNavRows[$s].Add_MouseLeftButtonUp({
        param($sender, $e)
        $clickedStep = [int]$sender.Tag
        if ($script:IsSimpleMode -and -not $script:Busy -and $clickedStep -lt $script:WizStep) {
            Show-WizardStep $clickedStep
        }
    })
}

# Clique no badge NVIDIA Heap aplica rapidamente se pendente
$BadgeNvHeap.Add_MouseLeftButtonUp({
    Invoke-Guarded 'NVIDIA heap' {
        if ($gpu.IsNvidia -and -not $cfg.NvProfileApplied) {
            Invoke-ApplyNvProfileAuto $cfg $gpu | Out-Null
            Update-NvHeapUI
        }
    }
})

# Digitacao direta nos campos de texto
$TxtGameDir.Add_TextChanged({
    if ($script:SyncingText) { return }
    Update-GameStatusUI
})
$TxtWindowTitle.Add_TextChanged({
    Update-WindowBranding
})

$window.Add_ContentRendered({
    Start-LauncherMusic
    Invoke-Guarded 'inicio' {
        if ($script:IsSimpleMode -and $script:WizStep -eq 1 -and -not $script:GameSearchStarted) { Start-GameSearch }
    }
})

$window.Add_Closing({
    param($sender, $e)
    if ($script:NativeRunning) {
        $ans = [System.Windows.MessageBox]::Show("As pipelines ainda estao sendo preparadas.`n`nSe fechar agora a preparacao para; o que ja foi feito fica guardado e ela continua dali na proxima vez. Fechar mesmo assim?", "Preparacao em andamento", "YesNo", "Question")
        if ($ans -ne 'Yes') { $e.Cancel = $true } else { Stop-NativePrep }
        return
    }
    if ($script:Watchers.Count -gt 0 -and ($script:PgoRunning -or $script:PrewarmRunning)) {
        $ans = [System.Windows.MessageBox]::Show("Ainda ha uma tarefa em andamento (pre-aquecimento ou build PGO).`n`nSe fechar agora ela sera interrompida/abandonada. Fechar mesmo assim?", "Tarefa em andamento", "YesNo", "Warning")
        if ($ans -ne 'Yes') { $e.Cancel = $true }
    }
})

$BtnToggleMode.Add_Click({
    Invoke-Guarded 'trocar modo' {
        $script:IsSimpleMode = -not $script:IsSimpleMode
        Pull-UiToConfig
        Save-Config $cfg
        Apply-UiMode
    }
})

$BtnWizBrowseGame.Add_Click({ Invoke-Guarded 'procurar pasta do jogo' { Do-BrowseGame } })
$BtnBrowseGame.Add_Click({
    Invoke-Guarded 'procurar pasta do jogo' {
        $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
        $dlg.Description = "Selecione a pasta do jogo (onde fica game_scarlett_master.exe)"
        if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
            $dir = Resolve-GameDirFromPick $dlg.SelectedPath
            $TxtGameDir.Text = if ($dir) { $dir } else { $dlg.SelectedPath }
            Update-GameStatusUI
            Pull-UiToConfig
            Save-Config $cfg
        }
    }
})

$BtnWizPickOldVersion.Add_Click({ Invoke-Guarded 'selecionar versao anterior' { Do-PickOldVersion } })
$BtnBrowseCache.Add_Click({ Invoke-Guarded 'pasta de cache' { Do-BrowseCache } })
$BtnImportCache.Add_Click({ Invoke-Guarded 'importar cache' { Do-ImportCache } })
$BtnBrowseDs.Add_Click({ Invoke-Guarded 'pasta das texturas' { Do-ChangeDStorageDir } })
$BtnWizDsDir.Add_Click({ Invoke-Guarded 'pasta das texturas' { Do-ChangeDStorageDir } })

$BtnWizNative.Add_Click({ Invoke-Guarded 'pipelines' { Switch-NativePrep } })
$BtnAdvNative.Add_Click({ Invoke-Guarded 'pipelines' { Switch-NativePrep } })
$CmbRenderer.Add_SelectionChanged({
    Invoke-Guarded 'renderizador' {
        $picked = [string]$CmbRenderer.SelectedItem.Tag
        if (-not $picked -or $picked -eq $cfg.Renderer) { return }
        $cfg.Renderer = $picked
        # Escolher o nativo de novo tambem esquece a recusa guardada: ele e tentado outra vez.
        if ($picked -eq 'auto') { $cfg.NativeRefused = '' }
        Save-Config $cfg
        Update-AutoProfile
        Update-NativeUI
    }
})
$CmbConsoleModel.Add_SelectionChanged({
    Invoke-Guarded 'modo de jogo' {
        # (O Modo Batata usa o modo traduzido.)
        $was = Test-UseNative $cfg $gpu
        $cfg.ConsoleModel = [string]$CmbConsoleModel.SelectedItem.Tag
        if ((Test-UseNative $cfg $gpu) -ne $was) { Update-NativeUI }
    }
})
$openSupport = { Invoke-Guarded 'pagina de apoio' { Start-Process $SUPPORT_URL } }
$BtnWizSupport.Add_Click($openSupport)
$TxtWizSupportUrl.Add_MouseLeftButtonUp($openSupport)
$BtnWizPrewarmRetry.Add_Click({ Invoke-Guarded 'pre-aquecimento' { Start-WizPrewarm } })
$BtnPrewarmBCPack.Add_Click({
    Invoke-Guarded 'pre-aquecimento' {
        if ($script:PrewarmRunning -or $script:DsMoving) { return }
        Start-WizPrewarm
    }
})

$BtnApplyNvHeap.Add_Click({
    Invoke-Guarded 'NVIDIA Shader Heap' {
        Invoke-ApplyNvProfileAuto $cfg $gpu | Out-Null
        Update-NvHeapUI
    }
})

$BtnWizRunPgo.Add_Click({ Invoke-Guarded 'build PGO' { Start-PgoFlow } })
$BtnRunPgo.Add_Click({ Invoke-Guarded 'build PGO' { Start-PgoFlow } })
$BtnRestoreBak.Add_Click({ Invoke-Guarded 'restaurar executavel' { Do-RestoreBackup } })

$BtnWizCreateShortcut.Add_Click({
    Invoke-Guarded 'criar atalho' {
        Pull-UiToConfig
        Save-Config $cfg
        $lnk = New-DesktopShortcut $cfg
        $TxtWizShortcutStatus.Text = "[OK] Atalho criado na Area de Trabalho!"
        $TxtStatusFooter.Text = "Atalho criado: $lnk"
    }
})
$BtnAdvCreateShortcut.Add_Click({
    Invoke-Guarded 'criar atalho' {
        Pull-UiToConfig
        Save-Config $cfg
        $lnk = New-DesktopShortcut $cfg
        $TxtStatusFooter.Text = "Atalho criado na Area de Trabalho: $lnk"
        [System.Windows.MessageBox]::Show("Atalho criado com sucesso na Area de Trabalho!`n$lnk`n`nEle abre o jogo direto sem abrir o launcher nem o terminal.", "Atalho Criado", "OK", "Information") | Out-Null
    }
})

$BtnWizPlayNow.Add_Click({ Invoke-Guarded 'jogar' { Do-PlayNow } })
$BtnPlay.Add_Click({ Invoke-Guarded 'jogar' { Do-PlayNow } })

$RbWizSeriesS.Add_Checked({
    Invoke-Guarded 'modo do console' {
        Select-ComboByTag $CmbConsoleModel 'series-s'
        Pull-UiToConfig
        Save-Config $cfg
        Update-WizFinalSummary
    }
})
$RbWizSeriesX.Add_Checked({
    Invoke-Guarded 'modo do console' {
        Select-ComboByTag $CmbConsoleModel 'series-x'
        Pull-UiToConfig
        Save-Config $cfg
        Update-WizFinalSummary
    }
})
$RbWizAuto.Add_Checked({
    Invoke-Guarded 'modo automatico' {
        Select-ComboByTag $CmbConsoleModel 'auto'
        Pull-UiToConfig
        Save-Config $cfg
        Update-WizFinalSummary
    }
})
$BtnPs5ProPreset.Add_Click({
    Invoke-Guarded 'aplicar preset PS5 Pro' {
        Apply-Ps5ProPresetDirect $cfg $gpu
        Select-ComboByTag $CmbConsoleModel 'ps5-pro'
        $cfg.ConsoleModel = 'ps5-pro'
        Save-Config $cfg
        Update-Ps5ProPresetUI
        $TxtStatusFooter.Text = 'Preset PS5 Pro aplicado (backup salvo; clique em ↺ Restaurar para desfazer).'
    }
})
$BtnPs5ProRestore.Add_Click({
    Invoke-Guarded 'restaurar settings anterior ao PS5 Pro' {
        if (Restore-Ps5ProPresetDirect $cfg) {
            if ($cfg.ConsoleModel -eq 'ps5-pro') {
                Select-ComboByTag $CmbConsoleModel 'series-x'
                $cfg.ConsoleModel = 'series-x'
            }
            if ($cfg.PresetApplied -eq 'ps5-pro') {
                $cfg.PresetApplied = ''
                $cfg.PresetBackup = ''
            }
            Save-Config $cfg
            Update-Ps5ProPresetUI
            $TxtStatusFooter.Text = 'settings.ini anterior ao PS5 Pro restaurado.'
        }
    }
})

$RbWizPs5Pro.Add_Checked({
    Invoke-Guarded 'preset PS5 Pro' {
        Select-ComboByTag $CmbConsoleModel 'ps5-pro'
        Pull-UiToConfig
        Save-Config $cfg
        Update-WizFinalSummary
    }
})

$RbWizPotato.Add_Checked({
    Invoke-Guarded 'modo batata' {
        Select-ComboByTag $CmbConsoleModel 'potato'
        Pull-UiToConfig
        Save-Config $cfg
        Update-WizFinalSummary
    }
})

$RbWizCtrlCaipi.Add_Checked({
    Invoke-Guarded 'controles padrao' {
        if (-not $RbCtrlBackendCaipi.IsChecked) { $RbCtrlBackendCaipi.IsChecked = $true }
        $cfg.ControlsBackend = 'caipi'
        Save-Config $cfg
        Update-WizFinalSummary
    }
})
$RbWizCtrlPc.Add_Checked({
    Invoke-Guarded 'controles pc' {
        if (-not $RbCtrlBackendPc.IsChecked) { $RbCtrlBackendPc.IsChecked = $true }
        $cfg.ControlsBackend = 'pc'
        Save-Config $cfg
        Update-WizFinalSummary
    }
})
$RbCtrlBackendCaipi.Add_Checked({
    Invoke-Guarded 'controles padrao' {
        if (-not $RbWizCtrlCaipi.IsChecked) { $RbWizCtrlCaipi.IsChecked = $true }
        $cfg.ControlsBackend = 'caipi'
        Save-Config $cfg
        Update-WizFinalSummary
    }
})
$RbCtrlBackendPc.Add_Checked({
    Invoke-Guarded 'controles pc' {
        if (-not $RbWizCtrlPc.IsChecked) { $RbWizCtrlPc.IsChecked = $true }
        $cfg.ControlsBackend = 'pc'
        Save-Config $cfg
        Update-WizFinalSummary
    }
})
$BtnCtrlOpenBindings.Add_Click({
    Invoke-Guarded 'abrir bindings.ini' {
        if (-not (Test-Path -LiteralPath $BindingsIniFile)) {
            [System.Windows.MessageBox]::Show("O arquivo Caipi\bin\bindings.ini ainda não existe. Ele é criado automaticamente na primeira vez que você abre o jogo no modo Estilo PC.", "bindings.ini", "OK", "Information") | Out-Null
            return
        }
        Start-Process notepad.exe -ArgumentList "`"$BindingsIniFile`""
    }
})

$BtnWizBack.Add_Click({
    Invoke-Guarded 'voltar' {
        if ($script:WizStep -gt 1) {
            Show-WizardStep ($script:WizStep - 1)
        }
    }
})

$BtnWizNext.Add_Click({
    Invoke-Guarded 'avancar' {
        if ($script:WizStep -eq 1) {
            if (-not (Test-GameDir $TxtGameDir.Text.Trim())) {
                [System.Windows.MessageBox]::Show("Selecione uma pasta valida contendo 'game_scarlett_master.exe' para avancar.", "Pasta do Jogo", "OK", "Warning") | Out-Null
                return
            }
            Pull-UiToConfig
            Save-Config $cfg
        }
        if ($script:WizStep -lt 6) {
            Show-WizardStep ($script:WizStep + 1)
        }
    }
})

$BtnBrowseIcon.Add_Click({
    Invoke-Guarded 'escolher icone' {
        $dlg = New-Object Microsoft.Win32.OpenFileDialog
        $dlg.Filter = "Icones e Imagens (*.png;*.ico)|*.png;*.ico|PNG (*.png)|*.png|ICO (*.ico)|*.ico"
        $dlg.Title = "Selecione o icone (.png ou .ico) do jogo"
        if ($dlg.ShowDialog() -eq $true) {
            $TxtWindowIcon.Text = $dlg.FileName
            Update-WindowBranding
        }
    }
})

$BtnSaveOnly.Add_Click({
    Invoke-Guarded 'salvar' {
        Pull-UiToConfig
        Save-Config $cfg
        Ensure-DirectPlayCmd | Out-Null
        Update-WindowBranding
        Update-CacheStatusUI
        if ($script:ControlsDirty) { Save-ControlsIni | Out-Null }
        Set-FooterStatus "Configurações salvas em launcher-config.json e Jogar-Direto.cmd atualizado." 'ok'
    }
})

# ==============================================================================
# AUTO-ATUALIZADOR (GitHub Releases - funciona no zip pessoal e no publico)
# ==============================================================================
function ConvertTo-ComparableVersion([string]$Tag) {
    $clean = ("$Tag" -replace '^[vV]', '').Trim()
    if ($clean -notmatch '^\d+(\.\d+){0,3}$') { return $null }
    $parts = $clean.Split('.')
    while ($parts.Count -lt 3) { $parts += '0' }
    try { return [version]($parts[0..([Math]::Min($parts.Count - 1, 3))] -join '.') } catch { return $null }
}

function Invoke-CaipiAutoUpdate($ReleaseInfo) {
    if (-not $ReleaseInfo -or -not $ReleaseInfo.ZipUrl) { return }
    if (Get-Process -Name 'caipi' -ErrorAction SilentlyContinue) {
        [System.Windows.MessageBox]::Show(
            "Feche o jogo antes de instalar a atualização $($ReleaseInfo.Tag).",
            "Atualização do Caipirinha", "OK", "Warning"
        ) | Out-Null
        return
    }

    $tagSafe = ($ReleaseInfo.Tag -replace '[^A-Za-z0-9\._-]', '')
    $workDir = Join-Path $env:TEMP ("Caipirinha-update-" + $tagSafe + "-" + [guid]::NewGuid().ToString('N').Substring(0, 6))
    $zipPath = Join-Path $workDir $ReleaseInfo.ZipName
    $extDir  = Join-Path $workDir 'extracted'
    New-Item -ItemType Directory -Force -Path $workDir | Out-Null

    # Janela simples de progresso durante o download e extracao
    $progXaml = @"
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        Title="Atualizando Caipirinha ($($ReleaseInfo.Tag))"
        Width="440" Height="150" WindowStartupLocation="CenterOwner"
        ResizeMode="NoResize" WindowStyle="ToolWindow"
        Background="#171422" Foreground="#F3EEFF">
  <StackPanel Margin="18">
    <TextBlock Name="LblStep" Text="Baixando $($ReleaseInfo.ZipName)..." FontSize="13" FontWeight="SemiBold" Margin="0,0,0,10"/>
    <ProgressBar Name="Bar" Height="16" Minimum="0" Maximum="100" Value="0" Foreground="#8B5CF6" Background="#2A243D"/>
    <TextBlock Name="LblInfo" Text="Conectando ao GitHub..." FontSize="11.5" Foreground="#B5A9D6" Margin="0,8,0,0"/>
  </StackPanel>
</Window>
"@
    $progWin = [Windows.Markup.XamlReader]::Parse($progXaml)
    $progWin.Owner = $window
    $lblStep = $progWin.FindName('LblStep')
    $bar     = $progWin.FindName('Bar')
    $lblInfo = $progWin.FindName('LblInfo')

    # Estado compartilhado via .Tag da janela/timer (sem .GetNewClosure(), evitando bugs de escopo no PowerShell 5.1)
    $updOutcome = [hashtable]::Synchronized(@{
        Ready     = $false
        Cancelled = $false
        Error     = $null
        Dl        = $null
        ZipUrl    = $ReleaseInfo.ZipUrl
        ShaUrl    = $ReleaseInfo.ShaUrl
        ZipName   = $ReleaseInfo.ZipName
        ZipPath   = $zipPath
        ExtDir    = $extDir
        LblStep   = $lblStep
        LblInfo   = $lblInfo
        Bar       = $bar
    })
    $progWin.Tag = $updOutcome

    $progWin.Add_Closing({
        param($sender, $e)
        $out = $sender.Tag
        if (-not $out) { return }
        $ctx = $out.Dl
        if ($ctx -and -not $ctx.State.Done) {
            $out.Cancelled = $true
            try { $ctx.Timer.Stop() } catch {}
            try { $ctx.Ps.Stop() } catch {}
            try { $ctx.Ps.Dispose(); $ctx.Rs.Close(); $ctx.Rs.Dispose() } catch {}
            $out.Dl = $null
        }
    })

    $progWin.Add_ContentRendered({
        param($sender, $e)
        $out = $sender.Tag
        $rs = [runspacefactory]::CreateRunspace()
        $rs.Open()
        $ps = [powershell]::Create()
        $ps.Runspace = $rs
        [void]$ps.AddScript({
            param($ZipUrl, $ShaUrl, $ZipPath, $ExtDir, $State)
            $inStream = $null; $outStream = $null; $resp = $null
            try {
                [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
                $req = [Net.HttpWebRequest]::Create($ZipUrl)
                $req.UserAgent = 'Caipirinha-Launcher-Updater'
                $req.AllowAutoRedirect = $true
                $req.Timeout = 30000
                $req.ReadWriteTimeout = 60000
                $resp = $req.GetResponse()
                $total = $resp.ContentLength
                $inStream = $resp.GetResponseStream()
                $outStream = [IO.File]::Create($ZipPath)
                $buf = New-Object byte[] 65536
                $readTotal = [int64]0
                while (($n = $inStream.Read($buf, 0, $buf.Length)) -gt 0) {
                    $outStream.Write($buf, 0, $n)
                    $readTotal += $n
                    if ($total -gt 0) {
                        $State.Percent = [int]([Math]::Min(100, [Math]::Floor(($readTotal * 100.0) / $total)))
                        $State.Info = ("{0:N1} MB / {1:N1} MB" -f ($readTotal / 1MB), ($total / 1MB))
                    } else {
                        $State.Info = ("{0:N1} MB baixados..." -f ($readTotal / 1MB))
                    }
                }
                $outStream.Close(); $outStream = $null
                $inStream.Close(); $inStream = $null
                $resp.Close(); $resp = $null

                if ($ShaUrl) {
                    $State.Step = 'Verificando integridade (SHA-256)...'
                    $State.Info = 'Conferindo assinatura do arquivo baixado...'
                    $wc = New-Object Net.WebClient
                    $wc.Headers.Add('User-Agent', 'Caipirinha-Launcher-Updater')
                    $shaText = $wc.DownloadString($ShaUrl).Trim()
                    $expected = ($shaText -split '\s+')[0].Trim().ToUpperInvariant()
                    $actual = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToUpperInvariant()
                    if ($expected -and ($actual -ne $expected)) {
                        throw "SHA-256 diferente do esperado ($actual != $expected)."
                    }
                }

                $State.Step = 'Extraindo arquivos da atualização...'
                $State.Info = 'Preparando instalação (saves e configurações serão mantidos)...'
                $State.Indeterminate = $true
                New-Item -ItemType Directory -Force -Path $ExtDir | Out-Null
                $seven = @("$env:ProgramFiles\7-Zip\7z.exe", "${env:ProgramFiles(x86)}\7-Zip\7z.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
                if ($seven) {
                    & $seven x -y "-o$ExtDir" $ZipPath | Out-Null
                    if ($LASTEXITCODE -ne 0) { throw "7-Zip retornou codigo $LASTEXITCODE ao extrair." }
                } else {
                    Add-Type -AssemblyName System.IO.Compression.FileSystem
                    [IO.Compression.ZipFile]::ExtractToDirectory($ZipPath, $ExtDir)
                }
                $State.Done = $true
            } catch {
                $msg = $_.Exception.Message
                if ($_.Exception.InnerException -and $_.Exception.InnerException.Message -and ($msg -notlike "*$($_.Exception.InnerException.Message)*")) {
                    $msg = "$msg ($($_.Exception.InnerException.Message))"
                }
                if (-not $msg) { $msg = "$_" }
                $State.Error = $msg
                $State.Done = $true
            } finally {
                if ($outStream) { try { $outStream.Close() } catch {} }
                if ($inStream)  { try { $inStream.Close() } catch {} }
                if ($resp)      { try { $resp.Close() } catch {} }
            }
        }).AddArgument($out.ZipUrl).AddArgument($out.ShaUrl).AddArgument($out.ZipPath).AddArgument($out.ExtDir)

        $state = [hashtable]::Synchronized(@{
            Step = "Baixando $($out.ZipName)..."
            Info = 'Iniciando download...'
            Percent = 0
            Indeterminate = $false
            Done = $false
            Error = $null
        })
        [void]$ps.AddArgument($state)
        $async = $ps.BeginInvoke()

        $timer = New-Object System.Windows.Threading.DispatcherTimer
        $timer.Interval = [TimeSpan]::FromMilliseconds(150)
        $ctx = @{
            Timer = $timer; Ps = $ps; Rs = $rs; Async = $async; State = $state
            ProgWin = $sender; Outcome = $out
            LblStep = $out.LblStep; LblInfo = $out.LblInfo; Bar = $out.Bar
        }
        $out.Dl = $ctx
        $timer.Tag = $ctx
        $timer.Add_Tick({
            param($tsender, $te)
            $ctx = $tsender.Tag
            if (-not $ctx) { return }
            $st = $ctx.State
            $ctx.LblStep.Text = $st.Step
            $ctx.LblInfo.Text = $st.Info
            $ctx.Bar.IsIndeterminate = [bool]$st.Indeterminate
            if (-not $st.Indeterminate) { $ctx.Bar.Value = [double]$st.Percent }
            if ($st.Done) {
                $ctx.Timer.Stop()
                try { $ctx.Ps.EndInvoke($ctx.Async) } catch {}
                try { $ctx.Ps.Dispose(); $ctx.Rs.Close(); $ctx.Rs.Dispose() } catch {}
                $ctx.Outcome.Error = $st.Error
                $ctx.Outcome.Ready = (-not $st.Error)
                $ctx.Outcome.Dl = $null
                $tsender.Tag = $null
                $ctx.ProgWin.Close()
            }
        })
        $timer.Start()
    })

    $progWin.ShowDialog() | Out-Null

    if ($updOutcome.Cancelled) {
        Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
        return
    }
    if (-not $updOutcome.Ready) {
        Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
        $errDetail = if ($updOutcome.Error) { $updOutcome.Error } else { 'O processo foi interrompido antes de concluir o download.' }
        [System.Windows.MessageBox]::Show(
            "Não foi possível concluir a atualização:`n$errDetail",
            "Atualização do Caipirinha", "OK", "Error"
        ) | Out-Null
        return
    }

    # Localiza o conteudo extraido (layout do montar-zip: raiz tem Launcher.exe + pasta Caipirinha\)
    $srcAppDir = Join-Path $extDir 'Caipirinha'
    $srcTopDir = $extDir
    if (-not (Test-Path -LiteralPath (Join-Path $srcAppDir 'launcher.ps1'))) {
        $found = Get-ChildItem -LiteralPath $extDir -Filter 'launcher.ps1' -Recurse -Depth 2 -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $found) {
            Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
            [System.Windows.MessageBox]::Show("Estrutura do pacote de atualização não reconhecida.", "Atualização do Caipirinha", "OK", "Error") | Out-Null
            return
        }
        $srcAppDir = $found.DirectoryName
        $srcTopDir = Split-Path $srcAppDir -Parent
    }

    $parentDir = Split-Path $LauncherRoot -Parent
    $relaunchExe = Get-LauncherExe
    $topTargetDir = if ($relaunchExe) { Split-Path $relaunchExe -Parent } elseif ($parentDir -and (Test-Path -LiteralPath (Join-Path $parentDir 'Launcher.exe'))) { $parentDir } else { $LauncherRoot }
    if (-not $relaunchExe) { $relaunchExe = Join-Path $topTargetDir 'Launcher.exe' }

    # Script auxiliar aplica a copia assim que este launcher encerrar, preservando saves, configs, cache e discord-id.txt
    $applyScript = Join-Path $workDir 'apply-update.ps1'
    $applyCode = @'
param([int]$WaitPid, [string]$SrcApp, [string]$DstApp, [string]$SrcTop, [string]$DstTop, [string]$Relaunch, [string]$WorkDir)
$ErrorActionPreference = 'SilentlyContinue'
for ($i = 0; $i -lt 60; $i++) {
    if (-not (Get-Process -Id $WaitPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 250
}
Start-Sleep -Milliseconds 300
& robocopy.exe $SrcApp $DstApp /E /R:4 /W:1 /NFL /NDL /NJH /NJS /NP /XF launcher-config.json discord-id.txt controls.ini /XD data cache logs mods pgo-data | Out-Null
foreach ($topFile in @('Launcher.exe', 'LEIA-ME.txt')) {
    $sf = Join-Path $SrcTop $topFile
    if (Test-Path -LiteralPath $sf) {
        $df = Join-Path $DstTop $topFile
        for ($try = 0; $try -lt 8; $try++) {
            try {
                Copy-Item -LiteralPath $sf -Destination $df -Force -ErrorAction Stop
                break
            } catch {
                Start-Sleep -Milliseconds 300
            }
        }
    }
}
if (Test-Path -LiteralPath $Relaunch) {
    Start-Process -FilePath $Relaunch -WorkingDirectory (Split-Path $Relaunch -Parent)
} else {
    $psScript = Join-Path $DstApp 'launcher.ps1'
    Start-Process -FilePath 'powershell.exe' -ArgumentList "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -STA -File `"$psScript`"" -WorkingDirectory $DstApp
}
Start-Sleep -Seconds 2
Remove-Item -LiteralPath $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
'@
    [IO.File]::WriteAllText($applyScript, $applyCode, [Text.UTF8Encoding]::new($true))

    $argLine = "-NoProfile -ExecutionPolicy Bypass -File `"$applyScript`" -WaitPid $PID -SrcApp `"$srcAppDir`" -DstApp `"$LauncherRoot`" -SrcTop `"$srcTopDir`" -DstTop `"$topTargetDir`" -Relaunch `"$relaunchExe`" -WorkDir `"$workDir`""
    Start-Process -FilePath 'powershell.exe' -WindowStyle Hidden -ArgumentList $argLine | Out-Null

    $window.Close()
}

function Start-BackgroundUpdateCheck {
    if ($DirectPlay -or -not $GITHUB_REPO) { return }
    $localVer = ConvertTo-ComparableVersion $LAUNCHER_VERSION
    if (-not $localVer) { return }

    $rs = [runspacefactory]::CreateRunspace()
    $rs.Open()
    $ps = [powershell]::Create()
    $ps.Runspace = $rs
    $result = [hashtable]::Synchronized(@{ Done = $false; Release = $null })

    [void]$ps.AddScript({
        param($Repo, $LocalTag, $Out)
        try {
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            $req = [Net.HttpWebRequest]::Create("https://api.github.com/repos/$Repo/releases/latest")
            $req.UserAgent = "Caipirinha-Launcher/$LocalTag"
            $req.Accept = 'application/vnd.github+json'
            $req.Timeout = 5000
            $req.ReadWriteTimeout = 5000
            $resp = $req.GetResponse()
            $sr = New-Object IO.StreamReader($resp.GetResponseStream(), [Text.Encoding]::UTF8)
            $json = $sr.ReadToEnd()
            $sr.Close(); $resp.Close()
            $rel = $json | ConvertFrom-Json
            if ($rel -and $rel.tag_name) {
                $zip = $rel.assets | Where-Object { $_.name -match '^Caipirinha-v[\d\.]+\.zip$' } | Select-Object -First 1
                if (-not $zip) {
                    $zip = $rel.assets | Where-Object { $_.name -match '\.zip$' -and $_.name -notmatch 'pessoal' } | Select-Object -First 1
                }
                if ($zip) {
                    $sha = $rel.assets | Where-Object { $_.name -eq ($zip.name + '.sha256') } | Select-Object -First 1
                    $Out.Release = @{
                        Tag     = [string]$rel.tag_name
                        Name    = [string]$rel.name
                        Body    = [string]$rel.body
                        ZipName = [string]$zip.name
                        ZipUrl  = [string]$zip.browser_download_url
                        ShaUrl  = if ($sha) { [string]$sha.browser_download_url } else { '' }
                    }
                }
            }
        } catch {
            # Offline ou limite de API: ignora silenciosamente
        } finally {
            $Out.Done = $true
        }
    }).AddArgument($GITHUB_REPO).AddArgument($LAUNCHER_VERSION).AddArgument($result)

    $async = $ps.BeginInvoke()
    $updTimer = New-Object System.Windows.Threading.DispatcherTimer
    $updTimer.Interval = [TimeSpan]::FromMilliseconds(400)
    $script:UpdCheck = @{
        Timer = $updTimer; Ps = $ps; Rs = $rs; Async = $async; Result = $result; LocalVer = $localVer
    }
    $updTimer.Add_Tick({
        $ctx = $script:UpdCheck
        if (-not $ctx -or -not $ctx.Result.Done) { return }
        $ctx.Timer.Stop()
        try { $ctx.Ps.EndInvoke($ctx.Async) } catch {}
        try { $ctx.Ps.Dispose(); $ctx.Rs.Close(); $ctx.Rs.Dispose() } catch {}
        $rel = $ctx.Result.Release
        $lv = $ctx.LocalVer
        $script:UpdCheck = $null
        if (-not $rel) { return }
        $remoteVer = ConvertTo-ComparableVersion $rel.Tag
        if (-not $remoteVer -or $remoteVer -le $lv) { return }

        Set-FooterStatus "Nova versão disponível: $($rel.Tag) (atual: $LAUNCHER_VERSION)." 'info'
        $notes = if ($rel.Body) {
            $trimmed = $rel.Body.Trim()
            if ($trimmed.Length -gt 500) { $trimmed.Substring(0, 500) + '...' } else { $trimmed }
        } else { '' }
        $msg = "Uma nova versão do Caipirinha está disponível: $($rel.Tag) (você está na $LAUNCHER_VERSION).`n`n" +
               "Seus saves, configurações, controles, cache de pipelines e Discord serão preservados.`n"
        if ($notes) { $msg += "`nNovidades:`n$notes`n" }
        $msg += "`nDeseja baixar e atualizar agora?"
        $ans = [System.Windows.MessageBox]::Show($window, $msg, "Atualização disponível $([char]0x2014) Caipirinha $($rel.Tag)", "YesNo", "Information")
        if ($ans -eq [System.Windows.MessageBoxResult]::Yes) {
            Invoke-CaipiAutoUpdate $rel
        }
    })
    $updTimer.Start()
}

$window.Add_SourceInitialized({ Set-WindowTaskbarIdentity $window })
$window.Add_ContentRendered({ Start-BackgroundUpdateCheck })
$window.ShowDialog() | Out-Null
