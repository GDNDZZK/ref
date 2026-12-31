#Requires -Version 7.4
# Build host only. Never resolve ISCC from PATH or accept arbitrary compiler switches.
[CmdletBinding()]
param(
    [Parameter(Mandatory, ParameterSetName='Library')][switch] $LoadFunctions,
    [Parameter(Mandatory, ParameterSetName='Bootstrap')][string] $InstallCompiler,
    [Parameter(Mandatory, ParameterSetName='Inspect')][switch] $InspectOnly,
    [Parameter(Mandatory, ParameterSetName='Inspect')]
    [Parameter(Mandatory, ParameterSetName='Build')][string] $Dist,
    [Parameter(Mandatory, ParameterSetName='Inspect')]
    [Parameter(Mandatory, ParameterSetName='Build')]
    [ValidateSet('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc', IgnoreCase=$false)]
    [string] $Target,
    [Parameter(Mandatory, ParameterSetName='Inspect')]
    [Parameter(Mandatory, ParameterSetName='Build')][string] $PackageVersion,
    [Parameter(Mandatory, ParameterSetName='Inspect')]
    [Parameter(Mandatory, ParameterSetName='Build')][string] $DisplayVersion,
    [Parameter(Mandatory, ParameterSetName='Build')][hashtable] $PortableReport,
    [Parameter(Mandatory, ParameterSetName='Build')][string] $ISCC,
    [Parameter(Mandatory, ParameterSetName='Build')][string] $Launcher,
    [Parameter(Mandatory, ParameterSetName='Inspect')]
    [Parameter(Mandatory, ParameterSetName='Build')][string] $Maint
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# Hosted Windows jobs use rustup's stable native toolchain. Run before injecting fixture cfg.
function Assert-RustToolchain([string] $Triple) {
    $flags = 'CARGO_TARGET_' + $Triple.Replace('-', '_').ToUpperInvariant() + '_RUSTFLAGS'
    $blocked = $flags, 'CARGO_BUILD_RUSTFLAGS', 'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS',
               'RUSTC', 'CARGO_BUILD_RUSTC', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER',
               'CARGO_BUILD_RUSTC_WRAPPER', 'CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER',
               'REF_SETUP_FIXTURE_ROOT', 'REF_RELEASE_TARGET'
    foreach ($name in $blocked) {
        if (Test-Path "Env:$name") { throw "Unexpected compiler override: $name" }
    }

    $homeDir = $env:CARGO_HOME ?? "$HOME\.cargo"
    $bin = Join-Path $homeDir 'bin'
    foreach ($tool in 'rustup', 'cargo', 'rustc') {
        if ((Get-Command $tool).Source -ne (Join-Path $bin "$tool.exe")) {
            throw "Expected rustup installation in Cargo home: $tool"
        }
    }
    $active = rustup which rustc
    if ($LASTEXITCODE -ne 0) { throw 'Cannot resolve active rustc' }
    $stable = rustup which --toolchain "stable-$Triple" rustc
    if ($LASTEXITCODE -ne 0 -or !$stable -or $active -ne $stable) { throw "Expected stable-$Triple" }

    # Parse TOML keys, including quoted, escaped and dotted ones; never parse comments as policy.
    $check = @'
from pathlib import Path
import sys, tomllib

blocked = set(sys.argv[2:])
cwd = Path.cwd()
for folder in [Path(sys.argv[1]), *(p / '.cargo' for p in (cwd, *cwd.parents))]:
    for name in ('config', 'config.toml'):
        path = folder / name
        try:
            with path.open('rb') as file:
                config = tomllib.load(file)
        except FileNotFoundError:
            continue
        compiler = {'rustc', 'rustc-wrapper', 'rustc-workspace-wrapper', 'rustflags'}
        if ('include' in config or compiler.intersection(config.get('build', {}))
                or blocked.intersection(key.upper() for key in config.get('env', {}))
                or any('rustflags' in options for options in config.get('target', {}).values())):
            sys.exit(f'Unexpected Cargo compiler configuration: {path}')
'@
    python -I -c $check $homeDir @blocked
    if ($LASTEXITCODE -ne 0) { throw 'Cannot approve Cargo compiler configuration' }
}

function Assert-Publisher([string] $Path) {
    # https://jrsoftware.org/inno-setup/downloads/verify
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne 'Valid' -or
        $signature.SignerCertificate.GetNameInfo('SimpleName', $false) -cne 'Pyrsys B.V.') {
        throw "Invalid Inno Setup signature or publisher: $Path"
    }
}

