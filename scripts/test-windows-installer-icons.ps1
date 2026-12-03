# End-to-end test of the installers' icon refresh, for a throwaway Windows CI runner only: it
# installs, updates and uninstalls Tamma Desktop and edits that install's own shortcuts.
#
#   ./scripts/test-windows-installer-icons.ps1 -BundleDir <target>/debug/bundle -OldDir <dir> -Ico <icon.ico>
#
# -OldDir holds an earlier release's TammaDesktop-windows-x64-setup.exe and .msi (v0.1.24, from
# before the Neon C icon). For each installer it installs that release, then installs the new
# build over it the way an update does, and checks every shortcut the install made:
#   target       the new install's app exe
#   icon         set explicitly to `<app>.exe,0`, and that exe embeds icon.ico
#   app ID       System.AppUserModel.ID is tauri.conf.json's identifier (the app's own ID)
# NSIS also checks that an update leaves alone a same-named shortcut that starts another
# program, and that uninstalling removes the shortcuts.
param(
  [Parameter(Mandatory = $true)][string]$BundleDir,
  [Parameter(Mandatory = $true)][string]$OldDir,
  [Parameter(Mandatory = $true)][string]$Ico
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if (-not $env:CI) { throw 'This test installs and uninstalls the app: run it on a CI runner only.' }

$repo = Split-Path $PSScriptRoot -Parent
$checker = Join-Path $PSScriptRoot 'check-windows-exe-icons.py'
$conf = Get-Content (Join-Path $repo 'apps/desktop/src-tauri/tauri.conf.json') -Raw | ConvertFrom-Json
$productName = $conf.productName
$appId = $conf.identifier
$Ico = (Resolve-Path $Ico).Path
$BundleDir = (Resolve-Path $BundleDir).Path
$OldDir = (Resolve-Path $OldDir).Path
$newSetup = @(Get-ChildItem (Join-Path $BundleDir 'nsis') -Filter '*-setup.exe' -File)[0].FullName
$newMsi = @(Get-ChildItem (Join-Path $BundleDir 'msi') -Filter '*.msi' -File)[0].FullName
$oldSetup = Join-Path $OldDir 'TammaDesktop-windows-x64-setup.exe'
$oldMsi = Join-Path $OldDir 'TammaDesktop-windows-x64.msi'

# [TammaShortcut]: reads a shortcut's raw target, icon location and System.AppUserModel.ID.
. (Join-Path $repo 'apps/desktop/src-tauri/windows/tamma-shortcuts.ps1') -LoadOnly

function Assert([bool]$condition, [string]$message) {
  if (-not $condition) { throw "FAILED: $message" }
  Write-Host "ok - $message"
}

function Invoke-Program([string]$file, [string[]]$arguments) {
  Write-Host "> $(Split-Path $file -Leaf) $($arguments -join ' ')"
  $p = Start-Process -FilePath $file -ArgumentList $arguments -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw "$(Split-Path $file -Leaf) exited with $($p.ExitCode)" }
}

