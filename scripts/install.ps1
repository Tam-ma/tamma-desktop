#Requires -Version 5.1
<#
.SYNOPSIS
  Install Tamma CLI (tamma.exe + tammad.exe) and optionally download Tamma Desktop on Windows.

.EXAMPLE
  irm https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.ps1 | iex

.EXAMPLE
  & ([scriptblock]::Create((irm https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.ps1))) -Version v0.1.0 -Desktop
#>
param(
  [string]$Version = "latest",
  [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Tamma\bin"),
  [switch]$Desktop
)

$ErrorActionPreference = "Stop"

$Repo = "Tam-ma/tamma-desktop"
$BaseUrl = if ($Version -eq "latest") {
  "https://github.com/$Repo/releases/latest/download"
} else {
  "https://github.com/$Repo/releases/download/$Version"
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("tamma-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

function Assert-Sha256 {
  param([string]$SumsPath, [string]$AssetName, [string]$FilePath)
  $line = Get-Content $SumsPath | Where-Object { $_ -match ("^[0-9a-fA-F]{64}\s+" + [regex]::Escape($AssetName) + "$") } | Select-Object -First 1
  if (-not $line) {
    throw "No SHA-256 entry found for $AssetName in SHA256SUMS.txt"
  }
  $expected = ($line -split "\s+")[0].ToLowerInvariant()
  $actual = (Get-FileHash -Path $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($expected -ne $actual) {
    throw "SHA-256 mismatch for $AssetName (expected $expected, got $actual)"
  }
}

try {
  $SumsFile = Join-Path $TmpDir "SHA256SUMS.txt"
  Write-Host "Downloading SHA256SUMS.txt ($Version)..."
  Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsFile -UseBasicParsing

  $CliAsset = "tamma-cli-windows-x64.zip"
  $CliZip = Join-Path $TmpDir $CliAsset
  Write-Host "Downloading $CliAsset..."
  Invoke-WebRequest -Uri "$BaseUrl/$CliAsset" -OutFile $CliZip -UseBasicParsing
  Assert-Sha256 -SumsPath $SumsFile -AssetName $CliAsset -FilePath $CliZip

  $ExtractDir = Join-Path $TmpDir "cli"
  Expand-Archive -Path $CliZip -DestinationPath $ExtractDir -Force

  New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
  Get-ChildItem -Path $ExtractDir -Recurse -Include "tamma.exe", "tammad.exe" | ForEach-Object {
    Copy-Item -Path $_.FullName -Destination (Join-Path $InstallDir $_.Name) -Force
  }
  Write-Host "Verified and installed tamma.exe & tammad.exe to $InstallDir"

  $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
  if (-not ($UserPath -split ";" | Where-Object { $_ -eq $InstallDir })) {
    $NewPath = if ([string]::IsNullOrWhiteSpace($UserPath)) { $InstallDir } else { "$UserPath;$InstallDir" }
    [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
    Write-Host "Added $InstallDir to your user PATH. Open a new terminal to run 'tamma'."
  }

  if ($Desktop) {
    $DesktopAsset = "TammaDesktop-windows-x64-setup.exe"
    $DownloadsDir = Join-Path $env:USERPROFILE "Downloads"
    $DesktopOut = Join-Path $DownloadsDir $DesktopAsset
    Write-Host "Downloading $DesktopAsset..."
    Invoke-WebRequest -Uri "$BaseUrl/$DesktopAsset" -OutFile $DesktopOut -UseBasicParsing
    Assert-Sha256 -SumsPath $SumsFile -AssetName $DesktopAsset -FilePath $DesktopOut
    Write-Host "Verified and saved Desktop installer to $DesktopOut"
  }
} finally {
  Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
