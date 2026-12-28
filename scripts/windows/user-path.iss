{ Included in [Code] after TPathValue, TPathPlan and TOwnership. }
const
  PathString = 1;                 { REG_SZ }
  PathExpandString = 2;           { REG_EXPAND_SZ }
  PathQueryFlags = $10010006;     { NOEXPAND | WOW6464KEY | REG_SZ | REG_EXPAND_SZ }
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
  PathBroadcast = $FFFF;
  PathSettingChange = $001A;
  PathAbortIfHung = $0002;
  PathTimeoutMs = 2000;
#endif

var
  { When CommitPath fails, a pending ownership intent must survive an uncertain write. }
  PathWriteUncertain: Boolean;
#ifdef RefSetupTest
  PathRechecking: Boolean;
#endif

function PathQuerySize(Key: HKEY; Subkey, Name: String; Flags: Cardinal;
  var Kind: Cardinal; Data: NativeInt; var Bytes: Cardinal): Integer;
  external 'RegGetValueW@advapi32.dll stdcall';
function PathQueryData(Key: HKEY; Subkey, Name: String; Flags: Cardinal;
  var Kind: Cardinal; Data: String; var Bytes: Cardinal): Integer;
  external 'RegGetValueW@advapi32.dll stdcall';
function PathAttributes(FileName: String): Cardinal;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function PathQueryDevice(Device, Buffer: String; Capacity: Cardinal): Cardinal;
  external 'QueryDosDeviceW@kernel32.dll stdcall setuponly';
function PathDriveType(Root: String): Cardinal;
  external 'GetDriveTypeW@kernel32.dll stdcall setuponly';
#ifndef RefSetupTest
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

