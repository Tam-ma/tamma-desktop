# Unpacks Tauri's Windows installers (NSIS setup.exe and, when built, the .msi) and checks that
# every exe they install (the app, tammad.exe and tamma.exe) embeds the app icon.
#
#   ./scripts/check-windows-bundle-icons.ps1 -BundleDir <target>/release/bundle -Ico <icon.ico>
#
# Windows only (7-Zip for the NSIS installer, msiexec's administrative install for the MSI).
# Nothing is installed: both only extract files into a temporary folder.
param(
  [Parameter(Mandatory = $true)][string]$BundleDir,
  [Parameter(Mandatory = $true)][string]$Ico
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$checker = Join-Path $PSScriptRoot 'check-windows-exe-icons.py'
$Ico = (Resolve-Path $Ico).Path
$BundleDir = (Resolve-Path $BundleDir).Path
$work = Join-Path ([IO.Path]::GetTempPath()) ("tamma-icon-check-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null

# The three exes an install puts in the install folder, found in an unpacked tree.
function Get-InstalledExes([string]$root) {
  $all = @(Get-ChildItem -Path $root -Recurse -File -Filter '*.exe' |
    Where-Object { $_.FullName -notmatch '\$PLUGINSDIR' })
  Write-Host "Exes in ${root}:"
  $all | ForEach-Object { Write-Host "  $($_.FullName.Substring($root.Length))" }
  $picked = @()
  foreach ($name in @('tammad.exe', 'tamma.exe')) {
    $found = @($all | Where-Object { $_.Name -ieq $name })
    if ($found.Count -ne 1) { throw "expected one $name in $root, found $($found.Count)" }
    $picked += $found[0].FullName
  }
  $main = @($all | Where-Object { @('tammad.exe', 'tamma.exe', 'uninstall.exe') -notcontains $_.Name.ToLowerInvariant() })
  if ($main.Count -ne 1) { throw "expected one app exe in $root, found $($main.Count)" }
  return @($main[0].FullName) + $picked
}

$failed = $false
try {
  $setups = @(Get-ChildItem -Path (Join-Path $BundleDir 'nsis') -Filter '*-setup.exe' -File -ErrorAction SilentlyContinue)
  $msis = @(Get-ChildItem -Path (Join-Path $BundleDir 'msi') -Filter '*.msi' -File -ErrorAction SilentlyContinue)
  if ($setups.Count -eq 0) { throw "no NSIS installer in $BundleDir\nsis" }

  foreach ($setup in $setups) {
    $out = Join-Path $work ('nsis-' + $setup.BaseName)
    Write-Host "::group::Unpack $($setup.Name)"
    & 7z x -y "-o$out" $setup.FullName | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "7-Zip could not unpack $($setup.Name)" }
    Write-Host '::endgroup::'
    $exes = Get-InstalledExes $out
    & python $checker --ico $Ico @exes
    if ($LASTEXITCODE -ne 0) { $failed = $true }
  }

  foreach ($msi in $msis) {
    $out = Join-Path $work ('msi-' + $msi.BaseName)
    $log = Join-Path $work ($msi.BaseName + '.log')
    Write-Host "Unpack $($msi.Name) (administrative install, nothing is installed)"
    $p = Start-Process -FilePath msiexec.exe -Wait -PassThru -ArgumentList @(
      '/a', "`"$($msi.FullName)`"", '/qn', "TARGETDIR=`"$out`"", '/l*v', "`"$log`"")
    if ($p.ExitCode -ne 0) {
      Get-Content $log -Tail 40 | Out-Host
      throw "msiexec /a failed for $($msi.Name) (exit $($p.ExitCode))"
    }
    $exes = Get-InstalledExes $out
    & python $checker --ico $Ico @exes
    if ($LASTEXITCODE -ne 0) { $failed = $true }
  }
} finally {
  Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($failed) {
  Write-Host '::error::An installed exe does not show the app icon (see above).'
  exit 1
}
Write-Host 'Every installed exe embeds the app icon.'
