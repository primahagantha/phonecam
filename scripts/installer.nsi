; PhoneCam NSIS Installer Script
; Modern UI 2
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

Name "PhoneCam"
OutFile "..\dist\installer\PhoneCam-Setup-1.6.4.exe"
InstallDir "$PROGRAMFILES64\PhoneCam"
InstallDirRegKey HKLM "Software\PhoneCam" "Install_Dir"
RequestExecutionLevel admin

; UI Configuration
!define MUI_ABORTWARNING
!define MUI_ICON "..\dist\unpacked\icon.ico"
!define MUI_UNICON "..\dist\unpacked\icon.ico"

; Pages
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\phonecam.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch PhoneCam"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Section "PhoneCam Core (required)" SecCore
  SectionIn RO
  SetRegView 64

  ; Kill any running phonecam instances before installing
  DetailPrint "Checking for running instances..."
  nsExec::Exec 'taskkill /F /IM phonecam.exe'

  ; Remove any pre-v1.6.4 shared-memory file/ACL so --register recreates it with tightened ACLs (no AU read)
  Delete "$COMMONPROGRAMDATA\PhoneCam\framebuffer-v2.bin"

  SetOutPath "$INSTDIR"

  ; Install unpacked binaries and resources (Windows 10 1809+ DirectShow & Windows 11 Media Foundation)
  File "..\dist\unpacked\phonecam.exe"
  File "..\dist\unpacked\PhoneCamVirtualCamera.dll"
  File "..\dist\unpacked\PhoneCamDirectShowCam.dll"
  File "..\dist\unpacked\phonecam-vcam-register.exe"
  File "..\dist\unpacked\adb.exe"
  File "..\dist\unpacked\AdbWinApi.dll"
  File "..\dist\unpacked\AdbWinUsbApi.dll"
  File "..\dist\unpacked\icon.ico"
  File "..\dist\unpacked\PhoneCam.apk"

  ; Install local offline AI vision models and ONNX Runtime DirectML (if staged)
  SetOutPath "$INSTDIR\models"
  File /nonfatal "..\dist\unpacked\models\*.*"
  SetOutPath "$INSTDIR"

  ; Register Virtual Camera (auto-selects Media Foundation on Win11, DirectShow on Win10 1809+)
  DetailPrint "Registering PhoneCam virtual camera..."
  nsExec::ExecToLog '"$INSTDIR\phonecam-vcam-register.exe" --register'
  Pop $0
  ${If} $0 != 0
    DetailPrint "Warning: virtual camera registration exited with code $0. You can retry with phonecam-vcam-register.exe --register."
  ${EndIf}

  ; Configure Windows Defender Firewall rules for Wi-Fi pairing & streaming
  DetailPrint "Configuring Windows Defender Firewall rules..."
  nsExec::Exec 'netsh advfirewall firewall delete rule name="PhoneCam TCP"'
  nsExec::Exec 'netsh advfirewall firewall delete rule name="PhoneCam UDP"'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="PhoneCam TCP" dir=in action=allow program="$INSTDIR\phonecam.exe" protocol=TCP localport=48721 profile=private'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="PhoneCam UDP" dir=in action=allow program="$INSTDIR\phonecam.exe" protocol=UDP localport=48720 profile=private'

  ; Write installation path into registry
  WriteRegStr HKLM "Software\PhoneCam" "Install_Dir" "$INSTDIR"

  ; Write uninstaller and Add/Remove Programs entry
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "DisplayName" "PhoneCam"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "DisplayVersion" "1.6.4"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "Publisher" "PhoneCam"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "DisplayIcon" "$INSTDIR\icon.ico"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "NoRepair" 1
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Shortcuts
  CreateDirectory "$SMPROGRAMS\PhoneCam"
  CreateShortcut "$SMPROGRAMS\PhoneCam\PhoneCam.lnk" "$INSTDIR\phonecam.exe" "" "$INSTDIR\icon.ico" 0
  CreateShortcut "$SMPROGRAMS\PhoneCam\Uninstall PhoneCam.lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\icon.ico" 0
  CreateShortcut "$DESKTOP\PhoneCam.lnk" "$INSTDIR\phonecam.exe" "" "$INSTDIR\icon.ico" 0

SectionEnd

Section "Uninstall"
  SetRegView 64
  ; Stop running phonecam
  nsExec::Exec 'taskkill /F /IM phonecam.exe'

  ; Unregister Virtual Camera
  DetailPrint "Unregistering PhoneCam virtual camera..."
  nsExec::ExecToLog '"$INSTDIR\phonecam-vcam-register.exe" --unregister'

  ; Remove Windows Defender Firewall rules
  DetailPrint "Removing Windows Defender Firewall rules..."
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="PhoneCam TCP"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="PhoneCam UDP"'

  ; Remove shortcuts
  Delete "$DESKTOP\PhoneCam.lnk"
  Delete "$SMPROGRAMS\PhoneCam\PhoneCam.lnk"
  Delete "$SMPROGRAMS\PhoneCam\Uninstall PhoneCam.lnk"
  RMDir "$SMPROGRAMS\PhoneCam"

  ; Remove optional local AI vision models, checksum sidecars & ONNX Runtime
  Delete "$INSTDIR\models\*.onnx"
  Delete "$INSTDIR\models\*.sha256"
  Delete "$INSTDIR\models\onnxruntime*.dll"
  RMDir /r "$INSTDIR\models"

  ; Remove shared-memory framebus backing file & ProgramData directory
  DetailPrint "Cleaning $COMMONPROGRAMDATA\PhoneCam framebus..."
  Delete "$COMMONPROGRAMDATA\PhoneCam\framebuffer-v2.bin"
  RMDir /r "$COMMONPROGRAMDATA\PhoneCam"

  ; Remove installed files
  Delete "$INSTDIR\phonecam.exe"
  Delete "$INSTDIR\PhoneCamVirtualCamera.dll"
  Delete "$INSTDIR\PhoneCamDirectShowCam.dll"
  Delete "$INSTDIR\phonecam-vcam-register.exe"
  Delete "$INSTDIR\adb.exe"
  Delete "$INSTDIR\AdbWinApi.dll"
  Delete "$INSTDIR\AdbWinUsbApi.dll"
  Delete "$INSTDIR\icon.ico"
  Delete "$INSTDIR\PhoneCam.apk"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ; Clean registry
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam"
  DeleteRegKey HKLM "Software\PhoneCam"
SectionEnd