function ReadPath(UserScope: Boolean): TPathValue;
var
  Key: HKEY;
  Subkey, Buffer: String;
  Kind, Bytes, Capacity: Cardinal;
  Status: Integer;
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
  Status := PathQuerySize(Key, Subkey, 'Path', PathQueryFlags, Kind, 0, Bytes);
  if Status = PathNotFound then Exit;
  if Status <> 0 then RaiseException('PATH: ' + SysErrorMessage(Status));
  if (Bytes < 2) or (Bytes mod 2 <> 0) then PathInvalid;
  PathCheckSize((Bytes div 2) - 1);

  Capacity := Bytes;
  SetLength(Buffer, Capacity div 2);
  Status := PathQueryData(Key, Subkey, 'Path', PathQueryFlags, Result.Kind, Buffer, Bytes);
  if Status <> 0 then RaiseException('PATH: ' + SysErrorMessage(Status));
  if (Kind <> Result.Kind) or (Bytes <> Capacity) then PathInvalid;
  if (Kind <> PathString) and (Kind <> PathExpandString) then PathInvalid;
  if Pos(#0, Buffer) <> Length(Buffer) then PathInvalid;
  Result.Raw := Copy(Buffer, 1, Length(Buffer) - 1);
  Result.Exists := True;
end;

{ Expand comparison copies only. Never substitute the installer's merged %PATH%. }
function PathExpand(Text: String): String;
var
  Parts: TArrayOfString;
  I, ExpandedUnits: Integer;
  Name, Value: String;
begin
  Result := Text;
  if Pos('%', Text) = 0 then Exit;
  Parts := StringSplit(Text, ['%'], stAll);
  if Length(Parts) mod 2 = 0 then PathInvalid;
  ExpandedUnits := Length(Parts[0]);
  I := 1;
  while I < Length(Parts) do begin
    Name := Parts[I];
    if (Name = '') or (Pos(';', Name) <> 0) or SameText(Name, 'PATH') then PathInvalid;
    { Setup runs under WOW64; the installed programs are native. }
    if SameText(Name, 'ProgramFiles') then Name := 'ProgramW6432';
    if SameText(Name, 'CommonProgramFiles') then Name := 'CommonProgramW6432';
    Value := GetEnv(Name);
    if Value = '' then PathInvalid;
    ExpandedUnits := ExpandedUnits + Length(Value) + Length(Parts[I + 1]);
    PathCheckSize(ExpandedUnits);
    Parts[I] := Value;
    I := I + 2;
  end;
  Result := StringJoin('', Parts);
end;

function PathEffective(const Value: TPathValue): String;
begin
  Result := Value.Raw;
  if Value.Kind = PathExpandString then Result := PathExpand(Result);
end;

function PersistentPath(UserPath, MachinePath: TPathValue): String;
var
  UserText: String;
begin
  Result := PathEffective(MachinePath);
  UserText := PathEffective(UserPath);
  if (Result <> '') and (UserText <> '') then Result := Result + ';';
  Result := Result + UserText;
  PathCheckSize(Length(Result));
end;

function NormalizeEntry(Entry: String; Expand: Boolean): String;
begin
  if Expand then Entry := PathExpand(Entry);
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

{ Inspect the DOS device namespace before asking the drive or its filesystem.
  Only the first mapping is current. Reject redirectors, SUBST and aliases. }
function PathLocalVolume(Root: String): Boolean;
var
  Device: String;
  I, Terminator: Integer;
begin
  Result := False;
#ifdef RefSetupTest
  if PathFailure('remote') or (PathRechecking and PathFailure('late-remote')) then Exit;
#endif
  SetLength(Device, PathDeviceCapacity);
  if PathQueryDevice(Copy(Root, 1, 2), Device, PathDeviceCapacity) = 0 then Exit;
  Terminator := Pos(#0, Device);
  if Terminator <= Length(PathDevicePrefix) + 1 then Exit;
  if not PathStartsWith(Device, PathDevicePrefix, True) then Exit;
  for I := Length(PathDevicePrefix) + 1 to Terminator - 1 do
    if (Device[I] < '0') or (Device[I] > '9') then Exit;
  Result := PathDriveType(Root) = PathFixedDrive;
end;

{ GetFileAttributesW reports the link itself only for the final component. }
function PathNodeState(Name: String; Directory: Boolean): Integer;
var
  Attributes, ErrorCode: Cardinal;
  NativeName: String;
begin
  Result := LocalFileUnknown;
  try
    NativeName := ApplyPathRedirRulesForCurrentProcess(True, Name);
  except
    Exit;  { An unrepresentable name is not evidence of absence. }
  end;
  Attributes := PathAttributes(NativeName);
  if Attributes = PathInvalidAttributes then begin
    ErrorCode := DLLGetLastError;
    if (ErrorCode = PathNotFound) or (ErrorCode = PathParentNotFound) then
      Result := LocalFileMissing;
    Exit;
  end;
  if (Attributes and (PathReparse or PathOffline)) <> 0 then Exit;
  if ((Attributes and PathDirectory) <> 0) = Directory then Result := LocalFilePresent;
end;

function ProbeLocalDirectory(Dir: String): Integer;
var
  Root: String;
  I: Integer;
begin
  Result := LocalFileUnknown;
  if (Copy(Dir, 2, 2) <> ':\') or PathHasInvalidCharacters(Dir, True) or
     (Pos('\\', Dir) <> 0) then Exit;
  Root := Copy(Dir, 1, 3);
  if not PathLocalVolume(Root) then Exit;
  if PathNodeState(Root, True) <> LocalFilePresent then Exit;
  Result := LocalFilePresent;
  Dir := AddBackslash(Dir);
  for I := Length(Root) + 1 to Length(Dir) do begin
    if Dir[I] <> '\' then Continue;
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

function PathEntryMatches(Entry, Expected: String; Expand: Boolean): Boolean;
var
  Parts: TArrayOfString;
  I: Integer;
begin
  { A variable may denote several directories but never conveys ownership. }
  if Expand then Entry := PathExpand(Entry);
  Parts := StringSplit(Entry, [';'], stExcludeEmpty);
  Result := False;
  for I := 0 to Length(Parts) - 1 do
    if PathSame(NormalizeEntry(Parts[I], False), Expected) then begin
      Result := True;
      Exit;
    end;
end;

function PlanRefRemoval(Current: TPathValue; const Owner: TOwnership): TPathPlan;
var
  Entries: TArrayOfString;
  Expected: String;
  I, Offset, FoundAt, Count: Integer;
begin
  Result.Before := Current;
  Result.After := Current;
  Result.Removal := True;
  SetArrayLength(Result.Conflicts, 0);
  if Owner.AddedRefPath = '' then Exit;
  Expected := Owner.AppDir + '\.ref-setup\bin';
  if (Owner.AddedRefPath <> Expected) or (PathCommand(Expected) <> 'ref') then PathInvalid;

  { Locate in the raw string. A second equivalent spelling makes ownership ambiguous. }
  Entries := StringSplit(Current.Raw, [';'], stAll);
  Offset := 1;
  FoundAt := 0;
  for I := 0 to Length(Entries) - 1 do begin
    if PathEntryMatches(Entries[I], Expected, Current.Kind = PathExpandString) then begin
      if (FoundAt <> 0) or (Entries[I] <> Expected) then begin
        PathPush(Result.Conflicts, Expected);
        Exit;
      end;
      FoundAt := Offset;
    end;
    Offset := Offset + Length(Entries[I]) + 1;
  end;
  if FoundAt = 0 then Exit;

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
  if not Plan.Removal then begin
    for I := 0 to Length(Plan.Requested) - 1 do PathRequireCommand(Plan.Requested[I]);
#ifdef RefSetupTest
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
