# Build with native temporary files on the same filesystem as the project.
# MSVC lib.exe can fail with LNK1104 for lnk*.tmp in the user TEMP directory
# when archiving objects in a workspace carrying inherited Low integrity labels.
[CmdletBinding()]
param(
    [switch]$Install,
    [string]$ProjectPath = (Split-Path -Parent $PSScriptRoot)
)

$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath $ProjectPath).Path
$manifest = Join-Path $project 'Cargo.toml'
$buildTemp = Join-Path $project 'target\native-build-temp'
New-Item -ItemType Directory -Force -Path $buildTemp | Out-Null

$previousTemp = [Environment]::GetEnvironmentVariable('TEMP', 'Process')
$previousTmp = [Environment]::GetEnvironmentVariable('TMP', 'Process')
try {
    $env:TEMP = $buildTemp
    $env:TMP = $buildTemp
    if ($Install) {
        & cargo install --path $project --locked
    } else {
        & cargo build --manifest-path $manifest --release --locked
    }
    if ($LASTEXITCODE -ne 0) {
        throw "Cargo failed with exit code $LASTEXITCODE"
    }
} finally {
    [Environment]::SetEnvironmentVariable('TEMP', $previousTemp, 'Process')
    [Environment]::SetEnvironmentVariable('TMP', $previousTmp, 'Process')
}
