# End-to-end test of the installers' icon refresh, for a throwaway Windows CI runner only: it
# installs and uninstalls Tamma Desktop and edits that install's own shortcuts.
#
#   ./scripts/test-windows-installer-icons.ps1 -BundleDir <target>/debug/bundle -Ico <icon.ico> -ProductName TammaDesktop
#
# NSIS: a silent install must leave the Start menu and desktop shortcuts pointing at the app
# exe's icon (NSIS_HOOK_POSTINSTALL). A silent `/UPDATE` install, which does not re-create
# shortcuts, must repair a shortcut whose icon changed, and must leave alone a shortcut with the
# same name that starts another program. The installed exes must embed the app icon.
# MSI: the install must run TammaRefreshShellIcons, and its command line must run cleanly.
param(
  [Parameter(Mandatory = $true)][string]$BundleDir,
  [Parameter(Mandatory = $true)][string]$Ico,
  [Parameter(Mandatory = $true)][string]$ProductName
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if (-not $env:CI) { throw 'This test installs and uninstalls the app: run it on a CI runner only.' }

$checker = Join-Path $PSScriptRoot 'check-windows-exe-icons.py'
$Ico = (Resolve-Path $Ico).Path
$BundleDir = (Resolve-Path $BundleDir).Path
$setup = @(Get-ChildItem (Join-Path $BundleDir 'nsis') -Filter '*-setup.exe' -File)[0].FullName
$msis = @(Get-ChildItem (Join-Path $BundleDir 'msi') -Filter '*.msi' -File -ErrorAction SilentlyContinue)
$shell = New-Object -ComObject WScript.Shell

function Assert([bool]$condition, [string]$message) {
  if (-not $condition) { throw "FAILED: $message" }
  Write-Host "ok - $message"
}

function Invoke-Setup([string[]]$arguments) {
  Write-Host "> $(Split-Path $setup -Leaf) $($arguments -join ' ')"
  $p = Start-Process -FilePath $setup -ArgumentList $arguments -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw "installer exited with $($p.ExitCode)" }
}

function Get-Shortcut([string]$path) { $shell.CreateShortcut($path) }

# ---- NSIS ----------------------------------------------------------------------------------
$installDir = Join-Path $env:RUNNER_TEMP 'TammaIconTest'
$startLnk = Join-Path ([Environment]::GetFolderPath('Programs')) "$ProductName.lnk"
$desktopLnk = Join-Path ([Environment]::GetFolderPath('Desktop')) "$ProductName.lnk"
Remove-Item $startLnk, $desktopLnk -ErrorAction SilentlyContinue

# /D= must come last and unquoted.
Invoke-Setup @('/S', "/D=$installDir")
$exes = @(Get-ChildItem $installDir -Filter '*.exe' -File | Select-Object -ExpandProperty Name)
Write-Host "Installed: $($exes -join ', ')"
$main = @($exes | Where-Object { @('tammad.exe', 'tamma.exe', 'uninstall.exe') -notcontains $_.ToLowerInvariant() })
Assert ($main.Count -eq 1) "one app exe in the install folder ($($main -join ', '))"
$appExe = Join-Path $installDir $main[0]
$expectedIcon = "$appExe,0"

& python $checker --ico $Ico $appExe (Join-Path $installDir 'tammad.exe') (Join-Path $installDir 'tamma.exe')
Assert ($LASTEXITCODE -eq 0) 'installed exes embed the app icon'

foreach ($lnk in @($startLnk, $desktopLnk)) {
  Assert (Test-Path $lnk) "install created $lnk"
  $sc = Get-Shortcut $lnk
  Assert ($sc.TargetPath -ieq $appExe) "$lnk starts $appExe (got $($sc.TargetPath))"
  Assert ($sc.IconLocation -ieq $expectedIcon) "$lnk shows the app exe's icon (got $($sc.IconLocation))"
}

