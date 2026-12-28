; Builds APFS-Reader-Setup.exe with NSIS 3.
;   makensis -DBIN=<folder with the two .exe files> -DWINFSP=<folder> setup.nsi
; The WINFSP folder holds winfsp.msi (the unmodified official release from
; https://github.com/winfsp/winfsp/releases) and that project's License.txt.
Unicode true
SetCompressor /SOLID lzma
!include MUI2.nsh
!include LogicLib.nsh
!include x64.nsh
!include WinVer.nsh

!define VERSION 0.3.1
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\APFSReader"
Name "APFS Reader"
!ifndef OUT
  !define OUT APFS-Reader-Setup.exe
!endif
OutFile "${OUT}"
InstallDir "$PROGRAMFILES64\APFS Reader"
RequestExecutionLevel admin
BrandingText " "
VIProductVersion ${VERSION}.0
VIAddVersionKey ProductName "APFS Reader"
VIAddVersionKey FileDescription "APFS Reader Setup"
VIAddVersionKey FileVersion ${VERSION}
VIAddVersionKey ProductVersion ${VERSION}
VIAddVersionKey LegalCopyright "MIT License"

!define MUI_ICON ../assets/app.ico
!define MUI_UNICON ../assets/app.ico
!define MUI_WELCOMEFINISHPAGE_BITMAP ../assets/wizard.bmp
!define MUI_UNWELCOMEFINISHPAGE_BITMAP ../assets/wizard.bmp
!define MUI_WELCOMEPAGE_TITLE "Set up APFS Reader"
!define MUI_WELCOMEPAGE_TEXT "This lets you open Mac (APFS) drives on this PC. It only reads them, and never changes them.$\r$\n$\r$\nIt also installs WinFsp, if you do not have it. WinFsp is the free driver that shows the drive in File Explorer.$\r$\n$\r$\nWinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos$\r$\nhttps://github.com/winfsp/winfsp"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE ../LICENSE
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\APFSReader.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open APFS Reader now"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE English

; Its files cannot be replaced or removed while it is running.
!macro CloseApp
  ${Do}
    FindWindow $0 "APFSReaderWindow"
    ${If} $0 = 0
      ${Break}
    ${EndIf}
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "APFS Reader is open. Close it, then choose Retry." /SD IDCANCEL IDRETRY +2
    Abort "APFS Reader is still open."
  ${Loop}
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_ICONSTOP "APFS Reader needs 64-bit Windows 10 or later." /SD IDOK
    Abort
  ${EndIf}
  SetRegView 64
  SetShellVarContext all
FunctionEnd

Function un.onInit
  SetRegView 64
  SetShellVarContext all
FunctionEnd

Section
  !insertmacro CloseApp
  SetOutPath "$INSTDIR"
  File "${BIN}/APFSReader.exe"
  File "${BIN}/apfsread.exe"
  File /oname=README.txt ../README.md
  File /oname=LICENSE.txt ../LICENSE
  File "/oname=WinFsp License.txt" "${WINFSP}/License.txt"

  ; WinFsp records itself in the 32-bit part of the registry.
  SetRegView 32
  ReadRegStr $1 HKLM "Software\WinFsp" InstallDir
  SetRegView 64
  ${If} $1 != ""
  ${AndIf} ${FileExists} "$1\bin\winfsp-x64.dll"
    DetailPrint "WinFsp is already installed."
  ${Else}
    DetailPrint "Installing WinFsp..."
    InitPluginsDir
    File /oname=$PLUGINSDIR\winfsp.msi "${WINFSP}/winfsp.msi"
    ExecWait 'msiexec.exe /i "$PLUGINSDIR\winfsp.msi" /qn /norestart' $2
    ${If} $2 = 3010
    ${OrIf} $2 = 1641
      SetRebootFlag true
    ${ElseIf} $2 <> 0
      DetailPrint "WinFsp setup returned $2."
      MessageBox MB_ICONEXCLAMATION "WinFsp could not be installed (code $2).$\r$\n$\r$\nYou can still browse and copy files. To use a drive letter, install WinFsp yourself from https://winfsp.dev/rel/" /SD IDOK
    ${EndIf}
  ${EndIf}

  CreateShortcut "$SMPROGRAMS\APFS Reader.lnk" "$INSTDIR\APFSReader.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKLM "${KEY}" DisplayName "APFS Reader"
  WriteRegStr HKLM "${KEY}" DisplayVersion ${VERSION}
  WriteRegStr HKLM "${KEY}" DisplayIcon "$INSTDIR\APFSReader.exe"
  WriteRegStr HKLM "${KEY}" UninstallString '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${KEY}" QuietUninstallString '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${KEY}" NoModify 1
  WriteRegDWORD HKLM "${KEY}" NoRepair 1
  SectionGetSize 0 $3
  WriteRegDWORD HKLM "${KEY}" EstimatedSize $3
SectionEnd

Section Uninstall
  !insertmacro CloseApp
  Delete "$SMPROGRAMS\APFS Reader.lnk"
  ; Only our own files, and the folder only if nothing else is in it.
  Delete "$INSTDIR\APFSReader.exe"
  Delete "$INSTDIR\apfsread.exe"
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\WinFsp License.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "${KEY}"
  MessageBox MB_ICONINFORMATION "APFS Reader was removed.$\r$\n$\r$\nWinFsp was left in place, because other programs may use it. You can remove it from Windows Settings, under Apps." /SD IDOK
SectionEnd
