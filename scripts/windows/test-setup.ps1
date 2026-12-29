#Requires -Version 7.4
# Only for disposable GitHub-hosted Windows runners. Never run Setup under the runner's HKCU.
[CmdletBinding()]
param(
    [string] $Setup,
    [Parameter(Mandatory)]
    [ValidateSet('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc', IgnoreCase=$false)]
    [string] $Target,
    [Parameter(Mandatory)][ValidatePattern('\ARefTest-[0-9]+\z')][string] $FixtureRoot,
    [switch] $RealArchive,
    [switch] $EvidenceOnly,
    [string] $TestSid,
    [ValidatePattern('\A[0-9a-f]{40}\z')][string] $Commit
)

$script:fixtureStage = 'bootstrap'
$script:fixtureStages = 'bootstrap|prepare|parse|binding|security|identity|root|exact|launcher|manifest|compile|preflight|git|ownership|handoff|removal|final'
$script:isccFormat = 'Fixture error stage=compile tool=ISCC class={0} exit={1} file={2} line={3}'
$script:isccWarningFormat = $script:isccFormat + ' profile={4}'
$script:isccProfiles = 'offline|path-edges|bad-report|hash|cancel|control|start-minus|start-plus|bad-offset|bad-size|bad-slice|slice-cancel|init|post|publish|extract-cancel|extract|before-bind|bad-tree|before-init|after-init|before-move|after-move|undo|shortcuts'
$script:isccLocation = 'exit=(none|-?[0-9]{1,10}) file=(unknown|ref\.iss|user-path\.iss|portable-git\.iss) line=([0-9]{1,6})'
$script:isccFrame = 'Fixture error stage=compile tool=ISCC ' +
    'class=(start-failed|read-failed|timeout|stop-failed|empty|unrecognized|option|identifier|type|syntax|directive|compiler) ' +
    $script:isccLocation
$script:isccWarningFrame = 'Fixture error stage=compile tool=ISCC ' +
    'class=(warning|warning-hint|warning-unused) ' + $script:isccLocation + ' profile=(' + $script:isccProfiles + ')'
$script:gitOutcomeFormat = 'Fixture error stage=git case={0} expected={1} actual={2}'
$script:gitLogFormat = 'Fixture error stage=git case={0} verified={1} timeout={2} publish={3} rollback={4}'
$script:gitControlPhases = 'select|stage|source|slice|reopen|root|extract|progress|progress-none|progress-zero|progress-end|progress-both|progress-nomax|progress-nomax-zero|progress-nomax-end|progress-nomax-both|progress-range|bind|digest|scripts|verify|init|post|release|bind-info|bind-attributes|bind-links|bind-pin-open|bind-pin-id|bind-dir-stream|bind-file-stream|bind-dir-data|bind-stream-name|bind-stream-next|bind-stream-end|bind-return|bind-fold-call|bind-long-find|bind-long-read|bind-long-compare|bind-long-mismatch|bind-component|bind-tail|bind-chars|bind-reserved|bind-device|bind-name|bind-reparse|bind-list-limit|bind-fold|bind-duplicate|bind-add|bind-first|bind-next|bind-size|bind-high|bind-grow|bind-sort|bind-shift|bind-store|bind-list|bind-rel|bind-rel-limit|bind-item-limit|bind-path|bind-open|bind-record|bind-debit|bind-hash|bind-pin|bind-array|bind-count'
$script:gitPublishPhases = & {
    $access = 'attributes|links|pin-type|pin-id|pin-probe|dir-stream|stream-name|stream-next|long-name'
    $names = 'component|tail|control-char|reserved|device|port|reparse|list-limit|duplicate'
    $empty = 'empty-stat|nonempty'
    $size = 'size-high|size-budget'
    $tree = "$access|$names|$size|rel-limit|item-limit"
    $inventory = "$tree|record-rel|record-id|record-type|record-links|record-size|record-hash|record-stamp|inventory-count"
    $parents = 'root-id|parent-index|parent-id|parent-type'

    $diff = '(?:same|(?:global|caller|stage|tree|pin|dir)-(?:empty|changed))'
    $volume = 'volume-(?:fixture|query|terminator|prefix|digit|drive-type)'
    $node = 'redir|denied|not-ready|sharing|lock|parameter|invalid-name|too-long|not-directory|delete-pending|other|reparse|offline|both|type'
    $nodes = "missing-(?:parent|leaf)-(?:file|path)|unknown-(?:drive-(?:file|path|$node)|(?:parent|leaf)-(?:$node))"
    $leftProbe = "left-pin-probe-(?:$diff-unknown-input-format|" +
        'caller-empty-unknown-input-format-(?:before-loop|after-dir|after-file|loop-exit|before-global|after-global|unseen)|' +
        "(?:$diff|volume-(?:empty|changed))-unknown-$volume|" +
        "(?:$diff|(?:volume|node)-(?:empty|changed))-(?:$nodes))"

    'pub-(?:' +
        "prepare-(?:$inventory|$empty|original-id|root-create|root-recheck)|" +
        "mkdir-(?:$access|$names|$empty|$parents|dir-create|dir-recheck)|" +
        "move-(?:$access|$size|$parents|seek|rename-length|file-type|file-id|file-stamp|file-links|file-size|file-hash)|" +
        "$leftProbe|" +
        "(?:left|again)-(?:$tree|left-short|left-type|left-rel|left-id|left-extra)|" +
        "final-(?:$inventory)|" +
        "verify-(?:$inventory|required|post-bat|post-index|post-type|post-size|post-hash))"
}
$script:gitPrepCases = 'init:none|post:none|extract-cancel:(?:none|source)|extract:source|' +
    'before-bind:(?:hidden|empty|post|bat|missing|content|stream|hardlink|junction)|' +
    'bad-tree:none|before-init:(?:replace|case-source|source)|after-init:dll'
$script:gitMoveCases = 'publish:none|before-move:(?:source|target)|' +
    'after-move:(?:source|target|moved|case-source)'
$script:gitVerifiedCases = 'control:none|undo:(?:source|target|moved|case-target)'
$script:gitUnverifiedCases = "$script:gitPrepCases|$script:gitMoveCases"
$script:gitOutcomeFrame = 'Fixture error stage=git case=(?:' +
    "(?<case>$script:gitPrepCases) expected=(?<expected>7) actual=(?<actual>0|20|21|inno-other|other)|" +
    "(?<case>$script:gitVerifiedCases|$script:gitMoveCases) expected=(?<expected>20) actual=(?<actual>0|7|21|inno-other|other)|" +
    "(?<case>control:none) expected=(?<expected>20) actual=(?<actual>7) phase=(?<phase>$script:gitControlPhases)|" +
    "(?:(?<case>$script:gitVerifiedCases) verified=(?<verified>0) timeout=(?<timeout>0)|" +
    "(?<case>$script:gitUnverifiedCases) verified=(?<verified>1) timeout=(?<timeout>0)|" +
    "(?<case>$script:gitVerifiedCases|$script:gitUnverifiedCases) verified=(?<verified>[01]) timeout=(?<timeout>1)) " +
    'publish=(?<publish>select|bound|absent|unsafe|partial|timeout|other) rollback=(?<rollback>outer|both|file|dir|notice|none)|' +
    '(?<case>control:none) verified=(?<verified>0) timeout=(?<timeout>0) publish=(?<publish>unsafe) ' +
    "rollback=(?<rollback>outer|both|file|dir|notice|none) phase=(?<phase>$script:gitPublishPhases))"
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$testKey = 'Software\GDNDZZK.ref.Test'
$uninstall = 'Software\Microsoft\Windows\CurrentVersion\Uninstall'
$silent = '/VERYSILENT', '/SP-', '/SUPPRESSMSGBOXES', '/NORESTART'
$anyFailure = -1
$mode = if ($EvidenceOnly) { 'evidence' } else { 'offline' }
if ($Setup -or [bool]$RealArchive -ne [bool]$EvidenceOnly) {
    throw 'Only offline fixtures and read-only evidence collection are authorized'
}

function Format-GitOutcome([hashtable] $Fields) {
    if ($Fields.ContainsKey('publish') -and $Fields['publish']) {
        $frame = $script:gitLogFormat -f $Fields['case'], $Fields['verified'], $Fields['timeout'], $Fields['publish'], $Fields['rollback']
    } else {
        $frame = $script:gitOutcomeFormat -f $Fields['case'], $Fields['expected'], $Fields['actual']
    }
    if ($Fields.ContainsKey('phase') -and $Fields['phase']) { $frame += ' phase=' + $Fields['phase'] }
    return $frame
}

function Wait-Result($Process, [int] $Seconds) {
    if (-not $Process.WaitForExit($Seconds * 1000)) {
        $Process.Kill($true)
        throw "Timeout: $($Process.StartInfo.FileName)"
    }
    return $Process.ExitCode
}

function New-Probe([string] $Directory) {
    # The Ctrl+C test allocates its own console; never signal the runner's console.
    @'
#[used]
#[unsafe(link_section=".refver")]
static STAMP: [u8; include_bytes!("stamp").len()] = *include_bytes!("stamp");
use std::{env, io::{self, Read}, process::{self, Command}};

#[link(name="kernel32")]
unsafe extern "system" {
    fn FreeConsole() -> i32;
    fn AllocConsole() -> i32;
    fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
    fn GetConsoleProcessList(ids: *mut u32, len: u32) -> u32;
    fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
}
extern "system" fn ctrl(event: u32) -> i32 {
    if event <= 1 { process::exit(49 + event as i32); }
    0
}
extern "system" fn ignore(_: u32) -> i32 { 1 }
fn main() {
    std::hint::black_box(&STAMP);
    match env::args().nth(1).as_deref() {
        Some("console") => unsafe {
            FreeConsole();
            assert_ne!(AllocConsole(), 0);
            assert_ne!(SetConsoleCtrlHandler(Some(ignore), 1), 0);
            let mode = env::args().nth(3).unwrap();
            if mode == "inherited" { assert_ne!(SetConsoleCtrlHandler(None, 1), 0); }
            let status = Command::new(env::args_os().nth(2).unwrap())
                .env("PROBE_CONSOLE", process::id().to_string()).args(["interrupt", &mode]).status().unwrap();
            process::exit(status.code().unwrap());
        },
        Some("interrupt") => unsafe {
            let owner: u32 = env::var("PROBE_CONSOLE").unwrap().parse().unwrap();
            let mut ids = [0; 3];
            assert_eq!(GetConsoleProcessList(ids.as_mut_ptr(), 3), 3);
            assert!(ids.contains(&owner) && ids.contains(&process::id()));
            assert_ne!(SetConsoleCtrlHandler(Some(ctrl), 1), 0);
            let event = u32::from(env::args().nth(2).unwrap() == "break");
            assert_ne!(GenerateConsoleCtrlEvent(event, 0), 0);
            std::thread::sleep(std::time::Duration::from_secs(5));
            panic!("ignored console event");
        },
        Some("lock") => {
            use std::os::windows::fs::OpenOptionsExt;
            let lock = env::current_exe().unwrap().parent().unwrap().join(".ref-setup/run.lock");
            for _ in 0..50 {
                if std::fs::File::options().read(true).share_mode(0).open(&lock).is_ok() { return; }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("launcher held run.lock while waiting");
        },
        Some("preflight") => println!("REFMAINT1 cmd=preflight code=0"),
        Some("--version") => println!("v{}", STAMP[20] as char),
        _ => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text).unwrap();
            print!("{}\0{}\0{}", env::current_dir().unwrap().display(), text,
                   env::args().skip(1).collect::<Vec<_>>().join("\0"));
            eprint!("probe");
            process::exit(0x81234567u32 as i32);
        }
    }
}
'@ | Set-Content -LiteralPath "$Directory\probe.rs" -Encoding utf8NoBOM
    $stamp = [byte[]]::new(176)
    [Text.Encoding]::ASCII.GetBytes('REFVER01').CopyTo($stamp, 0)
    foreach ($offset in 8, 10, 12, 14) { $stamp[$offset] = 1 }
    [Text.Encoding]::ASCII.GetBytes($Target).CopyTo($stamp, 144)
    foreach ($version in 1, 2, 3) {
        [Text.Encoding]::ASCII.GetBytes("0.0.$version").CopyTo($stamp, 16)
        [IO.File]::WriteAllBytes("$Directory\stamp", $stamp)
        rustc --edition=2024 --target $Target "$Directory\probe.rs" -o "$Directory\probe$version.exe"
        if ($LASTEXITCODE -ne 0) { throw 'Probe compilation failed' }
    }
}

function New-GateProbe([string] $Directory, [string] $Build, [string] $Triple) {
    cmake -S gui/tests/install_gate -B $Build -G Ninja -DCMAKE_BUILD_TYPE=Release "-DREF_GUI_RUST_TARGET=$Triple"
    if ($LASTEXITCODE -ne 0) { throw 'GUI gate configuration failed' }
    cmake --build $Build --target tst_install_gate
    if ($LASTEXITCODE -ne 0) { throw 'GUI gate compilation failed' }

    . "$PSScriptRoot\build-setup.ps1" -LoadFunctions
    Assert-Machine "$Build\tst_install_gate.exe" $Triple
    Copy-Item -LiteralPath "$Build\tst_install_gate.exe" -Destination "$Directory\gui.exe"
    $crt = New-Item -Type Directory "$Directory\crt"
    foreach ($dll in Get-ChildItem -LiteralPath "$Build\crt" -Filter '*.dll' -File) {
        Assert-Machine $dll.FullName $Triple
        Copy-Item -LiteralPath $dll.FullName -Destination $crt.FullName
    }
    if (!(Test-Path -LiteralPath "$Directory\crt\vcruntime140.dll" -PathType Leaf)) { throw 'Missing VC runtime' }
}

function Assert-ArchiveTool([string] $Path) {
    # https://api.github.com/repos/ip7z/7zip/releases/assets/458364144
    $sha256 = '56b8cc9f4971cef253644fafe54063ed7fdca551d4dee0f8c6baa81b855acd72'
    if ((Get-Item -LiteralPath $Path).Length -ne 602112 -or (Get-FileHash -LiteralPath $Path).Hash -ne $sha256) {
        throw 'Unexpected 7zr 26.02 binary'
    }
}

