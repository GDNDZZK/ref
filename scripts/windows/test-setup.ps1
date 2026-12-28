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
#![cfg_attr(probe_gui, windows_subsystem="windows")]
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
    rustc --edition=2024 --cfg probe_gui --target $Target "$Directory\probe.rs" -o "$Directory\gui.exe"
    if ($LASTEXITCODE -ne 0) { throw 'GUI probe compilation failed' }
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
    $build = (New-Item -Type Directory "$env:RUNNER_TEMP\fixture-target").FullName
    $flag = 'CARGO_TARGET_' + $Target.Replace('-', '_').ToUpperInvariant() + '_RUSTFLAGS'
    if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS -or $env:REF_SETUP_FIXTURE_ROOT -or (Test-Path "Env:$flag")) {
        throw 'Unexpected compiler overrides'
    }
    $env:REF_SETUP_FIXTURE_ROOT = $Root
    Set-Item "Env:$flag" '--cfg ref_setup_fixture'
    try {
        cargo build --locked --release --target $Target --target-dir $build -p ref-win-install `
            --features maint-cli --bin ref-maint
        if ($LASTEXITCODE -ne 0) { throw 'Fixture maintenance build failed' }
        Copy-Item -LiteralPath "$build\$Target\release\ref-maint.exe" -Destination $Directory
        $messages = cargo test --locked --release --target $Target --target-dir $build -p ref-win-install `
            --features maint-cli --lib --test ownership --no-run --message-format=json
        if ($LASTEXITCODE -ne 0) { throw 'Fixture test compilation failed' }
        $tests = $messages | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
            $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable
        }
        foreach ($name in 'ownership', 'ref_win_install') {
            $harness = @($tests | Where-Object { $_.target.name -ceq $name })
            if ($harness.Count -ne 1) { throw "Expected one $name test binary" }
            Copy-Item -LiteralPath $harness[0].executable -Destination "$Directory\$name.exe"
        }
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
    if (Test-Path -LiteralPath $Path) { throw 'Existing test directory' }
    [IO.FileSystemAclExtensions]::Create($dir, $acl)
    $actual = Get-Acl -LiteralPath $Path
    if (!$actual.AreAccessRulesProtected -or
        $actual.GetSecurityDescriptorSddlForm('Access') -cne $acl.GetSecurityDescriptorSddlForm('Access')) {
        throw 'Unexpected private directory permissions'
    }
    Assert-DirectoryChain $Path
    return $dir.FullName
}

function Complete-Suite([hashtable] $Evidence) {
    $completion = @{ mode = $mode; target = $Target; commit = $Commit; complete = $true }
    if ($EvidenceOnly) { $completion.evidence = $Evidence }
    $completion | ConvertTo-Json -Compress -Depth 12
}

function Assert-EvidenceFields([hashtable] $Data, [string] $Section) {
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
    if ($Data.Count -ne $keys.Length) { throw 'Wrong evidence shape' }
    foreach ($key in $keys) {
        if (!$Data.ContainsKey($key)) { throw 'Missing evidence field' }
        $value = $Data[$key]
        if ($key -in 'blocks', 'reviewFiles') {
            if ($value -isnot [array] -or !$value.Length) { throw 'Empty evidence array' }
            foreach ($item in $value) { Assert-EvidenceFields $item $key }
        } elseif ($schema.ContainsKey($key)) {
            Assert-EvidenceFields $value $key
        } elseif ($key -eq 'markerSHA256' -and $null -eq $value) {
            if ($Data.markerPresent) { throw 'Missing marker digest' }
        } elseif ($key -match 'SHA256$') {
            if ($value -isnot [string] -or $value -cnotmatch '\A[0-9a-f]{64}\z') { throw 'Invalid digest' }
        } elseif ($key -eq 'encryptedEntries') {
            if (($value -isnot [long] -and $value -isnot [int]) -or $value -ne 0) { throw 'Unexpected encryption' }
        } elseif ($key -eq 'timestampUTC' -and $value -is [datetime]) {
            continue
        } elseif ($key -eq 'path') {
            if ($value -isnot [string] -or $value -cnotmatch '\A(?:post-install\.bat|README\.portable|etc/package-versions\.txt|etc/post-install/[A-Za-z0-9_.-]+\.post)\z') {
                throw 'Unexpected review path'
            }
        } elseif ($value -is [string]) {
            if ($value -cnotmatch '\A[^\p{C}\\/]{1,1024}\z' -or $value.Contains('::')) { throw 'Unsafe evidence text' }
        } elseif ($value -isnot [long] -and $value -isnot [int] -and $value -isnot [bool]) {
            throw 'Unexpected evidence value'
        }
    }
}

