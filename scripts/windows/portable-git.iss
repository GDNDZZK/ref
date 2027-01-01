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

procedure GitPathCommands(const Dirs: TArrayOfString; var Probe: TGitProbe);
var
  I, J: Integer;
  Names: TArrayOfString;
  Dir, Candidate: String;
begin
  Names := ['git.com', 'git.exe', 'git.bat', 'git.cmd', 'git.ps1'];
  for I := 0 to GetArrayLength(Dirs) - 1 do begin
    Dir := NormalizeEntry(Dirs[I], False);
    if (Dir = '') or not PathIsFixedDrive(Dir) or not PathDirPresent(Dir) then Continue;
    for J := 0 to GetArrayLength(Names) - 1 do begin
      Candidate := AddBackslash(Dir) + Names[J];
      if not PathFilePresent(Candidate) then Continue;
      if Probe.Conflict = '' then Probe.Conflict := Candidate;
      if Names[J] = 'git.exe' then begin
        Probe.FirstGit := Candidate;
        Exit;
      end;
    end;
  end;
end;

function GitPairResolved(Root, Source: String; var Probe: TGitProbe): Boolean;
var
  Shell: String;
begin
  Result := False;
  if (Root = '') or not PathIsFixedDrive(Root) then Exit;
  Shell := AddBackslash(Root) + GitShell;
  if not PathFilePresent(Shell) then Exit;
  if (Source <> 'path') and not PathFilePresent(AddBackslash(Root) + GitWrapper) then Exit;
  Probe.Bash := Shell;
  Probe.Source := Source;
  Probe.Root := Root;
  Probe.Usable := True;
  Probe.Conflict := '';
  Result := True;
end;

procedure GitFallback(const Dirs: TArrayOfString; var Probe: TGitProbe);
var
  Names: TArrayOfString;
  Dir, Candidate, Lower: String;
  I, J: Integer;
