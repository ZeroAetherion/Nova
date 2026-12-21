; Nova Server Installer
; Updated for service-based deployment (Phase 15)
; Place this file in the root of your project (next to Cargo.toml)

#define MyAppName "Nova Server"
#define MyAppVersion "0.1.2"
#define MyAppPublisher "Zero"
#define MyAppURL "Origin1985.com"
#define MyAppExeName "nova-server.exe"
; Numeric version stamped into the setup exe's version resource. Keep equal to
; [workspace.package] version in Cargo.toml, which nova-server.exe,
; nova_shim.dll and nova-relay.exe carry (SignPath: one product version per
; build, product name "Nova" on every signed file).
#define MyAppFileVersion "0.1.2"

[Setup]
AppId={{73D98A91-6B50-4367-9514-D155DB9DF4D6}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
; Admin only, with no per-user fallback: Setup installs a LocalSystem service,
; two drivers and firewall rules, none of which a per-user install could do.
; There is deliberately no PrivilegesRequiredOverridesAllowed, so a plain
; double-click always raises the UAC prompt and the /CURRENTUSER switch and
; the "install for me only" dialog are refused.
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
OutputBaseFilename=Nova_Setup_{#MyAppFileVersion}
SolidCompression=yes
WizardStyle=modern dynamic
VersionInfoProductName=Nova
VersionInfoVersion={#MyAppFileVersion}
VersionInfoProductVersion={#MyAppFileVersion}
VersionInfoTextVersion={#MyAppFileVersion}
VersionInfoProductTextVersion={#MyAppFileVersion}
VersionInfoDescription=Nova Setup
VersionInfoCompany=Bobby "Zero" Spicer
VersionInfoCopyright=Copyright (c) 2026 Bobby "Zero" Spicer. Licensed under MIT OR Apache-2.0.

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
; System changes Nova makes on its own, disclosed here and ticked by default.
; Unticking one records it as off in nova.toml ([network] upnp / wake_on_lan)
; BEFORE the service first starts, so Nova never makes that change.
Name: "upnp"; \
    Description: "Ask my router to forward two ports (UPnP), so Echo can reach this PC when I am away from home"; \
    GroupDescription: "Network changes Nova makes. Untick either to set it up yourself (you can change these later in nova.toml):"
Name: "wakeonlan"; \
    Description: "Turn on Wake-on-LAN on this PC's network adapter, so Echo and Moonlight can wake it from sleep"; \
    GroupDescription: "Network changes Nova makes. Untick either to set it up yourself (you can change these later in nova.toml):"
; VB-CABLE: VB-Audio Software's virtual audio cable, which Echo's microphone
; passthrough plays into. Donationware, not shipped in this installer: setup
; downloads VB-Audio's own package from vb-audio.com (checksum and signature
; checked) and opens VB-Audio's setup window. Hidden when already installed.
Name: "vbcable"; \
    Description: "Install VB-CABLE by VB-Audio Software (www.vb-cable.com, donationware) for Echo's microphone passthrough. Without it, the microphone will not work. VB-Audio's setup opens: click ""Install Driver"""; \
    GroupDescription: "Microphone:"; Check: not VBCableInstalled

[Files]
; Main binaries (relative to .iss location)
Source: "target\release\nova-server.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\nova_shim.dll"; DestDir: "{app}"; Flags: ignoreversion

; Echo signaling relay + the script that registers it and wires nova.toml.
; Without these a reinstall leaves Echo with "no relay" (2026-10-05).
; relay-data\ is NOT shipped: the relay mints its own identity on first run,
; and that folder survives uninstall so the pin stays stable across reinstalls.
Source: "target\release\nova-relay.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "install-relay.ps1"; DestDir: "{app}"; Flags: ignoreversion

; Licences: Nova's own (MIT OR Apache-2.0) plus every bundled third-party
; component's notice. MIT, BSD and Apache all require the notice to travel
; with the binaries, so these ship with every install.
; Only the notices for what THIS installer ships: the host's Rust crates, the
; NVIDIA SDK code in nova_shim.dll, and the Virtual Display Driver. The Echo
; client licences (FFmpeg, Opus, C++/WinRT) ship with the Echo apps instead.
Source: "LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "licenses\RUST_CRATES_HOST.md"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\NVIDIA-Video-Codec-SDK-MIT.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\AMD-AMF-MIT.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\Intel-libvpl-MIT.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\Virtual-Display-Driver-MIT.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\ViGEmBus-BSD-3-Clause.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion

; ViGEmBus 1.22.0 (virtual Xbox 360 controllers), upstream's signed installer,
; unmodified. build-support\fetch-redist.ps1 downloads it and checks its
; SHA-256 and signature; run that before compiling this script. dontcopy: it is
; extracted to {tmp} and run by InstallViGEmBus only when the driver is
; missing, and never left in {app}.
Source: "build-support\redist\ViGEmBus_1.22.0_x64_x86_arm64.exe"; Flags: dontcopy

; Virtual Display Driver files (adjust this path if your VDD folder is elsewhere).
; Never shipped from the upstream package: devcon.exe (Microsoft's tool, not
; ours to redistribute; Nova installs the driver itself with --install-vdd) and
; the Virtual Audio Driver (VAD), which Nova does not use.
Source: "VirtualDisplayDriver\*"; DestDir: "{app}\VirtualDisplayDriver"; Flags: ignoreversion recursesubdirs createallsubdirs; Excludes: "*.pdb,VDD Control.exe,*.iss,devcon.exe,\SignedDrivers\x86\VAD,\SignedDrivers\x86\VAD\*,\SignedDrivers\ARM64\VAD,\SignedDrivers\ARM64\VAD\*"

[InstallDelete]
; Earlier installers shipped these; an upgrade must not leave them behind.
Type: files; Name: "{app}\VirtualDisplayDriver\Dependencies\devcon.exe"
Type: filesandordirs; Name: "{app}\VirtualDisplayDriver\SignedDrivers\x86\VAD"
Type: filesandordirs; Name: "{app}\VirtualDisplayDriver\SignedDrivers\ARM64\VAD"

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
; 1. Install the Virtual Display Driver (this triggers the "doo-doo" noise).
;    Nova creates the Root\MttVDD device and binds MttVDD.inf itself, through
;    SetupAPI; it finds the INF for this CPU under {app}\VirtualDisplayDriver.
;    An existing device is updated rather than duplicated on upgrade.
Filename: "{app}\{#MyAppExeName}"; \
    Parameters: "--install-vdd"; \
    StatusMsg: "Installing the virtual display driver..."; \
    Flags: runhidden waituntilterminated

; 2. Register NovaService (removes any old scheduled task first)
Filename: "{app}\{#MyAppExeName}"; \
    Parameters: "--install-service"; \
    Flags: runhidden waituntilterminated

; 3. Start the service. BeforeServiceStart first installs ViGEmBus when it is
;    missing, opens Windows Defender Firewall for Nova and the relay, and
;    writes the UPnP and Wake-on-LAN checkboxes into nova.toml, so the service
;    starts on a PC that is ready for it. VerifyServiceStarted then waits for
;    the service to run AND for it to start Nova in this desktop session (the
;    tray icon and the pairing PIN dialog live there), and says so if either
;    does not happen instead of finishing as if all were well.
Filename: "{sys}\sc.exe"; Parameters: "start NovaService"; \
    StatusMsg: "Starting Nova..."; \
    BeforeInstall: BeforeServiceStart; AfterInstall: VerifyServiceStarted; \
    Flags: runhidden waituntilterminated

; 4. Register + start the Echo relay, then point nova.toml at it (fills in
;    `[echo.signaling]` only when empty, and restarts the service if it did).
;    Runs after the service so the nova.toml it waits for exists.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; \
    Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\install-relay.ps1"" -AppDir ""{app}"""; \
    Flags: runhidden waituntilterminated; StatusMsg: "Setting up the Echo relay..."


[UninstallRun]
; 0. Stop and unregister the Echo relay
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; \
    Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\install-relay.ps1"" -AppDir ""{app}"" -Uninstall"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveRelay"

; 1. Stop and remove the Nova service first
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall-service"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveService"

; 2. Remove the Virtual Display Driver's device from Windows
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall-vdd"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveVdd"

; 3. Belt-and-suspenders: also remove old scheduled task
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveTask"

; 4. Force kill anything still running
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyAppExeName}"; \
    Flags: runhidden waituntilterminated; RunOnceId: "KillNova"

; 5. Remove the firewall rules Setup added (AddFirewallRule). Deleting by name
;    removes every rule of that name, duplicates included. ViGEmBus is left
;    installed: other software (DS4Windows, Steam) may rely on it, and it has
;    its own entry in Apps & features.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Nova Server (TCP)"""; \
    Flags: runhidden waituntilterminated; RunOnceId: "FwNovaTcp"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Nova Server (UDP)"""; \
    Flags: runhidden waituntilterminated; RunOnceId: "FwNovaUdp"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Nova Echo Relay (TCP)"""; \
    Flags: runhidden waituntilterminated; RunOnceId: "FwRelayTcp"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Nova Echo Relay (UDP)"""; \
    Flags: runhidden waituntilterminated; RunOnceId: "FwRelayUdp"
[Code]
function OnOff(Selected: Boolean): String;
begin
  if Selected then
    Result := 'on'
  else
    Result := 'off';
end;

// The two network checkboxes on the Tasks page -> nova.toml, via
// `nova-server.exe --configure-network`. Runs before the service starts, so
// an unticked change is never made even once. A failure is reported rather
// than ignored, because Nova would otherwise fall back to both being on.
procedure RecordNetworkChoices;
var
  ResultCode: Integer;
  Args: String;
begin
  Args := '--configure-network --upnp=' + OnOff(WizardIsTaskSelected('upnp')) +
          ' --wake-on-lan=' + OnOff(WizardIsTaskSelected('wakeonlan'));
  if not Exec(ExpandConstant('{app}\{#MyAppExeName}'), Args, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
     or (ResultCode <> 0) then
    SuppressibleMsgBox('Nova could not save your UPnP and Wake-on-LAN choices (error ' + IntToStr(ResultCode) + ').' + #13#10#13#10 +
      'Open nova.toml in ' + ExpandConstant('{app}') + ' and set "upnp" and "wake_on_lan" under [network] to true or false, then restart the NovaService service.',
      mbError, MB_OK, IDOK);
end;

var
  ViGEmNeedsRestart: Boolean;

// --- ViGEmBus (virtual Xbox 360 controllers) ---
// The driver registers a kernel service named ViGEmBus; its key is the
// cheapest reliable "already installed" test, and an installed copy (from
// DS4Windows, Steam or an earlier Nova) is left alone.
function ViGEmBusInstalled: Boolean;
begin
  Result := RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\ViGEmBus');
end;

procedure InstallViGEmBus;
var
  ResultCode: Integer;
  SetupExe: String;
begin
  if ViGEmBusInstalled then
  begin
    Log('ViGEmBus is already installed; leaving it alone.');
    exit;
  end;
  WizardForm.StatusLabel.Caption := 'Installing the ViGEmBus controller driver...';
  ExtractTemporaryFile('ViGEmBus_1.22.0_x64_x86_arm64.exe');
  SetupExe := ExpandConstant('{tmp}\ViGEmBus_1.22.0_x64_x86_arm64.exe');
  // An Advanced Installer bundle: /exenoui hides the bootstrapper, /qn and
  // /norestart go to the MSI inside it. Setup is elevated, so this is too.
  if not Exec(SetupExe, '/exenoui /qn /norestart', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    ResultCode := -1;
  Log('ViGEmBus installer exit code: ' + IntToStr(ResultCode));
  if (ResultCode = 3010) or (ResultCode = 1641) then
    ViGEmNeedsRestart := True
  else if (ResultCode <> 0) or (not ViGEmBusInstalled) then
    SuppressibleMsgBox('The ViGEmBus controller driver could not be installed (error ' + IntToStr(ResultCode) + ').' + #13#10#13#10 +
      'Nova will still stream video, audio, mouse and keyboard. For game controllers, install ViGEmBus from ' +
      'https://github.com/nefarius/ViGEmBus/releases and then restart the NovaService service.',
      mbError, MB_OK, IDOK);
end;

// --- VB-CABLE (Echo microphone passthrough) ---
// VB-Audio's driver registers the kernel service VBAudioVACMME.
var
  VBCableNeedsRestart: Boolean;

function VBCableInstalled: Boolean;
begin
  Result := RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\VBAudioVACMME');
end;

procedure InstallVBCable;
var
  ResultCode: Integer;
  LogFile: String;
  Manual: String;
begin
  if VBCableInstalled then
  begin
    Log('VB-CABLE is already installed; leaving it alone.');
    exit;
  end;
  Manual := 'Until VB-CABLE is installed, Echo''s microphone passthrough will not work; everything else does. ' +
    'Install it from https://vb-audio.com/Cable/ (VB-Audio Software, donationware). Nova picks it up within a few seconds, ' +
    'and also offers to install it when a device turns its microphone on.';
  if not WizardIsTaskSelected('vbcable') then
  begin
    Log('VB-CABLE task not selected: microphone passthrough stays off.');
    exit;
  end;
  if WizardSilent then
  begin
    Log('Silent install: VB-CABLE''s setup needs a click, so it is skipped.');
    exit;
  end;
  WizardForm.StatusLabel.Caption := 'Downloading VB-CABLE from VB-Audio. In VB-Audio''s setup window, click "Install Driver"...';
  LogFile := ExpandConstant('{tmp}\vbcable.log');
  // nova-server.exe downloads the pinned package, checks its SHA-256 and
  // VB-Audio's signature, keeps the default speakers and microphone where they
  // are, and runs VB-Audio's setup visibly. 0 = installed, 2 = setup closed
  // without the cable appearing (cancelled or needs a restart), 1/4 = failed.
  if not Exec(ExpandConstant('{app}\{#MyAppExeName}'), '--install-vbcable "' + LogFile + '"', '',
              SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    ResultCode := -1;
  Log('VB-CABLE install exit code: ' + IntToStr(ResultCode));
  if (ResultCode = 0) or (ResultCode = 3) then
    exit;
  if ResultCode = 2 then
  begin
    if VBCableInstalled then
      VBCableNeedsRestart := True
    else
      SuppressibleMsgBox('VB-CABLE was not installed (VB-Audio''s setup was closed).' + #13#10#13#10 + Manual,
        mbInformation, MB_OK, IDOK);
    exit;
  end;
  SuppressibleMsgBox('VB-CABLE could not be downloaded or installed (error ' + IntToStr(ResultCode) + ').' + #13#10#13#10 + Manual,
    mbError, MB_OK, IDOK);
end;

function NeedRestart(): Boolean;
begin
  Result := ViGEmNeedsRestart or VBCableNeedsRestart;
end;

// --- Windows Defender Firewall ---
// Nova runs as a LocalSystem service, so Windows never shows its "allow this
// app" prompt: without these rules every inbound packet (mDNS discovery,
// pairing on 47984/47989, RTSP, ENet control, RTP, Echo) is dropped silently,
// on every profile, and a fresh install's network is usually "Public".
// Program-based rules, so they follow whatever ports nova.toml configures and
// show up by name in "Allow an app through Windows Firewall".
//
// The router is a different matter: never forward 48011 there. echo::rpc
// refuses non-private sources before TLS, and the UPnP mapper deliberately
// maps only the relay's TCP port and the media UDP port. These rules only
// open THIS PC's firewall, which LAN clients need either way.
//
// Deleting by name first removes earlier copies (a reinstall or upgrade would
// otherwise pile up duplicates); netsh exits 1 when there is nothing to
// delete, which is fine.
function AddFirewallRule(const RuleName, ExePath, Protocol: String): Boolean;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\netsh.exe'),
    'advfirewall firewall delete rule name="' + RuleName + '"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := Exec(ExpandConstant('{sys}\netsh.exe'),
    'advfirewall firewall add rule name="' + RuleName + '" dir=in action=allow' +
    ' program="' + ExePath + '" protocol=' + Protocol + ' profile=any enable=yes' +
    ' description="Added by the Nova installer. Removed when Nova is uninstalled."',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0);
  Log('Firewall rule "' + RuleName + '": exit code ' + IntToStr(ResultCode));
end;

procedure ConfigureFirewall;
var
  Ok: Boolean;
begin
  WizardForm.StatusLabel.Caption := 'Allowing Nova through Windows Defender Firewall...';
  Ok := AddFirewallRule('Nova Server (TCP)', ExpandConstant('{app}\nova-server.exe'), 'TCP');
  Ok := AddFirewallRule('Nova Server (UDP)', ExpandConstant('{app}\nova-server.exe'), 'UDP') and Ok;
  // The relay listens on TCP only today; the UDP rule is there so a future
  // UDP listener does not silently need a new installer.
  Ok := AddFirewallRule('Nova Echo Relay (TCP)', ExpandConstant('{app}\nova-relay.exe'), 'TCP') and Ok;
  Ok := AddFirewallRule('Nova Echo Relay (UDP)', ExpandConstant('{app}\nova-relay.exe'), 'UDP') and Ok;
  if not Ok then
    SuppressibleMsgBox('Nova could not add its Windows Defender Firewall rules.' + #13#10#13#10 +
      'If another firewall manages this PC, allow ' + ExpandConstant('{app}\nova-server.exe') + ' and nova-relay.exe ' +
      'to accept incoming connections there; otherwise devices will not find or connect to this PC.',
      mbError, MB_OK, IDOK);
end;

procedure BeforeServiceStart;
begin
  InstallViGEmBus;
  InstallVBCable;
  ConfigureFirewall;
  RecordNetworkChoices;
end;

// After `sc start NovaService`: the service must reach Running, and then start
// Nova in this desktop session, which is the process that owns the tray icon
// and the pairing PIN dialog. Exit 1 = the service did not run within 20 s,
// 2 = it runs but no Nova process appeared in this session within 30 s.
procedure VerifyServiceStarted;
var
  ResultCode: Integer;
  Script: String;
begin
  WizardForm.StatusLabel.Caption := 'Waiting for Nova to start...';
  Script :=
    'try { (Get-Service NovaService -ErrorAction Stop).WaitForStatus(''Running'', [TimeSpan]::FromSeconds(20)) } catch { exit 1 }; ' +
    '$s = (Get-Process -Id $PID).SessionId; ' +
    'for ($i = 0; $i -lt 30; $i++) { ' +
    'if (Get-Process nova-server -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $s }) { exit 0 }; ' +
    'Start-Sleep -Seconds 1 }; exit 2';
  if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
      '-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "' + Script + '"',
      '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    ResultCode := -1;
  Log('Nova start check: exit code ' + IntToStr(ResultCode));
  if ResultCode = 1 then
    SuppressibleMsgBox('Nova''s background service (NovaService) did not start.' + #13#10#13#10 +
      'Details are in ' + ExpandConstant('{app}\nova-service.log') + ' and in Event Viewer (Windows Logs > System). ' +
      'You can try starting it again from the Services app.',
      mbError, MB_OK, IDOK)
  else if ResultCode <> 0 then
    SuppressibleMsgBox('Nova''s service is running, but Nova did not appear on this desktop yet, so its tray icon and pairing dialog may be missing.' + #13#10#13#10 +
      'Signing out and back in usually fixes this. Details are in ' + ExpandConstant('{app}\nova-service.log') + ' and ' + ExpandConstant('{app}\nova.log') + '.',
      mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if CurStep = ssInstall then
  begin
    // Stop the service before copying new files (prevents "file in use" on upgrade)
    Exec(ExpandConstant('{app}\nova-server.exe'), '--uninstall-service', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    
    // Kill any stray host process
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nova-server.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);

    // The relay holds nova-relay.exe open too; the setup script restarts it
    Exec(ExpandConstant('{sys}\schtasks.exe'), '/End /TN NovaEchoRelay', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nova-relay.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    
    Sleep(1500);
  end;
end;