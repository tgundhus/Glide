#ifndef SourceFolder
  #error Build with the Glide Pack release command and --with-installer
#endif
#define BuildName GetStringFileInfo(SourceFolder + "\Glide.exe", "ProductVersion")
#define Running "Local\Glide.Native.Running"

[Setup]
AppId={{F0A6AB70-3FC6-4466-BF07-12E7CC71C85F}
AppName=Glide
AppVersion={#BuildName}
AppVerName=Glide {#BuildName}
AppPublisher=Glide
VersionInfoVersion={#GetVersionNumbersString(SourceFolder + "\Glide.exe")}
VersionInfoDescription=Glide for Windows
DefaultDirName={localappdata}\Programs\Glide Native
DefaultGroupName=Glide
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.22000
DisableProgramGroupPage=yes
DisableDirPage=yes
UsePreviousAppDir=no
AppMutex={#Running},Local\Glide.Windows.Running
AllowNoIcons=yes
WizardStyle=modern dynamic
SetupIconFile=..\Native\assets\Glide.ico
UninstallDisplayIcon={app}\Glide.exe
OutputBaseFilename=Glide-Native-Setup-x64
Compression=lzma2/fast
SolidCompression=yes
CloseApplications=no
RestartApplications=no
#ifdef VerifyPayload
Uninstallable=no
CreateUninstallRegKey=no
#endif
SetupLogging=no

#ifndef VerifyPayload
[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked
#endif

[Files]
Source: "{#SourceFolder}\Glide.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceFolder}\Glide.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceFolder}\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceFolder}\*.txt"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceFolder}\runtime\*"; Excludes: "veya-english-int8.zip,veya-multilingual-int8.zip,VEYA-NOTICE.txt,VEYA-LANGUAGES-NOTICE.txt"; DestDir: "{app}\runtime"; Flags: ignoreversion recursesubdirs
; On the bilingual portable medium these files are already beside Setup.
; Glide validates the individual files before installing either model.
Source: "{src}\runtime\veya-english-int8.zip"; DestDir: "{app}\runtime"; Flags: external skipifsourcedoesntexist ignoreversion
Source: "{src}\runtime\VEYA-NOTICE.txt"; DestDir: "{app}\runtime"; Flags: external skipifsourcedoesntexist ignoreversion
Source: "{src}\runtime\veya-multilingual-int8.zip"; DestDir: "{app}\runtime"; Flags: external skipifsourcedoesntexist ignoreversion
Source: "{src}\runtime\VEYA-LANGUAGES-NOTICE.txt"; DestDir: "{app}\runtime"; Flags: external skipifsourcedoesntexist ignoreversion

#ifndef VerifyPayload
[Icons]
Name: "{userprograms}\Glide"; Filename: "{app}\Glide.exe"; WorkingDir: "{app}"
Name: "{userdesktop}\Glide"; Filename: "{app}\Glide.exe"; WorkingDir: "{app}"; Tasks: desktopicon
#endif
