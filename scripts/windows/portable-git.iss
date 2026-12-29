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

// Both real targets need reviewed slice, signer, M0 and post-install rules.
#if !defined(RefSetupTest) || defined(RefSetupRealGit)
  #error Real PortableGit extraction and initialization are not approved
#elif RefSetupTest != "1"
  #error Invalid PortableGit test mode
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
  GitMoveUnseen = 'unseen';
  GitCallerFormat = 'pin-probe-caller-empty-unknown-input-format';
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

#ifndef RefSetupTest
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

procedure GitRealChecks(Tree: String; Initialize: Boolean);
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

procedure GitUnsafe(Path: String);
begin
  RaiseException(GitText('Unsafe or changed PortableGit path: ',
    'PortableGit 路径不安全或已变更：') + Path);
end;

procedure GitWinError(Path: String; Code: Cardinal);
begin
  RaiseException(Path + ': ' + SysErrorMessage(Code));
end;

procedure GitRelease(H: NativeInt);
begin
  if not GitClose(H) then GitWinError('CloseHandle', DLLGetLastError);
end;

#ifdef GitFixture
var
  GitFixturePhase: String;
  GitFixtureBinding: Boolean;
  GitPublishPart: String;
  GitMoveEmptyAt: String;

procedure GitBindStep(Step: String);
begin
  if GitFixtureBinding then GitFixturePhase := Step;
end;
#endif

procedure GitUnsafeAt(Path, Reason: String);
begin
#ifdef GitFixture
  if (GitPublishPart <> '') and (GitFixturePhase = '') and WizardSilent and
    (InstallPlan.RootDir = '{#FixtureRoot}\应用 control-none') then
    GitFixturePhase := 'pub-' + GitPublishPart + '-' + Reason;
#endif
  GitUnsafe(Path);
end;

#if defined(RefSetupTest) && defined(GitFixture)
function LeftPinReason(State: Integer): String;
var
  Outcome: String;
begin
  Result := 'pin-probe';
  if (GitPublishPart <> 'left') or (LeftDiff = '') then Exit;
  if (LeftLevel = '') or (LeftCause = '') then Exit;
  if State = LocalFileMissing then Outcome := 'missing'
  else if State = LocalFileUnknown then Outcome := 'unknown'
  else Exit;
  Result := Result + '-' + LeftDiff + '-' + Outcome + '-' + LeftLevel + '-' + LeftCause;
  if Result = GitCallerFormat then Result := Result + '-' + GitMoveEmptyAt;
end;
#endif

procedure GitReadInfo(H: NativeInt; Path: String; var Info: TGitFileInfo);
begin
#ifdef GitFixture
  GitBindStep('bind-info');
#endif
  if not GitFileInfo(H, Info) then GitWinError(Path, DLLGetLastError);
#ifdef GitFixture
  GitBindStep('bind-attributes');
#endif
  if (Info.Attributes and (FILE_ATTRIBUTE_REPARSE_POINT or PathOffline)) <> 0 then
    GitUnsafeAt(Path, 'attributes');
#ifdef GitFixture
  GitBindStep('bind-links');