function Invoke-Msi([string[]]$arguments, [string]$log) {
  Write-Host "> msiexec $($arguments -join ' ')"
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList ($arguments + @('/l*v', "`"$log`""))
  if ($p.ExitCode -ne 0) { Get-Content $log -Tail 60 | Out-Host; throw "msiexec exited with $($p.ExitCode)" }
}

# -ExpectMismatch: the checker's errors are expected, so print them without `::error::`.
function Test-ExeIcon([string[]]$exes, [switch]$ExpectMismatch) {
  $output = & python $checker --ico $Ico @exes
  $code = $LASTEXITCODE
  if ($ExpectMismatch) { $output = $output | ForEach-Object { $_ -replace '^::error::', '(expected) ' } }
  $output | Out-Host
  return $code -eq 0
}

function Show-Shortcut([string]$lnk) {
  Write-Host "  $lnk"
  Write-Host "    target: $([TammaShortcut]::Target($lnk))"
  Write-Host "    icon:   $([TammaShortcut]::IconLocation($lnk))"
  Write-Host "    app ID: $([TammaShortcut]::AppId($lnk))"
}

# The checks a shortcut must pass after an update.
function Assert-Shortcut([string]$lnk, [string]$appExe) {
  Assert (Test-Path -LiteralPath $lnk) "$lnk exists"
  Show-Shortcut $lnk
  Assert ([TammaShortcut]::Target($lnk) -ieq $appExe) "$lnk starts $appExe"
  Assert ([TammaShortcut]::IconLocation($lnk) -ieq "$appExe,0") "$lnk uses the icon $appExe,0"
  Assert ([TammaShortcut]::AppId($lnk) -ceq $appId) "$lnk has the app ID $appId"
}

function Get-AppExe([string]$folder) {
  $main = @(Get-ChildItem $folder -Filter '*.exe' -File |
    Where-Object { @('tammad.exe', 'tamma.exe', 'uninstall.exe') -notcontains $_.Name.ToLowerInvariant() })
  Assert ($main.Count -eq 1) "one app exe in $folder ($(($main | ForEach-Object Name) -join ', '))"
  return $main[0].FullName
}

function Assert-InstalledIcons([string]$folder) {
  $appExe = Get-AppExe $folder
  $ok = Test-ExeIcon @($appExe, (Join-Path $folder 'tammad.exe'), (Join-Path $folder 'tamma.exe'))
  Assert $ok "the app, tammad.exe and tamma.exe in $folder embed icon.ico"
  return $appExe
}

# ---- NSIS: v0.1.24, then the new build as an update -----------------------------------------
Write-Host '::group::NSIS update from the old release'
$installDir = Join-Path $env:RUNNER_TEMP 'TammaIconTest'
$startLnk = Join-Path ([Environment]::GetFolderPath('Programs')) "$productName.lnk"
$desktopLnk = Join-Path ([Environment]::GetFolderPath('Desktop')) "$productName.lnk"

# /D= must come last and unquoted.
Invoke-Program $oldSetup @('/S', "/D=$installDir")
$oldExe = Get-AppExe $installDir
Write-Host 'Shortcuts the old release made:'
foreach ($lnk in @($startLnk, $desktopLnk)) {
  Assert (Test-Path -LiteralPath $lnk) "the old release created $lnk"
  Show-Shortcut $lnk
}
# Tauri's own template set this ID on the old shortcuts: it proves the reader works.
Assert ([TammaShortcut]::AppId($startLnk) -ceq $appId) 'the old Start menu shortcut has the app ID (reader check)'
Assert (-not (Test-ExeIcon @($oldExe) -ExpectMismatch)) 'the old release does not embed the new icon (the test can tell them apart)'

# What the in-app updater runs, silent instead of passive.
Invoke-Program $newSetup @('/S', '/UPDATE', "/D=$installDir")
$appExe = Assert-InstalledIcons $installDir
foreach ($lnk in @($startLnk, $desktopLnk)) { Assert-Shortcut $lnk $appExe }

# A same-named shortcut that starts another program must survive an update untouched.
$notepad = "$env:SystemRoot\System32\notepad.exe"
$shell = New-Object -ComObject WScript.Shell
$sc = $shell.CreateShortcut($startLnk)
$sc.TargetPath = $notepad
$sc.IconLocation = "$env:SystemRoot\System32\shell32.dll,5"
$sc.Save()
Invoke-Program $newSetup @('/S', '/UPDATE', "/D=$installDir")
Assert ([TammaShortcut]::Target($startLnk) -ieq $notepad) 'an update leaves a shortcut for another program alone (target)'
Assert ([TammaShortcut]::IconLocation($startLnk) -ieq "$env:SystemRoot\System32\shell32.dll,5") 'an update leaves a shortcut for another program alone (icon)'
Remove-Item -LiteralPath $startLnk  # our own test shortcut; the uninstaller rightly ignores it
Assert-Shortcut $desktopLnk $appExe

# `_?=` runs the uninstaller in place so it finishes before Start-Process returns.
Invoke-Program (Join-Path $installDir 'uninstall.exe') @('/S', "_?=$installDir")
Assert (-not (Test-Path -LiteralPath $desktopLnk)) 'uninstall removed the desktop shortcut'
Assert (-not (Test-Path -LiteralPath $appExe)) 'uninstall removed the app'
Write-Host '::endgroup::'

# ---- MSI: v0.1.24, then the new build (a major upgrade) -------------------------------------
Write-Host '::group::MSI update from the old release'
$msiDesktopLnk = Join-Path ([Environment]::GetFolderPath('CommonDesktopDirectory')) "$productName.lnk"
$msiStartLnk = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) "$productName\$productName.lnk"

Invoke-Msi @('/i', "`"$oldMsi`"", '/qn') (Join-Path $env:RUNNER_TEMP 'old-msi-install.log')
Write-Host 'Shortcuts the old release made:'
foreach ($lnk in @($msiStartLnk, $msiDesktopLnk)) {
  Assert (Test-Path -LiteralPath $lnk) "the old MSI created $lnk"
  Show-Shortcut $lnk
}

$log = Join-Path $env:RUNNER_TEMP 'new-msi-install.log'
Invoke-Msi @('/i', "`"$newMsi`"", '/qn') $log
$text = Get-Content $log -Raw
Assert ($text -match 'Doing action: TammaUpdateShortcuts') 'the MSI ran TammaUpdateShortcuts'
Assert ($text -match 'Doing action: TammaRefreshShellIcons') 'the MSI ran TammaRefreshShellIcons'
$msiExe = [TammaShortcut]::Target($msiStartLnk)
$msiDir = Split-Path $msiExe -Parent
$appExe = Assert-InstalledIcons $msiDir
Assert ($msiExe -ieq $appExe) "the MSI's Start menu shortcut starts the app ($msiExe)"
foreach ($lnk in @($msiStartLnk, $msiDesktopLnk)) { Assert-Shortcut $lnk $appExe }

# Run TammaRefreshShellIcons' command line the way Windows Installer formats it, and require
# success: Return="ignore" would hide a quoting mistake from the install itself.
$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.GetType().InvokeMember('OpenDatabase', 'InvokeMethod', $null, $installer, @($newMsi, 0))
$view = $db.GetType().InvokeMember('OpenView', 'InvokeMethod', $null, $db, @("SELECT ``Target`` FROM ``CustomAction`` WHERE ``Action``='TammaRefreshShellIcons'"))
$view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null) | Out-Null
$record = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
Assert ($null -ne $record) 'the MSI has the TammaRefreshShellIcons action'
$target = $record.GetType().InvokeMember('StringData', 'GetProperty', $null, $record, 1)
$view.GetType().InvokeMember('Close', 'InvokeMethod', $null, $view, $null) | Out-Null
$command = $target.Replace('[SystemFolder]', [Environment]::GetFolderPath('SystemX86') + '\').Replace('[\[]', '[').Replace('[\]]', ']')
Assert ($command -notmatch '\[(SystemFolder|\\)') 'every MSI escape in the command was formatted'
if ($command -notmatch '^"([^"]+)"\s+(.*)$') { throw "unexpected command line: $command" }
Write-Host "> $command"
$p = Start-Process -FilePath $Matches[1] -ArgumentList $Matches[2] -Wait -PassThru -NoNewWindow
Assert ($p.ExitCode -eq 0) "the refresh command ran cleanly (exit $($p.ExitCode))"

Invoke-Msi @('/x', "`"$newMsi`"", '/qn') (Join-Path $env:RUNNER_TEMP 'new-msi-uninstall.log')
Assert (-not (Test-Path -LiteralPath $msiDesktopLnk)) 'MSI uninstall removed the desktop shortcut'
Write-Host '::endgroup::'

Write-Host 'Installer icon refresh works, including an update from the old release.'
