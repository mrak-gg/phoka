; Built by build-windows.sh, which passes VERSION.
Unicode true
!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh
!include x64.nsh
!include WinVer.nsh

Name "Phoka"
OutFile "dist\Phoka-Setup-${VERSION}.exe"
InstallDir "$PROGRAMFILES64\Phoka"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
VIProductVersion "${VERSION}.0"
VIAddVersionKey ProductName "Phoka"
VIAddVersionKey FileDescription "Phoka Setup"
VIAddVersionKey FileVersion "${VERSION}"
VIAddVersionKey LegalCopyright ""

!define MUI_ICON "desktop\phoka\icon.ico"
!define MUI_UNICON "desktop\phoka\icon.ico"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\Phoka"
; Same as CLSID in desktop/frame/src/lib.rs.
!define CAMERA "Software\Classes\CLSID\{6F1C2A7E-93D4-4B58-A0E6-2D7B1C94F35A}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION Launch
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Through Explorer, so Phoka does not inherit the installer's admin rights.
Function Launch
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\phoka.exe"'
FunctionEnd

; Phoka holds this event while it runs (OnlyCopy in windows_app.rs); in the tray it has no window to look for.
; Settings are saved as they change, so nothing is lost.
!macro CloseRunning
  System::Call 'kernel32::OpenEventW(i 0x100000, i 0, w "Local\Phoka-show") p .r0'
  ${If} $0 P<> 0
    System::Call 'kernel32::CloseHandle(p r0)'
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "Phoka is running and will be closed." /SD IDOK IDOK +2
    Abort
    nsExec::Exec 'taskkill /F /IM phoka.exe'
    Pop $0
    Sleep 1000
  ${EndIf}
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastBuild} 22000
    MessageBox MB_OK|MB_ICONSTOP "Phoka needs Windows 11." /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

Section
  SetRegView 64
  SetShellVarContext all
  !insertmacro CloseRunning
  SetOutPath $INSTDIR
  File "dist\phoka.exe"
  File "dist\phoka-check.exe"
  ExecWait '"$INSTDIR\phoka.exe" --register' $0
  ${If} $0 <> 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "The virtual camera could not be installed. Phoka will offer to try again when it starts." /SD IDOK
  ${EndIf}
  CreateShortcut "$SMPROGRAMS\Phoka.lnk" "$INSTDIR\phoka.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "${UNINSTALL}" DisplayName "Phoka"
  WriteRegStr HKLM "${UNINSTALL}" DisplayVersion "${VERSION}"
  WriteRegStr HKLM "${UNINSTALL}" DisplayIcon "$INSTDIR\phoka.exe"
  WriteRegStr HKLM "${UNINSTALL}" Publisher "Phoka"
  WriteRegStr HKLM "${UNINSTALL}" UninstallString '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL}" QuietUninstallString '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALL}" NoModify 1
  WriteRegDWORD HKLM "${UNINSTALL}" NoRepair 1
  ; Passed by update.rs. A silent install has no last page to start Phoka from.
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/relaunch" $1
  ${IfNot} ${Errors}
    Call Launch
  ${EndIf}
SectionEnd

Section Uninstall
  SetRegView 64
  SetShellVarContext all
  !insertmacro CloseRunning
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Phoka"
  DeleteRegKey HKLM "${CAMERA}"
  DeleteRegKey HKLM "${UNINSTALL}"
  Delete "$SMPROGRAMS\Phoka.lnk"
  Delete "$INSTDIR\phoka.exe"
  Delete "$INSTDIR\phoka-check.exe"
  ; Windows' camera service may still have it loaded.
  Delete /REBOOTOK "$INSTDIR\phoka_vcam_*.dll"
  Delete "$INSTDIR\uninstall.exe"
  RMDir /REBOOTOK "$INSTDIR"
SectionEnd
