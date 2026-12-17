Unicode true
RequestExecutionLevel user
Name "Ferron IDE ${VERSION}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\Ferron"
Icon "ferron.ico"
UninstallIcon "ferron.ico"
!include "MUI2.nsh"
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ferron"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Russian"

!macro CheckRunning PREFIX
Function ${PREFIX}.onInit
  System::Call 'kernel32::OpenMutexW(i 0x100000, i 0, w "io.github.aprazdnikov.Ferron-Instance-Mutex") p.r0'
  StrCmp $0 0 done
    System::Call 'kernel32::CloseHandle(p r0)'
    MessageBox MB_OK|MB_ICONSTOP "Close Ferron IDE and retry." /SD IDOK
    Abort
  done:
FunctionEnd
!macroend
!insertmacro CheckRunning ""
!insertmacro CheckRunning "un"

Section
  SetOutPath "$INSTDIR"
  File "/oname=Ferron.exe" "${BIN}\ferron.exe"
  File "${BIN}\conpty.dll"
  Delete "$INSTDIR\OpenConsole.exe"
  SetOutPath "$INSTDIR\x64"
  File "${BIN}\OpenConsole.exe"
  SetOutPath "$INSTDIR"
  File "${BIN}\NOTICE.md"
  File "..\..\LICENSE-GPL"
  File "..\..\LICENSE-APACHE"
  File "..\..\assets\licenses.md"
  File "..\..\assets\updater-licenses.md"
  SetOutPath "$INSTDIR\bin"
  File "/oname=ferron.exe" "${BIN}\cli.exe"
  File "${BIN}\ferron-update.exe"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Ferron IDE.lnk" "$INSTDIR\Ferron.exe"
  CreateShortcut "$SMPROGRAMS\Update Ferron IDE.lnk" "$INSTDIR\bin\ferron.exe" "--update"
  WriteRegStr HKCU "${KEY}" "DisplayName" "Ferron IDE"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\Ferron.exe"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd

Section "Uninstall"
  Delete "$SMPROGRAMS\Ferron IDE.lnk"
  Delete "$SMPROGRAMS\Update Ferron IDE.lnk"
  DeleteRegKey HKCU "${KEY}"
  Delete "$INSTDIR\bin\ferron.exe"
  Delete "$INSTDIR\bin\ferron-update.exe"
  RMDir "$INSTDIR\bin"
  Delete "$INSTDIR\Ferron.exe"
  Delete "$INSTDIR\conpty.dll"
  Delete "$INSTDIR\x64\OpenConsole.exe"
  RMDir "$INSTDIR\x64"
  Delete "$INSTDIR\NOTICE.md"
  Delete "$INSTDIR\LICENSE-GPL"
  Delete "$INSTDIR\LICENSE-APACHE"
  Delete "$INSTDIR\licenses.md"
  Delete "$INSTDIR\updater-licenses.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