function Show-Completion([string] $Text) {
    if ($Text -cnotmatch '\A\{[^\r\n]+\}\r?\n\z' -or $Text.Length -gt 256KB) { throw 'Expected one completion' }
    try {
        $report = ConvertFrom-Json -InputObject $Text -AsHashtable -Depth 12
        if ($report.Count -ne (4 + [int][bool]$EvidenceOnly) -or $report.complete -isnot [bool] -or !$report.complete -or
            !$mode.Equals($report.mode) -or !$Target.Equals($report.target) -or !$env:GITHUB_SHA.Equals($report.commit)) {
            throw 'Mismatched completion'
        }
        if ($EvidenceOnly) {
            Assert-EvidenceFields $report.evidence evidence
            if (!$Target.Equals($report.evidence.target) -or $report.evidence.status -cne 'Unverified') {
                throw 'Unexpected evidence identity'
            }
        }
    } catch { throw 'Invalid isolated completion report' }
    Write-Host ($report | ConvertTo-Json -Compress -Depth 12)
}

function Invoke-DisposableUser {
    if ($env:HOSTED -cne 'github-hosted' -or $env:GITHUB_ACTIONS -cne 'true' -or
        $env:RUNNER_OS -cne 'Windows' -or -not [Environment]::Is64BitProcess) {
        throw 'Requires a disposable GitHub-hosted Windows runner'
    }
    $name = 'refCI' + [guid]::NewGuid().ToString('N').Substring(0, 12)
    if ($env:GITHUB_SHA -cnotmatch '\A[0-9a-f]{40}\z') { throw 'Missing source commit' }
    $inputs = $null
    $secret = ConvertTo-SecureString (('Aa3!' + [guid]::NewGuid().ToString('N'))) -AsPlainText -Force
    try {
        $account = New-LocalUser -Name $name -Password $secret
        try {
            $sid = $account.Sid.Value
            $inputs = New-PrivateDirectory "$env:ProgramData\$name" $sid -ReadOnly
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
            if ((Wait-Result $query 60) -ne 0) { throw 'Cannot load disposable profile' }
            $local = $query.StandardOutput.ReadToEnd().Trim()
            if (-not [IO.Path]::IsPathFullyQualified($local) -or $local -eq $env:LOCALAPPDATA) {
                throw 'No independent LocalAppData for fixture'
            }
            New-TestInputs $inputs (Join-Path $local $FixtureRoot)
            $start.ArgumentList.Clear()
            foreach ($arg in '-NoProfile', '-NonInteractive', '-File', "$inputs\scripts\windows\test-setup.ps1",
                      '-Target', $Target, '-FixtureRoot', $FixtureRoot, '-TestSid', $sid, '-Commit', $env:GITHUB_SHA) {
                $start.ArgumentList.Add($arg)
            }
            if ($EvidenceOnly) {
                $start.ArgumentList.Add('-RealArchive')
                $start.ArgumentList.Add('-EvidenceOnly')
            }
            $child = [Diagnostics.Process]::Start($start)
            $stdout = $child.StandardOutput.ReadToEndAsync()
            $stderr = $child.StandardError.ReadToEndAsync()
            $result = Wait-Result $child 1200
            $text = $stdout.WaitAsync([TimeSpan]::FromSeconds(10)).GetAwaiter().GetResult()
            $err = $stderr.WaitAsync([TimeSpan]::FromSeconds(10)).GetAwaiter().GetResult()
            if ($result -ne 0 -or $err) {
                if ($err -cmatch '\A(?:Fixture error at line [0-9]+|Review candidate: observed S=[0-9]+)\r?\n\z') {
                    throw $err.Trim()
                }
                throw "Isolated $mode failed ($result)"
            }
            Show-Completion $text
        } finally {
            try { Remove-TestProfile $account.Sid.Value } finally { Remove-LocalUser -SID $account.Sid }
        }
    } finally {
        $secret.Dispose()
        if ($inputs) { Remove-Item -LiteralPath $inputs -Recurse -Force }
    }
}