function Assert-Compiler([string] $Path) {
    if (![IO.Path]::IsPathFullyQualified($Path) -or [IO.Path]::GetFileName($Path) -ine 'ISCC.exe') {
        throw 'Expected an absolute ISCC.exe path'
    }
    $directory = [IO.Path]::GetDirectoryName($Path)
    foreach ($file in $Path, (Join-Path $directory 'ISCmplr.dll')) {
        $item = [IO.FileInfo]::new($file)
        if (!$item.Exists -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Expected a regular Inno Setup file: $($item.Name)"
        }
        try { Assert-Publisher $file } catch { throw "Invalid Inno Setup signature or publisher: $($item.Name)" }
    }
    if (Get-ChildItem -LiteralPath $directory -Force -Recurse -Filter 'is7z*.dll') {
        throw 'Enhanced archive libraries are forbidden in the basic compiler copy'
    }

    # --version reports the loaded engine version, not the ISCC front-end PE version.
    $start = [Diagnostics.ProcessStartInfo]::new($Path)
    $start.WorkingDirectory = $directory
    $start.UseShellExecute = $false
    $start.ArgumentList.Add('--version')
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    try { $run = [Diagnostics.Process]::Start($start) } catch { throw 'Cannot start ISCC version probe' }
    try {
        try {
            $stdout = $run.StandardOutput.ReadToEndAsync()
            $stderr = $run.StandardError.ReadToEndAsync()
            # Include both pipe drains in the same deadline as process exit.
            $tasks = [Threading.Tasks.Task[]]@($stdout, $stderr, $run.WaitForExitAsync())
            $done = [Threading.Tasks.Task]::WaitAll($tasks, 30000)
        } catch { throw 'Cannot read ISCC version probe' }
        if (!$done) { throw 'ISCC version probe timed out' }
        if ($run.ExitCode -ne 0) { throw 'ISCC version probe failed' }
        if ($stderr.Result.Length -ne 0) { throw 'Unexpected stderr from ISCC version probe' }
        if ($stdout.Result -cnotmatch '\A7\.1\.1(?:\r?\n)?\z') { throw 'ISCC engine 7.1.1 required' }
    } finally {
        try {
            if (!$run.HasExited) { $run.Kill($true) }
            $run.StandardOutput.Dispose()
            $run.StandardError.Dispose()
        } catch { throw 'Cannot clean up ISCC version probe' } finally { $run.Dispose() }
    }
}

