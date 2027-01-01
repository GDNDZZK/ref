{ Included in [Code] after TPathValue, TPathPlan and TOwnership. }
const
  PathString = 1;                 { REG_SZ }
  PathExpandString = 2;           { REG_EXPAND_SZ }
  PathQueryAccess = $0101;        { KEY_QUERY_VALUE | KEY_WOW64_64KEY }
  PathNotFound = 2;               { ERROR_FILE_NOT_FOUND }
  PathParentNotFound = 3;         { ERROR_PATH_NOT_FOUND }
  PathFixedDrive = 3;             { DRIVE_FIXED }
  PathInvalidAttributes = $FFFFFFFF;
  PathOffline = $1000;
  PathMaxUnits = 32767;           { UTF-16, including NUL }
  PathDirectory = $10;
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

var
  { When CommitPath fails, a pending ownership intent must survive an uncertain write. }
  PathWriteUncertain: Boolean;
#ifdef RefSetupTest
  PathRechecking: Boolean;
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

procedure PathReadError(Status: Integer);
begin
  Log('RefSetup: PathReadVariable win32=' + IntToStr(Status));
  RaiseException('PATH: ' + SysErrorMessage(Status));
end;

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
  if Status = PathNotFound then Exit;
  if Status <> 0 then PathReadError(Status);
  try
    { Query the stored bytes: RegGetValueW can reserve or supply a terminator. }
    Kind := 0;
    DataKind := 0;
    Capacity := 0;
    Bytes := 0;
    Status := PathQuerySize(Handle, Name, 0, Kind, 0, Capacity);
    if Status <> PathNotFound then begin
      if Status <> 0 then PathReadError(Status);
      if (Kind <> PathString) and (Kind <> PathExpandString) then PathInvalid;
      if (Capacity < 2) or (Capacity mod 2 <> 0) then PathInvalid;
      if Capacity > 2 * PathMaxUnits then PathCheckSize(PathMaxUnits);

      SetLength(Buffer, Capacity div 2);
      Bytes := Capacity;
      Status := PathQueryData(Handle, Name, 0, DataKind, Buffer, Bytes);
      if Status <> 0 then PathReadError(Status);
      if (Kind <> DataKind) or (Bytes <> Capacity) then PathInvalid;
      if Length(Buffer) <> Capacity div 2 then PathInvalid;
      if Pos(#0, Buffer) <> Length(Buffer) then PathInvalid;
      Result.Raw := Copy(Buffer, 1, Length(Buffer) - 1);
      Result.Kind := Kind;
      Result.Exists := True;
    end;
  finally
    CloseStatus := PathCloseKey(Handle);
  end;
  if CloseStatus <> 0 then PathReadError(CloseStatus);
end;

function ReadPath(UserScope: Boolean): TPathValue;
begin
  Result := PathReadVariable(UserScope, 'Path');
end;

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
  if (Value.Kind <> PathString) or (Value.Raw = '') then begin
    Result := '%' + Name + '%';
    Exit;
  end;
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
  if Length(Parts) mod 2 = 0 then Exit;
  Units := Length(Parts[0]);
  I := 1;
  while I < Length(Parts) do begin
    Name := Parts[I];
    if (Name = '') or (Pos(';', Name) <> 0) or SameText(Name, 'PATH') then
      Parts[I] := '%' + Name + '%'
    else begin
#ifdef RefSetupTest
      Parts[I] := PathFixtureVariable(Name, UserScope);
#else
      { Setup runs under WOW64; the installed programs are native. }
      if SameText(Name, 'ProgramFiles') then Name := 'ProgramW6432';
      if SameText(Name, 'CommonProgramFiles') then Name := 'CommonProgramW6432';
      Parts[I] := '%' + Name + '%';
#endif
    end;
    Units := Units + Length(Parts[I]) + Length(Parts[I + 1]);
    PathCheckSize(Units);
    I := I + 2;
  end;
  Result := StringJoin('', Parts);
#ifndef RefSetupTest
  Result := PathExpandPersistent(Result, UserScope);
#endif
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

{ Return a normalized local drive directory, or empty to skip unrelated/UNC/unexpanded entries. }
function NormalizeEntry(Entry: String; Expand: Boolean): String;
begin
  Result := '';
  if Expand then Entry := PathExpand(Entry, True);
  Entry := Trim(Entry);
  if (Copy(Entry, 1, 1) = '"') and (Length(Entry) >= 2) and
     (Copy(Entry, Length(Entry), 1) = '"') then
    Entry := Copy(Entry, 2, Length(Entry) - 2);
  if (Entry = '') or (Pos('"', Entry) <> 0) or (Pos(';', Entry) <> 0) or
     (Pos('%', Entry) <> 0) then Exit;
  Entry := PathNormalizeSlashes(Entry);
  if (Length(Entry) < 3) or (Copy(Entry, 2, 2) <> ':\') or
     PathHasInvalidCharacters(Entry, True) then Exit;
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

function PathIsFixedDrive(Dir: String): Boolean;
begin
  Result := False;
  if (Length(Dir) < 3) or (Copy(Dir, 2, 2) <> ':\') then Exit;
  Result := PathDriveType(Copy(Dir, 1, 3)) = PathFixedDrive;
end;

function PathDirPresent(Dir: String): Boolean;
var
  Attributes: Cardinal;
  NativeName: String;
begin
  Result := False;
  if (Dir = '') or PathHasInvalidCharacters(Dir, True) then Exit;
  try
    NativeName := ApplyPathRedirRulesForCurrentProcess(True, Dir);
  except
    Exit;
  end;
  Attributes := PathAttributes(NativeName);
  if Attributes = PathInvalidAttributes then Exit;
  if (Attributes and PathOffline) <> 0 then Exit;
  Result := (Attributes and PathDirectory) <> 0;
end;

function PathFilePresent(FileName: String): Boolean;
var
  Attributes: Cardinal;
  NativeName: String;
begin
  Result := False;
  if (FileName = '') or PathHasInvalidCharacters(FileName, True) or
     (ExtractFileName(FileName) = '') then Exit;
  try
    NativeName := ApplyPathRedirRulesForCurrentProcess(True, FileName);
  except
    Exit;
  end;
  Attributes := PathAttributes(NativeName);
  if Attributes = PathInvalidAttributes then Exit;
  if (Attributes and (PathDirectory or PathOffline)) <> 0 then Exit;
  Result := True;
end;

function PathShadow(Dir, CommandName: String): String;
var
  Extensions: TArrayOfString;
  I: Integer;
  Candidate: String;
begin
  Result := '';
#ifdef RefSetupTest
  if PathFailure('remote') or (PathRechecking and PathFailure('late-remote')) then Exit;
#endif
  if not PathIsFixedDrive(Dir) or not PathDirPresent(Dir) then Exit;
  Extensions := ['.com', '.exe', '.bat', '.cmd', '.ps1'];
  for I := 0 to Length(Extensions) - 1 do begin
    Candidate := AddBackslash(Dir) + CommandName + Extensions[I];
    if PathFilePresent(Candidate) then begin
      Result := Candidate;
      Exit;
    end;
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
    Dir := NormalizeEntry(Entries[I], False);
    if Dir = '' then Continue;
    if PathSame(Dir, Entry) then Exit;
    Shadow := PathShadow(Dir, CommandName);
    if Shadow <> '' then begin
      Log('RefSetup: PathRequest cmd=' + CommandName + ' offset=' + IntToStr(I) +
        ' file=' + ExtractFileName(Shadow));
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
  Normalized: String;
  Parts: TArrayOfString;
  I: Integer;
begin
  Result := False;
  Normalized := NormalizeEntry(Entry, False);
  if Normalized = '' then Exit;
  Parts := StringSplit(Normalized, ['\'], stAll);
  if Length(Parts) <> Length(LongParts) then Exit;
  for I := 0 to Length(Parts) - 1 do
    if not PathSame(Parts[I], LongParts[I]) and not PathSame(Parts[I], ShortParts[I]) then Exit;
  Result := True;
end;

{ Return a raw offset, zero if absent, or -1 for an ambiguous/unverifiable entry.
  Expanded directories can disprove ownership but can never establish it. }
function PathRefOffset(const Current: TPathValue; Expected: String): Integer;
var
  Entries, LongParts, ShortParts: TArrayOfString;
  Buffer: String;
  Size: Cardinal;
  I, Matches: Integer;
begin
  { Only query the verified launcher directory, never a directory from PATH. }
  if Expected <> ExpandConstant('{app}\.ref-setup\bin') then begin
    Log('RefSetup: PathRefOffset unexpected launcher path; keeping PATH unchanged');
    Result := -1;
    Exit;
  end;
  LongParts := StringSplit(Expected, ['\'], stAll);
  SetLength(Buffer, PathMaxUnits);
  Size := PathShortName(Expected, Buffer, PathMaxUnits);
  if (Size = 0) or (Size >= PathMaxUnits) then begin
    Log('RefSetup: PathRefOffset short-name unavailable; keeping PATH unchanged');
    Result := -1;
    Exit;
  end;
  ShortParts := StringSplit(Copy(Buffer, 1, Size), ['\'], stAll);
  if Length(LongParts) <> Length(ShortParts) then begin
    Log('RefSetup: PathRefOffset short-name mismatch; keeping PATH unchanged');
    Result := -1;
    Exit;
  end;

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
  if (Owner.AddedRefPath <> Expected) or (PathCommand(Expected) <> 'ref') then begin
    Log('RefSetup: PlanRefRemoval unexpected path owner; keeping PATH unchanged');
    PathPush(Result.Conflicts, Expected);
    Exit;
  end;

  FoundAt := PathRefOffset(Current, Expected);
  if FoundAt < 0 then begin
    Log('RefSetup: PlanRefRemoval ambiguous PATH entry; keeping PATH unchanged');
    PathPush(Result.Conflicts, Expected);
  end;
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

{ Only register verified, deployed commands. }
procedure PathRequireCommand(Entry: String);
var
  Root, CommandName, Expected: String;
begin
  Root := ExtractFileDir(ExpandConstant('{app}'));
  CommandName := PathCommand(Entry);
  if CommandName = 'ref' then Expected := Root + PathRefSuffix
  else Expected := Root + PathGitSuffix;
  if not PathSame(Entry, Expected) then PathInvalid;
  if not PathFilePresent(Entry + '\' + CommandName + '.exe') then PathInvalid;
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
