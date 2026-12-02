; NSIS installer hooks for Tamma Desktop (`bundle.windows.nsis.installerHooks`).
;
; Tamma Desktop starts its background service (`tammad.exe`, installed next to the app) as a
; detached process. Closing the app during an install or uninstall does not stop it, and the
; running `tammad.exe` keeps its file locked. So without these hooks an uninstall leaves the
; service running and its file behind, and installing over an existing copy cannot replace it.
;
; Both hooks run before any file is copied or removed. They close the app first (the same check
; Tauri's template runs right after the hook, so the app cannot start the service again), then
; stop only service processes running from this install folder. A service started from the
; command line out of another folder is never touched. The person's data (`~/.tamma` or
; `TAMMA_HOME`) is never removed here.

; Hidden PowerShell that stops service processes whose executable is inside $INSTDIR
; (passed in the TAMMA_INSTDIR environment variable, so no path is quoted into the script).
; If the service published for this person's home is one of them, it is first asked to stop
; and given up to 20 seconds to finish writing; anything from this folder still running is
; then ended. `$$` is NSIS's escape for a literal `$`. The script must not contain a double
; quote (it is passed as one quoted command-line argument) or a backtick (the NSIS delimiter).
!define TAMMA_STOP_SERVICE_PS "\
$$d=$$env:TAMMA_INSTDIR.TrimEnd('\')+'\';$$x=$$d+'tammad.exe';\
function M{@(Get-CimInstance Win32_Process -EA 0|?{$$_.Name -eq 'tammad.exe' -and $$_.ExecutablePath -and $$_.ExecutablePath.StartsWith($$d,[StringComparison]::OrdinalIgnoreCase)})};\
$$p=M;\
if($$p.Count -and (Test-Path -LiteralPath $$x)){try{\
$$s=(& $$x status 2>$$null|Out-String|ConvertFrom-Json);\
if($$p.ProcessId -contains [int]$$s.pid){& $$x stop *>$$null;$$t=(Get-Date).AddSeconds(20);\
while((M).Count -and (Get-Date) -lt $$t){Start-Sleep -Milliseconds 250}}}catch{}};\
M|%{Stop-Process -Id $$_.ProcessId -Force -EA 0}"

!macro TAMMA_STOP_APP_AND_SERVICE
  ; Close the app first so it cannot start the service again while we stop it.
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  DetailPrint "Stopping Tamma's background service..."
  System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_INSTDIR", t "$INSTDIR")'
  ; nsExec runs it without a console window; the result is ignored on purpose, since the
  ; installer still reports any file it cannot replace.
  ; Backtick-quoted because the script contains single quotes.
  nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -Command "${TAMMA_STOP_SERVICE_PS}"`
  Pop $0
  System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_INSTDIR", p 0)'
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro TAMMA_STOP_APP_AND_SERVICE
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro TAMMA_STOP_APP_AND_SERVICE
!macroend