function Assert-BasicExtraction([string] $ScriptRoot, [string] $Target) {
    if ($Target -cnotin 'x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc') { throw 'Unexpected target' }
    $scripts = foreach ($file in 'ref.iss', 'user-path.iss', 'portable-git.iss') {
        Get-Content -LiteralPath (Join-Path $ScriptRoot $file) -Raw -Encoding utf8
    }
    $all = $scripts -join "`n"
    if ($all -match 'MapArchiveExtensions|is7z\w*\.dll|DisablePrecompiledFileVerifications' -or
        $all -match '(?im)^[ \t]*#[ \t]*(?=[a-z])(?!(?:if|ifdef|ifndef|elif|else|endif|error|define|include)\b)' -or
        $all -match '(?im)^\s*#\s*define\s+(?:RefSetupTest|RefSetupRealGit|GitFixture|Fixture\w*|Target)\b') {
        throw 'Unexpected archive bypass or compiler directive'
    }
    $includes = [regex]::Matches($all, '(?im)^[ \t]*#[ \t]*include\b[^\r\n]*')
    if ($includes.Count -ne 2 -or $includes[0].Value -cne '#include "user-path.iss"' -or
        $includes[1].Value -cne '#include "portable-git.iss"') { throw 'Unexpected Inno includes' }
    $sections = $scripts[0].Replace("`r`n", "`n").Split("`n[Code]`n", [StringSplitOptions]::None)
    if ($sections.Length -ne 2 -or [regex]::Matches($all, '(?i)ArchiveExtraction').Count -ne 1 -or
        $sections[0] -cnotmatch '(?s)\n\[Setup\]\n[^#\[]*(?:\{#[A-Za-z]+\}[^#\[]*)*\nArchiveExtraction=basic\n' -or
        !$sections[0].Contains("`nSetupArchitecture=x86`n")) {
        throw 'Expected exactly one literal basic extraction directive in x86 Setup'
    }
    $files = [regex]::Match($sections[0], '(?s)\n\[Files\]\n(.+?)\n\[CustomMessages\]').Groups[1].Value
    $sources = [regex]::Matches($files, '(?m)^Source: "([^"\n]+)";')
    $expected = '..\..\assets\app\ref.ico', '{#Maint}', '{#Manifest}', '{#Payload}', '{#Maint}', '{#Launcher}'
    if ($files -match '(?im)extractarchive|^[ \t]*#' -or $sources.Count -ne $expected.Count -or
        [regex]::Matches($all, '(?im)^\s*Source\s*:').Count -ne $expected.Count) { throw 'Unexpected Setup files' }
    for ($i = 0; $i -lt $sources.Count; $i++) {
        if ($sources[$i].Groups[1].Value -cne $expected[$i]) { throw 'Unexpected Setup input' }
    }
}

function Install-Compiler([string] $Destination) {
    # Immutable release: https://api.github.com/repos/jrsoftware/issrc/releases/tags/is-7_1_1
    $url = 'https://github.com/jrsoftware/issrc/releases/download/is-7_1_1/innosetup-7.1.1-x86.exe'
    $sha256 = '03446e46f5da932e408881168c01afc59cc667cb5bc927d839c5526ace5cc0d3'
    $destination = [IO.Path]::GetFullPath($Destination)
    if (Test-Path -LiteralPath $destination) { throw "Compiler directory exists: $destination" }

    $temp = [IO.Directory]::CreateTempSubdirectory('ref-inno-')
    try {
        $exe = Join-Path $temp.FullName 'inno.exe'
        Invoke-WebRequest -Uri $url -OutFile $exe
        if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne $sha256) {
            throw 'Unexpected Inno Setup 7.1.1 x86 SHA-256'
        }
        Assert-Publisher $exe
        $source = Join-Path $temp.FullName 'compiler'
        $options = '/CURRENTUSER /PORTABLE=1 /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /DIR="{0}"' -f $source
        $run = Start-Process -FilePath $exe -ArgumentList $options -Wait -PassThru
        if ($run.ExitCode -ne 0) { throw "Compiler installation failed ($($run.ExitCode))" }
        New-Item -Type Directory $destination | Out-Null
        Get-ChildItem -LiteralPath $source -Force | Where-Object { $_.Name -notlike 'is7z*.dll*' } |
            Copy-Item -Destination $destination -Recurse
        Assert-Compiler (Join-Path $destination 'ISCC.exe')
    } finally {
        $temp.Delete($true)
    }
}

