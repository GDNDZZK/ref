// Included from ref.iss [Code]. Git is never part of the uninstall log.
#define GitTag "v2.56.1.windows.2"
#if Target == "x86_64-pc-windows-msvc"
  #define GitAsset "PortableGit-2.56.1.2-64-bit.7z.exe"
  #define GitSHA256 "61c3b2828a05e801c8b0f70abfd6df3d8af8c25dfd117d96aadb28f6f326f391"
  #define GitRuntime "ucrt64"
  #define GitAssetBytes 69576064
#elif Target == "aarch64-pc-windows-msvc"
  #define GitAsset "PortableGit-2.56.1.2-arm64.7z.exe"
  #define GitSHA256 "6f417e0941afd7fb2db81ffea2984bb77b8df23e595cb183bc38fb3b6d43e30e"
  #define GitRuntime "clangarm64"
  #define GitAssetBytes 66947504
#else
  #error Unsupported PortableGit target
#endif

#ifdef RefSetupTest
  #if RefSetupTest != "1"
    #error Invalid PortableGit test mode
  #endif
  #ifdef RefSetupRealGit
    #if RefSetupRealGit != "1" || defined(RefSetupShortcuts)
      #error Invalid real Git fixture
    #endif
  #endif
#endif
#if !defined(RefSetupTest) || defined(RefSetupRealGit)
  #if defined(GitFixture) || defined(GitFailure) || defined(GitBarrier)
    #error Real Git cannot use fault injection
  #endif
  #define RealPortable
#endif
#if defined(RealPortable) || defined(GitFixture)
  #define PortableArchive
#endif
#ifdef GitFixture
  #if GitFixture != "1"
    #error Invalid synthetic archive mode
  #endif
#elif defined(GitBarrier)
  #error Git barriers require a synthetic archive
#endif
#ifndef GitFailure
  #define GitFailure ""
#endif

const
  GitDownloadUrl = 'https://github.com/git-for-windows/git/releases/download/{#GitTag}/{#GitAsset}';
  GitStageSuffixLength = 22; // \.git- followed by 16 hex digits
