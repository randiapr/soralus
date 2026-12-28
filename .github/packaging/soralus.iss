; Inno Setup script for Soralus Windows Installer (.exe)
; Bundles the Soralus desktop app plus 64-bit VST3 and CLAP DAW plugins.
;
; Expected preprocessor defines passed via ISCC /D flags:
;   AppVersion         - semver without leading "v" (e.g. 0.2.0)
;   NumericVersion     - numeric dotted version for PE metadata (e.g. 0.2.0)
;   AppTag             - release tag (e.g. v0.2.0)
;   RepoRoot           - absolute path to repository root
;   StageDir           - absolute path to staging directory (app\, vst3\, clap\)
;   OutputDir          - absolute path to output directory
;   OutputBaseFilename - installer filename without .exe (e.g. soralus-v0.2.0-windows-x86_64)

#ifndef AppVersion
  #error "AppVersion must be defined via /DAppVersion=..."
#endif
#ifndef NumericVersion
  #define NumericVersion AppVersion
#endif
#ifndef AppTag
  #define AppTag "v" + AppVersion
#endif
#ifndef RepoRoot
  #error "RepoRoot must be defined via /DRepoRoot=..."
#endif
#ifndef StageDir
  #error "StageDir must be defined via /DStageDir=..."
#endif
#ifndef OutputDir
  #error "OutputDir must be defined via /DOutputDir=..."
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "soralus-" + AppTag + "-windows-x86_64"
#endif

[Setup]
AppId={{B7F4D5A1-9C2E-4E8B-8A3F-6D1C2E4F5A90}
AppName=Soralus
AppVersion={#AppVersion}
AppVerName=Soralus {#AppTag}
AppPublisher=Soralus Audio
AppPublisherURL=https://github.com/randiapr/soralus
AppSupportURL=https://github.com/randiapr/soralus/issues
AppUpdatesURL=https://github.com/randiapr/soralus/releases
VersionInfoVersion={#NumericVersion}
VersionInfoProductName=Soralus
VersionInfoCompany=Soralus Audio
DefaultDirName={autopf}\Soralus
DefaultGroupName=Soralus
LicenseFile={#RepoRoot}\LICENSE
SetupIconFile={#RepoRoot}\assets\soralus.ico
UninstallDisplayName=Soralus
UninstallDisplayIcon={app}\soralus.ico
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Types]
Name: "full"; Description: "Full installation (App + VST3 + CLAP)"
Name: "custom"; Description: "Custom installation"; Flags: iscustom

[Components]
Name: "app"; Description: "Soralus Desktop App"; Types: full custom
Name: "vst3"; Description: "VST3 Plugin (64-bit, ARA 2)"; Types: full custom
Name: "clap"; Description: "CLAP Plugin (64-bit)"; Types: full custom

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Components: app; Flags: unchecked

[Files]
Source: "{#RepoRoot}\assets\soralus.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\app\Soralus.exe"; DestDir: "{app}"; Flags: ignoreversion; Components: app
Source: "{#StageDir}\vst3\*"; DestDir: "{commoncf64}\VST3"; Flags: ignoreversion recursesubdirs createallsubdirs; Components: vst3
Source: "{#StageDir}\clap\*"; DestDir: "{commoncf64}\CLAP"; Flags: ignoreversion recursesubdirs createallsubdirs; Components: clap

[Icons]
Name: "{group}\Soralus"; Filename: "{app}\Soralus.exe"; IconFilename: "{app}\soralus.ico"; Components: app
Name: "{group}\Uninstall Soralus"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Soralus"; Filename: "{app}\Soralus.exe"; IconFilename: "{app}\soralus.ico"; Components: app; Tasks: desktopicon

[Run]
Filename: "{app}\Soralus.exe"; Description: "{cm:LaunchProgram,Soralus}"; Flags: nowait postinstall skipifsilent; Components: app