function New-TestInputs([string] $Directory, [string] $Root) {
    $scripts = New-Item -Type Directory "$Directory\scripts\windows"
    Copy-Item -LiteralPath $PSCommandPath -Destination $scripts.FullName
    $tool = Join-Path $scripts.FullName '7zr.exe'
    Invoke-WebRequest 'https://github.com/ip7z/7zip/releases/download/26.02/7zr.exe' -OutFile $tool
    Assert-ArchiveTool $tool
    if ($EvidenceOnly) {
        Copy-Item -LiteralPath "$PSScriptRoot\read-portable-evidence.ps1" -Destination $scripts.FullName
        return
    }
    & {
        param($Triple)
        . "$PSScriptRoot\build-setup.ps1" -LoadFunctions
        Assert-RustToolchain $Triple
    } $Target
    $build = (New-Item -Type Directory "$env:RUNNER_TEMP\fixture-target").FullName
    $flag = 'CARGO_TARGET_' + $Target.Replace('-', '_').ToUpperInvariant() + '_RUSTFLAGS'
    $env:REF_SETUP_FIXTURE_ROOT = $Root
    Set-Item "Env:$flag" '--cfg ref_setup_fixture'
    try {
        cargo build --locked --release --target $Target --target-dir $build -p ref-win-install `
            --features maint-cli --bin ref-maint
        if ($LASTEXITCODE -ne 0) { throw 'Fixture maintenance build failed' }
        Copy-Item -LiteralPath "$build\$Target\release\ref-maint.exe" -Destination $Directory
        $messages = cargo test --locked --release --target $Target --target-dir $build -p ref-win-install `
            --features maint-cli --lib --test ownership --bin ref-maint --no-run --message-format=json
        if ($LASTEXITCODE -ne 0) { throw 'Fixture test compilation failed' }
        $messages += cargo test --locked --release --target $Target --target-dir $build -p ref-server `
            --lib --no-run --message-format=json
        if ($LASTEXITCODE -ne 0) { throw 'Fixture server test compilation failed' }
        $tests = $messages | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
            $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable
        }
        foreach ($name in 'ownership', 'ref_win_install', 'ref_server', 'ref-maint') {
            $harness = @($tests | Where-Object { $_.target.name -ceq $name })
            if ($harness.Count -ne 1) { throw "Expected one $name test binary" }
            $output = if ($name -ceq 'ref-maint') { 'maint-tests' } else { $name }
            [IO.File]::Copy($harness[0].executable, "$Directory\$output.exe")
        }
        New-GateProbe $Directory "$build\gate" $Target
    } finally {
        Remove-Item Env:REF_SETUP_FIXTURE_ROOT
        Remove-Item "Env:$flag"
        Remove-Item -LiteralPath $build -Force -Recurse
    }
    Copy-Item -LiteralPath "$env:RUNNER_TEMP\launcher\ref.exe" -Destination $Directory
    Copy-Item -LiteralPath "$env:RUNNER_TEMP\inno" -Destination $Directory -Recurse
    Copy-Item -Path "$PSScriptRoot\*.iss" -Destination $scripts.FullName
    Copy-Item -LiteralPath "$PSScriptRoot\build-setup.ps1" -Destination $scripts.FullName
    New-Item -Type Directory "$Directory\assets\app" | Out-Null
    Copy-Item -LiteralPath "$PSScriptRoot\..\..\assets\app\ref.ico" -Destination "$Directory\assets\app"
    New-Probe $Directory
    if ($RealArchive) {
        Copy-Item -LiteralPath $Setup -Destination $Directory
        $archive = $Setup.Replace('ref-setup-', 'ref-all-') -replace '\.exe$', '.zip'
        Copy-Item -LiteralPath $archive -Destination $Directory
        Set-Content -LiteralPath "$Directory\version" -Value $env:DISPLAY_VERSION -NoNewline
    }
}

function Remove-TestProfile([string] $Sid) {
    for ($i = 0; $i -lt 30; $i++) {
        $profile = Get-CimInstance Win32_UserProfile -Filter "SID='$Sid'"
        if (-not $profile) { return }
        if ($profile.Special) { throw 'Refusing to remove a special profile' }
        if (-not $profile.Loaded) {
            Remove-CimInstance -InputObject $profile
            return
        }
        Start-Sleep -Seconds 1
    }
    throw 'Disposable profile still loaded'
}

function Assert-DirectoryChain([string] $Path) {
    $volume = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($Path))
    if ($volume.DriveType -ne 'Fixed' -or $volume.DriveFormat -cne 'NTFS') { throw 'Local NTFS required' }
    $trusted = @([Security.Principal.WindowsIdentity]::GetCurrent().User.Value, 'S-1-5-18', 'S-1-5-32-544',
        'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    $sidType = [Security.Principal.SecurityIdentifier]
    for ($dir = [IO.DirectoryInfo]::new($Path); $dir; $dir = $dir.Parent) {
        if (!$dir.Exists -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unsafe directory' }
        if ($dir.Parent) {
            $names = $dir.Parent.GetDirectories($dir.Name)
            if ($names.Length -ne 1 -or !$names[0].Name.Equals($dir.Name)) { throw 'Non-canonical directory' }
        }
        $acl = Get-Acl -LiteralPath $dir.FullName
        if ($acl.GetOwner($sidType).Value -notin $trusted) { throw 'Untrusted directory owner' }
        # An ancestor may allow creating siblings, never replacing this directory.
        $unsafe = [Security.AccessControl.FileSystemRights]'Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership'
        foreach ($rule in $acl.GetAccessRules($true, $true, $sidType)) {
            if ($rule.AccessControlType -ne 'Allow' -or $rule.IdentityReference.Value -in $trusted -or
                ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly)) { continue }
            if ($rule.FileSystemRights -band $unsafe) { throw 'Writable ancestor' }
        }
    }
}

function New-PrivateDirectory([string] $Path, [string] $Sid, [switch] $ReadOnly) {
    Assert-DirectoryChain ([IO.Path]::GetDirectoryName($Path))
    $rights = if ($ReadOnly) { 'FRFX' } else { 'FA' }
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;$rights;;;$Sid)", 'Access')
    $dir = [IO.DirectoryInfo]::new($Path)
    [Fixture.FileIdentity]::CreatePrivate($Path, $acl.GetSecurityDescriptorBinaryForm())
    $id = Get-TestFileId $Path
    $actual = Get-Acl -LiteralPath $Path
    if (!$actual.AreAccessRulesProtected -or
        $actual.GetSecurityDescriptorSddlForm('Access') -cne $acl.GetSecurityDescriptorSddlForm('Access')) {
        throw 'Unexpected private directory permissions'
    }
    Assert-DirectoryChain $Path
    if ($id -cne (Get-TestFileId $Path)) { throw 'Replaced private directory' }
    return $dir.FullName
}

function Complete-Suite([hashtable] $Evidence) {
    $completion = @{ mode = $mode; target = $Target; commit = $Commit; complete = $true }
    if ($EvidenceOnly) { $completion.evidence = $Evidence }
    $completion | ConvertTo-Json -Compress -Depth 12
}

function Select-EvidenceFields([hashtable] $Data, [string] $Section) {
    $schema = @{
        evidence = 'target status assetID asset sourceSHA256 sourceBytes signature sliceSHA256 slice toolVersion toolSHA256 physicalSize solid method blocks blockMapSHA256 encryptedEntries rawNameFidelity coderTopology basicCompatibility entryCount fileCount maxRelativeLength unpackedBytes treeSHA256 unicodeVectorSHA256 reviewFiles runtimeBefore scriptReview initialization'
        signature = 'status policy publisher certificateSHA256 timestampUTC timestampAuthority timestampCertificateSHA256 offset bytes'
        slice = 'start nextOffset nextSize nextStart end bytes headerHex magic version startCRC32 nextCRC32 encodedHeader tailBytes zeroPadding sha256 config'
        config = 'offset bytes runProgram'
        blocks = 'block method bytes files'
        reviewFiles = 'path bytes sha256'
        runtimeBefore = 'prefix nativeGitSHA256 markerPresent markerSHA256 dllCount dllInventorySHA256'
    }
    $keys = $schema[$Section].Split(' ')
    if ($Data.psbase.Count -ne $keys.Length) { throw 'Wrong evidence shape' }
    $clean = @{}
    foreach ($key in $keys) {
        if ($key -cnotin $Data.psbase.Keys) { throw 'Missing evidence field' }
        $value = $Data[$key]
        if ($key -in 'blocks', 'reviewFiles') {
            if ($value -isnot [array] -or !$value.Length) { throw 'Empty evidence array' }
            $value = @(foreach ($item in $value) { Select-EvidenceFields $item $key })
        } elseif ($schema.ContainsKey($key)) {
            $value = Select-EvidenceFields $value $key
        } elseif ($key -eq 'markerSHA256' -and $null -eq $value) {
            if ($Data.markerPresent) { throw 'Missing marker digest' }
        } elseif ($key -match 'SHA256$') {
            if ($value -isnot [string] -or $value -cnotmatch '\A[0-9a-f]{64}\z') { throw 'Invalid digest' }
        } elseif ($key -eq 'encryptedEntries') {
            if (($value -isnot [long] -and $value -isnot [int]) -or $value -ne 0) { throw 'Unexpected encryption' }
        } elseif ($key -eq 'timestampUTC' -and $value -is [datetime]) {
            $value = $value.ToUniversalTime().ToString('O')
        } elseif ($key -eq 'path') {
            if ($value -isnot [string] -or $value -cnotmatch '\A(?:post-install\.bat|README\.portable|etc/package-versions\.txt|etc/post-install/[A-Za-z0-9_.-]+\.post)\z') {
                throw 'Unexpected review path'
            }
        } elseif ($key -in 'encodedHeader','markerPresent') {
            if ($value -isnot [bool]) { throw 'Invalid evidence bit' }
        } elseif ($key -in 'target','status','policy','asset','toolVersion','publisher','timestampAuthority','timestampUTC',
                'solid','method','rawNameFidelity','coderTopology','basicCompatibility','scriptReview','initialization',
                'headerHex','magic','version','startCRC32','nextCRC32','runProgram','prefix') {
            if ($value -isnot [string] -or $value -cnotmatch '\A[^\p{C}\\/]{1,1024}\z' -or $value.Contains('::')) {
                throw 'Unsafe evidence text'
            }
        } elseif (($value -isnot [long] -and $value -isnot [int]) -or $value -lt 0) {
            throw 'Unexpected evidence number'
        }
        $clean[$key] = $value
    }
    return $clean
}

function Assert-EvidenceIdentity([hashtable] $Report) {
    $arm = $Target.StartsWith('aarch64')
    $hash = if ($arm) { '6f417e0941afd7fb2db81ffea2984bb77b8df23e595cb183bc38fb3b6d43e30e' }
            else { '61c3b2828a05e801c8b0f70abfd6df3d8af8c25dfd117d96aadb28f6f326f391' }
    $size = if ($arm) { 66947504 } else { 69576064 }
    $id = if ($arm) { 813862789 } else { 813861383 }
    $name = if ($arm) { 'arm64' } else { '64-bit' }
    $slice = $Report.slice
    if (!$Target.Equals($Report.target) -or $Report.status -cne 'Unverified' -or $Report.assetID -ne $id -or
        $Report.asset -cne "PortableGit-2.56.1.2-$name.7z.exe" -or $Report.sourceSHA256 -cne $hash -or
        $Report.sourceBytes -ne $size -or $Report.signature.status -cne 'Valid' -or
        $Report.toolVersion -cne '26.02' -or
        $Report.toolSHA256 -cne '56b8cc9f4971cef253644fafe54063ed7fdca551d4dee0f8c6baa81b855acd72') {
        throw 'Unexpected evidence identity'
    }
    if ($slice.sha256 -cne $Report.sliceSHA256 -or $slice.headerHex -cnotmatch '\A377abcaf271c[0-9a-f]{52}\z' -or
        $slice.bytes -ne $Report.physicalSize -or $slice.bytes -ne (32 + $slice.nextOffset + $slice.nextSize) -or
        $slice.end -ne ($slice.start + $slice.bytes) -or ($slice.end + $slice.tailBytes) -ne $size) {
        throw 'Inconsistent observed slice'
    }
    foreach ($status in $Report.rawNameFidelity,$Report.coderTopology,$Report.basicCompatibility,
             $Report.scriptReview,$Report.initialization,$Report.signature.policy) {
        if ($status -cne 'Unverified') { throw 'Evidence is not approval' }
    }
}

function Show-Completion([string] $Text) {
    if ($Text -cnotmatch '\A\{[^\r\n]+\}\r?\n\z' -or $Text.Length -gt 256KB) { throw 'Expected one completion' }
    try {
        [Fixture.FileIdentity]::CheckJson($Text)
        $report = ConvertFrom-Json -InputObject $Text -AsHashtable -Depth 12
        foreach ($key in $report.psbase.Keys) {
            if ($key -cnotin 'mode','target','commit','complete','evidence') { throw 'Unexpected completion key' }
        }
        if ($report.psbase.Count -ne (4 + [int][bool]$EvidenceOnly) -or $report.complete -isnot [bool] -or !$report.complete -or
            !$mode.Equals($report.mode) -or !$Target.Equals($report.target) -or !$env:GITHUB_SHA.Equals($report.commit)) {
            throw 'Mismatched completion'
        }
        $clean = @{ mode = $mode; target = $Target; commit = $env:GITHUB_SHA; complete = $true }
        if ($EvidenceOnly) {
            $clean.evidence = Select-EvidenceFields $report.evidence evidence
            Assert-EvidenceIdentity $clean.evidence
        }
    } catch { throw 'Invalid isolated completion report' }
    Write-Host ($clean | ConvertTo-Json -Compress -Depth 12)
}

function Invoke-DisposableUser {
    if ($env:HOSTED -cne 'github-hosted' -or $env:GITHUB_ACTIONS -cne 'true' -or
        $env:RUNNER_OS -cne 'Windows' -or -not [Environment]::Is64BitProcess) {
        throw 'Requires a disposable GitHub-hosted Windows runner'
    }
    Initialize-FixtureNative
    $name = 'refCI' + [guid]::NewGuid().ToString('N').Substring(0, 12)
    if ($env:GITHUB_SHA -cnotmatch '\A[0-9a-f]{40}\z') { throw 'Missing source commit' }
    $inputs = $null
    $secret = ConvertTo-SecureString (('Aa3!' + [guid]::NewGuid().ToString('N'))) -AsPlainText -Force
    try {
        $account = New-LocalUser -Name $name -Password $secret
        try {
            $sid = $account.Sid.Value
            $inputs = New-PrivateDirectory "$env:ProgramData\$name" $sid -ReadOnly
            $inputsID = Get-TestFileId $inputs
            $users = Get-LocalGroup -SID 'S-1-5-32-545'
            if (-not (Get-LocalGroupMember -Group $users | Where-Object { $_.Sid.Value -eq $sid })) {
                Add-LocalGroupMember -Group $users -Member $account
            }
            # No inherited runner environment: CreateProcessWithLogonW loads the new profile.
            $start = [Diagnostics.ProcessStartInfo]::new("$PSHOME\pwsh.exe")
            $start.UserName = $name
            $start.Password = $secret
            $start.Domain = $env:COMPUTERNAME
            $start.LoadUserProfile = $true
            $start.WorkingDirectory = $inputs
            $start.RedirectStandardOutput = $true
            $start.RedirectStandardError = $true
            $start.StandardOutputEncoding = [Text.Encoding]::UTF8
            $start.StandardErrorEncoding = [Text.Encoding]::UTF8
            # Ask Windows for this profile's location instead of predicting C:\Users\<name>.
            $start.ArgumentList.Add('-NoProfile')
            $start.ArgumentList.Add('-NonInteractive')
            $start.ArgumentList.Add('-Command')
            $start.ArgumentList.Add('[Environment]::GetFolderPath("LocalApplicationData")')
            $query = [Diagnostics.Process]::Start($start)
            $profilePath = [Fixture.FileIdentity]::ReadBounded($query, $query.StandardOutput.BaseStream, 4096)
            $errors = [Fixture.FileIdentity]::ReadBounded($query, $query.StandardError.BaseStream, 1024)
            $drain = [TimeSpan]::FromSeconds(10)
            if ((Wait-Result $query 60) -ne 0 -or $errors.WaitAsync($drain).GetAwaiter().GetResult()) {
                throw 'Cannot load disposable profile'
            }
            $local = $profilePath.WaitAsync($drain).GetAwaiter().GetResult().Trim()
            if (-not [IO.Path]::IsPathFullyQualified($local) -or $local -eq $env:LOCALAPPDATA) {
                throw 'No independent LocalAppData for fixture'
            }
            New-TestInputs $inputs (Join-Path $local $FixtureRoot)
            $parameters = @{ Target = $Target; FixtureRoot = $FixtureRoot; TestSid = $sid; Commit = $env:GITHUB_SHA }
            if ($EvidenceOnly) {
                $parameters.RealArchive = $true
                $parameters.EvidenceOnly = $true
            }
            # A script's own trap cannot report load or parameter-binding errors. Keep the
            # bootstrap fixed: pass only Base64 JSON data, never interpolate arguments as code.
            $data = @{ root = $inputs; params = $parameters } | ConvertTo-Json -Compress
            $encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($data))
            $entry = @'
$ErrorActionPreference = 'Stop'
try {
    $d = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('DATA')) | ConvertFrom-Json -AsHashtable
    $p = $d.params
    & ($d.root + '\scripts\windows\test-setup.ps1') @p
    if (!$?) { exit 1 }
} catch {
    $stage = switch ($_.CategoryInfo.Category) {
        ParserError { 'parse' }
        InvalidArgument { 'binding' }
        MetadataError { 'binding' }
        SecurityError { 'security' }
        default { 'prepare' }
    }
    [Console]::Out.WriteLine('Fixture error stage=' + $stage + ' line=0')
    exit 1
}
'@
            # CreateProcessWithLogonW limits the command line to 1024 characters.
            $entry = $entry -replace '(?m)^ +', ''
            $start.ArgumentList.Clear()
            foreach ($arg in '-NoProfile', '-NonInteractive', '-Command', $entry.Replace('DATA', $encoded)) {
                $start.ArgumentList.Add($arg)
            }
            try { $child = [Diagnostics.Process]::Start($start) }
            catch { throw "Isolated $mode failed: start-failed" }
            $result = $null
            try {
                $stdout = [Fixture.FileIdentity]::ReadBounded($child, $child.StandardOutput.BaseStream, 256KB)
                $stderr = [Fixture.FileIdentity]::ReadBounded($child, $child.StandardError.BaseStream, 4096)
                if (!$child.WaitForExit(3600 * 1000)) { throw [TimeoutException]::new() }
                $result = $child.ExitCode
                $text = $stdout.WaitAsync($drain).GetAwaiter().GetResult()
                $err = $stderr.WaitAsync($drain).GetAwaiter().GetResult()
            } catch {
                $kind = if ($_.Exception.GetBaseException() -is [TimeoutException]) { 'timeout' } else { 'read-failed' }
                if ($null -eq $result) {
                    try { if (!$child.HasExited) { $child.Kill($true) } }
                    catch { throw "Isolated $mode failed: stop-failed" }
                    throw "Isolated $mode failed: $kind"
                }
                throw "Isolated $mode failed ($result): $kind"
            } finally { $child.Dispose() }
            # On failure, stdout carries just the trap frame, independently of native stderr.
            if ($result -ne 0) {
                $noise = if ($err) { 'nonempty' } else { 'empty' }
                if (!$EvidenceOnly -and $text -cmatch "\A$script:isccFrame\r?\n\z") {
                    throw ($script:isccFormat -f $Matches[1], $Matches[2], $Matches[3], $Matches[4])
                }
                if (!$EvidenceOnly -and $text -cmatch "\A$script:isccWarningFrame\r?\n\z") {
                    throw ($script:isccWarningFormat -f $Matches[1], $Matches[2], $Matches[3], $Matches[4], $Matches[5])
                }
                if (!$EvidenceOnly -and $result -eq 1 -and $text -cmatch "\A$script:gitOutcomeFrame\r?\n\z") {
                    $frame = Format-GitOutcome $Matches
                    throw "$frame (stderr=$noise)"
                }
                if ($text -cmatch "\AFixture error stage=($script:fixtureStages) line=([0-9]{1,6})\r?\n\z") {
                    throw "Fixture error stage=$($Matches[1]) line=$($Matches[2]) (stderr=$noise)"
                }
                if ($EvidenceOnly -and !$err -and $text.Length -le 4096 -and
                    $text -cmatch '\AReview candidate: observed S=([0-9]+)\r?\n\z') {
                    throw "Review candidate: observed S=$($Matches[1])"
                }
                $kind = if ($text) { 'unrecognized' } else { 'empty' }
                throw "Isolated $mode failed ($result): stdout=$kind stderr=$noise"
            }
            if ($err) { throw "Isolated $mode failed ($result): unexpected stderr" }
            Show-Completion $text
        } finally {
            try { Remove-TestProfile $account.Sid.Value } finally { Remove-LocalUser -SID $account.Sid }
        }
    } finally {
        $secret.Dispose()
        if ($inputs) {
            Assert-DirectoryChain $inputs
            if ($inputsID -cne (Get-TestFileId $inputs)) { throw 'Refusing to clean replaced inputs' }
            Remove-Item -LiteralPath $inputs -Recurse -Force
        }
    }
}

function Start-SetupCase([string] $Exe, [string[]] $Arguments) {
    $start = [Diagnostics.ProcessStartInfo]::new($Exe)
    $start.WorkingDirectory = $root
    foreach ($arg in $Arguments) { $start.ArgumentList.Add($arg) }
    return [Diagnostics.Process]::Start($start)
}

function Invoke-SetupCase([string] $Exe, [string[]] $Arguments, [int] $Expected) {
    $code = Wait-Result (Start-SetupCase $Exe $Arguments) 240
    if ($Expected -eq $anyFailure) {
        if ($code -gt 0 -and $code -lt 10) { return }
        throw "Expected an Inno refusal, got $code"
    }
    if ($code -ne $Expected) { throw "$Exe exited $code; expected $Expected" }
}

function Invoke-Probe([string] $Exe, [string[]] $Arguments, [int] $Expected, [string] $Diagnostic, [int] $Seconds = 30) {
    $start = [Diagnostics.ProcessStartInfo]::new($Exe)
    $start.WorkingDirectory = $root
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    $start.StandardErrorEncoding = [Text.Encoding]::UTF8
    foreach ($arg in $Arguments) { $start.ArgumentList.Add($arg) }
    $child = [Diagnostics.Process]::Start($start)
    $stdout = $child.StandardOutput.ReadToEndAsync()
    $stderr = $child.StandardError.ReadToEndAsync()
    if ($Expected -eq 0x81234567) { $child.StandardInput.Write('pipe') }
    $child.StandardInput.Close()
    if ((Wait-Result $child $Seconds) -ne $Expected) { throw "Unexpected exit from $Exe ($($child.ExitCode))" }
    $output = $stdout.GetAwaiter().GetResult()
    $err = $stderr.GetAwaiter().GetResult()
    if ([IO.Path]::GetFileName($Exe) -eq 'ref-maint.exe') {
        $verb = [regex]::Escape($Arguments[0])
        $frame = "\AREFMAINT1 cmd=$verb code=$Expected field=[a-z]+ id=(-|[0-9a-f]{32}) created=([01]) " +
                 'added=[01] existed=[01] sep=[01] desktop=[01] menu=[01] kept=[0-9]+ pending=[01] os=[0-9]+\r?\n\z'
        if ($err -or $output.Length -gt 512 -or $output -cnotmatch $frame) { throw 'Invalid maintenance framing' }
        if ($Arguments[0] -ceq 'preflight') {
            if ($Matches[1] -cne '-' -or $Matches[2] -cne '0') { throw 'Unexpected preflight binding' }
        } else {
            $key = if ($RealArchive) { $productionKey } else { $fixtureKey }
            $id = (Get-ItemProperty -LiteralPath $key).RefInstallId
            if ($Matches[1] -cne $id -or $id -ceq ('0' * 32)) { throw 'Missing or changed helper binding' }
        }
        if ($Expected -ne 0 -and $output -cnotmatch ' added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=') {
            throw 'Unexpected authorization in failure report'
        }
    }
    if ($Expected -eq 127 -and ($output -or !$err -or $err.Contains('private-argument'))) {
        throw 'Incorrect launcher diagnostics'
    }
    if ($Diagnostic -and !$err.Contains($Diagnostic)) { throw 'Missing launcher diagnostic' }
    if ($Expected -eq 0x81234567 -and $err -cne 'probe') { throw 'Wrong child stderr' }
    return $output
}

function Test-Launcher {
    $app = "$root\launcher\ref"
    $bin = (New-Item -Type Directory "$app\.ref-setup\bin").FullName
    $exe = "$bin\ref.exe"
    $lock = "$app\.ref-setup\run.lock"
    Copy-Item "$inputs\ref.exe" $exe
    Copy-Item "$inputs\probe1.exe" "$app\ref-server.exe"
    Copy-Item "$inputs\probe1.exe" "$app\ref.exe"
    Invoke-Probe $exe private-argument 127 | Out-Null
    [IO.File]::WriteAllText($lock, '')
    $argv = 'two words', '', '"quoted"', '中文', 'a b\', '&!%PATH%', '>a', '<b', '|', ''
    $actual = Invoke-Probe $exe $argv 0x81234567
    $expected = (@($root, 'pipe') + $argv) -join "`0"
    if (![string]::Equals($actual, $expected, [StringComparison]::Ordinal)) { throw 'argv, cwd or streams changed' }
    Invoke-Probe $exe lock 0 | Out-Null
    Invoke-SetupCase "$inputs\probe1.exe" @('console', $exe, 'ctrl') 49
    Invoke-SetupCase "$inputs\probe1.exe" @('console', $exe, 'inherited') 49
    Invoke-SetupCase "$inputs\probe1.exe" @('console', $exe, 'break') 50
    foreach ($n in 1, 2) {
        Copy-Item "$inputs\probe$n.exe" "$app\ref.exe" -Force
        if ((Invoke-Probe $exe '--version' 0).Trim() -cne "v$n") { throw 'Launcher ran stale TUI' }
    }
    $held = [IO.File]::Open($lock, 'Open', 'Read', 'None')
    try { Invoke-Probe $exe private-argument 127 'busy' | Out-Null } finally { $held.Dispose() }
    Remove-Item "$app\ref.exe"
    Invoke-Probe $exe private-argument 127 'missing' | Out-Null
    $broken = [Diagnostics.ProcessStartInfo]::new($exe)
    $broken.RedirectStandardError = $true
    $child = [Diagnostics.Process]::Start($broken)
    $child.StandardError.Close()
    if ((Wait-Result $child 10) -ne 127) { throw 'Broken stderr changed failure code' }
    New-Item -Type HardLink -Path "$app\ref.exe" -Target $exe | Out-Null
    Invoke-Probe $exe private-argument 127 | Out-Null
    Remove-Item "$app\ref.exe"
    Copy-Item "$inputs\probe1.exe" "$app\ref.exe"
    New-Item -Type Junction -Path "$root\alias" -Target "$root\launcher" | Out-Null
    Invoke-Probe "$root\alias\ref\.ref-setup\bin\ref.exe" private-argument 127 | Out-Null
    Remove-Item "$root\alias"
}

function New-FixtureArchive([int] $Version) {
    $base = "$root\ref-all-v0.0.$Version-$Target"
    New-Item -Type Directory $base | Out-Null
    foreach ($name in 'ref.exe', 'ref-server.exe', 'ref-web.exe') { Copy-Item "$inputs\probe$Version.exe" "$base\$name" }
    Copy-Item "$inputs\gui.exe" "$base\ref-gui.exe"
    Copy-Item -Path "$inputs\crt\*.dll" -Destination $base
    foreach ($name in 'README.md', 'README.zh-CN.md', 'LICENSE', 'docs\中文 file.md', 'Qt6Core.dll',
             'Qt6Quick.dll', 'plugins\platforms\qwindows.dll', 'KF6SyntaxHighlighting.dll',
             'qml\org\kde\syntaxhighlighting\qmldir', 'qml\QtQuick\Controls\Basic\qmldir', 'qml\QtQuick\Dialogs\qmldir') {
        New-Item -Type File -Force -Path "$base\$name" -Value $name | Out-Null
    }
    if ($Version -eq 2) { [IO.File]::WriteAllText("$base\docs\new.txt", 'new') }
    [IO.Compression.ZipFile]::CreateFromDirectory($base, "$base.zip", 'Optimal', $true)
    return "$base.zip"
}

function Get-FixtureDefines([string] $Triple) {
    . "$PSScriptRoot\build-setup.ps1" -LoadFunctions
    $stage = (New-Item -Type Directory "$root\manifest").FullName
    Assert-Compiler "$inputs\inno\ISCC.exe"
    Assert-BasicExtraction $PSScriptRoot $Triple
    Get-PayloadDefines "$inputs\ref-maint.exe" $fixtureArchive "$stage\package.json" $Triple 'v0.0.1' '0.0.1' "$inputs\ref.exe" fixture
}

function Read-PortableEvidence([string] $Target, [string] $Work) {
    if (!$EvidenceOnly -or !$RealArchive -or $Setup) { throw 'Expected read-only archive inspection' }
    $evidence = & "$PSScriptRoot\read-portable-evidence.ps1" -Target $Target -Work $Work
    if ($evidence -isnot [hashtable] -or $evidence.target -cne $Target -or $evidence.status -cne 'Unverified') {
        throw 'Invalid evidence report'
    }
    foreach ($field in 'sourceSHA256', 'sliceSHA256', 'treeSHA256') {
        if ($evidence[$field] -cnotmatch '\A[0-9a-f]{64}\z') { throw 'Missing evidence digest' }
    }
    return $evidence
}

function Get-ByteDigest([byte[]] $Bytes) {
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant()
}

function New-GitArchive {
    $runtime = if ($Target.StartsWith('aarch64')) { 'clangarm64' } else { 'ucrt64' }
    $source = (New-Item -Type Directory "$root\source").FullName
    $records = [Collections.Generic.SortedDictionary[string,string]]::new([StringComparer]::Ordinal)
    $total = 0L
    $docBytes = 512KB + 20
    foreach ($rel in 'cmd/git.exe', 'bin/bash.exe', 'usr/bin/bash.exe', 'git-bash.exe', 'LICENSE.txt',
             "$runtime/bin/git.exe", 'post-install.bat', 'etc/post-install/fixture.post', 'docs/中文.txt', 'docs/filler') {
        $text = "fixture:$rel"
        if ($rel -ceq 'docs/filler') {
            $text = 'x' * $docBytes
        } elseif ($rel -ceq 'docs/中文.txt') {
            $text += 'x' * ($docBytes - [Text.Encoding]::UTF8.GetByteCount($text))
        }
        $bytes = [Text.Encoding]::UTF8.GetBytes($text)
        $path = [IO.Path]::Combine($source, $rel)
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
        [IO.File]::WriteAllBytes($path, $bytes)
        $records.Add($rel, "F|$rel|$($bytes.Length)|$(Get-ByteDigest $bytes)")
        $total += $bytes.Length
        while ($rel.Contains('/')) {
            $rel = $rel.Substring(0, $rel.LastIndexOf('/'))
            $records[$rel] = "D|$rel"
        }
    }
    if ($records.Count -ne 19) { throw 'Wrong synthetic inventory' }
    $payload = "$root\synthetic.7z"
    Push-Location -LiteralPath $source
    try {
        & "$PSScriptRoot\7zr.exe" a -t7z -mx=0 -mhc=off $payload '*' | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Could not encode fixed synthetic input' }
    } finally { Pop-Location }
    $slice = [IO.File]::ReadAllBytes($payload)
    $offset = [BitConverter]::ToUInt64($slice, 12)
    $size = [BitConverter]::ToUInt64($slice, 20)
    if ($slice.Length -le 1MB -or $slice.Length % 1MB -eq 0 -or $offset + $size + 32 -ne $slice.Length) {
        throw 'Unexpected synthetic 7z bounds'
    }
    $prefix = [byte[]]::new(96)
    [Array]::Copy($slice, 0, $prefix, 8, 8)
    $suffix = [Text.Encoding]::ASCII.GetBytes('tail')
    $pack = [byte[]]::new($prefix.Length + $slice.Length + $suffix.Length)
    $prefix.CopyTo($pack, 0)
    $slice.CopyTo($pack, $prefix.Length)
    $suffix.CopyTo($pack, $pack.Length - $suffix.Length)
    [IO.File]::WriteAllBytes("$root\git-fixture.bin", $pack)
    $whole = Get-ByteDigest $pack
    $digest = Get-ByteDigest $slice
    $manifest = "GIT1|$Target|$whole|$digest`n" + ($records.Values -join "`n") + "`n"
    $defines = @{
        SHA256 = $whole; Bytes = $pack.Length; Start = $prefix.Length; NextOffset = $offset; NextSize = $size
        HeaderHex = [Convert]::ToHexString($slice, 0, 32).ToLowerInvariant(); SliceSHA256 = $digest
        TreeSHA256 = Get-ByteDigest ([Text.Encoding]::Unicode.GetBytes($manifest))
        EntryCount = $records.Count; UnpackedBytes = $total
    }
    return @{ records = $records; defines = $defines; bytes = $pack }
}

function Get-GitDefines([string] $Case) {
    $values = $synthetic.defines.Clone()
    '/DGitFixture=1'
    switch -CaseSensitive ($Case) {
        'control' { }
        'start-minus' { $values.Start-- }
        'start-plus' { $values.Start++ }
        'bad-slice' { $values.SliceSHA256 = '0' * 64 }
        'bad-tree' { '/DGitBarrier=before-bind'; $values.TreeSHA256 = '0' * 64 }
        'bad-offset' { $values.NextOffset = $values.Bytes }
        'bad-size' { $values.NextSize = 0 }
        'post' { '/DGitBarrier=after-init'; '/DGitFailure=post' }
        'extract-cancel' { '/DGitBarrier=extract'; '/DGitFailure=extract-cancel' }
        'publish' { '/DGitBarrier=after-move'; '/DGitFailure=publish' }
        'init' { '/DGitBarrier=before-init'; '/DGitFailure=init' }
        'slice-cancel' { '/DGitFailure=slice-cancel' }
        { $_ -cin 'extract','before-bind','before-init','after-init','before-move','after-move','undo' } {
            "/DGitBarrier=$Case"
        }
        default { throw 'Unknown synthetic Setup profile' }
    }
    foreach ($key in $values.Keys) { "/DFixtureGit$key=$($values[$key])" }
}

function Get-IsccDiagnostic([string] $Text) {
    # ISCC 7.1.1 can append an unlocated error after the original compiler error.
    # Validate the entire JSONL stream before using any location. Never forward messages.
    $unknown = @{ Kind = 'unrecognized'; File = 'unknown'; Line = 0 }
    if ($Text -cnotmatch '\A(?:\{[^\r\n]+\}\r?\n)+\z') { return $unknown }
    $first = $null
    try {
        foreach ($row in $Text -split '\r?\n') {
            if (!$row) { continue }
            [Fixture.FileIdentity]::CheckJson($row)
            $item = ConvertFrom-Json -InputObject $row -AsHashtable -Depth 2
            foreach ($key in $item.psbase.Keys) {
                if ($key -cnotin 'severity','filename','line','message') { return $unknown }
            }
            if ($item['severity'] -isnot [string] -or $item.severity -cnotin 'warning','error' -or
                $item['message'] -isnot [string] -or
                ($item.ContainsKey('filename') -and $item.filename -isnot [string]) -or
                ($item.ContainsKey('line') -and (($item.line -isnot [long] -and $item.line -isnot [int]) -or
                    $item.line -lt 1 -or $item.line -gt 999999))) { return $unknown }
            if (!$first -or ($first.severity -ceq 'warning' -and $item.severity -ceq 'error')) { $first = $item }
        }
        $file = 'unknown'
        foreach ($name in 'ref.iss', 'user-path.iss', 'portable-git.iss') {
            if ([string]::Equals($first['filename'], $name, [StringComparison]::OrdinalIgnoreCase) -or
                [string]::Equals($first['filename'], "$PSScriptRoot\$name", [StringComparison]::OrdinalIgnoreCase)) {
                $file = $name
                break
            }
        }
        $line = if ($file -ne 'unknown' -and $first.ContainsKey('line')) { $first.line } else { 0 }
        $kind = if ($first.severity -ceq 'warning') {
                if ($first.message -cmatch '[\x00\r\n]') { 'warning' }
                elseif ($first.message -cmatch '(?:\A|: )\[Hint\] Variable ''[A-Za-z_][A-Za-z0-9_]{0,127}'' never used\z') { 'warning-unused' }
                elseif ($first.message -cmatch '(?:\A|: )\[Hint\] [A-Za-z][A-Za-z0-9 _.,''()"-]{0,255}\z') { 'warning-hint' }
                else { 'warning' }
            }
            elseif ($first.message -match '\A(?:Invalid|Unknown) option:') { 'option' }
            elseif ($first.message -match '\b(?:Unknown|Undeclared) identifier\b') { 'identifier' }
            elseif ($first.message -match '\b(?:Type mismatch|Incompatible types|Unknown type)\b') { 'type' }
            elseif ($first.message -match '\b(?:Syntax error|expected)\b') { 'syntax' }
            elseif ($first.message -match '\bdirective\b') { 'directive' }
            else { 'compiler' }
        return @{ Kind = $kind; File = $file; Line = $line }
    } catch { return $unknown }
}

function New-Fixture([string] $Case) {
    $out = (New-Item -Type Directory "$root\build-$Case").FullName
    $defines = $common + @('/DRefSetupTest=1', "/DFixtureRoot=$root")
    if ($Case -eq 'bad-report') {
        $defines = @($defines | Where-Object { !$_.StartsWith('/DMaint=') }) + "/DMaint=$inputs\probe1.exe"
    }
    if ($Case -eq 'shortcuts') { $defines += '/DRefSetupShortcuts=1' }
    if ($Case -eq 'path-edges') { $defines += '/DRefSetupPathEdges=1' }
    if ($Case -in 'hash', 'cancel') { $defines += "/DGitFailure=$Case" }
    if ($Case -notin 'offline', 'path-edges', 'bad-report', 'shortcuts', 'hash', 'cancel') {
        if ($RealArchive) { throw 'Real PortableGit execution is not authorized' }
        $defines += @(Get-GitDefines $Case)
    }
    $start = [Diagnostics.ProcessStartInfo]::new("$inputs\inno\ISCC.exe")
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $PWD.ProviderPath
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.ArgumentList.Add('--messages-jsonl')
    foreach ($arg in $defines) { $start.ArgumentList.Add($arg) }
    $start.ArgumentList.Add("/O$out")
    $start.ArgumentList.Add("$PSScriptRoot\ref.iss")
    $run = $null
    $code = 'none'
    $failure = 'start-failed'
    try {
        $run = [Diagnostics.Process]::Start($start)
        $failure = 'read-failed'
        $stdout = [Fixture.FileIdentity]::ReadBounded($run, $run.StandardOutput.BaseStream, 256KB)
        $stderr = [Fixture.FileIdentity]::ReadBounded($run, $run.StandardError.BaseStream, 64KB)
        if (!$run.WaitForExit(240000)) { throw [TimeoutException]::new() }
        $code = $run.ExitCode
        $drain = [TimeSpan]::FromSeconds(10)
        $null = $stdout.WaitAsync($drain).GetAwaiter().GetResult()
        $err = $stderr.WaitAsync($drain).GetAwaiter().GetResult()
        $failure = $null
    } catch {
        if ($_.Exception.GetBaseException() -is [TimeoutException]) { $failure = 'timeout' }
    } finally {
        if ($null -ne $run) {
            try { if (!$run.HasExited) { $run.Kill($true) } }
            catch { $failure = 'stop-failed' }
            finally { $run.Dispose() }
        }
    }
    if ($failure) { throw ($script:isccFormat -f $failure, $code, 'unknown', 0) }
    # Redirecting ISCC must not hide warnings: even exit 0 still requires empty stderr.
    if ($code -ne 0 -or $err) {
        if (!$err) { throw ($script:isccFormat -f 'empty', $code, 'unknown', 0) }
        $diagnostic = Get-IsccDiagnostic $err
        if ($diagnostic.Kind -cin 'warning','warning-hint','warning-unused') {
            if ($Case -cnotmatch "\A($script:isccProfiles)\z") { throw 'Unknown ISCC fixture profile' }
            throw ($script:isccWarningFormat -f $diagnostic.Kind, $code, $diagnostic.File, $diagnostic.Line, $Case)
        }
        throw ($script:isccFormat -f $diagnostic.Kind, $code, $diagnostic.File, $diagnostic.Line)
    }
    return (Get-Item -LiteralPath "$out\ref-setup-v0.0.1-$Target.exe").FullName
}

function Assert-Tree([string] $Root, [string] $Manifest, [switch] $Personal) {
    # Independently compare against every original ZIP file, not maintenance output.
    $zip = [IO.Compression.ZipFile]::OpenRead($Manifest)
    try {
        $expected = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
        foreach ($entry in $zip.Entries) {
            if (!$entry.Name) { continue }
            $path = $entry.FullName.Split('/', 2)[1].Replace('/', '\')
            $inputStream = $entry.Open()
            try { $hash = [Security.Cryptography.SHA256]::HashData($inputStream) } finally { $inputStream.Dispose() }
            $expected.Add($path, [Convert]::ToHexString($hash))
        }
    } finally { $zip.Dispose() }
    foreach ($item in Get-ChildItem -LiteralPath $Root -Recurse -Force) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected link $item" }
        $path = [IO.Path]::GetRelativePath($Root, $item.FullName)
        if ($item.PSIsContainer -or $path.StartsWith('.ref-setup\')) { continue }
        if ($Personal -and $path -ceq 'docs\mine.txt') { continue }
        if ($expected[$path] -cne (Get-FileHash -LiteralPath $item.FullName).Hash) { throw "Unexpected payload: $path" }
        [void]$expected.Remove($path)
    }
    if ($expected.Count) { throw "Missing payload: $($expected.Keys)" }
}

function Read-UserPath([string] $Key = "$testKey\Environment") {
    $reg = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($Key)
    if (!$reg) { return @{ Raw = ''; Kind = 'Missing' } }
    try {
        $raw = $reg.GetValue('Path', $null, 'DoNotExpandEnvironmentNames')
        if ($null -eq $raw) { return @{ Raw = ''; Kind = 'Missing' } }
        return @{ Raw = $raw; Kind = $reg.GetValueKind('Path').ToString() }
    } finally { $reg.Dispose() }
}

function Assert-UserPath($Before, $After, [string[]] $Expected) {
    $raw = $Before.Raw
    $kind = $Before.Kind
    foreach ($entry in $Expected) {
        if ($kind -eq 'Missing') { $kind = 'ExpandString' }
        if ($raw -and !$raw.EndsWith(';')) { $raw += ';' }
        $raw += $entry
    }
    if ($raw -cne $After.Raw -or $kind -cne $After.Kind) { throw 'Unexpected PATH value or registry type' }
}

function Set-TestPath([string] $Name, $Value, [string] $Kind = 'String') {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("$testKey\$Name")
    try {
        if ($null -eq $Value) { $key.DeleteValue('Path', $false) }
        else { $key.SetValue('Path', $Value, $Kind) }
    } finally { $key.Dispose() }
}

function Get-Uninstaller([string] $AppDir, [string] $Key) {
    # Never execute the registry command. Compare it with the one file under our fresh control directory.
    $files = @(Get-ChildItem -LiteralPath "$AppDir\.ref-setup" -Filter 'unins*.exe' -File)
    if ($files.Count -ne 1) { throw 'Unexpected uninstaller count' }
    $file = $files[0].FullName
    $cmd = (Get-ItemProperty -LiteralPath $Key).UninstallString
    if ($cmd -notin @(('"' + $file + '"'), ('"' + $file + '" /LOG'))) { throw 'Wrong uninstaller registration' }
    return $file
}

function Assert-Generation([string] $AppDir, [string] $Expected, [string] $Key) {
    $control = "$AppDir\.ref-setup"
    $record = Get-ItemProperty -LiteralPath $Key
    if ($record.DisplayVersion -cne $Expected -or $record.InstallLocation.TrimEnd('\') -ne $AppDir -or
        $record.RefInstallId -cnotmatch '^[0-9a-f]{32}$' -or
        $record.RefOwnerHash -ne (Get-FileHash -LiteralPath "$control\identity.json").Hash) {
        throw "Invalid installation registration ($Expected)"
    }
    $check = Invoke-Probe "$control\ref-maint.exe" check 0
    $id = $record.RefInstallId
    if ($check -cnotmatch "^REFMAINT1 cmd=check code=0 field=none id=$id .* pending=0 os=0\r?\n\z") {
        throw "Maintenance check failed: $check"
    }
    $bin = @(Get-ChildItem -Force -LiteralPath "$control\bin")
    if ($bin.Count -ne 1 -or $bin[0].Name -cne 'ref.exe' -or
        (Get-FileHash "$control\bin\ref.exe").Hash -ne (Get-FileHash "$inputs\ref.exe").Hash) {
        throw 'Unexpected PATH exposure'
    }
}

function Uninstall-Test([string] $AppDir, [string] $Key = $fixtureKey, [switch] $Notify) {
    $uninstaller = Get-Uninstaller $AppDir $Key
    $log = "$root\uninstall.log"
    Invoke-SetupCase $uninstaller @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$log") 0
    for ($i = 0; $i -lt 100; $i++) {
        if (!(Test-Path $Key) -and !(Test-Path "$AppDir\.ref-setup")) { break }
        Start-Sleep -Milliseconds 100
    }
    if ((Test-Path $Key) -or (Test-Path "$AppDir\.ref-setup") -or (Test-Path "$AppDir\ref.exe")) {
        throw 'Uninstall left product or registration'
    }
    if (!(Test-Path (Split-Path $AppDir -Parent) -PathType Container)) { throw 'Removed shared root' }
    if ($Notify -and !(Select-String -LiteralPath $log -SimpleMatch 'Environment notification failed')) {
        throw 'No notification failure diagnostic'
    }
}

function Assert-Shortcuts([string] $AppDir) {
    $shell = New-Object -ComObject WScript.Shell
    foreach ($link in $links) {
        if (!(Test-Path -LiteralPath $link -PathType Leaf)) { throw "Missing shortcut $link" }
        $expected = if ($link -eq $links[2]) { $AppDir } else { "$AppDir\ref-gui.exe" }
        $shortcut = $shell.CreateShortcut($link)
        if ($shortcut.TargetPath.TrimEnd('\') -ne $expected -or
            $shortcut.WorkingDirectory.TrimEnd('\') -ne $AppDir -or $shortcut.Arguments -cne '') {
            throw "Wrong shortcut: $link"
        }
    }
}

function Initialize-FixtureNative {
    if (!('Fixture.FileIdentity' -as [type])) {
        Add-Type -Namespace Fixture -Name FileIdentity -MemberDefinition @'
[System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
private struct SecurityAttributes { public int Length; public IntPtr Descriptor; public int Inherit; }
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet=System.Runtime.InteropServices.CharSet.Unicode, SetLastError=true)]
private static extern bool CreateDirectory(string path, ref SecurityAttributes attributes);
public static void CreatePrivate(string path, byte[] descriptor) {
    var pin = System.Runtime.InteropServices.GCHandle.Alloc(descriptor, System.Runtime.InteropServices.GCHandleType.Pinned);
    try {
        var attributes = new SecurityAttributes {
            Length = System.Runtime.InteropServices.Marshal.SizeOf<SecurityAttributes>(), Descriptor = pin.AddrOfPinnedObject()
        };
        if (!CreateDirectory(path, ref attributes)) throw new System.ComponentModel.Win32Exception();
    } finally { pin.Free(); }
}
public static async System.Threading.Tasks.Task<string> ReadBounded(System.Diagnostics.Process child, System.IO.Stream src, int limit) {
    var bytes = new byte[limit + 1];
    int used = 0;
    while (used <= limit) {
        int count = await src.ReadAsync(bytes, used, bytes.Length - used).ConfigureAwait(false);
        if (count == 0) return new System.Text.UTF8Encoding(false, true).GetString(bytes, 0, used);
        used += count;
    }
    if (!child.HasExited) child.Kill(true);
    throw new System.IO.InvalidDataException("Excessive fixture output");
}
public static void CheckJson(string text) {
    using var doc = System.Text.Json.JsonDocument.Parse(text);
    CheckKeys(doc.RootElement);
}
private static void CheckKeys(System.Text.Json.JsonElement value) {
    if (value.ValueKind == System.Text.Json.JsonValueKind.Array) {
        foreach (var item in value.EnumerateArray()) CheckKeys(item);
    } else if (value.ValueKind == System.Text.Json.JsonValueKind.Object) {
        var keys = new System.Collections.Generic.HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var property in value.EnumerateObject()) {
            if (!keys.Add(property.Name)) throw new System.IO.InvalidDataException();
            CheckKeys(property.Value);
        }
    }
}
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet=System.Runtime.InteropServices.CharSet.Unicode, SetLastError=true)]
private static extern uint GetShortPathName(string path, System.Text.StringBuilder buffer, uint size);
public static string ShortPath(string path) {
    var buffer = new System.Text.StringBuilder(32768);
    uint size = GetShortPathName(path, buffer, (uint)buffer.Capacity);
    if (size == 0 || size >= buffer.Capacity) throw new System.ComponentModel.Win32Exception();
    return buffer.ToString();
}
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)]
private static extern bool GetFileInformationByHandleEx(Microsoft.Win32.SafeHandles.SafeFileHandle h,
    int infoClass, [System.Runtime.InteropServices.Out] byte[] buffer, uint size);
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet=System.Runtime.InteropServices.CharSet.Unicode, SetLastError=true)]
private static extern Microsoft.Win32.SafeHandles.SafeFileHandle CreateFile(string path, uint access, uint share,
    IntPtr security, uint creation, uint flags, IntPtr template);
