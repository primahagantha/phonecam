; CamWisp NSIS Installer Script
; Modern UI 2
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

Name "CamWisp"
OutFile "..\dist\installer\PhoneCam-Setup-1.6.6.exe"
InstallDir "$PROGRAMFILES64\PhoneCam"
InstallDirRegKey HKLM "Software\PhoneCam" "Install_Dir"
RequestExecutionLevel admin

; UI Configuration
!define MUI_ABORTWARNING
!define MUI_ICON "..\assets\camwisp.ico"
!define MUI_UNICON "..\assets\camwisp.ico"

!define MUI_WELCOMEFINISHPAGE_BITMAP "..\assets\setup-welcome.bmp"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP "..\assets\setup-header.bmp"
!define MUI_WELCOMEPAGE_TITLE "Set up CamWisp"
!define MUI_WELCOMEPAGE_TEXT "Use your phone or webcam in video calls.$\r$\n$\r$\nSetup installs the desktop app and CamWisp Camera. Choose USB tools only if you plan to connect an Android phone by cable.$\r$\n$\r$\nQuit CamWisp from the system tray before continuing."
!define MUI_COMPONENTSPAGE_TEXT_TOP "Choose how you want to connect. Wi-Fi and Windows webcam input are included."
!define MUI_FINISHPAGE_TITLE "CamWisp is installed"
!define MUI_FINISHPAGE_TEXT "Open CamWisp and choose a camera. Once video starts, select CamWisp Camera in your call.$\r$\n$\r$\nYou can change your input at any time."
!define MUI_FINISHPAGE_RUN_NOTCHECKED
; Pages
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\camwisp.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch CamWisp"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Section "CamWisp Core (required)" SecCore
  SectionIn RO
  SetRegView 64

  DetailPrint "Phone input requires Android 10 or later. Windows webcam input works without a phone."
  ; Preserve the user's live session if either version is running.
  check_running:
  FindWindow $0 "PhoneCamTrayWindow"
  ${If} $0 != 0
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Quit CamWisp from the system tray, then choose Retry. Setup will leave your current session running until you quit." /SD IDCANCEL IDRETRY check_running
    Abort
  ${EndIf}

  ; Remove any pre-v1.6.4 shared-memory file/ACL so the unelevated publisher creates the owner-only mapping
  Delete "$COMMONPROGRAMDATA\PhoneCam\framebuffer-v2.bin"

  SetOutPath "$INSTDIR"

  ; Install unpacked binaries and resources (Windows 10 1809+ DirectShow & Windows 11 Media Foundation)
  File "..\dist\unpacked\camwisp.exe"
  File "..\dist\unpacked\PhoneCamVirtualCamera.dll"
  File "..\dist\unpacked\PhoneCamDirectShowCam.dll"
  File "..\dist\unpacked\phonecam-vcam-register.exe"
  File "..\assets\camwisp.ico"
  File "..\dist\unpacked\PhoneCam.apk"

  ; Install local offline AI vision models and ONNX Runtime DirectML (if staged)
  SetOutPath "$INSTDIR\models"
  File /nonfatal "..\dist\unpacked\models\*.*"
  SetOutPath "$INSTDIR"

  ; Register Virtual Camera (auto-selects Media Foundation on Win11, DirectShow on Win10 1809+)
  DetailPrint "Registering CamWisp virtual camera..."
  nsExec::ExecToLog '"$INSTDIR\phonecam-vcam-register.exe" --register'
  Pop $0
  ${If} $0 != 0
    DetailPrint "Warning: virtual camera registration exited with code $0. You can retry with phonecam-vcam-register.exe --register."
  ${EndIf}

  ; Configure Windows Defender Firewall rules for Wi-Fi pairing & streaming
  DetailPrint "Configuring Windows Defender Firewall rules..."
  nsExec::Exec 'netsh advfirewall firewall delete rule name="PhoneCam TCP"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall delete rule name="CamWisp TCP"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall delete rule name="PhoneCam UDP"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall delete rule name="CamWisp UDP"'
  Pop $0
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="CamWisp TCP" dir=in action=allow program="$INSTDIR\camwisp.exe" protocol=TCP localport=48721 remoteip=localsubnet profile=private'
  Pop $0
  ${If} $0 != 0
    DetailPrint "Warning: failed to add CamWisp TCP firewall rule (exit $0)."
  ${EndIf}
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="CamWisp UDP" dir=in action=allow program="$INSTDIR\camwisp.exe" protocol=UDP localport=48720 remoteip=localsubnet profile=private'
  Pop $0
  ${If} $0 != 0
    DetailPrint "Warning: failed to add CamWisp UDP firewall rule (exit $0)."
  ${EndIf}

  ; Write installation path into registry
  WriteRegStr HKLM "Software\PhoneCam" "Install_Dir" "$INSTDIR"

  ; Write uninstaller and Add/Remove Programs entry
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "DisplayName" "CamWisp"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "DisplayVersion" "1.6.6"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "Publisher" "CamWisp"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "DisplayIcon" "$INSTDIR\camwisp.ico"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam" "NoRepair" 1
  WriteUninstaller "$INSTDIR\uninstall.exe"
  ; Retire only known old shortcuts and the legacy executable after installation.
  Delete "$DESKTOP\PhoneCam.lnk"
  Delete "$SMPROGRAMS\PhoneCam\PhoneCam.lnk"
  Delete "$SMPROGRAMS\PhoneCam\Uninstall PhoneCam.lnk"
  RMDir "$SMPROGRAMS\PhoneCam"
  Delete "$INSTDIR\phonecam.exe"

  ; Use a new icon path to invalidate stale Explorer shortcut cache entries.
  ; Shortcuts
  CreateDirectory "$SMPROGRAMS\CamWisp"
  CreateShortcut "$SMPROGRAMS\CamWisp\CamWisp.lnk" "$INSTDIR\camwisp.exe" "" "$INSTDIR\camwisp.ico" 0
  Delete "$SMPROGRAMS\CamWisp\CamWisp - Local camera.lnk"
  CreateShortcut "$SMPROGRAMS\CamWisp\Uninstall CamWisp.lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\camwisp.ico" 0
  CreateShortcut "$DESKTOP\CamWisp.lnk" "$INSTDIR\camwisp.exe" "" "$INSTDIR\camwisp.ico" 0