#endif
  if ((Info.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0) and (Info.Links <> 1) then
    GitUnsafeAt(Path, 'links');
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
  if Result = -1 then GitWinError(Path, DLLGetLastError);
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
  if ProbeLocalDirectory(Path) <> LocalFilePresent then GitUnsafe(Path);
  Result := GitIdentity(Path, Directory);
  if not Directory then GitUnsafe(Path);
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
#ifdef GitFixture
  GitBindStep('bind-pin-open');
#endif
  Locks[I] := GitOpenExistingItem(Path, GitList, GitShareRead or GitShareWrite, Info);
#ifdef GitFixture
  GitBindStep('bind-pin-id');
#endif
  Result := GitID(Info);
  if not GitDir(Info) then GitUnsafeAt(Path, 'pin-type');
  if (Expected <> '') and (Result <> Expected) then GitUnsafeAt(Path, 'pin-id');
end;

function GitPinPath(Path, Expected: String; var Locks: TGitHandles): String;
var
  I: Integer;
#if defined(RefSetupTest) && defined(GitFixture)
  State: Integer;
#endif
begin
#if defined(RefSetupTest) && defined(GitFixture)
  if LeftDiff <> '' then LeftObserve('pin', Path);
  State := ProbeLocalDirectory(Path);
  if State <> LocalFilePresent then GitUnsafeAt(Path, LeftPinReason(State));
#else
  if ProbeLocalDirectory(Path) <> LocalFilePresent then GitUnsafeAt(Path, 'pin-probe');
#endif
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
  if ErrorCode <> 0 then GitWinError('CloseHandle', ErrorCode);
end;

procedure GitCheckStreams(Path: String; Directory: Boolean);
var
  H: NativeInt;
  Data: TGitStream;
  I: Integer;
  Name: String;
  Code: Cardinal;
begin
#ifdef GitFixture
  if Directory then GitBindStep('bind-dir-stream')
  else GitBindStep('bind-file-stream');
#endif
  H := GitFirstStream(Path, 0, Data, 0);
  if H = -1 then begin
    Code := DLLGetLastError;
    if Directory and (Code = GitEndOfStreams) then Exit;
    GitWinError(Path, Code);
  end;
  try
#ifdef GitFixture
    if Directory then GitBindStep('bind-dir-data')
    else GitBindStep('bind-stream-name');
#endif
    Name := '';
    for I := 0 to 295 do begin
      if Data.Name[I] = 0 then Break;
      Name := Name + Chr(Data.Name[I]);
    end;
    if Directory then GitUnsafeAt(Path, 'dir-stream');
    if Name <> '::$DATA' then GitUnsafeAt(Path, 'stream-name');
#ifdef GitFixture
    GitBindStep('bind-stream-next');
#endif
    if GitNextStream(H, Data) then GitUnsafeAt(Path, 'stream-next');
    Code := DLLGetLastError;
#ifdef GitFixture
    if Code <> GitEndOfStreams then begin
      GitBindStep('bind-stream-end');
      GitWinError(Path, Code);
    end;
    GitBindStep('bind-return');
#else
    if Code <> GitEndOfStreams then GitWinError(Path, Code);
#endif
  finally
    if not GitFindClose(H) then GitWinError(Path, DLLGetLastError);
  end;
end;

procedure GitDispose(H: NativeInt; Path: String);
var
  Buffer: TGitDisposition;
begin
  Buffer.DeleteFile := 1;
  if not GitSetDisposition(H, GitDispositionClass, Buffer, 1) then GitWinError(Path, DLLGetLastError);
end;

function GitHandleDigest(H: NativeInt): String;
var
  Stream: THandleStream;
begin
  Stream := THandleStream.Create(H);
  try
    if Stream.Seek(0, soFromBeginning) <> 0 then GitUnsafeAt('PortableGit stream', 'seek');
    Result := LowerCase(GetSHA256OfStream(Stream));
  finally
    Stream.Free;
  end;
end;

#ifdef GitFixture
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
    if (GitID(Info) <> Expected) or (GitDir(Info) <> Directory) then GitUnsafe(Path);
    GitCheckStreams(Path, Directory);
    if not Directory then
      if GitHandleDigest(Guard) <> Digest then GitUnsafe(Path);
    H := GitOpenExistingItem(Path, GitDelete or GitReadAttributes, GitShareRead, Info);
    try
      if GitID(Info) <> Expected then GitUnsafe(Path);
#ifdef GitFixture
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
  if Result = -1 then GitWinError(Path, DLLGetLastError);
end;

function GitNewDirectory(Parent: String): String;
begin
  Result := AddBackslash(Parent) + '.git-' +
    Copy(GetSHA256OfUnicodeString(ExpandConstant('{tmp}') + IntToStr(Random(MaxInt))), 1, 16);
  if not CreateDir(Result) then GitUnsafe(Result);
end;

#ifdef GitFixture
function GitSliceLength(Source: TFileStream): Int64;
var
  Total, Remaining: Int64;
  Header: AnsiString;
  I: Integer;
begin
  Total := Source.Seek(0, soFromEnd);
  if (Total <> GitBytes) or (Total < SevenZipHeaderBytes) then GitUnsafe('{#GitAsset}');
  if (GitStart < 0) or (GitStart > Total - SevenZipHeaderBytes) then GitUnsafe('S');
  Remaining := Total - GitStart - SevenZipHeaderBytes;
  if (GitNextOffset < 0) or (GitNextOffset > Remaining) then GitUnsafe('O');
  Remaining := Remaining - GitNextOffset;
  if (GitNextSize <= 0) or (GitNextSize > Remaining) then GitUnsafe('N');
  Result := Total - GitStart - (Remaining - GitNextSize);

  if Source.Seek(GitStart, soFromBeginning) <> GitStart then GitUnsafe('S');
  SetLength(Header, SevenZipHeaderBytes);
  Source.ReadBuffer(Header, SevenZipHeaderBytes);
  if Length(GitHeaderHex) <> 2 * SevenZipHeaderBytes then GitUnsafe('H');
  for I := 1 to SevenZipHeaderBytes do
    if LowerCase(Format('%.2x', [Ord(Header[I])])) <> Copy(GitHeaderHex, 2 * I - 1, 2) then
      GitUnsafe('H');
  if Source.Seek(GitStart, soFromBeginning) <> GitStart then GitUnsafe('S');
end;

procedure GitCopySlice(Source: TFileStream; Dest: THandleStream; Count: Int64);
var
  Done, Chunk: Int64;
begin
  Done := 0;
  while Done < Count do begin
    Chunk := Count - Done;
    if Chunk > MiB then Chunk := MiB;
    if Dest.CopyFrom(Source, Chunk, 65536) <> Chunk then GitUnsafe('payload.7z');
    Done := Done + Chunk;
    if not GitProgress('check', Done, Count) then GitReportCancellation;
#if GitFailure == "slice-cancel"
    GitReportCancellation;
#endif
  end;
  if Source.Seek(0, soFromCurrent) <> GitStart + Count then GitUnsafe('{#GitAsset}');
  if Dest.Seek(0, soFromCurrent) <> Count then GitUnsafe('payload.7z');
  if Dest.Seek(0, soFromEnd) <> Count then GitUnsafe('payload.7z');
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
      if GitHandleDigest(H) <> GitSliceSHA256 then GitUnsafe(Path);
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
  if GitDir(Info) or (GitID(Info) <> Expected) then GitUnsafe(Path);
  GitCheckStreams(Path, False);
  if Locked.Seek(0, soFromEnd) <> Count then GitUnsafe(Path);
  if GetSHA256OfFile(Path) <> Digest then
    RaiseException(GitText('PortableGit SHA-256 mismatch. Nothing was extracted.',
      'PortableGit SHA-256 校验失败，未解压。'));
end;
#endif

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
      if GetSHA256OfFile(Result) = GitSourceSHA256 then GitUnsafe(Result);
      Log('GitFixture: hash');
      RaiseException('PortableGit SHA-256 mismatch. Nothing was extracted.');
    finally
      Locked.Free;
    end;
  finally
    GitRemoveOwned(Result, Expected, False, GetSHA256OfString('invalid fixture'));
  end;
#elif defined(RefSetupTest)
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

#ifdef GitFixture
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
  GitFixtureEntries = 19; // ten files, nine directories
  GitFixtureScript = 'etc/post-install/fixture.post';
  GitFixtureOutput = 'init.ok';
  // Let Inno 7.1.1's 50 ms progress interval elapse before the next file.
  GitFixtureStartPauseMs = 100;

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
  if Fold then GitBindStep('bind-fold-call');
  Compared := GitCompareOrdinal(A, Length(A), B, Length(B), Fold);
  if Compared = 0 then GitWinError('CompareStringOrdinal', DLLGetLastError);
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
    GitBindStep('bind-long-find');
    H := GitFindFirst(Path, Found);
    if H = -1 then GitWinError(Path, DLLGetLastError);
    try
      GitBindStep('bind-long-read');
      Name := GitLongName(Found);
      GitBindStep('bind-long-compare');
      if GitOrder(Name, ExtractFileName(Path), False) <> 0 then begin
        GitBindStep('bind-long-mismatch');
        Log('PortableGit long name changed: ' + AddBackslash(ExtractFileDir(Path)) + Name);
        GitUnsafeAt(Path, 'long-name');
      end;
      GitBindStep('bind-return');
    finally
      if not GitFindClose(H) then GitWinError(Path, DLLGetLastError);
    end;
    Path := ExtractFileDir(Path);
  end;
end;

procedure GitCheckName(Name: String);
var
  Stem: String;
  I: Integer;
begin
  GitBindStep('bind-component');
  if (Name = '') or (Length(Name) > GitMaxRelative) then GitUnsafeAt(Name, 'component');
  GitBindStep('bind-tail');
  if Pos(Name[Length(Name)], '. ') <> 0 then GitUnsafeAt(Name, 'tail');
  GitBindStep('bind-chars');
  for I := 1 to Length(Name) do begin
    if (Ord(Name[I]) < 32) or ((Ord(Name[I]) >= 127) and (Ord(Name[I]) <= 159)) then
      GitUnsafeAt(Name, 'control-char');
    // Match \/:*?"<>| by UTF-16 unit; Pos with a Char uses ANSI.
    case Ord(Name[I]) of
      $5C, $2F, $3A, $2A, $3F, $22, $3C, $3E, $7C: begin
        GitBindStep('bind-reserved');
        GitUnsafeAt(Name, 'reserved');
      end;
    end;
  end;
  GitBindStep('bind-device');
  Stem := UpperCase(Trim(Copy(Name, 1, Pos('.', Name + '.') - 1)));
  if (Stem = 'AUX') or (Stem = 'CON') or (Stem = 'PRN') or (Stem = 'NUL') or
    (Stem = 'CONIN$') or (Stem = 'CONOUT$') then GitUnsafeAt(Name, 'device');
  if Length(Stem) <> 4 then Exit;
  if (Copy(Stem, 1, 3) = 'LPT') or (Copy(Stem, 1, 3) = 'COM') then
    if Pos(Stem[4], '0123456789¹²³') <> 0 then GitUnsafeAt(Name, 'port');
end;

procedure GitAddName(const Found: TGitFindData; Names: TStringList);
var
  Name: String;
  I: Integer;
begin
  GitBindStep('bind-name');
  Name := GitLongName(Found);
  if (Name = '.') or (Name = '..') then Exit;
  GitCheckName(Name);
  if (Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then begin
    GitBindStep('bind-reparse');
    GitUnsafeAt(Name, 'reparse');
  end;
  if Names.Count >= GitEntryCount then begin
    GitBindStep('bind-list-limit');
    GitUnsafeAt(Name, 'list-limit');
  end;
  for I := 0 to Names.Count - 1 do begin
    GitBindStep('bind-fold');
    if GitOrder(Name, Names[I], True) = 0 then begin
      GitBindStep('bind-duplicate');
      GitUnsafeAt(Name, 'duplicate');
    end;
  end;
  GitBindStep('bind-add');
  Names.Add(Name);
end;

procedure GitChildren(Dir: String; Names: TStringList);
var
  Found: TGitFindData;
  H: NativeInt;
  Code: Cardinal;
begin
  GitBindStep('bind-first');
  H := GitFindFirst(Dir + '\*', Found);
  if H = -1 then GitWinError(Dir, DLLGetLastError);
  try
    repeat
      GitAddName(Found, Names);
      GitBindStep('bind-next');
    until not GitFindNext(H, Found);
    Code := DLLGetLastError;
    if Code <> GitEnumerationEnd then GitWinError(Dir, Code);
    GitBindStep('bind-return');
  finally
    if not GitFindClose(H) then GitWinError(Dir, DLLGetLastError);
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
    GitUnsafeAt(Path, 'empty-stat');
  end;
  Names := TStringList.Create;
  try
    Result := GitPin(Path, '', Locks);
    GitCheckStreams(Path, True);
    GitChildren(Path, Names);
    if Names.Count <> 0 then GitUnsafeAt(Path, 'nonempty');
  finally
    Names.Free;
    GitUnpin(Locks);
  end;
end;

function GitStamp(const Info: TGitFileInfo): String;
begin
  Result := Format('%x:%x:%x', [Info.Attributes, Info.Modified.dwHighDateTime,
    Info.Modified.dwLowDateTime]);
end;

procedure GitCheckSize(Path: String; const Info: TGitFileInfo; Available: Int64);
begin
  GitBindStep('bind-size');
  if (Info.SizeHigh <> 0) or (Info.SizeLow > Available) then begin
    if Info.SizeHigh <> 0 then begin
      GitBindStep('bind-high');
      GitUnsafeAt(Path, 'size-high');
    end else GitUnsafeAt(Path, 'size-budget');
  end;
end;

// Insert by full relative path, not directory traversal order or system locale.
procedure GitInsertItem(const Item: TGitBoundItem; var Items: TGitBoundItems);
var
  I: Integer;
begin
  GitBindStep('bind-grow');
  I := GetArrayLength(Items);
  SetArrayLength(Items, I + 1);
  while I > 0 do begin
    GitBindStep('bind-sort');
    if GitOrder(Items[I - 1].Rel, Item.Rel, False) < 0 then Break;
    GitBindStep('bind-shift');
    Items[I] := Items[I - 1];
    I := I - 1;
  end;
  GitBindStep('bind-store');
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
  GitBindStep('bind-list');
  Dir := Tree;
  if Prefix <> '' then begin
    Dir := GitPath(Tree, Prefix);
    Prefix := Prefix + '/';
  end;
  Names := TStringList.Create;
  try
    GitChildren(Dir, Names);
    for I := 0 to Names.Count - 1 do begin
      GitBindStep('bind-rel');
      Item.Rel := Prefix + Names[I];
      if Length(Item.Rel) > GitMaxRelative then begin
        GitBindStep('bind-rel-limit');
        GitUnsafeAt(Item.Rel, 'rel-limit');
      end;
      if GetArrayLength(Items) >= GitEntryCount then begin
        GitBindStep('bind-item-limit');
        GitUnsafeAt(Dir, 'item-limit');
      end;
      GitBindStep('bind-path');
      Path := GitPath(Tree, Item.Rel);
      GitBindStep('bind-open');
      H := GitOpenExistingItem(Path, GitRead, GitShareRead, Info);
      try
        GitBindStep('bind-record');
        Item.SourceID := GitID(Info);
        Item.Stamp := GitStamp(Info);
        Item.IsDir := GitDir(Info);
        Item.Links := Info.Links;
        Item.Size := 0;
        Item.SHA256 := '';
        GitCheckStreams(Path, Item.IsDir);
        if not Item.IsDir then begin
          GitCheckSize(Path, Info, Remaining);
          GitBindStep('bind-debit');
          Item.Size := Info.SizeLow;
          Remaining := Remaining - Item.Size;
          GitBindStep('bind-hash');
          Item.SHA256 := LowerCase(GetSHA256OfFile(Path));
        end;
        GitInsertItem(Item, Items);
        if Item.IsDir then GitReadChildren(Tree, Item.Rel, Items, Remaining);
        GitBindStep('bind-return');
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
    GitBindStep('bind-pin');
    if LeftDiff <> '' then LeftObserve('tree', Tree);
    GitPinPath(Tree, ExpectedRootID, Locks);
    GitCheckLongPath(Tree);
    GitCheckStreams(Tree, True);
    GitBindStep('bind-array');
    Remaining := GitUnpackedBytes;
    Remaining := Remaining + GitPostBytes;
    SetArrayLength(Result, 0);
    GitReadChildren(Tree, '', Result, Remaining);
    GitBindStep('bind-return');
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
  if Remaining <> 0 then GitUnsafe('M0');
  Result := LowerCase(GetSHA256OfUnicodeString(Manifest));
end;

function GitIndex(const Items: TGitBoundItems; Rel: String): Integer;
var
  I: Integer;
begin
  Result := -1;
  for I := 0 to GetArrayLength(Items) - 1 do
    if Items[I].Rel = Rel then begin
      Result := I;
      Exit;
    end;
end;

procedure GitRequireContent(const Items: TGitBoundItems; Rel: String; Data: AnsiString);
var
  I: Integer;
begin
  I := GitIndex(Items, Rel);
  if I < 0 then GitUnsafeAt(Rel, 'post-index');
  if Items[I].IsDir then GitUnsafeAt(Rel, 'post-type');
  if Items[I].Size <> Length(Data) then GitUnsafeAt(Rel, 'post-size');
  if Items[I].SHA256 <> LowerCase(GetSHA256OfString(Data)) then GitUnsafeAt(Rel, 'post-hash');
end;

procedure GitCheckPostScripts(const Items: TGitBoundItems);
begin
  GitRequireContent(Items, GitSetupScript, 'fixture:' + GitSetupScript);
  GitRequireContent(Items, GitFixtureScript, 'fixture:' + GitFixtureScript);
  if GitIndex(Items, GitFixtureOutput) <> -1 then GitUnsafe(GitFixtureOutput);
end;

procedure GitBindSource(var Stage: TGitStage);
var
  Candidate: TGitBoundItems;
begin
  GitFixtureBinding := True;
  try
    Candidate := GitReadTree(Stage.Root, Stage.PrivateID);
  finally
    GitFixtureBinding := False;
  end;
  GitFixturePhase := 'bind-count';
  if GetArrayLength(Candidate) <> GitEntryCount then GitUnsafe(Stage.Root);
  GitFixturePhase := 'digest';
  if GitTreeDigest(Candidate) <> GitTreeSHA256 then GitUnsafe(Stage.Root);
  GitFixturePhase := 'scripts';
  GitCheckPostScripts(Candidate);
  Stage.Pending := Candidate;
  Stage.BaseBound := True;
end;

var
  GitExtractCancelled, GitExtractReported: Boolean;
  GitSawNoMax, GitSawZero, GitSawEnd, GitSawRange: Boolean;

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
    if State = LocalFileUnknown then GitUnsafe(Prefix);
    if State = LocalFilePresent then begin
      GitIdentity(Prefix + '.go', IsDir);
      if IsDir then GitUnsafe(Prefix);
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
  if ProgressMax <= 0 then GitSawNoMax := True
  else if (Progress < 0) or (Progress > ProgressMax) then GitSawRange := True
  else if (Progress = 0) and not GitSawZero then begin
    GitSawZero := True;
    Sleep(GitFixtureStartPauseMs);
  end
  else if Progress = ProgressMax then GitSawEnd := True;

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
  if not Result then GitExtractCancelled := True;
end;

function GitFixtureProgressPhase: String;
begin
  if GitSawRange then Result := 'progress-range'
  else if GitSawNoMax then begin
    if GitSawZero and GitSawEnd then Result := 'progress-nomax-both'
    else if GitSawZero then Result := 'progress-nomax-zero'
    else if GitSawEnd then Result := 'progress-nomax-end'
    else Result := 'progress-nomax';
  end else if GitSawZero and GitSawEnd then Result := 'progress-both'
  else if GitSawZero then Result := 'progress-zero'
  else if GitSawEnd then Result := 'progress-end'
  else Result := 'progress-none';
end;

procedure GitCheckRecord(const Actual, Expected: TGitBoundItem; IsPublished: Boolean);
var
  ID: String;
begin
  ID := Expected.SourceID;
  if IsPublished then ID := Expected.FinalID;
  if Actual.Rel <> Expected.Rel then GitUnsafeAt(Expected.Rel, 'record-rel');
  if Actual.SourceID <> ID then GitUnsafeAt(Expected.Rel, 'record-id');
  if Actual.IsDir <> Expected.IsDir then GitUnsafeAt(Expected.Rel, 'record-type');
  if Actual.Links <> Expected.Links then GitUnsafeAt(Expected.Rel, 'record-links');
  if Actual.Size <> Expected.Size then GitUnsafeAt(Expected.Rel, 'record-size');
  if Actual.SHA256 <> Expected.SHA256 then GitUnsafeAt(Expected.Rel, 'record-hash');
  if Actual.IsDir and IsPublished then Exit; // created separately; its ID, not M0's stamp
  if Actual.Stamp <> Expected.Stamp then GitUnsafeAt(Expected.Rel, 'record-stamp');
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
  if GetArrayLength(Items) <> GetArrayLength(Stage.Pending) then GitUnsafeAt(Dir, 'inventory-count');
  for I := 0 to GetArrayLength(Items) - 1 do
    GitCheckRecord(Items[I], Stage.Pending[I], IsPublished);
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
  if ID = '' then GitUnsafeAt(Parent, 'root-id');
  GitPin(Parent, ID, Locks);
  for I := 1 to Length(Rel) do begin
    if Rel[I] <> '/' then Continue;
    Index := GitIndex(Stage.Pending, Copy(Rel, 1, I - 1));
    if Index < 0 then GitUnsafeAt(Rel, 'parent-index');
    if IsPublished then ID := Stage.Pending[Index].FinalID else ID := Stage.Pending[Index].SourceID;
    if ID = '' then GitUnsafeAt(Rel, 'parent-id');
    if not Stage.Pending[Index].IsDir then GitUnsafeAt(Rel, 'parent-type');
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
  if Length(Destination) > 32766 then GitUnsafeAt(Destination, 'rename-length');
  GitRenameBuffer.Replace := 0;
  GitRenameBuffer.Root := 0;
  GitRenameBuffer.NameBytes := 2 * Length(Destination);
  for I := 1 to Length(Destination) do GitRenameBuffer.Name[I - 1] := Ord(Destination[I]);
  GitRenameBuffer.Name[Length(Destination)] := 0;
  if not GitSetRename(H, GitRenameClass, GitRenameBuffer, GitRenameHeaderBytes + GitRenameBuffer.NameBytes + 2) then
    GitWinError(Destination, DLLGetLastError);
end;

procedure GitMatchFile(const Item: TGitBoundItem; Path: String; const Info: TGitFileInfo);
begin
  if GitDir(Info) then GitUnsafeAt(Path, 'file-type');
  if GitID(Info) <> Item.SourceID then GitUnsafeAt(Path, 'file-id');
  if GitStamp(Info) <> Item.Stamp then GitUnsafeAt(Path, 'file-stamp');
  if Info.Links <> Item.Links then GitUnsafeAt(Path, 'file-links');
  GitCheckSize(Path, Info, Item.Size);
  if Info.SizeLow <> Item.Size then GitUnsafeAt(Path, 'file-size');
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
    if GitHandleDigest(Guard) <> Item.SHA256 then GitUnsafeAt(Path, 'file-hash');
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

function GitInitialize(var Stage: TGitStage): String;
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
  if ProbeLocalFile(GitPath(Tree, GitSetupScript)) <> LocalFileMissing then GitUnsafeAt(Tree, 'post-bat');
  GitRequireContent(Items, GitFixtureOutput, GitFixtureResult);
end;

procedure GitAcceptPost(var Stage: TGitStage; OutputID: String);
var
  Candidate: TGitBoundItems;
  I, Previous: Integer;
begin
  Candidate := GitReadTree(Stage.Root, Stage.PrivateID);
  if GetArrayLength(Candidate) <> GitEntryCount then GitUnsafe(Stage.Root);
  GitCheckPostResults(Stage.Root, Candidate);
  for I := 0 to GetArrayLength(Candidate) - 1 do begin
    if Candidate[I].Rel = GitFixtureOutput then begin
      if Candidate[I].SourceID <> OutputID then GitUnsafe(GitFixtureOutput);
      Continue;
    end;
    Previous := GitIndex(Stage.Pending, Candidate[I].Rel);
    if Previous < 0 then GitUnsafe(Candidate[I].Rel);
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
    GitFixturePhase := 'init';
    OutputID := GitInitialize(Stage);
    GitFixturePhase := 'post';
    GitFixtureBarrier('after-init');
    GitAcceptPost(Stage, OutputID);
  end;
  GitCheckInventory(Stage, Tree);
  GitCheckPostResults(Tree, Stage.Pending);
end;

function VerifyPortable(Tree: String; Initialize: Boolean; var Stage: TGitStage): Boolean;
var
  Required: TArrayOfString;
  I: Integer;
begin
  Required := [GitWrapper, GitShell, 'usr\bin\bash.exe', 'git-bash.exe',
    '{#GitRuntime}\bin\git.exe', 'LICENSE.txt'];
  for I := 0 to GetArrayLength(Required) - 1 do
    if ProbeLocalFile(Tree + '\' + Required[I]) <> LocalFilePresent then GitUnsafeAt(Required[I], 'required');
  GitRunChecks(Tree, Initialize, Stage);
  Result := True;
end;

procedure GitExtractAndInitialize(Archive, ParentID: String; var Stage: TGitStage);
var
  Parent: String;
  Locks: TGitHandles;
begin
  GitFixturePhase := 'root';
  if not GitProgress('extract', 0, 0) then GitReportCancellation;
  Parent := ExtractFileDir(Stage.FinalDir);
  try
    // The install preflight checked the private NTFS parent. Never put this
    // tree under {tmp}: Inno recursively cleans {tmp} even after cancellation.
    GitPinPath(Parent, ParentID, Locks);
    GitCheckLongPath(Parent);
    Stage.Root := GitNewDirectory(Parent);
    Stage.PrivateID := GitPin(Stage.Root, '', Locks);
    if GitEmptyTarget(Stage.Root) <> Stage.PrivateID then GitUnsafe(Stage.Root);
    GitExtractCancelled := False;
    GitExtractReported := False;
    GitSawNoMax := False;
    GitSawZero := False;
    GitSawEnd := False;
    GitSawRange := False;
    try
      GitFixturePhase := 'extract';
      ExtractArchive(Archive, Stage.Root, '', True, @OnExtract);
    except
      RaiseException(GitText('PortableGit extraction failed: ', 'PortableGit 解压失败：') +
        GetExceptionMessage);
    end;
    if GitExtractCancelled then GitReportCancellation;
    GitFixturePhase := 'progress';
    if not GitExtractReported then begin
      GitFixturePhase := GitFixtureProgressPhase;
      RaiseException('GitFixture: missing intermediate extraction progress');
    end;
    GitFixturePhase := 'bind';
    if not GitProgress('init', 0, 0) then GitReportCancellation;
    GitFixtureBarrier('before-bind');
    GitBindSource(Stage);
    GitFixturePhase := 'verify';
    if not VerifyPortable(Stage.Root, True, Stage) then GitUnsafe(Stage.Root);
    if not GitProgress('init', 0, 0) then GitReportCancellation;
    Stage.Ready := True;
    GitFixturePhase := 'release';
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
  GitFixturePhase := 'slice';
  Count := GitSliceLength(Source);
  Path := Directory + '\payload.7z';
  try
    GitPin(Directory, DirID, Locks);
    ID := GitWriteSlice(Source, Path, Count);
    try
      GitFixturePhase := 'reopen';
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
  GitFixturePhase := 'source';
  if (GitEntryCount <> GitFixtureEntries) or (GitUnpackedBytes > 2 * MiB) then GitUnsafe(Archive);
  try
    // The test runner owns this input. Never delete or modify it.
    GitPinPath(ExtractFileDir(Archive), '', Locks);
    ID := GitIdentity(Archive, IsDir);
    if IsDir then GitUnsafe(Archive);
    Locked := TFileStream.Create(Archive, GitReadDenyWrite);
    try
      GitVerifyLocked(Locked, Archive, ID, GitSourceSHA256, GitBytes);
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
    if (GitPublishPart = 'prepare') and (GitFixturePhase = '') and WizardSilent and
      (InstallPlan.RootDir = '{#FixtureRoot}\应用 control-none') then begin
      LeftRemember(Stage.Root);
      GitMoveEmptyAt := GitMoveUnseen;
    end;
    if GitEmptyTarget(Stage.FinalDir) <> Stage.OriginalID then GitUnsafeAt(Stage.FinalDir, 'original-id');
    if Stage.OriginalID <> '' then Stage.FinalID := Stage.OriginalID
    else begin
      if not CreateDir(Stage.FinalDir) then GitUnsafeAt(Stage.FinalDir, 'root-create');
      Stage.CreatedFinal := True;
      Stage.FinalID := GitPin(Stage.FinalDir, '', Locks);
      if GitEmptyTarget(Stage.FinalDir) <> Stage.FinalID then GitUnsafeAt(Stage.FinalDir, 'root-recheck');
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
    if not CreateDir(Destination) then GitUnsafeAt(Destination, 'dir-create');
    Stage.Pending[Index].CreatedFinal := True;
    Stage.Pending[Index].FinalID := GitPin(Destination, '', Locks);
    if GitEmptyTarget(Destination) <> Stage.Pending[Index].FinalID then GitUnsafeAt(Destination, 'dir-recheck');
  finally
    GitUnpin(Locks);
  end;
end;

procedure GitCheckRemainder(const Stage: TGitStage);
var
  Items: TGitBoundItems;
  I, N: Integer;
begin
  if LeftDiff <> '' then LeftObserve('stage', Stage.Root);
  Items := GitReadTree(Stage.Root, Stage.PrivateID);
  N := 0;
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    if not Stage.Pending[I].IsDir then Continue;
    if N >= GetArrayLength(Items) then GitUnsafeAt(Stage.Root, 'left-short');
    if not Items[N].IsDir then GitUnsafeAt(Stage.Root, 'left-type');
    if Items[N].Rel <> Stage.Pending[I].Rel then GitUnsafeAt(Stage.Root, 'left-rel');
    if Items[N].SourceID <> Stage.Pending[I].SourceID then GitUnsafeAt(Items[N].Rel, 'left-id');
    N := N + 1;
  end;
  if N <> GetArrayLength(Items) then GitUnsafeAt(Stage.Root, 'left-extra');
end;

#define private GitMoveFirstEmpty "(GitMoveEmptyAt = GitMoveUnseen) and (Stage.Root = '')"

procedure GitMoveItems(var Stage: TGitStage);
var
  I: Integer;
  First: Boolean;
begin
  GitFixtureBarrier('before-move');
  GitPublishPart := 'prepare';
  GitPrepareDestination(Stage);
  // The ordinal path order puts every directory before its descendants.
  First := True;
  if {#GitMoveFirstEmpty} then GitMoveEmptyAt := 'before-loop';
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    if Stage.Pending[I].IsDir then begin
      GitPublishPart := 'mkdir';
      GitCreateFinalDirectory(Stage, I);
      if {#GitMoveFirstEmpty} then GitMoveEmptyAt := 'after-dir';
      Continue;
    end;
    GitPublishPart := 'move';
    GitActOnBoundItem(Stage, I, True);
    if {#GitMoveFirstEmpty} then GitMoveEmptyAt := 'after-file';
    if First then begin
      First := False;
      GitFixtureBarrier('after-move');
#if GitFailure == "publish"
      RaiseException('PortableGit: partial publish fixture');
#endif
    end;
  end;
  if {#GitMoveFirstEmpty} then GitMoveEmptyAt := 'loop-exit';
  GitPublishPart := 'left';
  if GetArrayLength(LeftBase) > 0 then begin
    LeftUnits := GetArrayLength(LeftBase);
    LeftDiff := 'same';
    if {#GitMoveFirstEmpty} then GitMoveEmptyAt := 'before-global';
    LeftObserve('global', PendingGit.Root);
    if {#GitMoveFirstEmpty} then GitMoveEmptyAt := 'after-global';
    LeftObserve('caller', Stage.Root);
  end;
  GitCheckRemainder(Stage);
  LeftDiff := '';
  GitPublishPart := 'final';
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
      if ID = '' then GitUnsafe(Path);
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

function GitUndoItems(var Stage: TGitStage): Boolean;
var
  I: Integer;
begin
  Result := True;
  GitFixtureBarrier('undo');
  for I := GetArrayLength(Stage.Pending) - 1 downto 0 do begin
    if Stage.Pending[I].IsDir then begin
      if Stage.Pending[I].CreatedFinal then
        if not GitUndoDirectory(Stage, I, True) then Result := False;
      if not GitUndoDirectory(Stage, I, False) then Result := False;
      Continue;
    end;
    try
      if Stage.Pending[I].Rel = GitSetupScript then
        if ProbeLocalFile(GitPath(Stage.Root, GitSetupScript)) = LocalFileMissing then Continue;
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
#ifdef GitFixture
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
      if Pos(Plan.RootDir[I], '&|<>^%!();"') <> 0 then GitUnsafe(Plan.RootDir);
    Stage.FinalDir := AddBackslash(Plan.RootDir) + 'git';
    Temp := ExpandConstant('{tmp}');
    try
      GitPinPath(Temp, '', Locks);
      Stage.ParentID := GitDirectoryID(Plan.RootDir);
#ifdef GitFixture
      Stage.OriginalID := GitEmptyTarget(Stage.FinalDir);
#endif
      Archive := GitDownload;
      if not GitProgress('check', 0, 0) then GitReportCancellation;
#ifdef GitFixture
      GitStageArchive(Archive, Temp, Stage);
#else
      GitUnsafe(Archive);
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
  if not Stage.Ready then GitUnsafe(Relative);
  StringChangeEx(Relative, '\', '/', True);
  for I := 0 to GetArrayLength(Stage.Pending) - 1 do begin
    if Stage.Pending[I].Rel <> Relative then Continue;
    if Stage.Pending[I].IsDir then GitUnsafe(Relative);
    Result := Stage.Pending[I].SourceID;
    Exit;
  end;
  GitUnsafe(Relative);
end;

function PublishPortable(var Stage: TGitStage): Boolean;
begin
  Result := False;
#ifdef GitFixture
  if not Stage.Ready or Stage.Busy or Stage.Committed then Exit;
  try
    if not GitProgress('publish', 0, 0) then GitReportCancellation;
    try
      GitMoveItems(Stage);
      GitPublishPart := 'verify';
      if not VerifyPortable(Stage.FinalDir, False, Stage) then GitUnsafe(Stage.FinalDir);
      GitPublishPart := 'again';
      GitCheckRemainder(Stage);
    finally
      GitMoveEmptyAt := '';
      GitPublishPart := '';
      LeftDiff := '';
      LeftLevel := '';
      LeftCause := '';
      LeftUnits := 0;
      SetArrayLength(LeftBase, 0);
    end;
    // No synthetic Git may commit or reach PATH registration.
    RaiseException('GitFixture: verified publication; rolling back before commit');
  except
    Log('PortableGit publish: ' + GetExceptionMessage);
  end;
#endif
end;