begin
  Names := ['bash.exe', 'sh.exe'];
  for I := 0 to GetArrayLength(Names) - 1 do begin
    for J := 0 to GetArrayLength(Dirs) - 1 do begin
      Dir := NormalizeEntry(Dirs[J], False);
      if (Dir = '') or not PathIsFixedDrive(Dir) or not PathDirPresent(Dir) then Continue;
      Candidate := AddBackslash(Dir) + Names[I];
      Lower := LowerCase(Candidate);
      if (Pos('\windows\system32\', Lower) <> 0) or (Pos('\windowsapps\', Lower) <> 0) then
        Continue;
      if not PathFilePresent(Candidate) then Continue;
      Probe.Source := 'fallback';
      Probe.Bash := Candidate;
      // A shell alone is not Git Bash. A Git bin on PATH can still supply a pair.
      if (Names[I] = 'bash.exe') and SameText(ExtractFileName(Dir), 'bin') then
        if GitPairResolved(ExtractFileDir(Dir), 'fallback', Probe) then Exit;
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

procedure GitUnsafe(Path, CheckName: String);
begin
  Log('RefSetup: GitUnsafe check=' + CheckName + GitDiagnosticPath(Path));
  RaiseException(GitText('Unsafe or changed PortableGit path: ',
    'PortableGit 路径不安全或已变更：') + Path);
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
  TGitDisposition = record
    DeleteFile: Byte;
  end;

const
  GitCreateNew = 1;
  GitRead = $80000000;
  GitWrite = $40000000;
  GitDelete = $10000;
  GitDispositionClass = 4;
  GitOpenReparsePoint = $00200000;

function GitOpen(Name: String; Access, Share: DWORD; Security: NativeUInt;
  Disposition, Flags: DWORD; Template: NativeUInt): NativeInt;
  external 'CreateFileW@kernel32.dll stdcall setuponly';
function GitClose(Handle: NativeInt): BOOL;
  external 'CloseHandle@kernel32.dll stdcall setuponly';
function GitSetDisposition(Handle: NativeInt; InfoClass: Integer;
  var Buffer: TGitDisposition; Bytes: DWORD): BOOL;
  external 'SetFileInformationByHandle@kernel32.dll stdcall setuponly';

procedure GitRelease(H: NativeInt);
begin
  if not GitClose(H) then GitWinError('CloseHandle', DLLGetLastError, 'close');
end;

procedure GitDispose(H: NativeInt; Path: String);
var
  Buffer: TGitDisposition;
begin
  Buffer.DeleteFile := 1;
  if not GitSetDisposition(H, GitDispositionClass, Buffer, 1) then
    GitWinError(Path, DLLGetLastError, 'disposition');
end;

function GitNewFile(Path: String): NativeInt;
begin
  Result := GitOpen(Path, GitRead or GitWrite or GitDelete, 0, 0, GitCreateNew, GitOpenReparsePoint, 0);
  if Result = -1 then GitWinError(Path, DLLGetLastError, 'create-file');
end;

#ifdef PortableArchive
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

function GitNewDirectory(Parent: String): String;
begin
  Result := AddBackslash(Parent) + '.git-' +
    Copy(GetSHA256OfUnicodeString(ExpandConstant('{tmp}') + IntToStr(Random(MaxInt))), 1, 16);
  if not CreateDir(Result) then GitUnsafe(Result, 'create-stage');
end;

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

procedure GitWriteSlice(Source: TFileStream; Path: String; Count: Int64);
var
  H: NativeInt;
  Dest: THandleStream;
begin
  H := GitNewFile(Path);
  try
    try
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

procedure GitVerifyLocked(Locked: TFileStream; Path, Digest: String; Count: Int64);
begin
  if Locked.Seek(0, soFromEnd) <> Count then GitUnsafe(Path, 'locked-size');
  if GetSHA256OfFile(Path) <> Digest then
    RaiseException(GitText('PortableGit SHA-256 mismatch. Nothing was extracted.',
      'PortableGit SHA-256 校验失败，未解压。'));
end;
#endif

#ifndef RealPortable
procedure GitWriteFixture(Path: String; Data: AnsiString);
var
  H: NativeInt;
  Dest: THandleStream;
begin
  H := GitNewFile(Path);
  try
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
  Locked: TFileStream;
#endif
begin
  Result := ExpandConstant('{tmp}\{#GitAsset}');
  if not OnDownload(GitDownloadUrl, '{#GitAsset}', 0, 0) then GitReportCancellation;
#ifdef GitFixture
  Result := '{#FixtureRoot}\git-fixture.bin';
#elif defined(RefSetupTest) && (GitFailure == "hash")
  GitWriteFixture(Result, 'invalid fixture');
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
    DeleteFile(Result);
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
  GitEqual = 2;           // CSTR_EQUAL
#ifdef GitFixture
  GitFixtureOutput = 'init.ok';
  // Let Inno 7.1.1's 50 ms progress interval elapse before the next file.
  GitFixtureStartPauseMs = 100;
#endif

function GitFindFirst(Pattern: String; var Data: TGitFindData): NativeInt;
  external 'FindFirstFileW@kernel32.dll stdcall setuponly';
function GitFindNext(H: NativeInt; var Data: TGitFindData): BOOL;
  external 'FindNextFileW@kernel32.dll stdcall setuponly';
function GitFindClose(H: NativeInt): BOOL;
  external 'FindClose@kernel32.dll stdcall setuponly';
function GitCompareOrdinal(A: String; ALen: Integer; B: String; BLen: Integer; Fold: BOOL): Integer;
  external 'CompareStringOrdinal@kernel32.dll stdcall setuponly';
function GitMoveFile(Existing, NewName: String): BOOL;
  external 'MoveFileW@kernel32.dll stdcall setuponly';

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

// Verify Path is either absent or an empty non-reparse directory. Never overwrite user trees.
function GitIsEmptyTarget(Path: String; var Existed: Boolean): Boolean;
var
  Attrs, Code: DWORD;
  Found: TGitFindData;
  H: NativeInt;
  Name: String;
begin
  Result := False;
  Existed := False;
  Attrs := GitAttributes(Path);
  if Attrs = GitInvalidAttributes then begin
    Result := DLLGetLastError = GitMissingFile;
    Exit;
  end;
  Existed := True;
  if ((Attrs and FILE_ATTRIBUTE_DIRECTORY) = 0) or
     ((Attrs and FILE_ATTRIBUTE_REPARSE_POINT) <> 0) then Exit;
  H := GitFindFirst(Path + '\*', Found);
  if H = -1 then Exit;
  try
    repeat
      Name := GitLongName(Found);
      if (Name <> '.') and (Name <> '..') then Exit;
    until not GitFindNext(H, Found);
    Code := DLLGetLastError;
    Result := Code = GitEnumerationEnd;
  finally
    GitFindClose(H);
  end;
end;

// Safely remove a directory tree without traversing junctions or failing on attribute bits.
function GitDeleteTree(Dir: String): Boolean;
var
  Attrs, Code: DWORD;
  Found: TGitFindData;
  H: NativeInt;
  Name, Child: String;
begin
  Result := False;
  Attrs := GitAttributes(Dir);
  if Attrs = GitInvalidAttributes then begin
    Code := DLLGetLastError;
    Result := (Code = GitMissingFile) or (Code = PathParentNotFound);
    Exit;
  end;
  if ((Attrs and FILE_ATTRIBUTE_DIRECTORY) = 0) or
     ((Attrs and FILE_ATTRIBUTE_REPARSE_POINT) <> 0) then Exit;
  Result := True;
  H := GitFindFirst(Dir + '\*', Found);
  if H = -1 then begin
    Result := False;
    Exit;
  end;
  try
    repeat
      Name := GitLongName(Found);
      if (Name = '.') or (Name = '..') then Continue;
      Child := Dir + '\' + Name;
      if (Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then begin
        Log('PortableGit rollback: skipping reparse point' + GitDiagnosticPath(Child));
        Result := False;
        Continue;
      end;
      if (Found.Attributes and FILE_ATTRIBUTE_DIRECTORY) <> 0 then begin
        if not GitDeleteTree(Child) then Result := False;
      end else begin
        if not DeleteFile(Child) then begin
          Log('PortableGit file rollback: ' + Child);
          Result := False;
        end;
      end;
    until not GitFindNext(H, Found);
    Code := DLLGetLastError;
    if Code <> GitEnumerationEnd then Result := False;
  finally
    if not GitFindClose(H) then Result := False;
  end;
  if Result then
    if not RemoveDir(Dir) then begin
      Log('PortableGit directory rollback: ' + Dir);
      Result := False;
    end;
end;

function GitFindPattern(const Dir: String): String;
begin
  Result := Dir + '\*';
  if (Length(Result) >= 248) and (Copy(Result, 1, 4) <> '\\?\') then
    Result := '\\?\' + Result;
end;

// Record relative file and directory paths iteratively (BFS: parents before children).
procedure GitRecordStage(var Stage: TGitStage);
var
  FileList, DirList: TStringList;
  QueueIndex, I: Integer;
  Rel, Dir, Name, ChildRel: String;
  Found: TGitFindData;
  H: NativeInt;
  Code: DWORD;
begin
  Log('RefSetup: GitRecordStage');
  SetArrayLength(Stage.Files, 0);
  SetArrayLength(Stage.Dirs, 0);
  FileList := TStringList.Create;
  try
    DirList := TStringList.Create;
    try
      QueueIndex := -1;
      while QueueIndex < DirList.Count do begin
        if QueueIndex < 0 then Rel := '' else Rel := DirList.Strings[QueueIndex];
        QueueIndex := QueueIndex + 1;
        if Rel = '' then Dir := Stage.Root else Dir := Stage.Root + '\' + Rel;
        H := GitFindFirst(GitFindPattern(Dir), Found);
        if H = -1 then GitWinError(Dir, DLLGetLastError, 'find-first');
        try
          repeat
            Name := GitLongName(Found);
            if (Name = '.') or (Name = '..') then Continue;
            if Rel = '' then ChildRel := Name else ChildRel := Rel + '\' + Name;
            if (Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then Continue;
            if (Found.Attributes and FILE_ATTRIBUTE_DIRECTORY) <> 0 then
              DirList.Add(ChildRel)
            else
              FileList.Add(ChildRel);
          until not GitFindNext(H, Found);
          Code := DLLGetLastError;
          if Code <> GitEnumerationEnd then GitWinError(Dir, Code, 'find-next');
        finally
          if not GitFindClose(H) then GitWinError(Dir, DLLGetLastError, 'find-close');
        end;
      end;
      SetArrayLength(Stage.Files, FileList.Count);
      for I := 0 to FileList.Count - 1 do
        Stage.Files[I] := FileList.Strings[I];
      SetArrayLength(Stage.Dirs, DirList.Count);
      for I := 0 to DirList.Count - 1 do
        Stage.Dirs[I] := DirList.Strings[I];
    finally
      DirList.Free;
    end;
  finally
    FileList.Free;
  end;
end;

function GitTopName(const Rel: String): String;
var
  P: Integer;
begin
  P := Pos('\', Rel);
  if P > 0 then Result := Copy(Rel, 1, P - 1) else Result := Rel;
end;

function GitInList(const List: TArrayOfString; const Item: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 0 to GetArrayLength(List) - 1 do begin
    if List[I] = Item then begin
      Result := True;
      Exit;
    end;
  end;
end;

function GitDeleteRecordedFile(Path: String): Boolean;
var
  Attrs, Code: DWORD;
begin
  Attrs := GitAttributes(Path);
  if Attrs = GitInvalidAttributes then begin
    Code := DLLGetLastError;
    Result := (Code = GitMissingFile) or (Code = PathParentNotFound);
    Exit;
  end;
  if ((Attrs and FILE_ATTRIBUTE_DIRECTORY) <> 0) or
     ((Attrs and FILE_ATTRIBUTE_REPARSE_POINT) <> 0) then begin
    Log('PortableGit rollback: skipping unexpected entry' + GitDiagnosticPath(Path));
    Result := False;
    Exit;
  end;
  Result := DeleteFile(Path);
  if not Result then Log('PortableGit file rollback: ' + Path);
end;

function GitRemoveRecordedDir(Path: String): Boolean;
var
  Attrs, Code: DWORD;
begin
  Attrs := GitAttributes(Path);
  if Attrs = GitInvalidAttributes then begin
    Code := DLLGetLastError;
    Result := (Code = GitMissingFile) or (Code = PathParentNotFound);
    Exit;
  end;
  if ((Attrs and FILE_ATTRIBUTE_DIRECTORY) = 0) or
     ((Attrs and FILE_ATTRIBUTE_REPARSE_POINT) <> 0) then begin
    Log('PortableGit rollback: skipping unexpected entry' + GitDiagnosticPath(Path));
    Result := False;
    Exit;
  end;
  Result := RemoveDir(Path);
  if not Result then Log('PortableGit directory rollback: retaining non-empty or busy ' + Path);
end;

// Remove only files extracted by the installer and empty directories; preserve external files.
function GitRollbackPublished(const Stage: TGitStage): Boolean;
var
  I: Integer;
  Rel: String;
begin
  Result := True;
  for I := 0 to GetArrayLength(Stage.Files) - 1 do begin
    Rel := Stage.Files[I];
    if Stage.CreatedFinal or GitInList(Stage.MovedTop, GitTopName(Rel)) then
      if not GitDeleteRecordedFile(Stage.FinalDir + '\' + Rel) then Result := False;
  end;
  for I := GetArrayLength(Stage.Dirs) - 1 downto 0 do begin
    Rel := Stage.Dirs[I];
    if Stage.CreatedFinal or GitInList(Stage.MovedTop, GitTopName(Rel)) then
      if not GitRemoveRecordedDir(Stage.FinalDir + '\' + Rel) then Result := False;
  end;
  if Stage.CreatedFinal then
    if not GitRemoveRecordedDir(Stage.FinalDir) then Result := False;
end;

// Ordinally sorted top-level children so publication order is deterministic.
function GitListTopLevel(Dir: String): TArrayOfString;
var
  Found: TGitFindData;
  H: NativeInt;
  Code: DWORD;
  Name: String;
  I: Integer;
begin
  SetArrayLength(Result, 0);
  H := GitFindFirst(Dir + '\*', Found);
  if H = -1 then GitWinError(Dir, DLLGetLastError, 'find-first');
  try
    repeat
      Name := GitLongName(Found);
      if (Name = '.') or (Name = '..') then Continue;
      if (Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then
        GitUnsafe(Dir + '\' + Name, 'reparse');
      I := GetArrayLength(Result);
      SetArrayLength(Result, I + 1);
      while I > 0 do begin
        if GitOrder(Result[I - 1], Name, False) < 0 then Break;
        Result[I] := Result[I - 1];
        I := I - 1;
      end;
      Result[I] := Name;
    until not GitFindNext(H, Found);
    Code := DLLGetLastError;
    if Code <> GitEnumerationEnd then GitWinError(Dir, Code, 'find-next');
  finally
    if not GitFindClose(H) then GitWinError(Dir, DLLGetLastError, 'find-close');
  end;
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
  I: Integer;
#endif
begin
#ifdef GitBarrier
  if Point <> '{#GitBarrier}' then Exit;
  Prefix := '{#FixtureRoot}\git-' + Point;
  GitWriteFixture(Prefix + '.ready', Point);
  for I := 1 to 600 do begin
    if PathFilePresent(Prefix + '.go') then Exit;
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

#ifdef GitFixture
procedure GitInitializeFixture(Tree: String; var Stage: TGitStage);
begin
#if GitFailure == "init"
  RaiseException('PortableGit: initialization failure fixture');
#endif
  Stage.Busy := True;
  try
    if not DeleteFile(Tree + '\' + GitSetupScript) then
      GitWinError(Tree + '\' + GitSetupScript, DLLGetLastError, 'delete-script');
#if GitFailure != "post"
    GitWriteFixture(Tree + '\' + GitFixtureOutput, GitFixtureResult);
#endif
  finally
    Stage.Busy := False;
  end;
end;

procedure GitRunChecks(Tree: String; Initialize: Boolean; var Stage: TGitStage);
begin
  if Initialize then begin
    GitFixtureBarrier('before-init');
    GitInitializeFixture(Tree, Stage);
    GitFixtureBarrier('after-init');
  end;
  if PathFilePresent(Tree + '\' + GitSetupScript) then GitUnsafe(GitSetupScript, 'script-retained');
  if not PathFilePresent(Tree + '\' + GitFixtureOutput) then GitUnsafe(GitFixtureOutput, 'fixture-missing');
end;
#else
procedure GitRunChecks(Tree: String; Initialize: Boolean; var Stage: TGitStage);
var
  Code: DWORD;
begin
  Code := 0;
  if Initialize then begin
    if not PathFilePresent(Tree + '\' + GitSetupScript) then GitUnsafe(GitSetupScript, 'script-missing');
    Code := GitInitializeReal(Tree, Stage.Busy);
    // build-extra/post-install.bat ends in DEL post-install.bat, so cmd may return 1.
    // Never accept code=1 unless post-install removal and real git/bash checks all pass.
    if (Code <> 0) and (Code <> 1) then GitCheckExit('git-bash.exe', True, Code);
  end;
  if PathFilePresent(Tree + '\' + GitSetupScript) then GitUnsafe(GitSetupScript, 'script-retained');
  if PathDirPresent(Tree + '\etc\post-install') then GitUnsafe('etc/post-install', 'post-dir-retained');
  if not PathFilePresent(Tree + '\etc\mtab') then GitUnsafe('etc/mtab', 'mtab-missing');
  GitRealChecks(Tree);
  if Initialize and (Code = 1) then Log('RefSetup: GitSelfDeleteVerified code=1');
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
    if not PathFilePresent(Tree + '\' + Required[I]) then GitUnsafe(Required[I], 'required-program');
  GitRunChecks(Tree, Initialize, Stage);
  Result := True;
end;

procedure GitExtractAndInitialize(Archive: String; var Stage: TGitStage);
var
  Parent: String;
begin
  Log('RefSetup: GitExtractAndInitialize');
  if not GitProgress('extract', 0, 0) then GitReportCancellation;
  Parent := ExtractFileDir(Stage.FinalDir);
  // Stage in a sibling temp dir under the same parent so publish is a same-volume move.
  Stage.Root := GitNewDirectory(Parent);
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
  if not VerifyPortable(Stage.Root, True, Stage) then GitUnsafe(Stage.Root, 'stage-verify');
  if not GitProgress('init', 0, 0) then GitReportCancellation;
  GitRecordStage(Stage);
  Stage.Ready := True;
end;

procedure GitUseSlice(Source: TFileStream; Directory: String; var Stage: TGitStage);
var
  Count: Int64;
  Path: String;
  Locked: TFileStream;
begin
  Log('RefSetup: GitUseSlice');
  Count := GitSliceLength(Source);
#ifdef RealPortable
  if Count <> {#PortableSliceBytes} then GitUnsafe(Directory, 'slice-size');
#endif
  Path := Directory + '\payload.7z';
  GitWriteSlice(Source, Path, Count);
  try
    Locked := TFileStream.Create(Path, GitReadDenyWrite);
    try
      GitVerifyLocked(Locked, Path, GitSliceSHA256, Count);
      GitExtractAndInitialize(Path, Stage);
    finally
      Locked.Free;
    end;
  finally
    DeleteFile(Path);
  end;
end;

procedure GitStageArchive(Archive, Temp: String; var Stage: TGitStage);
var
  Locked: TFileStream;
  Directory: String;
begin
  Locked := TFileStream.Create(Archive, GitReadDenyWrite);
  try
    GitVerifyLocked(Locked, Archive, GitSourceSHA256, GitBytes);
#ifdef RealPortable
    GitCheckSigner;
#endif
    Directory := GitNewDirectory(Temp);
    try
      GitUseSlice(Locked, Directory, Stage);
    finally
      RemoveDir(Directory);
    end;
  finally
    Locked.Free;
  end;
end;

procedure GitMoveItems(var Stage: TGitStage);
var
  Existed, First: Boolean;
  Names: TArrayOfString;
  I, N: Integer;
begin
  GitFixtureBarrier('before-move');
  if not GitIsEmptyTarget(Stage.FinalDir, Existed) then GitUnsafe(Stage.FinalDir, 'target-empty');
  if not Existed then begin
    if not GitMoveFile(Stage.Root, Stage.FinalDir) then
      GitWinError(Stage.FinalDir, DLLGetLastError, 'rename');
    Stage.CreatedFinal := True;
    GitFixtureBarrier('after-move');
#if GitFailure == "publish"
    RaiseException('PortableGit: partial publish fixture');
#endif
    Exit;
  end;

  // Target directory already existed empty: move top-level items without replacing anything.
  Names := GitListTopLevel(Stage.Root);
  First := True;
  for I := 0 to GetArrayLength(Names) - 1 do begin
    if not GitMoveFile(Stage.Root + '\' + Names[I], Stage.FinalDir + '\' + Names[I]) then
      GitWinError(Stage.FinalDir + '\' + Names[I], DLLGetLastError, 'rename');
    N := GetArrayLength(Stage.MovedTop);
    SetArrayLength(Stage.MovedTop, N + 1);
    Stage.MovedTop[N] := Names[I];
    if First then begin
      First := False;
      GitFixtureBarrier('after-move');
#if GitFailure == "publish"
      RaiseException('PortableGit: partial publish fixture');
#endif
    end;
  end;
end;
#endif

procedure RollbackPortable(var Stage: TGitStage);
var
  Complete: Boolean;
begin
  if Stage.Committed then Exit;
  if (Stage.Root = '') and not Stage.CreatedFinal and (GetArrayLength(Stage.MovedTop) = 0) then Exit;
  Complete := False;
#ifdef PortableArchive
  if not Stage.Busy then begin
    try
      Complete := True;
      if Stage.CreatedFinal or (GetArrayLength(Stage.MovedTop) > 0) then begin
        GitFixtureBarrier('undo');
        if not GitRollbackPublished(Stage) then Complete := False;
      end;
      if Stage.Root <> '' then
        if not GitDeleteTree(Stage.Root) then Complete := False;
    except
      Complete := False;
      Log('PortableGit rollback: ' + GetExceptionMessage);
    end;
  end;
#endif
  if not Complete then begin
    Stage.Notice := GitText('PortableGit: check files left in: ',
      'PortableGit：请核查保留的文件：') + Stage.Root;
    if Stage.CreatedFinal or (GetArrayLength(Stage.MovedTop) > 0) then
      Stage.Notice := Stage.Notice + #13#10 + Stage.FinalDir;
    Log(Stage.Notice);
  end;
  Stage.Ready := False;
  Stage.CreatedFinal := False;
  SetArrayLength(Stage.MovedTop, 0);
  SetArrayLength(Stage.Files, 0);
  SetArrayLength(Stage.Dirs, 0);
  Stage.Root := '';
end;

function StagePortable(const Plan: TInstallPlan; var Stage: TGitStage): String;
var
  I: Integer;
  Archive: String;
#ifdef PortableArchive
  Existed: Boolean;
#endif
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
#ifdef PortableArchive
    if not GitIsEmptyTarget(Stage.FinalDir, Existed) then GitUnsafe(Stage.FinalDir, 'target-empty');
#endif
    Log('RefSetup: GitDownload');
    Archive := GitDownload;
    if not GitProgress('check', 0, 0) then GitReportCancellation;
#ifdef PortableArchive
    Log('RefSetup: GitStageArchive');
    GitStageArchive(Archive, ExpandConstant('{tmp}'), Stage);
#else
    GitUnsafe(Archive, 'archive-unavailable');
#endif
  except
    Result := GetExceptionMessage;
    RollbackPortable(Stage);
  end;
end;

function PublishPortable(var Stage: TGitStage): Boolean;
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
#ifdef GitFixture
    // No synthetic Git may commit or reach PATH registration.
    RaiseException('GitFixture: verified publication; rolling back before commit');
#else
    if not Stage.CreatedFinal and (Stage.Root <> '') then RemoveDir(Stage.Root);
    Stage.Root := '';
    SetArrayLength(Stage.Files, 0);
    SetArrayLength(Stage.Dirs, 0);
    Stage.Committed := True;
    Result := True;
#endif
  except
    Log('PortableGit publish: ' + GetExceptionMessage);
  end;
#endif
end;