public static Microsoft.Win32.SafeHandles.SafeFileHandle DenyDelete(string path) {
    const uint ReadData = 1, ShareReadWrite = 3, OpenExisting = 3, ReparseAndBackup = 0x02200000;
    var handle = CreateFile(path, ReadData, ShareReadWrite, IntPtr.Zero, OpenExisting, ReparseAndBackup, IntPtr.Zero);
    if (handle.IsInvalid) throw new System.ComponentModel.Win32Exception();
    return handle;
}
public static string Read(string path) {
    const uint Attributes = 0x80, ShareAll = 7, OpenExisting = 3, ReparseAndBackup = 0x02200000;
    using var handle = CreateFile(path, Attributes, ShareAll, IntPtr.Zero, OpenExisting, ReparseAndBackup, IntPtr.Zero);
    if (handle.IsInvalid) throw new System.ComponentModel.Win32Exception();
    const int FileStandardInfo = 1, FileIdInfo = 18;
    byte[] info = new byte[24];
    if (!GetFileInformationByHandleEx(handle, FileStandardInfo, info, (uint)info.Length))
        throw new System.ComponentModel.Win32Exception();
    byte[] id = new byte[24]; // volume serial and FILE_ID_128
    if (!GetFileInformationByHandleEx(handle, FileIdInfo, id, (uint)id.Length))
        throw new System.ComponentModel.Win32Exception();
    return Convert.ToHexString(id) + ":" + BitConverter.ToUInt32(info, 16);
}
'@
    }
}

