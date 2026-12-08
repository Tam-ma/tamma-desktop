# Stops Tamma processes (tammad.exe, tamma.exe) running from one install folder, so Windows setup
# can replace or remove their files. Run hidden by installer-hooks.nsh; nothing here is shown to
# the person. Inputs come from environment variables so no path is quoted into a command line:
#   TAMMA_INSTDIR          the install folder (required; the script does nothing without it)
#   TAMMA_STOP_FORCE_ONLY  "1" skips the clean stop (the installer's retry after a timeout)
#
# Only processes whose executable is inside TAMMA_INSTDIR are touched, so a service or CLI run
# from any other folder is never stopped. Every step is time-bounded and the force-stop always
# runs last, so a wedged service cannot hang the installer.

$ErrorActionPreference = 'SilentlyContinue'

$dir = $env:TAMMA_INSTDIR
if (-not $dir) { exit 0 }
$dir = $dir.TrimEnd('\') + '\'
$deadline = (Get-Date).AddSeconds(25)

function Get-InstalledTammaProcess {
  @(Get-CimInstance Win32_Process -Filter "Name='tammad.exe' OR Name='tamma.exe'" -OperationTimeoutSec 10 |
      Where-Object {
        $_.ExecutablePath -and $_.ExecutablePath.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase)
      })
}

# Runs `$exe $arguments` without a window and returns its stdout, or $null if it does not finish
# within $ms milliseconds (it is killed then). The service CLI has no connect or reply timeout.
function Invoke-Bounded([string]$exe, [string]$arguments, [int]$ms) {
  $info = New-Object System.Diagnostics.ProcessStartInfo $exe, $arguments
  $info.UseShellExecute = $false
  $info.CreateNoWindow = $true
  $info.RedirectStandardOutput = $true
  $proc = [System.Diagnostics.Process]::Start($info)
  if (-not $proc) { return $null }
  $out = $proc.StandardOutput.ReadToEndAsync()
  if (-not $proc.WaitForExit($ms)) {
    try { $proc.Kill() } catch {}
    return $null
  }
  $out.Result
}

$found = Get-InstalledTammaProcess
if ($found.Count -eq 0) { exit 0 }

# Clean stop: if the service published for this person's home runs from this folder (as
# tammad.exe, or as `tamma.exe daemon run`), ask it to stop and let it finish writing.
$service = $dir + 'tammad.exe'
if ($env:TAMMA_STOP_FORCE_ONLY -ne '1' -and (Test-Path -LiteralPath $service)) {
  try {
    $status = Invoke-Bounded $service 'status' 5000 | ConvertFrom-Json
    $servicePid = [int]$status.pid
    if ($servicePid -and ($found.ProcessId -contains $servicePid)) {
      [void](Invoke-Bounded $service 'stop' 5000)
      while ((Get-Process -Id $servicePid) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
      }
    }
  } catch {}
}

# Force-stop anything from this folder that is still running.
Get-InstalledTammaProcess | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
exit 0
