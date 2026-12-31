#ifndef SourceFolder
  #error Build with the Glide Pack release command and --with-installer
#endif
#define BuildName GetStringFileInfo(SourceFolder + "\Glide.exe", "ProductVersion")
#define BuildNumber GetVersionNumbersString(SourceFolder + "\Glide.exe")
#define Running "Local\Glide.Native.Running"
#define EnglishZip "155CA7C8746DB39C9F5563223A5CB0DA013855587923BC9BB79AD2D9F761D3AC"
#define EnglishNotice "6B908BB47EAB78259252E16C41F5B675CC790B6A6E1269D4B89E77D2720924C1"
#define MultiZip "427769572D6D12C3C18391E9EFB85593093677577EF15D47830BD4CFDC0F4904"
#define MultiNotice "B170208268B0B0AF394D8FBE6DD6713D353F626B380EC772378FC5FE90685A11"

[Setup]
AppId={{F0A6AB70-3FC6-4466-BF07-12E7CC71C85F}
AppName=Glide
AppVersion={#BuildName}
AppVerName=Glide {#BuildName}
AppPublisher=Glide
VersionInfoVersion={#BuildNumber}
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
#ifndef VerifyPayload
AppMutex={#Running},Local\Glide.Windows.Running
UninstallDisplayName={code:ShortcutName} {#BuildName}
#endif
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

#if !FileExists(SourceFolder + "\runtime\runtimes\vulkan-win-x64\ggml-vulkan-whisper.dll")
; An upgrade to the CPU-only package must not keep an earlier GPU runtime active.
; Remove only the five files owned by Glide, leaving any other files untouched.
[InstallDelete]
Type: files; Name: "{app}\runtime\runtimes\vulkan-win-x64\ggml-vulkan-whisper.dll"
Type: files; Name: "{app}\runtime\runtimes\vulkan-win-x64\ggml-base-whisper.dll"
Type: files; Name: "{app}\runtime\runtimes\vulkan-win-x64\ggml-cpu-whisper.dll"
Type: files; Name: "{app}\runtime\runtimes\vulkan-win-x64\ggml-whisper.dll"
Type: files; Name: "{app}\runtime\runtimes\vulkan-win-x64\whisper.dll"
Type: dirifempty; Name: "{app}\runtime\runtimes\vulkan-win-x64"
#endif

[Files]
Source: "{#SourceFolder}\Glide.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceFolder}\Glide.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceFolder}\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceFolder}\*.txt"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceFolder}\runtime\*"; Excludes: "veya-english-int8.zip,veya-multilingual-int8.zip,VEYA-NOTICE.txt,VEYA-LANGUAGES-NOTICE.txt"; DestDir: "{app}\runtime"; Flags: ignoreversion recursesubdirs
; On the bilingual portable medium these files are already beside Setup.
; Check again during copy in case the medium changed after preflight.
Source: "{src}\runtime\veya-english-int8.zip"; DestDir: "{app}\runtime"; Hash: "{#EnglishZip}"; Flags: external skipifsourcedoesntexist ignoreversion
Source: "{src}\runtime\VEYA-NOTICE.txt"; DestDir: "{app}\runtime"; Hash: "{#EnglishNotice}"; Flags: external skipifsourcedoesntexist ignoreversion
Source: "{src}\runtime\veya-multilingual-int8.zip"; DestDir: "{app}\runtime"; Hash: "{#MultiZip}"; Flags: external skipifsourcedoesntexist ignoreversion
Source: "{src}\runtime\VEYA-LANGUAGES-NOTICE.txt"; DestDir: "{app}\runtime"; Hash: "{#MultiNotice}"; Flags: external skipifsourcedoesntexist ignoreversion

#ifndef VerifyPayload
[Icons]
Name: "{userprograms}\{code:ShortcutName}"; Filename: "{app}\Glide.exe"; WorkingDir: "{app}"
Name: "{userdesktop}\{code:ShortcutName}"; Filename: "{app}\Glide.exe"; WorkingDir: "{app}"; Tasks: desktopicon
#endif

[Code]
#ifndef VerifyPayload
const
  LegacyKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{72C4F79A-0F69-45FC-90B8-10747B472A6E}_is1';

function ShortcutName(Param: String): String;
begin
  { Keep the same shortcut across upgrades even if the other edition was removed. }
  if RegKeyExists(HKCU64, LegacyKey) or
      FileExists(ExpandConstant('{localappdata}\Programs\Glide\Glide.exe')) or
      (GetPreviousData('ShortcutName', '') = 'Glide Native') then
    Result := 'Glide Native'
  else
    Result := 'Glide';
end;

procedure RegisterPreviousData(PreviousDataKey: Integer);
begin
  SetPreviousData(PreviousDataKey, 'ShortcutName', ShortcutName(''));
end;

function CheckDestination: String;
var
  Folder, LegacyFolder, AppFile: String;
  CurrentVersion, IncomingVersion: Int64;
begin
  Result := '';
  Folder := AddBackslash(WizardDirValue);
  AppFile := Folder + 'Glide.exe';
  if (CompareText(Folder, ExpandConstant('{localappdata}\Programs\Glide\')) = 0) or
      (RegQueryStringValue(HKCU64, LegacyKey, 'InstallLocation', LegacyFolder) and
       (LegacyFolder <> '') and (CompareText(Folder, AddBackslash(LegacyFolder)) = 0)) or
      FileExists(Folder + 'Glide.runtimeconfig.json') or FileExists(Folder + 'Glide.dll') then
    Result := 'This folder belongs to the previous edition of Glide. Use the default Glide Native folder.'
  else if FileExists(AppFile) then begin
    if not GetPackedVersion(AppFile, CurrentVersion) or
        not StrToVersion('{#BuildNumber}', IncomingVersion) then
      Result := 'Setup could not identify the installed version of Glide. No files were changed.'
    else if (ComparePackedVersion(CurrentVersion, IncomingVersion) > 0) and
        (ExpandConstant('{param:ALLOWDOWNGRADE|0}') <> '1') then
      Result := 'A newer Glide version is installed. For an intentional rollback, run this installer with /ALLOWDOWNGRADE=1.';
  end;
end;
#endif

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Runtime: String;
  English, Multi: Boolean;
begin
#ifdef VerifyPayload
  Result := 'Payload verification requires silent mode and a new folder specified by /DIR.';
  if not WizardSilent or (ExpandConstant('{param:DIR|}') = '') or
      (CompareText(ExpandConstant('{param:DIR|}'), WizardDirValue) <> 0) or
      DirExists(WizardDirValue) or FileExists(WizardDirValue) then
    Exit;
#else
  Result := CheckDestination;
  if Result <> '' then
    Exit;
#endif
  { Reject a partial or damaged offline pack before replacing any installed files. }
  Runtime := ExpandConstant('{src}\runtime\');
  English := FileExists(Runtime + 'veya-english-int8.zip');
  Multi := FileExists(Runtime + 'veya-multilingual-int8.zip');
  Result := 'The offline Veya files are incomplete or damaged. Extract the complete Glide archive and retry.';
  if (English <> FileExists(Runtime + 'VEYA-NOTICE.txt')) or
      (Multi <> FileExists(Runtime + 'VEYA-LANGUAGES-NOTICE.txt')) or (Multi and not English) then
    Exit;
  try
    if English and ((CompareText(GetSHA256OfFile(Runtime + 'veya-english-int8.zip'), '{#EnglishZip}') <> 0) or
        (CompareText(GetSHA256OfFile(Runtime + 'VEYA-NOTICE.txt'), '{#EnglishNotice}') <> 0)) then
      Exit;
    if Multi and ((CompareText(GetSHA256OfFile(Runtime + 'veya-multilingual-int8.zip'), '{#MultiZip}') <> 0) or
        (CompareText(GetSHA256OfFile(Runtime + 'VEYA-LANGUAGES-NOTICE.txt'), '{#MultiNotice}') <> 0)) then
      Exit;
  except
    Exit;
  end;
  Result := '';
end;