function Initialize-RawPathNative {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;

namespace Fixture {
    public static class RawPath {
        [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        private static extern int RegSetValueExW(SafeRegistryHandle key, string name, uint reserved,
            uint kind, byte[] data, uint bytes);
        [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        private static extern int RegQueryValueExW(SafeRegistryHandle key, string name, IntPtr reserved,
            out uint kind, [Out] byte[] data, ref uint bytes);

        private static RegistryKey Open(bool machine, bool writable) {
            using var hive = RegistryKey.OpenBaseKey(RegistryHive.CurrentUser, RegistryView.Registry64);
            return hive.OpenSubKey(machine ? @"Software\GDNDZZK.ref.Test\Machine"
                                           : @"Software\GDNDZZK.ref.Test\Environment", writable)
                ?? throw new InvalidOperationException("Missing fixture key");
        }

        public static void Set(bool machine, uint kind, byte[] data) {
            using var key = Open(machine, true);
            uint bytes = (uint)data.Length;
            byte[] buffer = bytes == 0 ? new byte[1] : data;
            if (!machine && kind == 1 &&
                ((bytes == 3 && data[0] == 0x41 && data[1] == 0 && data[2] == 0) ||
                 (bytes == 4 && data[0] == 0x41 && data[1] == 0 && data[2] == 0x42 && data[3] == 0))) {
                // Guard against an adjacent NUL being counted in cases 11/12. Keep cbData unchanged.
                int n = data.Length;
                buffer = new byte[n + 2];
                data.CopyTo(buffer, 0);
                buffer[n] = buffer[n + 1] = 0xA5;
            }
            if (kind == 0 || bytes > 65536 || RegSetValueExW(key.Handle, "Path", 0, kind, buffer, bytes) != 0)
                throw new InvalidOperationException("Raw fixture write failed");
        }

        public static void AssertValue(bool machine, uint kind, byte[] data) {
            using var key = Open(machine, false);
            var actual = new byte[65536];
            uint bytes = (uint)actual.Length;
            int status = RegQueryValueExW(key.Handle, "Path", IntPtr.Zero, out uint type, actual, ref bytes);
            if (kind == 0) {
                if (status != 2) throw new InvalidOperationException("Expected missing fixture value");
                return;
            }
            if (status != 0 || type != kind || bytes != data.Length || bytes > actual.Length)
                throw new InvalidOperationException("Unexpected raw fixture shape");
            for (int i = 0; i < data.Length; i++)
                if (actual[i] != data[i]) throw new InvalidOperationException("Unexpected raw fixture data");
        }
    }
}
'@
}

function Get-TestFileId([string] $Path) {
    return [Fixture.FileIdentity]::Read($Path)
}

function Test-ShortPath([string] $Bin, [string] $Uninstaller) {
    $launcher = "$Bin\ref.exe"
    $id = Get-TestFileId $launcher
    $short = [Fixture.FileIdentity]::ShortPath($Bin)
    if ([string]::Equals($Bin, $short, [StringComparison]::OrdinalIgnoreCase)) { return }
    $longParts = $Bin.Split('\')
    $shortParts = $short.Split('\')
    $changed = @(for ($i = 0; $i -lt $longParts.Length; $i++) { if ($shortParts[$i] -ine $longParts[$i]) { $i } })
    $longParts[$changed[-1]] = $shortParts[$changed[-1]]
    $before = Read-UserPath
    foreach ($value in $short, "$Bin;$short", ($longParts -join '\')) {
        Set-TestPath Environment $value $before.Kind
        Invoke-SetupCase $Uninstaller $silent $anyFailure
        Assert-UserPath @{ Raw = $value; Kind = $before.Kind } (Read-UserPath) @()
        if ((Get-TestFileId $launcher) -cne $id -or !(Test-Path $fixtureKey)) { throw 'Short-name alias ignored' }
    }
    Set-TestPath Environment $before.Raw $before.Kind
}

function Test-UnownedMessage([string] $App, [string] $Uninstaller) {
    $path = [IO.Path]::ChangeExtension($Uninstaller, '.msg')
    $nonce = [guid]::NewGuid().ToString()
    $file = [IO.File]::Open($path, 'CreateNew', 'Write', 'None')
    try { $file.Write([Text.Encoding]::ASCII.GetBytes($nonce), 0, $nonce.Length) } finally { $file.Dispose() }
    $id = Get-TestFileId $path
    $pathValue = Read-UserPath
    $tree = Get-TreeSnapshot $App
    Invoke-SetupCase $Uninstaller $silent $anyFailure
    Assert-UserPath $pathValue (Read-UserPath) @()
    if ($id -cne (Get-TestFileId $path) -or $nonce -cne [IO.File]::ReadAllText($path) -or
        $tree -cne (Get-TreeSnapshot $App) -or !(Test-Path $fixtureKey)) { throw 'Unowned .msg was not protected' }
    Remove-Item -LiteralPath $path
}

function Test-Preflight {
    foreach ($component in '.ref-setup', 'deep\.ReF-SeTuP\nested') {
        $reserved = "$root\reserved\$component"
        $check = @('preflight', '--app', "$reserved\ref")
        foreach ($create in $false, $true) {
            $options = if ($create) { $check + '--create-root' } else { $check }
            $report = Invoke-Probe "$inputs\ref-maint.exe" $options 13
            if ($report -cnotmatch '^REFMAINT1 cmd=preflight code=13 field=app ' -or (Test-Path "$root\reserved")) {
                throw 'Reserved component was not rejected before creating the parent'
            }
        }
        Invoke-SetupCase $offline ($silent + "/ROOT=$reserved") $anyFailure
        if ((Test-Path "$root\reserved") -or (Test-Path $fixtureKey)) { throw 'Reserved ancestor accepted' }
    }
    $near = "$root\.ref-setup-old"
    Invoke-SetupCase $offline ($silent + "/ROOT=$near") 0
    Assert-Generation "$near\ref" '0.0.1' $fixtureKey
    Assert-Tree "$near\ref" $fixtureArchive
    Invoke-Probe "$near\ref\ref-gui.exe" '--self-test' 0 | Out-Null
    Invoke-Probe "$near\ref\ref-gui.exe" '--report' 42 | Out-Null
    Uninstall-Test "$near\ref"

    $parent = "$root\shared"
    $argsBase = $silent + "/ROOT=$parent"
    Invoke-SetupCase (New-Fixture bad-report) $argsBase $anyFailure
    $bad = Invoke-Probe "$inputs\ref-maint.exe" @('preflight','--app',"$parent\ref",'--app',"$parent\ref") 10
    if ($bad -cnotmatch '^REFMAINT1 cmd=(preflight|invalid) code=10 ') { throw 'Unexpected error report' }
    foreach ($arg in '/ROOT=C:\', '/DIR=C:\unexpected', '/GITPATH=yes', '/PORTABLEGIT=1',
             '/REFPATH=yes', '/URL=https://example.invalid', "/LOADINF=$root\bad.inf") {
        Invoke-SetupCase $offline ($argsBase + @('/REFPATH=no', $arg)) $anyFailure
    }
    New-Item -Type Junction -Path "$root\redirect" -Target $root | Out-Null
    foreach ($bad in ($env:SystemDrive + '\'), "$root\ref", "$root\Git", $env:TEMP, "$root\redirect") {
        Invoke-SetupCase $offline ($silent + "/ROOT=$bad") $anyFailure
    }
    Remove-Item "$root\redirect"
    foreach ($dir in 'ref', 'Git') {
        $file = New-Item -Type File -Path "$parent\$dir\keep" -Force -Value 'mine'
        $file.Attributes = 'Hidden'
        Invoke-SetupCase $offline ($argsBase + '/PORTABLEGIT=yes') $anyFailure
        if ([IO.File]::ReadAllText($file.FullName) -cne 'mine') { throw 'Overwrote hidden file' }
        if ($dir -eq 'ref') { Remove-Item "$parent\ref" -Recurse -Force }
    }
    Invoke-SetupCase $offline $argsBase 0
    Uninstall-Test "$parent\ref"
    if ([IO.File]::ReadAllText("$parent\Git\keep") -cne 'mine') { throw 'Changed unrelated Git' }

    $argsBase = $silent + "/ROOT=$root\blocked" + '/REFPATH=yes'
    Set-TestPath Environment 1 DWord
    Invoke-SetupCase $offline $argsBase $anyFailure
    Set-TestPath Environment ('C:\Long;' * 4096)
    Invoke-SetupCase $offline $argsBase $anyFailure
    New-Item -Type File -Force "$root\shadow\ref.cmd" | Out-Null
    Set-TestPath Environment "$root\shadow"
    Invoke-SetupCase $offline $argsBase $anyFailure
    New-Item -Type Junction -Path "$root\unsafe" -Target "$root\desktop" | Out-Null
    Set-TestPath Environment "$root\unsafe"
    Invoke-SetupCase $offline $argsBase $anyFailure
    Remove-Item "$root\unsafe"
    Set-TestPath Environment 'C:\Original'
    Set-ItemProperty "HKCU:\$testKey" PathFailure remote
    Invoke-SetupCase $offline $argsBase $anyFailure
    Set-ItemProperty "HKCU:\$testKey" PathFailure ''
    Set-TestPath Environment $null
    if (Test-Path $fixtureKey) { throw 'Preflight rejection left an installation' }
}

function Invoke-PathEdge([string] $Exe, [string[]] $Arguments, [int] $Expected, [int] $Mode, [int] $Events) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($testKey, $true)
    try {
        $names = $key.GetValueNames()
        if ($Mode -notin (1..18) -or $names -contains 'S4Mode' -or $names -contains 'S4Events') {
            throw 'Unexpected read probe arm'
        }
        $key.SetValue('S4Mode', $Mode, 'DWord')
        try {
            Invoke-SetupCase $Exe $Arguments $Expected
            if ($key.GetValueKind('S4Mode') -ne 'DWord' -or $key.GetValue('S4Mode') -ne $Mode) {
                throw 'Changed read probe arm'
            }
            $names = $key.GetValueNames()
            if ($names -notcontains 'S4Events' -or $key.GetValueKind('S4Events') -ne 'DWord' -or
                $key.GetValue('S4Events') -ne $Events) {
                # Distinct failure lines within the existing stage/line-only protocol.
                switch ($Mode) {
                    1  { throw 'Missing subkey probe failed' }
                    2  { throw 'Missing value probe failed' }
                    3  { throw 'Empty string probe failed' }
                    4  { throw 'String probe failed' }
                    5  { throw 'Expandable string probe failed' }
                    6  { throw 'Machine probe failed' }
                    7  { throw 'Maximum size probe failed' }
                    8  { throw 'Oversize probe failed' }
                    9  { throw 'Wrong type probe failed' }
                    10 { throw 'Zero bytes probe failed' }
                    11 { throw 'Odd size probe failed' }
                    12 { throw 'Unterminated probe failed' }
                    13 { throw 'Embedded NUL probe failed' }
                    14 { throw 'Extra NUL probe failed' }
                    15 { throw 'Type change probe failed' }
                    16 { throw 'Shrink probe failed' }
                    17 { throw 'Growth probe failed' }
                    18 { throw 'Deletion probe failed' }
                    default { throw 'Invalid read probe' }
                }
            }
        } finally {
            try { $key.DeleteValue('S4Mode') } finally { $key.DeleteValue('S4Events', $false) }
        }
    } finally { $key.Dispose() }
}

function Test-RawPathReads([string] $Exe) {
    function Invoke-RawRead([int] $Number, [int] $Events, [uint32] $Kind = 0, [byte[]] $Data) {
        $destination = "$root\raw-read-$Number"
        if ((Test-Path $fixtureKey) -or (Test-Path -LiteralPath $destination)) { throw 'Expected fresh read target' }
        if ($Number -ge 3) {
            [Fixture.RawPath]::Set($false, $Kind, $Data)
            [Fixture.RawPath]::AssertValue($false, $Kind, $Data)
        }
        Invoke-PathEdge $Exe ($silent + "/ROOT=$destination") $anyFailure $Number $Events
        if ((Test-Path $fixtureKey) -or (Test-Path -LiteralPath $destination)) { throw 'Read probe installed files' }
    }

    $hive = [Microsoft.Win32.Registry]::CurrentUser
    if (Test-Path "HKCU:\$testKey") { throw 'Expected fresh read probe domain' }
    $parent = $hive.CreateSubKey($testKey)
    $userCreated = $machineCreated = $false
    try {
        # No Set-TestPath or native value assertion until the first missing-key read finishes.
        if ($parent.SubKeyCount -ne 0) { throw 'Unexpected initial subkey' }
        Invoke-RawRead 1 5
        if ($parent.SubKeyCount -ne 0) { throw 'Read created a subkey' }

        $parent.CreateSubKey('Environment').Dispose()
        $userCreated = $true
        [Fixture.RawPath]::AssertValue($false, 0, $null)
        Invoke-RawRead 2 5
        [Fixture.RawPath]::AssertValue($false, 0, $null)

        $le = [Text.Encoding]::Unicode
        $empty = $le.GetBytes("`0")
        $ab = $le.GetBytes("AB`0")
        $expand = $le.GetBytes("%TOOLSDIR%`0")
        Invoke-RawRead 3 9 1 $empty
        [Fixture.RawPath]::AssertValue($false, 1, $empty)
        Invoke-RawRead 4 9 1 $ab
        [Fixture.RawPath]::AssertValue($false, 1, $ab)
        Invoke-RawRead 5 9 2 $expand
        [Fixture.RawPath]::AssertValue($false, 2, $expand)

        if ($parent.GetSubKeyNames() -contains 'Machine') { throw 'Unexpected machine subkey' }
        $parent.CreateSubKey('Machine').Dispose()
        $machineCreated = $true
        $other = $le.GetBytes("CD`0")
        [Fixture.RawPath]::Set($true, 1, $ab)
        [Fixture.RawPath]::AssertValue($true, 1, $ab)
        Invoke-RawRead 6 9 1 $other
        [Fixture.RawPath]::AssertValue($true, 1, $ab)
        [Fixture.RawPath]::AssertValue($false, 1, $other)
        Set-TestPath Machine $null
        [Fixture.RawPath]::AssertValue($true, 0, $null)

        $limit = $le.GetBytes(('A' * 32766) + "`0")
        $over = $le.GetBytes(('A' * 32767) + "`0")
        $dword = [byte[]](1, 0, 0, 0)
        $zero = [byte[]]::new(0)
        $odd = [byte[]](65, 0, 0)
        Invoke-RawRead 7 9 1 $limit
        [Fixture.RawPath]::AssertValue($false, 1, $limit)
        Invoke-RawRead 8 33 1 $over
        [Fixture.RawPath]::AssertValue($false, 1, $over)
        Invoke-RawRead 9 17 4 $dword
        [Fixture.RawPath]::AssertValue($false, 4, $dword)
        Invoke-RawRead 10 33 1 $zero
        [Fixture.RawPath]::AssertValue($false, 1, $zero)
        Invoke-RawRead 11 33 1 $odd
        [Fixture.RawPath]::AssertValue($false, 1, $odd)

        $unterminated = $le.GetBytes('AB')
        $embedded = $le.GetBytes("A`0B`0")
        $extra = $le.GetBytes("A`0`0")
        Invoke-RawRead 12 65 1 $unterminated
        [Fixture.RawPath]::AssertValue($false, 1, $unterminated)
        Invoke-RawRead 13 65 2 $embedded
        [Fixture.RawPath]::AssertValue($false, 2, $embedded)
        Invoke-RawRead 14 65 1 $extra
        [Fixture.RawPath]::AssertValue($false, 1, $extra)

        Invoke-RawRead 15 131 1 $ab
        [Fixture.RawPath]::AssertValue($false, 2, $ab)
        Invoke-RawRead 16 259 1 $ab
        [Fixture.RawPath]::AssertValue($false, 1, $le.GetBytes("A`0"))
        Invoke-RawRead 17 515 1 $ab
        [Fixture.RawPath]::AssertValue($false, 1, $le.GetBytes("ABC`0"))
        Invoke-RawRead 18 1027 1 $ab
        [Fixture.RawPath]::AssertValue($false, 0, $null)
        [Fixture.RawPath]::AssertValue($true, 0, $null)
        if ($parent.ValueCount -ne 0) { throw 'Unexpected read probe residue' }
        foreach ($name in 'Environment', 'Machine') {
            $key = $parent.OpenSubKey($name)
            try {
                if ($key.ValueCount -ne 0) { throw 'Unexpected simulated value' }
            } finally { $key.Dispose() }
        }
    } finally {
        try {
            try { if ($userCreated) { Set-TestPath Environment $null } }
            finally { if ($machineCreated) { Set-TestPath Machine $null } }
        } finally { $parent.Dispose() }
    }
    $hive.DeleteSubKey("$testKey\Environment")
    $hive.DeleteSubKey("$testKey\Machine")
    $hive.DeleteSubKey($testKey)
}

function Test-PathDependencies {
    function Assert-ToolsDependency([string] $Expected) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("$testKey\Environment")
        try {
            if ($key.GetValueNames() -contains 'TOOLSDIR') { throw 'Unexpected user override' }
        } finally { $key.Dispose() }
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("$testKey\Machine")
        try {
            if ($key.GetValueNames() -contains 'Path' -or $key.GetValueKind('TOOLSDIR') -ne 'String' -or
                $key.GetValue('TOOLSDIR') -cne $Expected) { throw 'Unexpected machine dependency' }
        } finally { $key.Dispose() }
    }

    $parent = "$root\dependencies"
    $app = "$parent\ref"
    $install = $silent + @("/ROOT=$parent", '/REFPATH=yes')
    $machine = "HKCU:\$testKey\Machine"
    $user = "HKCU:\$testKey\Environment"
    $shadow = Get-ItemSnapshot "$root\shadow\ref.cmd"
    $late = "$root\late-tools"
    Set-TestPath Machine $null
    Set-TestPath Environment '%TOOLSDIR%' ExpandString
    $before = Read-UserPath
    $original = $env:TOOLSDIR
    try {
        $env:TOOLSDIR = "$app\.ref-setup\bin"
        Set-ItemProperty $machine TOOLSDIR "$root\shadow"
        Invoke-SetupCase $offline $install $anyFailure
        Assert-NoEntries '' $before
        if (Test-Path -LiteralPath $app) { throw 'Machine shadow left a target' }

        Set-ItemProperty $machine TOOLSDIR "$root\desktop"
        Set-ItemProperty $user TOOLSDIR "$root\shadow"
        try {
            Invoke-SetupCase $offline $install $anyFailure
            Assert-NoEntries '' $before
            if (Test-Path -LiteralPath $app) { throw 'User shadow left a target' }
        } finally { Remove-ItemProperty $user TOOLSDIR }

        New-Item -Type File -Force "$late\ref.cmd" | Out-Null
        $lateShadow = Get-ItemSnapshot "$late\ref.cmd"
        Set-ItemProperty "HKCU:\$testKey" PathFailure late-tools
        Assert-UserPath @{ Raw = '%TOOLSDIR%'; Kind = 'ExpandString' } (Read-UserPath) @()
        Assert-ToolsDependency "$root\desktop"
        if ((Test-Path $fixtureKey) -or (Test-Path -LiteralPath $app)) { throw 'Expected a fresh target' }
        Invoke-SetupCase $offline $install 20
        Assert-ToolsDependency $late
        Assert-NoEntries $app $before
        Invoke-Probe "$app\ref-gui.exe" '--report' 42 | Out-Null

        Uninstall-Test $app
        Assert-NoEntries '' $before
        if ($shadow -cne (Get-ItemSnapshot "$root\shadow\ref.cmd") -or
            $lateShadow -cne (Get-ItemSnapshot "$late\ref.cmd")) { throw 'Changed shadow commands' }
    } finally {
        $env:TOOLSDIR = $original
        Remove-ItemProperty $machine TOOLSDIR
        Set-ItemProperty "HKCU:\$testKey" PathFailure ''
        Set-TestPath Environment $null
    }
}

function Test-DisplayDrift([string] $App) {
    $version = (Get-ItemProperty -LiteralPath $fixtureKey).DisplayVersion
    if ($version -cne '0.0.1') { throw 'Missing original version' }
    $before = Get-TreeSnapshot $App
    $path = Read-UserPath
    Set-ItemProperty -LiteralPath $fixtureKey -Name DisplayVersion -Value '0.0.99'
    $report = Invoke-Probe "$App\.ref-setup\ref-maint.exe" remove-execute 17
    if ($report -cnotmatch ' field=registry id=[0-9a-f]{32} created=1 ' -or
        $before -cne (Get-TreeSnapshot $App) -or (Get-ItemProperty -LiteralPath $fixtureKey).DisplayVersion -cne '0.0.99') {
        throw 'Changed installation despite removal version drift'
    }
    Assert-UserPath $path (Read-UserPath) @()
    Set-ItemProperty -LiteralPath $fixtureKey -Name DisplayVersion -Value $version
}

function Assert-ReceiptRetry([string] $Case, [string] $Text, [string] $Id) {
    $verb = if ($Case -eq 'plan-reread') { 'entries-plan' } else { 'entries-commit' }
    $retry = if ($Case -eq 'commit-sync-twice') { '18' } else { '0' }
    $attempts = [regex]::Matches($Text, "REFMAINT1 cmd=$verb code=([0-9]+) [^\r\n]+")
    if ($attempts.Count -ne 2 -or $attempts[0].Groups[1].Value -cne '18' -or $attempts[1].Groups[1].Value -cne $retry) {
        throw 'Expected one identical receipt retry'
    }
    foreach ($attempt in $attempts) {
        $errorFrame = "field=state id=$Id created=1 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=0"
        if ($attempt.Groups[1].Value -ceq '18' -and !$attempt.Value.EndsWith($errorFrame)) {
            throw 'Lost receipt failure binding'
        }
    }
    if ($retry -eq '18' -and $Text.Contains('REFMAINT1 cmd=entries-shortcuts ')) { throw 'Sealed unflushed receipt' }
}

function Test-ReportRemoval([string] $App, [string] $Case) {
    $unins = Get-Uninstaller $App $fixtureKey
    $path = Read-UserPath
    $id = (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId
    $maint = Get-ItemSnapshot "$App\.ref-setup\ref-maint.exe"
    $launcher = Get-ItemSnapshot "$App\.ref-setup\bin\ref.exe"
    Set-ItemProperty "HKCU:\$testKey" PathFailure $Case
    $log = "$root\$Case.log"
    Invoke-SetupCase $unins ($silent + "/LOG=$log") $anyFailure
    $text = [IO.File]::ReadAllText($log)
    if (!$text.Contains("Fixture: $Case remove-plan") -or $text.Contains('REFMAINT1 cmd=remove-execute ') -or
        $id -cne (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId -or
        $unins -cne (Get-Uninstaller $App $fixtureKey) -or
        $maint -cne (Get-ItemSnapshot "$App\.ref-setup\ref-maint.exe") -or
        $launcher -cne (Get-ItemSnapshot "$App\.ref-setup\bin\ref.exe")) {
        throw 'Invalid removal receipt did not stop uninstall'
    }
    Assert-Tree $App $fixtureArchive
    Assert-UserPath $path (Read-UserPath) @()
    Set-ItemProperty "HKCU:\$testKey" PathFailure ''
}

function Test-ReceiptCase([string] $Setup, [string] $Case, [string] $Parent) {
    $app = "$Parent\ref"
    $bin = "$app\.ref-setup\bin"
    $maint = "$app\.ref-setup\ref-maint.exe"
    $git = $Case -in 'git-only', 'ref-existing-git'
    $badCommit = $Case.StartsWith('report-') -and !$Case.StartsWith('report-remove-')
    $refPath = 'yes'
    $expected = @($bin)
    $exitCode = 0
    if ($git) {
        New-Item -Type File -Force "$Parent\git\cmd\git.exe" -Value 'inert' | Out-Null
        $sentinel = Get-TreeSnapshot "$Parent\git"
        if ($Case -eq 'git-only') { $refPath = 'no'; Set-TestPath Environment 'C:\Original' }
        else { Set-TestPath Environment $bin }
        Set-ItemProperty "HKCU:\$testKey" PathFailure uncertain
        $exitCode = 20
        $expected = @()
    } elseif ($badCommit -or $Case -eq 'init-bound') {
        if ($badCommit) { Set-ItemProperty "HKCU:\$testKey" PathFailure $Case }
        $refPath = 'no'
        $exitCode = 21
        $expected = @()
    } elseif ($Case -eq 'commit-sync-twice') {
        $exitCode = 21
    } elseif ($Case -eq 'plan-reread') {
        $exitCode = 20
        $expected = @()
    } elseif ($Case -eq 'desktop-occupied') {
        New-Item -Type File -Path $links[0] -Value 'personal' | Out-Null
        $desktop = Get-ItemSnapshot $links[0]
        $exitCode = 20
    }

    $before = Read-UserPath
    $old = @(Get-SetupLogs)
    $request = $silent + @('/LOG', "/ROOT=$Parent", "/REFPATH=$refPath", '/PORTABLEGIT=no', '/GITPATH=no')
    Invoke-SetupCase $Setup $request $exitCode
    $text = Read-NewSetupLog $old
    $id = (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId
    if ($id -cnotmatch '\A[0-9a-f]{32}\z') { throw 'Missing receipt identity' }
    if ($git) {
        if (!$text.Contains("Fixture: $Case PlanPath")) { throw 'Missing isolated Git PATH plan' }
        $before = @{ Kind = 'String'; Raw = 'C:\Concurrent' }
    }
    Assert-UserPath $before (Read-UserPath) $expected
    if ($Case -eq 'init-bound') {
        $failed = "REFMAINT1 cmd=init code=18 field=state id=$id created=1 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=0"
        if (!$text.Contains($failed) -or (Test-Path "$app\ref.exe")) { throw 'Expected bound but unpublished init' }
        $plan = Invoke-Probe $maint remove-plan 0
        if ($plan -cnotmatch ' created=1 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=1 os=0\r?\n\z') {
            throw 'Unexpected empty-generation removal plan'
        }
        Test-DisplayDrift $app
        Uninstall-Test $app
        Assert-UserPath $before (Read-UserPath) @()
        return
    }

    Assert-Generation $app '0.0.1' $fixtureKey
    Assert-Tree $app $fixtureArchive
    if ($exitCode -eq 20) { Invoke-Probe "$app\ref-gui.exe" '--report' 42 | Out-Null }
    if ($Case -in 'commit-sync-once', 'commit-sync-twice', 'plan-reread') { Assert-ReceiptRetry $Case $text $id }
    if ($badCommit -and !$text.Contains("Fixture: $Case entries-commit")) { throw 'Missed invalid commit report' }
    $added = [int]($expected.Count -eq 1)
    $selected = [int]($Case -eq 'menu-junction')
    $read = Invoke-Probe $maint entries-read 0
    $flags = "created=1 added=$added existed=0 sep=0 desktop=$selected menu=$selected kept=0 pending=0 os=0"
    if ($read.TrimEnd() -cne "REFMAINT1 cmd=entries-read code=0 field=none id=$id $flags") { throw 'Wrong entry flags' }
    if ($Case.StartsWith('report-')) { Test-ReportRemoval $app $Case }
    if ($Case -eq 'desktop-occupied' -and
        $text -cnotmatch "REFMAINT1 cmd=entries-shortcuts code=14 field=desktop id=$id created=1 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=(80|183)\b") {
        throw 'Expected a bound desktop name conflict'
    }
    if ($Case -eq 'menu-junction') {
        Assert-Shortcuts $app
        $menu = "$root\menu\ref"
        $backup = "$root\saved-menu"
        [IO.Directory]::Move($menu, $backup)
        $original = Get-TreeSnapshot $backup
        New-Item -Type Junction -Path $menu -Target $backup | Out-Null
        $junction = Get-ItemSnapshot $menu
    }
    Uninstall-Test $app
    Assert-UserPath $before (Read-UserPath) @()
    if ($git -and $sentinel -cne (Get-TreeSnapshot "$Parent\git")) { throw 'Changed adjacent Git' }
    if ($Case -eq 'desktop-occupied') {
        if ($desktop -cne (Get-ItemSnapshot $links[0])) { throw 'Lost occupied desktop name' }
        Remove-Item -LiteralPath $links[0]
    }
    if ($Case -eq 'menu-junction') {
        if ((Test-Path $links[0]) -or $original -cne (Get-TreeSnapshot $backup) -or
            $junction -cne (Get-ItemSnapshot $menu)) { throw 'Followed or removed menu junction' }
        [IO.Directory]::Delete($menu)
    }
    Set-ItemProperty "HKCU:\$testKey" PathFailure ''
}

function Invoke-OwnershipCase([string] $Setup, [string] $Target, [string] $FixtureRoot, [string] $Case) {
    $parent = "$FixtureRoot\$Case"
    $app = "$parent\ref"
    $control = "$app\.ref-setup"
    $bin = "$control\bin"
    $base = $silent + @("/ROOT=$parent", '/REFPATH=yes')
    $expected = @($bin)
    $exitCode = 0
    Set-TestPath Environment $null
    if ($Case -in $receiptCases) {
        Test-ReceiptCase $Setup $Case $parent
        return
    }
    switch ($Case) {
        'existing' {
            New-Item -Type Directory $app | Out-Null
            Set-TestPath Environment ('"' + $bin.ToUpperInvariant() + '\";')
            $expected = @()
        }
        { $_ -in $transactionCases } {
            New-Item -Type File -Force "$parent\git\cmd\keep" -Value 'keep' | Out-Null
            Set-TestPath Environment "$parent\git\cmd"
        }
        'machine' { Set-TestPath Machine $bin; $expected = @() }
        'empty' { Set-TestPath Environment '' }
        'process' { Set-TestPath Process $bin }
        'shortcuts' {
            New-Item -Type File -Force "$parent\another\keep" -Value 'shared' | Out-Null
            Set-TestPath Environment ('%LOCALAPPDATA%\Other;"C:\With Space\";;' + ('C:\Other;' * 130)) ExpandString
        }
        'notify' { Set-ItemProperty "HKCU:\$testKey" PathFailure $Case }
        { $_ -in 'write', 'race', 'verify', 'late-remote', 'uncertain' } {
            Set-TestPath Environment 'C:\Original'
            Set-ItemProperty "HKCU:\$testKey" PathFailure $Case
            $expected = @()
            $exitCode = 20
        }
    }
    $before = Read-UserPath
    if ($Case -in $handoffCases) {
        $base += '/LOG'
        $oldLogs = @(Get-SetupLogs)
    }
    Invoke-SetupCase $Setup $base $exitCode
    if ($Case -in 'race', 'uncertain') { $before = @{ Kind = 'String'; Raw = 'C:\Concurrent' } }
    Assert-UserPath $before (Read-UserPath) $expected
    Assert-Tree $app $fixtureArchive
    if ($exitCode -eq 20) { Invoke-Probe "$app\ref-gui.exe" '--report' 42 | Out-Null }
    if ($Case -eq 'uncertain') {
        $report = Invoke-Probe "$control\ref-maint.exe" entries-read 0
        if ($report -cnotmatch '^REFMAINT1 cmd=entries-read code=0 .* pending=1 os=0\r?\n\z') { throw 'Lost intent' }
        Invoke-SetupCase (Get-Uninstaller $app $fixtureKey) $silent $anyFailure
        Assert-UserPath $before (Read-UserPath) @()
        if (!(Test-Path "$bin\ref.exe") -or !(Test-Path $fixtureKey)) { throw 'Deleted pending installation' }
        return
    }
    Assert-Generation $app '0.0.1' $fixtureKey
    if ($Case -in 'existing', 'shortcuts') {
        $created = [int]($Case -ne 'existing')
        $locked = [IO.File]::Open("$control\run.lock", 'Open', 'Read', 'Read')
        try { $busy = Invoke-Probe "$control\ref-maint.exe" check 12 } finally { $locked.Dispose() }
        if ($busy -cnotmatch " created=$created .* os=32\r?\n\z") { throw 'Lost lock failure binding' }
    }
    if ($Case -in $handoffCases) {
        $installId = (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId
        $text = Read-NewSetupLog $oldLogs
        if (!$text.Contains("REFMAINT1 cmd=init code=0 field=none id=$installId created=1 ")) {
            throw 'Missing bound handoff installation'
        }
    }
    if ($Case -eq 'shortcuts') {
        Assert-Shortcuts $app
        Invoke-SetupCase $Setup $base $anyFailure
        Assert-Tree $app $fixtureArchive
        $unins = Get-Uninstaller $app $fixtureKey
        Test-UnownedMessage $app $unins
        Test-ShortPath $bin $unins
        $locked = [IO.File]::Open("$control\run.lock", 'Open', 'Read', 'Read')
        try { Invoke-SetupCase $unins $silent $anyFailure } finally { $locked.Dispose() }
        $original = [IO.File]::ReadAllBytes("$control\entries.json")
        [IO.File]::WriteAllText("$control\entries.json", 'broken')
        Invoke-SetupCase $unins $silent $anyFailure
        [IO.File]::WriteAllBytes("$control\entries.json", $original)
        Assert-UserPath $before (Read-UserPath) $expected
        Remove-Item -LiteralPath $links[0]
        [IO.File]::WriteAllText($links[0], 'replacement')
        [IO.File]::WriteAllText("$app\docs\mine.txt", 'personal')
        [IO.File]::WriteAllText("$app\README.md", 'modified')
    }
    if ($Case -eq 'frozen_removal') {
        Invoke-ExactTest ref_win_install 'txn::tests::frozen_removal'
        $report = Invoke-Probe "$control\ref-maint.exe" check 0
        if ($report -cnotmatch ' added=1 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=1 os=0\r?\n\z') {
            throw 'Expected a frozen removal with the original PATH receipt'
        }
        Assert-UserPath $before (Read-UserPath) $expected
        Assert-Tree $app $fixtureArchive
        Test-DisplayDrift $app
    }
    if ($Case -in $transactionCases) { Test-Generations $app $Case }
    Uninstall-Test $app -Notify:($Case -eq 'notify')
    if ($Case -in $handoffCases) {
        $text = [IO.File]::ReadAllText("$root\uninstall.log")
        if (!$text.Contains("REFMAINT1 cmd=remove-execute code=0 field=none id=$installId created=1 ")) {
            throw 'Missing bound handoff removal'
        }
    }
    Assert-UserPath $before (Read-UserPath) @()
    if ($Case -eq 'shortcuts') {
        if ([IO.File]::ReadAllText($links[0]) -cne 'replacement' -or (Test-Path $links[1]) -or (Test-Path $links[2]) -or
            [IO.File]::ReadAllText("$app\docs\mine.txt") -cne 'personal' -or
            [IO.File]::ReadAllText("$app\README.md") -cne 'modified' -or
            [IO.File]::ReadAllText("$parent\another\keep") -cne 'shared') { throw 'Ownership violation' }
    } elseif ($Case -in $transactionCases) {
        $left = @(Get-ChildItem -LiteralPath $app -Force -Recurse -File)
        if ($left.Count -ne 1 -or [IO.File]::ReadAllText("$app\docs\mine.txt") -cne 'personal' -or
            [IO.File]::ReadAllText("$parent\git\cmd\keep") -cne 'keep') { throw 'Wrong generation cleanup' }
    } elseif ($Case -eq 'existing') {
        if (!(Test-Path -LiteralPath $app -PathType Container)) { throw 'Removed pre-existing app directory' }
    } elseif (Test-Path $app) { throw "Residual app directory: $app" }
    Set-TestPath Process $null
    Set-TestPath Machine $null
    Set-ItemProperty "HKCU:\$testKey" PathFailure ''
}

function Invoke-ExactTest([string] $Binary, [string] $Name) {
    $result = Invoke-Probe "$inputs\$Binary.exe" @('--exact', $Name, '--nocapture', '--color', 'never') 0 -Seconds 300
    if ($result -cnotmatch "(?m)^test $([regex]::Escape($Name)) \.\.\. ok\r?$" -or
        $result -cnotmatch '(?m)^test result: ok\. 1 passed; 0 failed; 0 ignored;') {
        throw 'Expected exactly one passing test'
    }
}

function Get-HandoffSnapshot([string] $App) {
    $items = @(Get-ItemSnapshot $App)
    foreach ($item in Get-ChildItem -LiteralPath $App -Force) {
        if ($item.Name -ceq '.ref-setup') { continue }
        if ($item.PSIsContainer) { $items += Get-TreeSnapshot $item.FullName }
        else { $items += Get-ItemSnapshot $item.FullName }
    }
    foreach ($name in 'identity.json', 'entries.json', 'bin\ref.exe', 'ref-maint.exe') {
        $items += Get-ItemSnapshot "$App\.ref-setup\$name"
    }
    $items += Get-TreeSnapshot "$(Split-Path -Parent $App)\git"
    $items += Get-ItemSnapshot $fixtureArchive
    [Array]::Sort($items, [StringComparer]::Ordinal)
    return ($items -join "`n")
}

function Test-Handoff([string] $App, [string] $Case) {
    $tests = @('update::apply::tests::portable_registered_install_is_untouched')
    if ($Case -eq 'handoff') {
        # Claim uses the initial Committed decision; cancellation replaces it.
        $tests = 'update::apply::tests::portable_nested_install_is_untouched',
                 'update::apply::tests::startup_cleanup_is_a_gate',
                 'update::tests::managed_preflight_precedes_probe',
                 'update::resume::tests::claim_managed_once',
                 'update::managed::tests::cancel_partial_download'
    }
    $snapshot = Get-HandoffSnapshot $App
    $path = Read-UserPath
    foreach ($test in $tests) {
        Invoke-ExactTest ref_server $test
        Assert-Generation $App '0.0.1' $fixtureKey
        Assert-UserPath $path (Read-UserPath) @()
        if ($snapshot -cne (Get-HandoffSnapshot $App)) { throw "Unexpected handoff change: $test" }
    }
}

function Test-Generations([string] $App, [string] $Case) {
    if ($Case -eq 'generations') {
        New-FixtureArchive 2 | Out-Null
        New-FixtureArchive 3 | Out-Null
    }
    $mine = "$App\docs\mine.txt"
    [IO.File]::WriteAllText($mine, 'personal')
    $before = Read-UserPath
    $id = (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId
    $receipt = Get-ItemSnapshot "$App\.ref-setup\identity.json"
    $version = 1
    if ($Case -eq 'generations') {
        Invoke-ExactTest ref_win_install 'txn::tests::start_vectors'
        Assert-Generation $App '0.0.1' $fixtureKey
        Assert-Tree $App $fixtureArchive -Personal
        Invoke-ExactTest ownership managed_three_generations
        $version = 3
    } elseif ($Case -in $handoffCases) {
        Test-Handoff $App $Case
    } else {
        Invoke-ExactTest ownership $Case
        if ($Case -eq 'decision_reentry') { $version = 2 }
    }
    Assert-Generation $App "0.0.$version" $fixtureKey
    Invoke-Probe "$App\ref-gui.exe" '--report' 42 | Out-Null
    if ($receipt -cne (Get-ItemSnapshot "$App\.ref-setup\identity.json")) { throw 'Owner changed during recovery' }
    Assert-UserPath $before (Read-UserPath) @()
    if ($id -cne (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId -or
        [IO.File]::ReadAllText($mine) -cne 'personal') { throw 'Upgrade lost installation identity or user data' }
    Assert-Tree $App "$root\ref-all-v0.0.$version-$Target.zip" -Personal
}

function Test-RemovalGuards([string] $App) {
    $control = "$App\.ref-setup"
    $unins = Get-Uninstaller $App $fixtureKey
    $original = Get-TreeSnapshot $App
    $savedControl = "$root\original-control"
    [IO.Directory]::Move($control, $savedControl)
    Invoke-Probe "$App\ref-gui.exe" '--report' 40 | Out-Null
    [IO.Directory]::Move($savedControl, $control)
    $fresh = $false
    $mutex = [Threading.Mutex]::new($false, "Global\GDNDZZK.ref.Test.Entries.$TestSid", [ref]$fresh)
    try {
        if (!$fresh) { throw 'Unexpected concurrent fixture' }
        $log = "$root\mutex.log"
        Invoke-SetupCase $unins ($silent + "/LOG=$log") $anyFailure
        if (!(Select-String -LiteralPath $log -SimpleMatch 'REFMAINT1 cmd=remove-plan code=12 ')) {
            throw 'Setup entry mutex did not veto removal'
        }
    } finally { $mutex.Dispose() }
    foreach ($name in 'writer.lock', 'run.lock') {
        $lock = "$control\$name"
        [IO.File]::WriteAllBytes($lock, [byte[]]@(1))
        Invoke-SetupCase $unins $silent $anyFailure
        if ([IO.File]::ReadAllBytes($lock).Length -ne 1) { throw 'Repaired nonempty lock' }
        [IO.File]::WriteAllBytes($lock, [byte[]]::new(0))
    }
    $bin = "$control\bin"
    $saved = "$root\original-bin"
    [IO.Directory]::Move($bin, $saved)
    New-Item -Type Directory $bin | Out-Null
    [IO.File]::Move("$saved\ref.exe", "$bin\ref.exe")
    Invoke-SetupCase $unins $silent $anyFailure
    [IO.File]::Move("$bin\ref.exe", "$saved\ref.exe")
    [IO.Directory]::Delete($bin)
    [IO.Directory]::Move($saved, $bin)
    if ($original -cne (Get-TreeSnapshot $App)) { throw 'Rejected removal changed installation' }
    Assert-Generation $App '0.0.1' $fixtureKey
}

function Test-RemovalTail([string] $Name) {
    if ($Name -eq 'identity.json') {
        $portable = (New-Item -Type Directory "$root\便携 ~real\.ref-setup-old").FullName
        Copy-Item -LiteralPath "$inputs\gui.exe" -Destination "$portable\ref-gui.exe"
        Copy-Item -Path "$inputs\crt\*.dll" -Destination $portable
        $original = Get-TreeSnapshot $portable
        Invoke-Probe "$portable\ref-gui.exe" '--report' 41 | Out-Null
        if ((Test-Path $fixtureKey) -or $original -cne (Get-TreeSnapshot $portable)) { throw 'Portable startup wrote state' }
    }
    $parent = "$root\deny-$Name"
    $app = "$parent\ref"
    $control = "$app\.ref-setup"
    $before = Read-UserPath
    Invoke-SetupCase $offline ($silent + @("/ROOT=$parent", '/REFPATH=no')) 0
    Assert-Generation $app '0.0.1' $fixtureKey
    if ($Name -eq 'identity.json') {
        Invoke-Probe "$portable\ref-gui.exe" '--report' 41 | Out-Null
        if ($original -cne (Get-TreeSnapshot $portable)) { throw 'Portable startup changed independent files' }
        Test-RemovalGuards $app
    }
    $id = (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId
    $unins = Get-Uninstaller $app $fixtureKey
    $ledger = @{}
    foreach ($item in 'identity.json', 'entries.json', 'work', 'writer.lock', 'run.lock', 'owner.0', 'owner.1',
             'bin', 'bin\ref.exe', 'ref-maint.exe') {
        $ledger[$item] = Get-TestFileId "$control\$item"
    }
    $log = "$root\deny-$Name.log"
    $deny = [Fixture.FileIdentity]::DenyDelete("$control\$Name")
    try { Invoke-SetupCase $unins ($silent + "/LOG=$log") $anyFailure } finally { $deny.Dispose() }
    $text = [IO.File]::ReadAllText($log)
    $field = if ($Name -eq 'entries.json') { 'state' } else { 'work' }
    if ($text -cnotmatch "REFMAINT1 cmd=remove-plan code=0 field=none id=$id " -or
        $text -cnotmatch "REFMAINT1 cmd=remove-execute code=12 field=$field id=$id created=1 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=32\b") {
        throw 'Removal failed outside the reserved tail'
    }
    foreach ($item in $ledger.Keys) {
        if ($ledger[$item] -cne (Get-TestFileId "$control\$item")) { throw 'Lost removal ledger' }
    }
    $pending = Invoke-Probe "$control\ref-maint.exe" check 0
    if ($pending -cnotmatch "^REFMAINT1 cmd=check code=0 field=none id=$id created=1 .* pending=1 os=0\r?\n\z" -or
        (Test-Path "$app\ref.exe") -or (Get-Uninstaller $app $fixtureKey) -cne $unins) {
        throw 'Expected retryable Removing after payload deletion'
    }
    Uninstall-Test $app
    Assert-UserPath $before (Read-UserPath) @()
}

function Get-SetupLogs {
    Get-ChildItem -LiteralPath $env:TEMP -Force -File -Filter '*.txt' | ForEach-Object { $_.FullName }
}

function Read-NewSetupLog([string[]] $Old) {
    $logs = @(Get-SetupLogs | Where-Object { $_ -notin $Old })
    if ($logs.Count -ne 1) { throw 'Expected one new Setup log' }
    $text = [IO.File]::ReadAllText($logs[0])
    Remove-Item -LiteralPath $logs[0]
    return $text
}

function Read-GitControlPhase([string[]] $Old) {
    # Optional evidence only. Never consume the log or replace the original mismatch.
    try {
        if (!$script:temp.Equals($env:TEMP)) { return }
        Assert-DirectoryChain $script:temp
        $logs = @(Get-SetupLogs | Where-Object { $_ -notin $Old })
        if ($logs.Count -ne 1) { return }
        $path = $logs[0]
        if (![IO.Path]::GetExtension($path).Equals('.txt', [StringComparison]::OrdinalIgnoreCase)) { return }
        $id = Get-TestFileId $path
        if ($id -cnotmatch '\A[0-9A-F]{48}:1\z') { return }
        $pin = [Fixture.FileIdentity]::DenyDelete($path)
        try {
            $unsafe = [IO.FileAttributes]'Directory,ReparsePoint,Device,Offline'
            if (([IO.File]::GetAttributes($path) -band $unsafe) -or (Get-TestFileId $path) -cne $id) { return }
            $stream = [IO.File]::Open($path, 'Open', 'Read', 'Read')
            try {
                $length = $stream.Length
                if ($length -le 0 -or $length -gt 256KB) { return }
                $bytes = [byte[]]::new($length)
                $stream.ReadExactly($bytes, 0, $bytes.Length)
                if ($stream.Length -ne $length -or (Get-TestFileId $path) -cne $id) { return }
            } finally { $stream.Dispose() }
        } finally { $pin.Dispose() }
        if ($length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) {
            $encoding = [Text.UnicodeEncoding]::new($false, $false, $true)
            $offset = 2
        } else {
            $encoding = [Text.UTF8Encoding]::new($false, $true)
            $offset = 0
            if ($length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) {
                $offset = 3
            }
        }
        $text = $encoding.GetString($bytes, $offset, $bytes.Length - $offset)
        if ($text.Contains("`0") -or !$text.EndsWith("`n", [StringComparison]::Ordinal) -or
            [regex]::Matches($text, 'GitFixtureControlPhase=').Count -ne 1) { return }
        $stamp = '[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}'
        if ($text -cmatch "(?m)^[ \t]*(?:$stamp[ \t]+)?GitFixtureControlPhase=(?<phase>$script:gitControlPhases)[ \t]*\r?\n") {
            return $Matches['phase']
        }
    } catch { return }
}

function Assert-GitRefusal([string] $Case, [string] $Exe, [string[]] $Arguments) {
    $before = Read-UserPath
    $original = Get-TreeSnapshot $tools
    $old = @(Get-SetupLogs)
    $exitCode = if ($Case -eq 'reuse') { $anyFailure } else { 7 }
    Invoke-SetupCase $Exe ($Arguments + @('/LOG', '/LANG=en')) $exitCode
    $log = Read-NewSetupLog $old
    $hits = [regex]::Matches($log, 'GitFixture: (offline|hash|cancel)\b')
    if ($Case -eq 'reuse') {
        if ($hits.Count -or !$log.Contains('A usable Git installation already exists. PortableGit was not installed.')) {
            throw 'Expected Git reuse refusal'
        }
    } elseif ($hits.Count -ne 1 -or $hits[0].Groups[1].Value -cne $Case) {
        throw 'Wrong Git failure stage'
    }
    Assert-UserPath $before (Read-UserPath) @()
    if ((Test-Path $fixtureKey) -or $original -cne (Get-TreeSnapshot $tools)) { throw 'Modified existing tools' }
}

function Assert-Reuse {
    $fresh = "$root\duplicate"
    Assert-GitRefusal reuse $offline ($silent + @("/ROOT=$fresh", '/PORTABLEGIT=yes'))
    if (Test-Path -LiteralPath $fresh) { throw 'Selected download despite reusable Git' }
}

function Test-GitSelection {
    $parent = "$root\git-target"
    $request = $silent + @("/ROOT=$parent", '/PORTABLEGIT=yes')
    $tools = "$root\tools"
    foreach ($path in 'cmd\git.exe', 'bin\git.exe', 'mingw64\bin\git.exe', 'bin\bash.exe',
             'shim\git.cmd', 'Windows\System32\bash.exe', 'unix\sh.exe') {
        New-Item -Type File -Path "$tools\$path" -Force -Value 'not executable' | Out-Null
    }
    # A missing pair reaches the offline download (7); valid persistent pairs refuse a second Git.
    Set-TestPath Process "$tools\cmd"
    Set-TestPath Environment "$tools\Windows\System32;$tools\unix"
    Assert-GitRefusal offline $offline $request
    if ((Test-Path $parent) -and (Get-ChildItem -LiteralPath $parent -Force)) { throw 'Offline attempt left files' }
    Set-TestPath Process $null
    Set-TestPath Environment "$tools\shim"
    Invoke-SetupCase $offline ($request + '/GITPATH=yes') $anyFailure
    foreach ($sub in 'cmd', 'bin', 'mingw64\bin') {
        Set-TestPath Environment "$tools\$sub;$tools\cmd"
        Assert-Reuse
    }
    $before = Read-UserPath
    Invoke-SetupCase $offline ($silent + "/ROOT=$parent") 0
    Uninstall-Test "$parent\ref"
    Assert-UserPath $before (Read-UserPath) @()
    if ((Test-Path "$parent\git") -or [IO.File]::ReadAllText("$tools\cmd\git.exe") -cne 'not executable') {
        throw 'Took ownership of external Git'
    }
    Set-TestPath Environment $null
    foreach ($n in 1..4) {
        $base = "$root\Base$n"
        New-Item -Type Directory $base | Out-Null
        Copy-Item -LiteralPath $tools -Destination "$base\Git" -Recurse
        $snapshot = Get-TreeSnapshot $base
        Assert-Reuse
        if ($snapshot -cne (Get-TreeSnapshot $base)) { throw 'Modified standard Git' }
        Remove-Item -LiteralPath $base -Recurse -Force
    }
    foreach ($case in 'hash', 'cancel') {
        Assert-GitRefusal $case (New-Fixture $case) ($request + @('/GITPATH=yes','/REFPATH=yes'))
        if (Get-ChildItem -Force -LiteralPath $parent) { throw "Failed $case left files" }
        if ((Read-UserPath).Kind -ne 'Missing') { throw "Failed $case wrote PATH" }
    }
}

function Test-GitCommands([string] $Tree) {
    $expected = 'git version 2.56.1.windows.2'
    $runtime = if ($Target.StartsWith('aarch64')) { 'clangarm64' } else { 'ucrt64' }
    if ((Test-Path "$Tree\post-install.bat") -or !(Test-Path "$Tree\$runtime\bin\git.exe")) {
        throw 'Incomplete PortableGit initialization'
    }
    $bash = 'g=$(command -v git) && [[ ${g%.exe}.exe -ef ./cmd/git.exe || ${g%.exe}.exe -ef ./{runtime}/bin/git.exe ]] && git --version'
    Push-Location $Tree
    $old = $env:PATH
    try {
        $env:PATH = "$Tree\cmd;$env:SystemRoot\System32"
        if ((Get-Command git.exe -CommandType Application).Source -ne "$Tree\cmd\git.exe") { throw 'External Git' }
        $actual = & "$Tree\cmd\git.exe" --version
        if ($LASTEXITCODE -ne 0 -or $actual -cne $expected) { throw 'Unexpected Git version' }
        $actual = & "$Tree\bin\bash.exe" --noprofile --norc -c ($bash.Replace('{runtime}', $runtime))
        if ($LASTEXITCODE -ne 0 -or $actual -cne $expected) { throw 'Unexpected Git via Bash' }
        $execPath = & "$Tree\cmd\git.exe" --exec-path
        if ($LASTEXITCODE -ne 0 -or [IO.Path]::GetFullPath($execPath) -ne "$Tree\$runtime\libexec\git-core") {
            throw 'Git runtime is not from the deployed tree'
        }
    } finally {
        $env:PATH = $old
        Pop-Location
    }
}

function Get-ItemSnapshot([string] $Path) {
    $node = Get-Item -Force -LiteralPath $Path
    $record = "$Path|$(Get-TestFileId $Path)|$($node.Attributes)"
    if ($node.Attributes -band [IO.FileAttributes]::ReparsePoint) { return "$record|$($node.LinkTarget)" }
    if (!$node.PSIsContainer) { $record += '|' + (Get-FileHash -LiteralPath $Path).Hash }
    foreach ($stream in Get-Item -LiteralPath $Path -Stream '*' -Force) {
        if ($stream.Stream -ceq ':$DATA') { continue }
        $record += '|' + $stream.Stream + ':' + (Get-ByteDigest ([IO.File]::ReadAllBytes("${Path}:$($stream.Stream)")))
    }
    return $record
}

function Get-TreeSnapshot([string] $Tree) {
    $items = @(Get-ItemSnapshot $Tree)
    foreach ($node in Get-ChildItem -LiteralPath $Tree -Force -Recurse) {
        $items += Get-ItemSnapshot $node.FullName
    }
    [Array]::Sort($items, [StringComparer]::Ordinal)
    return ($items -join "`n")
}

function Assert-PortableResult([string] $Tree, [hashtable] $Evidence, [string] $Phase) {
    $expected = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
    foreach ($item in $Evidence.records.GetEnumerator()) { $expected.Add($item.Key, $item.Value) }
    if ($Phase -ne 'before-init') {
        [void]$expected.Remove('post-install.bat')
        if ($Phase -ne 'post-failure') {
            $hash = Get-ByteDigest ([Text.Encoding]::ASCII.GetBytes('initialized'))
            $expected.Add('init.ok', "F|init.ok|11|$hash")
        }
    }
    foreach ($node in Get-ChildItem -Force -Recurse -LiteralPath $Tree) {
        $path = $node.FullName
        $rel = [IO.Path]::GetRelativePath($Tree, $path).Replace('\', '/')
        if ($node.Attributes -band [IO.FileAttributes]'ReparsePoint,Hidden,System') { throw 'Unexpected archive metadata' }
        if (Get-Item -Force -LiteralPath $path -Stream '*' | Where-Object { $_.Stream -cne ':$DATA' }) {
            throw 'Unexpected archive stream'
        }
        $record = "D|$rel"
        if (!$node.PSIsContainer) {
            if (!(Get-TestFileId $path).EndsWith(':1')) { throw 'Unexpected archive link' }
            $hash = (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
            $record = "F|$rel|$($node.Length)|$hash"
        }
        if (!$record.Equals($expected[$rel]) -or !$expected.Remove($rel)) { throw 'Unexpected synthetic entry' }
    }
    if ($expected.Count) { throw 'Missing synthetic entries' }
}

function Assert-NoEntries([string] $App, [hashtable] $Before) {
    Assert-UserPath $Before (Read-UserPath) @()
    foreach ($link in $links) { if (Test-Path -LiteralPath $link) { throw 'Unexpected shortcut' } }
    if (!$App) {
        if (Test-Path $fixtureKey) { throw 'Unexpected installation' }
        return
    }
    Assert-Generation $App '0.0.1' $fixtureKey
    Assert-Tree $App $fixtureArchive
    $report = Invoke-Probe "$App\.ref-setup\ref-maint.exe" entries-read 0
    if ($report -cnotmatch ' added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=0\r?\n\z') {
        throw 'Unexpected entry receipt'
    }
}

function Test-SliceFailures([string] $Control) {
    $parent = (New-Item -Type Directory "$root\bounds").FullName
    $request = $silent + @('/LOG','/LANG=en',"/ROOT=$parent",'/REFPATH=yes','/PORTABLEGIT=yes','/GITPATH=yes')
    $before = Read-UserPath
    $source = "$root\git-fixture.bin"
    $expected = @{
        'start-minus' = 'path: H'; 'start-plus' = 'path: H'; 'bad-offset' = 'path: O'; 'bad-size' = 'path: N'
        'bad-slice' = 'payload.7z'; 'slice-cancel' = 'PortableGit installation cancelled.'
        'tail' = 'PortableGit SHA-256 mismatch.'; 'truncated' = 'git-fixture.bin'; 'sharing' = 'git-fixture.bin'
    }
    foreach ($case in $expected.Keys) {
        $exe = if ($case -in 'tail','truncated','sharing') { $Control } else { New-Fixture $case }
        $old = @(Get-SetupLogs)
        $held = $null
        try {
            if ($case -eq 'sharing') { $held = [IO.File]::Open($source, 'Open', 'Read', 'None') }
            if ($case -eq 'tail') {
                $bytes = $synthetic.bytes.Clone()
                $bytes[-1] = 0
                [IO.File]::WriteAllBytes($source, $bytes)
            }
            if ($case -eq 'truncated') { [IO.File]::WriteAllBytes($source, [byte[]]::new(31)) }
            Invoke-SetupCase $exe $request 7
        } finally {
            if ($held) { $held.Dispose() }
            if ($case -in 'truncated','tail') { [IO.File]::WriteAllBytes($source, $synthetic.bytes) }
        }
        $log = Read-NewSetupLog $old
        if (!$log.Contains($expected[$case]) -or (Get-ChildItem -Force -LiteralPath $parent)) { throw 'Slice gate missed' }
        Assert-NoEntries '' $before
    }
}

function Wait-GitBarrier($Process, [string] $Point, [string] $Parent) {
    $ready = "$root\git-$Point.ready"
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($Process.HasExited -or $timer.Elapsed.TotalSeconds -ge 120) { throw 'Missing Git barrier' }
        if ([IO.File]::Exists($ready)) {
            try { $signal = [IO.File]::ReadAllBytes($ready) } catch [IO.IOException] {
                # CREATE_NEW may be visible while the writer still holds its exclusive handle.
                if (($_.Exception.HResult -band 65535) -ne 32) { throw }
                continue
            }
            if (![Text.Encoding]::ASCII.GetString($signal).Equals($Point)) { throw 'Wrong Git barrier' }
            $dirs = @(Get-ChildItem -LiteralPath $Parent -Force -Directory -Filter '.git-*')
            if ($dirs.Length -ne 1 -or $dirs[0].Name -cnotmatch '\A\.git-[0-9a-fA-F]{16}\z') { throw 'Wrong stage' }
            Assert-DirectoryChain $dirs[0].FullName
            return $dirs[0].FullName
        }
        Start-Sleep -Milliseconds 50
    } while ($true)
}

function Set-GitMutation([string] $Kind, [string] $Stage, [string] $Final, [string] $Outside) {
    $marker = "$Stage\sentinel.txt"
    switch ($Kind) {
        'none' { return }
        'source' { }
        'target' { $marker = "$Final\sentinel.txt" }
        { $_ -in 'case-source','case-target' } {
            $dir = if ($Kind -eq 'case-source') { "$Stage\cmd" } else { $Final }
            $old = if ($Kind -eq 'case-source') { "$dir\git.exe" } else { "$dir\LICENSE.txt" }
            $marker = if ($Kind -eq 'case-source') { "$dir\GIT.EXE" } else { "$dir\license.txt" }
            $id = Get-TestFileId $old
            [IO.File]::Move($old, "$dir\other-name")
            [IO.File]::Move("$dir\other-name", $marker)
            if ((Get-TestFileId $marker) -cne $id) { throw 'Case change replaced file' }
            return $marker
        }
        'hidden' { $marker = "$Stage\docs\hidden.txt" }
        'post' { $marker = "$Stage\etc\post-install\x.post" }
        'dll' { $marker = "$Stage\extra.dll" }
        'empty' { return (New-Item -Type Directory "$Stage\docs\empty").FullName }
        'missing' { Remove-Item -LiteralPath "$Stage\bin\bash.exe"; return }
        'stream' {
            $marker = "$Stage\LICENSE.txt"
            [IO.File]::WriteAllText("${marker}:extra", 'private')
            return $marker
        }
        'junction' { return (New-Item -Type Junction -Path "$Stage\docs\extra" -Target $Outside).FullName }
        'hardlink' {
            $marker = "$Stage\LICENSE.txt"
            New-Item -Type HardLink -Path "$Outside\linked" -Target $marker | Out-Null
            return $marker
        }
        'content' {
            $marker = "$Stage\LICENSE.txt"
            $data = [IO.File]::ReadAllBytes($marker)
            $data[0] = $data[0] -bxor 1
            [IO.File]::WriteAllBytes($marker, $data)
            return $marker
        }
        { $_ -in 'bat','replace','moved' } {
            $marker = if ($Kind -eq 'bat') { "$Stage\post-install.bat" }
                      elseif ($Kind -eq 'moved') { "$Final\LICENSE.txt" } else { "$Stage\LICENSE.txt" }
            $id = Get-TestFileId $marker
            [IO.File]::Move($marker, "$Outside\original")
            [IO.File]::Copy("$Outside\original", $marker)
            if ((Get-TestFileId $marker) -ceq $id) { throw 'Replacement reused ID' }
            if ($Kind -eq 'bat') { [IO.File]::WriteAllText($marker, 'unexpected') }
            return $marker
        }
        default { throw 'Unknown injection' }
    }
    New-Item -Type File -Path $marker -Value ([guid]::NewGuid().ToString('N')) | Out-Null
    if ($Kind -eq 'hidden') { [IO.File]::SetAttributes($marker, 'Hidden') }
    return $marker
}

function Test-PortableOwnership([string] $Case, [bool] $Real) {
    if ($Real) { throw 'Real archives are not authorized' }
    $profile, $kind = $Case.Split(':')
    $point = switch ($profile) {
        'bad-tree' { 'before-bind' }
        'init' { 'before-init' }
        'post' { 'after-init' }
        'publish' { 'after-move' }
        'extract-cancel' { 'extract' }
        default { $profile }
    }
    if (!$gitSetups.ContainsKey($profile)) { $gitSetups[$profile] = New-Fixture $profile }
    $parent = (New-Item -Type Directory "$root\应用 $profile-$kind").FullName
    $outside = (New-Item -Type Directory "$parent\other").FullName
    [IO.File]::WriteAllText("$outside\keep", 'personal')
    $final = "$parent\git"
    $parentID = Get-TestFileId $parent
    $control = $profile -eq 'control'
    if (!$control) {
        New-Item -Type Directory $final | Out-Null
        $finalID = Get-TestFileId $final
    }
    $expected = if ($point -in 'before-move','after-move','undo','control') { 20 } else { 7 }
    $before = Read-UserPath
    $old = @(Get-SetupLogs)
    $request = $silent + @('/LOG','/LANG=en',"/ROOT=$parent",'/REFPATH=yes','/PORTABLEGIT=yes','/GITPATH=yes')
    $outsideSnapshot = Get-TreeSnapshot $outside
    $signal = "$root\git-$point"
    if ((Test-Path "$signal.ready") -or (Test-Path "$signal.go")) { throw 'Stale Git barrier' }
    $process = Start-SetupCase $gitSetups[$profile] $request
    $marker = $stage = $null
    try {
        if (!$control) {
            $stage = Wait-GitBarrier $process $point $parent
            $stageID = Get-TestFileId $stage
            switch ($point) {
                'extract' {
                    $part = @(Get-ChildItem -LiteralPath $stage -Recurse -Force -File)
                    if (!$part.Count -or $part.Count -ge 10) { throw 'Not a partial extraction' }
                }
                { $_ -in 'before-bind','before-init' } { Assert-PortableResult $stage $synthetic before-init }
                'after-init' {
                    $phase = if ($profile -eq 'post') { 'post-failure' } else { 'after-init' }
                    Assert-PortableResult $stage $synthetic $phase
                }
                'before-move' { Assert-PortableResult $stage $synthetic after-init }
                'after-move' {
                    $moved = @(Get-ChildItem -LiteralPath $final -Force -Recurse -File)
                    if ($moved.Count -ne 1 -or $moved[0].Name -cne 'LICENSE.txt') { throw 'Expected first file moved' }
                }
                'undo' { Assert-PortableResult $final $synthetic published }
            }
            $marker = Set-GitMutation $kind $stage $final $outside
            if ($marker) { $sentinel = Get-ItemSnapshot $marker }
            if ($point -eq 'before-bind') { $unbound = Get-TreeSnapshot $stage }
            $outsideSnapshot = Get-TreeSnapshot $outside
            [IO.File]::Open("$signal.go", 'CreateNew', 'Write', 'None').Dispose()
        }
        $actual = Wait-Result $process 240
        if ($actual -isnot [int]) { throw 'Wrong Git transaction outcome' }
        if ($actual -ne $expected) {
            $category = switch ($actual) {
                0 { '0' }
                7 { '7' }
                20 { '20' }
                21 { '21' }
                { $_ -in 1,2,3,4,5,6,8,9 } { 'inno-other' }
                default { 'other' }
            }
            $candidate = $script:gitOutcomeFormat -f $Case, $expected, $category
            if (!$EvidenceOnly -and $script:fixtureStage -is [string] -and $script:fixtureStage.Equals('git') -and
                $Case.Equals('control:none') -and $expected -eq 20 -and $actual -eq 7) {
                $controlPhase = Read-GitControlPhase $old
                if ($controlPhase) { $candidate += " phase=$controlPhase" }
            }
            if ($candidate -cmatch "\A$script:gitOutcomeFrame\z") {
                $frame = Format-GitOutcome $Matches
                $failure = [InvalidOperationException]::new('Wrong Git transaction outcome')
                $failure.Data['GitOutcome'] = $frame
                throw $failure
            }
            throw 'Wrong Git transaction outcome'
        }
    } finally {
        if (!$process.HasExited) { $process.Kill($true); $process.WaitForExit() }
    }
    $log = Read-NewSetupLog $old
    if (!$control) { Remove-Item -LiteralPath "$signal.ready", "$signal.go" }
    $verified = $log.Contains('GitFixture: verified publication; rolling back before commit')
    if ($verified -ne ($control -or $point -eq 'undo') -or $log.Contains('GitFixture timeout:')) {
        if (!$EvidenceOnly -and $script:fixtureStage -is [string] -and $script:fixtureStage.Equals('git') -and
            $log -is [string] -and $verified -is [bool]) {
            $timeout = [int]($log.Contains('GitFixture timeout:'))
            if ($log.Contains('PortableGit publish: ')) {
                if ($log.Contains('PortableGit publish: Unsafe or changed PortableGit path: ')) {
                    $publish = 'unsafe'
                } elseif ($log.Contains('PortableGit publish: PortableGit: partial publish fixture')) {
                    $publish = 'partial'
                } elseif ($log.Contains('PortableGit publish: GitFixture timeout: ')) {
                    $publish = 'timeout'
                } else {
                    $publish = 'other'
                }
            } elseif ($log.Contains('Installation result 20: Git, Git Bash or the persistent PATH changed during installation.')) {
                $publish = 'select'
            } elseif ($log.Contains('Installation result 20: Could not install PortableGit: ')) {
                $publish = 'bound'
            } else {
                $publish = 'absent'
            }

            if ($log.Contains('PortableGit rollback: ')) {
                $rollback = 'outer'
            } else {
                $fileRollback = $log.Contains('PortableGit file rollback: ')
                $dirRollback = $log.Contains('PortableGit directory rollback: ')
                if ($fileRollback -and $dirRollback) { $rollback = 'both' }
                elseif ($fileRollback) { $rollback = 'file' }
                elseif ($dirRollback) { $rollback = 'dir' }
                elseif ($log.Contains('PortableGit: check files left in: ')) { $rollback = 'notice' }
                else { $rollback = 'none' }
            }

            $candidate = $script:gitLogFormat -f $Case, [int]$verified, $timeout, $publish, $rollback
            $controlRefusal = $Case.Equals('control:none') -and $expected -eq 20 -and $actual -eq 20 -and
                !$verified -and $timeout -eq 0 -and $publish -ceq 'unsafe'
            $singleMarker = $controlRefusal -and !$log.Contains("`0") -and $log.EndsWith("`n", [StringComparison]::Ordinal) -and
                [regex]::Matches($log, 'GitFixtureControlPhase=').Count -eq 1
            $stamp = '[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}'
            if ($singleMarker -and $log -cmatch "(?m)^[ \t]*(?:$stamp[ \t]+)?GitFixtureControlPhase=(?<phase>$script:gitPublishPhases)[ \t]*\r?\n") {
                $candidate += ' phase=' + $Matches['phase']
            }
            if ($candidate -cmatch "\A$script:gitOutcomeFrame\z") {
                $frame = Format-GitOutcome $Matches
                $failure = [InvalidOperationException]::new('Unexpected publication result')
                $failure.Data['GitOutcome'] = $frame
                throw $failure
            }
        }
        throw 'Unexpected publication result'
    }
    if ($expected -eq 20 -and !$log.Contains('PortableGit publish: ')) { throw 'Missing publication attempt' }
    if ($profile -eq 'init' -and !$log.Contains('PortableGit: initialization failure fixture')) { throw 'Missed init' }
    if ($profile -eq 'publish' -and !$log.Contains('PortableGit: partial publish fixture')) { throw 'Missed move' }
    if ($expected -eq 20) {
        Assert-NoEntries "$parent\ref" $before
        Uninstall-Test "$parent\ref"
    }
    Assert-NoEntries '' $before
    if ((Test-Path "$parent\ref") -or (Get-TestFileId $parent) -cne $parentID -or
        $outsideSnapshot -cne (Get-TreeSnapshot $outside)) { throw 'Changed adjacent files' }
    if ($control) {
        if (Test-Path $final) { throw 'Unexpected target directory' }
    } else {
        if ((Get-TestFileId $final) -cne $finalID) { throw 'Replaced existing target' }
        $left = @(Get-ChildItem -LiteralPath $final -Force -Recurse)
        $count = if ($kind -in 'target','moved','case-target') { 1 } else { 0 }
        if ($left.Count -ne $count) { throw 'Unexpected published items' }
    }
    if ($marker -and $sentinel -cne (Get-ItemSnapshot $marker)) { throw 'Lost sentinel' }
    if ($kind -in 'case-source','case-target' -and
        (!([IO.Directory]::GetFiles((Split-Path -Parent $marker)) -ccontains $marker) -or
         !$log.Contains('PortableGit: check files left in: '))) { throw 'Lost case change or retention notice' }
    if ($point -eq 'before-bind' -and $unbound -cne (Get-TreeSnapshot $stage)) { throw 'Claimed unbound tree' }
    $remaining = @(Get-ChildItem -LiteralPath $parent -Force -Filter '.git-*')
    if ($point -in 'extract','before-bind' -or ($marker -and $marker.StartsWith("$stage\"))) {
        if ($remaining.Count -ne 1 -or (Get-TestFileId $stage) -cne $stageID -or
            !$log.Contains("PortableGit: check files left in: $stage")) { throw 'Missing retention evidence' }
    } elseif ($remaining.Count) { throw 'Unexpected rollback residue' }
}

function Test-GitRace([string] $Exe, [string] $Point) {
    $parent = (New-Item -Type Directory "$root\$Point").FullName
    $machine = "HKCU:\$testKey\Machine"
    $late = "$root\late-git"
    foreach ($path in 'cmd\git.exe','bin\bash.exe') {
        New-Item -Type File -Force "$late\$path" -Value 'personal' | Out-Null
    }
    $snapshot = Get-TreeSnapshot $late
    Set-TestPath Machine $null
    Set-TestPath Environment '%TOOLSDIR%\cmd' ExpandString
    Set-ItemProperty $machine TOOLSDIR "$root\empty"
    Set-ItemProperty "HKCU:\$testKey" PathFailure $Point
    $before = Read-UserPath
    try {
        Invoke-SetupCase $Exe ($silent + @("/ROOT=$parent",'/REFPATH=yes','/PORTABLEGIT=yes','/GITPATH=yes')) 20
        if ((Get-ItemPropertyValue $machine TOOLSDIR) -cne $late) { throw 'Git race did not occur' }
        Assert-NoEntries "$parent\ref" $before
        if ($Point -eq 'git-after') { $saved = Get-TreeSnapshot "$parent\git" }
        elseif (Test-Path "$parent\git") { throw 'Published despite race' }
        Uninstall-Test "$parent\ref"
        Assert-NoEntries '' $before
        if ($Point -eq 'git-after' -and $saved -cne (Get-TreeSnapshot "$parent\git")) { throw 'Changed Git' }
        if ($snapshot -cne (Get-TreeSnapshot $late)) { throw 'Changed external tools' }
    } finally {
        Remove-ItemProperty $machine TOOLSDIR
        Set-ItemProperty "HKCU:\$testKey" PathFailure ''
        Set-TestPath Environment $null
    }
}

function Test-PortableGit {
    $parent = "$root\应用 工具"
    $app = "$parent\ref"
    $tree = "$parent\git"
    $request = $silent + @("/ROOT=$parent", '/PORTABLEGIT=yes', '/GITPATH=yes', '/REFPATH=yes')
    Set-TestPath Environment 'C:\Before'
    $before = Read-UserPath
    Invoke-SetupCase (New-Fixture init) $request 7
    Assert-UserPath $before (Read-UserPath) @()
    if (Get-ChildItem -LiteralPath $parent -Force) { throw 'Initialization failure left files' }
    New-Item -Type Directory $tree | Out-Null
    Invoke-SetupCase (New-Fixture publish) $request 20
    Uninstall-Test $app
    Assert-UserPath $before (Read-UserPath) @()
    if (Get-ChildItem -LiteralPath $tree -Force) { throw 'Partial Git move was not reversed' }
    Invoke-SetupCase (New-Fixture real) $request 0
    Assert-UserPath $before (Read-UserPath) @("$app\.ref-setup\bin", "$tree\cmd")
    Test-GitCommands $tree
    [IO.File]::WriteAllText("$tree\user-file", 'keep')
    $snapshot = Get-TreeSnapshot $tree
    Set-TestPath Environment ((Read-UserPath).Raw + ';C:\After')
    $held = [IO.File]::Open("$tree\cmd\git.exe", 'Open', 'Read', 'None')
    try { Uninstall-Test $app } finally { $held.Dispose() }
    Assert-UserPath $before (Read-UserPath) @("$tree\cmd", 'C:\After')
    if ($snapshot -cne (Get-TreeSnapshot $tree)) { throw 'Uninstall changed Git' }
    Test-GitCommands $tree
}

function Test-PersistentShadow([string[]] $Arguments, [string] $Bin) {
    # Only the disposable standard user's HKCU, never the runner account or HKLM.
    $name = 'REF_SETUP_TEST_TOOLS'
    $dir = "$root\persistent"
    New-Item -Type File -Force "$dir\ref.cmd" | Out-Null
    $before = Read-UserPath Environment
    $test = @{ Kind = 'ExpandString'; Raw = "%$name%" }
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        if ($key.GetValueNames() -contains $name -or (Test-Path "Env:$name")) { throw 'Variable already exists' }
        $key.SetValue($name, $dir, 'String')
        $key.SetValue('Path', $test.Raw, $test.Kind)
        Set-Item "Env:$name" $Bin
        try {
            Invoke-SetupCase $Setup $Arguments $anyFailure
            if (Test-Path $productionKey) { throw 'Shadowed installation registered' }
        } finally {
            Assert-UserPath $test (Read-UserPath Environment) @()
            if ($key.GetValueKind($name) -ne 'String' -or $key.GetValue($name) -cne $dir -or
                [Environment]::GetEnvironmentVariable($name) -cne $Bin) { throw 'Variable ownership changed' }
            if ($before.Kind -eq 'Missing') { $key.DeleteValue('Path') }
            else { $key.SetValue('Path', $before.Raw, $before.Kind) }
            $key.DeleteValue($name)
            Remove-Item "Env:$name"
            Assert-UserPath $before (Read-UserPath Environment) @()
        }
    } finally { $key.Dispose() }
}

function Test-Production {
    $parent = "$root\首装 产品"
    $app = "$parent\ref"
    $version = [IO.File]::ReadAllText("$inputs\version")
    $archive = $Setup.Replace('ref-setup-', 'ref-all-') -replace '\.exe$', '.zip'
    $before = Read-UserPath Environment
    $argsBase = $silent + @("/ROOT=$parent", '/REFPATH=yes')
    Test-PersistentShadow $argsBase "$app\.ref-setup\bin"
    Invoke-SetupCase $Setup $argsBase 0
    Assert-Generation $app $version $productionKey
    Assert-Tree $app $archive
    Assert-UserPath $before (Read-UserPath Environment) @("$app\.ref-setup\bin")
    foreach ($entry in 'ref.exe', 'ref-gui.exe', 'ref-server.exe', 'ref-web.exe', '.ref-setup\bin\ref.exe') {
        $display = Invoke-Probe "$app\$entry" '--version' 0
        if (!$display.Contains($version)) { throw "Wrong version from $entry" }
    }
    Invoke-SetupCase $Setup $argsBase $anyFailure
    Assert-Tree $app $archive
    Uninstall-Test $app $productionKey
    Assert-UserPath $before (Read-UserPath Environment) @()
    if (Get-ChildItem -LiteralPath $parent -Force) { throw 'Production uninstall left files' }
}

if (!$TestSid) {
    Invoke-DisposableUser
    return
}

trap {
    if (!$TestSid) { break }
    if (!$EvidenceOnly -and $_.Exception.Message -cmatch "\A$script:isccFrame\z") {
        [Console]::Out.WriteLine(($script:isccFormat -f $Matches[1], $Matches[2], $Matches[3], $Matches[4]))
    } elseif (!$EvidenceOnly -and $_.Exception.Message -cmatch "\A$script:isccWarningFrame\z") {
        [Console]::Out.WriteLine(($script:isccWarningFormat -f $Matches[1], $Matches[2], $Matches[3], $Matches[4], $Matches[5]))
    } elseif (!$EvidenceOnly -and $script:fixtureStage -is [string] -and $script:fixtureStage -cmatch '\Agit\z' -and
        ($gitOutcome = $_.Exception.GetBaseException().Data['GitOutcome']) -is [string] -and
        $gitOutcome -cmatch "\A$script:gitOutcomeFrame\z") {
        $frame = Format-GitOutcome $Matches
        [Console]::Out.WriteLine($frame)
    } elseif ($EvidenceOnly -and $_.Exception.Message -cmatch '\AReview candidate: observed S=([0-9]+)\z') {
        [Console]::Out.WriteLine("Review candidate: observed S=$($Matches[1])")
    } else {
        $stage = 'bootstrap'
        if ($script:fixtureStage -is [string] -and $script:fixtureStage -cmatch "\A($script:fixtureStages)\z") {
            $stage = $Matches[1]
        }
        $line = 0
        if ($null -ne $_.InvocationInfo -and $_.InvocationInfo.ScriptLineNumber -cmatch '\A[0-9]{1,6}\z') {
            $line = $_.InvocationInfo.ScriptLineNumber
        }
        [Console]::Out.WriteLine("Fixture error stage=$stage line=$line")
    }
    exit 1
}
$script:fixtureStage = 'identity'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
$inputs = (Get-Item -LiteralPath "$PSScriptRoot\..\..").FullName
if ($identity.User.Value -cne $TestSid -or $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
    $env:USERNAME -cnotmatch '^refCI[0-9a-f]{12}$' -or $inputs -ne "$env:ProgramData\$env:USERNAME" -or
    $env:LOCALAPPDATA -ne [Environment]::GetFolderPath('LocalApplicationData') -or
    !(Test-Path "Registry::HKEY_USERS\$TestSid")) { throw 'Expected disposable standard user with loaded profile' }
if (!$Commit) { throw 'Missing commit' }
$script:fixtureStage = 'root'
Initialize-FixtureNative
$root = New-PrivateDirectory (Join-Path $env:LOCALAPPDATA $FixtureRoot) $TestSid
$temp = New-PrivateDirectory "$root\temporary" $TestSid
$env:TEMP = $temp
$env:TMP = $temp
if (![string]::Equals([IO.Path]::GetTempPath().TrimEnd('\'), $temp, [StringComparison]::Ordinal)) {
    throw 'Unexpected temporary directory'
}
Assert-ArchiveTool "$PSScriptRoot\7zr.exe"
if ($EvidenceOnly) {
    $script:fixtureStage = 'git'
    $report = Read-PortableEvidence $Target "$root\evidence"
    $script:fixtureStage = 'final'
    Complete-Suite $report
    return
}
$fixtureKey = "HKCU:\$uninstall\GDNDZZK.ref.Test_is1"
$productionKey = "HKCU:\$uninstall\GDNDZZK.ref_is1"
if ((Test-Path $fixtureKey) -or (Test-Path $productionKey) -or (Test-Path "HKCU:\$testKey")) {
    throw 'Not a fresh user'
}
$links = "$root\desktop\ref.lnk", "$root\menu\ref\ref.lnk", "$root\menu\ref\Open ref folder.lnk"
New-Item -Type Directory "$root\desktop", "$root\menu" | Out-Null
$machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$userPath = Read-UserPath Environment
if ($RealArchive) { Test-Production }
$script:fixtureStage = 'exact'
Invoke-ExactTest maint-tests 'cli::tests::fixed_report'
foreach ($name in 'txn::tests::remove_twice', 'txn::tests::ready_gate', 'txn::tests::plan_matrix',
         'store::tests::guard_vectors', 'store::tests::interrupt_each_boundary', 'entries::tests::bounded_frames',
         'entries::tests::interrupt_receipt', 'entries::tests::literal_link_target',
         'entries::tests::menu_requires_both_verified_targets_and_the_original_directory',
         'entries::tests::shortcut_parent_changed') {
    Invoke-ExactTest ref_win_install $name
}
Invoke-ExactTest ref_win_install 'entries::tests::fixture_uses_only_compiled_folders_and_serializes_in_memory'
Invoke-ExactTest ref_win_install 'entries::tests::same_bytes_or_same_id_alone_do_not_authorize_deletion'
$script:fixtureStage = 'launcher'
Test-Launcher
$script:fixtureStage = 'manifest'
$fixtureArchive = New-FixtureArchive 1
$common = Get-FixtureDefines $Target
$script:fixtureStage = 'compile'
$offline = New-Fixture offline
$edge = New-Fixture path-edges
$script:fixtureStage = 'preflight'
Initialize-RawPathNative
Test-RawPathReads $edge
Test-Preflight
Test-PathDependencies
$script:fixtureStage = 'git'
Test-GitSelection
$synthetic = New-GitArchive
$gitSetups = @{ control = New-Fixture control }
Test-SliceFailures $gitSetups.control
foreach ($case in 'control:none','init:none','post:none','publish:none',
         'extract-cancel:none','extract-cancel:source','extract:source',
         'before-bind:hidden','before-bind:empty','before-bind:post','before-bind:bat',
         'before-bind:missing','before-bind:content','before-bind:stream','before-bind:hardlink','before-bind:junction',
         'bad-tree:none','before-init:replace','before-init:case-source','before-init:source','after-init:dll',
         'before-move:source','before-move:target','after-move:source','after-move:target','after-move:moved',
         'after-move:case-source','undo:source','undo:target','undo:moved','undo:case-target') {
    Test-PortableOwnership $case $false
}
Test-GitRace $gitSetups.control git-before
$script:fixtureStage = 'ownership'
$handoffCases = 'handoff', 'handoff\portable\docs'
$transactionCases = @('generations', 'lost_latest', 'decision_reentry', 'rollback_positions', 'work_residue') + $handoffCases
$receiptCases = 'init-bound', 'commit-sync-once', 'commit-sync-twice', 'plan-reread', 'git-only', 'ref-existing-git',
                'report-no-id', 'report-wrong-id', 'report-created', 'report-flags', 'report-code',
                'report-remove-desktop', 'report-remove-menu', 'desktop-occupied', 'menu-junction'
foreach ($case in @('existing', 'machine', 'empty', 'process', 'race', 'write', 'verify', 'notify', 'late-remote') + $transactionCases) {
    $script:fixtureStage = if ($case -in $handoffCases) { 'handoff' } else { 'ownership' }
    Invoke-OwnershipCase $offline $Target $root $case
}
$script:fixtureStage = 'removal'
Invoke-OwnershipCase $offline $Target $root frozen_removal
foreach ($item in 'identity.json', 'entries.json', 'work', 'owner.0', 'owner.1') { Test-RemovalTail $item }
$script:fixtureStage = 'compile'
$shortcuts = New-Fixture shortcuts
$script:fixtureStage = 'ownership'
foreach ($case in $receiptCases) {
    $installer = if ($case -in 'desktop-occupied', 'menu-junction') { $shortcuts } else { $offline }
    Invoke-OwnershipCase $installer $Target $root $case
}
Invoke-OwnershipCase $shortcuts $Target $root shortcuts
if ($RealArchive) { throw 'Release verification requires reviewed PortableGit evidence' }
# Pending registration must remain blocked. Only the parent disposes this profile.
Invoke-OwnershipCase $offline $Target $root uncertain
$script:fixtureStage = 'final'
Assert-UserPath $userPath (Read-UserPath Environment) @()
if ($machinePath -cne [Environment]::GetEnvironmentVariable('Path', 'Machine')) { throw 'Changed machine PATH' }
Complete-Suite
