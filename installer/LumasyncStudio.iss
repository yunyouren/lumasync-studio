#ifndef Stage
  #error "Build the installer through build_release.ps1."
#endif
#define AppName "Lumasync Studio"
#define AppExe "LumasyncStudio.exe"
#define AppVersion GetStringFileInfo(AddBackslash(Stage) + AppExe, "ProductVersion")
#define ProjectURL "https://github.com/yunyouren/lumasync-studio"

[Setup]
AppId=yunyouren.LumasyncStudio
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=yunyouren
AppPublisherURL={#ProjectURL}
AppSupportURL={#ProjectURL}/issues
AppUpdatesURL={#ProjectURL}/releases/latest
VersionInfoVersion={#AppVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoTextVersion={#AppVersion}
VersionInfoProductName={#AppName}
UninstallDisplayIcon={app}\{#AppExe}
SetupIconFile=..\src-tauri\icons\icon.ico
OutputBaseFilename=LumasyncStudio-Setup
SetupArchitecture=x64
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\LumasyncStudio
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
DisableWelcomePage=no
WizardStyle=modern dynamic
Compression=lzma2
SolidCompression=yes
MinVersion=10.0
SetupMutex=Local\yunyouren.LumasyncStudio.Setup
CloseApplications=no
RestartApplications=no
; Silent /NoRegister=1 validates the real package without registering a second installation.
CreateUninstallRegKey=not Isolated
UsePreviousAppDir=not Isolated
UsePreviousTasks=not Isolated

[Languages]
Name: "zh"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
zh.Active=请先从系统托盘退出正在运行的 Lumasync Studio，然后重试。安装程序不会强制关闭应用。
en.Active=Exit Lumasync Studio from the system tray and retry. Setup will not force the application to close.
zh.Portable=此目录包含便携版 data 文件夹。请为安装版选择另一个位置。
en.Portable=This folder contains portable data. Choose another folder for the installed edition.
zh.Newer=此目录已安装更高版本，请使用新版安装包。
en.Newer=A newer build is installed here. Please use a newer setup program.
zh.WebView=找不到 Microsoft Edge WebView2 运行时。请先从 https://developer.microsoft.com/microsoft-edge/webview2/ 安装运行时。
en.WebView=Please install the Microsoft Edge WebView2 Runtime from https://developer.microsoft.com/microsoft-edge/webview2/ first.
zh.Start=启动 Lumasync Studio
en.Start=Launch Lumasync Studio

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Check: not Isolated

[Files]
Source: "{#Stage}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Stage}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Stage}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Stage}\demo_poster.png"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Stage}\docs\assets\editor-wide.png"; DestDir: "{app}\docs\assets"; Flags: ignoreversion
Source: "{#Stage}\docs\assets\system-monitor.png"; DestDir: "{app}\docs\assets"; Flags: ignoreversion
Source: "{#Stage}\docs\assets\todos.png"; DestDir: "{app}\docs\assets"; Flags: ignoreversion
Source: "{#Stage}\docs\assets\ai-status.png"; DestDir: "{app}\docs\assets"; Flags: ignoreversion
Source: "{#Stage}\examples\hello_plugin.py"; DestDir: "{app}\examples"; Flags: onlyifdoesntexist
Source: "{#Stage}\examples\hello_plugin.json"; DestDir: "{app}\examples"; Flags: onlyifdoesntexist
Source: "{#Stage}\my_plugins\README.md"; DestDir: "{app}\my_plugins"; Flags: onlyifdoesntexist uninsneveruninstall
; A removed or renamed profile stays removed across upgrades and reinstalls.
Source: "{#Stage}\profiles\default.json"; DestDir: "{app}\profiles"; Flags: onlyifdoesntexist uninsneveruninstall; Check: FirstProfiles
Source: "{#Stage}\profiles\showcase.json"; DestDir: "{app}\profiles"; Flags: onlyifdoesntexist uninsneveruninstall; Check: FirstProfiles

[Icons]
Name: "{userprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Check: CanLink('{userprograms}')
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Tasks: desktopicon; Check: CanLink('{userdesktop}')

[Run]
Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Description: "{cm:Start}"; Flags: nowait postinstall skipifsilent

[Code]
const
  WebViewKey = 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

var
  SeedProfiles: Boolean;

function Isolated: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:NoRegister|0}') = '1');
end;

function FirstProfiles: Boolean;
begin
  Result := SeedProfiles;
end;

function HasWebView(Root: Integer): Boolean;
var
  V: String;
begin
  Result := RegQueryStringValue(Root, WebViewKey, 'pv', V) and (V <> '') and (V <> '0.0.0.0');
end;

function CanReplaceApp: Boolean;
var
  AppFile: String;
  Stream: TFileStream;
begin
  AppFile := ExpandConstant('{app}\{#AppExe}');
  Result := True;
  if not FileExists(AppFile) then Exit;
  try
    Stream := TFileStream.Create(AppFile, fmOpenReadWrite or fmShareDenyNone);
    Stream.Free;
  except
    Result := False;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Installed, Package: Int64;
begin
  Result := '';
  SeedProfiles := not DirExists(ExpandConstant('{app}\profiles'));
  if DirExists(ExpandConstant('{app}\data')) then
    Result := CustomMessage('Portable')
  else if not CanReplaceApp then
    Result := CustomMessage('Active')
  else if GetPackedVersion(ExpandConstant('{app}\{#AppExe}'), Installed)
      and StrToVersion('{#AppVersion}', Package)
      and (ComparePackedVersion(Installed, Package) > 0) then
    Result := CustomMessage('Newer')
  else if not (HasWebView(HKLM32) or HasWebView(HKCU32) or HasWebView(HKLM64) or HasWebView(HKCU64)) then
    Result := CustomMessage('WebView');
end;

function StandardArgs(Args: String): Boolean;
begin
  Result := (Args = '') or (Args = '--minimized') or (Args = '--autostart-broadcast')
    or (Args = '--minimized --autostart-broadcast');
end;

function OwnLink(Link: String; Startup: Boolean): Boolean;
var
  Shell, Shortcut: Variant;
  Target, Args: String;
begin
  Result := False;
  if not FileExists(Link) then Exit;
  try
    Shell := CreateOleObject('WScript.Shell');
    Shortcut := Shell.CreateShortcut(Link);
    Target := Shortcut.TargetPath;
    Args := Shortcut.Arguments;
    Result := (CompareText(Target, ExpandConstant('{app}\{#AppExe}')) = 0)
      and ((Args = '') or (Startup and StandardArgs(Args)));
  except
    Log('Kept an unreadable shortcut.');
  end;
end;

function CanLink(Folder: String): Boolean;
var
  Link: String;
begin
  Result := False;
  if Isolated then Exit;
  Link := ExpandConstant(Folder + '\{#AppName}.lnk');
  Result := not FileExists(Link) or OwnLink(Link, False);
end;

function InitializeUninstall: Boolean;
begin
  Result := CanReplaceApp;
  if not Result then
    SuppressibleMsgBox(CustomMessage('Active'), mbError, MB_OK, IDOK);
end;

procedure RemoveStartupLink(Name: String);
var
  Link: String;
begin
  Link := ExpandConstant('{userstartup}\') + Name;
  if OwnLink(Link, True) then DeleteFile(Link);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Command, QuotedExe, Tail: String;
begin
  if CurUninstallStep <> usUninstall then Exit;
  QuotedExe := '"' + ExpandConstant('{app}\{#AppExe}') + '"';
  if RegQueryStringValue(HKCU, RunKey, 'LumasyncStudio', Command)
      and (CompareText(Copy(Command, 1, Length(QuotedExe)), QuotedExe) = 0) then begin
    Tail := Copy(Command, Length(QuotedExe) + 1, Length(Command));
    if ((Tail = '') or (Copy(Tail, 1, 1) = ' ')) and StandardArgs(Trim(Tail)) then
      RegDeleteValue(HKCU, RunKey, 'LumasyncStudio');
  end;
  RemoveStartupLink('LumasyncStudio.lnk');
  RemoveStartupLink('LumasyncStudio_开机自启.lnk');
end;
