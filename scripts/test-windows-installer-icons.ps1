# End-to-end test of the installers' icon refresh, for a throwaway Windows CI runner only: it
# installs, updates and uninstalls Tamma Desktop and edits that install's own shortcuts.
#
#   ./scripts/test-windows-installer-icons.ps1 -BundleDir <bundle> -OldDir <dir> -Ico <icon.ico>
#
# <bundle> holds nsis\*-setup.exe and msi\*.msi from this build. -OldDir holds an earlier
# release's TammaDesktop-windows-x64-setup.exe and .msi (v0.1.24, before the Neon C icon). For
# each installer it installs that release, installs this build over it the way an update does,
# and checks the shortcuts:
#   NSIS (the in-app updater's path): both shortcuts start the new app exe, use the explicit icon
#     `<app>.exe,0` (which embeds icon.ico) and carry the app ID (tauri.conf.json `identifier`,
#     which the app also sets for itself). An update leaves alone a same-named shortcut that
#     starts another program; uninstalling removes the shortcuts.
#   MSI: Windows Installer re-creates its shortcuts. The Start menu one uses the MSI's icon
#     (icon.ico itself) and carries the app ID; the desktop one starts the new app exe, whose
#     icon it shows.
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
$productName = [string]$conf.productName
$appId = [string]$conf.identifier
if (-not $productName -or -not $appId) { throw 'productName or identifier missing from tauri.conf.json' }
Write-Host "Product name: $productName; app ID: $appId"
$Ico = (Resolve-Path $Ico).Path
$BundleDir = (Resolve-Path $BundleDir).Path
$OldDir = (Resolve-Path $OldDir).Path
$newSetup = @(Get-ChildItem (Join-Path $BundleDir 'nsis') -Filter '*-setup.exe' -File)[0].FullName
$newMsi = @(Get-ChildItem (Join-Path $BundleDir 'msi') -Filter '*.msi' -File)[0].FullName
$oldSetup = Join-Path $OldDir 'TammaDesktop-windows-x64-setup.exe'
$oldMsi = Join-Path $OldDir 'TammaDesktop-windows-x64.msi'
$wsh = New-Object -ComObject WScript.Shell
$shellApp = New-Object -ComObject Shell.Application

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

function Get-LnkTarget([string]$lnk) { $wsh.CreateShortcut($lnk).TargetPath }
function Get-LnkIcon([string]$lnk) { $wsh.CreateShortcut($lnk).IconLocation }
# System.AppUserModel.ID through the shell's property system (the .lnk property handler).
function Get-LnkAppId([string]$lnk) {
  $item = $shellApp.Namespace((Split-Path $lnk -Parent)).ParseName((Split-Path $lnk -Leaf))
  [string]$item.ExtendedProperty('System.AppUserModel.ID')
}

function Show-Shortcuts([string[]]$folders) {
  foreach ($folder in $folders) {
    Write-Host "Shortcuts in ${folder}:"
    Get-ChildItem -LiteralPath $folder -Filter '*.lnk' -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
      Write-Host "  $($_.FullName)"
      Write-Host "    target: $(Get-LnkTarget $_.FullName)"
      Write-Host "    icon:   $(Get-LnkIcon $_.FullName)"
      Write-Host "    app ID: $(Get-LnkAppId $_.FullName)"
    }
  }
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

