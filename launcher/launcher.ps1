# Compatibility entry point for older shortcuts and the series launch scripts.
param([switch]$SmokeTest)
$launcher = Join-Path $PSScriptRoot 'launcher2.ps1'
if ($SmokeTest) {
    $shot = Join-Path $env:TEMP ("scl-{0}.png" -f [guid]::NewGuid())
    try {
        & $launcher -NoStart -Shot $shot
        if (-not (Test-Path -LiteralPath $shot)) { throw 'Launcher did not render' }
    } finally {
        Remove-Item -LiteralPath $shot -ErrorAction SilentlyContinue
    }
} else {
    & $launcher
}
