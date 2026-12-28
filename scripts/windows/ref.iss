; Inno Setup 7.1.1. Only the first install uses this wizard.
#if Target == "x86_64-pc-windows-msvc"
  #define NativeOS "x64os"
  #define PlatformName "x64"
#elif Target == "aarch64-pc-windows-msvc"
  #define NativeOS "arm64"
  #define PlatformName "ARM64"
#else
  #error Unsupported ref target
#endif

#ifdef RefSetupTest
  #ifndef FixtureRoot
    #error Test builds require FixtureRoot
  #endif
  #define RefAppID "GDNDZZK.ref.Test"
#else
  #if defined(FixtureRoot) || defined(RefSetupRealGit) || defined(RefSetupShortcuts) || defined(GitFailure)
    #error Fixture options are not available in production
  #endif
  #define RefAppID "GDNDZZK.ref"
#endif
#define AllPackage "ref-all-" + PackageVersion + "-" + Target + ".zip"
#define MaintHash GetSHA256OfFile(Maint)
#define LauncherHash GetSHA256OfFile(Launcher)

[Setup]
AppId={#RefAppID}
AppName=ref
AppVersion={#DisplayVersion}
OutputBaseFilename=ref-setup-{#PackageVersion}-{#Target}
SetupIconFile=..\..\assets\app\ref.ico
SetupArchitecture=x86
ArchitecturesAllowed={#NativeOS}
ArchitecturesInstallIn64BitMode={#NativeOS}
ArchiveExtraction=basic
PrivilegesRequired=lowest
SetupMutex={#RefAppID}.Setup
Uninstallable=yes
UninstallLogMode=new
CreateUninstallRegKey=yes
UninstallDisplayName=ref
UninstallFilesDir={app}\.ref-setup
CloseApplications=no
RestartApplications=no
#ifdef RefSetupTest
ChangesEnvironment=no
#else
ChangesEnvironment=yes
#endif
DefaultDirName={localappdata}\Programs\ref
CreateAppDir=yes
AppendDefaultDirName=no
DirExistsWarning=no
UsePreviousAppDir=no
UsePreviousTasks=no
DisableStartupPrompt=yes
DisableWelcomePage=yes
DisableDirPage=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
ShowLanguageDialog=no
WizardStyle=modern hidebevels
WizardSizePercent=120,130

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "zhCN"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[Files]
Source: "..\..\assets\app\ref.ico"; Flags: dontcopy
Source: "{#Maint}"; DestName: "ref-preflight.exe"; Flags: dontcopy
Source: "{#Manifest}"; DestName: "package.json"; Flags: dontcopy
Source: "{#Payload}"; DestName: "{#AllPackage}"; Flags: dontcopy nocompression
; The maintenance transaction owns all mutable payload and shortcuts, never this log.
Source: "{#Maint}"; DestDir: "{app}\.ref-setup"; DestName: "ref-maint.exe"; Flags: onlyifdoesntexist; Check: IsFreshInstall
Source: "{#Launcher}"; DestDir: "{app}\.ref-setup\bin"; DestName: "ref.exe"; Flags: onlyifdoesntexist; Check: IsFreshInstall

[CustomMessages]
en.Install=Install now
zhCN.Install=立即安装
en.Root=Installation root
zhCN.Root=安装根目录
en.Change=Change
zhCN.Change=更改
en.Options=Customize installation
zhCN.Options=自定义安装
en.RefPath=Add ref to my PATH
zhCN.RefPath=将 ref 添加到用户 PATH
en.Desktop=Create a desktop shortcut
zhCN.Desktop=创建桌面快捷方式
en.Menu=Create Start menu shortcuts
zhCN.Menu=创建开始菜单快捷方式
en.Portable=Install PortableGit
zhCN.Portable=安装 PortableGit
en.GitPath=Add Git to my PATH
zhCN.GitPath=将 Git 添加到用户 PATH
en.AlreadyInstalled=ref is already installed. Check for updates in the app.
zhCN.AlreadyInstalled=ref 已安装。请在应用内检查更新。
en.OrdinaryUser=Run Setup as a standard user, without elevation.
zhCN.OrdinaryUser=请使用普通用户运行安装器，不要以管理员身份运行。
en.ChangeRoot=Change installation root
zhCN.ChangeRoot=更改安装根目录
en.SetupFailed=Installation incomplete. Check the files before uninstalling. Do not start ref.
zhCN.SetupFailed=安装不完整。请勿启动 ref，请核查文件后卸载。
en.RegistrationFailed=ref was installed, but some shortcuts or PATH changes failed. Check your user PATH for concurrent changes. You can open ref-gui.exe from the installation folder.
zhCN.RegistrationFailed=ref 已安装，但快捷方式或 PATH 设置未完成。请核查用户 PATH 是否被其他程序更改。可从安装目录打开 ref-gui.exe。
en.MaintError=Cannot verify the maintenance operation. Check the installation files.
zhCN.MaintError=无法核实维护操作。请检查安装文件。
en.InUse=Close ref and any updater, then try again.
zhCN.InUse=请先关闭 ref 和更新程序，再重试。
en.PathUncertain=PATH may have changed concurrently. Check your user PATH manually.
zhCN.PathUncertain=PATH 可能已被其他程序修改，请手动核查用户 PATH。
en.RefPathPending=Could not verify the ref PATH change. Check your user PATH manually. Updates and uninstall are blocked while this change is unresolved.
zhCN.RefPathPending=无法确认 ref PATH 是否已写入。请手动核查用户 PATH；此项未决期间无法更新或卸载。
en.GitPathUncertain=Could not verify the Git PATH change. Check your user PATH before adding Git manually.
zhCN.GitPathUncertain=无法确认 Git PATH 是否已写入。请先核查用户 PATH，避免重复添加 Git。
en.UninstallStopped=Uninstall stopped. Check the installation folder before trying again.
zhCN.UninstallStopped=卸载已停止。请核查安装目录后重试。
en.Retained=Modified or unrecognized items were kept: %1. Check your installation folder and shortcuts.
zhCN.Retained=已保留 %1 个修改过或无法确认归属的项目。请检查安装目录和快捷方式。
en.InstallPayload=Installing and verifying ref…
zhCN.InstallPayload=正在安装并核验 ref…
en.InstallEntries=Applying your installation options…
zhCN.InstallEntries=正在应用安装选项…
en.Incomplete=ref installation incomplete
zhCN.Incomplete=ref 安装未完成
en.Partial=ref installed with issues
zhCN.Partial=ref 已安装，部分选项未完成
en.PathManual=Check these PATH entries:
zhCN.PathManual=请核查以下 PATH 项：
en.InvalidOptions=Invalid, conflicting or repeated options. Use /ROOT for the installation root.
zhCN.InvalidOptions=参数无效、冲突或重复。请只用 /ROOT 指定安装根目录。
en.InvalidRoot=Choose a local, private installation root. Avoid system, temporary and download folders.
zhCN.InvalidRoot=请选择本机的非公共安装根目录，避开系统、临时和下载目录。
en.ChooseParent=Select the parent folder of %1 instead.
zhCN.ChooseParent=请选择 %1 的上一级目录。
en.Unsafe=Cannot verify folder identity or permissions. Choose a different installation root.
zhCN.Unsafe=无法核实目录身份或权限，请更改安装根目录。
en.Occupied=This location is occupied or unreadable. Nothing will be overwritten. Choose a different installation root.
zhCN.Occupied=该位置已被占用或无法读取，不会覆盖。请更改安装根目录。
en.NoAccess=Cannot write to this folder. Choose a different installation root.
zhCN.NoAccess=无法写入此目录。请更改安装根目录。
en.NoSpace=Not enough disk space, or the installation path is too long.
zhCN.NoSpace=磁盘空间不足或安装路径过长。
en.PathConflict=An existing command takes priority. Clear the PATH option or resolve the conflict and check again.
zhCN.PathConflict=已有同名命令优先。请取消对应的 PATH 选项，或处理冲突后重新检查。
en.UnknownCommand=Cannot verify command priority for %1. Clear this PATH option or check your existing PATH.
zhCN.UnknownCommand=无法安全核实 %1 的查找顺序。请取消对应的 PATH 选项，或检查已有 PATH。
en.Notices=Third-party notices
zhCN.Notices=第三方声明
en.CheckAgain=Check again
zhCN.CheckAgain=重新检查
en.GitUnavailable=Cannot safely determine whether PortableGit is needed. Check your PATH or install ref only.
zhCN.GitUnavailable=无法确认是否需要 PortableGit。请检查 PATH 或仅安装 ref。
en.GitChanged=Git, Git Bash or the persistent PATH changed during installation. Check the selected commands. No PATH changes were made.
zhCN.GitChanged=安装期间 Git、Git Bash 或持久 PATH 发生变化。请核查命令来源。本次未更改 PATH。
en.GitExists=A usable Git installation already exists. PortableGit was not installed.
zhCN.GitExists=已有可用的 Git，未另装 PortableGit。
en.GitFailed=Could not install PortableGit
zhCN.GitFailed=未能安装 PortableGit
en.Gitdownload=Downloading PortableGit
zhCN.Gitdownload=正在下载 PortableGit
en.Gitcheck=Verifying download
zhCN.Gitcheck=正在校验下载文件
en.Gitextract=Extracting PortableGit
zhCN.Gitextract=正在解压 PortableGit
en.Gitinit=Initializing PortableGit
zhCN.Gitinit=正在初始化 PortableGit
en.Gitpublish=Installing PortableGit
zhCN.Gitpublish=正在安装 PortableGit
en.GitSource=Source and release
zhCN.GitSource=源码及发布页
en.GitLicense=Licenses
zhCN.GitLicense=许可证
en.Retry=Retry
zhCN.Retry=重试
en.RefOnly=Install ref only
zhCN.RefOnly=仅安装 ref
en.Cancel=Cancel
zhCN.Cancel=取消
en.OpenFolder=Open installation folder
zhCN.OpenFolder=打开安装目录
en.Finished=ref installed
zhCN.Finished=ref 安装完成
en.MissingBash=Git Bash was not found. Bash tools may not work.
zhCN.MissingBash=未找到 Git Bash，bash 工具可能不可用。
en.CheckGitPath=Check that your user PATH includes:
zhCN.CheckGitPath=请检查用户 PATH 是否包含：
en.NewTerminal=Reopen your terminal host or IDE. When your work is done, exit any old ref-server normally to avoid updating another installation.
zhCN.NewTerminal=请完全退出并重开终端宿主或 IDE。待工作结束后正常退出旧 ref-server，以免更新到其他目录。

[Code]
type
  TGitProbe = record
    FirstGit, Bash, Root, Source, Conflict: String;
    Usable: Boolean;
  end;
  TGitBoundItem = record
    Rel, SourceID, FinalID, SHA256, Stamp: String;
    Size: Int64;
    Links: Cardinal;
    IsDir, CreatedFinal, Moved: Boolean;
  end;
  TGitBoundItems = array of TGitBoundItem;
  TGitStage = record
    Root, FinalDir, ParentID, PrivateID, OriginalID, FinalID, Notice: String;
    Pending: TGitBoundItems;
    BaseBound, Ready, CreatedFinal, Busy, Committed: Boolean;
  end;
  TPathValue = record
    Exists: Boolean;
    Kind: Cardinal;
    Raw: String;
  end;
  TPathPlan = record
    Before, After, Machine: TPathValue;
    Requested, Added, Conflicts: TArrayOfString;
    AddedSeparator, Removal: Boolean;
  end;
  TInstallPlan = record
    RootDir, AppDir, Target, Version: String;
    WantRefPath, WantPortable, WantGitPath, WantDesktop, WantStartMenu: Boolean;
    Expanded, Fresh: Boolean;
    Git: TGitProbe;
    Paths: TPathPlan;
  end;
  TOwnership = record
    Schema: Integer;
    InstallId, AppDir, Target, Kind, AddedRefPath: String;
    PathExisted, AddedSeparator: Boolean;
  end;

const
  MiB = 1048576;
  VolumeMarginMiB = 64;
  SevenZipHeaderBytes = 32;
  ExitRegistration = 20;
  ExitIncomplete = 21;

var
  InstallPlan: TInstallPlan;
  PendingGit: TGitStage;
  GitPage: TOutputProgressWizardPage;
  StopGit, GitSourceButton, GitLicenseButton: TNewButton;
  StopGitRequested, ExitRequested: Boolean;
  RootEdit: TNewEdit;
  InstallButton, OptionsButton: TNewButton;
  PageTop, PageHeight, CancelLeft: Integer;
  RefPathCheck, DesktopCheck, MenuCheck, PortableCheck, GitPathCheck: TNewCheckBox;
  ProblemControl: TWinControl;
  InitialRoot, LayoutError: String;
  PlannedGitSearch, StagedGitId, StagedBashId: String;
  SetupResult: Integer;

procedure OpenLocation(Value: String);
var
  ErrorCode: Integer;
begin
  if not ShellExec('open', Value, '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode) then
    MsgBox(SysErrorMessage(ErrorCode) + #13#10 + Value, mbError, MB_OK);
end;

function NewButton(ParentControl: TWinControl; Text: String;
  X, Y, W: Integer; Handler: TNotifyEvent): TNewButton;
begin
  Result := TNewButton.Create(WizardForm);
  Result.Parent := ParentControl;
  Result.Caption := Text;
  Result.SetBounds(X, Y, W, WizardForm.CancelButton.Height);
  Result.OnClick := Handler;
end;

procedure GitSourceClick(Sender: TObject);
begin
  OpenLocation('https://github.com/git-for-windows/git/releases/tag/v2.56.1.windows.2');
end;

procedure GitLicenseClick(Sender: TObject);
begin
  OpenLocation('https://gitforwindows.org/FAQ#licenses');
end;

procedure StopGitClick(Sender: TObject);
begin
  StopGitRequested := True;
  StopGit.Enabled := False;
end;

procedure CreateGitPage;
var
  Y, W: Integer;
begin
  GitPage := CreateOutputProgressPage('PortableGit 2.56.1.2', 'Git for Windows · GitHub');
  Y := GitPage.ProgressBar.Top + GitPage.ProgressBar.Height + ScaleY(20);
  W := GitPage.SurfaceWidth div 3;
  GitSourceButton := NewButton(GitPage.Surface, CustomMessage('GitSource'),
    0, Y, W - ScaleX(6), @GitSourceClick);
  GitLicenseButton := NewButton(GitPage.Surface, CustomMessage('GitLicense'),
    W, Y, W - ScaleX(6), @GitLicenseClick);
  StopGit := NewButton(GitPage.Surface, CustomMessage('Cancel'), 2 * W, Y, W, @StopGitClick);
end;

function GitProgress(Phase: String; Progress, ProgressMax: Int64): Boolean;
var
  Amount: String;
  Percent: Integer;
begin
  Result := True;
  if WizardSilent then exit;
  if Phase = 'publish' then begin
    WizardForm.StatusLabel.Caption := CustomMessage('Gitpublish');
    WizardForm.FilenameLabel.Caption := PendingGit.FinalDir;
    exit;
  end;

  GitSourceButton.Enabled := Phase <> 'init';
  GitLicenseButton.Enabled := Phase <> 'init';
  Amount := '';
  if (Phase = 'download') or (Phase = 'extract') then
    Amount := Format('%.1f MiB', [Progress / MiB]);
  if ProgressMax > 0 then begin
    Percent := (Progress * 100) div ProgressMax;
    Amount := Amount + '  ' + IntToStr(Percent) + '%';
    GitPage.SetProgress(Percent, 100);
  end else
    GitPage.SetProgress(0, 0);
  GitPage.SetText(CustomMessage('Git' + Phase), Amount);
  Result := not StopGitRequested;
end;

#include "user-path.iss"
#include "portable-git.iss"

function ParseSetupArguments(var Plan: TInstallPlan): Boolean;
var
  I, Eq: Integer;
  Arg, Key, Value, Seen: String;
  Enabled: Boolean;
begin
  Result := False;
  Seen := '|';
  for I := 1 to ParamCount do begin
    Arg := ParamStr(I);
    Eq := Pos('=', Arg);
    Key := UpperCase(Arg);
    if Eq > 0 then Key := Copy(Key, 1, Eq - 1);
    if Pos('|' + Key + '|', Seen) > 0 then exit;
    Seen := Seen + Key + '|';

    if Eq = 0 then begin
      if (Key = '/SILENT') or (Key = '/VERYSILENT') then begin
        if Pos('|silent-mode|', Seen) > 0 then exit;
        Seen := Seen + 'silent-mode|';
        continue;
      end;
      if (Key = '/SP-') or (Key = '/SUPPRESSMSGBOXES') or
         (Key = '/NORESTART') or (Key = '/LOG') then continue;
      exit;
    end;

    Value := Copy(Arg, Eq + 1, Length(Arg));
    if Value = '' then exit;
    if Key = '/ROOT' then begin
      InitialRoot := Value;
      continue;
    end;
    if Key = '/LANG' then begin
      if not (SameText(Value, 'en') or SameText(Value, 'zhCN')) then exit;
      continue;
    end;
    if not WizardSilent then exit;
    Enabled := SameText(Value, 'yes');
    if not Enabled and not SameText(Value, 'no') then exit;
    if Key = '/REFPATH' then Plan.WantRefPath := Enabled
    else if Key = '/PORTABLEGIT' then Plan.WantPortable := Enabled
    else if Key = '/GITPATH' then Plan.WantGitPath := Enabled
    else exit;
  end;
  Result := not Plan.WantGitPath or Plan.WantPortable;
end;

function InsideFolder(Value, Folder: String): Boolean;
begin
  Result := (Folder <> '') and PathStartsWith(AddBackslash(Value), AddBackslash(Folder), True);
end;

function RestrictedLocation(Value: String): Boolean;
var
  Downloads: String;
begin
  Result := InsideFolder(Value, ExpandConstant('{win}')) or
    InsideFolder(Value, ExpandConstant('{commonpf64}')) or
    InsideFolder(Value, ExpandConstant('{commonpf32}')) or
    InsideFolder(Value, ExpandConstant('{commonappdata}')) or
    InsideFolder(Value, GetTempDir) or
    InsideFolder(Value, ExpandConstant('{localappdata}\Temp')) or
    InsideFolder(Value, GetEnv('PUBLIC')) or
    InsideFolder(Value, GetEnv('USERPROFILE') + '\Downloads');
  if Result then exit;
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders',
    '{374DE290-123F-4565-9164-39C4925E467B}', Downloads) then
    Result := InsideFolder(Value, Downloads);
end;

function ResolveLayout(Value: String; var Plan: TInstallPlan): String;
var
  Leaf: String;
begin
  Plan.Fresh := False;
  Plan.RootDir := '';
  Plan.AppDir := '';
  WizardForm.DirEdit.Text := '';
  Result := CustomMessage('InvalidRoot');
  while (Length(Value) > 3) and (Copy(Value, Length(Value), 1) = '\') do
    Delete(Value, Length(Value), 1);
  if (Length(Value) < 4) or (Copy(Value, 2, 2) <> ':\') then exit;
  if Pos(UpperCase(Copy(Value, 1, 1)), 'ABCDEFGHIJKLMNOPQRSTUVWXYZ') = 0 then exit;
  if PathHasInvalidCharacters(Value, True) or (Pos('/', Value) <> 0) or
     (Pos('\\', Value) <> 0) or RestrictedLocation(Value) then exit;
#ifdef RefSetupTest
  if not InsideFolder(Value, '{#FixtureRoot}') then exit;
#endif
  Leaf := ExtractFileName(Value);
  if SameText(Leaf, 'ref') or SameText(Leaf, 'git') then begin
    Result := FmtMessage(CustomMessage('ChooseParent'), [Leaf]);
    exit;
  end;
  { Inno may reconnect a mapped drive before NextButtonClick, even in silent mode. }
  if ProbeLocalDirectory(Value + '\ref') = LocalFileUnknown then exit;
  Plan.RootDir := Value;
  Plan.AppDir := Value + '\ref';
  WizardForm.DirEdit.Text := Plan.AppDir;
  Result := '';
end;

function StandardBases: TArrayOfString;
begin
#ifdef RefSetupTest
  Result := ['{#FixtureRoot}\Base1', '{#FixtureRoot}\Base2',
             '{#FixtureRoot}\Base3', '{#FixtureRoot}\Base4'];
#else
  { Native ProgramFiles and ProgramW6432 refer to the same standard directory. }
  Result := [ExpandConstant('{commonpf64}'), ExpandConstant('{commonpf32}'),
             ExpandConstant('{localappdata}')];
#endif
end;

function ProcessPath: String;
begin
#ifdef RefSetupTest
  if not RegQueryStringValue(HKCU, 'Software\GDNDZZK.ref.Test\Process', 'Path', Result) then
    Result := '';
#else
  Result := GetEnv('PATH');
#endif
end;

function DetectGit(var Plan: TInstallPlan): Boolean;
var
  Bases: TArrayOfString;
  Active: TGitProbe;
  Unknown: TGitProbe;
begin
  Bases := StandardBases;
  Active := ProbeGit(ProcessPath, Bases);
  try
    PlannedGitSearch := PersistentPath(ReadPath(True), ReadPath(False));
    Plan.Git := ProbeGit(PlannedGitSearch, Bases);
    if not Plan.Git.Usable and Active.Usable then
      Log('Git is available only in this process environment.');
    Result := Plan.Git.Source <> 'unknown';
  except
    Unknown.Source := 'unknown';
    Plan.Git := Unknown;
    Log(CustomMessage('GitUnavailable'));
    Result := False;
  end;
end;

function PlanEntries(var Plan: TInstallPlan): String;
var
  Requested: TArrayOfString;
  Conflict: String;
  Empty: TPathPlan;
begin
  Result := '';
  Plan.Paths := Empty;
  if not (Plan.WantRefPath or Plan.WantGitPath) then exit;
  if Plan.WantRefPath then begin
    ProblemControl := RefPathCheck;
    Requested := [Plan.AppDir + '\.ref-setup\bin'];
  end else
    ProblemControl := GitPathCheck;
  if Plan.WantGitPath then begin
    SetArrayLength(Requested, GetArrayLength(Requested) + 1);
    Requested[High(Requested)] := Plan.RootDir + '\git\cmd';
  end;
  try
#if defined(RefSetupTest) && defined(RefLateTrace)
    { Include both ReadPath arguments, but never DetectGit or preparation. }
    LateTracePlanning := LateTraceGate = LateSelect;
    if LateTracePlanning then LateTraceFault := LatePlanError;
#endif
    Plan.Paths := PlanPath(ReadPath(True), ReadPath(False), Requested);
#if defined(RefSetupTest) && defined(RefLateTrace)
    LateTracePlanning := False;
#endif
    if GetArrayLength(Plan.Paths.Conflicts) = 0 then exit;
    Conflict := Plan.Paths.Conflicts[0];
    if SameText(ChangeFileExt(ExtractFileName(Conflict), ''), 'git') then
      ProblemControl := GitPathCheck;
    if PathStartsWith(Conflict, 'unknown\', False) then begin
      Result := FmtMessage(CustomMessage('UnknownCommand'), [ExtractFileName(Conflict)]);
#if defined(RefSetupTest) && defined(RefLateTrace)
      if LateTraceGate = LateSelect then LateTraceFault := LateAmbiguous;
#endif
    end else begin
      Result := CustomMessage('PathConflict') + #13#10 + Conflict;
#if defined(RefSetupTest) && defined(RefLateTrace)
      if LateTraceGate = LateSelect then LateTraceFault := LateShadow;
#endif
    end;
  except
    Result := GetExceptionMessage;
#if defined(RefSetupTest) && defined(RefLateTrace)
    LateTracePlanning := False;
#endif
  end;
end;

procedure ShowOption(Box: TNewCheckBox; Show: Boolean);
begin
  Box.Visible := Show;
  Box.TabStop := Show;
end;

procedure RefreshOptions(var Plan: TInstallPlan);
var
  OfferGit: Boolean;
begin
  if Plan.Expanded then OptionsButton.Caption := '▾  ' + CustomMessage('Options')
  else OptionsButton.Caption := '▸  ' + CustomMessage('Options');
  OfferGit := Plan.Expanded and not Plan.Git.Usable;
  ShowOption(RefPathCheck, Plan.Expanded);
  ShowOption(DesktopCheck, Plan.Expanded);
  ShowOption(MenuCheck, Plan.Expanded);
  ShowOption(PortableCheck, OfferGit);
  ShowOption(GitPathCheck, OfferGit);
  GitPathCheck.Enabled := OfferGit and PortableCheck.Checked;
  if WizardSilent then exit;

  Plan.WantRefPath := RefPathCheck.Checked;
  Plan.WantDesktop := DesktopCheck.Checked;
  Plan.WantStartMenu := MenuCheck.Checked;
  Plan.WantPortable := not Plan.Git.Usable and PortableCheck.Checked;
  Plan.WantGitPath := Plan.WantPortable and GitPathCheck.Checked;
end;

procedure ToggleOptions(Sender: TObject);
begin
  InstallPlan.Expanded := not InstallPlan.Expanded;
  RefreshOptions(InstallPlan);
end;

procedure OptionChanged(Sender: TObject);
begin
  RefreshOptions(InstallPlan);
end;

procedure RootChanged(Sender: TObject);
begin
  LayoutError := ResolveLayout(RootEdit.Text, InstallPlan);
  InstallButton.Caption := CustomMessage('Install');
  RefreshOptions(InstallPlan);
end;

procedure BrowseRoot(Sender: TObject);
var
  Folder: String;
begin
  LayoutError := ResolveLayout(RootEdit.Text, InstallPlan);
  if LayoutError = '' then Folder := InstallPlan.RootDir else Folder := '';
  if BrowseForFolder(CustomMessage('Root'), Folder, False) then
    RootEdit.Text := Folder;
end;

procedure ShowProblem(Reason: String);
begin
  Log(Reason);
  if WizardSilent then exit;
  if ProblemControl <> RootEdit then begin
    InstallPlan.Expanded := True;
    RefreshOptions(InstallPlan);
  end;
  if (ProblemControl = RefPathCheck) or (ProblemControl = GitPathCheck) then
    InstallButton.Caption := CustomMessage('CheckAgain');
  MsgBox(Reason, mbError, MB_OK);
  if ProblemControl.CanFocus then WizardForm.ActiveControl := ProblemControl;
end;

procedure InstallClick(Sender: TObject);
begin
  { Inno validates the hidden DirEdit before NextButtonClick. }
  LayoutError := ResolveLayout(RootEdit.Text, InstallPlan);
  if LayoutError <> '' then begin
    ProblemControl := RootEdit;
    ShowProblem(LayoutError);
    exit;
  end;
  WizardForm.NextButton.OnClick(nil);
end;

function FirstPageLabel(Text: String; Y: Integer; Heading: Boolean): TNewStaticText;
begin
  Result := TNewStaticText.Create(WizardForm);
  Result.Parent := WizardForm.SelectDirPage;
  Result.AutoSize := True;
  if Heading then begin
    Result.Font.Size := WizardForm.Font.Size + 7;
    Result.Font.Style := [fsBold];
  end;
  Result.Caption := Text;
  Result.Top := Y;
  Result.Left := (WizardForm.InnerNotebook.Width - Result.Width) div 2;
end;

function NewOption(Key: String; Y, Height: Integer; Selected: Boolean): TNewCheckBox;
var
  W: Integer;
begin
  W := WizardForm.InnerNotebook.Width;
  Result := TNewCheckBox.Create(WizardForm);
  Result.Parent := WizardForm.SelectDirPage;
  Result.SetBounds(W div 6, Y, W * 2 div 3, Height);
  Result.Caption := CustomMessage(Key);
  Result.Checked := Selected;
  Result.OnClick := @OptionChanged;
end;

function CreateHeading: Integer;
var
  Logo: TBitmapImage;
  Title, VersionLabel: TNewStaticText;
begin
  ExtractTemporaryFile('ref.ico');
  Logo := TBitmapImage.Create(WizardForm);
  Logo.Parent := WizardForm.SelectDirPage;
  Logo.Width := ScaleX(56);
  Logo.Height := Logo.Width;
  if not InitializeBitmapImageFromIcon(Logo, ExpandConstant('{tmp}\ref.ico'),
    clNone, [32, 48, 64, 96, 128]) then RaiseException('ref.ico');
  Logo.Top := ScaleY(8);
  Logo.Left := (WizardForm.InnerNotebook.Width - Logo.Width) div 2;
  Title := FirstPageLabel('ref', Logo.Top + Logo.Height, True);
  VersionLabel := FirstPageLabel(InstallPlan.Version + ' · Windows {#PlatformName}',
    Title.Top + Title.Height + ScaleY(2), False);
  Result := VersionLabel.Top + VersionLabel.Height + ScaleY(14);
end;

procedure CreateFirstPage;
var
  W, Y, ButtonW, Gap, Row, X: Integer;
  LabelRoot: TNewStaticText;
begin
  WizardForm.SelectDirBitmapImage.Visible := False;
  WizardForm.SelectDirLabel.Visible := False;
  WizardForm.SelectDirBrowseLabel.Visible := False;
  WizardForm.DiskSpaceLabel.Visible := False;
  WizardForm.DirEdit.Visible := False;
  WizardForm.DirBrowseButton.Visible := False;
  PageTop := WizardForm.InnerNotebook.Top;
  PageHeight := WizardForm.InnerNotebook.Height;
  CancelLeft := WizardForm.CancelButton.Left;
  W := WizardForm.InnerNotebook.Width;
  Gap := ScaleX(8);
  Y := CreateHeading;
  ButtonW := W div 3;
  InstallButton := NewButton(WizardForm.SelectDirPage, CustomMessage('Install'),
    (W - ButtonW) div 2, Y, ButtonW, @InstallClick);
  InstallButton.Height := WizardForm.NextButton.Height + ScaleY(10);
  InstallButton.Font.Style := [fsBold];

  Y := Y + InstallButton.Height + ScaleY(16);
  LabelRoot := FirstPageLabel(CustomMessage('Root'), Y, False);
  LabelRoot.Left := 0;
  X := LabelRoot.Width + Gap;
  ButtonW := WizardForm.DirBrowseButton.Width;
  RootEdit := TNewEdit.Create(WizardForm);
  RootEdit.Parent := WizardForm.SelectDirPage;
  LabelRoot.FocusControl := RootEdit;
  RootEdit.SetBounds(X, Y, W - X - Gap - ButtonW, WizardForm.DirEdit.Height);
  LabelRoot.Top := Y + (RootEdit.Height - LabelRoot.Height) div 2;
  NewButton(WizardForm.SelectDirPage, CustomMessage('Change'), W - ButtonW,
    Y + (RootEdit.Height - WizardForm.CancelButton.Height) div 2, ButtonW, @BrowseRoot);

  Y := Y + RootEdit.Height + ScaleY(12);
  OptionsButton := NewButton(WizardForm.SelectDirPage, '', W div 4, Y, W div 2, @ToggleOptions);
  Y := Y + OptionsButton.Height + ScaleY(6);
  Row := (PageHeight + PageTop - Y - ScaleY(12)) div 5;
  if Row > WizardForm.NextButton.Height then Row := WizardForm.NextButton.Height;
  RefPathCheck := NewOption('RefPath', Y, Row, True);
  DesktopCheck := NewOption('Desktop', Y + Row, Row, True);
  MenuCheck := NewOption('Menu', Y + 2 * Row, Row, True);
  PortableCheck := NewOption('Portable', Y + 3 * Row, Row, not InstallPlan.Git.Usable);
  GitPathCheck := NewOption('GitPath', Y + 4 * Row, Row, True);
  RootEdit.Text := InitialRoot;
  RootEdit.OnChange := @RootChanged;
  RootChanged(nil);
end;

procedure SetFirstPage(First: Boolean);
begin
  if WizardSilent then exit;
  WizardForm.MainPanel.Visible := not First;
  WizardForm.NextButton.Default := not First;
  InstallButton.Default := First;
  if First then begin
    WizardForm.InnerNotebook.Top := 0;
    WizardForm.InnerNotebook.Height := PageHeight + PageTop;
    WizardForm.NextButton.Visible := False;
    { Inno routes window close through CancelButton.CanFocus. }
    WizardForm.CancelButton.TabStop := False;
    WizardForm.CancelButton.Left := -WizardForm.CancelButton.Width;
    WizardForm.ActiveControl := InstallButton;
  end else begin
    WizardForm.InnerNotebook.Top := PageTop;
    WizardForm.InnerNotebook.Height := PageHeight;
    WizardForm.CancelButton.Left := CancelLeft;
    WizardForm.CancelButton.TabStop := True;
  end;
end;

const
  RefUninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#RefAppID}_is1';
  RegistryNotFound = 2;
  ReadNativeKey = $20119;  { KEY_READ | KEY_WOW64_64KEY }
  CloseWizard = $0010;    { WM_CLOSE }
  EntriesTokenQuery = $0008;
  TokenUserClass = 1;
  InsufficientBuffer = 122;
  MutexAlreadyExists = 183;

var
  EntriesMutex: NativeUInt;

function RefOpenKey(Key: HKEY; Name: String; Options, Access: Cardinal; var Handle: HKEY): Integer;
  external 'RegOpenKeyExW@advapi32.dll stdcall';
function RefCloseKey(Handle: HKEY): Integer;
  external 'RegCloseKey@advapi32.dll stdcall';

function EntriesProcess: NativeInt;
  external 'GetCurrentProcess@kernel32.dll stdcall setuponly';
function EntriesToken(Process: NativeInt; Access: DWORD; var Token: NativeUInt): BOOL;
  external 'OpenProcessToken@advapi32.dll stdcall setuponly';
function EntriesTokenInfo(Token: NativeUInt; Kind: DWORD; Info: NativeUInt;
  Capacity: DWORD; var Bytes: DWORD): BOOL;
  external 'GetTokenInformation@advapi32.dll stdcall setuponly';
function EntriesAlloc(Flags: DWORD; Bytes: NativeUInt): NativeUInt;
  external 'LocalAlloc@kernel32.dll stdcall setuponly';
function EntriesFree(Memory: NativeUInt): NativeUInt;
  external 'LocalFree@kernel32.dll stdcall setuponly';
procedure EntriesReadSid(var Sid: NativeUInt; Source, Bytes: NativeUInt);
  external 'RtlMoveMemory@kernel32.dll stdcall setuponly';
function EntriesSidText(Sid: NativeUInt; var Text: NativeUInt): BOOL;
  external 'ConvertSidToStringSidW@advapi32.dll stdcall setuponly';
function EntriesTextLength(Text: NativeUInt): Integer;
  external 'lstrlenW@kernel32.dll stdcall setuponly';
procedure EntriesReadText(Dest: String; Source, Bytes: NativeUInt);
  external 'RtlMoveMemory@kernel32.dll stdcall setuponly';
function EntriesCreate(Security: NativeUInt; Owner: BOOL; Name: String): NativeUInt;
  external 'CreateMutexW@kernel32.dll stdcall setuponly';
function EntriesClose(Handle: NativeUInt): BOOL;
  external 'CloseHandle@kernel32.dll stdcall setuponly';

function CurrentUserSid: String;
var
  Token, Buffer, Sid, Text: NativeUInt;
  Capacity, Bytes: DWORD;
  Count: Integer;
begin
  Result := '';
  if not EntriesToken(EntriesProcess, EntriesTokenQuery, Token) then exit;
  try
    if EntriesTokenInfo(Token, TokenUserClass, 0, 0, Capacity) then exit;
    if (DLLGetLastError <> InsufficientBuffer) or (Capacity < SizeOf(Sid)) then exit;
    { TOKEN_USER starts with a pointer into this buffer. Keep it pinned through conversion. }
    Buffer := EntriesAlloc(0, Capacity);
    if Buffer = 0 then exit;
    try
      if not EntriesTokenInfo(Token, TokenUserClass, Buffer, Capacity, Bytes) then exit;
      EntriesReadSid(Sid, Buffer, SizeOf(Sid));
      if not EntriesSidText(Sid, Text) then exit;
      try
        Count := EntriesTextLength(Text);
        if Count <= 0 then exit;
        SetLength(Result, Count);
        EntriesReadText(Result, Text, Count * 2);  { UTF-16 }
      finally
        if EntriesFree(Text) <> 0 then Result := '';
      end;
    finally
      if EntriesFree(Buffer) <> 0 then Result := '';
    end;
  finally
    if not EntriesClose(Token) then Result := '';
  end;
end;

procedure EndEntries;
begin
  if EntriesMutex = 0 then exit;
  if not EntriesClose(EntriesMutex) then Log(SysErrorMessage(DLLGetLastError));
  EntriesMutex := 0;
end;

function BeginEntries: Boolean;
var
  Sid: String;
  Status: DWORD;
begin
  Result := False;
  Sid := CurrentUserSid;
  if Sid = '' then exit;
  { Existence is the signal. Neither setup nor removal waits on the other. }
  EntriesMutex := EntriesCreate(0, False, 'Global\{#RefAppID}.Entries.' + Sid);
  Status := DLLGetLastError;
  if EntriesMutex = 0 then begin
    Log(SysErrorMessage(Status));
    exit;
  end;
  if Status = MutexAlreadyExists then EndEntries else Result := True;
end;

function CheckFirstInstall: String;
var
  Key: HKEY;
  Status: Integer;
begin
  Result := '';
  Status := RefOpenKey(HKCU, RefUninstallKey, 0, ReadNativeKey, Key);
  if Status = RegistryNotFound then exit;
  if Status = 0 then begin
    Status := RefCloseKey(Key);
    Result := CustomMessage('AlreadyInstalled');
  end;
  if Status <> 0 then Result := SysErrorMessage(Status);
end;

function InitializeSetup: Boolean;
var
  Reason: String;
begin
#if defined(RefSetupTest) && defined(RefLateTrace)
  LateTraceGate := LateInit;
#endif
  SetupResult := ExitIncomplete;
  InstallPlan.Target := '{#Target}';
  InstallPlan.Version := '{#DisplayVersion}';
#ifdef RefSetupTest
  InitialRoot := '{#FixtureRoot}\Programs';
#else
  InitialRoot := ExpandConstant('{localappdata}\Programs');
#endif
#ifdef RefSetupShortcuts
  InstallPlan.WantDesktop := True;
  InstallPlan.WantStartMenu := True;
#endif
  if IsAdmin then Reason := CustomMessage('OrdinaryUser')
  else if not ParseSetupArguments(InstallPlan) then begin
#if defined(RefSetupTest) && defined(RefLateTrace)
    LateTraceGate := LateArgs;
#endif
    Reason := CustomMessage('InvalidOptions');
  end else Reason := CheckFirstInstall;
  Result := Reason = '';
#if defined(RefSetupTest) && defined(RefLateTrace)
  if Result then LateTraceGate := LateInitOK
  else if LateTraceGate <> LateArgs then LateTraceGate := LateInitRefuse;
#endif
  if not Result then begin
    if WizardSilent then Log(Reason) else MsgBox(Reason, mbError, MB_OK);
  end;
end;

procedure InitializeWizard;
begin
#if defined(RefSetupTest) && defined(RefLateTrace)
  LateTraceGate := LateWizard;
#endif
  ExtractTemporaryFile('ref-preflight.exe');
  DetectGit(InstallPlan);
  CreateFirstPage;
  CreateGitPage;
#if defined(RefSetupTest) && defined(RefLateTrace)
  LateTraceGate := LateWizardOK;
#endif
end;

type
  TMaintReport = record
    Code: Integer;
    Field, InstallId: String;
    Created, Added, Existed, Separator, Desktop, Menu, Pending: Boolean;
    Kept, OSError: Cardinal;
  end;

const
  MaintProtocolError = 10;
  MaintBusy = 12;
  MaintUnsafe = 13;
  MaintConflict = 14;
  MaintSpace = 15;
  MaintRegistry = 17;
  MaintIO = 18;
  MaintRecovery = 19;
  MaxReport = 512;
  MaxInstallPath = 259;
  PreflightExe = '{tmp}\ref-preflight.exe';
  MaintExe = '{app}\.ref-setup\ref-maint.exe';
  LauncherExe = '{app}\.ref-setup\bin\ref.exe';

var
  BoundId, StageError: String;
  CreatedApp, ChangedEnvironment: Boolean;
  KeptItems: Cardinal;
#ifdef RefSetupTest
  ReportInjected: Boolean;
#endif

function Bit(Value: Boolean): String;
begin
  if Value then Result := '1' else Result := '0';
end;

function ReadNumber(S: String; var Value: Cardinal): Boolean;
var
  N: Int64;
begin
  N := StrToInt64Def(S, -1);
  Result := (N >= 0) and (N <= 4294967295) and (IntToStr(N) = S);
  if Result then Value := N;
end;

function ValidInstallId(Value: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  if (Length(Value) <> 32) or (Value = StringOfChar('0', 32)) then exit;
  for I := 1 to Length(Value) do
    if Pos(Value[I], '0123456789abcdef') = 0 then exit;
  Result := True;
end;

function ValidMaintFields(Verb: String; const Report: TMaintReport): Boolean;
var
  NoEntries: Boolean;
begin
  Result := False;
  if (Verb = 'preflight') and (Report.InstallId <> '-') then exit;
  if (BoundId <> '') and (Report.InstallId <> BoundId) then exit;
  if (BoundId <> '') or ((Verb = 'init') and (Report.InstallId <> '-')) then
    if Report.Created <> CreatedApp then exit;
  if not Report.Added and (Report.Existed or Report.Separator) then exit;
  NoEntries := not (Report.Added or Report.Desktop or Report.Menu);
  if Report.Code <> 0 then begin
    if (Report.InstallId = '-') and Report.Created then exit;
    Result := NoEntries and not Report.Pending and (Report.Kept = 0);
    exit;
  end;
  if (Report.Field <> 'none') or (Report.OSError <> 0) then exit;
  if (Verb <> 'preflight') and (Report.InstallId = '-') then exit;
  if (Verb <> 'remove-execute') and (Report.Kept <> 0) then exit;

  if (Verb = 'preflight') or (Verb = 'init') or (Verb = 'remove-execute') then
    Result := NoEntries and not Report.Pending
  else if Verb = 'entries-plan' then
    Result := NoEntries and Report.Pending  { Only a fresh plan may precede a PATH write. }
  else if Verb = 'entries-commit' then
    Result := not (Report.Pending or Report.Desktop or Report.Menu)
  else if Verb = 'entries-shortcuts' then
    Result := not Report.Pending
  else if Verb = 'remove-plan' then
    Result := Report.Pending and not (Report.Desktop or Report.Menu)
  else
    Result := (Verb = 'check') or (Verb = 'entries-read');
end;

function ParseMaintReport(Line, Verb: String; Code: Integer; var Report: TMaintReport): Boolean;
var
  Parts, Names: TArrayOfString;
  I: Integer;
begin
  Result := False;
  if (Length(Line) > MaxReport) or (Pos('|', Line) <> 0) then exit;
  for I := 1 to Length(Line) do
    if (Ord(Line[I]) < 32) or (Ord(Line[I]) > 126) then exit;
  if (Code <> 0) and ((Code < MaintProtocolError) or (Code > MaintRecovery)) then exit;
  Parts := StringSplit(Line, [' '], stAll);
  Names := ['REFMAINT1', 'cmd=', 'code=', 'field=', 'id=', 'created=', 'added=',
    'existed=', 'sep=', 'desktop=', 'menu=', 'kept=', 'pending=', 'os='];
  if Length(Parts) <> Length(Names) then exit;
  if Parts[0] <> Names[0] then exit;
  for I := 1 to High(Names) do begin
    if Pos(Names[I], Parts[I]) <> 1 then exit;
    Parts[I] := Copy(Parts[I], Length(Names[I]) + 1, MaxReport);
    if ((I >= 5) and (I <= 10)) or (I = 12) then
      if (Parts[I] <> '0') and (Parts[I] <> '1') then exit;
  end;
  if (Parts[1] <> Verb) or (Parts[2] <> IntToStr(Code)) then exit;
  if Pos('|' + Parts[3] + '|', '|none|root|app|portable|archive|manifest|uninstaller|' +
     'identity|registry|path|desktop|menu|state|work|') = 0 then exit;
  if (Parts[4] <> '-') and not ValidInstallId(Parts[4]) then exit;
  if not ReadNumber(Parts[11], Report.Kept) or not ReadNumber(Parts[13], Report.OSError) then exit;
  Report.Code := Code;
  Report.Field := Parts[3];
  Report.InstallId := Parts[4];
  Report.Created := Parts[5] = '1';
  Report.Added := Parts[6] = '1';
  Report.Existed := Parts[7] = '1';
  Report.Separator := Parts[8] = '1';
  Report.Desktop := Parts[9] = '1';
  Report.Menu := Parts[10] = '1';
  Report.Pending := Parts[12] = '1';
  Result := ValidMaintFields(Verb, Report);
end;

function ReportError(const Report: TMaintReport): String;
begin
  case Report.Code of
    MaintBusy: Result := CustomMessage('InUse');
    MaintUnsafe: Result := CustomMessage('Unsafe');
    MaintConflict: Result := CustomMessage('Occupied');
    MaintSpace: Result := CustomMessage('NoSpace');
    MaintIO: Result := CustomMessage('NoAccess');
  else
    Result := CustomMessage('MaintError');
  end;
  if Report.OSError <> 0 then Result := Result + #13#10 + SysErrorMessage(Report.OSError);
end;

#ifdef RefSetupTest
procedure InjectBadReport(Verb: String; var Line: String; var Code: Integer);
var
  Mode, WrongId: String;
  Changed: Integer;
begin
  if ReportInjected or (Code <> 0) then exit;
  if (Verb <> 'entries-commit') and (Verb <> 'remove-plan') then exit;
  if not RegQueryStringValue(HKCU, PathTestKey, 'PathFailure', Mode) then exit;
  if Mode = 'report-no-id' then
    Changed := StringChangeEx(Line, 'id=' + BoundId + ' created=' + Bit(CreatedApp), 'id=- created=0', True)
  else if Mode = 'report-wrong-id' then begin
    WrongId := StringOfChar('1', 32);
    if WrongId = BoundId then WrongId := StringOfChar('2', 32);
    Changed := StringChangeEx(Line, 'id=' + BoundId, 'id=' + WrongId, True);
  end else if Mode = 'report-created' then
    Changed := StringChangeEx(Line, 'created=' + Bit(CreatedApp), 'created=' + Bit(not CreatedApp), True)
  else if Mode = 'report-flags' then begin
    if Verb = 'entries-commit' then Changed := StringChangeEx(Line, 'added=0', 'added=1', True)
    else Changed := StringChangeEx(Line, 'existed=0', 'existed=1', True);
  end else if Mode = 'report-code' then
    Changed := StringChangeEx(Line, 'code=0', 'code=17', True)
  else if (Verb = 'remove-plan') and (Mode = 'report-remove-desktop') then
    Changed := StringChangeEx(Line, 'desktop=0', 'desktop=1', True)
  else if (Verb = 'remove-plan') and (Mode = 'report-remove-menu') then
    Changed := StringChangeEx(Line, 'menu=0', 'menu=1', True)
  else exit;
  if Changed <> 1 then RaiseException('Unexpected fixture report.');

  { A bad failure must not authorize a retry. A bad remove-plan must not authorize removal. }
  if Verb = 'entries-commit' then begin
    Code := MaintIO;
    if Mode <> 'report-code' then
      if StringChangeEx(Line, 'code=0 field=none', 'code=18 field=state', True) <> 1 then
        RaiseException('Unexpected fixture commit.');
  end;
  ReportInjected := True;
  Log('Fixture: ' + Mode + ' ' + Verb);
end;
#endif

function RunMaintenance(Exe, Verb, Params: String; var Report: TMaintReport): Boolean;
var
  Output: TExecOutput;
  Code: Integer;
  LockedExe: TFileStream;
  Parsed, Empty: TMaintReport;
begin
  Result := False;
  Report := Empty;
  Report.Code := MaintProtocolError;
  StageError := CustomMessage('MaintError') + ' (' + Verb + ')';
  if Verb = 'preflight' then begin
    if Exe <> PreflightExe then exit;
  end else if Exe <> MaintExe then exit;
  Exe := ExpandConstant(Exe);
  try
    LockedExe := TFileStream.Create(Exe, fmOpenRead or fmShareDenyWrite);
    try
      if not SameText(GetSHA256OfFile(Exe), '{#MaintHash}') then exit;
      if Verb <> 'preflight' then
        if not SameText(GetSHA256OfFile(ExpandConstant(LauncherExe)), '{#LauncherHash}') then exit;
      if Params <> '' then Params := ' ' + Params;
      if not ExecAndCaptureOutput(Exe, Verb + Params, ExpandConstant('{sys}'),
        SW_HIDE, ewWaitUntilTerminated, Code, Output) then exit;
    finally
      LockedExe.Free;
    end;
    { The capture API strips line endings. CI checks the helper's raw LF/CRLF. }
    if Output.Error or (Length(Output.StdErr) <> 0) or (Length(Output.StdOut) <> 1) then exit;
#ifdef RefSetupTest
    InjectBadReport(Verb, Output.StdOut[0], Code);
#endif
    if not ParseMaintReport(Output.StdOut[0], Verb, Code, Parsed) then exit;
    Log(Output.StdOut[0]);
    Report := Parsed;
    Result := Code = 0;
    if Result then StageError := ''
    else StageError := ReportError(Report) + ' (' + Verb + ': ' + Report.Field + ')';
  except
    StageError := StageError + #13#10 + GetExceptionMessage;
  end;
end;

function ReserveBytes(var Free: Int64; Count: Int64): Boolean;
begin
  Result := (Count >= 0) and (Free >= Count);
  if Result then Free := Free - Count;
end;

function VolumeDevice(Dir: String): String;
var
  Buffer: String;
begin
  Result := '';
  SetLength(Buffer, PathDeviceCapacity);
  if PathQueryDevice(Copy(Dir, 1, 2), Buffer, PathDeviceCapacity) = 0 then exit;
  Result := Copy(Buffer, 1, Pos(#0, Buffer) - 1);
end;

function PortableSpace(Root: String; Remaining: Int64; var Location: String): Boolean;
var
  TargetDevice, TempDevice: String;
  TotalBytes: Int64;
begin
  Result := False;
  Location := Root + '\git';
  if GitMaxRelative > MaxInstallPath - Length(Root) - GitStageSuffixLength - 1 then exit;
  if not ReserveBytes(Remaining, VolumeMarginMiB * MiB) then exit;
  if not ReserveBytes(Remaining, GitUnpackedBytes) then exit;
  if not ReserveBytes(Remaining, GitPostBytes) then exit;

  { A second drive letter can name the same volume. Never spend its free space twice. }
  Location := ExpandConstant('{tmp}');
  if Length(Location) + 1 + Length('{#GitAsset}') > MaxInstallPath then exit;
  if Length(Location) + GitStageSuffixLength + Length('\payload.7z') > MaxInstallPath then exit;
  if Length(Location) + 1 + Length('{#AllPackage}') > MaxInstallPath then exit;
  if ProbeLocalDirectory(Location) <> LocalFilePresent then exit;
  TargetDevice := VolumeDevice(Root);
  TempDevice := VolumeDevice(Location);
  if (TargetDevice = '') or (TempDevice = '') then exit;
  if not SameText(TargetDevice, TempDevice) then begin
    if not GetSpaceOnDisk64(Location, Remaining, TotalBytes) then exit;
    if not ReserveBytes(Remaining, VolumeMarginMiB * MiB) then exit;
  end;
  if not ReserveBytes(Remaining, StrToInt64Def('{#FileSize(Payload)}', -1)) then exit;
  if not ReserveBytes(Remaining, StrToInt64Def('{#FileSize(Manifest)}', -1)) then exit;
  if not ReserveBytes(Remaining, GitBytes) then exit;
  if not ReserveBytes(Remaining, SevenZipHeaderBytes) then exit;
  if not ReserveBytes(Remaining, GitNextOffset) then exit;
  Result := ReserveBytes(Remaining, GitNextSize);
end;

function CheckTargets(var Plan: TInstallPlan; ProbeWrite: Boolean): String;
var
  Report: TMaintReport;
  Params, Location: String;
  FreeBytes, TotalBytes: Int64;
begin
  ProblemControl := RootEdit;
  Params := '--app ' + AddQuotes(Plan.AppDir);
  if Plan.WantPortable then Params := Params + ' --portable';
  if ProbeWrite then Params := Params + ' --create-root';
  if not RunMaintenance(PreflightExe, 'preflight', Params, Report) then begin
    Location := Plan.RootDir;
    if Report.Field = 'app' then Location := Plan.AppDir;
    if (Report.Field = 'portable') and Plan.WantPortable then begin
      Location := Plan.RootDir + '\git';
      ProblemControl := PortableCheck;
    end;
    Result := StageError + #13#10 + Location;
    exit;
  end;
  Result := CustomMessage('NoSpace') + #13#10 + Plan.AppDir;
  if {#LongestEntry} > MaxInstallPath - Length(Plan.AppDir) - 1 then exit;
  if not GetSpaceOnDisk64(Copy(Plan.RootDir, 1, 3), FreeBytes, TotalBytes) then exit;
  if not ReserveBytes(FreeBytes, StrToInt64Def('{#PayloadBytes}', -1)) then exit;
  if Plan.WantPortable and not PendingGit.Ready then begin
    if not PortableSpace(Plan.RootDir, FreeBytes, Location) then begin
      ProblemControl := PortableCheck;
      Result := CustomMessage('NoSpace') + #13#10 + Location;
      exit;
    end;
  end;
  if Plan.Fresh and (Report.Created <> CreatedApp) then begin
    Result := CustomMessage('Occupied') + #13#10 + Plan.AppDir;
    exit;
  end;
  CreatedApp := Report.Created;
  Result := '';
end;

procedure SkipPortable;
begin
  PortableCheck.Checked := False;
  RefreshOptions(InstallPlan);
end;

function CheckSelection(var Plan: TInstallPlan): String;
var
  CanProbe: Boolean;
begin
  ProblemControl := RootEdit;
  Result := LayoutError;
#if defined(RefSetupTest) && defined(RefLateTrace)
  if (LateTraceGate = LateSelect) and (Result <> '') then LateTraceFault := LateLayout;
#endif
  if Result <> '' then exit;
  if not PathSame(WizardDirValue, Plan.AppDir) then begin
    Result := CustomMessage('InvalidRoot');
#if defined(RefSetupTest) && defined(RefLateTrace)
    if LateTraceGate = LateSelect then LateTraceFault := LateLayout;
#endif
    exit;
  end;
  CanProbe := DetectGit(Plan);
  RefreshOptions(Plan);
  if Plan.WantPortable and Plan.Git.Usable then begin
    Result := CustomMessage('GitExists');
#if defined(RefSetupTest) && defined(RefLateTrace)
    if LateTraceGate = LateSelect then LateTraceFault := LateGit;
#endif
    exit;
  end;
  if Plan.WantPortable and not CanProbe then begin
    ProblemControl := PortableCheck;
    Result := CustomMessage('GitUnavailable');
#if defined(RefSetupTest) && defined(RefLateTrace)
    if LateTraceGate = LateSelect then LateTraceFault := LateGit;
#endif
    exit;
  end;
  Result := CheckTargets(Plan, False);
#if defined(RefSetupTest) && defined(RefLateTrace)
  if (LateTraceGate = LateSelect) and (Result <> '') then LateTraceFault := LateTargets;
#endif
  if Result = '' then Result := PlanEntries(Plan);
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  Reason: String;
  Choice: Integer;
begin
  Result := True;
  if CurPageID <> wpSelectDir then exit;
#if defined(RefSetupTest) && defined(RefLateTrace)
  LateTraceGate := LateSelect;
  LateTraceFault := LateRejectOther;
#endif
  Reason := CheckSelection(InstallPlan);
#if defined(RefSetupTest) && defined(RefLateTrace)
  if Reason = '' then LateTraceGate := LateNextOK;
#endif
  if Reason = '' then exit;
  Result := False;
#if defined(RefSetupTest) && defined(RefLateTrace)
  LateTraceGate := LateTraceFault;
#endif
  if WizardSilent or (ProblemControl <> PortableCheck) then begin
    ShowProblem(Reason);
    exit;
  end;
  InstallPlan.Expanded := True;
  RefreshOptions(InstallPlan);
  Choice := TaskDialogMsgBox(CustomMessage('GitFailed'), Reason, mbError, MB_YESNO, [
    CustomMessage('ChangeRoot'), CustomMessage('RefOnly')], 0);
  if Choice = IDNO then begin
    SkipPortable;
#if defined(RefSetupTest) && defined(RefLateTrace)
    LateTraceGate := LateSelect;
    LateTraceFault := LateRejectOther;
#endif
    Reason := CheckSelection(InstallPlan);
    Result := Reason = '';
#if defined(RefSetupTest) && defined(RefLateTrace)
    if Result then LateTraceGate := LateNextOK else LateTraceGate := LateTraceFault;
#endif
    if not Result then ShowProblem(Reason);
  end else if RootEdit.CanFocus then WizardForm.ActiveControl := RootEdit;
end;

function CloseGitStage(Reason: String): String;
begin
  Result := Reason;
  if PendingGit.Committed then exit;
  if PendingGit.Root <> '' then RollbackPortable(PendingGit);
  if PendingGit.Notice = '' then exit;
  if Result <> '' then Result := Result + #13#10;
  Result := Result + PendingGit.Notice;
  PendingGit.Notice := '';
end;

function TryStage: String;
var
  Empty: TGitStage;
begin
  if PendingGit.Busy or (PendingGit.Root <> '') or PendingGit.Committed then begin
    Result := CustomMessage('InUse');
    exit;
  end;
  PendingGit := Empty;
  StopGitRequested := False;
  StopGit.Enabled := True;
  if not WizardSilent then begin
    GitPage.SetText(CustomMessage('Gitdownload'), '');
    GitPage.SetProgress(0, 0);
    GitPage.Show;
  end;
  try
    Result := StagePortable(InstallPlan, PendingGit);
  finally
    if not WizardSilent then GitPage.Hide;
  end;
  if Result <> '' then Result := CloseGitStage(Result);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Choice: Integer;
begin
#if defined(RefSetupTest) && defined(RefLateTrace)
  LateTraceGate := LatePrepare;
#endif
  NeedsRestart := False;
  InstallPlan.Fresh := False;
  try
    if not PathSame(ExpandConstant('{app}'), InstallPlan.AppDir) then begin
      Result := CustomMessage('InvalidRoot');
      exit;
    end;
    repeat
      Result := CheckSelection(InstallPlan);
      if Result = '' then Result := CheckTargets(InstallPlan, True);
      if Result <> '' then exit;
      if not InstallPlan.WantPortable then break;
      Result := TryStage;
      if Result = '' then break;
      if WizardSilent or PendingGit.Busy then begin
        Log(Result);
        exit;
      end;
      Choice := TaskDialogMsgBox(CustomMessage('GitFailed'), Result, mbError, MB_YESNOCANCEL, [
        CustomMessage('Retry'), CustomMessage('RefOnly'), CustomMessage('Cancel')], 0);
      if Choice = IDNO then SkipPortable
      else if Choice <> IDYES then begin
        ExitRequested := True;
        exit;
      end;
    until False;
    InstallPlan.Fresh := True;
  except
    Result := CloseGitStage(GetExceptionMessage);
    Log(Result);
  end;
end;

function IsFreshInstall: Boolean;
begin
  Result := InstallPlan.Fresh;
end;

procedure CancelButtonClick(CurPageID: Integer; var Cancel, Confirm: Boolean);
begin
  if ExitRequested then Confirm := False;
end;

procedure DeinitializeSetup;
var
  Notice: String;
begin
  try
    Notice := CloseGitStage('');
  finally
    EndEntries;
  end;
  if (Notice <> '') and not WizardSilent then MsgBox(Notice, mbError, MB_OK);
#if defined(RefSetupTest) && defined(RefLateTrace)
  PublishLateTrace;
#endif
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := SetupResult;
end;

function InitializeProduct: Boolean;
var
  Params: String;
  Report: TMaintReport;
begin
  Result := False;
  WizardForm.StatusLabel.Caption := CustomMessage('InstallPayload');
  WizardForm.FilenameLabel.Caption := InstallPlan.AppDir;
  WizardForm.ProgressGauge.Visible := False;
  ExtractTemporaryFile('package.json');
  ExtractTemporaryFile('{#AllPackage}');
  Params := '--archive ' + AddQuotes(ExpandConstant('{tmp}\{#AllPackage}')) +
    ' --manifest ' + AddQuotes(ExpandConstant('{tmp}\package.json')) +
    ' --uninstaller ' + AddQuotes(ExpandConstant('{uninstallexe}')) +
    ' --created-app ' + Bit(CreatedApp);
  if not RunMaintenance(MaintExe, 'init', Params, Report) then exit;
  BoundId := Report.InstallId;
  Result := True;
end;

function RefIncrement(const Paths: TPathPlan): Boolean;
var
  I: Integer;
begin
  Result := True;
  for I := 0 to High(Paths.Added) do
    if Paths.Added[I] = InstallPlan.AppDir + '\.ref-setup\bin' then exit;
  Result := False;
end;

function ConfirmedPath(const Report: TMaintReport; Added: Boolean): Boolean;
begin
  Result := not Report.Pending and (Report.Added = Added) and
    (Report.Existed = (Added and InstallPlan.Paths.Before.Exists)) and
    (Report.Separator = (Added and InstallPlan.Paths.AddedSeparator));
end;

function EntryError(Code: Integer): Boolean;
begin
  Result := (Code = MaintBusy) or (Code = MaintUnsafe) or (Code = MaintConflict) or
    (Code = MaintSpace) or (Code = MaintRegistry) or (Code = MaintIO);
end;

function WithCause(Reason, Detail: String): String;
begin
  if Reason = '' then begin
    Result := Detail;
    exit;
  end;
  Result := Reason;
  if (Detail <> '') and (Detail <> Reason) then Result := Reason + #13#10 + Detail;
end;

function ObserveEntries(Verb, Reason: String; var Report: TMaintReport): Boolean;
begin
  Result := RunMaintenance(MaintExe, Verb, '', Report);
  if Result then StageError := WithCause(Reason, CustomMessage('MaintError'))
  else StageError := WithCause(Reason, StageError);
end;

function PendingPlan(const Report: TMaintReport): Boolean;
begin
  Result := Report.Pending and not (Report.Added or Report.Desktop or Report.Menu);
end;

procedure RegistrationFailure(Reason: String; Added, UncertainWrite: Boolean);
var
  Report: TMaintReport;
  Matches: Boolean;
begin
  if UncertainWrite then begin
    { The PATH writer could not prove compensation. Leave our original intent pending. }
    if not ObserveEntries('entries-read', Reason, Report) then exit;
    Matches := PendingPlan(Report);
  end else begin
    if not ObserveEntries('check', Reason, Report) then exit;
    Matches := ConfirmedPath(Report, Added) and
      (not Report.Desktop or InstallPlan.WantDesktop) and (not Report.Menu or InstallPlan.WantStartMenu);
  end;
  if not Matches then exit;
  StageError := Reason;
  SetupResult := ExitRegistration;
end;

function ConfirmPath(Added: Boolean): Boolean;
var
  Params, Reason: String;
  Report: TMaintReport;
  Attempt, Code: Integer;
begin
  Result := False;
  Params := '--added ' + Bit(Added);
  for Attempt := 1 to 2 do begin
    if RunMaintenance(MaintExe, 'entries-commit', Params, Report) then begin
      if ConfirmedPath(Report, Added) then begin
        Result := True;
        exit;
      end;
      StageError := CustomMessage('MaintError');
    end;

    { A matching read permits one identical retry, never a substitute for a flush. }
    if Attempt = 1 then Reason := StageError else Reason := WithCause(Reason, StageError);
    Code := Report.Code;
    if not ObserveEntries('entries-read', Reason, Report) then exit;
    if Report.Desktop or Report.Menu then exit;
    if not (PendingPlan(Report) or ConfirmedPath(Report, Added)) then exit;
    StageError := Reason;
    if not EntryError(Code) then exit;
  end;
end;

function GitProgramId(Tree, Relative: String): String;
var
  FileName: String;
  Directory: Boolean;
begin
  FileName := AddBackslash(Tree) + Relative;
  if ProbeLocalFile(FileName) <> LocalFilePresent then GitUnsafe(FileName);
  Result := GitIdentity(FileName, Directory);
  if Directory then GitUnsafe(FileName);
end;

function SelectedPublishedGit(const Probe: TGitProbe): Boolean;
begin
  Result := Probe.Usable and SameText(Probe.Root, PendingGit.FinalDir) and
    SameText(Probe.Bash, PendingGit.FinalDir + '\' + GitShell);
end;

function CheckGitSelection(const Plan: TInstallPlan): String;
var
  Search: String;
  Machine: TPathValue;
  Current, Projected: TGitProbe;
  Bases: TArrayOfString;
begin
  Result := '';
  if not Plan.WantPortable then exit;
  Result := CustomMessage('GitChanged');
  try
    Machine := ReadPath(False);
    Search := PersistentPath(ReadPath(True), Machine);
    if Search <> PlannedGitSearch then exit;
    Bases := StandardBases;
    Current := ProbeGit(Search, Bases);
    if Current.Source = 'unknown' then exit;

    { The move can make our pair visible in a standard root or an existing PATH entry. }
    if PendingGit.Committed then begin
      if GitProgramId(PendingGit.FinalDir, GitWrapper) <> StagedGitId then exit;
      if GitProgramId(PendingGit.FinalDir, GitShell) <> StagedBashId then exit;
    end;
    if Current.Usable then begin
      if not PendingGit.Committed or not SelectedPublishedGit(Current) then exit;
      if not SameText(Current.FirstGit, Plan.Git.FirstGit) and
         not SameText(Current.FirstGit, PendingGit.FinalDir + '\' + GitWrapper) then exit;
    end else if (Current.Source <> Plan.Git.Source) or
      not SameText(Current.FirstGit, Plan.Git.FirstGit) or
      not SameText(Current.Bash, Plan.Git.Bash) or
      not SameText(Current.Conflict, Plan.Git.Conflict) then exit;

    if PendingGit.Committed and Plan.WantGitPath then begin
      Projected := ProbeGit(PersistentPath(Plan.Paths.After, Machine), Bases);
      if not SelectedPublishedGit(Projected) then exit;
      if not SameText(Projected.FirstGit, PendingGit.FinalDir + '\' + GitWrapper) then exit;
    end;
    Result := '';
  except
    Log(CustomMessage('GitChanged'));
  end;
end;

#ifdef RefSetupTest
procedure InjectGitRace(Mode: String);
begin
  if not InstallPlan.WantPortable or not PathFailure(Mode) then exit;
  if not RegWriteStringValue(HKCU, PathMachineKey, 'TOOLSDIR', '{#FixtureRoot}\late-git') then
    RaiseException('Could not simulate a change in persistent Git selection.');
end;
#endif

function RegisterShortcuts(Desktop, Menu, Added: Boolean): Boolean;
var
  Report: TMaintReport;
  Params, Reason: String;
  LinkFailure: Boolean;
begin
  Params := '--desktop ' + Bit(Desktop) + ' --menu ' + Bit(Menu);
  Result := False;
  Reason := '';
  if not RunMaintenance(MaintExe, 'entries-shortcuts', Params, Report) then begin
    Reason := StageError;
    LinkFailure := (Desktop and (Report.Field = 'desktop')) or (Menu and (Report.Field = 'menu'));
    if LinkFailure and EntryError(Report.Code) then begin
      RegistrationFailure(Reason, Added, False);
      exit;
    end;
    if (Report.Code <> MaintIO) or (Report.Field <> 'state') then exit;
    if not ObserveEntries('entries-read', Reason, Report) then exit;
    if not ConfirmedPath(Report, Added) then exit;
    if (Report.Desktop and not Desktop) or (Report.Menu and not Menu) then exit;
    if not RunMaintenance(MaintExe, 'entries-shortcuts', Params, Report) then begin
      StageError := WithCause(Reason, StageError);
      exit;
    end;
  end;
  Result := ConfirmedPath(Report, Added) and (Report.Desktop = Desktop) and (Report.Menu = Menu);
  if not Result then StageError := WithCause(Reason, CustomMessage('MaintError'));
end;

procedure SealWithoutRefPath(Reason: String; Desktop, Menu: Boolean);
begin
  if not ConfirmPath(False) then StageError := WithCause(Reason, StageError)
  else if not RegisterShortcuts(Desktop, Menu, False) then StageError := WithCause(Reason, StageError)
  else RegistrationFailure(Reason, False, False);
end;

procedure ResolveFailedPlan(Params, Reason: String);
var
  Report: TMaintReport;
begin
  { No PATH write was attempted. Reflush the original intent, never a replacement 000 plan. }
  if not ObserveEntries('entries-read', Reason, Report) then exit;
  if not PendingPlan(Report) then exit;
  if not RunMaintenance(MaintExe, 'entries-plan', Params, Report) then begin
    StageError := WithCause(Reason, StageError);
    exit;
  end;
  SealWithoutRefPath(Reason, False, False);
end;

function RegisterPath(const Paths: TPathPlan): Boolean;
var
  Params, Reason: String;
  Report: TMaintReport;
  Added: Boolean;
begin
  Result := False;
  Added := RefIncrement(Paths);
  Params := '--added ' + Bit(Added) +
    ' --path-existed ' + Bit(Added and Paths.Before.Exists) +
    ' --added-separator ' + Bit(Added and Paths.AddedSeparator);
  if not RunMaintenance(MaintExe, 'entries-plan', Params, Report) then begin
    if (Report.Code = MaintIO) and (Report.Field = 'state') then ResolveFailedPlan(Params, StageError);
    exit;
  end;
  if Length(Paths.Requested) <> 0 then begin
#ifdef RefSetupTest
    InjectGitRace('git-after');
#endif
    if CheckGitSelection(InstallPlan) <> '' then begin
      { No write attempted: release only this transaction's intent. }
      SealWithoutRefPath(CustomMessage('GitChanged'), False, False);
      exit;
    end;
    if not CommitPath(Paths) then begin
      if Added and PathWriteUncertain then begin
        RegistrationFailure(CustomMessage('RefPathPending'), False, True);
        exit;
      end;
      Reason := CustomMessage('PathUncertain');
      if PathWriteUncertain then Reason := CustomMessage('GitPathUncertain');
      SealWithoutRefPath(Reason, InstallPlan.WantDesktop, InstallPlan.WantStartMenu);
      exit;
    end;
    ChangedEnvironment := Length(Paths.Added) <> 0;
  end;
  Result := ConfirmPath(Added);
end;

function PublishBoundGit: Boolean;
begin
  Result := False;
  try
    StagedGitId := GitBoundProgramId(PendingGit, GitWrapper);
    StagedBashId := GitBoundProgramId(PendingGit, GitShell);
    if GitProgramId(PendingGit.Root, GitWrapper) <> StagedGitId then exit;
    if GitProgramId(PendingGit.Root, GitShell) <> StagedBashId then exit;
    Result := PublishPortable(PendingGit);
  except
    Log(GetExceptionMessage);
  end;
end;

#ifdef RefSetupTest
procedure PlanGitOnlyFixture(var Plan: TInstallPlan);
var
  Requested: TArrayOfString;
  FixtureGitCmdDir, Scenario: String;
begin
  if Plan.WantPortable or not PathFailure('uncertain') then exit;
  if Plan.WantRefPath then Scenario := 'ref-existing-git' else Scenario := 'git-only';
  if not PathSame(Plan.RootDir, '{#FixtureRoot}\' + Scenario) then exit;
  FixtureGitCmdDir := Plan.RootDir + '\git\cmd';
  if Plan.WantRefPath then Requested := [Plan.AppDir + '\.ref-setup\bin', FixtureGitCmdDir]
  else Requested := [FixtureGitCmdDir];
  Plan.Paths := PlanPath(ReadPath(True), ReadPath(False), Requested);
  if (Length(Plan.Paths.Conflicts) <> 0) or (Length(Plan.Paths.Added) <> 1) then
    RaiseException('Expected exactly one fixture PATH increment.');
  if not PathSame(Plan.Paths.Added[0], FixtureGitCmdDir) then RaiseException('Expected only Git on PATH.');
  Log('Fixture: ' + Scenario + ' PlanPath');
end;
#endif

procedure FinishInstall;
var
  EmptyPaths: TPathPlan;
  Reason: String;
begin
  if not InitializeProduct then exit;
  if InstallPlan.WantPortable then begin
#ifdef RefSetupTest
    InjectGitRace('git-before');
#endif
    Reason := CheckGitSelection(InstallPlan);
    if Reason = '' then
      if not PublishBoundGit then Reason := CustomMessage('GitFailed') + ': ' + InstallPlan.RootDir + '\git';
    if Reason <> '' then begin
      Reason := CloseGitStage(Reason);
      if not RegisterPath(EmptyPaths) then StageError := WithCause(Reason, StageError)
      else if not RegisterShortcuts(False, False, False) then StageError := WithCause(Reason, StageError)
      else RegistrationFailure(Reason, False, False);
      exit;
    end;
  end;
  WizardForm.StatusLabel.Caption := CustomMessage('InstallEntries');
  WizardForm.FilenameLabel.Caption := InstallPlan.AppDir;
#ifdef RefSetupTest
  PlanGitOnlyFixture(InstallPlan);
#endif
  if not RegisterPath(InstallPlan.Paths) then exit;
  if not RegisterShortcuts(InstallPlan.WantDesktop, InstallPlan.WantStartMenu,
    RefIncrement(InstallPlan.Paths)) then exit;
  SetupResult := 0;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Reason: String;
begin
  case CurStep of
    ssInstall: begin
#if defined(RefSetupTest) && defined(RefLateTrace)
      LateTraceGate := LateInstall;
#endif
      if BeginEntries then Reason := CheckTargets(InstallPlan, False)
      else Reason := CustomMessage('InUse');
      if Reason = '' then Reason := CheckGitSelection(InstallPlan);
      if Reason <> '' then begin
        Reason := CloseGitStage(Reason);
        Log(Reason);
        if not WizardSilent then MsgBox(Reason, mbError, MB_OK);
        Abort;
      end;
    end;
    ssPostInstall: begin
#if defined(RefSetupTest) && defined(RefLateTrace)
      LateTraceGate := LatePost;
#endif
      try
        try
          FinishInstall;
        except
          StageError := GetExceptionMessage;
        end;
        if SetupResult <> 0 then begin
          StageError := CloseGitStage(StageError);
          LogFmt('Installation result %d: %s', [SetupResult, StageError]);
        end;
      finally
        EndEntries;
      end;
    end;
  end;
end;

procedure OpenInstallation(Sender: TObject);
begin
  OpenLocation(InstallPlan.AppDir);
end;

function FinishDetails: String;
var
  ProbeOK: Boolean;
begin
  if SetupResult = ExitIncomplete then begin
    Result := CustomMessage('SetupFailed') + #13#10 + InstallPlan.AppDir + #13#10 + StageError;
    exit;
  end;
  Result := '';
  if SetupResult = ExitRegistration then begin
    Result := CustomMessage('RegistrationFailed') + #13#10 + InstallPlan.AppDir + #13#10 +
      StageError + #13#10;
    if not PathWriteUncertain and not ChangedEnvironment and (Length(InstallPlan.Paths.Requested) > 0) and
       (not InstallPlan.WantPortable or PendingGit.Committed) then
      Result := Result + CustomMessage('PathManual') + #13#10 +
        StringJoin(#13#10, InstallPlan.Paths.Requested) + #13#10;
  end;
  if not InstallPlan.Git.Usable then begin
    ProbeOK := DetectGit(InstallPlan);
    if not ProbeOK then Result := Result + CustomMessage('GitUnavailable') + #13#10
    else if not InstallPlan.Git.Usable then begin
      Result := Result + CustomMessage('MissingBash') + #13#10;
      if PendingGit.Committed and not PathWriteUncertain then
        Result := Result + CustomMessage('CheckGitPath') + ' ' + InstallPlan.RootDir + '\git\cmd' + #13#10;
    end;
  end;
  if ChangedEnvironment then Result := Result + CustomMessage('NewTerminal');
end;

procedure ShowNotices(Sender: TObject);
begin
  MsgBox(CustomMessage('Notices') + #13#10#13#10 +
    'Inno Setup 7.1.1 · https://jrsoftware.org/' + #13#10 +
    'Copyright (C) 1997-2026 Jordan Russell. All rights reserved.' + #13#10 +
    'Portions Copyright (C) 2000-2026 Martijn Laan. All rights reserved.' + #13#10#13#10 +
    'Made using RemObjects Pascal Script · https://www.remobjects.com/ps' + #13#10 +
    'Copyright (C) 2000-2014 by Carlo Kok and RemObjects Software, LLC' + #13#10#13#10 +
    'LZMA SDK · 7z ANSI-C Decoder · Igor Pavlov · Public domain' + #13#10 +
    'https://www.7-zip.org/sdk.html', mbInformation, MB_OK);
end;

procedure ShowFinish;
var
  W, X, Y, Bottom: Integer;
  Details: String;
  TextBox: TNewMemo;
begin
  WizardForm.WizardBitmapImage2.Visible := False;
  WizardForm.FinishedLabel.Visible := False;
  X := ScaleX(28);
  W := WizardForm.FinishedPage.Width - 2 * X;
  Y := ScaleY(30);
  with WizardForm.FinishedHeadingLabel do begin
    SetBounds(X, Y, W, Height);
    case SetupResult of
      ExitIncomplete: Caption := CustomMessage('Incomplete');
      ExitRegistration: Caption := CustomMessage('Partial');
    else
      Caption := CustomMessage('Finished');
    end;
    WizardForm.AdjustLabelHeight(WizardForm.FinishedHeadingLabel);
    Y := Top + Height + ScaleY(12);
  end;
  Bottom := WizardForm.FinishedPage.Height - WizardForm.NextButton.Height - ScaleY(16);
  if SetupResult <> ExitIncomplete then
    NewButton(WizardForm.FinishedPage, CustomMessage('OpenFolder'), X, Bottom, W div 2, @OpenInstallation);
  NewButton(WizardForm.FinishedPage, CustomMessage('Notices'), X + W div 2 + ScaleX(8),
    Bottom, W div 2 - ScaleX(8), @ShowNotices);
  Details := FinishDetails;
  if Details = '' then exit;
  TextBox := TNewMemo.Create(WizardForm);
  TextBox.Parent := WizardForm.FinishedPage;
  TextBox.SetBounds(X, Y, W, Bottom - Y - ScaleY(10));
  TextBox.ReadOnly := True;
  TextBox.WordWrap := True;
  TextBox.ScrollBars := ssVertical;
  TextBox.Text := Details;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  SetFirstPage(CurPageID = wpSelectDir);
  if (CurPageID = wpPreparing) and ExitRequested then
    if not PostMessage(WizardForm.Handle, CloseWizard, 0, 0) then
      Log('Could not close the wizard automatically.');
  if (CurPageID = wpFinished) and not WizardSilent then ShowFinish;
end;

procedure UninstallMessage(Text: String; Kind: TMsgBoxType);
begin
  Log(Text);
  if not UninstallSilent then SuppressibleMsgBox(Text, Kind, MB_OK, IDOK);
end;

function InitializeUninstall: Boolean;
var
  Report: TMaintReport;
begin
  Result := False;
  if IsAdmin then StageError := CustomMessage('OrdinaryUser')
  else if RunMaintenance(MaintExe, 'check', '', Report) then begin
    BoundId := Report.InstallId;
    CreatedApp := Report.Created;
    Result := True;
    exit;
  end;
  UninstallMessage(CustomMessage('UninstallStopped') + #13#10 + StageError, mbError);
end;

function RemoveRefEntry(const Report: TMaintReport): Boolean;
var
  Owner: TOwnership;
  Removal: TPathPlan;
begin
  Result := not Report.Added;
  if Result then exit;
  Owner.Schema := 1;
  Owner.InstallId := Report.InstallId;
  Owner.AppDir := ExpandConstant('{app}');
  Owner.Target := '{#Target}';
  Owner.Kind := 'all';
  Owner.AddedRefPath := Owner.AppDir + '\.ref-setup\bin';
  Owner.PathExisted := Report.Existed;
  Owner.AddedSeparator := Report.Separator;
  Removal := PlanRefRemoval(ReadPath(True), Owner);
  if Length(Removal.Conflicts) <> 0 then exit;
  Result := CommitPath(Removal);
  if Result then ChangedEnvironment := not PathEqual(Removal.Before, Removal.After);
end;

function RemoveProduct: Boolean;
var
  Report: TMaintReport;
begin
  Result := False;
  if not RunMaintenance(MaintExe, 'remove-plan', '', Report) then exit;
  if not RemoveRefEntry(Report) then begin
    StageError := CustomMessage('PathUncertain');
    exit;
  end;
  if not RunMaintenance(MaintExe, 'remove-execute', '', Report) then exit;
  KeptItems := Report.Kept;
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  AllowLog: Boolean;
begin
  case CurUninstallStep of
    usUninstall: begin
      try
        AllowLog := RemoveProduct;
      except
        AllowLog := False;
        StageError := GetExceptionMessage;
      end;
      if not AllowLog then begin
        if ChangedEnvironment then NotifyEnvironment;
        UninstallMessage(CustomMessage('UninstallStopped') + #13#10 + StageError, mbError);
        Abort;
      end;
    end;
    usPostUninstall: begin
      if ChangedEnvironment then NotifyEnvironment;
      if KeptItems > 0 then
        UninstallMessage(FmtMessage(CustomMessage('Retained'), [IntToStr(KeptItems)]) + #13#10 +
          ExpandConstant('{app}'), mbInformation);
    end;
  end;
end;
