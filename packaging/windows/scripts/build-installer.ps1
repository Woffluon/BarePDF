param(
    [switch]$WithStorytellingShell
)

# PowerShell Inno Setup Installer Compiler Script for BarePDF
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

if ($WithStorytellingShell) {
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

if ($WithStorytellingShell) {
    Write-Host "Building storytelling installer shell (barepdf-installer)..." -ForegroundColor Cyan
    & cargo build --release -p barepdf-installer --locked
    if ($LASTEXITCODE -ne 0) {
        throw "barepdf-installer build failed with exit code $LASTEXITCODE"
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

    Write-Host "Storytelling shell created at $ShellStaged" -ForegroundColor Green
    Write-Host "Inno Setup payload created at $InstallerPath" -ForegroundColor Green
} else {
    Write-Host "Installer created successfully at $InstallerPath" -ForegroundColor Green
}
