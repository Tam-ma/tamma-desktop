; NSIS installer hooks for Tamma Desktop (`bundle.windows.nsis.installerHooks`).
;
; Tamma Desktop starts its background service (`tammad.exe`, installed next to the app) as a
; detached process, and `tamma daemon start` from the bundled command-line tool runs
; `tamma.exe daemon run` the same way. Closing the app during an install or uninstall stops
; neither, and a running exe keeps its file locked. So without these hooks an uninstall leaves
; the service running and its files behind, and installing over an existing copy cannot
; replace them.
;
; Both hooks run before any file is copied or removed. They close the app first (the same check
; Tauri's template runs right after the hook, so the app cannot start the service again), then
; run stop-tamma-processes.ps1, which stops only `tammad.exe` / `tamma.exe` processes running
; from this install folder: cleanly first, then by force. Anything run from another folder is
; never touched. The person's data (`~/.tamma` or `TAMMA_HOME`) is never removed here.

; Captured at include time: inside a macro, __FILEDIR__ would be the generated installer's folder.
!define TAMMA_HOOKS_DIR "${__FILEDIR__}"

; The script is run from a script block rather than `-File`, so a machine policy that only allows
; signed script files does not block it. It is time-bounded itself (about 40 s at worst); the
; nsExec timeouts are a backstop. `$$` is NSIS's escape for a literal `$`.
!define TAMMA_POWERSHELL `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "& ([scriptblock]::Create([IO.File]::ReadAllText($$env:TAMMA_STOP_SCRIPT)))"`

!macro TAMMA_STOP_APP_AND_SERVICE
  ; Close the app first so it cannot start the service again while we stop it.
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  DetailPrint "Stopping Tamma's background service..."
  InitPluginsDir
  File "/oname=$PLUGINSDIR\stop-tamma-processes.ps1" "${TAMMA_HOOKS_DIR}\stop-tamma-processes.ps1"
  System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_INSTDIR", t "$INSTDIR")'
  System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_STOP_SCRIPT", t "$PLUGINSDIR\stop-tamma-processes.ps1")'
  ; nsExec runs it without a console window.
  nsExec::Exec /TIMEOUT=45000 `${TAMMA_POWERSHELL}`
  Pop $0
  ${If} $0 == "timeout"
    ; PowerShell itself got stuck: one more pass that skips the clean stop and only force-stops.
    System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_STOP_FORCE_ONLY", t "1")'
    nsExec::Exec /TIMEOUT=20000 `${TAMMA_POWERSHELL}`
    Pop $0
    System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_STOP_FORCE_ONLY", p 0)'
  ${EndIf}
  ; The result is otherwise ignored on purpose: the installer still reports any file it cannot
  ; replace.
  System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_INSTDIR", p 0)'
  System::Call 'Kernel32::SetEnvironmentVariable(t "TAMMA_STOP_SCRIPT", p 0)'
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro TAMMA_STOP_APP_AND_SERVICE
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro TAMMA_STOP_APP_AND_SERVICE
!macroend
