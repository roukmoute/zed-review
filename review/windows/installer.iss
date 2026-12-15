[Setup]
AppId=io.github.roukmoute.ZedReview
AppName=Zed Review
AppVersion={#ReviewVersion}
VersionInfoVersion={#ReviewVersion}
AppPublisher=Zed Review contributors
AppPublisherURL=https://github.com/roukmoute/zed-review
AppUpdatesURL=https://github.com/roukmoute/zed-review/releases
PrivilegesRequired=lowest
DefaultDirName={autopf}\Zed Review
MinVersion=10.0.16299
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=app-icon.ico
UninstallDisplayIcon={app}\zed-review.exe
OutputBaseFilename=zed-review-windows-x86_64
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=no
DisableProgramGroupPage=yes
AllowNoIcons=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#ReviewFiles}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{userprograms}\Zed Review"; Filename: "{app}\zed-review.exe"; Check: not WizardNoIcons
Name: "{userdesktop}\Zed Review"; Filename: "{app}\zed-review.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\zed-review.exe"; Description: "{cm:LaunchProgram,Zed Review}"; Flags: nowait postinstall skipifsilent
