<#
.SYNOPSIS
    Portable PGO + AVX2 + Fat LTO builder & dependency installer for Caipirinha.
    Zero hardcoded personal paths - everything is relative to $PSScriptRoot.

    Feito para rodar SEM terminal (o launcher chama oculto). Nunca espera Enter:
    tudo vai para o log e o codigo de saida diz se deu certo (0) ou nao (1).

    Modos:
      CheckDeps    -> grava JSON com o que esta instalado (-OutFile)
      InstallVs    -> (Admin) Visual Studio C++ Build Tools + Windows SDK (dxc)
      InstallRust  -> (usuario normal) rustup + toolchain do rust-toolchain.toml + llvm-tools
      Gen          -> compila a build instrumentada (perfilacao) e instala no lugar do caipi.exe
      Use          -> mescla os .profraw e compila a build final PGO + AVX2 + Fat LTO
      Native       -> build AVX2 + Fat LTO sem PGO

    -Cpu: 'native' (padrao) compila para a CPU deste PC. Para um pacote que vai para outros PCs,
    'x86-64-v3' serve em qualquer CPU com AVX2; nesse caso os caminhos deste PC tambem ficam de
    fora do executavel.
      Restore      -> volta o caipi.exe original (antes do PGO)
#>
param(
    [ValidateSet('CheckDeps', 'InstallVs', 'InstallRust', 'InstallDeps', 'Gen', 'Use', 'Native', 'Restore')]
    [string]$Mode = 'CheckDeps',
    [ValidateSet('Nvidia', 'Amd')]
    [string]$Variant = 'Nvidia',
    [ValidatePattern('^[a-z0-9-]+$')]
    [string]$Cpu = 'native',
    [string]$LogFile = '',
    [string]$OutFile = ''
)

$ErrorActionPreference = 'Stop'
$ProgressPreference    = 'SilentlyContinue'
$LauncherRoot = $PSScriptRoot
$SrcDir       = if ($Variant -eq 'Amd') { Join-Path $LauncherRoot 'src-amd' } else { Join-Path $LauncherRoot 'src' }
$BinDir       = Join-Path $LauncherRoot 'Caipi\bin'
$LogsDir      = Join-Path $LauncherRoot 'Caipi\logs'
$DeployExe    = if ($Variant -eq 'Amd') { Join-Path $BinDir 'caipi-amd.exe' } else { Join-Path $BinDir 'caipi.exe' }
$BackupExe    = "$DeployExe.pre-pgo.bak"
$PgoDataDir   = Join-Path $BinDir 'pgo-data'
# Dados de perfil por variante (NVIDIA/AMD): um perfil nunca mistura o codigo das duas.
$VariantData  = Join-Path $PgoDataDir $Variant
$ProfData     = Join-Path $VariantData 'caipi.profdata'
$FingerFile   = Join-Path $VariantData 'source.sha256'
$ReportFile   = Join-Path $VariantData 'use-report.json'
$InstrFlag    = Join-Path $PgoDataDir ("instrumented-{0}.flag" -f $Variant)

New-Item -ItemType Directory -Force -Path $LogsDir | Out-Null

if (-not $LogFile) {
    $LogFile = if ($Mode -in @('InstallVs', 'InstallRust', 'InstallDeps', 'CheckDeps')) { Join-Path $LogsDir 'pgo-deps.log' } else { Join-Path $LogsDir 'pgo-build.log' }
}
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-Log([string]$Message) {
    try { [System.IO.File]::AppendAllText($LogFile, $Message + "`r`n", $Utf8NoBom) } catch {}
    Write-Host $Message
}

