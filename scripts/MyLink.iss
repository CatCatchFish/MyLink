; Build with Inno Setup 6 after building both release binaries.
#define MyVersion "0.1.0"
[Setup]
AppName=MyLink
AppVersion={#MyVersion}
VersionInfoVersion={#MyVersion}.0
AppPublisher=CatCatchFish
AppPublisherURL=https://github.com/CatCatchFish/MyLink
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
DisableDirPage=auto
WizardStyle=modern
SetupIconFile=..\crates\mylink-app\assets\mylink.ico
UninstallDisplayIcon={app}\mylink-app.exe
OutputDir=..\target\installer
Compression=lzma2
SolidCompression=yes
RestartApplications=no
#ifdef TestInstall
AppId=CatCatchFish.MyLink.IsolatedTest
DefaultDirName={src}\test-install
CloseApplications=no
OutputBaseFilename=MyLink-Test-x64
Uninstallable=no
#else
AppId=CatCatchFish.MyLink
DefaultDirName={localappdata}\Programs\MyLink
CloseApplications=yes
CloseApplicationsFilter=mylink-app.exe,mylink.exe
OutputBaseFilename=MyLink-Setup-x64
#endif

[Files]
Source: "..\target\release\mylink-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\mylink.exe"; DestDir: "{app}"; Flags: ignoreversion

#ifndef TestInstall
[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Icons]
Name: "{userprograms}\MyLink"; Filename: "{app}\mylink-app.exe"; WorkingDir: "{app}"
Name: "{userdesktop}\MyLink"; Filename: "{app}\mylink-app.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\mylink-app.exe"; Description: "{cm:LaunchProgram,MyLink}"; Flags: nowait postinstall skipifsilent
#endif
