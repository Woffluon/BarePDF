; BarePDF Inno Setup Installer Script
; Windows per-user installation with PDF file association and Shell Thumbnail Provider registration

#define MyAppName "BarePDF"
#ifndef MyAppVersion
  #error MyAppVersion must be supplied by build-installer.ps1
#endif
#ifndef MyAppId
  #define MyAppId "{{B3A82379-88F4-4D4D-A815-998A4476B66C}}"
#endif
#ifndef MyAppMutex
  #define MyAppMutex "BarePDFSingleInstanceMutex"
#endif
#define MyAppPublisher "BarePDF Contributors"
#define MyAppURL "https://github.com/woffluon/barepdf"
#define MyAppExeName "BarePDF.exe"
#define MyProgID "BarePDF.Document.1"
#define MyThumbnailCLSID "{{4F7B3E21-9C8D-4E15-A2B0-8E9D6F3C1A5B}"

[Setup]
AppId={#MyAppId}
AppMutex={#MyAppMutex}
CloseApplications=yes
RestartApplications=no
AppName={#MyAppName}
AppVersion={#MyAppVersion}
VersionInfoVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={localappdata}\Programs\BarePDF
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#MyAppExeName}
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\..\target\release\installer
OutputBaseFilename=BarePDF-Setup-x64-v{#MyAppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\..\target\release\staged\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\target\release\staged\BarePDF.Thumbnail.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\target\release\staged\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\target\release\staged\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\target\release\staged\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\target\release\staged\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: postinstall nowait skipifsilent

[Registry]
; Register ProgID
Root: HKCU; Subkey: "Software\Classes\{#MyProgID}"; ValueType: string; ValueName: ""; ValueData: "PDF Document"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\{#MyProgID}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\{#MyProgID}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Flags: uninsdeletekey

; Native Windows Thumbnail Overlay (TypeOverlay)
Root: HKCU; Subkey: "Software\Classes\{#MyProgID}"; ValueType: string; ValueName: "TypeOverlay"; ValueData: """{app}\{#MyAppExeName}"",0"; Flags: uninsdeletevalue

; Thumbnail Provider Shell Extension Registration ({E357FCCD-A995-4576-B01F-234630154E96} is Win32 IThumbnailProvider Handler GUID)
Root: HKCU64; Subkey: "Software\Classes\{#MyProgID}\ShellEx\{{E357FCCD-A995-4576-B01F-234630154E96}"; ValueType: string; ValueName: ""; ValueData: "{#MyThumbnailCLSID}"; Flags: uninsdeletekey

; COM Class Registration for BarePDF Thumbnail Provider
; Remove only the legacy 32-bit registration left by pre-x64-mode installers.
Root: HKCU32; Subkey: "Software\Classes\CLSID\{#MyThumbnailCLSID}"; Flags: deletekey
Root: HKCU64; Subkey: "Software\Classes\CLSID\{#MyThumbnailCLSID}"; ValueType: string; ValueName: ""; ValueData: "BarePDF Thumbnail Provider"; Flags: uninsdeletekey
Root: HKCU64; Subkey: "Software\Classes\CLSID\{#MyThumbnailCLSID}\InprocServer32"; ValueType: string; ValueName: ""; ValueData: "{app}\BarePDF.Thumbnail.dll"; Flags: uninsdeletekey
Root: HKCU64; Subkey: "Software\Classes\CLSID\{#MyThumbnailCLSID}\InprocServer32"; ValueType: string; ValueName: "ThreadingModel"; ValueData: "Apartment"; Flags: uninsdeletekey

; Open With integration & Applications registration
Root: HKCU; Subkey: "Software\Classes\Applications\{#MyAppExeName}"; ValueType: string; ValueName: ""; ValueData: ""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\{#MyAppExeName}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\{#MyAppExeName}"; ValueType: string; ValueName: "TypeOverlay"; ValueData: """{app}\{#MyAppExeName}"",0"; Flags: uninsdeletevalue
Root: HKCU64; Subkey: "Software\Classes\Applications\{#MyAppExeName}\ShellEx\{{E357FCCD-A995-4576-B01F-234630154E96}"; ValueType: string; ValueName: ""; ValueData: "{#MyThumbnailCLSID}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\{#MyAppExeName}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\.pdf\OpenWithProgids"; ValueType: string; ValueName: "{#MyProgID}"; ValueData: ""; Flags: uninsdeletevalue

; Windows Registered Applications Capabilities
Root: HKCU; Subkey: "Software\BarePDF\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#MyAppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\BarePDF\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Offline, memory-bounded PDF reader and editor"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\BarePDF\Capabilities\FileAssociations"; ValueType: string; ValueName: ".pdf"; ValueData: "{#MyProgID}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "{#MyAppName}"; ValueData: "Software\BarePDF\Capabilities"; Flags: uninsdeletevalue

[Code]
procedure SHChangeNotify(wEventId: LongInt; uFlags: UINT; dwItem1: LongInt; dwItem2: LongInt);
  external 'SHChangeNotify@shell32.dll stdcall';

const
  SHCNE_ASSOCCHANGED = $08000000;
  SHCNF_IDLIST = $0000;

var
  DefaultAppsPage: TWizardPage;
  RadioYes: TRadioButton;
  RadioNo: TRadioButton;

procedure InitializeWizard();
var
  LabelInfo: TLabel;
begin
  DefaultAppsPage := CreateCustomPage(wpSelectTasks, 'Default PDF Reader', 'Choose whether to set BarePDF as your default PDF reader.');
  
  LabelInfo := TLabel.Create(WizardForm);
  LabelInfo.Parent := DefaultAppsPage.Surface;
  LabelInfo.Left := 0;
  LabelInfo.Top := 0;
  LabelInfo.Width := DefaultAppsPage.SurfaceWidth;
  LabelInfo.Height := 40;
  LabelInfo.Caption := 'Would you like to make BarePDF your default PDF reader?' + #13#10 +
                       'Windows requires you to confirm your selection in Default Apps settings.';
  LabelInfo.WordWrap := True;

  RadioYes := TRadioButton.Create(WizardForm);
  RadioYes.Parent := DefaultAppsPage.Surface;
  RadioYes.Left := 10;
  RadioYes.Top := 50;
  RadioYes.Width := DefaultAppsPage.SurfaceWidth - 20;
  RadioYes.Caption := 'Yes, open Windows Default Apps settings after installation';

  RadioNo := TRadioButton.Create(WizardForm);
  RadioNo.Parent := DefaultAppsPage.Surface;
  RadioNo.Left := 10;
  RadioNo.Top := 80;
  RadioNo.Width := DefaultAppsPage.SurfaceWidth - 20;
  RadioNo.Caption := 'No, keep my current default PDF reader';
  RadioNo.Checked := True;
end;

function ExtractExecutableName(const CommandLine: String): String;
var
  Trimmed: String;
  EndQuote: Integer;
  FirstSpace: Integer;
begin
  Trimmed := Trim(CommandLine);
  if Trimmed = '' then
  begin
    Result := '';
    exit;
  end;

  if Trimmed[1] = '"' then
  begin
    Delete(Trimmed, 1, 1);
    EndQuote := Pos('"', Trimmed);
    if EndQuote > 0 then
      Trimmed := Copy(Trimmed, 1, EndQuote - 1);
  end
  else
  begin
    FirstSpace := Pos(' ', Trimmed);
    if FirstSpace > 0 then
      Trimmed := Copy(Trimmed, 1, FirstSpace - 1);
  end;

  Result := LowerCase(ExtractFileName(Trimmed));
end;

procedure CleanupStaleUninstallers();
var
  UninstallKey: String;
  UninstallCmd: String;
  ActiveExe: String;
  ActiveDat: String;
  AppDir: String;
  FindRec: TFindRec;
  Candidate: String;
begin
  { Ensure duplicate unins000/unins001 leftovers are removed without touching
    the active uninstaller registered under the current AppId. }
  UninstallKey := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#MyAppId}_is1';
  if not RegQueryStringValue(HKCU, UninstallKey, 'UninstallString', UninstallCmd) then
    exit;

  ActiveExe := ExtractExecutableName(UninstallCmd);
  if (Copy(ActiveExe, 1, 5) <> 'unins') or (ExtractFileExt(ActiveExe) <> '.exe') then
    exit;

  ActiveDat := ChangeFileExt(ActiveExe, '.dat');
  AppDir := AddBackslash(ExpandConstant('{app}'));

  if FindFirst(AppDir + 'unins*.exe', FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
        begin
          Candidate := LowerCase(FindRec.Name);
          if Candidate <> ActiveExe then
            DeleteFile(AppDir + FindRec.Name);
        end;
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;

  if FindFirst(AppDir + 'unins*.dat', FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
        begin
          Candidate := LowerCase(FindRec.Name);
          if Candidate <> ActiveDat then
            DeleteFile(AppDir + FindRec.Name);
        end;
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    CleanupStaleUninstallers();
    SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, 0, 0);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, 0, 0);
  end;
end;

procedure DeinitializeSetup();
var
  ErrorCode: Integer;
begin
  if (RadioYes <> nil) and RadioYes.Checked and not WizardSilent then
  begin
    if not ShellExec('open', 'ms-settings:defaultapps?registeredAppUser=BarePDF', '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode) then
    begin
      ShellExec('open', 'ms-settings:defaultapps', '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode);
    end;
  end;
end;
