{ Included in [Code] after TPathValue, TPathPlan and TOwnership. }
const
  PathString = 1;                 { REG_SZ }
  PathExpandString = 2;           { REG_EXPAND_SZ }
  PathQueryAccess = $0101;        { KEY_QUERY_VALUE | KEY_WOW64_64KEY }
  PathNotFound = 2;               { ERROR_FILE_NOT_FOUND }
  PathParentNotFound = 3;         { ERROR_PATH_NOT_FOUND }
  PathFixedDrive = 3;             { DRIVE_FIXED }
  PathDevicePrefix = '\Device\HarddiskVolume';
  PathDeviceCapacity = 512;
  PathInvalidAttributes = $FFFFFFFF;
  PathOffline = $1000;
  LocalFileUnknown = -1;
  LocalFileMissing = 0;
  LocalFilePresent = 1;
  PathMaxUnits = 32767;           { UTF-16, including NUL }
  PathDirectory = $10;
  PathReparse = $400;
  PathRefSuffix = '\ref\.ref-setup\bin';
  PathGitSuffix = '\git\cmd';
#ifdef RefSetupTest
  PathTestKey = 'Software\GDNDZZK.ref.Test';
  PathUserKey = 'Software\GDNDZZK.ref.Test\Environment';
  PathMachineKey = 'Software\GDNDZZK.ref.Test\Machine';
#else
  PathUserKey = 'Environment';
  PathMachineKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  PathTokenAccess = $000E;        { TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE }
  PathBroadcast = $FFFF;
  PathSettingChange = $001A;
  PathAbortIfHung = $0002;
  PathTimeoutMs = 2000;
#endif
#if defined(RefSetupTest) && defined(GitFixture)
  LeftAccessDenied = 5;
  LeftNotReady = 21;
  LeftSharingViolation = 32;
  LeftLockViolation = 33;
  LeftInvalidParameter = 87;
  LeftInvalidName = 123;
  LeftNameTooLong = 206;
  LeftNotDirectory = 267;
  LeftDeletePending = 303;

type
  TLeftRootUnits = array of Word;
#endif

var
  { When CommitPath fails, a pending ownership intent must survive an uncertain write. }
  PathWriteUncertain: Boolean;
#ifdef RefSetupTest
  PathRechecking: Boolean;
#endif
#if defined(RefSetupTest) && defined(GitFixture)
  LeftBase: TLeftRootUnits;
  LeftUnits: Integer;
  LeftDiff, LeftLevel, LeftCause: String;
#endif
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
  S4Mode, S4Events: Cardinal;
  S4Reading: Boolean;
#endif

function PathOpenKey(Key: HKEY; Subkey: String; Options, Access: Cardinal;
  var Handle: HKEY): Integer;
  external 'RegOpenKeyExW@advapi32.dll stdcall';
function PathCloseKey(Handle: HKEY): Integer;
  external 'RegCloseKey@advapi32.dll stdcall';
function PathQuerySize(Key: HKEY; Name: String; Reserved: NativeInt;
  var Kind: Cardinal; Data: NativeInt; var Bytes: Cardinal): Integer;
  external 'RegQueryValueExW@advapi32.dll stdcall';
function PathQueryData(Key: HKEY; Name: String; Reserved: NativeInt;
  var Kind: Cardinal; Data: String; var Bytes: Cardinal): Integer;
  external 'RegQueryValueExW@advapi32.dll stdcall';
function PathAttributes(FileName: String): Cardinal;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function PathQueryDevice(Device, Buffer: String; Capacity: Cardinal): Cardinal;
  external 'QueryDosDeviceW@kernel32.dll stdcall setuponly';
function PathDriveType(Root: String): Cardinal;
  external 'GetDriveTypeW@kernel32.dll stdcall setuponly';
function PathShortName(LongName, Buffer: String; Capacity: Cardinal): Cardinal;
  external 'GetShortPathNameW@kernel32.dll stdcall uninstallonly';
#ifndef RefSetupTest
function PathCurrentProcess: NativeInt;
  external 'GetCurrentProcess@kernel32.dll stdcall';
function PathOpenToken(Process: NativeInt; Access: Cardinal; var Token: NativeInt): Integer;
  external 'OpenProcessToken@advapi32.dll stdcall';
function PathCloseToken(Token: NativeInt): Integer;
  external 'CloseHandle@kernel32.dll stdcall';
function PathExpandForUser(Token: NativeInt; Source, Buffer: String; Capacity: Cardinal): Integer;
  external 'ExpandEnvironmentStringsForUserW@userenv.dll stdcall';
function PathBroadcastMessage(Window: HWND; Msg: Cardinal; Param: NativeInt;
  Topic: String; Flags, Timeout: Cardinal; var Reply: NativeInt): NativeInt;
  external 'SendMessageTimeoutW@user32.dll stdcall';
