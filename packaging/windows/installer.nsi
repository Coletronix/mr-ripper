; Installs for one user, so it needs no administrator.
; makensis -DVERSION=0.1.0 -DBIN=<folder with the programs> packaging/windows/installer.nsi
Unicode true
!include MUI2.nsh
Name "Mr. Ripper"
OutFile "..\..\dist\mr-ripper-${VERSION}-windows-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Mr. Ripper"
RequestExecutionLevel user
SetCompressor /SOLID lzma
!define MUI_ICON "..\..\assets\icon.ico"
!define MUI_UNICON "..\..\assets\icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\mr-ripper.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\MrRipper"

Section
  SetOutPath "$INSTDIR"
  File "${BIN}\mr-ripper.exe"
  File "${BIN}\mrrip.exe"
  File "..\..\LICENSE-MIT"
  File "..\..\LICENSE-APACHE"
  File "..\..\NOTICE.md"
  File "..\..\assets\fonts\IBMPlex-OFL.txt"
  File "..\..\assets\fonts\Phosphor-LICENSE.txt"
  CreateShortcut "$SMPROGRAMS\Mr. Ripper.lnk" "$INSTDIR\mr-ripper.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "Mr. Ripper"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\mr-ripper.exe"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\mr-ripper.exe"
  Delete "$INSTDIR\mrrip.exe"
  Delete "$INSTDIR\LICENSE-MIT"
  Delete "$INSTDIR\LICENSE-APACHE"
  Delete "$INSTDIR\NOTICE.md"
  Delete "$INSTDIR\IBMPlex-OFL.txt"
  Delete "$INSTDIR\Phosphor-LICENSE.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Mr. Ripper.lnk"
  DeleteRegKey HKCU "${UNINSTALL}"
SectionEnd