function Add-CargoToPath {
    $bins = @()
    if ($env:CARGO_HOME) { $bins += (Join-Path $env:CARGO_HOME 'bin') }
    $bins += (Join-Path $env:USERPROFILE '.cargo\bin')
    foreach ($b in $bins) {
        if ((Test-Path $b) -and ($env:PATH -notlike "*$b*")) {
            $env:PATH = "$b;$env:PATH"
        }
    }
}
Add-CargoToPath
# Logs limpos (sem cores/barras de progresso) e nunca baixar toolchain "escondido" durante a checagem
$env:CARGO_TERM_COLOR = 'never'
$env:CARGO_TERM_PROGRESS_WHEN = 'never'

function Get-ToolchainChannel {
    $tc = Join-Path $SrcDir 'rust-toolchain.toml'
    if (Test-Path $tc) {
        $m = Select-String -Path $tc -Pattern '^\s*channel\s*=\s*"([^"]+)"' | Select-Object -First 1
        if ($m) { return $m.Matches[0].Groups[1].Value }
    }
    return 'stable'
}

function Find-VcVars64 {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        try {
            $insts = & $vswhere -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
            foreach ($inst in @($insts)) {
                if (-not $inst) { continue }
                $vc = Join-Path $inst.Trim() 'VC\Auxiliary\Build\vcvars64.bat'
                if (Test-Path $vc) { return $vc }
            }
        } catch {}
    }
    foreach ($ver in @('18', '2022', '2019')) {
        foreach ($root in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
            foreach ($ed in @('BuildTools', 'Community', 'Professional', 'Enterprise')) {
                $c = Join-Path $root "Microsoft Visual Studio\$ver\$ed\VC\Auxiliary\Build\vcvars64.bat"
                if (Test-Path $c) { return $c }
            }
        }
    }
    return $null
}

function Find-VsInstallPath {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (-not (Test-Path $vswhere)) { return $null }
    try {
        $p = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null | Select-Object -First 1
        if ($p) { return $p.Trim() }
    } catch {}
    return $null
}

function Find-Dxc {
    if ($env:DXC -and (Test-Path $env:DXC)) { return $env:DXC }
    # Mesmo caminho que o build.rs do caipi usa
    $kits = 'C:\Program Files (x86)\Windows Kits\10\bin'
    if (Test-Path $kits) {
        $found = Get-ChildItem $kits -Directory -ErrorAction SilentlyContinue |
            Sort-Object Name -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\dxc.exe' } |
            Where-Object { Test-Path $_ } |
            Select-Object -First 1
        if ($found) { return $found }
    }
    $onPath = Get-Command dxc.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    return $null
}

function Test-ToolchainInstalled([string]$Channel) {
    if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) { return $false }
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $list = & rustup toolchain list 2>$null
        return [bool]($list | Where-Object { $_ -match ('^' + [regex]::Escape($Channel) + '(-|\s|$)') })
    } catch { return $false } finally { $ErrorActionPreference = $prev }
}

function Find-LlvmProfdata {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $pushed = $false
    $oldAuto = $env:RUSTUP_AUTO_INSTALL
    $env:RUSTUP_AUTO_INSTALL = '0'
    if (Test-Path (Join-Path $SrcDir 'Cargo.toml')) {
        Push-Location $SrcDir
        $pushed = $true
    }
    try {
        $sysroot = (& rustc --print sysroot 2>$null | Select-Object -First 1)
        if ($sysroot) {
            $found = Get-ChildItem -Path (Join-Path $sysroot.Trim() 'lib\rustlib') -Filter 'llvm-profdata.exe' -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($found) { return $found.FullName }
        }
    } catch {
    } finally {
        if ($pushed) { Pop-Location }
        $env:RUSTUP_AUTO_INSTALL = $oldAuto
        $ErrorActionPreference = $prev
    }
    return $null
}