function Assert-Machine([string] $Path, [string] $Target) {
    $machine = if ($Target -eq 'x86_64-pc-windows-msvc') { 'Amd64' } else { 'Arm64' }
    $stream = [IO.File]::OpenRead($Path)
    try {
        $reader = [Reflection.PortableExecutable.PEReader]::new($stream)
        try {
            if ($reader.PEHeaders.CoffHeader.Machine -ne $machine) { throw "Expected $machine PE: $Path" }
        } finally {
            $reader.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}

function New-PayloadManifest([string] $Maint, [string] $Archive, [string] $Manifest,
                             [string] $Target, [string] $PackageVersion, [string] $DisplayVersion) {
    # ref-maint owns ZIP validation, PE compatibility and the manifest format.
    $start = [Diagnostics.ProcessStartInfo]::new($Maint)
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($arg in 'inspect', '--archive', $Archive, '--manifest', $Manifest, '--target', $Target,
                     '--package-version', $PackageVersion, '--display-version', $DisplayVersion) {
        $start.ArgumentList.Add($arg)
    }
    $run = [Diagnostics.Process]::Start($start)
    $stdout = $run.StandardOutput.ReadToEndAsync()
    $stderr = $run.StandardError.ReadToEndAsync()
    $run.WaitForExit()
    $line = $stdout.GetAwaiter().GetResult()
    $expected = 'REFMAINT1 cmd=inspect code=0 field=none id=- created=0 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=0'
    if ($run.ExitCode -ne 0 -or $stderr.GetAwaiter().GetResult() -or $line -cnotmatch "\A$expected\r?\n\z") {
        throw "Invalid inspect result ($($run.ExitCode)): $line"
    }
}

function Get-PayloadDefines([string] $Maint, [string] $Archive, [string] $Manifest, [string] $Target,
                            [string] $PackageVersion, [string] $DisplayVersion, [string] $Launcher,
                            [ValidateSet('production', 'fixture')][string] $BuildProfile) {
    New-PayloadManifest $Maint $Archive $Manifest $Target $PackageVersion $DisplayVersion
    $package = Get-Content -LiteralPath $Manifest -Raw -Encoding utf8 | ConvertFrom-Json -AsHashtable
    if ($package['profile'] -cne $BuildProfile) { throw 'Wrong maintenance profile' }

    $zip = [IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        $prefix = [IO.Path]::GetFileNameWithoutExtension($Archive) + '/'
        [long] $bytes = 0
        $longest = 0
        foreach ($entry in $zip.Entries) {
            if (-not $entry.FullName.StartsWith($prefix, [StringComparison]::Ordinal)) {
                throw "Wrong ZIP root: $($entry.FullName)"
            }
            $length = $entry.FullName.TrimEnd('/').Length - $prefix.Length
            $longest = [Math]::Max($longest, $length)
            $bytes += $entry.Length
        }
    } finally {
        $zip.Dispose()
    }
    return @(
        "/DTarget=$Target", "/DPackageVersion=$PackageVersion", "/DDisplayVersion=$DisplayVersion",
        "/DPayload=$Archive", "/DManifest=$Manifest", "/DLauncher=$Launcher", "/DMaint=$Maint",
        "/DPayloadBytes=$bytes", "/DLongestEntry=$longest"
    )
}

function Assert-EvidenceIdentity([hashtable] $Report) {
    if ($Report.target -cnotin 'x86_64-pc-windows-msvc','aarch64-pc-windows-msvc') { throw 'Unknown target' }
    $arm = $Report.target.StartsWith('aarch64')
    $hash = if ($arm) { '6f417e0941afd7fb2db81ffea2984bb77b8df23e595cb183bc38fb3b6d43e30e' }
            else { '61c3b2828a05e801c8b0f70abfd6df3d8af8c25dfd117d96aadb28f6f326f391' }
    $size = if ($arm) { 66947504 } else { 69576064 }
    $id = if ($arm) { 813862789 } else { 813861383 }
    $name = if ($arm) { 'arm64' } else { '64-bit' }
    $start = if ($arm) { 251390 } else { 251392 }
    $slice = $Report.slice
    if ($Report.status -cne 'Unverified' -or $Report.assetID -ne $id -or
        $Report.asset -cne "PortableGit-2.56.1.2-$name.7z.exe" -or $Report.sourceSHA256 -cne $hash -or
        $Report.sourceBytes -ne $size -or $Report.signature.status -cne 'Valid' -or
        $Report.toolVersion -cne '26.02' -or
        $Report.toolSHA256 -cne '56b8cc9f4971cef253644fafe54063ed7fdca551d4dee0f8c6baa81b855acd72') {
        throw 'Unexpected evidence identity'
    }
    if ($slice.start -ne $start -or $slice.nextStart -ne ($start + 32 + $slice.nextOffset) -or
        $slice.zeroPadding -ge 8 -or $slice.zeroPadding -lt 0 -or
        ($slice.end + $slice.zeroPadding) -ne $Report.signature.offset -or
        ($Report.signature.offset + $Report.signature.bytes) -ne $size -or
        $slice.sha256 -cne $Report.sliceSHA256 -or $slice.headerHex -cnotmatch '\A377abcaf271c[0-9a-f]{52}\z' -or
        $slice.bytes -ne $Report.physicalSize -or $slice.bytes -ne (32 + $slice.nextOffset + $slice.nextSize) -or
        $slice.end -ne ($slice.start + $slice.bytes) -or ($slice.end + $slice.tailBytes) -ne $size) {
        throw 'Inconsistent observed slice'
    }
    foreach ($status in $Report.rawNameFidelity,$Report.coderTopology,$Report.basicCompatibility,
             $Report.scriptReview,$Report.initialization,$Report.signature.policy) {
        if ($status -cne 'Unverified') { throw 'Evidence is not approval' }
    }
}

function Assert-PortableReviewFiles([array] $Files, [string[]] $Paths) {
    $missing = [Collections.Generic.List[string]]::new($Paths)
    $extra = [Collections.Generic.List[string]]::new()
    $ordered = $true
    for ($i = 0; $i -lt $Files.Count; $i++) {
        $path = $Files[$i].path
        if ($path -isnot [string]) { throw 'Unexpected review path' }
        if (!$missing.Remove($path)) { $extra.Add($path) }
        if ($i -ge $Paths.Count -or !$Paths[$i].Equals($path)) { $ordered = $false }
    }
    if ($missing.Count -or $extra.Count) {
        throw "Unexpected PortableGit script set: missing=[$($missing -join ',')] extra=[$($extra -join ',')]"
    }
    if (!$ordered) { throw 'Unexpected PortableGit script set: wrong-order' }
}

function Get-PortableDefines([hashtable] $Report) {
    Assert-EvidenceIdentity $Report
    $slice = $Report.slice
    $fields = @{
        Start = $slice.start; NextOffset = $slice.nextOffset; NextSize = $slice.nextSize
        SliceBytes = $slice.bytes; EntryCount = $Report.entryCount
        UnpackedBytes = $Report.unpackedBytes; MaxRelative = $Report.maxRelativeLength
    }
    $hashes = @{
        Signer = $Report.signature.certificateSHA256; Timestamp = $Report.signature.timestampCertificateSHA256
        HeaderHex = $slice.headerHex; SliceSHA256 = $Report.sliceSHA256; TreeSHA256 = $Report.treeSHA256
    }
    # Order matches Get-ReviewPaths and GitCheckPostScripts, including the portable-only overlay.
    $scripts = 'post-install.bat','etc/post-install/01-devices.post','etc/post-install/03-mtab.post',
               'etc/post-install/06-windows-files.post','etc/post-install/13-copy-dlls.post',
               'etc/post-install/99-post-install-cleanup.post'
    $paths = $scripts + @('README.portable','etc/package-versions.txt')
    Assert-PortableReviewFiles $Report.reviewFiles $paths
    for ($i = 0; $i -lt $scripts.Count; $i++) {
        $hashes["Script$i"] = $Report.reviewFiles[$i].sha256
    }
    foreach ($key in $fields.Keys) {
        $n = $fields[$key]
        if (($n -isnot [int] -and $n -isnot [long]) -or $n -lt 1 -or $n -gt 1GB) { throw "Invalid $key" }
        "/DPortable$key=$n"
    }
    foreach ($key in $hashes.Keys) {
        $hash = $hashes[$key]
        if ($hash -isnot [string] -or $hash -cnotmatch '\A[0-9a-f]{64}\z') { throw "Invalid $key" }
        "/DPortable$key=$hash"
    }
}

if ($LoadFunctions) { return }
if ($PSCmdlet.ParameterSetName -eq 'Bootstrap') {
    Install-Compiler $InstallCompiler
    return
}

if ($DisplayVersion -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?\z') {
    throw "Invalid display version: $DisplayVersion"
}
$dev = $PackageVersion -cmatch '\A[0-9a-f]{7}\z' -and $DisplayVersion.EndsWith("-dev.$PackageVersion")
if (-not $dev -and $PackageVersion -cne "v$DisplayVersion") { throw 'Mismatched package version' }

$Dist = (Get-Item -LiteralPath $Dist).FullName
if (!$InspectOnly) {
    $ISCC = (Get-Item -LiteralPath $ISCC).FullName
    $Launcher = (Get-Item -LiteralPath $Launcher).FullName
    Assert-Compiler $ISCC
    Assert-Machine $Launcher $Target
}
$Maint = (Get-Item -LiteralPath $Maint).FullName
Assert-Machine $Maint $Target

$source = Join-Path $Dist "ref-all-$PackageVersion-$Target.zip"
$filename = "ref-setup-$PackageVersion-$Target.exe"
$stage = New-Item -Type Directory (Join-Path $env:LOCALAPPDATA ([guid]::NewGuid().ToString('N')))
$sourceGuard = $null
$guard = $null
try {
    # Workspace ACLs are not a staging boundary. Pin the upload and inspect a private byte-for-byte copy.
    $sourceGuard = [IO.File]::Open($source, 'Open', 'Read', 'Read')
    $archive = Join-Path $stage.FullName ([IO.Path]::GetFileName($source))
    [IO.File]::Copy($source, $archive)
    $guard = [IO.File]::Open($archive, 'Open', 'Read', 'Read')
    $digest = (Get-FileHash -LiteralPath $source).Hash
    if ((Get-FileHash -LiteralPath $archive).Hash -ne $digest) { throw 'Staged ZIP mismatch' }
    $directory = New-Item -Type Directory (Join-Path $stage.FullName 'manifest')
    $manifest = Join-Path $directory.FullName 'package.json'
    $defines = Get-PayloadDefines $Maint $archive $manifest $Target $PackageVersion $DisplayVersion $Launcher production
    if ($InspectOnly) { return }
    $out = (New-Item -Type Directory (Join-Path $stage.FullName 'out')).FullName
    Assert-BasicExtraction $PSScriptRoot $Target
    if ($defines -match '^/D(?:RefSetup|Git|Fixture)') { throw 'Fixture macro in production Setup' }
    if (!$Target.Equals($PortableReport.target)) { throw 'Wrong PortableGit target' }
    $portable = @(Get-PortableDefines $PortableReport)
    & $ISCC @defines @portable "/O$out" "$PSScriptRoot\ref.iss"
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed ($LASTEXITCODE)" }
    if ((Get-FileHash -LiteralPath $archive).Hash -ne $digest) { throw 'ZIP changed during compilation' }
    $files = @(Get-ChildItem -LiteralPath $out -Force)
    if ($files.Count -ne 1 -or $files[0].Name -cne $filename -or $files[0].Length -eq 0) {
        throw "Expected only $filename in ISCC output"
    }
    [IO.File]::Move($files[0].FullName, (Join-Path $Dist $filename))
} finally {
    if ($guard) { $guard.Dispose() }
    if ($sourceGuard) { $sourceGuard.Dispose() }
    $stage.Delete($true)
}