#endif

function PathMessage(English, Chinese: String): String;
begin
  if ActiveLanguage = 'zhCN' then Result := Chinese else Result := English;
end;

procedure PathInvalid;
begin
  RaiseException(PathMessage('Cannot safely interpret PATH. Check the entries and try again.',
    '无法安全解析 PATH。请检查各项后重试。'));
end;

procedure PathCheckSize(Units: Integer);
begin
  if Units >= PathMaxUnits then
    RaiseException(PathMessage('PATH is too long. Shorten it and try again.',
      'PATH 过长。请缩短后重试。'));
end;

#if defined(RefSetupTest) && defined(RefSetupPathEdges)
procedure S4Arm;
begin
  S4Reading := False;
  S4Events := 0;
  if not RegQueryDWordValue(HKCU, PathTestKey, 'S4Mode', S4Mode) then S4Mode := 0;
  if S4Mode > 18 then S4Mode := 0;
  if S4Mode <> 0 then
    if RegValueExists(HKCU, PathTestKey, 'S4Events') then S4Events := 8388608;
end;

procedure S4Note(Event: Cardinal);
var
  Classification, Prefix: Cardinal;
  Valid: Boolean;
begin
  if S4Mode = 0 then Exit;
  case S4Mode of
    1, 2: Classification := 4;
    3, 4, 5, 6, 7: Classification := 8;
    8, 10, 11: Classification := 32;
    9: Classification := 16;
    12, 13, 14: Classification := 64;
    15: Classification := 128;
    16: Classification := 256;
    17: Classification := 512;
    18: Classification := 1024;
  else
    Classification := 0;
  end;
  if S4Mode >= 15 then Prefix := 2 else Prefix := 0;
  { Only switch -> classification -> completion, omitting switch for 1..14. }
  if Event = 1 then
    Valid := not S4Reading and (S4Events = Prefix + Classification)
  else if Event = 2 then
    Valid := S4Reading and (Prefix = 2) and (S4Events = 0)
  else
    Valid := S4Reading and (Event = Classification) and (S4Events = Prefix);
  if Valid then S4Events := S4Events or Event else S4Events := 8388608;
  { Never let an observation error stand in for a product exception. }
  try
    if not RegWriteDWordValue(HKCU, PathTestKey, 'S4Events', S4Events) then
      S4Events := 8388608;
  except
    S4Events := 8388608;
  end;
end;

procedure S4BetweenReads;
var
  Changed: Boolean;
begin
  if not S4Reading or (S4Mode < 15) then Exit;
  if S4Events <> 0 then begin
    S4Note(8388608);
    Exit;
  end;
  case S4Mode of
    15: Changed := RegWriteExpandStringValue(HKCU, PathUserKey, 'Path', 'AB');
    16: Changed := RegWriteStringValue(HKCU, PathUserKey, 'Path', 'A');
    17: Changed := RegWriteStringValue(HKCU, PathUserKey, 'Path', 'ABC');
    18: Changed := RegDeleteValue(HKCU, PathUserKey, 'Path');
  else
    Changed := False;
  end;
  if Changed then S4Note(2) else S4Note(8388608);
end;
#endif

function PathReadVariable(UserScope: Boolean; Name: String): TPathValue;
var
  Key, Handle: HKEY;
  Subkey, Buffer: String;
  Kind, DataKind, Capacity, Bytes: Cardinal;
  Status, CloseStatus: Integer;
begin
  Key := HKCU;
  Subkey := PathUserKey;
  if not UserScope then begin
#ifndef RefSetupTest
    Key := HKLM;
#endif
    Subkey := PathMachineKey;
  end;

  Result.Exists := False;
  Result.Kind := 0;
  Result.Raw := '';
  Status := PathOpenKey(Key, Subkey, 0, PathQueryAccess, Handle);
  if Status = PathNotFound then begin
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
    if S4Reading then begin
      if S4Mode = 1 then S4Note(4) else S4Note(8388608);
    end;
#endif
    Exit;
  end;
  if Status <> 0 then RaiseException('PATH: ' + SysErrorMessage(Status));
  try
    { Query the stored bytes: RegGetValueW can reserve or supply a terminator. }
    Kind := 0;
    DataKind := 0;
    Capacity := 0;
    Bytes := 0;
    Status := PathQuerySize(Handle, Name, 0, Kind, 0, Capacity);
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
    if S4Reading and (Status = PathNotFound) then begin
      if S4Mode = 2 then S4Note(4) else S4Note(8388608);
    end;