function Import-MsvcEnv {
    $vc = Find-VcVars64
    if (-not $vc) {
        throw "Visual Studio C++ Build Tools (vcvars64.bat) nao encontrado. As dependencias precisam ser instaladas primeiro."
    }
    Write-Log "MSVC: $vc"
    $lines = cmd /c "call `"$vc`" >nul 2>nul && set"
    foreach ($l in $lines) {
        if ($l -match '^([^=]+)=(.*)$') {
            [Environment]::SetEnvironmentVariable($matches[1], $matches[2], 'Process')
        }
    }
    Add-CargoToPath
}

# Impressao digital do que o compilador ve: codigo-fonte, shaders, Cargo.lock,
# versao do Rust e os flags da build. Igual na coleta (Gen) e na build final
# (Use) = o perfil casa com 100% das funcoes.
function Get-SourceFingerprint([string]$Flags) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $add = {
        param([byte[]]$b)
        [void]$sha.TransformBlock($b, 0, $b.Length, $null, 0)
    }
    $enc = [System.Text.Encoding]::UTF8
    $files = New-Object System.Collections.Generic.List[string]
    foreach ($dir in 'crates', 'apps', 'shaders', '.cargo') {
        $full = Join-Path $SrcDir $dir
        if (Test-Path $full) {
            Get-ChildItem -Path $full -Recurse -File -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -notmatch '\\target[^\\]*\\' } |
                ForEach-Object { $files.Add($_.FullName) }
        }
    }
    foreach ($f in 'Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml') {
        $full = Join-Path $SrcDir $f
        if (Test-Path $full) { $files.Add($full) }
    }
    $sorted = $files | Sort-Object
    foreach ($f in $sorted) {
        & $add ($enc.GetBytes($f.Substring($SrcDir.Length).ToLowerInvariant() + "`n"))
        & $add ([System.IO.File]::ReadAllBytes($f))
    }
    $rustc = ''
    try { $rustc = (& rustc -Vv 2>$null) -join "`n" } catch {}
    & $add ($enc.GetBytes("rustc:$rustc`nflags:$Flags`n"))
    [void]$sha.TransformFinalBlock([byte[]]@(), 0, 0)
    return (($sha.Hash | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Get-BuildFlags {
    $flags = @('-C', "target-cpu=$Cpu")
    if ($Cpu -ne 'native') {
        $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
        $flags += @("--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$SrcDir=src", '-Clink-arg=/PDBALTPATH:caipi.pdb')
    }
    return $flags
}

function Set-EncodedRustFlags([string[]]$Flags) {
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    $sep = [string][char]0x1f
    $env:CARGO_ENCODED_RUSTFLAGS = ($Flags -join $sep)
}

function Invoke-Logged([string]$Exe, [string[]]$Arguments) {
    Write-Log ("> {0} {1}" -f $Exe, ($Arguments -join ' '))
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Exe @Arguments 2>&1 | ForEach-Object { Write-Log ([string]$_) }
        return $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Save-Download([string]$Url, [string]$Dest) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    Write-Log "Baixando $Url ..."
    $wc = New-Object System.Net.WebClient
    $wc.Headers.Add('User-Agent', 'Caipirinha')
    $wc.DownloadFile($Url, $Dest)
    if (-not (Test-Path $Dest) -or (Get-Item $Dest).Length -lt 10240) {
        throw "Download falhou: $Url"
    }
}

function Wait-GameClosed {
    # O jogo grava o .profraw ao fechar; espera ate 90s para o processo sair de verdade
    $full = [System.IO.Path]::GetFullPath($DeployExe)
    for ($i = 0; $i -lt 90; $i++) {
        $running = Get-Process -ErrorAction SilentlyContinue | Where-Object {
            try { $_.Path -and ([System.IO.Path]::GetFullPath($_.Path) -ieq $full) } catch { $false }
        }
        if (-not $running) { return }
        if ($i -eq 0) { Write-Log "Aguardando o jogo terminar de fechar..." }
        Start-Sleep -Seconds 1
    }
    throw "O jogo ($([System.IO.Path]::GetFileName($DeployExe))) ainda esta aberto apos 90s. Feche o jogo (ou finalize pelo Gerenciador de Tarefas) e tente novamente."
}

function Copy-WithRetry([string]$From, [string]$To) {
    for ($i = 0; $i -lt 10; $i++) {
        try {
            Copy-Item $From $To -Force
            return
        } catch {
            if ($i -eq 9) { throw "Nao foi possivel copiar para $To (arquivo em uso?): $($_.Exception.Message)" }
            Start-Sleep -Seconds 2
        }
    }
}

function Test-FreeSpaceGB([string]$Path, [double]$NeedGB, [string]$What) {
    try {
        $root = [System.IO.Path]::GetPathRoot([System.IO.Path]::GetFullPath($Path))
        $di = New-Object System.IO.DriveInfo($root)
        $free = [math]::Round($di.AvailableFreeSpace / 1GB, 1)
        Write-Log "Espaco livre em ${root}: $free GB (necessario ~$NeedGB GB para $What)"
        if ($free -lt $NeedGB) {
            throw "Espaco insuficiente em ${root}: $free GB livres, sao necessarios ~$NeedGB GB para $What."
        }
    } catch [System.ArgumentException] {}
}

# ------------------------------------------------------------------------------
# CheckDeps
# ------------------------------------------------------------------------------
if ($Mode -eq 'CheckDeps') {
    $channel  = Get-ToolchainChannel
    $hasRustup = [bool](Get-Command rustup -ErrorAction SilentlyContinue)
    $hasCargo = [bool](Get-Command cargo -ErrorAction SilentlyContinue)
    $hasTc    = Test-ToolchainInstalled $channel
    $hasProf  = if ($hasTc) { [bool](Find-LlvmProfdata) } else { $false }
    $hasMsvc  = [bool](Find-VcVars64)
    $hasDxc   = [bool](Find-Dxc)
    $hasSrc   = Test-Path (Join-Path $SrcDir 'Cargo.toml')
    $json = [PSCustomObject]@{
        Rustup       = $hasRustup
        Cargo        = $hasCargo
        Toolchain    = $hasTc
        Channel      = $channel
        LlvmProfdata = $hasProf
        MsvcBuild    = $hasMsvc
        WindowsSdk   = $hasDxc
        SourceTree   = $hasSrc
        NeedVs       = (-not ($hasMsvc -and $hasDxc))
        NeedRust     = (-not ($hasRustup -and $hasCargo -and $hasTc -and $hasProf))
        Ready        = ($hasCargo -and $hasTc -and $hasProf -and $hasMsvc -and $hasDxc -and $hasSrc)
    } | ConvertTo-Json -Compress
    if ($OutFile) { [System.IO.File]::WriteAllText($OutFile, $json, $Utf8NoBom) } else { $json }
    exit 0
}

# ------------------------------------------------------------------------------
# InstallVs (precisa de Admin) - Build Tools C++ + Windows SDK (dxc)
# ------------------------------------------------------------------------------
if ($Mode -in @('InstallVs', 'InstallDeps')) {
    Write-Log "=== Instalacao: Visual Studio C++ Build Tools + Windows SDK - $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') ==="
    try {
        $okCodes = @(0, 3010)
        $vsArgs = @('--quiet', '--wait', '--norestart', '--nocache',
                    '--add', 'Microsoft.VisualStudio.Workload.VCTools',
                    '--add', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
                    '--add', 'Microsoft.VisualStudio.Component.Windows11SDK.22621',
                    '--includeRecommended')
        if (-not (Find-VcVars64)) {
            $boot = Join-Path $env:TEMP 'vs_BuildTools_caipi.exe'
            $installed = $false
            try {
                Save-Download 'https://aka.ms/vs/17/release/vs_BuildTools.exe' $boot
                Write-Log "Instalando Build Tools (pode levar 10-30 min, sem janelas)..."
                $p = Start-Process -FilePath $boot -ArgumentList $vsArgs -PassThru -Wait -WindowStyle Hidden
                Write-Log "vs_BuildTools saiu com codigo $($p.ExitCode)"
                $installed = ($okCodes -contains $p.ExitCode) -and [bool](Find-VcVars64)
            } catch {
                Write-Log "Instalacao direta falhou: $($_.Exception.Message)"
            }
            if (-not $installed -and (Get-Command winget -ErrorAction SilentlyContinue)) {
                Write-Log "Tentando via winget..."
                $override = ($vsArgs -join ' ')
                $code = Invoke-Logged 'winget' @('install', '-e', '--id', 'Microsoft.VisualStudio.2022.BuildTools', '--silent', '--accept-package-agreements', '--accept-source-agreements', '--override', $override)
                Write-Log "winget saiu com codigo $code"
            }
            if (-not (Find-VcVars64)) {
                throw "Nao foi possivel instalar o Visual Studio C++ Build Tools. Verifique a internet e o espaco livre no disco C: (~6 GB)."
            }
        } else {
            Write-Log "MSVC ja instalado: $(Find-VcVars64)"
        }

        if (-not (Find-Dxc)) {
            $inst = Find-VsInstallPath
            $setup = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\setup.exe"
            if ($inst -and (Test-Path $setup)) {
                Write-Log "Windows SDK (dxc.exe) ausente: adicionando ao Visual Studio em $inst ..."
                $modArgs = @('modify', '--installPath', "`"$inst`"") + $vsArgs
                $p = Start-Process -FilePath $setup -ArgumentList $modArgs -PassThru -Wait -WindowStyle Hidden
                Write-Log "setup.exe modify saiu com codigo $($p.ExitCode)"
            }
            if (-not (Find-Dxc)) {
                throw "Windows SDK (dxc.exe) nao encontrado apos a instalacao. Instale o 'Windows 11 SDK' pelo Visual Studio Installer."
            }
        }
        Write-Log "OK: MSVC e Windows SDK prontos."
        if ($Mode -eq 'InstallVs') { exit 0 }
    } catch {
        Write-Log "[ERRO] $($_.Exception.Message)"
        exit 1
    }
}

# ------------------------------------------------------------------------------
# InstallRust (usuario normal, sem Admin) - rustup + toolchain fixa + llvm-tools
# ------------------------------------------------------------------------------
if ($Mode -in @('InstallRust', 'InstallDeps')) {
    Write-Log "=== Instalacao: Rust - $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') ==="
    try {
        $channel = Get-ToolchainChannel
        if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
            $init = Join-Path $env:TEMP 'rustup-init-caipi.exe'
            Save-Download 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe' $init
            $code = Invoke-Logged $init @('-y', '--default-toolchain', 'none', '--profile', 'minimal', '--default-host', 'x86_64-pc-windows-msvc')
            if ($code -ne 0) { throw "rustup-init falhou com codigo $code" }
            Add-CargoToPath
            if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
                throw "rustup instalado mas nao encontrado no PATH ($env:USERPROFILE\.cargo\bin)."
            }
        } else {
            Write-Log "rustup ja instalado."
        }
        $code = Invoke-Logged 'rustup' @('toolchain', 'install', $channel, '--profile', 'minimal', '--component', 'llvm-tools-preview', '--no-self-update')
        if ($code -ne 0) { throw "rustup toolchain install $channel falhou com codigo $code" }
        $code = Invoke-Logged 'rustup' @('component', 'add', 'llvm-tools-preview', '--toolchain', $channel)
        if ($code -ne 0) { throw "rustup component add llvm-tools-preview falhou com codigo $code" }
        if (-not (Find-LlvmProfdata)) { throw "llvm-profdata.exe nao encontrado na toolchain $channel." }
        Write-Log "OK: Rust $channel + llvm-tools prontos."
        exit 0
    } catch {
        Write-Log "[ERRO] $($_.Exception.Message)"
        exit 1
    }
}

# ------------------------------------------------------------------------------
# Restore - volta o executavel original
# ------------------------------------------------------------------------------
if ($Mode -eq 'Restore') {
    try {
        if (Test-Path $BackupExe) {
            Wait-GameClosed
            Copy-WithRetry $BackupExe $DeployExe
            Write-Log "Executavel original restaurado: $DeployExe"
        }
        Remove-Item $InstrFlag -Force -ErrorAction SilentlyContinue
        exit 0
    } catch {
        Write-Log "[ERRO] $($_.Exception.Message)"
        exit 1
    }
}

# ------------------------------------------------------------------------------
# Gen / Use / Native
# ------------------------------------------------------------------------------
New-Item -ItemType Directory -Force -Path $PgoDataDir | Out-Null
[System.IO.File]::WriteAllText($LogFile, "=== PGO Builder ($Mode / $Variant) - $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') ===`r`n", $Utf8NoBom)

try {
    if (-not (Test-Path (Join-Path $SrcDir 'Cargo.toml'))) {
        throw "Pasta de codigo-fonte nao encontrada em: $SrcDir"
    }
    Wait-GameClosed
    Test-FreeSpaceGB $SrcDir 6 'compilar'
    Import-MsvcEnv
    $dxc = Find-Dxc
    if ($dxc) { $env:DXC = $dxc; Write-Log "dxc: $dxc" }
    Set-Location $SrcDir
    $started = Get-Date
    # A versao que o programa escreve no log e a do launcher.
    $version = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $LauncherRoot 'launcher.ps1')), '\$LAUNCHER_VERSION\s*=\s*"(v[\d\.]+)"').Groups[1].Value
    if ($version) { $env:CAIPI_BUILD = "nv-$version" }

    if ($Mode -eq 'Gen') {
        New-Item -ItemType Directory -Force -Path $VariantData | Out-Null
        foreach ($old in @($VariantData, $PgoDataDir)) {
            Get-ChildItem -Path $old -Filter '*.profraw' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
        }
        Remove-Item $ReportFile -Force -ErrorAction SilentlyContinue

        # Codigo congelado a partir daqui: a build final confere esta impressao digital.
        $finger = Get-SourceFingerprint "target-cpu=$Cpu"
        [System.IO.File]::WriteAllText($FingerFile, $finger, $Utf8NoBom)
        Write-Log "Impressao digital do codigo (coleta): $finger"

        Set-EncodedRustFlags ((Get-BuildFlags) + "-Cprofile-generate=$VariantData")
        Write-Log "Compilando build de perfilacao (PGO-Gen, AVX2 + instrumentacao)..."
        $cargoExit = Invoke-Logged 'cargo' @('build', '--release', '-p', 'caipi', '--features', 'caipi-hle/pgo-gen', '--target-dir', (Join-Path $SrcDir 'target-pgo-gen'))
        if ($cargoExit -ne 0) { throw "cargo build (PGO-Gen) falhou com codigo $cargoExit." }

        $built = Join-Path $SrcDir 'target-pgo-gen\release\caipi.exe'
        if (-not (Test-Path $built)) { throw "Executavel compilado nao encontrado: $built" }
        # So atualiza o backup se o exe atual for uma build normal (nao instrumentada)
        if ((Test-Path $DeployExe) -and -not (Test-Path $InstrFlag)) {
            Copy-WithRetry $DeployExe $BackupExe
            Write-Log "Backup do executavel original: $BackupExe"
        }
        Copy-WithRetry $built $DeployExe
        [System.IO.File]::WriteAllText($InstrFlag, (Get-Date -Format 's'), $Utf8NoBom)
        $elapsed = ((Get-Date) - $started).TotalMinutes
        Write-Log ("SUCCESS (PGO-Gen): {0} ({1:N1} min)" -f $DeployExe, $elapsed)
        exit 0
    }

    if ($Mode -eq 'Use') {
        $profTool = Find-LlvmProfdata
        if (-not $profTool) {
            throw "llvm-profdata.exe nao encontrado. As dependencias Rust precisam ser instaladas novamente."
        }
        New-Item -ItemType Directory -Force -Path $VariantData | Out-Null
        $profraws = @(Get-ChildItem -Path $VariantData -Filter '*.profraw' -ErrorAction SilentlyContinue | Where-Object { $_.Length -gt 0 })
        if ($profraws.Count -eq 0) {
            # Coletas antigas (antes da pasta por variante) ou gravadas fora do lugar.
            foreach ($fallbackDir in @($PgoDataDir, $LauncherRoot, (Join-Path $LauncherRoot 'Caipi'), $BinDir)) {
                Get-ChildItem -Path $fallbackDir -Filter '*.profraw' -ErrorAction SilentlyContinue | Where-Object { $_.Length -gt 0 } | ForEach-Object {
                    Move-Item -Path $_.FullName -Destination (Join-Path $VariantData $_.Name) -Force -ErrorAction SilentlyContinue
                }
            }
            $profraws = @(Get-ChildItem -Path $VariantData -Filter '*.profraw' -ErrorAction SilentlyContinue | Where-Object { $_.Length -gt 0 })
        }
        if ($profraws.Count -eq 0) {
            throw "Nenhum arquivo de perfil (.profraw) encontrado em $PgoDataDir. Jogue pelo menos 1-2 minutos na build de perfilacao antes de fechar."
        }
        Write-Log ("Mesclando {0} arquivo(s) .profraw..." -f $profraws.Count)
        # --failure-mode=all: um .profraw corrompido (sessao fechada a forca enquanto gravava)
        # e pulado em vez de derrubar a mescla inteira; so falha se TODOS forem invalidos.
        $mergeArgs = @('merge', '--failure-mode=all', '-o', $ProfData) + @($profraws | ForEach-Object { $_.FullName })
        $mergeExit = Invoke-Logged $profTool $mergeArgs
        if ($mergeExit -ne 0) {
            # Ultima tentativa: testa cada arquivo sozinho e mescla so os que estao bons.
            Write-Log "Mescla falhou; testando os arquivos .profraw um a um..."
            $probe = Join-Path $VariantData 'probe.profdata'
            $good = @()
            foreach ($p in $profraws) {
                $prevEap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
                & $profTool merge -o $probe $p.FullName 2>&1 | Out-Null
                $ok = ($LASTEXITCODE -eq 0)
                $ErrorActionPreference = $prevEap
                if ($ok) { $good += $p } else { Write-Log ("  descartado (corrompido): {0}" -f $p.Name) }
            }
            Remove-Item $probe -Force -ErrorAction SilentlyContinue
            if ($good.Count -eq 0) { throw "llvm-profdata merge falhou com codigo $mergeExit (todos os .profraw estao corrompidos; gere a build de perfilacao de novo)" }
            $profraws = $good
            $mergeArgs = @('merge', '--failure-mode=all', '-o', $ProfData) + @($profraws | ForEach-Object { $_.FullName })
            $mergeExit = Invoke-Logged $profTool $mergeArgs
            if ($mergeExit -ne 0) { throw "llvm-profdata merge falhou com codigo $mergeExit" }
            Write-Log ("Mesclados {0} arquivo(s) bons." -f $profraws.Count)
        }

        # Resumo do perfil mesclado (funcoes com contagem, maior contagem).
        $summary = @()
        try {
            $prevEap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
            $summary = @(& $profTool show --detailed-summary $ProfData 2>&1 | ForEach-Object { "$_" })
            $ErrorActionPreference = $prevEap
        } catch { $ErrorActionPreference = 'Stop' }
        $summary | Select-Object -First 12 | ForEach-Object { Write-Log "  perfil: $_" }
        $functions = 0
        $fl = $summary | Where-Object { $_ -match 'Total functions:\s*(\d+)' } | Select-Object -First 1
        if ($fl -and $fl -match 'Total functions:\s*(\d+)') { $functions = [int]$Matches[1] }

        # O codigo e o mesmo da coleta? (diferente = funcoes alteradas perdem o perfil)
        $fingerNow = Get-SourceFingerprint "target-cpu=$Cpu"
        $sourceMatch = 'unknown'
        if (Test-Path $FingerFile) {
            $fingerThen = ([System.IO.File]::ReadAllText($FingerFile)).Trim()
            $sourceMatch = if ($fingerThen -eq $fingerNow) { 'match' } else { 'mismatch' }
        }
        switch ($sourceMatch) {
            'match'    { Write-Log "Codigo identico ao da coleta: o perfil casa com todas as funcoes." }
            'mismatch' { Write-Log "AVISO: o codigo mudou desde a coleta. As funcoes alteradas ficam sem perfil (o resto continua otimizado). Para 100%, gere a coleta de novo." }
            default    { Write-Log "AVISO: coleta feita por uma versao antiga do builder (sem impressao digital); nao da para confirmar que o codigo e o mesmo." }
        }
        $profMb = [math]::Round((($profraws | Measure-Object Length -Sum).Sum) / 1MB, 1)
        $report = [ordered]@{
            Sessions    = $profraws.Count
            ProfrawMB   = $profMb
            Functions   = $functions
            SourceMatch = $sourceMatch
            Date        = (Get-Date -Format 's')
        }
        [System.IO.File]::WriteAllText($ReportFile, ($report | ConvertTo-Json), $Utf8NoBom)

        Set-EncodedRustFlags ((Get-BuildFlags) + "-Cprofile-use=$ProfData")
        $env:CARGO_PROFILE_RELEASE_LTO = 'fat'
        $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '1'
        Write-Log "Compilando build final PGO + AVX2 + Fat LTO (cgu=1)... (essa parte e a mais demorada)"
        $cargoExit = Invoke-Logged 'cargo' @('build', '--release', '-p', 'caipi', '--target-dir', (Join-Path $SrcDir 'target-pgo-use'))
        if ($cargoExit -ne 0) { throw "cargo build (PGO-Use) falhou com codigo $cargoExit." }

        $built = Join-Path $SrcDir 'target-pgo-use\release\caipi.exe'
        if (-not (Test-Path $built)) { throw "Executavel compilado nao encontrado: $built" }
        Copy-WithRetry $built $DeployExe
        Remove-Item $InstrFlag -Force -ErrorAction SilentlyContinue
        $elapsed = ((Get-Date) - $started).TotalMinutes
        Write-Log ("SUCCESS (PGO-Use): {0} ({1:N1} min)" -f $DeployExe, $elapsed)
        exit 0
    }

    if ($Mode -eq 'Native') {
        Set-EncodedRustFlags (Get-BuildFlags)
        $env:CARGO_PROFILE_RELEASE_LTO = 'fat'
        $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '1'
        Write-Log "Compilando build nativa (AVX2 + Fat LTO, cgu=1, sem PGO)..."
        $cargoExit = Invoke-Logged 'cargo' @('build', '--release', '-p', 'caipi', '--target-dir', (Join-Path $SrcDir 'target-native'))
        if ($cargoExit -ne 0) { throw "cargo build (Native) falhou com codigo $cargoExit." }

        $built = Join-Path $SrcDir 'target-native\release\caipi.exe'
        if ((Test-Path $DeployExe) -and -not (Test-Path $InstrFlag) -and -not (Test-Path $BackupExe)) {
            Copy-WithRetry $DeployExe $BackupExe
        }
        Copy-WithRetry $built $DeployExe
        Remove-Item $InstrFlag -Force -ErrorAction SilentlyContinue
        $elapsed = ((Get-Date) - $started).TotalMinutes
        Write-Log ("SUCCESS (Native): {0} ({1:N1} min)" -f $DeployExe, $elapsed)
        exit 0
    }
} catch {
    Write-Log "`r`n[ERRO] $($_.Exception.Message)"
    exit 1
}
