param(
    [switch]$LegacyInnoOnly
)

# PowerShell Installer Compiler Script for BarePDF
# By default builds the single-file self-contained storytelling installer
# (BarePDF-Setup-x64-v<version>.exe) with the verified Inno Setup payload embedded.
Set-StrictMode -Version 3.0
$ErrorActionPreference = "Stop"

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..\..\..")

$Metadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$Version = ($Metadata.packages | Where-Object { $_.name -eq "barepdf" } | Select-Object -First 1).version
if (-not $Version) { throw "barepdf package version not found" }

# Locate ISCC.exe
$IsccPath = Get-Command "iscc.exe" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Path
if (-not $IsccPath) {
    $CandidatePaths = @(
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe",
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
    )
    foreach ($path in $CandidatePaths) {
        if (Test-Path $path) {
            $IsccPath = $path
            break
        }
    }
}

if (-not $IsccPath) {
    throw "Inno Setup Compiler (ISCC.exe) is required for release packaging."
}

$IssPath = Join-Path $RepoRoot "packaging\windows\installer\BarePDF.iss"
$InstallerDir = Join-Path $RepoRoot "target\release\installer"
$IsccArgs = @("/DMyAppVersion=$Version")
$UseStorytellingShell = -not $LegacyInnoOnly

if ($UseStorytellingShell) {
    $OutputBaseName = "BarePDF-Payload-x64-v$Version"
    $IsccArgs += "/F$OutputBaseName"
} else {
    $OutputBaseName = "BarePDF-Setup-x64-v$Version"
}

Write-Host "Compiling Inno Setup script with ISCC: $IssPath" -ForegroundColor Cyan
& "$IsccPath" @IsccArgs "$IssPath"
if ($LASTEXITCODE -ne 0) {
    throw "Inno Setup compilation failed with exit code $LASTEXITCODE"
}

$InstallerPath = Join-Path $InstallerDir "$OutputBaseName.exe"
if (-not (Test-Path $InstallerPath)) {
    throw "Expected installer binary not found at $InstallerPath"
}

$ProductVersion = [version]$Version
$ExpectedFileVersion = [version]::new($ProductVersion.Major, $ProductVersion.Minor, $ProductVersion.Build, 0)
$RawFileVersion = [version](Get-Item -LiteralPath $InstallerPath).VersionInfo.FileVersion
$ActualFileVersion = [version]::new(
    $RawFileVersion.Major,
    $RawFileVersion.Minor,
    $RawFileVersion.Build,
    [Math]::Max(0, $RawFileVersion.Revision)
)
if ($ActualFileVersion -ne $ExpectedFileVersion) {
    throw "Installer file version mismatch: expected $ExpectedFileVersion, got $ActualFileVersion"
}

if ($UseStorytellingShell) {
    Write-Host "Building self-contained storytelling installer (barepdf-installer)..." -ForegroundColor Cyan
    $PreviousEmbed = $env:BAREPDF_EMBED_PAYLOAD
    try {
        $env:BAREPDF_EMBED_PAYLOAD = $InstallerPath
        & cargo build --release -p barepdf-installer --locked
        if ($LASTEXITCODE -ne 0) {
            throw "barepdf-installer build failed with exit code $LASTEXITCODE"
        }
    } finally {
        $env:BAREPDF_EMBED_PAYLOAD = $PreviousEmbed
    }

    $ShellBuilt = Join-Path $RepoRoot "target\release\barepdf-installer.exe"
    if (-not (Test-Path $ShellBuilt)) {
        throw "Expected storytelling shell binary not found at $ShellBuilt"
    }

    $ShellStaged = Join-Path $InstallerDir "BarePDF-Setup-x64-v$Version.exe"
    Copy-Item -LiteralPath $ShellBuilt -Destination $ShellStaged -Force

    $RawShellVersion = [version](Get-Item -LiteralPath $ShellStaged).VersionInfo.FileVersion
    $ActualShellVersion = [version]::new(
        $RawShellVersion.Major,
        $RawShellVersion.Minor,
        $RawShellVersion.Build,
        [Math]::Max(0, $RawShellVersion.Revision)
    )
    if ($ActualShellVersion -ne $ExpectedFileVersion) {
        throw "Storytelling shell file version mismatch: expected $ExpectedFileVersion, got $ActualShellVersion"
    }

    # Remove sidecar payload so only the single self-contained installer is distributed.
    Remove-Item -LiteralPath $InstallerPath -Force

    Write-Host "Self-contained storytelling installer created at $ShellStaged" -ForegroundColor Green
} else {
    Write-Host "Legacy Inno installer created successfully at $InstallerPath" -ForegroundColor Green
}
