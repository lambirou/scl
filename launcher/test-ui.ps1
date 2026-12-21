param([Parameter(Mandatory)][string]$Package)
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ('scl-ui-' + [guid]::NewGuid())
$bin = Join-Path $root 'bin'
New-Item -Type Directory $bin, "$root/logs", "$root/Installation 01" | Out-Null
Copy-Item "$Package/bin/launch2.ps1","$Package/bin/launcher-options.json" $bin
Copy-Item "$Package/BUILD.txt" $root
Copy-Item "$PSScriptRoot/launcher2.ps1","$PSScriptRoot/scl-*.png" $bin
function Invoke-Screen([string]$name, [string[]]$flags) {
    $out = Join-Path $root "$name.png"
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -STA -File "$bin/launcher2.ps1" -NoStart -Shot $out @flags
    if ($LASTEXITCODE -or -not (Test-Path $out)) { throw "Failed to render $name" }
}
Write-Output "Screenshots in $root"
Invoke-Screen 'first' @()
New-Item -ItemType File -Path "$root/game-dir.txt" | Out-Null
Invoke-Screen 'empty-folder' @()
New-Item "$root/Installation 01/game_scarlett_master.exe" -ItemType File | Out-Null
Set-Content "$root/game-dir.txt" "$root/Installation 01" -Encoding UTF8
Invoke-Screen 'prepare' @()
Invoke-Screen 'shaderprepare' @('-ShotDo','shaderpreview')
Set-Content "$root/logs/prepare-shaders.log" 'PROGRESS 5/10' -Encoding ascii
Invoke-Screen 'building' @('-ShotDo','building')
Invoke-Screen 'shaderbuilding' @('-ShotDo','shaderbuilding')
Set-Content "$root/logs/prepare-shaders.log" 'PROGRESS 10/10' -Encoding ascii
Set-Content "$root/launcher.ini" 'x' -Encoding ascii
Invoke-Screen 'ready' @('-ShotDo','homeflow')
Invoke-Screen 'shaders' @('-ShotDo','shaders')
if ((Get-FileHash "$root/shaders.png" -Algorithm SHA256).Hash -eq (Get-FileHash "$root/ready.png" -Algorithm SHA256).Hash) { throw 'Shaders screenshot is identical to ready' }
Invoke-Screen 'changes' @('-ShotDo','changespage')
$events = Get-Content "$root/changes.png.txt" -Raw
if ($events -notmatch 'undo-buttons=True' -or $events -notmatch "search typed: list=False title='Search'" -or $events -notmatch 'last undone: list=False .*changes=0') { throw $events }
Invoke-Screen 'settingshome' @('-ShotDo','settingshome')
$homeHashes = @(@('first','prepare','building','ready') | ForEach-Object { (Get-FileHash "$root/$_.png" -Algorithm SHA256).Hash } | Select-Object -Unique)
if ($homeHashes.Count -ne 4) { throw 'Home state screenshots are not visually distinct' }
$tabs = (Get-Content "$bin/launcher-options.json" -Raw -Encoding UTF8 | ConvertFrom-Json).tabs
foreach ($tab in @('Benchmark') + @($tabs | Where-Object { -not $_.hidden } | ForEach-Object { $_.name })) {
    Invoke-Screen $tab @('-ShotTab',$tab)
}
& powershell.exe -NoProfile -ExecutionPolicy Bypass -STA -File "$bin/launcher2.ps1" -NoStart -TestSet "state:console=s;settings:frame_rate=30;export=$root/profile.ini"
if ($LASTEXITCODE -or !(Test-Path "$root/profile.ini") -or !(Select-String -Path "$root/data/*/settings.ini" -Pattern 'frame_rate\s*=\s*30')) { throw 'Save or export failed' }
if (!(Test-Path "$root/launcher.ini") -or (Get-Content "$root/launcher.ini" -TotalCount 1).Trim() -ne 's') { throw 'Console profile was not saved to launcher.ini' }
'Passed'
