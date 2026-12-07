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
  ; Take Tamma's pre-commit secret check out of the person's projects before its `tamma.exe`
  ; goes. Only what Tamma added is removed: a hook file Tamma created and still unchanged, or
  ; Tamma's marked block in the person's own hook. Their settings stay, so an update that runs
  ; this puts the hooks back when Tamma opens the projects again. A failure never stops the
  ; uninstall (the hook fails open once `tamma.exe` is gone).
  ${If} ${FileExists} "$INSTDIR\tamma.exe"
    DetailPrint "Removing Tamma's pre-commit hooks from your projects..."
    nsExec::Exec /TIMEOUT=30000 '"$INSTDIR\tamma.exe" hooks remove --all'
    Pop $0
  ${EndIf}
!macroend

; ---------------------------------------------------------------------------------------------
; After install: make Windows show the current icon.
;
; Windows caches a program's icon by its path. An update replaces the exe in place, and an
; update with `/UPDATE` (what the in-app updater runs) does not re-create the shortcuts, so the
; Start menu and desktop shortcuts, taskbar pins and Explorer kept showing the icon cached at
; first install. NSIS_HOOK_POSTINSTALL re-creates this installer's own shortcuts with an explicit
; icon, `$INSTDIR\<app>.exe,0`, and the AppUserModelID the app sets for itself at startup (the
; bundle identifier, as Tauri's template sets it), then tells the shell the exe and its icons
; changed. The desktop shortcut that the Finish page's checkbox creates comes later, so
; .onGUIEnd gives it the same icon (Tauri has already given it the app ID).
;
; Only the shortcuts Tauri's installer creates are touched: `<product>.lnk` in the Start menu
; and on the desktop, only when it is a plain file (not a folder, symlink or other reparse
; point), and only when it already starts this install's app exe. Taskbar pins belong to
; Windows and are never edited: the notifications refresh them. Paths go to System::Call on
; the stack, never inside its format string.

!define TAMMA_SHCNE_UPDATEITEM 0x00002000
!define TAMMA_SHCNE_ASSOCCHANGED 0x08000000
!define TAMMA_SHCNF_IDLIST 0x0000
!define TAMMA_SHCNF_PATHW 0x0005
!define TAMMA_FILE_ATTRIBUTE_DIRECTORY_OR_REPARSE 0x410
!define TAMMA_STGM_READWRITE 2

; Set by NSIS_HOOK_POSTINSTALL for .onGUIEnd, which is compiled before Tauri's defines exist.
Var TammaAppExe
Var TammaDesktopLnk

; $0 = 1 when `path` is an existing plain file: not a folder, not a symlink or other reparse
; point. Uses $0 and $1.
!macro TAMMA_IS_PLAIN_FILE path
  StrCpy $0 0
  Push "${path}"
  System::Call 'Kernel32::GetFileAttributesW(w s) i .r1'
  ${If} $1 <> -1 ; INVALID_FILE_ATTRIBUTES
    IntOp $1 $1 & ${TAMMA_FILE_ATTRIBUTE_DIRECTORY_OR_REPARSE}
    ${If} $1 = 0
      StrCpy $0 1
    ${EndIf}
  ${EndIf}
!macroend

!macro TAMMA_NOTIFY_UPDATED path
  Push "${path}"
  System::Call 'Shell32::SHChangeNotify(i ${TAMMA_SHCNE_UPDATEITEM}, i ${TAMMA_SHCNF_PATHW}, w s, p 0)'
!macroend

; Re-creates one of this installer's shortcuts with the explicit icon and the app ID. Each
; shortcut is handled on its own: a failure is logged and the next one still runs.
; Uses $0-$3 (as Tauri's own IsShortcutTarget does).
!macro TAMMA_RECREATE_SHORTCUT shortcut
  !insertmacro TAMMA_IS_PLAIN_FILE "${shortcut}"
  ${If} $0 = 1
    !insertmacro IsShortcutTarget "${shortcut}" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      DetailPrint "Re-creating ${shortcut}"
      ; CreateShortcut uses the output folder as the shortcut's working folder.
      SetOutPath "$INSTDIR"
      ClearErrors
      CreateShortcut "${shortcut}" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
      ${If} ${Errors}
        DetailPrint "Could not re-create ${shortcut}"
        ClearErrors
      ${Else}
        !insertmacro SetLnkAppUserModelId "${shortcut}"
        !insertmacro TAMMA_NOTIFY_UPDATED "${shortcut}"
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  StrCpy $TammaAppExe "$INSTDIR\${MAINBINARYNAME}.exe"
  StrCpy $TammaDesktopLnk "$DESKTOP\${PRODUCTNAME}.lnk"

  ; The same shortcut paths Tauri's CreateOrUpdateStartMenuShortcut and
  ; CreateOrUpdateDesktopShortcut use.
  !if "${STARTMENUFOLDER}" != ""
    ${If} $AppStartMenuFolder != ""
      !insertmacro TAMMA_RECREATE_SHORTCUT "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
    ${EndIf}
  !endif
  !insertmacro TAMMA_RECREATE_SHORTCUT "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  !insertmacro TAMMA_RECREATE_SHORTCUT "$DESKTOP\${PRODUCTNAME}.lnk"

  DetailPrint "Refreshing Tamma's icon in Windows..."
  !insertmacro TAMMA_NOTIFY_UPDATED "$INSTDIR\${MAINBINARYNAME}.exe"
  ; Makes Explorer drop the icons it has cached, so taskbar pins pick up the new one.
  System::Call 'Shell32::SHChangeNotify(i ${TAMMA_SHCNE_ASSOCCHANGED}, i ${TAMMA_SHCNF_IDLIST}, p 0, p 0)'
!macroend

; After the GUI closes (never in a silent install): the Finish page's "Create desktop shortcut"
; checkbox runs Tauri's CreateOrUpdateDesktopShortcut after NSIS_HOOK_POSTINSTALL, so that
; shortcut gets its explicit icon here. It already has the app ID (Tauri sets it), so the
; shortcut is updated in place rather than re-created.
Function .onGUIEnd
  ${If} $TammaAppExe == ""
    Return ; nothing was installed
  ${EndIf}
  !insertmacro TAMMA_IS_PLAIN_FILE $TammaDesktopLnk
  ${If} $0 <> 1
    Return
  ${EndIf}
  !insertmacro IsShortcutTarget $TammaDesktopLnk $TammaAppExe
  Pop $0
  ${If} $0 <> 1
    Return
  ${EndIf}
  ; IShellLinkW (vtable 17 SetIconLocation) and IPersistFile (5 Load, 6 Save), as in Win\COM.nsh.
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
  ${If} $0 P<> 0
    ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
    ${If} $1 P<> 0
      Push $TammaDesktopLnk
      System::Call '$1->5(w s, i ${TAMMA_STGM_READWRITE}) i .r2'
      ; Never save a shortcut that did not load: that would write an empty one.
      ${If} $2 = 0
        Push $TammaAppExe
        System::Call '$0->17(w s, i 0) i'
        Push $TammaDesktopLnk
        System::Call '$1->6(w s, i 1) i'
        !insertmacro TAMMA_NOTIFY_UPDATED $TammaDesktopLnk
        System::Call 'Shell32::SHChangeNotify(i ${TAMMA_SHCNE_ASSOCCHANGED}, i ${TAMMA_SHCNF_IDLIST}, p 0, p 0)'
      ${EndIf}
      ${IUnknown::Release} $1 ""
    ${EndIf}
    ${IUnknown::Release} $0 ""
  ${EndIf}
FunctionEnd