# Simulate a shortcut whose cached icon is stale, and a same-named shortcut that is not ours.
$sc = Get-Shortcut $desktopLnk
$sc.IconLocation = "$env:SystemRoot\System32\shell32.dll,2"
$sc.Save()
$notepad = "$env:SystemRoot\System32\notepad.exe"
$foreignIcon = "$env:SystemRoot\System32\shell32.dll,5"
$sc = Get-Shortcut $startLnk
$sc.TargetPath = $notepad
$sc.IconLocation = $foreignIcon
$sc.Save()

Invoke-Setup @('/S', '/UPDATE', "/D=$installDir")
$sc = Get-Shortcut $desktopLnk
Assert ($sc.IconLocation -ieq $expectedIcon) "update repaired the desktop shortcut's icon (got $($sc.IconLocation))"
Assert ($sc.TargetPath -ieq $appExe) 'update kept the desktop shortcut target'
$sc = Get-Shortcut $startLnk
Assert ($sc.TargetPath -ieq $notepad) 'update left a shortcut for another program alone (target)'
Assert ($sc.IconLocation -ieq $foreignIcon) "update left a shortcut for another program alone (icon $($sc.IconLocation))"
Remove-Item $startLnk  # our own test shortcut; the uninstaller rightly ignores it

# `_?=` runs the uninstaller in place so it finishes before Start-Process returns.
$p = Start-Process -FilePath (Join-Path $installDir 'uninstall.exe') -ArgumentList @('/S', "_?=$installDir") -Wait -PassThru
Assert ($p.ExitCode -eq 0) 'uninstall succeeded'
Assert (-not (Test-Path $desktopLnk)) 'uninstall removed the desktop shortcut'
Assert (-not (Test-Path $appExe)) 'uninstall removed the app'

# ---- MSI -----------------------------------------------------------------------------------
foreach ($msi in $msis) {
  $log = Join-Path $env:RUNNER_TEMP "$($msi.BaseName)-install.log"
  Write-Host "> msiexec /i $($msi.Name) /qn"
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/i', "`"$($msi.FullName)`"", '/qn', '/l*v', "`"$log`"")
  if ($p.ExitCode -ne 0) { Get-Content $log -Tail 60 | Out-Host; throw "msiexec /i exited with $($p.ExitCode)" }
  $text = Get-Content $log -Raw
  Assert ($text -match 'Doing action: TammaRefreshShellIcons') 'MSI install ran TammaRefreshShellIcons'

  # Run the action's command line the way Windows Installer formats it, and require success:
  # Return="ignore" would hide a quoting mistake from the install itself.
  $installer = New-Object -ComObject WindowsInstaller.Installer
  $db = $installer.GetType().InvokeMember('OpenDatabase', 'InvokeMethod', $null, $installer, @($msi.FullName, 0))
  $view = $db.GetType().InvokeMember('OpenView', 'InvokeMethod', $null, $db, @("SELECT ``Target`` FROM ``CustomAction`` WHERE ``Action``='TammaRefreshShellIcons'"))
  $view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null) | Out-Null
  $record = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
  Assert ($null -ne $record) 'MSI has the TammaRefreshShellIcons action'
  $target = $record.GetType().InvokeMember('StringData', 'GetProperty', $null, $record, 1)
  $view.GetType().InvokeMember('Close', 'InvokeMethod', $null, $view, $null) | Out-Null
  $systemFolder = [Environment]::GetFolderPath('SystemX86') + '\'
  $command = $target.Replace('[SystemFolder]', $systemFolder).Replace('[\[]', '[').Replace('[\]]', ']')
  Assert ($command -notmatch '\[(SystemFolder|\\)') 'every MSI escape in the command was formatted'
  Write-Host "> $command"
  if ($command -notmatch '^"([^"]+)"\s+(.*)$') { throw "unexpected command line: $command" }
  $p = Start-Process -FilePath $Matches[1] -ArgumentList $Matches[2] -Wait -PassThru -NoNewWindow
  Assert ($p.ExitCode -eq 0) "the refresh command ran cleanly (exit $($p.ExitCode))"

  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/x', "`"$($msi.FullName)`"", '/qn')
  Assert ($p.ExitCode -eq 0) 'MSI uninstall succeeded'
}
Write-Host 'Installer icon refresh works.'