function Invoke-SetupCase([string] $Exe, [string[]] $Arguments, [int] $Expected) {
    $start = [Diagnostics.ProcessStartInfo]::new($Exe)
    $start.WorkingDirectory = $root
    foreach ($arg in $Arguments) { $start.ArgumentList.Add($arg) }
    $code = Wait-Result ([Diagnostics.Process]::Start($start)) 240
    if ($Expected -eq $anyFailure) {
        if ($code -gt 0 -and $code -lt 10) { return }
        throw "Expected an Inno refusal, got $code"
    }
    if ($code -ne $Expected) { throw "$Exe exited $code; expected $Expected" }
}

function Invoke-Probe([string] $Exe, [string[]] $Arguments, [int] $Expected, [string] $Diagnostic) {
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
    if ((Wait-Result $child 30) -ne $Expected) { throw "Unexpected exit from $Exe ($($child.ExitCode))" }
    $output = $stdout.GetAwaiter().GetResult()
    $err = $stderr.GetAwaiter().GetResult()
    if ([IO.Path]::GetFileName($Exe) -eq 'ref-maint.exe' -and
        ($err -or $output -cnotmatch '\AREFMAINT1 [\x20-\x7E]{1,502}\r?\n\z')) {
        throw 'Invalid maintenance output framing'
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
    foreach ($name in 'README.md', 'README.zh-CN.md', 'LICENSE', 'docs\中文 file.md', 'Qt6Core.dll',
             'Qt6Quick.dll', 'plugins\platforms\qwindows.dll', 'vcruntime140.dll', 'KF6SyntaxHighlighting.dll',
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

function New-Fixture([string] $Case) {
    $out = (New-Item -Type Directory "$root\build-$Case").FullName
    $defines = $common + @('/DRefSetupTest=1', "/DFixtureRoot=$root")
    if ($Case -eq 'bad-report') {
        $defines = @($defines | Where-Object { !$_.StartsWith('/DMaint=') }) + "/DMaint=$inputs\probe1.exe"
    }
    if ($Case -eq 'shortcuts') { $defines += '/DRefSetupShortcuts=1' }
    if ($Case -in 'real', 'init', 'publish') {
        throw 'PortableGit execution is blocked pending archive and script review'
    }
    if ($Case -in 'hash', 'cancel', 'init', 'publish') { $defines += "/DGitFailure=$Case" }
    & "$inputs\inno\ISCC.exe" @defines "/O$out" "$PSScriptRoot\ref.iss" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed ($Case)" }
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

function Get-TestFileId([string] $Path) {
    if (!('Fixture.FileIdentity' -as [type])) {
        Add-Type -Namespace Fixture -Name FileIdentity -MemberDefinition @'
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
public static string Read(Microsoft.Win32.SafeHandles.SafeFileHandle handle) {
    const int FileIdInfo = 18;
    byte[] id = new byte[24]; // volume serial and FILE_ID_128
    if (!GetFileInformationByHandleEx(handle, FileIdInfo, id, (uint)id.Length))
        throw new System.ComponentModel.Win32Exception();
    return Convert.ToHexString(id);
}
'@
    }
    $handle = [IO.File]::OpenHandle($Path, 'Open', 'Read', 'ReadWrite, Delete')
    try { return [Fixture.FileIdentity]::Read($handle) } finally { $handle.Dispose() }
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

function Test-PathDependencies {
    $parent = "$root\dependencies"
    $app = "$parent\ref"
    $install = $silent + @("/ROOT=$parent", '/REFPATH=yes')
    $machine = "HKCU:\$testKey\Machine"
    $user = "HKCU:\$testKey\Environment"
    Set-TestPath Machine $null
    Set-TestPath Environment '%TOOLSDIR%' ExpandString
    $before = Read-UserPath
    $original = $env:TOOLSDIR
    try {
        $env:TOOLSDIR = "$app\.ref-setup\bin"
        Set-ItemProperty $machine TOOLSDIR "$root\shadow"
        Invoke-SetupCase $offline $install $anyFailure
        Assert-UserPath $before (Read-UserPath) @()
        Set-ItemProperty $machine TOOLSDIR "$root\desktop"
        Set-ItemProperty $user TOOLSDIR "$root\shadow"
        Invoke-SetupCase $offline $install $anyFailure
        Assert-UserPath $before (Read-UserPath) @()
        Remove-ItemProperty $user TOOLSDIR
        New-Item -Type File -Force "$root\late-tools\ref.cmd" | Out-Null
        Set-ItemProperty "HKCU:\$testKey" PathFailure late-tools
        Invoke-SetupCase $offline $install 20
        Assert-UserPath $before (Read-UserPath) @()
        Uninstall-Test $app
        Assert-UserPath $before (Read-UserPath) @()
        Remove-ItemProperty $machine TOOLSDIR
        Set-ItemProperty "HKCU:\$testKey" PathFailure ''
        Set-TestPath Environment $null
    } finally { $env:TOOLSDIR = $original }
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
    switch ($Case) {
        'existing' {
            New-Item -Type Directory $app | Out-Null
            Set-TestPath Environment ('"' + $bin.ToUpperInvariant() + '\";')
            $expected = @()
        }
        'generations' {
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
    Invoke-SetupCase $Setup $base $exitCode
    if ($Case -in 'race', 'uncertain') { $before = @{ Kind = 'String'; Raw = 'C:\Concurrent' } }
    Assert-UserPath $before (Read-UserPath) $expected
    Assert-Tree $app $fixtureArchive
    if ($Case -eq 'uncertain') {
        $report = Invoke-Probe "$control\ref-maint.exe" entries-read 0
        if ($report -cnotmatch '^REFMAINT1 cmd=entries-read code=0 .* pending=1 os=0\r?\n\z') { throw 'Lost intent' }
        Invoke-SetupCase (Get-Uninstaller $app $fixtureKey) $silent $anyFailure
        Assert-UserPath $before (Read-UserPath) @()
        if (!(Test-Path "$bin\ref.exe") -or !(Test-Path $fixtureKey)) { throw 'Deleted pending installation' }
        return
    }
    Assert-Generation $app '0.0.1' $fixtureKey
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
    if ($Case -eq 'generations') { Test-Generations $app }
    Uninstall-Test $app -Notify:($Case -eq 'notify')
    Assert-UserPath $before (Read-UserPath) @()
    if ($Case -eq 'shortcuts') {
        if ([IO.File]::ReadAllText($links[0]) -cne 'replacement' -or (Test-Path $links[1]) -or (Test-Path $links[2]) -or
            [IO.File]::ReadAllText("$app\docs\mine.txt") -cne 'personal' -or
            [IO.File]::ReadAllText("$app\README.md") -cne 'modified' -or
            [IO.File]::ReadAllText("$parent\another\keep") -cne 'shared') { throw 'Ownership violation' }
    } elseif ($Case -eq 'generations') {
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
    $result = Invoke-Probe "$inputs\$Binary.exe" @('--exact', $Name, '--nocapture', '--color', 'never') 0
    if ($result -cnotmatch "(?m)^test $([regex]::Escape($Name)) \.\.\. ok\r?$" -or
        $result -cnotmatch '(?m)^test result: ok\. 1 passed; 0 failed; 0 ignored;') {
        throw "$Name did not execute exactly once: $result"
    }
}

function Test-Generations([string] $App) {
    New-FixtureArchive 2 | Out-Null
    $final = New-FixtureArchive 3
    $mine = "$App\docs\mine.txt"
    [IO.File]::WriteAllText($mine, 'personal')
    $before = Read-UserPath
    $id = (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId
    Invoke-ExactTest ownership managed_three_generations
    Assert-Generation $App '0.0.3' $fixtureKey
    Assert-UserPath $before (Read-UserPath) @()
    if ($id -cne (Get-ItemProperty -LiteralPath $fixtureKey).RefInstallId -or
        [IO.File]::ReadAllText($mine) -cne 'personal') { throw 'Upgrade lost installation identity or user data' }
    Assert-Tree $App $final -Personal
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

function Get-TreeSnapshot([string] $Tree) {
    $items = foreach ($file in Get-ChildItem -LiteralPath $Tree -Force -Recurse -File) {
        $file.FullName + ':' + (Get-FileHash -LiteralPath $file.FullName).Hash
    }
    return (($items | Sort-Object) -join "`n")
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
    $display = Invoke-Probe "$app\.ref-setup\bin\ref.exe" '--version' 0
    if (!$display.Contains($version)) { throw 'Wrong TUI version' }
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
    if ($_.Exception.Message -cmatch '\AReview candidate: observed S=[0-9]+\z') {
        [Console]::Error.WriteLine($_.Exception.Message)
    } else {
        [Console]::Error.WriteLine("Fixture error at line $($_.InvocationInfo.ScriptLineNumber)")
    }
    exit 1
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
$inputs = (Get-Item -LiteralPath "$PSScriptRoot\..\..").FullName
if ($identity.User.Value -cne $TestSid -or $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
    $env:USERNAME -cnotmatch '^refCI[0-9a-f]{12}$' -or $inputs -ne "$env:ProgramData\$env:USERNAME" -or
    $env:LOCALAPPDATA -ne [Environment]::GetFolderPath('LocalApplicationData') -or
    !(Test-Path "Registry::HKEY_USERS\$TestSid")) { throw 'Expected disposable standard user with loaded profile' }
if (!$Commit) { throw 'Missing commit' }
$root = New-PrivateDirectory (Join-Path $env:LOCALAPPDATA $FixtureRoot) $TestSid
$temp = New-PrivateDirectory "$root\temporary" $TestSid
$env:TEMP = $temp
$env:TMP = $temp
if (![string]::Equals([IO.Path]::GetTempPath().TrimEnd('\'), $temp, [StringComparison]::Ordinal)) {
    throw 'Unexpected temporary directory'
}
Assert-ArchiveTool "$PSScriptRoot\7zr.exe"
if ($EvidenceOnly) {
    $report = Read-PortableEvidence $Target "$root\evidence"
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
Invoke-ExactTest ref_win_install 'entries::tests::fixture_uses_only_compiled_folders_and_serializes_in_memory'
Invoke-ExactTest ref_win_install 'entries::tests::same_bytes_or_same_id_alone_do_not_authorize_deletion'
Test-Launcher
$fixtureArchive = New-FixtureArchive 1
$common = Get-FixtureDefines $Target
$offline = New-Fixture offline
Test-Preflight
Test-PathDependencies
Test-GitSelection
foreach ($case in 'existing', 'machine', 'empty', 'process', 'race', 'write', 'verify', 'notify', 'late-remote', 'generations') {
    Invoke-OwnershipCase $offline $Target $root $case
}
Invoke-OwnershipCase (New-Fixture shortcuts) $Target $root shortcuts
if ($RealArchive) { throw 'Release verification requires reviewed PortableGit evidence' }
# Pending registration must remain blocked. Only the parent disposes this profile.
Invoke-OwnershipCase $offline $Target $root uncertain
Assert-UserPath $userPath (Read-UserPath Environment) @()
if ($machinePath -cne [Environment]::GetEnvironmentVariable('Path', 'Machine')) { throw 'Changed machine PATH' }
Complete-Suite
