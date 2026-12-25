<#
.SYNOPSIS
    Monta o zip para distribuir: Launcher.exe + pasta Caipirinha (launcher, programa, dados e codigo).

    -Compilar   compila antes o caipi.exe para qualquer CPU com AVX2, sem PGO. Sem esta opcao vai o
                que estiver em Caipi\bin (por exemplo, o feito com PGO e -Cpu x86-64-v3).
    -SemZip     so monta a pasta.
    -Pessoal    leva tambem o discord-id.txt daqui (o aplicativo do Discord de quem monta). Nao publicar.

    O zip nunca leva: o jogo, saves, caches, pipelines, logs, configuracao e builds de perfilacao.
#>
param([string]$Destino = '', [switch]$Compilar, [switch]$SemZip, [switch]$Pessoal)
$ErrorActionPreference = 'Stop'
$Root = $PSScriptRoot
if (-not $Destino) { $Destino = Join-Path (Split-Path $Root -Parent) 'Caipirinha-dist' }
$Versao = [regex]::Match([IO.File]::ReadAllText((Join-Path $Root 'launcher.ps1')), '\$LAUNCHER_VERSION\s*=\s*"v([\d\.]+)"').Groups[1].Value
if (-not $Versao) { throw 'Versao nao encontrada no launcher.ps1' }

if ($Compilar) {
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Root 'pgo-builder.ps1') -Mode Native -Cpu x86-64-v3
    if ($LASTEXITCODE -ne 0) { throw 'A compilacao falhou (Caipi\logs\pgo-build.log)' }
}
if (@(Get-ChildItem (Join-Path $Root 'Caipi\bin\pgo-data') -Filter 'instrumented-*.flag' -ErrorAction SilentlyContinue).Count) {
    throw 'O caipi.exe instalado e a build de perfilacao: termine o PGO (pgo-builder.ps1 -Mode Use) antes.'
}
& cmd.exe /c "`"$(Join-Path $Root 'launcher-exe\build-exe.cmd')`"" | Out-Null
if (-not (Test-Path (Join-Path $Root 'Launcher.exe'))) { throw 'Launcher.exe nao foi compilado' }

# --- O que vai (e so isto) -----------------------------------------------------
$Bin = @(
    'caipi.exe', 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'dlssg_sm86.ini', 'dlss-filtro.txt', 'pontilhado-teste.txt',
    'native\render.pack', 'native\slim.pack', 'native\render.pipelines', 'native\render.drawn',
    'D3D12\D3D12Core.dll', 'dlss', 'dlss-nr-compat', 'dlssg_sm86', 'fsr', 'streamline', 'xess',
    'output-pack', 'shader-variants', 'shader-replace-lote36', 'shader-replace-tasks'
)
$Top = @(
    'launcher.ps1', 'pgo-builder.ps1', 'montar-zip.ps1', 'Caipirinha.cmd', 'Jogar-Direto.cmd', 'caipi-env.txt', 'bindings.ini', 'icon.png',
    'README.md', 'assets', 'launcher-exe', 'src'
)
$Stage = Join-Path $Destino ("Caipirinha-v$Versao" + $(if ($Pessoal) { '-pessoal' }))
if ($Pessoal) { $Top += 'discord-id.txt' }
if (Test-Path $Stage) {
    # So apaga uma montagem anterior deste script.
    if (-not (Test-Path (Join-Path $Stage 'Caipirinha\montar-zip.ps1'))) { throw "A pasta $Stage existe e nao e uma montagem anterior" }
    # Ja foi aberta (tem configuracao, saves ou cache de alguem): fica guardada com outro nome.
    $Usada = @('launcher-config.json', 'Caipi\data', 'Caipi\cache', 'Caipi\controls.ini') | Where-Object { Test-Path (Join-Path $Stage "Caipirinha\$_") }
    if ($Usada) {
        $Guarda = "$Stage-usada-$(Get-Date -Format 'yyyyMMdd-HHmmss')"
        Move-Item -LiteralPath $Stage -Destination $Guarda
        "A montagem anterior ja tinha sido aberta: guardada em $Guarda"
    } else {
        Remove-Item $Stage -Recurse -Force
    }
}
$In = Join-Path $Stage 'Caipirinha'
New-Item -ItemType Directory -Force $In | Out-Null

function Copy-Part([string]$From, [string]$To) {
    if (-not (Test-Path -LiteralPath $From)) { throw "Falta: $From" }
    if (Test-Path -LiteralPath $From -PathType Leaf) {
        New-Item -ItemType Directory -Force (Split-Path $To -Parent) | Out-Null
        Copy-Item -LiteralPath $From -Destination $To
        return
    }
    & robocopy.exe $From $To /E /XD target 'target-*' logs .git /XF '*.log' '*.bak*' '*.pdb' '*.profraw' '*.mp3' /NFL /NDL /NJH /NJS /NP /R:1 /W:1 | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "Copia falhou: $From" }
}
foreach ($f in $Top) { Copy-Part (Join-Path $Root $f) (Join-Path $In $f) }
foreach ($f in $Bin) { Copy-Part (Join-Path $Root "Caipi\bin\$f") (Join-Path $In "Caipi\bin\$f") }
Copy-Part (Join-Path $Root 'Caipi\mods\LEIA-ME.txt') (Join-Path $In 'Caipi\mods\LEIA-ME.txt')
Copy-Part (Join-Path $Root 'src\LICENSE') (Join-Path $In 'LICENSE')
Copy-Part (Join-Path $Root 'LICENCAS-DE-TERCEIROS.txt') (Join-Path $In 'LICENCAS-DE-TERCEIROS.txt')
Copy-Part (Join-Path $Root 'Launcher.exe') (Join-Path $Stage 'Launcher.exe')
Copy-Part (Join-Path $Root 'LEIA-ME.txt') (Join-Path $Stage 'LEIA-ME.txt')

$files = @(Get-ChildItem $Stage -Recurse -File)
'{0} arquivos, {1:N0} MB em {2}' -f $files.Count, (($files | Measure-Object Length -Sum).Sum / 1MB), $Stage
if ($SemZip) { return }

$Zip = "$Stage.zip"
Remove-Item -LiteralPath $Zip -Force -ErrorAction SilentlyContinue
$seven = @("$env:ProgramFiles\7-Zip\7z.exe", "${env:ProgramFiles(x86)}\7-Zip\7z.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if ($seven) {
    & $seven a -tzip -mx=5 -mmt=on -bso0 -bsp0 $Zip "$Stage\*"
    if ($LASTEXITCODE -ne 0) { throw "O 7-Zip falhou ($LASTEXITCODE)" }
} else {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($Stage, $Zip)
}
$hash = (Get-FileHash -LiteralPath $Zip -Algorithm SHA256).Hash
[IO.File]::WriteAllText("$Zip.sha256", "$hash  $(Split-Path $Zip -Leaf)`r`n")
'{0:N0} MB  {1}  SHA-256 {2}' -f ((Get-Item -LiteralPath $Zip).Length / 1MB), $Zip, $hash