#endif
    if Status <> PathNotFound then begin
      if Status <> 0 then RaiseException('PATH: ' + SysErrorMessage(Status));
      if (Kind <> PathString) and (Kind <> PathExpandString) then begin
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
        if S4Reading then begin
          if (Kind = 4) and (Capacity = 4) then S4Note(16) else S4Note(8388608);
        end;
#endif
        PathInvalid;
      end;
      if (Capacity < 2) or (Capacity mod 2 <> 0) then begin
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
        if S4Reading then begin
          if (Kind = 1) and (((S4Mode = 10) and (Capacity = 0)) or
            ((S4Mode = 11) and (Capacity = 3))) then S4Note(32) else S4Note(8388608);
        end;
#endif
        PathInvalid;
      end;
      if Capacity > 2 * PathMaxUnits then begin
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
        if S4Reading then begin
          if (S4Mode = 8) and (Kind = 1) and (Capacity = 65536) then
            S4Note(32) else S4Note(8388608);
        end;
#endif
        PathCheckSize(PathMaxUnits);
      end;

      SetLength(Buffer, Capacity div 2);
      Bytes := Capacity;
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
      if S4Reading and (S4Mode >= 15) then begin
        if UserScope and (Name = 'Path') and (Kind = 1) and (Capacity = 6) then
          S4BetweenReads
        else
          S4Note(8388608);
      end;
#endif
      Status := PathQueryData(Handle, Name, 0, DataKind, Buffer, Bytes);
      if Status <> 0 then begin
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
        if S4Reading then begin
          if Status = 234 then S4Note(512)
          else if Status = PathNotFound then S4Note(1024);
        end;
#endif
        RaiseException('PATH: ' + SysErrorMessage(Status));
      end;
      if (Kind <> DataKind) or (Bytes <> Capacity) then begin
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
        if S4Reading then begin
          if (DataKind = 2) and (Bytes = Capacity) then S4Note(128)
          else if (Kind = DataKind) and (Bytes = 4) then S4Note(256);
        end;
