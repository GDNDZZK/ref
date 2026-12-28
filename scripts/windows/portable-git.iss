// Included from ref.iss [Code]. Git is never part of the uninstall log.
#define GitTag "v2.56.1.windows.2"
#if Target == "x86_64-pc-windows-msvc"
  #define GitAsset "PortableGit-2.56.1.2-64-bit.7z.exe"
  #define GitSHA256 "61c3b2828a05e801c8b0f70abfd6df3d8af8c25dfd117d96aadb28f6f326f391"
  #define GitRuntime "ucrt64"
#elif Target == "aarch64-pc-windows-msvc"
  #define GitAsset "PortableGit-2.56.1.2-arm64.7z.exe"
  #define GitSHA256 "6f417e0941afd7fb2db81ffea2984bb77b8df23e595cb183bc38fb3b6d43e30e"
  #define GitRuntime "clangarm64"
#else
  #error Unsupported PortableGit target
#endif

#ifndef RefSetupTest
  #if defined(RefSetupRealGit) || defined(GitFailure)
    #error Git fixtures require RefSetupTest
  #endif
#endif
#ifndef GitFailure
  #define GitFailure ""
#endif

const
  GitDownloadUrl = 'https://github.com/git-for-windows/git/releases/download/{#GitTag}/{#GitAsset}';
  GitWrapper = 'cmd\git.exe';
  GitShell = 'bin\bash.exe';
  GitSetupScript = 'post-install.bat';
  GitMissingFile = 2;
  GitInvalidAttributes = $FFFFFFFF;
  GitPollIntervalMs = 100;
  GitMaxPolls = 300;
  GitReadDenyWrite = $0020; // fmOpenRead or fmShareDenyWrite

function GitAttributes(Name: String): DWORD;
  external 'GetFileAttributesW@kernel32.dll stdcall setuponly';

function GitText(English, Chinese: String): String;
begin
  if ActiveLanguage = 'zhCN' then Result := Chinese else Result := English;
end;

function GitCandidate(Path: String; var Probe: TGitProbe): Boolean;
var
  State: Integer;
begin
  State := ProbeLocalFile(Path);
  if State = LocalFileUnknown then begin
    Probe.Source := 'unknown';
    Probe.Conflict := Path;
  end;
  Result := State = LocalFilePresent;
end;

procedure GitPathCommands(const Dirs: TArrayOfString; var Probe: TGitProbe);
var
  I, J: Integer;
  Names: TArrayOfString;
  Candidate: String;
  State: Integer;
begin
  Names := ['git.com', 'git.exe', 'git.bat', 'git.cmd', 'git.ps1'];
  for I := 0 to GetArrayLength(Dirs) - 1 do begin
    if Dirs[I] = '' then Continue;
    State := ProbeLocalDirectory(Dirs[I]);
    if State = LocalFileMissing then Continue;
    if State <> LocalFilePresent then begin
      Probe.Source := 'unknown';
      Probe.Conflict := Dirs[I];
      Exit;
    end;
    for J := 0 to GetArrayLength(Names) - 1 do begin
      Candidate := AddBackslash(Dirs[I]) + Names[J];
      if not GitCandidate(Candidate, Probe) then begin
        if Probe.Source = 'unknown' then Exit;
        Continue;
      end;
      if Probe.Conflict = '' then Probe.Conflict := Candidate;
      if Names[J] = 'git.exe' then begin
        Probe.FirstGit := Candidate;
        Exit;
      end;
    end;
  end;
end;

// Stop looking on either a proven pair or an uncheckable higher-priority path.
function GitPairResolved(Root, Source: String; var Probe: TGitProbe): Boolean;
var
  Shell: String;
begin
  Shell := AddBackslash(Root) + GitShell;
  Result := GitCandidate(Shell, Probe);
  if Result and (Source <> 'path') then
    Result := GitCandidate(AddBackslash(Root) + GitWrapper, Probe);
  if not Result then begin
    Result := Probe.Source = 'unknown';
    Exit;
  end;
  Probe.Bash := Shell;
  Probe.Source := Source;
  Probe.Root := Root;
  Probe.Usable := True;
  Probe.Conflict := '';
end;