SectionEnd

Section /o "Android USB tools (ADB)" SecUsb
  SetOutPath "$INSTDIR"
  ; Never stop a running ADB server or force a reboot for a locked optional file.
  SetOverwrite try
  File "..\dist\unpacked\adb.exe"
  File "..\dist\unpacked\AdbWinApi.dll"
  File "..\dist\unpacked\AdbWinUsbApi.dll"
  SetOverwrite on
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "CamWisp desktop, local effects and the virtual camera for calls."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecUsb} "Optional Android platform tools for USB. Skip this for Wi-Fi, webcams or NVIDIA Broadcast. Existing tools are left in place if busy."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  SetRegView 64
  ; Stop running phonecam
  nsExec::Exec 'taskkill /F /IM camwisp.exe'

  ; Unregister Virtual Camera
  DetailPrint "Unregistering CamWisp virtual camera..."
  nsExec::ExecToLog '"$INSTDIR\phonecam-vcam-register.exe" --unregister'
  Pop $0
  ${If} $0 != 0
    DetailPrint "Warning: virtual camera unregistration exited with code $0."
  ${EndIf}

  ; Remove Windows Defender Firewall rules
  DetailPrint "Removing Windows Defender Firewall rules..."
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="PhoneCam TCP"'
  Pop $0
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="CamWisp TCP"'
  Pop $0
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="PhoneCam UDP"'
  Pop $0
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="CamWisp UDP"'
  Pop $0

  ; Remove shortcuts
  Delete "$DESKTOP\CamWisp.lnk"
  Delete "$SMPROGRAMS\CamWisp\CamWisp.lnk"
  Delete "$SMPROGRAMS\CamWisp\CamWisp - Local camera.lnk"
  Delete "$SMPROGRAMS\CamWisp\Uninstall CamWisp.lnk"
  RMDir "$SMPROGRAMS\CamWisp"

  ; Remove optional local AI vision models, checksum sidecars & ONNX Runtime
  Delete "$INSTDIR\models\*.onnx"
  Delete "$INSTDIR\models\*.sha256"
  Delete "$INSTDIR\models\onnxruntime*.dll"
  RMDir /r "$INSTDIR\models"

  ; Remove shared-memory framebus backing file & ProgramData directory
  DetailPrint "Cleaning the CamWisp frame buffer..."
  Delete "$COMMONPROGRAMDATA\PhoneCam\framebuffer-v2.bin"
  RMDir "$COMMONPROGRAMDATA\PhoneCam"

  ; Remove installed files
  Delete "$INSTDIR\camwisp.exe"
  Delete "$INSTDIR\PhoneCamVirtualCamera.dll"
  Delete "$INSTDIR\PhoneCamDirectShowCam.dll"
  Delete "$INSTDIR\phonecam-vcam-register.exe"
  Delete "$INSTDIR\adb.exe"
  Delete "$INSTDIR\AdbWinApi.dll"
  Delete "$INSTDIR\AdbWinUsbApi.dll"
  Delete "$INSTDIR\camwisp.ico"
  Delete "$INSTDIR\icon.ico"
  Delete "$INSTDIR\PhoneCam.apk"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ; Clean registry
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhoneCam"
  DeleteRegKey HKLM "Software\PhoneCam"
SectionEnd