# Evidence for an uninstall that fails: what runs from the install folder, and what holds its
# exes. Tauri's uninstaller asks Restart Manager which processes use the app exe and stops
# (exit 2) when one of them cannot be closed. So this asks Restart Manager the same question,
# and also lists the volume's file system and Defender's state. Diagnostics only: never throws.
$rmHelper = @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class TammaRestartManager {
  [StructLayout(LayoutKind.Sequential)]
  struct RM_UNIQUE_PROCESS { public int dwProcessId; public System.Runtime.InteropServices.ComTypes.FILETIME ProcessStartTime; }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct RM_PROCESS_INFO {
    public RM_UNIQUE_PROCESS Process;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string strAppName;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string strServiceShortName;
    public int ApplicationType;
    public uint AppStatus;
    public uint TSSessionId;
    [MarshalAs(UnmanagedType.Bool)] public bool bRestartable;
  }
  [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
  static extern int RmStartSession(out uint session, int flags, StringBuilder key);
  [DllImport("rstrtmgr.dll")]
  static extern int RmEndSession(uint session);
  [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
  static extern int RmRegisterResources(uint session, uint nFiles, string[] files, uint nApps, IntPtr apps, uint nServices, string[] services);
  [DllImport("rstrtmgr.dll")]
  static extern int RmGetList(uint session, out uint needed, ref uint count, [In, Out] RM_PROCESS_INFO[] info, out uint rebootReasons);

  // One line per process Restart Manager says uses `file`, then its reboot reasons.
  public static string[] Users(string file) {
    var lines = new List<string>();
    uint session;
    int rc = RmStartSession(out session, 0, new StringBuilder(64));
    if (rc != 0) { lines.Add("RmStartSession failed: " + rc); return lines.ToArray(); }
    try {
      rc = RmRegisterResources(session, 1, new[] { file }, 0, IntPtr.Zero, 0, null);
      if (rc != 0) { lines.Add("RmRegisterResources failed: " + rc); return lines.ToArray(); }
      uint needed, count = 0, reasons;
      RM_PROCESS_INFO[] info = null;
      rc = RmGetList(session, out needed, ref count, null, out reasons);
      // ERROR_MORE_DATA: the list can grow between calls, so retry a few times.
      for (int attempt = 0; rc == 234 && attempt < 5; attempt++) {
        info = new RM_PROCESS_INFO[needed];
        count = needed;
        rc = RmGetList(session, out needed, ref count, info, out reasons);
      }
      if (rc != 0) { lines.Add("RmGetList failed: " + rc); return lines.ToArray(); }
      for (int i = 0; i < count; i++) {
        var p = info[i];
        lines.Add(string.Format("pid {0} '{1}' service '{2}' type {3} status {4} session {5} restartable {6}",
          p.Process.dwProcessId, p.strAppName, p.strServiceShortName, p.ApplicationType, p.AppStatus,
          p.TSSessionId, p.bRestartable));
      }
      lines.Add(string.Format("{0} process(es); reboot reasons 0x{1:x}", count, reasons));
    } finally { RmEndSession(session); }
    return lines.ToArray();
  }
}
'@
# Compiling the helper must never break the test: without it, the Restart Manager lines are skipped.
if (-not ('TammaRestartManager' -as [type])) {
  try { Add-Type -TypeDefinition $rmHelper } catch { Write-Host "(could not compile the Restart Manager helper: $_)" }
}
function Get-ExeUsers([string]$file) {
  if ('TammaRestartManager' -as [type]) { return [TammaRestartManager]::Users($file) }
  return @('Restart Manager helper unavailable')
}

function Show-InstallDirUsers([string]$folder, [string]$when) {
  try {
    Write-Host "Install folder users ${when}:"
    $prefix = $folder.TrimEnd('\') + '\'
    $running = @(Get-CimInstance Win32_Process | Where-Object {
        $_.ExecutablePath -and $_.ExecutablePath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) })
    Write-Host "  processes running from ${folder}: $($running.Count)"
    foreach ($p in $running) {
      Write-Host "    pid $($p.ProcessId) parent $($p.ParentProcessId) $($p.ExecutablePath) :: $($p.CommandLine)"
    }
    foreach ($exe in @(Get-ChildItem -LiteralPath $folder -Filter '*.exe' -File -ErrorAction SilentlyContinue)) {
      Write-Host "  Restart Manager, users of $($exe.Name):"
      foreach ($line in Get-ExeUsers $exe.FullName) {
        Write-Host "    $line"
        if ($line -match '^pid (\d+) ') {
          $proc = Get-CimInstance Win32_Process -Filter "ProcessId=$($Matches[1])" -ErrorAction SilentlyContinue
          if ($proc) { Write-Host "      parent $($proc.ParentProcessId) $($proc.ExecutablePath)" }
        }
      }
    }
  } catch {
    Write-Host "  (could not list the install folder's users: $_)"
  }
}

# After a failed uninstall: whoever held the app exe may let go within moments, so sample
# Restart Manager every 100 ms for a few seconds and print each change, with the process name.
function Watch-ExeUsers([string]$exe, [int]$seconds) {
  try {
    if (-not (Test-Path -LiteralPath $exe)) { return }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $last = $null
    while ($sw.Elapsed.TotalSeconds -lt $seconds) {
      $now = @(Get-ExeUsers $exe | ForEach-Object {
          if ($_ -match '^pid (\d+) ') {
            $p = Get-Process -Id $Matches[1] -ErrorAction SilentlyContinue
            "$_ [$(if ($p) { "$($p.ProcessName), session $($p.SessionId)" } else { 'exited' })]"
          } else { $_ } }) -join ' | '
      if ($now -ne $last) {
        Write-Host ('  +{0,5:n0} ms {1}: {2}' -f $sw.Elapsed.TotalMilliseconds, (Split-Path $exe -Leaf), $now)
        $last = $now
      }
      Start-Sleep -Milliseconds 100
    }
  } catch {
    Write-Host "  (could not watch $exe's users: $_)"
  }
}

function Show-VolumeAndDefender([string]$folder) {
  try {
    $drive = (Split-Path -Qualifier $folder).TrimEnd(':')
    $vol = Get-Volume -DriveLetter $drive
    Write-Host "Volume ${drive}: file system $($vol.FileSystem), type $($vol.FileSystemType)"
    $savedExit = $global:LASTEXITCODE
    & fsutil devdrv query "${drive}:" 2>&1 | ForEach-Object { Write-Host "  $_" }
    $global:LASTEXITCODE = $savedExit
  } catch {
    Write-Host "  (could not read the volume: $_)"
  }
  try {
    $mp = Get-MpComputerStatus -ErrorAction Stop
    Write-Host "Defender: antivirus $($mp.AntivirusEnabled), real-time $($mp.RealTimeProtectionEnabled), on-access $($mp.OnAccessProtectionEnabled), behavior $($mp.BehaviorMonitorEnabled)"
  } catch {
    Write-Host "  (could not read Defender's state: $_)"
  }
}

$userFolders = @([Environment]::GetFolderPath('Programs'), [Environment]::GetFolderPath('Desktop'))
$commonFolders = @([Environment]::GetFolderPath('CommonPrograms'), [Environment]::GetFolderPath('CommonDesktopDirectory'))

# ---- NSIS: v0.1.24, then this build as an update ------------------------------------------
Write-Host '::group::NSIS update from v0.1.24'
$installDir = Join-Path $env:RUNNER_TEMP 'TammaIconTest'
$startLnk = Join-Path ([Environment]::GetFolderPath('Programs')) "$productName.lnk"
$desktopLnk = Join-Path ([Environment]::GetFolderPath('Desktop')) "$productName.lnk"

# /D= must come last and unquoted.
Invoke-Program $oldSetup @('/S', "/D=$installDir")
Show-Shortcuts $userFolders
$oldExe = Get-AppExe $installDir
foreach ($lnk in @($startLnk, $desktopLnk)) { Assert (Test-Path -LiteralPath $lnk) "v0.1.24 created $lnk" }
# Tauri's own template set this ID on the old shortcut: it proves the reader works.
Assert ((Get-LnkAppId $startLnk) -ceq $appId) 'the v0.1.24 Start menu shortcut has the app ID (reader check)'
Assert (-not (Test-ExeIcon @($oldExe) -ExpectMismatch)) 'v0.1.24 does not embed the new icon (the test can tell them apart)'

# What the in-app updater runs, silent instead of passive.
Invoke-Program $newSetup @('/S', '/UPDATE', "/D=$installDir")
Show-Shortcuts $userFolders
$appExe = Assert-InstalledIcons $installDir
foreach ($lnk in @($startLnk, $desktopLnk)) {
  Assert ((Get-LnkTarget $lnk) -ieq $appExe) "$lnk starts $appExe"
  Assert ((Get-LnkIcon $lnk) -ieq "$appExe,0") "$lnk uses the icon $appExe,0"
  Assert ((Get-LnkAppId $lnk) -ceq $appId) "$lnk has the app ID $appId"
}

# A same-named shortcut that starts another program must survive an update untouched.
$notepad = "$env:SystemRoot\System32\notepad.exe"
$foreignIcon = "$env:SystemRoot\System32\shell32.dll,5"
$sc = $wsh.CreateShortcut($startLnk)
$sc.TargetPath = $notepad
$sc.IconLocation = $foreignIcon
$sc.Save()
Invoke-Program $newSetup @('/S', '/UPDATE', "/D=$installDir")
Assert ((Get-LnkTarget $startLnk) -ieq $notepad) 'an update leaves a shortcut for another program alone (target)'
Assert ((Get-LnkIcon $startLnk) -ieq $foreignIcon) 'an update leaves a shortcut for another program alone (icon)'
Remove-Item -LiteralPath $startLnk  # our own test shortcut; the uninstaller rightly ignores it
Assert ((Get-LnkIcon $desktopLnk) -ieq "$appExe,0") 'the desktop shortcut still uses the app icon'

# `_?=` runs the uninstaller in place so it finishes before Start-Process returns.
Show-VolumeAndDefender $installDir
Show-InstallDirUsers $installDir 'before uninstalling'
try {
  Invoke-Program (Join-Path $installDir 'uninstall.exe') @('/S', "_?=$installDir")
} catch {
  Watch-ExeUsers $appExe 5
  Show-InstallDirUsers $installDir 'after the uninstaller failed'
  throw
}
# Record what the uninstaller left before watching: a file held open with delete sharing is
# delete-pending and vanishes when its holder lets go, which must still fail the test.
$desktopLnkLeft = Test-Path -LiteralPath $desktopLnk
$appExeLeft = Test-Path -LiteralPath $appExe
if ($appExeLeft) {
  Watch-ExeUsers $appExe 5
  Show-InstallDirUsers $installDir 'after uninstalling (the app exe is still there)'
}
Assert (-not $desktopLnkLeft) 'uninstall removed the desktop shortcut'
Assert (-not $appExeLeft) 'uninstall removed the app'
Write-Host '::endgroup::'

# ---- MSI: v0.1.24, then this build (a major upgrade) ----------------------------------------
Write-Host '::group::MSI update from v0.1.24'
$msiStartLnk = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) "$productName\$productName.lnk"
$msiDesktopLnk = Join-Path ([Environment]::GetFolderPath('CommonDesktopDirectory')) "$productName.lnk"

Invoke-Msi @('/i', "`"$oldMsi`"", '/qn') (Join-Path $env:RUNNER_TEMP 'old-msi-install.log')
Show-Shortcuts $commonFolders
foreach ($lnk in @($msiStartLnk, $msiDesktopLnk)) { Assert (Test-Path -LiteralPath $lnk) "v0.1.24's MSI created $lnk" }

Invoke-Msi @('/i', "`"$newMsi`"", '/qn') (Join-Path $env:RUNNER_TEMP 'new-msi-install.log')
Show-Shortcuts $commonFolders
$appExe = Get-LnkTarget $msiStartLnk
$appExe = Assert-InstalledIcons (Split-Path $appExe -Parent)
Assert ((Get-LnkTarget $msiStartLnk) -ieq $appExe) "the Start menu shortcut starts $appExe"
Assert ((Get-LnkAppId $msiStartLnk) -ceq $appId) "the Start menu shortcut has the app ID $appId"
$iconFile = ((Get-LnkIcon $msiStartLnk) -replace ',-?\d+$', '')
Assert (Test-Path -LiteralPath $iconFile) "the Start menu shortcut's icon file exists ($iconFile)"
Assert ((Get-FileHash -LiteralPath $iconFile).Hash -eq (Get-FileHash -LiteralPath $Ico).Hash) "the Start menu shortcut's icon is icon.ico"
Assert ((Get-LnkTarget $msiDesktopLnk) -ieq $appExe) "the desktop shortcut starts $appExe (whose icon is checked above)"

Invoke-Msi @('/x', "`"$newMsi`"", '/qn') (Join-Path $env:RUNNER_TEMP 'new-msi-uninstall.log')
Assert (-not (Test-Path -LiteralPath $msiStartLnk)) 'MSI uninstall removed the Start menu shortcut'
Write-Host '::endgroup::'

Write-Host 'Installer icons work after an update from v0.1.24.'