procedure GitFallback(const Dirs: TArrayOfString; var Probe: TGitProbe);
var
  Names: TArrayOfString;
  Candidate, Lower: String;
  I, J: Integer;
begin
  Names := ['bash.exe', 'sh.exe'];
  for I := 0 to GetArrayLength(Names) - 1 do begin
    for J := 0 to GetArrayLength(Dirs) - 1 do begin
      if Dirs[J] = '' then Continue;
      Candidate := AddBackslash(Dirs[J]) + Names[I];
      Lower := LowerCase(Candidate);
      if (Pos('\windows\system32\', Lower) <> 0) or (Pos('\windowsapps\', Lower) <> 0) then
        Continue;
      if not GitCandidate(Candidate, Probe) then begin
        if Probe.Source = 'unknown' then Exit;
        Continue;
      end;
      Probe.Source := 'fallback';
      Probe.Bash := Candidate;
      // A shell alone is not Git Bash. A Git bin on PATH can still supply a pair.
      if (Names[I] = 'bash.exe') and SameText(ExtractFileName(Dirs[J]), 'bin') then
        if GitPairResolved(ExtractFileDir(Dirs[J]), 'fallback', Probe) then Exit;
      Exit;
    end;
  end;
end;

// Call separately for the process and the predicted persistent environment. Bases
// come from the native target view, not the x86 installer's ProgramFiles variable.
function ProbeGit(PathValue: String; Bases: TArrayOfString): TGitProbe;
var
  Probe: TGitProbe;
  Dirs: TArrayOfString;
  I: Integer;
  Root: String;
begin
  Probe.Source := 'missing';
  Dirs := StringSplitEx(PathValue, [';'], '"', stExcludeEmpty);
  for I := 0 to GetArrayLength(Dirs) - 1 do
    Dirs[I] := RemoveBackslashUnlessRoot(PathNormalizeSlashes(RemoveQuotes(Dirs[I])));
  GitPathCommands(Dirs, Probe);
  if Probe.FirstGit <> '' then begin
    Root := ExtractFileDir(Probe.FirstGit);
    for I := 1 to 3 do begin
      if GitPairResolved(Root, 'path', Probe) then Break;
      Root := ExtractFileDir(Root);
    end;
  end;
  if Probe.Source = 'missing' then begin
    for I := 0 to GetArrayLength(Bases) - 1 do begin
      if Bases[I] = '' then Continue;
      Root := AddBackslash(Bases[I]);
      if GitPairResolved(Root + 'Git', 'standard', Probe) then Break;
      if GitPairResolved(Root + 'Programs\Git', 'standard', Probe) then Break;
    end;
  end;
  if Probe.Source = 'missing' then GitFallback(Dirs, Probe);
  Result := Probe;
end;

function OnDownload(const Url, FileName: String; const Progress, ProgressMax: Int64): Boolean;
begin
  Result := GitProgress('download', Progress, ProgressMax);
#if GitFailure == "cancel"
  Result := False;
#endif
end;

function OnExtract(const ArchiveName, FileName: String; const Progress, ProgressMax: Int64): Boolean;
begin
  Result := GitProgress('extract', Progress, ProgressMax);
end;

procedure GitReportCancellation;
begin
  RaiseException(GitText('PortableGit installation cancelled.', '已取消安装 PortableGit。'));
end;

function GitDownload: String;
begin
  Result := ExpandConstant('{tmp}\{#GitAsset}');
  if not OnDownload(GitDownloadUrl, '{#GitAsset}', 0, 0) then GitReportCancellation;
#if defined(RefSetupTest) && (GitFailure == "hash")
  if not SaveStringToFile(Result, 'invalid fixture', False) then
    RaiseException('Cannot create corrupt archive fixture');
#elif defined(RefSetupTest) && (!defined(RefSetupRealGit) || (GitFailure == "offline"))
  RaiseException('PortableGit: offline fixture');
#else
  try
    // Zero bytes means Inno already has a digest-verified file from this run.
    DownloadTemporaryFile(GitDownloadUrl, '{#GitAsset}', '{#GitSHA256}', @OnDownload);
  except
    RaiseException(GitText('PortableGit download or verification failed: ',
      'PortableGit 下载或校验失败：') + GetExceptionMessage);
  end;
#endif
end;

function GitSaveEnvironment: NativeUInt;
  external 'GetEnvironmentStringsW@kernel32.dll stdcall setuponly';
function GitSetEnvironment(Block: String): BOOL;
  external 'SetEnvironmentStringsW@kernel32.dll stdcall setuponly';
function GitRestoreEnvironment(Block: NativeUInt): BOOL;
  external 'SetEnvironmentStringsW@kernel32.dll stdcall setuponly';
function GitFreeEnvironment(Block: NativeUInt): BOOL;
  external 'FreeEnvironmentStringsW@kernel32.dll stdcall setuponly';

// Allow-list rather than inheriting startup hooks, exported functions, Git
// configuration or HOME\bin (which the Git for Windows wrapper adds to PATH).
function GitEnvironment(Tree: String): String;
var
  Win, Temp: String;
begin
  Win := ExpandConstant('{win}');
  Temp := ExpandConstant('{tmp}');
  Result := 'ComSpec=' + Win + '\System32\cmd.exe' + #0 +
    'HOME=' + Temp + #0 +
    'PATH=' + Tree + '\cmd;' + Win + '\System32' + #0 +
    'PATHEXT=.COM;.EXE;.BAT;.CMD' + #0 +
    'SystemDrive=' + ExtractFileDrive(Win) + #0 +
    'SystemRoot=' + Win + #0 +
    'TEMP=' + Temp + #0 + 'TMP=' + Temp + #0 +
    'USERPROFILE=' + Temp + #0 + 'WINDIR=' + Win + #0#0;
end;

procedure GitCheckExit(ProgramName: String; Started: Boolean; Code: Integer);
begin
  if not Started then
    RaiseException(ProgramName + ': ' + SysErrorMessage(Code));
  if Code <> 0 then
    RaiseException(ProgramName + GitText(' exited with code ', ' 退出码：') + IntToStr(Code));
end;

procedure GitInitialize(Tree: String);
var
  I, Code: Integer;
  Started: Boolean;
begin
#if GitFailure == "init"
  RaiseException('PortableGit: initialization failure fixture');
#endif
  Started := Exec(Tree + '\git-bash.exe',
    '--needs-console --hide --no-cd --command=post-install.bat', Tree,
    SW_HIDE, ewWaitUntilTerminated, Code);
  GitCheckExit('git-bash.exe', Started, Code);
  for I := 1 to GitMaxPolls do begin
    if GitAttributes(Tree + '\' + GitSetupScript) = GitInvalidAttributes then begin
      if DLLGetLastError = GitMissingFile then Exit;
      RaiseException(SysErrorMessage(DLLGetLastError));
    end;
    Sleep(GitPollIntervalMs);
  end;
  RaiseException(GitText('PortableGit post-install.bat did not finish.',
    'PortableGit post-install.bat 未完成。'));
end;

procedure GitCheckVersion(Tree, ProgramName, Params: String);
var
  Started: Boolean;
  Code: Integer;
  Output: TExecOutput;
begin
  Started := ExecAndCaptureOutput(Tree + '\' + ProgramName, Params, Tree,
    SW_HIDE, ewWaitUntilTerminated, Code, Output);
  GitCheckExit(ProgramName, Started, Code);
  if Output.Error or (GetArrayLength(Output.StdOut) <> 1) then
    RaiseException(ProgramName + GitText(': invalid output.', '：输出异常。'));
  if Output.StdOut[0] <> 'git version ' + Copy('{#GitTag}', 2, Length('{#GitTag}')) then
    RaiseException(ProgramName + GitText(': unexpected Git version.', '：Git 版本不匹配。'));
end;

procedure GitRunChecks(Tree: String; Initialize: Boolean);
var
  Saved: NativeUInt;
begin
  Saved := GitSaveEnvironment;
  if Saved = 0 then RaiseException(SysErrorMessage(DLLGetLastError));
  try
    if not GitSetEnvironment(GitEnvironment(Tree)) then
      RaiseException(SysErrorMessage(DLLGetLastError));
    try
      if Initialize then GitInitialize(Tree);
      GitCheckVersion(Tree, GitWrapper, '--version');
      // MSYS can omit the .exe suffix. Check file identity, not a path prefix.
      GitCheckVersion(Tree, GitShell, '--noprofile --norc -c "g=$(command -v git) && ' +
        '[[ ${g%.exe}.exe -ef ./{#GitRuntime}/bin/git.exe || ' +
        '${g%.exe}.exe -ef ./cmd/git.exe ]] && git --version"');
    finally
      if not GitRestoreEnvironment(Saved) then
        RaiseException(SysErrorMessage(DLLGetLastError));
    end;
  finally
    if not GitFreeEnvironment(Saved) then
      RaiseException(SysErrorMessage(DLLGetLastError));
  end;
end;

type
  TGitFileInfo = record
    Attributes: DWORD;
    Created, Accessed, Modified: TFileTime;
    Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow: DWORD;
  end;

const
  GitOpenExisting = 3;
  GitShareAll = 7;
  GitOpenReparsePoint = $00200000;
  GitBackupSemantics = $02000000;
  // Pending starts with both directory identities, then pairs of (current
  // absolute top-level path, relative subtree inventory). Never serialized.
  GitOriginalID = 0;
  GitPrivateID = 1;
  GitFirstItem = 2;

function GitOpen(Name: String; Access, Share: DWORD; Security: NativeUInt;
  Disposition, Flags: DWORD; Template: NativeUInt): NativeInt;
  external 'CreateFileW@kernel32.dll stdcall setuponly';
function GitFileInfo(Handle: NativeInt; var Info: TGitFileInfo): BOOL;
  external 'GetFileInformationByHandle@kernel32.dll stdcall setuponly';
function GitClose(Handle: NativeInt): BOOL;
  external 'CloseHandle@kernel32.dll stdcall setuponly';

procedure GitUnsafe(Path: String);
begin
  RaiseException(GitText('Unsafe or changed PortableGit path: ',
    'PortableGit 路径不安全或已变更：') + Path);
end;

function GitIdentity(Path: String; var Directory: Boolean): String;
var
  Handle: NativeInt;
  Info: TGitFileInfo;
begin
  Handle := GitOpen(Path, 0, GitShareAll, 0, GitOpenExisting,
    GitOpenReparsePoint or GitBackupSemantics, 0);
  if Handle = -1 then RaiseException(Path + ': ' + SysErrorMessage(DLLGetLastError));
  try
    if not GitFileInfo(Handle, Info) then RaiseException(SysErrorMessage(DLLGetLastError));
    if (Info.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then GitUnsafe(Path);
    Directory := (Info.Attributes and FILE_ATTRIBUTE_DIRECTORY) <> 0;
    Result := Format('%x:%x:%x:%x:%x', [Info.Volume, Info.IndexHigh, Info.IndexLow,
      Info.Created.dwHighDateTime, Info.Created.dwLowDateTime]);
    if not Directory then
      Result := Result + Format(':%x:%x:%x', [Info.Attributes, Info.Modified.dwHighDateTime,
        Info.Modified.dwLowDateTime]);
  finally
    if not GitClose(Handle) then RaiseException(SysErrorMessage(DLLGetLastError));
  end;
end;

function GitDirectoryID(Path: String): String;
var
  Directory: Boolean;
begin
  if ProbeLocalDirectory(Path) <> LocalFilePresent then GitUnsafe(Path);
  Result := GitIdentity(Path, Directory);
  if not Directory then GitUnsafe(Path);
end;

procedure GitChildren(Dir: String; Names: TStringList);
var
  Found: TFindRec;
begin
  if not FindFirst(Dir + '\*', Found) then GitUnsafe(Dir);
  try
    repeat
      if (Found.Name = '.') or (Found.Name = '..') then Continue;
      if (Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then
        GitUnsafe(Dir + '\' + Found.Name);
      Names.Add(Found.Name);
    until not FindNext(Found);
  finally
    FindClose(Found);
  end;
  Names.Sort;
end;

function GitEmptyTarget(Path: String): String;
var
  Names: TStringList;
begin
  Result := '';
  if ProbeLocalDirectory(ExtractFileDir(Path)) <> LocalFilePresent then GitUnsafe(Path);
  if GitAttributes(Path) = GitInvalidAttributes then begin
    if DLLGetLastError = GitMissingFile then Exit;
    GitUnsafe(Path);
  end;
  Result := GitDirectoryID(Path);
  Names := TStringList.Create;
  try
    GitChildren(Path, Names);
    if Names.Count <> 0 then GitUnsafe(Path);
  finally
    Names.Free;
  end;
end;

// Pre-order permits leaf-first rollback. A nil inventory only inspects links
// before running the upstream initialization script.
procedure GitInspect(Base, Relative: String; Inventory: TStringList);
var
  Path, Stamp: String;
  Directory: Boolean;
  Names: TStringList;
  I: Integer;
begin
  Path := Base + Relative;
  Stamp := GitIdentity(Path, Directory);
  if Inventory <> nil then begin
    if not Directory then Stamp := Stamp + ':' + GetSHA256OfFile(Path);
    Inventory.Add(Relative + '|' + Stamp);
  end;
  if not Directory then Exit;
  Names := TStringList.Create;
  try
    GitChildren(Path, Names);
    for I := 0 to Names.Count - 1 do
      GitInspect(Base, Relative + '\' + Names[I], Inventory);
  finally
    Names.Free;
  end;
end;

function GitInventory(Path: String): String;
var
  Entries: TStringList;
begin
  Entries := TStringList.Create;
  try
    GitInspect(Path, '', Entries);
    Result := Entries.Text;
  finally
    Entries.Free;
  end;
end;

procedure GitRecordStage(var Stage: TGitStage);
var
  Names: TStringList;
  I, Index: Integer;
begin
  if GitDirectoryID(Stage.Root) <> Stage.Pending[GitPrivateID] then GitUnsafe(Stage.Root);
  Names := TStringList.Create;
  try
    GitChildren(Stage.Root, Names);
    SetArrayLength(Stage.Pending, GitFirstItem + 2 * Names.Count);
    for I := 0 to Names.Count - 1 do begin
      Index := GitFirstItem + 2 * I;
      Stage.Pending[Index] := Stage.Root + '\' + Names[I];
      Stage.Pending[Index + 1] := GitInventory(Stage.Pending[Index]);
    end;
  finally
    Names.Free;
  end;
end;

procedure GitCheckInventory(const Stage: TGitStage; Dir: String);
var
  Names: TStringList;
  I, Index: Integer;
  Item: String;
begin
  Names := TStringList.Create;
  try
    GitChildren(Dir, Names);
    if GetArrayLength(Stage.Pending) <> GitFirstItem + 2 * Names.Count then GitUnsafe(Dir);
    for I := 0 to Names.Count - 1 do begin
      Index := GitFirstItem + 2 * I;
      Item := Dir + '\' + Names[I];
      if Item <> Stage.Pending[Index] then GitUnsafe(Item);
      if GitInventory(Item) <> Stage.Pending[Index + 1] then GitUnsafe(Item);
    end;
  finally
    Names.Free;
  end;
end;

function VerifyPortable(Tree: String; Initialize: Boolean): Boolean;
var
  Required: TArrayOfString;
  I: Integer;
begin
  Result := False;
  if ProbeLocalDirectory(Tree) <> LocalFilePresent then GitUnsafe(Tree);
  Required := [GitWrapper, GitShell, 'usr\bin\bash.exe', 'git-bash.exe',
    '{#GitRuntime}\bin\git.exe', 'LICENSE.txt'];
  for I := 0 to GetArrayLength(Required) - 1 do
    if ProbeLocalFile(Tree + '\' + Required[I]) <> LocalFilePresent then
      GitUnsafe(Tree + '\' + Required[I]);
  if Initialize then begin
    if ProbeLocalFile(Tree + '\' + GitSetupScript) <> LocalFilePresent then
      GitUnsafe(Tree + '\' + GitSetupScript);
    GitInspect(Tree, '', nil);
  end;
  GitRunChecks(Tree, Initialize);
  Result := True;
end;

// A modified subtree is left intact. Never recursively delete a live directory
// or infer ownership from its name. RemoveDir also refuses later additions.
procedure GitUndoItem(Item, Inventory: String);
var
  Entries: TStringList;
  I: Integer;
  Path, Entry: String;
begin
  if GitInventory(Item) <> Inventory then GitUnsafe(Item);
  Entries := TStringList.Create;
  try
    Entries.Text := Inventory;
    for I := Entries.Count - 1 downto 0 do begin
      Entry := Entries[I];
      Path := Item + Copy(Entry, 1, Pos('|', Entry) - 1);
      if (GitAttributes(Path) and FILE_ATTRIBUTE_DIRECTORY) <> 0 then begin
        if not RemoveDir(Path) then GitUnsafe(Path);
      end else if not DeleteFile(Path) then GitUnsafe(Path);
    end;
  finally
    Entries.Free;
  end;
end;

function GitUndoItems(const Stage: TGitStage): Boolean;
var
  I: Integer;
  Item: String;
begin
  Result := True;
  I := GitFirstItem;
  while I < GetArrayLength(Stage.Pending) do begin
    Item := Stage.Pending[I];
    try
      if ExtractFileDir(Item) <> Stage.Root then begin
        if GitDirectoryID(Stage.FinalDir) <> Stage.Pending[GitOriginalID] then
          GitUnsafe(Stage.FinalDir);
      end;
      GitUndoItem(Item, Stage.Pending[I + 1]);
    except
      Result := False;
      Log('PortableGit rollback: ' + GetExceptionMessage);
    end;
    I := I + 2;
  end;
end;

procedure RollbackPortable(var Stage: TGitStage);
var
  Complete: Boolean;
  Notice: String;
begin
  if Stage.Committed then Exit;
  if Stage.Root = '' then begin
    SetArrayLength(Stage.Pending, 0);
    Exit;
  end;
  try
    if GitDirectoryID(Stage.Root) <> Stage.Pending[GitPrivateID] then GitUnsafe(Stage.Root);
    Complete := GitUndoItems(Stage);
    if not RemoveDir(Stage.Root) then Complete := False;
  except
    Log('PortableGit rollback: ' + GetExceptionMessage);
    Complete := False;
  end;
  if not Complete then begin
    Notice := GitText('Check files left in: ', '请核查保留的文件：') + Stage.Root;
    if Stage.Root <> Stage.FinalDir then Notice := Notice + #13#10 + Stage.FinalDir;
    Log(Notice);
    if not WizardSilent then MsgBox(Notice, mbError, MB_OK);
  end;
  Stage.Root := '';
  SetArrayLength(Stage.Pending, 0);
end;

procedure GitExtractAndInitialize(Archive, ParentID: String; var Stage: TGitStage);
var
  PrivateDir: String;
begin
  if not GitProgress('extract', 0, 0) then GitReportCancellation;
  if GitDirectoryID(ExtractFileDir(Stage.FinalDir)) <> ParentID then GitUnsafe(Stage.FinalDir);
  // CheckTargets has verified this parent's ACL. CreateDir must win an exclusive
  // create; no reuse of a previous setup's or another application's stage.
  PrivateDir := ExtractFileDir(Stage.FinalDir) + '\.git-' +
    Copy(GetSHA256OfUnicodeString(ExpandConstant('{tmp}') + IntToStr(Random(MaxInt))), 1, 16);
  if not CreateDir(PrivateDir) then GitUnsafe(PrivateDir);
  Stage.Root := PrivateDir;
  Stage.Pending[GitPrivateID] := GitDirectoryID(PrivateDir);
  try
    try
      ExtractArchive(Archive, PrivateDir, '', True, @OnExtract);
    except
      RaiseException(GitText('PortableGit extraction failed: ', 'PortableGit 解压失败：') +
        GetExceptionMessage);
    end;
    if not GitProgress('init', 0, 0) then GitReportCancellation;
    if GitDirectoryID(PrivateDir) <> Stage.Pending[GitPrivateID] then GitUnsafe(PrivateDir);
    if not VerifyPortable(PrivateDir, True) then GitUnsafe(PrivateDir);
  finally
    // Includes partial output on extraction failure and changes by post-install.
    GitRecordStage(Stage);
  end;
  if not GitProgress('init', 0, 0) then GitReportCancellation;
end;

function StagePortable(const Plan: TInstallPlan; var Stage: TGitStage): String;
var
  I: Integer;
  Archive, ParentID: String;
  Locked: TFileStream;
begin
  Result := '';
  if not Plan.WantPortable or Plan.Git.Usable then Exit;
  if Plan.Git.Source = 'unknown' then begin
    Result := CustomMessage('GitUnavailable');
    Exit;
  end;
  try
    Stage.FinalDir := AddBackslash(Plan.RootDir) + 'git';
    // post-install.bat expands its own path in an unquoted CD command.
    for I := 1 to Length(Plan.RootDir) do
      if Pos(Plan.RootDir[I], '&|<>^%!();"') <> 0 then GitUnsafe(Plan.RootDir);
    SetArrayLength(Stage.Pending, GitFirstItem);
    ParentID := GitDirectoryID(Plan.RootDir);
    Stage.Pending[GitOriginalID] := GitEmptyTarget(Stage.FinalDir);
    Archive := GitDownload;
    if not GitProgress('check', 0, 0) then GitReportCancellation;
    Locked := TFileStream.Create(Archive, GitReadDenyWrite);
    try
      if not SameText(GetSHA256OfFile(Archive), '{#GitSHA256}') then
        RaiseException(GitText('PortableGit SHA-256 mismatch. Nothing was extracted.',
          'PortableGit SHA-256 校验失败，未解压。'));
      GitExtractAndInitialize(Archive, ParentID, Stage);
    finally
      Locked.Free;
    end;
  except
    Result := GetExceptionMessage;
    RollbackPortable(Stage);
  end;
end;

procedure GitMoveItems(var Stage: TGitStage);
var
  I: Integer;
  Item, Destination: String;
begin
  if GitDirectoryID(Stage.Root) <> Stage.Pending[GitPrivateID] then GitUnsafe(Stage.Root);
  GitCheckInventory(Stage, Stage.Root);
  if GitEmptyTarget(Stage.FinalDir) <> Stage.Pending[GitOriginalID] then GitUnsafe(Stage.FinalDir);
  if Stage.Pending[GitOriginalID] = '' then begin
    if not RenameFile(Stage.Root, Stage.FinalDir) then GitUnsafe(Stage.FinalDir);
    Stage.Root := Stage.FinalDir;
  end;
  I := GitFirstItem;
  while I < GetArrayLength(Stage.Pending) do begin
    Item := Stage.Pending[I];
    Destination := Stage.FinalDir + '\' + ExtractFileName(Item);
    if Stage.Root <> Stage.FinalDir then begin
      if GitDirectoryID(Stage.FinalDir) <> Stage.Pending[GitOriginalID] then GitUnsafe(Stage.FinalDir);
      if not RenameFile(Item, Destination) then GitUnsafe(Destination);
    end;
    Stage.Pending[I] := Destination;
    I := I + 2;
#if GitFailure == "publish"
    if Stage.Root <> Stage.FinalDir then RaiseException('PortableGit: partial publish fixture');
#endif
  end;
end;

function PublishPortable(var Stage: TGitStage): Boolean;
var
  ExpectedID: String;
begin
  Result := False;
  if Stage.Committed or (Stage.Root = '') then Exit;
  try
    if not GitProgress('publish', 0, 0) then GitReportCancellation;
    GitMoveItems(Stage);
    ExpectedID := Stage.Pending[GitOriginalID];
    if Stage.Root = Stage.FinalDir then ExpectedID := Stage.Pending[GitPrivateID];
    if GitDirectoryID(Stage.FinalDir) <> ExpectedID then GitUnsafe(Stage.FinalDir);
    GitCheckInventory(Stage, Stage.FinalDir);
    if not VerifyPortable(Stage.FinalDir, False) then Exit;
    if Stage.Root <> Stage.FinalDir then begin
      if GitDirectoryID(Stage.Root) <> Stage.Pending[GitPrivateID] then GitUnsafe(Stage.Root);
      if not RemoveDir(Stage.Root) then GitUnsafe(Stage.Root);
    end;
    Stage.Committed := True;
    SetArrayLength(Stage.Pending, 0);
    Stage.Root := '';
    Result := True;
  except
    // The caller reports the failure and invokes RollbackPortable before PATH.
    Log('PortableGit publish: ' + GetExceptionMessage);
  end;
end;