#endif
        PathInvalid;
      end;
      if Length(Buffer) <> Capacity div 2 then PathInvalid;
      if Pos(#0, Buffer) <> Length(Buffer) then begin
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
        if S4Reading then S4Note(64);
#endif
        PathInvalid;
      end;
      Result.Raw := Copy(Buffer, 1, Length(Buffer) - 1);
      Result.Kind := Kind;
      Result.Exists := True;
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
      if S4Reading then S4Note(8);
#endif
    end;
  finally
    CloseStatus := PathCloseKey(Handle);
#if defined(RefSetupTest) && defined(RefSetupPathEdges)
    if S4Reading and (CloseStatus <> 0) then S4Note(8388608);
#endif
  end;
  if CloseStatus <> 0 then RaiseException('PATH: ' + SysErrorMessage(CloseStatus));
end;

function ReadPath(UserScope: Boolean): TPathValue;
begin
  Result := PathReadVariable(UserScope, 'Path');
end;

#if defined(RefSetupTest) && defined(RefSetupPathEdges)
function S4ReadProbe: Boolean;
var
  Value: TPathValue;
  Rejected, Matches: Boolean;
begin
  Result := (S4Mode >= 1) and (S4Mode <= 18);
  if not Result then Exit;
  Rejected := False;
  S4Reading := True;
  try
    try
      Value := ReadPath(S4Mode <> 6);
    except
      Rejected := True;
    end;
  finally
    S4Reading := False;
  end;

  Matches := False;
  if Rejected then
    Matches := S4Mode >= 8
  else begin
    case S4Mode of
      1, 2: Matches := not Value.Exists and (Value.Kind = 0) and (Value.Raw = '');
      3: Matches := Value.Exists and (Value.Kind = 1) and (Value.Raw = '');
      4, 6: Matches := Value.Exists and (Value.Kind = 1) and (Value.Raw = 'AB');
      5: Matches := Value.Exists and (Value.Kind = 2) and (Value.Raw = '%TOOLSDIR%');
      7: Matches := Value.Exists and (Value.Kind = 1) and (Value.Raw = StringOfChar('A', 32766));
    end;
  end;
  { S4Note also requires this mode's exact actual classification before completion. }
  if Matches then S4Note(1) else S4Note(8388608);
end;
#endif

#ifdef RefSetupTest
function PathFixtureVariable(Name: String; UserScope: Boolean): String;
var
  Value: TPathValue;
begin
  Value := PathReadVariable(UserScope, Name);
  if UserScope and not Value.Exists then Value := PathReadVariable(False, Name);
  if not Value.Exists and UserScope and SameText(Name, 'LOCALAPPDATA') then begin
    Result := '{#FixtureRoot}';
    Exit;
  end;
  if (Value.Kind <> PathString) or (Value.Raw = '') then PathInvalid;
  Result := Value.Raw;
end;
#else
function PathExpandPersistent(Text: String; UserScope: Boolean): String;
var
  Token: NativeInt;
  Buffer: String;
  Terminator: Integer;
begin
  { NULL selects the system environment; a process token adds the user's profile.
    Never inherit overrides from the shell which launched Setup. }
  Token := 0;
  if UserScope then
    if PathOpenToken(PathCurrentProcess, PathTokenAccess, Token) = 0 then PathInvalid;
  try
    SetLength(Buffer, PathMaxUnits);
    if PathExpandForUser(Token, Text, Buffer, PathMaxUnits) = 0 then PathInvalid;
    Terminator := Pos(#0, Buffer);
    if Terminator <= 1 then PathInvalid;
    Result := Copy(Buffer, 1, Terminator - 1);
  finally
    if Token <> 0 then
      if PathCloseToken(Token) = 0 then PathInvalid;
  end;
end;
#endif

function PathExpand(Text: String; UserScope: Boolean): String;
var
  Parts: TArrayOfString;
  I, Units: Integer;
  Name: String;
begin
  Result := Text;
  if Pos('%', Text) = 0 then Exit;
  Parts := StringSplit(Text, ['%'], stAll);
  if Length(Parts) mod 2 = 0 then PathInvalid;
  Units := Length(Parts[0]);
  I := 1;
  while I < Length(Parts) do begin
    Name := Parts[I];
    if (Name = '') or (Pos(';', Name) <> 0) or SameText(Name, 'PATH') then PathInvalid;
#ifdef RefSetupTest
    Parts[I] := PathFixtureVariable(Name, UserScope);
#else
    { Setup runs under WOW64; the installed programs are native. }
    if SameText(Name, 'ProgramFiles') then Name := 'ProgramW6432';
    if SameText(Name, 'CommonProgramFiles') then Name := 'CommonProgramW6432';
    Parts[I] := '%' + Name + '%';
#endif
    Units := Units + Length(Parts[I]) + Length(Parts[I + 1]);
    PathCheckSize(Units);
    I := I + 2;
  end;
  Result := StringJoin('', Parts);
#ifndef RefSetupTest
  Result := PathExpandPersistent(Result, UserScope);
#endif
  if Pos('%', Result) <> 0 then PathInvalid;
end;

function PathEffective(const Value: TPathValue; UserScope: Boolean): String;
begin
  Result := Value.Raw;
  if Value.Kind = PathExpandString then Result := PathExpand(Result, UserScope);
end;

function PersistentPath(UserPath, MachinePath: TPathValue): String;
var
  UserText: String;
begin
  Result := PathEffective(MachinePath, False);
  UserText := PathEffective(UserPath, True);
  if (Result <> '') and (UserText <> '') then Result := Result + ';';
  Result := Result + UserText;
  PathCheckSize(Length(Result));
end;

function NormalizeEntry(Entry: String; Expand: Boolean): String;
begin
  if Expand then Entry := PathExpand(Entry, True);
  Entry := Trim(Entry);
  if (Copy(Entry, 1, 1) = '"') and (Length(Entry) >= 2) and
     (Copy(Entry, Length(Entry), 1) = '"') then
    Entry := Copy(Entry, 2, Length(Entry) - 2);
  if (Pos('"', Entry) <> 0) or (Pos(';', Entry) <> 0) then PathInvalid;
  Result := '';
  if Entry = '' then Exit;
  { Literal %VAR% roots in REG_SZ cannot denote a persistent absolute path. }
  if (not Expand) and (Copy(Entry, 1, 1) = '%') then Exit;
  Entry := PathNormalizeSlashes(Entry);
  if (Copy(Entry, 2, 2) <> ':\') or PathHasInvalidCharacters(Entry, True) then PathInvalid;
  Result := RemoveBackslashUnlessRoot(Entry);
end;

procedure PathPush(var Items: TArrayOfString; Value: String);
var
  N: Integer;
begin
  N := Length(Items);
  SetArrayLength(Items, N + 1);
  Items[N] := Value;
end;

function PathCommand(Entry: String): String;
var
  I: Integer;
begin
  { PathHasInvalidCharacters rejects C0; also reject DEL and C1 in new entries. }
  for I := 1 to Length(Entry) do
    if (Ord(Entry[I]) >= $7F) and (Ord(Entry[I]) <= $9F) then PathInvalid;
  if (Pos('%', Entry) <> 0) or (Pos('"', Entry) <> 0) or
     (NormalizeEntry(Entry, False) <> Entry) then PathInvalid;
  if PathEndsWith(Entry, PathRefSuffix, True) then Result := 'ref'
  else if PathEndsWith(Entry, PathGitSuffix, True) then Result := 'git'
  else PathInvalid;
end;

#ifdef RefSetupTest
function PathFailure(Mode: String): Boolean;
var
  Fault: String;
begin
  Result := RegQueryStringValue(HKCU, PathTestKey, 'PathFailure', Fault) and (Fault = Mode);
end;
#endif

#if defined(RefSetupTest) && defined(GitFixture)
{ Compare only; never use the snapshot to access the source tree. }
procedure LeftRemember(Value: String);
var
  I: Integer;
begin
  SetArrayLength(LeftBase, Length(Value));
  for I := 1 to Length(Value) do LeftBase[I - 1] := Ord(Value[I]);
end;

procedure LeftObserve(Site, Value: String);
var
  I: Integer;
begin
  if LeftDiff <> 'same' then Exit;
  if Value = '' then begin
    LeftDiff := Site + '-empty';
    Exit;
  end;
  if (LeftUnits > GetArrayLength(LeftBase)) or (Length(Value) <> LeftUnits) then begin
    LeftDiff := Site + '-changed';
    Exit;
  end;
  for I := 1 to LeftUnits do
    if Ord(Value[I]) <> LeftBase[I - 1] then begin
      LeftDiff := Site + '-changed';
      Exit;
    end;
end;

function LeftError(Code: Cardinal): String;
begin
  case Code of
    PathNotFound: Result := 'file';
    PathParentNotFound: Result := 'path';
    LeftAccessDenied: Result := 'denied';
    LeftNotReady: Result := 'not-ready';
    LeftSharingViolation: Result := 'sharing';
    LeftLockViolation: Result := 'lock';
    LeftInvalidParameter: Result := 'parameter';
    LeftInvalidName: Result := 'invalid-name';
    LeftNameTooLong: Result := 'too-long';
    LeftNotDirectory: Result := 'not-directory';
    LeftDeletePending: Result := 'delete-pending';
  else
    Result := 'other';
  end;
end;
#endif

{ Inspect the DOS device namespace before asking the drive or its filesystem.
  Only the first mapping is current. Reject redirectors, SUBST and aliases. }
function PathLocalVolume(Root: String): Boolean;
var
  Device: String;
  I, Terminator: Integer;
begin
  Result := False;
#if defined(RefSetupTest) && defined(GitFixture)
  if LeftDiff <> '' then LeftObserve('volume', Root);
#endif
#ifdef RefSetupTest
  if PathFailure('remote') or (PathRechecking and PathFailure('late-remote')) then begin
#ifdef GitFixture
    if LeftDiff <> '' then LeftCause := 'fixture';
#endif
    Exit;
  end;
#endif
  SetLength(Device, PathDeviceCapacity);
  if PathQueryDevice(Copy(Root, 1, 2), Device, PathDeviceCapacity) = 0 then begin
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then LeftCause := 'query';
#endif
    Exit;
  end;
  Terminator := Pos(#0, Device);
  if Terminator <= Length(PathDevicePrefix) + 1 then begin
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then LeftCause := 'terminator';
#endif
    Exit;
  end;
  if not PathStartsWith(Device, PathDevicePrefix, True) then begin
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then LeftCause := 'prefix';
#endif
    Exit;
  end;
  for I := Length(PathDevicePrefix) + 1 to Terminator - 1 do
    if (Device[I] < '0') or (Device[I] > '9') then begin
#if defined(RefSetupTest) && defined(GitFixture)
      if LeftDiff <> '' then LeftCause := 'digit';
#endif
      Exit;
    end;
  Result := PathDriveType(Root) = PathFixedDrive;
#if defined(RefSetupTest) && defined(GitFixture)
  if (LeftDiff <> '') and not Result then LeftCause := 'drive-type';
#endif
end;

{ GetFileAttributesW reports the link itself only for the final component. }
function PathNodeState(Name: String; Directory: Boolean): Integer;
var
  Attributes, ErrorCode: Cardinal;
  NativeName: String;
begin
  Result := LocalFileUnknown;
#if defined(RefSetupTest) && defined(GitFixture)
  if LeftDiff <> '' then LeftObserve('node', Name);
#endif
  try
    NativeName := ApplyPathRedirRulesForCurrentProcess(True, Name);
  except
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then LeftCause := 'redir';
#endif
    Exit;  { An unrepresentable name is not evidence of absence. }
  end;
  Attributes := PathAttributes(NativeName);
  if Attributes = PathInvalidAttributes then begin
    ErrorCode := DLLGetLastError;
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then LeftCause := LeftError(ErrorCode);
#endif
    if (ErrorCode = PathNotFound) or (ErrorCode = PathParentNotFound) then
      Result := LocalFileMissing;
    Exit;
  end;
  if (Attributes and (PathReparse or PathOffline)) <> 0 then begin
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then begin
      if (Attributes and PathReparse) = 0 then LeftCause := 'offline'
      else if (Attributes and PathOffline) = 0 then LeftCause := 'reparse'
      else LeftCause := 'both';
    end;
#endif
    Exit;
  end;
  if ((Attributes and PathDirectory) <> 0) = Directory then Result := LocalFilePresent;
#if defined(RefSetupTest) && defined(GitFixture)
  if (LeftDiff <> '') and (Result <> LocalFilePresent) then LeftCause := 'type';
#endif
end;

function ProbeLocalDirectory(Dir: String): Integer;
var
  Root: String;
  I: Integer;
begin
  Result := LocalFileUnknown;
#if defined(RefSetupTest) && defined(GitFixture)
  if LeftDiff <> '' then LeftObserve('dir', Dir);
#endif
  if (Copy(Dir, 2, 2) <> ':\') or PathHasInvalidCharacters(Dir, True) or
     (Pos('\\', Dir) <> 0) then begin
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then begin
      LeftLevel := 'input';
      LeftCause := 'format';
    end;
#endif
    Exit;
  end;
  Root := Copy(Dir, 1, 3);
#if defined(RefSetupTest) && defined(GitFixture)
  if LeftDiff <> '' then begin
    LeftUnits := 3;
    LeftLevel := 'volume';
  end;
#endif
  if not PathLocalVolume(Root) then Exit;
#if defined(RefSetupTest) && defined(GitFixture)
  if LeftDiff <> '' then LeftLevel := 'drive';
#endif
  if PathNodeState(Root, True) <> LocalFilePresent then Exit;
  Result := LocalFilePresent;
  Dir := AddBackslash(Dir);
  for I := Length(Root) + 1 to Length(Dir) do begin
    if Dir[I] <> '\' then Continue;
#if defined(RefSetupTest) && defined(GitFixture)
    if LeftDiff <> '' then begin
      LeftUnits := I - 1;
      if I = Length(Dir) then LeftLevel := 'leaf' else LeftLevel := 'parent';
    end;
#endif
    Result := PathNodeState(Copy(Dir, 1, I - 1), True);
    if Result <> LocalFilePresent then Exit;
  end;
end;

function ProbeLocalFile(FileName: String): Integer;
begin
  Result := LocalFileUnknown;
  if PathHasInvalidCharacters(FileName, True) or (ExtractFileName(FileName) = '') then Exit;
  Result := ProbeLocalDirectory(ExtractFileDir(FileName));
  if Result = LocalFilePresent then Result := PathNodeState(FileName, False);
end;

function PathShadow(Dir, CommandName: String): String;
var
  Extensions: TArrayOfString;
  I, State: Integer;
  Candidate: String;
begin
  Extensions := ['.com', '.exe', '.bat', '.cmd', '.ps1'];
  Result := '';
  for I := 0 to Length(Extensions) - 1 do begin
    Candidate := AddBackslash(Dir) + CommandName + Extensions[I];
    State := ProbeLocalFile(Candidate);
    if State = LocalFileMissing then Continue;
    if State = LocalFilePresent then Result := Candidate
    else Result := 'unknown\' + CommandName + '.exe';
    Exit;
  end;
end;

procedure PathRequest(var Plan: TPathPlan; Entry: String);
var
  Entries: TArrayOfString;
  I: Integer;
  Dir, Shadow, CommandName: String;
  Separator: Boolean;
begin
  CommandName := PathCommand(Entry);
  Entries := StringSplit(PersistentPath(Plan.After, Plan.Machine), [';'], stExcludeEmpty);
  for I := 0 to Length(Entries) - 1 do begin
    try
      Dir := NormalizeEntry(Entries[I], False);
    except
      Dir := '';  { An ambiguous segment must block this command, not be skipped. }
    end;
    if PathSame(Dir, Entry) then Exit;
    if Dir = '' then Shadow := 'unknown\' + CommandName + '.exe'
    else Shadow := PathShadow(Dir, CommandName);
    if Shadow <> '' then begin
      PathPush(Plan.Conflicts, Shadow);
      Exit;
    end;
  end;

  Separator := (Plan.After.Raw <> '') and
    (Copy(Plan.After.Raw, Length(Plan.After.Raw), 1) <> ';');
  if CommandName = 'ref' then Plan.AddedSeparator := Separator;
  if Separator then Plan.After.Raw := Plan.After.Raw + ';';
  if not Plan.After.Exists then Plan.After.Kind := PathExpandString;
  Plan.After.Exists := True;
  Plan.After.Raw := Plan.After.Raw + Entry;
  PathCheckSize(Length(Plan.After.Raw));
  PathPush(Plan.Added, Entry);
end;

function PlanPath(UserPath, MachinePath: TPathValue; Requested: TArrayOfString): TPathPlan;
var
  I: Integer;
begin
  Result.Before := UserPath;
  Result.After := UserPath;
  Result.Machine := MachinePath;
  Result.Requested := Requested;
  Result.AddedSeparator := False;
  Result.Removal := False;
  SetArrayLength(Result.Added, 0);
  SetArrayLength(Result.Conflicts, 0);
  for I := 0 to Length(Requested) - 1 do PathRequest(Result, Requested[I]);
  if Length(Result.Added) > 0 then PersistentPath(Result.After, MachinePath);
end;

function PathMatchesRef(Entry: String; const LongParts, ShortParts: TArrayOfString): Boolean;
var
  Parts: TArrayOfString;
  I: Integer;
begin
  Result := False;
  Parts := StringSplit(NormalizeEntry(Entry, False), ['\'], stAll);
  if Length(Parts) <> Length(LongParts) then Exit;
  for I := 0 to Length(Parts) - 1 do
    if not PathSame(Parts[I], LongParts[I]) and not PathSame(Parts[I], ShortParts[I]) then Exit;
  Result := True;
end;

{ Return a raw offset, zero if absent, or -1 for an ambiguous/rewritten entry.
  Expanded directories can disprove ownership but can never establish it. }
function PathRefOffset(const Current: TPathValue; Expected: String): Integer;
var
  Entries, LongParts, ShortParts: TArrayOfString;
  Buffer: String;
  Size: Cardinal;
  I, Matches: Integer;
begin
  { Only query the verified launcher directory, never a directory from PATH. }
  if Expected <> ExpandConstant('{app}\.ref-setup\bin') then PathInvalid;
  SetLength(Buffer, PathMaxUnits);
  Size := PathShortName(Expected, Buffer, PathMaxUnits);
  if (Size = 0) or (Size >= PathMaxUnits) then PathInvalid;
  LongParts := StringSplit(Expected, ['\'], stAll);
  ShortParts := StringSplit(Copy(Buffer, 1, Size), ['\'], stAll);
  if Length(LongParts) <> Length(ShortParts) then PathInvalid;

  Result := Pos(';' + Expected + ';', ';' + Current.Raw + ';');
  Entries := StringSplit(PathEffective(Current, True), [';'], stExcludeEmpty);
  Matches := 0;
  for I := 0 to Length(Entries) - 1 do
    if PathMatchesRef(Entries[I], LongParts, ShortParts) then Inc(Matches);
  if Result = 0 then begin
    if Matches <> 0 then Result := -1;
  end else if Matches <> 1 then Result := -1;
end;

function PlanRefRemoval(Current: TPathValue; const Owner: TOwnership): TPathPlan;
var
  Expected: String;
  FoundAt, Count: Integer;
begin
  Result.Before := Current;
  Result.After := Current;
  Result.Removal := True;
  SetArrayLength(Result.Conflicts, 0);
  if Owner.AddedRefPath = '' then Exit;
  Expected := Owner.AppDir + '\.ref-setup\bin';
  if (Owner.AddedRefPath <> Expected) or (PathCommand(Expected) <> 'ref') then PathInvalid;

  FoundAt := PathRefOffset(Current, Expected);
  if FoundAt < 0 then PathPush(Result.Conflicts, Expected);
  if FoundAt <= 0 then Exit;

  Count := Length(Expected);
  if Owner.AddedSeparator and (FoundAt > 1) then begin
    Dec(FoundAt);
    Inc(Count);
  end else if FoundAt + Count <= Length(Current.Raw) then
    Inc(Count);
  Delete(Result.After.Raw, FoundAt, Count);
  if (Result.After.Raw = '') and not Owner.PathExisted then begin
    Result.After.Exists := False;
    Result.After.Kind := 0;
  end;
end;

#ifdef RefSetupTest
procedure PathInjectRace(Mode: String);
begin
  if not PathFailure(Mode) then Exit;
  if not RegWriteStringValue(HKCU, PathUserKey, 'Path', 'C:\Concurrent') then
    RaiseException('Could not simulate concurrent PATH write.');
end;
#endif

procedure NotifyEnvironment;
#ifndef RefSetupTest
var
  Reply: NativeInt;
#endif
begin
#ifdef RefSetupTest
  if not PathFailure('notify') then Exit;
#else
  if PathBroadcastMessage(PathBroadcast, PathSettingChange, 0, 'Environment',
       PathAbortIfHung, PathTimeoutMs, Reply) <> 0 then Exit;
#endif
  Log('Environment notification failed; sign out and back in.');
  if IsUninstaller then begin
    if UninstallSilent then Exit;
  end else if WizardSilent then Exit;
  SuppressibleMsgBox(PathMessage('Sign out and back in to refresh PATH.',
    '未能通知系统刷新 PATH。请注销并重新登录。'), mbInformation, MB_OK, IDOK);
end;

function PathEqual(const A, B: TPathValue): Boolean;
begin
  Result := (A.Exists = B.Exists) and (A.Kind = B.Kind) and (A.Raw = B.Raw);
end;

function PathWriteUser(const Value: TPathValue): Boolean;
begin
  if not Value.Exists then
    Result := RegDeleteValue(HKCU, PathUserKey, 'Path')
  else if Value.Kind = PathString then
    Result := RegWriteStringValue(HKCU, PathUserKey, 'Path', Value.Raw)
  else if Value.Kind = PathExpandString then
    Result := RegWriteExpandStringValue(HKCU, PathUserKey, 'Path', Value.Raw)
  else Result := False;
end;

function RestorePath(const Plan: TPathPlan): Boolean;
begin
  Result := PathEqual(Plan.Before, Plan.After);
  if Result then Exit;
  try
    if not PathEqual(ReadPath(True), Plan.After) then begin
      Log('PATH changed; refusing to restore an obsolete snapshot.');
      Exit;
    end;
    if not PathWriteUser(Plan.Before) then Exit;
    Result := PathEqual(ReadPath(True), Plan.Before);
    NotifyEnvironment;
  except
    Log('Could not confirm PATH restoration. Check the user PATH manually.');
  end;
end;

{ CheckTargets owns ACLs and root safety. Only register verified, deployed commands. }
procedure PathRequireCommand(Entry: String);
var
  Root, CommandName, Expected: String;
begin
  Root := ExtractFileDir(ExpandConstant('{app}'));
  CommandName := PathCommand(Entry);
  if CommandName = 'ref' then Expected := Root + PathRefSuffix
  else Expected := Root + PathGitSuffix;
  if not PathSame(Entry, Expected) then PathInvalid;
  if ProbeLocalFile(Entry + '\' + CommandName + '.exe') <> LocalFilePresent then PathInvalid;
end;

function PathReady(const Plan: TPathPlan): Boolean;
var
  I: Integer;
  Check: TPathPlan;
begin
  Result := False;
  if Length(Plan.Conflicts) <> 0 then Exit;
  if Plan.Removal then begin
    if PathRefOffset(Plan.Before, ExpandConstant('{app}\.ref-setup\bin')) < 0 then Exit;
  end else begin
    for I := 0 to Length(Plan.Requested) - 1 do PathRequireCommand(Plan.Requested[I]);
#ifdef RefSetupTest
    if PathFailure('late-tools') then
      if not RegWriteStringValue(HKCU, PathMachineKey, 'TOOLSDIR', '{#FixtureRoot}\late-tools') then
        RaiseException('Could not simulate a changed PATH dependency.');
    PathRechecking := True;
    try
#endif
      Check := PlanPath(Plan.Before, Plan.Machine, Plan.Requested);
#ifdef RefSetupTest
    finally
      PathRechecking := False;
    end;
#endif
    if (Length(Check.Conflicts) > 0) or not PathEqual(Check.After, Plan.After) then Exit;
    if not PathEqual(ReadPath(False), Plan.Machine) then Exit;
  end;
  Result := PathEqual(ReadPath(True), Plan.Before);
end;

function CommitPath(const Plan: TPathPlan): Boolean;
var
  Written: Boolean;
begin
  PathWriteUncertain := False;
  if (not Plan.Removal) and (Length(Plan.Requested) = 0) then begin
    Result := PathEqual(Plan.Before, Plan.After);
    Exit;
  end;
  Result := False;
  Written := False;
  try
#ifdef RefSetupTest
    PathInjectRace('race');
#endif
    { Optimistic recheck, not a cross-process compare-and-swap. }
    if not PathReady(Plan) then begin
      Log('PATH or command precedence changed; registration stopped. Check PATH manually.');
      Exit;
    end;
    if PathEqual(Plan.Before, Plan.After) then begin
      Result := True;
      Exit;
    end;
#ifdef RefSetupTest
    if PathFailure('write') then Exit;
#endif
    PathWriteUncertain := True;
    Written := PathWriteUser(Plan.After);
    if not Written then begin
      PathWriteUncertain := not PathEqual(ReadPath(True), Plan.Before);
      Exit;
    end;
#ifdef RefSetupTest
    PathInjectRace('uncertain');
#endif
    Result := PathEqual(ReadPath(True), Plan.After);
#ifdef RefSetupTest
    if PathFailure('verify') then Result := False;
#endif
  except
    Log('Could not verify PATH registration.');
    Result := False;
  end;
  if Result then PathWriteUncertain := False
  else if Written then begin
    PathWriteUncertain := not RestorePath(Plan);
    if PathWriteUncertain then Log('Could not restore PATH. Check the user PATH manually.');
  end;
end;