#ifdef GitFixture
  GitBytes = {#FixtureGitBytes};
  GitSourceSHA256 = '{#FixtureGitSHA256}';
  GitStart = {#FixtureGitStart};
  GitNextOffset = {#FixtureGitNextOffset};
  GitNextSize = {#FixtureGitNextSize};
  GitHeaderHex = '{#FixtureGitHeaderHex}';
  GitSliceSHA256 = '{#FixtureGitSliceSHA256}';
  GitTreeSHA256 = '{#FixtureGitTreeSHA256}';
  GitEntryCount = {#FixtureGitEntryCount};
  GitUnpackedBytes = {#FixtureGitUnpackedBytes};
  GitFixtureResult = 'initialized';
  GitPostBytes = 11;
  GitMaxRelative = 29; // etc/post-install/fixture.post
#elif defined(RealPortable)
  GitBytes = {#GitAssetBytes};
  GitSourceSHA256 = '{#GitSHA256}';
  GitStart = {#PortableStart};
  GitNextOffset = {#PortableNextOffset};
  GitNextSize = {#PortableNextSize};
  GitHeaderHex = '{#PortableHeaderHex}';
  GitSliceSHA256 = '{#PortableSliceSHA256}';
  GitTreeSHA256 = '{#PortableTreeSHA256}';
  GitEntryCount = {#PortableEntryCount};
  GitUnpackedBytes = {#PortableUnpackedBytes};
  GitMaxRelative = {#PortableMaxRelative};
  GitPostBytes = 16777216; // 16 MiB for network configuration copies
#else
  // Offline selection, cancellation and bad-hash tests have no payload.
  GitBytes = {#GitAssetBytes};
  GitSourceSHA256 = '{#GitSHA256}';
  GitNextOffset = 0;
  GitNextSize = 0;
  GitUnpackedBytes = 0;
  GitPostBytes = 0;
  GitMaxRelative = 0;
#endif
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
  Log('GitFixture: cancel');
  Result := False;
#endif
end;

procedure GitReportCancellation;
begin
  RaiseException(GitText('PortableGit installation cancelled.', '已取消安装 PortableGit。'));
end;

// Only Git tree members have relative paths. Keep external paths leaf-only.
function GitDiagnosticPath(Path: String): String;
begin
  if (PendingGit.Root <> '') and PathStartsWith(Path, PendingGit.Root + '\', False) then
    Delete(Path, 1, Length(PendingGit.Root) + 1)
  else if (PendingGit.FinalDir <> '') and PathStartsWith(Path, PendingGit.FinalDir + '\', False) then
    Delete(Path, 1, Length(PendingGit.FinalDir) + 1)
  else if ExtractFileDrive(Path) <> '' then
    Path := ExtractFileName(Path);
  StringChangeEx(Path, '\', '/', True);
  if Pos('/', Path) = 0 then Result := ' file=' + Path
  else Result := ' rel=' + Path;
end;

procedure GitWinError(Path: String; Code: Cardinal; CheckName: String);
begin
  Log('RefSetup: GitWinError check=' + CheckName + ' win32=' + IntToStr(Code) + GitDiagnosticPath(Path));
  RaiseException(Path + ': ' + SysErrorMessage(Code));
end;

#ifdef RealPortable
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
    'MSYS=winsymlinks:sys' + #0 +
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
    GitWinError(ProgramName, Code, 'launch');
  if Code <> 0 then
    RaiseException(ProgramName + GitText(' exited with code ', ' 退出码：') + IntToStr(Code));
end;

// x86 STARTUPINFOW and JOBOBJECT_BASIC_ACCOUNTING_INFORMATION.
type
  TGitStartup = record
    Bytes: DWORD;
    Reserved: array[0..9] of DWORD;
    Flags: DWORD;
    Hidden: array[0..4] of DWORD;
  end;
  TGitProcess = record
    Process, Thread, ProcessID, ThreadID: DWORD;
  end;
  TGitAccounting = record
    Times: array[0..3] of Int64;
    Faults, Total, Active, Terminated: DWORD;
  end;

function GitCreateJob(Security, Name: NativeUInt): NativeUInt;
  external 'CreateJobObjectW@kernel32.dll stdcall setuponly';
function GitLaunch(Exe, Command: String; ProcessAttrs, ThreadAttrs: NativeUInt; Inherit: BOOL;
  Flags: DWORD; Environment, Dir: String; var Startup: TGitStartup; var Child: TGitProcess): BOOL;
  external 'CreateProcessW@kernel32.dll stdcall setuponly';
function GitAssign(Job, Process: NativeUInt): BOOL;
  external 'AssignProcessToJobObject@kernel32.dll stdcall setuponly';
function GitResume(Thread: NativeUInt): DWORD;
  external 'ResumeThread@kernel32.dll stdcall setuponly';
function GitAccounting(Job: NativeUInt; Kind: DWORD; var Info: TGitAccounting; Bytes, Returned: DWORD): BOOL;
  external 'QueryInformationJobObject@kernel32.dll stdcall setuponly';
function GitExit(Process: NativeUInt; var Code: DWORD): BOOL;
  external 'GetExitCodeProcess@kernel32.dll stdcall setuponly';
function GitStopSuspended(Process: NativeUInt; Code: DWORD): BOOL;
  external 'TerminateProcess@kernel32.dll stdcall setuponly';
function GitCloseProcessHandle(H: NativeUInt): BOOL;
  external 'CloseHandle@kernel32.dll stdcall setuponly';

const
  BasicAccounting = 1;
  AccountingBytes = 48;
  StartupBytes = 68;
  UseShowWindow = 1;
  CreateSuspended = 4;
  CreateUnicodeEnvironment = $0400;

procedure GitWaitForTree(Job: NativeUInt; var Busy: Boolean);
var
  Info: TGitAccounting;
  I: Integer;
begin
  for I := 1 to GitMaxPolls do begin
    if not GitAccounting(Job, BasicAccounting, Info, AccountingBytes, 0) then
      GitWinError('QueryInformationJobObject', DLLGetLastError, 'job-query');
    if Info.Active = 0 then begin
      Busy := False;
      Exit;
    end;
    Sleep(GitPollIntervalMs);
  end;
  RaiseException(GitText('PortableGit initialization timed out.', 'PortableGit 初始化超时。'));
end;

function GitInitializeReal(Tree: String; var Busy: Boolean): DWORD;
var
  Startup: TGitStartup;
  Child: TGitProcess;
  Job: NativeUInt;
  Code: DWORD;
  Exe, Command: String;
begin
  Log('RefSetup: GitInitializeReal');
  Exe := Tree + '\git-bash.exe';
  Command := '"' + Exe + '" --needs-console --hide --no-cd --command=post-install.bat';
  Startup.Bytes := StartupBytes;
  Startup.Flags := UseShowWindow;
  Job := GitCreateJob(0, 0);
  if Job = 0 then GitWinError('CreateJobObjectW', DLLGetLastError, 'job-create');
  try
    // Assign before any descendant can start. A timeout leaves Busy set.
    if not GitLaunch(Exe, Command, 0, 0, False, CreateSuspended or CreateUnicodeEnvironment,
      GitEnvironment(Tree), Tree, Startup, Child) then
      GitWinError(Exe, DLLGetLastError, 'launch');
    try
      if not GitAssign(Job, Child.Process) then begin
        Code := DLLGetLastError;
        if not GitStopSuspended(Child.Process, 1) then GitWinError('TerminateProcess', DLLGetLastError, 'stop');
        GitWinError('AssignProcessToJobObject', Code, 'job-assign');
      end;
      Busy := True;
      if GitResume(Child.Thread) <> 1 then begin
        if not GitStopSuspended(Child.Process, 1) then GitWinError('TerminateProcess', DLLGetLastError, 'stop');
        RaiseException('PortableGit: ResumeThread');
      end;
      GitWaitForTree(Job, Busy);
      if not GitExit(Child.Process, Code) then GitWinError('GetExitCodeProcess', DLLGetLastError, 'exit-code');
      Log('RefSetup: GitInitializeExit code=' + IntToStr(Code));
      Result := Code;
    finally
      if not GitCloseProcessHandle(Child.Thread) then Log('PortableGit: thread close failed');
      if not GitCloseProcessHandle(Child.Process) then Log('PortableGit: process close failed');
    end;
  finally
    if not GitCloseProcessHandle(Job) then Log('PortableGit: job close failed');
  end;
end;

procedure GitCheckSigner;
var
  Code: Integer;
  Started: Boolean;
  Saved: NativeUInt;
  Params, Sys: String;
begin
  Log('RefSetup: GitCheckSigner');
  Sys := ExpandConstant('{sys}');
  // No user input in the command. The download stays locked throughout.
  Params := '-NoLogo -NoProfile -NonInteractive -Command "' +
    '$ErrorActionPreference=''Stop''; $s=Microsoft.PowerShell.Security\Get-AuthenticodeSignature ' +
    '-LiteralPath ($env:TEMP+''\{#GitAsset}''); ' +
    'function Hash($c){[BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($c.RawData)).Replace(''-'','''')} ' +
    'if ($s.Status -ne ''Valid'' -or $s.SignatureType -ne ''Authenticode'' -or ' +
    '(Hash $s.SignerCertificate) -ne ''{#PortableSigner}'' -or ' +
    '(Hash $s.TimeStamperCertificate) -ne ''{#PortableTimestamp}'') {exit 1}; exit 0"';
  Saved := GitSaveEnvironment;
  if Saved = 0 then GitWinError('GetEnvironmentStringsW', DLLGetLastError, 'environment-save');
  try
    if not GitSetEnvironment(GitEnvironment(Sys)) then GitWinError('SetEnvironmentStringsW', DLLGetLastError, 'environment-set');
    try
      Started := Exec(Sys + '\WindowsPowerShell\v1.0\powershell.exe', Params, Sys,
        SW_HIDE, ewWaitUntilTerminated, Code);
      GitCheckExit('PortableGit Authenticode', Started, Code);
    finally
      if not GitRestoreEnvironment(Saved) then GitWinError('SetEnvironmentStringsW', DLLGetLastError, 'environment-restore');
    end;
  finally
    if not GitFreeEnvironment(Saved) then GitWinError('FreeEnvironmentStringsW', DLLGetLastError, 'environment-free');
  end;
end;

procedure GitCheckVersion(Tree, ProgramName, Params: String);
var
  Started: Boolean;
  Code: Integer;
  Output: TExecOutput;
begin
  Log('RefSetup: GitCheckVersion' + GitDiagnosticPath(ProgramName));
  Started := ExecAndCaptureOutput(Tree + '\' + ProgramName, Params, Tree,
    SW_HIDE, ewWaitUntilTerminated, Code, Output);
  if Started and (ProgramName = GitShell) then begin
    case Code of
      31: Log('RefSetup: GitCheckVersion class=command-not-found');
      32: Log('RefSetup: GitCheckVersion class=command-identity');
      33: Log('RefSetup: GitCheckVersion class=exec-path');
    end;
  end;
  GitCheckExit(ProgramName, Started, Code);
  if Output.Error or (Length(Output.StdErr) <> 0) or (Length(Output.StdOut) <> 1) then begin
    Log('RefSetup: GitCheckVersion class=invalid-output' + GitDiagnosticPath(ProgramName));
    RaiseException(ProgramName + GitText(': invalid output.', '：输出异常。'));
  end;
  if Output.StdOut[0] <> 'git version ' + Copy('{#GitTag}', 2, Length('{#GitTag}')) then
    RaiseException(ProgramName + GitText(': unexpected Git version.', '：Git 版本不匹配。'));
end;

procedure GitRealChecks(Tree: String);
var
  Saved: NativeUInt;
begin
  Saved := GitSaveEnvironment;
  if Saved = 0 then GitWinError('GetEnvironmentStringsW', DLLGetLastError, 'environment-save');
  try
    if not GitSetEnvironment(GitEnvironment(Tree)) then
      GitWinError('SetEnvironmentStringsW', DLLGetLastError, 'environment-set');
    try
      GitCheckVersion(Tree, GitWrapper, '--version');
      // MSYS can omit the .exe suffix. Check file identity, not a path prefix.
      GitCheckVersion(Tree, GitShell, '--noprofile --norc -c "g=$(command -v git) || exit 31; ' +
        '[[ ${g%.exe}.exe -ef ./{#GitRuntime}/bin/git.exe || ' +
        '${g%.exe}.exe -ef ./cmd/git.exe ]] || exit 32; ' +
        'p=$(git --exec-path) && [[ $p -ef ./{#GitRuntime}/libexec/git-core ]] || exit 33; ' +
        'git --version"');
    finally
      if not GitRestoreEnvironment(Saved) then
        GitWinError('SetEnvironmentStringsW', DLLGetLastError, 'environment-restore');
    end;
  finally
    if not GitFreeEnvironment(Saved) then
      GitWinError('FreeEnvironmentStringsW', DLLGetLastError, 'environment-free');
  end;
end;
#endif

type
  TGitFileInfo = record
    Attributes: DWORD;
    Created, Accessed, Modified: TFileTime;
    Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow: DWORD;
  end;
  TGitHandles = array of NativeInt;
  TGitDisposition = record
    DeleteFile: Byte;
  end;
  TGitStream = record
    Size: Int64;
    Name: array[0..295] of Word;
  end;

const
  GitOpenExisting = 3;
  GitCreateNew = 1;
  GitRead = $80000000;
  GitWrite = $40000000;
  GitList = 1;
  GitDelete = $10000;
  GitReadAttributes = $80;
  GitShareRead = 1;
  GitShareWrite = 2;
  GitShareDelete = 4;
  GitRenameClass = 3;
  GitRenameHeaderBytes = 12;
  GitDispositionClass = 4;
  GitEndOfStreams = 38; // ERROR_HANDLE_EOF
  GitOpenReparsePoint = $00200000;
  GitBackupSemantics = $02000000;

function GitOpen(Name: String; Access, Share: DWORD; Security: NativeUInt;
  Disposition, Flags: DWORD; Template: NativeUInt): NativeInt;
  external 'CreateFileW@kernel32.dll stdcall setuponly';
function GitFileInfo(Handle: NativeInt; var Info: TGitFileInfo): BOOL;
  external 'GetFileInformationByHandle@kernel32.dll stdcall setuponly';
function GitClose(Handle: NativeInt): BOOL;
  external 'CloseHandle@kernel32.dll stdcall setuponly';
function GitSetDisposition(Handle: NativeInt; InfoClass: Integer;
  var Buffer: TGitDisposition; Bytes: DWORD): BOOL;
  external 'SetFileInformationByHandle@kernel32.dll stdcall setuponly';
function GitFirstStream(Path: String; Level: Integer; var Data: TGitStream; Flags: DWORD): NativeInt;
  external 'FindFirstStreamW@kernel32.dll stdcall setuponly';
function GitNextStream(H: NativeInt; var Data: TGitStream): BOOL;
  external 'FindNextStreamW@kernel32.dll stdcall setuponly';
function GitFindClose(H: NativeInt): BOOL;
  external 'FindClose@kernel32.dll stdcall setuponly';

procedure GitUnsafe(Path, CheckName: String);
begin
  Log('RefSetup: GitUnsafe check=' + CheckName + GitDiagnosticPath(Path));
  RaiseException(GitText('Unsafe or changed PortableGit path: ',
    'PortableGit 路径不安全或已变更：') + Path);
end;

procedure GitRelease(H: NativeInt);
begin
  if not GitClose(H) then GitWinError('CloseHandle', DLLGetLastError, 'close');
end;

procedure GitReadInfo(H: NativeInt; Path: String; var Info: TGitFileInfo);
begin
  if not GitFileInfo(H, Info) then GitWinError(Path, DLLGetLastError, 'file-info');
  if (Info.Attributes and (FILE_ATTRIBUTE_REPARSE_POINT or PathOffline)) <> 0 then
    GitUnsafe(Path, 'reparse-or-offline');
  if ((Info.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0) and (Info.Links <> 1) then
    GitUnsafe(Path, 'single-link');
end;

function GitID(const Info: TGitFileInfo): String;
begin
  Result := Format('%x:%x:%x:%x:%x', [Info.Volume, Info.IndexHigh, Info.IndexLow,
    Info.Created.dwHighDateTime, Info.Created.dwLowDateTime]);
end;

function GitDir(const Info: TGitFileInfo): Boolean;
begin
  Result := (Info.Attributes and FILE_ATTRIBUTE_DIRECTORY) <> 0;
end;

function GitOpenExistingItem(Path: String; Access, Share: DWORD; var Info: TGitFileInfo): NativeInt;
begin
  Result := GitOpen(Path, Access, Share, 0, GitOpenExisting,
    GitOpenReparsePoint or GitBackupSemantics, 0);
  if Result = -1 then GitWinError(Path, DLLGetLastError, 'open');
  try
    GitReadInfo(Result, Path, Info);
  except
    GitRelease(Result);
    RaiseException(GetExceptionMessage);
  end;
end;

function GitIdentity(Path: String; var Directory: Boolean): String;
var
  H: NativeInt;
  Info: TGitFileInfo;
begin
  H := GitOpenExistingItem(Path, 0, GitShareRead or GitShareWrite, Info);
  try
    Directory := GitDir(Info);
    Result := GitID(Info);
  finally
    GitRelease(H);
  end;
end;

function GitDirectoryID(Path: String): String;
var
  Directory: Boolean;
begin
  if ProbeLocalDirectory(Path) <> LocalFilePresent then GitUnsafe(Path, 'directory-probe');
  Result := GitIdentity(Path, Directory);
  if not Directory then GitUnsafe(Path, 'directory-type');
end;

// Keep each ancestor open without FILE_SHARE_DELETE until the operation ends.
function GitPin(Path, Expected: String; var Locks: TGitHandles): String;
var
  Info: TGitFileInfo;
  I: Integer;
begin
  I := GetArrayLength(Locks);
  SetArrayLength(Locks, I + 1);
  Locks[I] := -1;
  Locks[I] := GitOpenExistingItem(Path, GitList, GitShareRead or GitShareWrite, Info);
  Result := GitID(Info);
  if not GitDir(Info) or ((Expected <> '') and (Result <> Expected)) then GitUnsafe(Path, 'pin-identity');
end;

function GitPinPath(Path, Expected: String; var Locks: TGitHandles): String;
var
  I: Integer;
begin
  if ProbeLocalDirectory(Path) <> LocalFilePresent then GitUnsafe(Path, 'pin-probe');
  if Length(Path) > 3 then GitPin(Copy(Path, 1, 3), '', Locks);
  for I := 4 to Length(Path) do
    if Path[I] = '\' then GitPin(Copy(Path, 1, I - 1), '', Locks);
  Result := GitPin(Path, Expected, Locks);
end;

procedure GitUnpin(var Locks: TGitHandles);
var
  I: Integer;
  ErrorCode: Cardinal;
begin
  ErrorCode := 0;
  for I := GetArrayLength(Locks) - 1 downto 0 do
    if Locks[I] <> -1 then
      if not GitClose(Locks[I]) then ErrorCode := DLLGetLastError;
  SetArrayLength(Locks, 0);
  if ErrorCode <> 0 then GitWinError('CloseHandle', ErrorCode, 'unpin');
end;

procedure GitCheckStreams(Path: String; Directory: Boolean);
var
  H: NativeInt;
  Data: TGitStream;
  I: Integer;
  Name: String;
  Code: Cardinal;
begin
  H := GitFirstStream(Path, 0, Data, 0);
  if H = -1 then begin
    Code := DLLGetLastError;
    if Directory and (Code = GitEndOfStreams) then Exit;
    GitWinError(Path, Code, 'stream-first');
  end;
  try
    Name := '';
    for I := 0 to 295 do begin
      if Data.Name[I] = 0 then Break;
      Name := Name + Chr(Data.Name[I]);
    end;
    if Directory or (Name <> '::$DATA') then GitUnsafe(Path, 'default-stream');
    if GitNextStream(H, Data) then GitUnsafe(Path, 'extra-stream');
    Code := DLLGetLastError;
    if Code <> GitEndOfStreams then GitWinError(Path, Code, 'stream-next');
  finally
    if not GitFindClose(H) then GitWinError(Path, DLLGetLastError, 'stream-close');
  end;
end;

procedure GitDispose(H: NativeInt; Path: String);
var
  Buffer: TGitDisposition;
begin
  Buffer.DeleteFile := 1;
  if not GitSetDisposition(H, GitDispositionClass, Buffer, 1) then GitWinError(Path, DLLGetLastError, 'disposition');
end;

function GitHandleDigest(H: NativeInt; Path: String): String;
var
  Stream: THandleStream;
begin
  Stream := THandleStream.Create(H);
  try
    if Stream.Seek(0, soFromBeginning) <> 0 then GitUnsafe(Path, 'digest-seek');
    Result := LowerCase(GetSHA256OfStream(Stream));
  finally
    Stream.Free;
  end;
end;

#ifdef PortableArchive
procedure GitCheckLongPath(Path: String); forward;
#endif

// For new directories the filesystem also requires emptiness at disposition.
procedure GitRemoveOwned(Path, Expected: String; Directory: Boolean; Digest: String);
var
  H, Guard: NativeInt;
  Info: TGitFileInfo;
begin
  Guard := GitOpenExistingItem(Path, GitRead, GitShareRead or GitShareDelete, Info);
  try
    if (GitID(Info) <> Expected) or (GitDir(Info) <> Directory) then GitUnsafe(Path, 'remove-identity');
    GitCheckStreams(Path, Directory);
    if not Directory then
      if GitHandleDigest(Guard, Path) <> Digest then GitUnsafe(Path, 'remove-digest');
    H := GitOpenExistingItem(Path, GitDelete or GitReadAttributes, GitShareRead, Info);
    try
      if GitID(Info) <> Expected then GitUnsafe(Path, 'dispose-identity');
#ifdef PortableArchive
      GitCheckLongPath(Path);
#endif
      GitDispose(H, Path);
    finally
      GitRelease(H);
    end;
  finally
    GitRelease(Guard);
  end;
end;

function GitNewFile(Path: String): NativeInt;
begin
  Result := GitOpen(Path, GitRead or GitWrite or GitDelete, 0, 0, GitCreateNew, GitOpenReparsePoint, 0);
  if Result = -1 then GitWinError(Path, DLLGetLastError, 'create-file');
end;

function GitNewDirectory(Parent: String): String;
begin
  Result := AddBackslash(Parent) + '.git-' +
    Copy(GetSHA256OfUnicodeString(ExpandConstant('{tmp}') + IntToStr(Random(MaxInt))), 1, 16);
  if not CreateDir(Result) then GitUnsafe(Result, 'create-stage');
end;

#ifdef PortableArchive
function GitSliceLength(Source: TFileStream): Int64;
var
  Total, Remaining: Int64;
  Header: AnsiString;
  I: Integer;
begin
  Total := Source.Seek(0, soFromEnd);
  if (Total <> GitBytes) or (Total < SevenZipHeaderBytes) then GitUnsafe('{#GitAsset}', 'archive-size');
  if (GitStart < 0) or (GitStart > Total - SevenZipHeaderBytes) then GitUnsafe('S', 'slice-start');
  Remaining := Total - GitStart - SevenZipHeaderBytes;
  if (GitNextOffset < 0) or (GitNextOffset > Remaining) then GitUnsafe('O', 'slice-offset');
  Remaining := Remaining - GitNextOffset;
  if (GitNextSize <= 0) or (GitNextSize > Remaining) then GitUnsafe('N', 'slice-next-size');
  Result := Total - GitStart - (Remaining - GitNextSize);

  if Source.Seek(GitStart, soFromBeginning) <> GitStart then GitUnsafe('S', 'header-seek');
  SetLength(Header, SevenZipHeaderBytes);
  Source.ReadBuffer(Header, SevenZipHeaderBytes);
  if Length(GitHeaderHex) <> 2 * SevenZipHeaderBytes then GitUnsafe('H', 'header-size');
  for I := 1 to SevenZipHeaderBytes do
    if LowerCase(Format('%.2x', [Ord(Header[I])])) <> Copy(GitHeaderHex, 2 * I - 1, 2) then
      GitUnsafe('H', 'header-content');
  if Source.Seek(GitStart, soFromBeginning) <> GitStart then GitUnsafe('S', 'slice-seek');
end;

procedure GitCopySlice(Source: TFileStream; Dest: THandleStream; Count: Int64);
var
  Done, Chunk: Int64;
begin
  Done := 0;
  while Done < Count do begin
    Chunk := Count - Done;
    if Chunk > MiB then Chunk := MiB;
    if Dest.CopyFrom(Source, Chunk, 65536) <> Chunk then GitUnsafe('payload.7z', 'slice-copy');
    Done := Done + Chunk;
    if not GitProgress('check', Done, Count) then GitReportCancellation;
#if GitFailure == "slice-cancel"
    GitReportCancellation;
#endif
  end;
  if Source.Seek(0, soFromCurrent) <> GitStart + Count then GitUnsafe('{#GitAsset}', 'source-position');
  if Dest.Seek(0, soFromCurrent) <> Count then GitUnsafe('payload.7z', 'slice-position');
  if Dest.Seek(0, soFromEnd) <> Count then GitUnsafe('payload.7z', 'slice-length');
end;

function GitWriteSlice(Source: TFileStream; Path: String; Count: Int64): String;
var
  H: NativeInt;
  Dest: THandleStream;
  Info: TGitFileInfo;
begin
  H := GitNewFile(Path);
  try
    try
      GitReadInfo(H, Path, Info);
      Result := GitID(Info);
      Dest := THandleStream.Create(H);
      try
        GitCopySlice(Source, Dest, Count);
      finally
        Dest.Free;
      end;
      // A bad slice can still be discarded through its exclusive creation handle.
      if GitHandleDigest(H, Path) <> GitSliceSHA256 then GitUnsafe(Path, 'slice-digest');
    except
      GitDispose(H, Path);
      RaiseException(GetExceptionMessage);
    end;
  finally
    GitRelease(H);
  end;
end;

procedure GitVerifyLocked(Locked: TFileStream; Path, Expected, Digest: String; Count: Int64);
var
  Info: TGitFileInfo;
begin
  GitReadInfo(Locked.Handle, Path, Info);
  if GitDir(Info) or (GitID(Info) <> Expected) then GitUnsafe(Path, 'locked-identity');
  GitCheckStreams(Path, False);
  if Locked.Seek(0, soFromEnd) <> Count then GitUnsafe(Path, 'locked-size');
  if GetSHA256OfFile(Path) <> Digest then
    RaiseException(GitText('PortableGit SHA-256 mismatch. Nothing was extracted.',
      'PortableGit SHA-256 校验失败，未解压。'));
end;
#endif

#ifndef RealPortable
function GitWriteFixture(Path: String; Data: AnsiString): String;
var
  H: NativeInt;
  Dest: THandleStream;
  Info: TGitFileInfo;
begin
  H := GitNewFile(Path);
  try
    GitReadInfo(H, Path, Info);
    Result := GitID(Info);
    Dest := THandleStream.Create(H);
    try
      Dest.WriteBuffer(Data, Length(Data));
    finally
      Dest.Free;
    end;
  finally
    GitRelease(H);
  end;
end;

#endif

function GitDownload: String;
#if GitFailure == "hash"
var
  Expected: String;
  Locked: TFileStream;
#endif
begin
  Result := ExpandConstant('{tmp}\{#GitAsset}');
  if not OnDownload(GitDownloadUrl, '{#GitAsset}', 0, 0) then GitReportCancellation;
#ifdef GitFixture
  Result := '{#FixtureRoot}\git-fixture.bin';
#elif defined(RefSetupTest) && (GitFailure == "hash")
  Expected := GitWriteFixture(Result, 'invalid fixture');
  try
    Locked := TFileStream.Create(Result, GitReadDenyWrite);
    try
      if GetSHA256OfFile(Result) = GitSourceSHA256 then GitUnsafe(Result, 'fixture-digest');
      Log('GitFixture: hash');
      RaiseException('PortableGit SHA-256 mismatch. Nothing was extracted.');
    finally
      Locked.Free;
    end;
  finally
    GitRemoveOwned(Result, Expected, False, GetSHA256OfString('invalid fixture'));
  end;
#elif !defined(RealPortable)
  Log('GitFixture: offline');
  RaiseException('PortableGit: offline fixture');
#else
  try
    DownloadTemporaryFile(GitDownloadUrl, '{#GitAsset}', '{#GitSHA256}', @OnDownload);
  except
    RaiseException(GitText('PortableGit download or verification failed: ',
      'PortableGit 下载或校验失败：') + GetExceptionMessage);
  end;
#endif
end;

#ifdef PortableArchive
type
  TGitFindData = record
    Attributes: DWORD;
    Created, Accessed, Modified: TFileTime;
    SizeHigh, SizeLow, Reserved0, Reserved1: DWORD;
    Name: array[0..259] of Word;
    Alternate: array[0..13] of Word;
  end;

const
  GitEnumerationEnd = 18; // ERROR_NO_MORE_FILES
  GitEqual = 2; // CSTR_EQUAL
  GitArchiveAttribute = $20; // FILE_ATTRIBUTE_ARCHIVE
  GitNormalAttribute = $80; // FILE_ATTRIBUTE_NORMAL
#ifdef GitFixture
  GitFixtureEntries = 19; // ten files, nine directories
  GitFixtureScript = 'etc/post-install/fixture.post';
  GitFixtureOutput = 'init.ok';
  // Let Inno 7.1.1's 50 ms progress interval elapse before the next file.
  GitFixtureStartPauseMs = 100;
#endif

function GitFindFirst(Pattern: String; var Data: TGitFindData): NativeInt;
  external 'FindFirstFileW@kernel32.dll stdcall setuponly';
function GitFindNext(H: NativeInt; var Data: TGitFindData): BOOL;
  external 'FindNextFileW@kernel32.dll stdcall setuponly';
function GitCompareOrdinal(A: String; ALen: Integer; B: String; BLen: Integer; Fold: BOOL): Integer;
  external 'CompareStringOrdinal@kernel32.dll stdcall setuponly';

function GitPath(Tree, Rel: String): String;
begin
  StringChangeEx(Rel, '/', '\', True);
  Result := AddBackslash(Tree) + Rel;
end;

function GitOrder(A, B: String; Fold: Boolean): Integer;
var
  Compared: Integer;
begin
  Compared := GitCompareOrdinal(A, Length(A), B, Length(B), Fold);
  if Compared = 0 then GitWinError('CompareStringOrdinal', DLLGetLastError, 'compare-ordinal');
  Result := Compared - GitEqual;
end;

function GitLongName(const Found: TGitFindData): String;
var
  I: Integer;
begin
  Result := '';
  for I := 0 to 259 do begin
    if Found.Name[I] = 0 then Break;
    Result := Result + Chr(Found.Name[I]);
  end;
end;

// An ID survives a case-only rename. With the path pinned, query each actual
// long name, never the short alias or the spelling passed to CreateFileW.
procedure GitCheckLongPath(Path: String);
var
  Found: TGitFindData;
  H: NativeInt;
  Name: String;
begin
  while Length(Path) > 3 do begin
    H := GitFindFirst(Path, Found);
    if H = -1 then GitWinError(Path, DLLGetLastError, 'long-name-query');
    try
      Name := GitLongName(Found);
      if GitOrder(Name, ExtractFileName(Path), False) <> 0 then begin
        Log('PortableGit long name changed: ' + AddBackslash(ExtractFileDir(Path)) + Name);
        GitUnsafe(Path, 'long-name');
      end;
    finally
      if not GitFindClose(H) then GitWinError(Path, DLLGetLastError, 'long-name-close');
    end;
    Path := ExtractFileDir(Path);
  end;
end;

procedure GitCheckName(Name, Path: String);
var
  Stem: String;
  I: Integer;
begin
  if (Name = '') or (Length(Name) > GitMaxRelative) then GitUnsafe(Path, 'name-length');
  if Pos(Name[Length(Name)], '. ') <> 0 then GitUnsafe(Path, 'name-suffix');
  for I := 1 to Length(Name) do begin
    if (Ord(Name[I]) < 32) or ((Ord(Name[I]) >= 127) and (Ord(Name[I]) <= 159)) then
      GitUnsafe(Path, 'name-control');
    // Match \/:*?"<>| by UTF-16 unit; Pos with a Char uses ANSI.
    case Ord(Name[I]) of
      $5C, $2F, $3A, $2A, $3F, $22, $3C, $3E, $7C: GitUnsafe(Path, 'name-character');
    end;
  end;
  Stem := UpperCase(Trim(Copy(Name, 1, Pos('.', Name + '.') - 1)));
  if (Stem = 'AUX') or (Stem = 'CON') or (Stem = 'PRN') or (Stem = 'NUL') or
    (Stem = 'CONIN$') or (Stem = 'CONOUT$') then GitUnsafe(Path, 'reserved-name');
  if Length(Stem) <> 4 then Exit;
  if (Copy(Stem, 1, 3) = 'LPT') or (Copy(Stem, 1, 3) = 'COM') then
    if Pos(Stem[4], '0123456789¹²³') <> 0 then GitUnsafe(Path, 'reserved-name');
end;

procedure GitAddName(Dir: String; const Found: TGitFindData; Names: TStringList);
var
  Name, Path: String;
  I: Integer;
begin
  Name := GitLongName(Found);
  if (Name = '.') or (Name = '..') then Exit;
  Path := Dir + '\' + Name;
  GitCheckName(Name, Path);
  if (Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then GitUnsafe(Path, 'reparse');
  if Names.Count >= GitEntryCount then GitUnsafe(Path, 'children-count');
  for I := 0 to Names.Count - 1 do
    if GitOrder(Name, Names[I], True) = 0 then GitUnsafe(Path, 'name-collision');
  Names.Add(Name);
end;

procedure GitChildren(Dir: String; Names: TStringList);
var
  Found: TGitFindData;
  H: NativeInt;
  Code: Cardinal;
begin
  H := GitFindFirst(Dir + '\*', Found);
  if H = -1 then GitWinError(Dir, DLLGetLastError, 'find-first');
  try
    repeat
      GitAddName(Dir, Found, Names);
    until not GitFindNext(H, Found);
    Code := DLLGetLastError;
    if Code <> GitEnumerationEnd then GitWinError(Dir, Code, 'find-next');
  finally
    if not GitFindClose(H) then GitWinError(Dir, DLLGetLastError, 'find-close');
  end;
end;

function GitEmptyTarget(Path: String): String;
var
  Names: TStringList;
  Locks: TGitHandles;
begin
  Result := '';
  if GitAttributes(Path) = GitInvalidAttributes then begin
    if DLLGetLastError = GitMissingFile then Exit;
    GitUnsafe(Path, 'target-probe');
  end;
  Names := TStringList.Create;
  try
    Result := GitPin(Path, '', Locks);
    GitCheckStreams(Path, True);
    GitChildren(Path, Names);
    if Names.Count <> 0 then GitUnsafe(Path, 'target-empty');
  finally
    Names.Free;
    GitUnpin(Locks);
  end;
end;

procedure GitCheckStamp(const Item: TGitBoundItem; Attributes: Cardinal; const Modified: TFileTime);
begin
  if Attributes <> Item.Attributes then GitUnsafe(Item.Rel, 'attributes');
  if (Modified.dwHighDateTime <> Item.Modified.dwHighDateTime) or
     (Modified.dwLowDateTime <> Item.Modified.dwLowDateTime) then GitUnsafe(Item.Rel, 'last-write');
end;

procedure GitCheckSize(Path: String; const Info: TGitFileInfo; Available: Int64);
begin
  if (Info.SizeHigh <> 0) or (Info.SizeLow > Available) then GitUnsafe(Path, 'size-limit');
end;

// Insert by full relative path, not directory traversal order or system locale.
procedure GitInsertItem(const Item: TGitBoundItem; var Items: TGitBoundItems);
var
  I: Integer;
begin
  I := GetArrayLength(Items);
  SetArrayLength(Items, I + 1);
  while I > 0 do begin
    if GitOrder(Items[I - 1].Rel, Item.Rel, False) < 0 then Break;
    Items[I] := Items[I - 1];
    I := I - 1;
  end;
  Items[I] := Item;
end;

procedure GitReadChildren(Tree, Prefix: String; var Items: TGitBoundItems; var Remaining: Int64);
var
  Names: TStringList;
  I: Integer;
  H: NativeInt;
  Info: TGitFileInfo;
  Item: TGitBoundItem;
  Path, Dir: String;
begin
  Dir := Tree;
  if Prefix <> '' then begin
    Dir := GitPath(Tree, Prefix);
    Prefix := Prefix + '/';
  end;
  Names := TStringList.Create;
  try
    GitChildren(Dir, Names);
    for I := 0 to Names.Count - 1 do begin
      Item.Rel := Prefix + Names[I];
      if Length(Item.Rel) > GitMaxRelative then GitUnsafe(Item.Rel, 'relative-length');
      if GetArrayLength(Items) >= GitEntryCount then GitUnsafe(Item.Rel, 'entry-count');
      Path := GitPath(Tree, Item.Rel);
      H := GitOpenExistingItem(Path, GitRead, GitShareRead, Info);
      try
        Item.SourceID := GitID(Info);
        Item.Attributes := Info.Attributes;
        Item.Modified := Info.Modified;
        Item.IsDir := GitDir(Info);
        Item.Links := Info.Links;
        Item.Size := 0;
        Item.SHA256 := '';
        GitCheckStreams(Path, Item.IsDir);
        if not Item.IsDir then begin
          GitCheckSize(Path, Info, Remaining);
          Item.Size := Info.SizeLow;
          Remaining := Remaining - Item.Size;
          Item.SHA256 := LowerCase(GetSHA256OfFile(Path));
        end;
        GitInsertItem(Item, Items);
        if Item.IsDir then GitReadChildren(Tree, Item.Rel, Items, Remaining);
      finally
        GitRelease(H);
      end;
    end;
  finally
    Names.Free;
  end;
end;

function GitReadTree(Tree, ExpectedRootID: String): TGitBoundItems;
var
  Remaining: Int64;
  Locks: TGitHandles;
begin
  try
    GitPinPath(Tree, ExpectedRootID, Locks);
    GitCheckLongPath(Tree);
    GitCheckStreams(Tree, True);
    Remaining := GitUnpackedBytes;
    Remaining := Remaining + GitPostBytes;
    SetArrayLength(Result, 0);
    GitReadChildren(Tree, '', Result, Remaining);
  finally
    GitUnpin(Locks);
  end;
end;

function GitTreeDigest(const Items: TGitBoundItems): String;
var
  I: Integer;
  Manifest: String;
  Remaining: Int64;
begin
  Manifest := 'GIT1|{#Target}|' + GitSourceSHA256 + '|' + GitSliceSHA256 + #10;
  Remaining := GitUnpackedBytes;
  for I := 0 to GetArrayLength(Items) - 1 do begin
    if Items[I].IsDir then Manifest := Manifest + 'D|' + Items[I].Rel + #10
    else begin
      Remaining := Remaining - Items[I].Size;
      Manifest := Manifest + 'F|' + Items[I].Rel + '|' + IntToStr(Items[I].Size) +
        '|' + Items[I].SHA256 + #10;
    end;
  end;
  if Remaining <> 0 then GitUnsafe('M0', 'unpacked-size');
  Result := LowerCase(GetSHA256OfUnicodeString(Manifest));
end;

function GitIndex(const Items: TGitBoundItems; Rel: String): Integer;
var
  First, Last, Mid, Order: Integer;
begin
  Result := -1;
  First := 0;
  Last := GetArrayLength(Items) - 1;
  while First <= Last do begin
    Mid := (First + Last) div 2;
    Order := GitOrder(Items[Mid].Rel, Rel, False);
    if Order = 0 then begin
      Result := Mid;
      Exit;
    end;
    if Order < 0 then First := Mid + 1 else Last := Mid - 1;
  end;
end;

#ifdef GitFixture
procedure GitRequireContent(const Items: TGitBoundItems; Rel: String; Data: AnsiString);
var
  I: Integer;
begin
  I := GitIndex(Items, Rel);
  if I < 0 then GitUnsafe(Rel, 'fixture-missing');
  if Items[I].IsDir or (Items[I].Size <> Length(Data)) then GitUnsafe(Rel, 'fixture-size');
  if Items[I].SHA256 <> LowerCase(GetSHA256OfString(Data)) then GitUnsafe(Rel, 'fixture-content');
end;

procedure GitCheckPostScripts(const Items: TGitBoundItems);
begin
  GitRequireContent(Items, GitSetupScript, 'fixture:' + GitSetupScript);
  GitRequireContent(Items, GitFixtureScript, 'fixture:' + GitFixtureScript);
  if GitIndex(Items, GitFixtureOutput) <> -1 then GitUnsafe(GitFixtureOutput, 'fixture-output');
end;

#else
const
  GitSystemAttribute = $04; // FILE_ATTRIBUTE_SYSTEM
  GitPostDir = 'etc/post-install';
  GitMounts = 'etc/mtab';
  GitBinPrefix = '{#GitRuntime}/bin/';
  GitCoreDir = '{#GitRuntime}/libexec/git-core';
  GitDllMarker = '{#GitRuntime}/libexec/git-core/dlls-copied';
  GitEmptySHA256 = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855';

function GitPostScript(Rel: String): Boolean;
begin
  Result := (Rel = GitSetupScript) or (Rel = GitPostDir) or
    (Pos(GitPostDir + '/', Rel) = 1);
end;

function GitWindowsSource(Rel: String): String;
begin
  Result := '';
  if (Rel = 'etc/hosts') or (Rel = 'etc/protocols') or
     (Rel = 'etc/services') or (Rel = 'etc/networks') then
    Result := ExpandConstant('{win}\System32\drivers\etc\') + Copy(Rel, 5, 8);
end;

procedure GitCheckPostScripts(const Items: TGitBoundItems);
var
  Paths, Hashes: TArrayOfString;
  I, N: Integer;
begin
  // PortableGit includes build-extra/portable/root's 13-copy-dlls.post in addition to SDK scripts.
  Paths := [GitSetupScript, 'etc/post-install/01-devices.post', 'etc/post-install/03-mtab.post',
    'etc/post-install/06-windows-files.post', 'etc/post-install/13-copy-dlls.post',
    'etc/post-install/99-post-install-cleanup.post'];
  Hashes := ['{#PortableScript0}', '{#PortableScript1}', '{#PortableScript2}',
    '{#PortableScript3}', '{#PortableScript4}', '{#PortableScript5}'];
  for I := 0 to GetArrayLength(Paths) - 1 do begin
    N := GitIndex(Items, Paths[I]);
    if N < 0 then GitUnsafe(Paths[I], 'script-missing');
    if Items[N].IsDir or (Items[N].SHA256 <> Hashes[I]) then GitUnsafe(Paths[I], 'script-digest');
  end;
  N := 0;
  for I := 0 to GetArrayLength(Items) - 1 do begin
    if GitPostScript(Items[I].Rel) then N := N + 1;
    if (Items[I].Rel = GitMounts) or (GitWindowsSource(Items[I].Rel) <> '') then GitUnsafe(Items[I].Rel, 'post-preexisting');
  end;
  if N <> GetArrayLength(Paths) + 1 then GitUnsafe(GitPostDir, 'script-count');
end;
#endif

procedure GitBindSource(var Stage: TGitStage);
var
  Candidate: TGitBoundItems;
begin
  Log('RefSetup: GitBindSource');
  Candidate := GitReadTree(Stage.Root, Stage.PrivateID);
  if GetArrayLength(Candidate) <> GitEntryCount then GitUnsafe(Stage.Root, 'source-count');
  if GitTreeDigest(Candidate) <> GitTreeSHA256 then GitUnsafe(Stage.Root, 'source-digest');
  Log('RefSetup: GitCheckPostScripts');
  GitCheckPostScripts(Candidate);
  Stage.Pending := Candidate;
  Stage.BaseBound := True;
end;

var
  GitExtractCancelled: Boolean;
#ifdef GitFixture
  GitExtractReported, GitSawZero: Boolean;
#endif

procedure GitFixtureBarrier(Point: String);
#ifdef GitBarrier
var
  Prefix: String;
  I, State: Integer;
  IsDir: Boolean;
#endif
begin
#ifdef GitBarrier
  if Point <> '{#GitBarrier}' then Exit;
  Prefix := '{#FixtureRoot}\git-' + Point;
  GitWriteFixture(Prefix + '.ready', Point);
  for I := 1 to 600 do begin
    State := ProbeLocalFile(Prefix + '.go');
    if State = LocalFileUnknown then GitUnsafe(Prefix, 'barrier-probe');
    if State = LocalFilePresent then begin
      GitIdentity(Prefix + '.go', IsDir);
      if IsDir then GitUnsafe(Prefix, 'barrier-type');
      Exit;
    end;
    Sleep(GitPollIntervalMs);
  end;
  RaiseException('GitFixture timeout: ' + Point);
#endif
end;

function OnExtract(const ArchiveName, FileName: String; const Progress, ProgressMax: Int64): Boolean;
begin
  Result := GitProgress('extract', Progress, ProgressMax);
#ifdef GitFixture
  if (ProgressMax > 0) and (Progress = 0) and not GitSawZero then begin
    GitSawZero := True;
    Sleep(GitFixtureStartPauseMs);
  end;

  if not GitExtractReported and (Progress > 0) and (Progress < ProgressMax) then begin
    GitExtractReported := True;
    try
      GitFixtureBarrier('extract');
    except
      Log(GetExceptionMessage);
      Result := False;
    end;
#if GitFailure == "extract-cancel"
    Result := False;
#endif
  end;
#endif
  if not Result then GitExtractCancelled := True;
end;

procedure GitCheckRecord(const Actual, Expected: TGitBoundItem; IsPublished: Boolean);
var
  ID: String;
begin
  ID := Expected.SourceID;
  if IsPublished then ID := Expected.FinalID;
  if Actual.Rel <> Expected.Rel then GitUnsafe(Expected.Rel, 'record-name');
  if Actual.SourceID <> ID then GitUnsafe(Expected.Rel, 'record-identity');
  if Actual.IsDir <> Expected.IsDir then GitUnsafe(Expected.Rel, 'record-type');
  if Actual.Links <> Expected.Links then GitUnsafe(Expected.Rel, 'record-links');
  if Actual.Size <> Expected.Size then GitUnsafe(Expected.Rel, 'record-size');
  if Actual.SHA256 <> Expected.SHA256 then GitUnsafe(Expected.Rel, 'record-digest');
  if Actual.IsDir and IsPublished then Exit; // created separately; its ID, not M0's stamp
  GitCheckStamp(Expected, Actual.Attributes, Actual.Modified);
end;

procedure GitCheckInventory(const Stage: TGitStage; Dir: String);
var
  IsPublished: Boolean;
  RootID: String;
  Items: TGitBoundItems;
  I: Integer;
begin
  IsPublished := Dir = Stage.FinalDir;
  if IsPublished then RootID := Stage.FinalID else RootID := Stage.PrivateID;
  Items := GitReadTree(Dir, RootID);
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    if I >= GetArrayLength(Items) then GitUnsafe(Stage.Pending[I].Rel, 'inventory-missing');
    GitCheckRecord(Items[I], Stage.Pending[I], IsPublished);
  end;
  if GetArrayLength(Items) > GetArrayLength(Stage.Pending) then
    GitUnsafe(Items[GetArrayLength(Stage.Pending)].Rel, 'inventory-extra');
end;

function GitPinParents(const Stage: TGitStage; Rel: String; IsPublished: Boolean;
  var Locks: TGitHandles): String;
var
  Parent, ID: String;
  I, Index: Integer;
begin
  if IsPublished then begin
    Parent := Stage.FinalDir;
    ID := Stage.FinalID;
  end else begin
    Parent := Stage.Root;
    ID := Stage.PrivateID;
  end;
  if ID = '' then GitUnsafe(Parent, 'root-unbound');
  GitPin(Parent, ID, Locks);
  for I := 1 to Length(Rel) do begin
    if Rel[I] <> '/' then Continue;
    Index := GitIndex(Stage.Pending, Copy(Rel, 1, I - 1));
    if Index < 0 then GitUnsafe(Rel, 'parent-missing');
    if IsPublished then ID := Stage.Pending[Index].FinalID else ID := Stage.Pending[Index].SourceID;
    if (ID = '') or not Stage.Pending[Index].IsDir then GitUnsafe(Rel, 'parent-unbound');
    GitPin(GitPath(Parent, Stage.Pending[Index].Rel), ID, Locks);
  end;
  Result := GitPath(Parent, Rel);
end;

type
  // FILE_RENAME_INFO, SetupArchitecture=x86. The name starts at byte 12.
  TGitRename = record
    Replace: DWORD;
    Root: NativeUInt;
    NameBytes: DWORD;
    Name: array[0..32766] of Word;
  end;

function GitSetRename(Handle: NativeInt; InfoClass: Integer; var Buffer: TGitRename; Bytes: DWORD): BOOL;
  external 'SetFileInformationByHandle@kernel32.dll stdcall setuponly';

var
  GitRenameBuffer: TGitRename;

procedure GitRename(H: NativeInt; Destination: String);
var
  I: Integer;
begin
  if Length(Destination) > 32766 then GitUnsafe(Destination, 'rename-length');
  GitRenameBuffer.Replace := 0;
  GitRenameBuffer.Root := 0;
  GitRenameBuffer.NameBytes := 2 * Length(Destination);
  for I := 1 to Length(Destination) do GitRenameBuffer.Name[I - 1] := Ord(Destination[I]);
  GitRenameBuffer.Name[Length(Destination)] := 0;
  if not GitSetRename(H, GitRenameClass, GitRenameBuffer, GitRenameHeaderBytes + GitRenameBuffer.NameBytes + 2) then
    GitWinError(Destination, DLLGetLastError, 'rename');
end;

procedure GitMatchFile(const Item: TGitBoundItem; Path: String; const Info: TGitFileInfo);
begin
  if GitDir(Info) or (GitID(Info) <> Item.SourceID) then GitUnsafe(Path, 'file-identity');
  GitCheckStamp(Item, Info.Attributes, Info.Modified);
  if Info.Links <> Item.Links then GitUnsafe(Path, 'file-links');
  GitCheckSize(Path, Info, Item.Size);
  if Info.SizeLow <> Item.Size then GitUnsafe(Path, 'file-size');
end;

// MS-FSA 2.1.5.15.12 sets ARCHIVE on rename. NORMAL means no other
// attributes (MS-FSCC 2.6). Predict the stamp; never adopt destination data.
function GitRenamedAttributes(Attributes: Cardinal): Cardinal;
begin
  if Attributes = GitNormalAttribute then Result := GitArchiveAttribute
  else Result := Attributes or GitArchiveAttribute;
end;

procedure GitChangeFile(var Item: TGitBoundItem; Path, Destination: String);
var
  Guard, Action: NativeInt;
  Info: TGitFileInfo;
begin
  Guard := GitOpenExistingItem(Path, GitRead, GitShareRead or GitShareDelete, Info);
  try
    GitMatchFile(Item, Path, Info);
    GitCheckStreams(Path, False);
    if GitHandleDigest(Guard, Path) <> Item.SHA256 then GitUnsafe(Path, 'file-digest');
    Action := GitOpenExistingItem(Path, GitDelete or GitReadAttributes, GitShareRead, Info);
    try
      GitMatchFile(Item, Path, Info);
      GitCheckLongPath(Path);
      if Destination = '' then GitDispose(Action, Path)
      else begin
        GitCheckLongPath(ExtractFileDir(Destination));
        GitRename(Action, Destination);
        Item.Moved := True;
        Item.FinalID := Item.SourceID;
        Item.Attributes := GitRenamedAttributes(Item.Attributes);
      end;
    finally
      GitRelease(Action);
    end;
  finally
    GitRelease(Guard);
  end;
end;

procedure GitActOnBoundItem(var Stage: TGitStage; Index: Integer; MoveToFinal: Boolean);
var
  Locks: TGitHandles;
  Path, Destination, Rel: String;
begin
  Rel := Stage.Pending[Index].Rel;
  try
    GitPinPath(ExtractFileDir(Stage.Root), Stage.ParentID, Locks);
    Path := GitPinParents(Stage, Rel, Stage.Pending[Index].Moved, Locks);
    Destination := '';
    if MoveToFinal then Destination := GitPinParents(Stage, Rel, True, Locks);
    GitChangeFile(Stage.Pending[Index], Path, Destination);
  finally
    GitUnpin(Locks);
  end;
end;

#ifdef GitFixture
function GitInitializeFixture(var Stage: TGitStage): String;
#if GitFailure != "post"
var
  Locks: TGitHandles;
#endif
begin
  Result := '';
#if GitFailure == "init"
  RaiseException('PortableGit: initialization failure fixture');
#endif
  // G1 never launches a process. Only the synchronous writer can mutate M0.
  Stage.Busy := True;
  try
    GitActOnBoundItem(Stage, GitIndex(Stage.Pending, GitSetupScript), False);
#if GitFailure != "post"
    try
      GitPinPath(ExtractFileDir(Stage.Root), Stage.ParentID, Locks);
      GitPin(Stage.Root, Stage.PrivateID, Locks);
      Result := GitWriteFixture(GitPath(Stage.Root, GitFixtureOutput), GitFixtureResult);
    finally
      GitUnpin(Locks);
    end;
#endif
  finally
    Stage.Busy := False;
  end;
end;

procedure GitCheckPostResults(Tree: String; const Items: TGitBoundItems);
begin
  if ProbeLocalFile(GitPath(Tree, GitSetupScript)) <> LocalFileMissing then GitUnsafe(GitSetupScript, 'script-retained');
  GitRequireContent(Items, GitFixtureOutput, GitFixtureResult);
end;

procedure GitAcceptPost(var Stage: TGitStage; OutputID: String);
var
  Candidate: TGitBoundItems;
  I, Previous: Integer;
begin
  Candidate := GitReadTree(Stage.Root, Stage.PrivateID);
  if GetArrayLength(Candidate) <> GitEntryCount then GitUnsafe(Stage.Root, 'post-count');
  GitCheckPostResults(Stage.Root, Candidate);
  for I := 0 to GetArrayLength(Candidate) - 1 do begin
    if Candidate[I].Rel = GitFixtureOutput then begin
      if Candidate[I].SourceID <> OutputID then GitUnsafe(GitFixtureOutput, 'output-identity');
      Continue;
    end;
    Previous := GitIndex(Stage.Pending, Candidate[I].Rel);
    if Previous < 0 then GitUnsafe(Candidate[I].Rel, 'unexpected-output');
    GitCheckRecord(Candidate[I], Stage.Pending[Previous], False);
  end;
  Stage.Pending := Candidate;
end;

procedure GitRunChecks(Tree: String; Initialize: Boolean; var Stage: TGitStage);
var
  OutputID: String;
begin
  if Initialize then begin
    GitFixtureBarrier('before-init');
    GitCheckInventory(Stage, Tree);
    OutputID := GitInitializeFixture(Stage);
    GitFixtureBarrier('after-init');
    GitAcceptPost(Stage, OutputID);
  end;
  GitCheckInventory(Stage, Tree);
  GitCheckPostResults(Tree, Stage.Pending);
end;

#else
// PortableGit 2.56.1.2 ships independent copies in both directories. Check
// both directions against the bound tree, not just the number of DLLs.
procedure GitCheckDllCopies(const Items: TGitBoundItems);
var
  I, Other, Pairs: Integer;
  Rel, Name, Peer, CorePrefix: String;
begin
  CorePrefix := GitCoreDir + '/';
  Pairs := 0;
  for I := 0 to GetArrayLength(Items) - 1 do begin
    Rel := Items[I].Rel;
    if LowerCase(ExtractFileExt(Rel)) <> '.dll' then Continue;
    if Pos(GitBinPrefix, Rel) = 1 then begin
      Name := Copy(Rel, Length(GitBinPrefix) + 1, Length(Rel));
      Peer := CorePrefix + Name;
    end else if Pos(CorePrefix, Rel) = 1 then begin
      Name := Copy(Rel, Length(CorePrefix) + 1, Length(Rel));
      Peer := GitBinPrefix + Name;
    end else Continue;
    if Pos('/', Name) <> 0 then Continue;
    Other := GitIndex(Items, Peer);
    if Other < 0 then begin
      Log('RefSetup: GitCheckDllCopies check=missing' + GitDiagnosticPath(Peer));
      RaiseException(GitText('PortableGit DLL missing: ', 'PortableGit DLL 缺失：') + Peer);
    end;
    if Items[I].IsDir or Items[Other].IsDir or (Items[I].Size <> Items[Other].Size) or
       (Items[I].SHA256 <> Items[Other].SHA256) then begin
      Log('RefSetup: GitCheckDllCopies check=mismatch' + GitDiagnosticPath(Rel));
      RaiseException(GitText('PortableGit DLL mismatch: ', 'PortableGit DLL 不匹配：') + Rel);
    end;
    if Pos(GitBinPrefix, Rel) = 1 then Pairs := Pairs + 1;
  end;
  if Pairs = 0 then RaiseException(GitText('PortableGit DLL missing: ', 'PortableGit DLL 缺失：') + GitBinPrefix);
end;

// build-extra 305dbeb6, portable/root/etc/post-install/13-copy-dlls.post:
// an existing marker skips hard-linking git.exe and the DLLs. Keep the
// marker in Git's inventory for publication and rollback, not ref's uninstall log.
function GitInitializeWithDllCopies(var Stage: TGitStage): DWORD;
var
  Locks: TGitHandles;
  Marker: TGitBoundItem;
  Info: TGitFileInfo;
  Path: String;
  H: NativeInt;
  Parent: Integer;
  ParentAttributes: DWORD;
begin
  Log('RefSetup: GitInitializeWithDllCopies');
  GitCheckDllCopies(Stage.Pending);
  if GitIndex(Stage.Pending, GitDllMarker) >= 0 then GitUnsafe(GitDllMarker, 'marker-preexisting');
  try
    GitPinPath(ExtractFileDir(Stage.Root), Stage.ParentID, Locks);
    Path := GitPinParents(Stage, GitDllMarker, False, Locks);
    GitCheckLongPath(ExtractFileDir(Path));
    Parent := GitIndex(Stage.Pending, GitCoreDir);
    GitReadInfo(Locks[GetArrayLength(Locks) - 1], GitCoreDir, Info);
    ParentAttributes := Info.Attributes;

    H := GitNewFile(Path);
    try
      GitReadInfo(H, Path, Info);
      Marker.Rel := GitDllMarker;
      Marker.SourceID := GitID(Info);
      Marker.Links := Info.Links;
      Marker.Attributes := Info.Attributes;
      Marker.Modified := Info.Modified;
      Marker.Size := 0;
      Marker.SHA256 := GitEmptySHA256;
      GitInsertItem(Marker, Stage.Pending);
    finally
      GitRelease(H);
    end;

    // Only the pinned git-core directory's timestamp can change on creation.
    GitReadInfo(Locks[GetArrayLength(Locks) - 1], GitCoreDir, Info);
    if Info.Attributes <> ParentAttributes then GitUnsafe(GitCoreDir, 'marker-parent-attributes');
    Stage.Pending[Parent].Modified := Info.Modified;
    H := GitOpenExistingItem(Path, GitRead, GitShareRead, Info);
    try
      GitMatchFile(Marker, Path, Info);
      GitCheckLongPath(Path);
      GitCheckStreams(Path, False);
      Result := GitInitializeReal(Stage.Root, Stage.Busy);
    finally
      GitRelease(H);
    end;
  finally
    GitUnpin(Locks);
  end;
end;

procedure GitCheckWindowsCopy(const Item: TGitBoundItem);
var
  SystemFile: String;
  Info: TGitFileInfo;
  H: NativeInt;
begin
  SystemFile := GitWindowsSource(Item.Rel);
  if (SystemFile = '') or Item.IsDir then GitUnsafe(Item.Rel, 'windows-copy-type');
  H := GitOpenExistingItem(SystemFile, GitRead, GitShareRead, Info);
  try
    if GitDir(Info) or (Info.SizeHigh <> 0) or (Info.SizeLow <> Item.Size) then GitUnsafe(Item.Rel, 'windows-copy-size');
    if GitHandleDigest(H, Item.Rel) <> Item.SHA256 then GitUnsafe(Item.Rel, 'windows-copy-digest');
  finally
    GitRelease(H);
  end;
end;

procedure GitCheckPostResults(Tree: String; const Items: TGitBoundItems);
var
  Paths: TArrayOfString;
  I, N: Integer;
begin
  if ProbeLocalFile(GitPath(Tree, GitSetupScript)) <> LocalFileMissing then GitUnsafe(GitSetupScript, 'script-retained');
  if GitIndex(Items, GitPostDir) >= 0 then GitUnsafe(GitPostDir, 'post-dir-retained');
  if ProbeLocalDirectory(GitPath(Tree, GitPostDir)) <> LocalFileMissing then GitUnsafe(GitPostDir, 'post-dir-probe');
  // MSYS winsymlinks:sys, regular file: !<symlink> + UTF-16LE BOM + /proc/mounts + NUL.
  N := GitIndex(Items, GitMounts);
  if N < 0 then GitUnsafe(GitMounts, 'mtab-missing');
  if (Items[N].Attributes and GitSystemAttribute) = 0 then GitUnsafe(GitMounts, 'mtab-system');
  if Items[N].IsDir or (Items[N].Size <> 38) or
    (Items[N].SHA256 <> 'a4ae02c5b911f6d8d47a2ba1336807ec055217b5c01b12c497fadea11f140d16') then GitUnsafe(GitMounts, 'mtab-content');
  Paths := ['etc/hosts', 'etc/protocols', 'etc/services', 'etc/networks'];
  for I := 0 to GetArrayLength(Paths) - 1 do begin
    N := GitIndex(Items, Paths[I]);
    if N < 0 then GitUnsafe(Paths[I], 'windows-copy-missing');
    GitCheckWindowsCopy(Items[N]);
  end;
end;

procedure GitAcceptPost(var Stage: TGitStage);
var
  Candidate: TGitBoundItems;
  I, Previous: Integer;
  Rel: String;
begin
  Log('RefSetup: GitAcceptPost');
  Candidate := GitReadTree(Stage.Root, Stage.PrivateID);
  Log('RefSetup: GitCheckPostResults');
  GitCheckPostResults(Stage.Root, Candidate);
  Log('RefSetup: GitCheckPostDelta');
  // Only the batch file and cleanup.post's directory disappear.
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    Rel := Stage.Pending[I].Rel;
    if (GitIndex(Candidate, Rel) < 0) <> GitPostScript(Rel) then GitUnsafe(Rel, 'post-removal');
  end;
  for I := 0 to GetArrayLength(Candidate) - 1 do begin
    Rel := Candidate[I].Rel;
    if (Rel = GitMounts) or (GitWindowsSource(Rel) <> '') then Continue;
    Previous := GitIndex(Stage.Pending, Rel);
    if Previous < 0 then GitUnsafe(Rel, 'unexpected-output');
    // Adding network files changes the parent timestamp but never its identity.
    if Rel = 'etc' then begin
      if not Candidate[I].IsDir or (Candidate[I].SourceID <> Stage.Pending[Previous].SourceID) then
        GitUnsafe(Rel, 'post-parent-identity');
    end else GitCheckRecord(Candidate[I], Stage.Pending[Previous], False);
  end;
  Stage.Pending := Candidate;
end;

procedure GitRunChecks(Tree: String; Initialize: Boolean; var Stage: TGitStage);
var
  Code: DWORD;
begin
  Log('RefSetup: GitCheckInventory');
  GitCheckInventory(Stage, Tree);
  if Initialize then begin
    Code := GitInitializeWithDllCopies(Stage);
    // Bind M1 before deciding the exit status: rollback must also use M1.
    GitAcceptPost(Stage);
    // build-extra/post-install.bat ends in DEL post-install.bat. cmd can
    // return 1 on its next read. Only the complete, verified delta permits it.
    if Code = 1 then Log('RefSetup: GitSelfDeleteVerified code=1')
    else GitCheckExit('git-bash.exe', True, Code);
  end;
  GitRealChecks(Tree);
  Log('RefSetup: GitCheckInventory');
  GitCheckInventory(Stage, Tree);
  Log('RefSetup: GitCheckPostResults');
  GitCheckPostResults(Tree, Stage.Pending);
end;
#endif

function VerifyPortable(Tree: String; Initialize: Boolean; var Stage: TGitStage): Boolean;
var
  Required: TArrayOfString;
  I: Integer;
begin
  Required := [GitWrapper, GitShell, 'usr\bin\bash.exe', 'git-bash.exe',
    '{#GitRuntime}\bin\git.exe', 'LICENSE.txt'];
  for I := 0 to GetArrayLength(Required) - 1 do
    if ProbeLocalFile(Tree + '\' + Required[I]) <> LocalFilePresent then GitUnsafe(Required[I], 'required-program');
  GitRunChecks(Tree, Initialize, Stage);
  Result := True;
end;

procedure GitExtractAndInitialize(Archive, ParentID: String; var Stage: TGitStage);
var
  Parent: String;
  Locks: TGitHandles;
begin
  Log('RefSetup: GitExtractAndInitialize');
  if not GitProgress('extract', 0, 0) then GitReportCancellation;
  Parent := ExtractFileDir(Stage.FinalDir);
  try
    // The install preflight checked the private NTFS parent. Never put this
    // tree under {tmp}: Inno recursively cleans {tmp} even after cancellation.
    GitPinPath(Parent, ParentID, Locks);
    GitCheckLongPath(Parent);
    Stage.Root := GitNewDirectory(Parent);
    Stage.PrivateID := GitPin(Stage.Root, '', Locks);
    if GitEmptyTarget(Stage.Root) <> Stage.PrivateID then GitUnsafe(Stage.Root, 'stage-identity');
    GitExtractCancelled := False;
#ifdef GitFixture
    GitExtractReported := False;
    GitSawZero := False;
#endif
    try
      ExtractArchive(Archive, Stage.Root, '', True, @OnExtract);
    except
      RaiseException(GitText('PortableGit extraction failed: ', 'PortableGit 解压失败：') +
        GetExceptionMessage);
    end;
    if GitExtractCancelled then GitReportCancellation;
#ifdef GitFixture
    if not GitExtractReported then
      RaiseException('GitFixture: missing intermediate extraction progress');
#endif
    if not GitProgress('init', 0, 0) then GitReportCancellation;
    GitFixtureBarrier('before-bind');
    GitBindSource(Stage);
    if not VerifyPortable(Stage.Root, True, Stage) then GitUnsafe(Stage.Root, 'stage-verify');
    if not GitProgress('init', 0, 0) then GitReportCancellation;
    Stage.Ready := True;
  finally
    GitUnpin(Locks);
  end;
end;

procedure GitUseSlice(Source: TFileStream; Directory, DirID: String; var Stage: TGitStage);
var
  Count: Int64;
  ID, Path: String;
  Locked: TFileStream;
  Locks: TGitHandles;
begin
  Log('RefSetup: GitUseSlice');
  Count := GitSliceLength(Source);
#ifdef RealPortable
  if Count <> {#PortableSliceBytes} then GitUnsafe(Directory, 'slice-size');
#endif
  Path := Directory + '\payload.7z';
  try
    GitPin(Directory, DirID, Locks);
    ID := GitWriteSlice(Source, Path, Count);
    try
      Locked := TFileStream.Create(Path, GitReadDenyWrite);
      try
        GitVerifyLocked(Locked, Path, ID, GitSliceSHA256, Count);
        GitExtractAndInitialize(Path, Stage.ParentID, Stage);
      finally
        Locked.Free;
      end;
    finally
      GitRemoveOwned(Path, ID, False, GitSliceSHA256);
    end;
  finally
    GitUnpin(Locks);
  end;
end;

procedure GitStageArchive(Archive, Temp: String; var Stage: TGitStage);
var
  Locked: TFileStream;
  Directory, DirID, ID: String;
  IsDir: Boolean;
  Locks: TGitHandles;
begin
#ifdef GitFixture
  if (GitEntryCount <> GitFixtureEntries) or (GitUnpackedBytes > 2 * MiB) then GitUnsafe(Archive, 'fixture-bounds');
#endif
  try
    // The test runner owns this input. Never delete or modify it.
    GitPinPath(ExtractFileDir(Archive), '', Locks);
    ID := GitIdentity(Archive, IsDir);
    if IsDir then GitUnsafe(Archive, 'archive-type');
    Locked := TFileStream.Create(Archive, GitReadDenyWrite);
    try
      GitVerifyLocked(Locked, Archive, ID, GitSourceSHA256, GitBytes);
#ifdef RealPortable
      GitCheckSigner;
#endif
      Directory := GitNewDirectory(Temp);
      DirID := GitDirectoryID(Directory);
      try
        GitUseSlice(Locked, Directory, DirID, Stage);
      finally
        GitRemoveOwned(Directory, DirID, True, '');
      end;
    finally
      Locked.Free;
    end;
  finally
    GitUnpin(Locks);
  end;
end;

procedure GitPrepareDestination(var Stage: TGitStage);
var
  Locks: TGitHandles;
begin
  try
    GitPinPath(ExtractFileDir(Stage.Root), Stage.ParentID, Locks);
    GitPin(Stage.Root, Stage.PrivateID, Locks);
    GitCheckInventory(Stage, Stage.Root);
    if GitEmptyTarget(Stage.FinalDir) <> Stage.OriginalID then GitUnsafe(Stage.FinalDir, 'original-identity');
    if Stage.OriginalID <> '' then Stage.FinalID := Stage.OriginalID
    else begin
      if not CreateDir(Stage.FinalDir) then GitUnsafe(Stage.FinalDir, 'create-target');
      Stage.CreatedFinal := True;
      Stage.FinalID := GitPin(Stage.FinalDir, '', Locks);
      if GitEmptyTarget(Stage.FinalDir) <> Stage.FinalID then GitUnsafe(Stage.FinalDir, 'target-identity');
    end;
  finally
    GitUnpin(Locks);
  end;
end;

procedure GitCreateFinalDirectory(var Stage: TGitStage; Index: Integer);
var
  Destination, Rel: String;
  Locks: TGitHandles;
begin
  Rel := Stage.Pending[Index].Rel;
  try
    GitPinPath(ExtractFileDir(Stage.Root), Stage.ParentID, Locks);
    Destination := GitPinParents(Stage, Rel, True, Locks);
    GitCheckLongPath(ExtractFileDir(Destination));
    if not CreateDir(Destination) then GitUnsafe(Destination, 'create-directory');
    Stage.Pending[Index].CreatedFinal := True;
    Stage.Pending[Index].FinalID := GitPin(Destination, '', Locks);
    if GitEmptyTarget(Destination) <> Stage.Pending[Index].FinalID then GitUnsafe(Destination, 'created-identity');
  finally
    GitUnpin(Locks);
  end;
end;

procedure GitCheckRemainder(const Stage: TGitStage);
var
  Items: TGitBoundItems;
  I, N: Integer;
begin
  Items := GitReadTree(Stage.Root, Stage.PrivateID);
  N := 0;
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    if not Stage.Pending[I].IsDir then Continue;
    if N >= GetArrayLength(Items) then GitUnsafe(Stage.Pending[I].Rel, 'remainder-missing');
    if not Items[N].IsDir or (Items[N].Rel <> Stage.Pending[I].Rel) then GitUnsafe(Items[N].Rel, 'remainder-directory');
    if Items[N].SourceID <> Stage.Pending[I].SourceID then GitUnsafe(Items[N].Rel, 'remainder-identity');
    N := N + 1;
  end;
  if N <> GetArrayLength(Items) then GitUnsafe(Items[N].Rel, 'remainder-extra');
end;

procedure GitMoveItems(var Stage: TGitStage);
var
  I: Integer;
  First: Boolean;
begin
  GitFixtureBarrier('before-move');
  GitPrepareDestination(Stage);
  // The ordinal path order puts every directory before its descendants.
  First := True;
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    if Stage.Pending[I].IsDir then begin
      GitCreateFinalDirectory(Stage, I);
      Continue;
    end;
    GitActOnBoundItem(Stage, I, True);
    if First then begin
      First := False;
      GitFixtureBarrier('after-move');
#if GitFailure == "publish"
      RaiseException('PortableGit: partial publish fixture');
#endif
    end;
  end;
  Log('RefSetup: GitCheckRemainder');
  GitCheckRemainder(Stage);
  Log('RefSetup: GitPublishedInventory');
  GitCheckInventory(Stage, Stage.FinalDir);
end;

function GitUndoDirectory(const Stage: TGitStage; Index: Integer; IsPublished: Boolean): Boolean;
var
  Locks: TGitHandles;
  ID, Path: String;
begin
  Result := False;
  try
    try
      GitPinPath(ExtractFileDir(Stage.Root), Stage.ParentID, Locks);
      if Index < 0 then begin
        if IsPublished then begin
          Path := Stage.FinalDir;
          ID := Stage.FinalID;
        end else begin
          Path := Stage.Root;
          ID := Stage.PrivateID;
        end;
      end else begin
        Path := GitPinParents(Stage, Stage.Pending[Index].Rel, IsPublished, Locks);
        if IsPublished then ID := Stage.Pending[Index].FinalID else ID := Stage.Pending[Index].SourceID;
      end;
      if ID = '' then GitUnsafe(Path, 'remove-unbound');
      GitRemoveOwned(Path, ID, True, '');
      Result := True;
    finally
      GitUnpin(Locks);
    end;
  except
    Result := False;
    Log('PortableGit directory rollback: ' + GetExceptionMessage);
  end;
end;

function GitScriptRemoved(Tree: String; const Item: TGitBoundItem): Boolean;
begin
  Result := False;
#ifdef RealPortable
  if not GitPostScript(Item.Rel) then Exit;
  if Item.IsDir then begin
    Result := ProbeLocalDirectory(GitPath(Tree, Item.Rel)) = LocalFileMissing;
    Exit;
  end;
#else
  if Item.Rel <> GitSetupScript then Exit;
#endif
  Result := ProbeLocalFile(GitPath(Tree, Item.Rel)) = LocalFileMissing;
end;

function GitUndoItems(var Stage: TGitStage): Boolean;
var
  I: Integer;
begin
  Result := True;
  GitFixtureBarrier('undo');
  for I := GetArrayLength(Stage.Pending) - 1 downto 0 do begin
    if GitScriptRemoved(Stage.Root, Stage.Pending[I]) then Continue;
    if Stage.Pending[I].IsDir then begin
      if Stage.Pending[I].CreatedFinal then
        if not GitUndoDirectory(Stage, I, True) then Result := False;
      if Stage.Pending[I].SourceID <> '' then
        if not GitUndoDirectory(Stage, I, False) then Result := False;
      Continue;
    end;
    try
      GitActOnBoundItem(Stage, I, False);
    except
      Result := False;
      Log('PortableGit file rollback: ' + GetExceptionMessage);
    end;
  end;
end;
#endif

procedure RollbackPortable(var Stage: TGitStage);
var
  Complete: Boolean;
begin
  if Stage.Committed or (Stage.Root = '') then Exit;
  Complete := False;
#ifdef PortableArchive
  if not Stage.Busy then begin
    try
      Complete := True;
      if Stage.BaseBound then Complete := GitUndoItems(Stage);
      if Stage.CreatedFinal then
        if not GitUndoDirectory(Stage, -1, True) then Complete := False;
      // Without M0, even recognizable archive files have no deletion authority.
      if not GitUndoDirectory(Stage, -1, False) then Complete := False;
    except
      Complete := False;
      Log('PortableGit rollback: ' + GetExceptionMessage);
    end;
  end;
#endif
  if not Complete then begin
    Stage.Notice := GitText('PortableGit: check files left in: ',
      'PortableGit：请核查保留的文件：') + Stage.Root;
    if Stage.CreatedFinal or (Stage.FinalID <> '') then
      Stage.Notice := Stage.Notice + #13#10 + Stage.FinalDir;
    Log(Stage.Notice);
  end;
  Stage.Ready := False;
  Stage.BaseBound := False;
  SetArrayLength(Stage.Pending, 0);
  Stage.Root := '';
end;

function StagePortable(const Plan: TInstallPlan; var Stage: TGitStage): String;
var
  I: Integer;
  Temp, Archive: String;
  Locks: TGitHandles;
begin
  Result := '';
  if not Plan.WantPortable or Plan.Git.Usable then Exit;
  if Plan.Git.Source = 'unknown' then begin
    Result := CustomMessage('GitUnavailable');
    Exit;
  end;
  try
    for I := 1 to Length(Plan.RootDir) do
      if Pos(Plan.RootDir[I], '&|<>^%!();"') <> 0 then GitUnsafe(Plan.RootDir, 'root-character');
    Stage.FinalDir := AddBackslash(Plan.RootDir) + 'git';
    Temp := ExpandConstant('{tmp}');
    try
      GitPinPath(Temp, '', Locks);
      Stage.ParentID := GitDirectoryID(Plan.RootDir);
#ifdef PortableArchive
      Stage.OriginalID := GitEmptyTarget(Stage.FinalDir);
#endif
      Log('RefSetup: GitDownload');
      Archive := GitDownload;
      if not GitProgress('check', 0, 0) then GitReportCancellation;
#ifdef PortableArchive
      Log('RefSetup: GitStageArchive');
      GitStageArchive(Archive, Temp, Stage);
#else
      GitUnsafe(Archive, 'archive-unavailable');
#endif
    finally
      GitUnpin(Locks);
    end;
  except
    Result := GetExceptionMessage;
    RollbackPortable(Stage);
  end;
end;

function GitBoundProgramId(const Stage: TGitStage; Relative: String): String;
var
  I: Integer;
begin
  if not Stage.Ready then GitUnsafe(Relative, 'program-stage');
  StringChangeEx(Relative, '\', '/', True);
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    if Stage.Pending[I].Rel <> Relative then Continue;
    if Stage.Pending[I].IsDir then GitUnsafe(Relative, 'program-type');
    Result := Stage.Pending[I].SourceID;
    Exit;
  end;
  GitUnsafe(Relative, 'program-missing');
end;

function PublishPortable(var Stage: TGitStage): Boolean;
#ifdef RealPortable
var
  I: Integer;
#endif
begin
  Result := False;
#ifdef PortableArchive
  if not Stage.Ready or Stage.Busy or Stage.Committed then Exit;
  try
    if not GitProgress('publish', 0, 0) then GitReportCancellation;
    Log('RefSetup: GitMoveItems');
    GitMoveItems(Stage);
    Log('RefSetup: VerifyPortable');
    if not VerifyPortable(Stage.FinalDir, False, Stage) then GitUnsafe(Stage.FinalDir, 'published-verify');
    Log('RefSetup: GitCheckRemainder');
    GitCheckRemainder(Stage);
#ifdef GitFixture
    // No synthetic Git may commit or reach PATH registration.
    RaiseException('GitFixture: verified publication; rolling back before commit');
#else
    Log('RefSetup: GitRemoveStaging');
    for I := GetArrayLength(Stage.Pending) - 1 downto 0 do begin
      if not Stage.Pending[I].IsDir then Continue;
      if not GitUndoDirectory(Stage, I, False) then GitUnsafe(Stage.Pending[I].Rel, 'stage-remove-directory');
      Stage.Pending[I].SourceID := '';
    end;
    if not GitUndoDirectory(Stage, -1, False) then GitUnsafe(Stage.Root, 'stage-remove-root');
    Stage.Root := '';
    Stage.Committed := True;
    Result := True;
#endif
  except
    Log('PortableGit publish: ' + GetExceptionMessage);
  end;
#endif
end;
