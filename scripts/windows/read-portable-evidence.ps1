#requires -Version 7.4
# EvidenceOnly child of test-setup.ps1. No result of this script authorizes execution.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('\A(?:x86_64|aarch64)-pc-windows-msvc\z')][string] $Target,
    [Parameter(Mandatory)][string] $Work
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$release = 'https://github.com/git-for-windows/git/releases/download/v2.56.1.windows.2/'
# Release API pins, not a live source of trust. Starts are review candidates only.
$asset = switch -CaseSensitive ($Target) {
    'x86_64-pc-windows-msvc' {
        @{
            id = 813861383; name = 'PortableGit-2.56.1.2-64-bit.7z.exe'; bytes = 69576064
            sha256 = '61c3b2828a05e801c8b0f70abfd6df3d8af8c25dfd117d96aadb28f6f326f391'
            candidate = 251392; arch = 'X64'; runtime = 'ucrt64'
        }
    }
    'aarch64-pc-windows-msvc' {
        @{
            id = 813862789; name = 'PortableGit-2.56.1.2-arm64.7z.exe'; bytes = 66947504
            sha256 = '6f417e0941afd7fb2db81ffea2984bb77b8df23e595cb183bc38fb3b6d43e30e'
            candidate = 251390; arch = 'Arm64'; runtime = 'clangarm64'
        }
    }
    default { throw 'Unknown PortableGit target' }
}

# https://github.com/ip7z/7zip/releases/download/26.02/7zr.exe, asset 458364144
$reader = "$PSScriptRoot\7zr.exe"
$readerSHA256 = '56b8cc9f4971cef253644fafe54063ed7fdca551d4dee0f8c6baa81b855acd72'
$sourcePath = "$Work\source.bin"
$slicePath = "$Work\payload.7z"
$tree = "$Work\tree"
$utf8 = [Text.UTF8Encoding]::new($false, $true)

function Assert-LocalDirectory([string] $Path) {
    $volume = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($Path))
    if ($volume.DriveType -ne 'Fixed' -or $volume.DriveFormat -cne 'NTFS') { throw 'Expected local NTFS' }
    $dir = [IO.DirectoryInfo]::new($Path)
    while ($dir) {
        if (!$dir.Exists -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unsafe ancestor' }
        $dir = $dir.Parent
    }
}

function Assert-Fixture {
    # The parent checks GitHub-hosted provenance and the child checks its assigned SID.
    if (!$IsWindows -or ![Environment]::Is64BitProcess -or ![BitConverter]::IsLittleEndian -or
        [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -cne $asset.arch) {
        throw 'Wrong evidence host'
    }
    $user = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($user)
    $name = [Environment]::UserName
    if ($name -cnotmatch '\ArefCI[0-9a-f]{12}\z' -or $user.Name -ine "$env:COMPUTERNAME\$name" -or
        $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
        !(Test-Path -LiteralPath "Registry::HKEY_USERS\$($user.User.Value)")) { throw 'Expected fixture account' }

    $local = [Environment]::GetFolderPath('LocalApplicationData')
    $inputs = [Environment]::GetFolderPath('CommonApplicationData')
    if ($local -cnotmatch '\A[A-Za-z]:\\' -or $PSScriptRoot -ine "$inputs\$name\scripts\windows" -or
        $Work -cnotmatch ('\A' + [regex]::Escape($local) + '\\RefTest-[0-9]+\\evidence\z')) { throw 'Wrong fixture root' }
    Assert-LocalDirectory $PSScriptRoot
    Assert-LocalDirectory ([IO.Path]::GetDirectoryName($Work))
}

function Assert-Private([string] $Root, [Security.Principal.SecurityIdentifier] $Owner) {
    $acl = Get-Acl -LiteralPath $Root
    $sid = [Security.Principal.SecurityIdentifier]
    if (!$acl.GetOwner($sid).Equals($Owner)) { throw 'Unexpected fixture owner' }
    foreach ($rule in $acl.GetAccessRules($true, $true, $sid)) {
        if ($rule.AccessControlType -eq 'Allow' -and
            $rule.IdentityReference.Value -notin $Owner.Value, 'S-1-5-18', 'S-1-5-32-544', 'S-1-3-0') {
            throw 'Fixture not private'
        }
    }
}

function Initialize-Reader {
    # In-memory only. CreateDirectoryW must fail on an existing directory, including a short-name alias.
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using Microsoft.Win32.SafeHandles;

public sealed class PortableEvidence : IDisposable {
    readonly Dictionary<string, SafeFileHandle> directories = new(StringComparer.Ordinal);
    readonly string fixture;

    public PortableEvidence(string fixture) {
        this.fixture = fixture;
        Pin(fixture);
    }

    public void Dispose() {
        foreach (var handle in directories.Values) handle.Dispose();
        directories.Clear();
    }

    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, ExactSpelling=true, SetLastError=true)]
    static extern SafeFileHandle CreateFileW(string path, uint access, FileShare share, IntPtr security,
        FileMode mode, uint flags, IntPtr template);

    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, ExactSpelling=true, SetLastError=true)]
    static extern bool CreateDirectoryW(string path, IntPtr security);

    [StructLayout(LayoutKind.Explicit, Size=52)] // BY_HANDLE_FILE_INFORMATION
    struct FileInfoNative {
        [FieldOffset(0)] public FileAttributes Attributes;
        [FieldOffset(28)] public uint Volume;
        [FieldOffset(40)] public uint Links;
        [FieldOffset(44)] public uint IndexHigh;
        [FieldOffset(48)] public uint IndexLow;
    }

    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetFileInformationByHandle(SafeFileHandle handle, out FileInfoNative info);

    const uint ListDirectory = 0x1, ReadAttributes = 0x80;
    const uint BackupSemantics = 0x02000000, OpenReparsePoint = 0x00200000;

    static SafeFileHandle OpenDirectory(string path, uint access, FileShare share) =>
        CreateFileW(path, access, share, IntPtr.Zero, FileMode.Open, BackupSemantics | OpenReparsePoint, IntPtr.Zero);

    static (uint, uint, uint) DirectoryId(SafeFileHandle handle) {
        if (handle.IsInvalid || !GetFileInformationByHandle(handle, out var info)) throw new Win32Exception();
        const FileAttributes mask = FileAttributes.Directory | FileAttributes.ReparsePoint;
        if ((info.Attributes & mask) != FileAttributes.Directory || (info.IndexHigh | info.IndexLow) == 0)
            throw new IOException();
        return (info.Volume, info.IndexHigh, info.IndexLow);
    }

    void Pin(string path) {
        // ListDirectory participates in share checks; a metadata-only guard would not deny rename.
        var handle = OpenDirectory(path, ListDirectory | ReadAttributes, FileShare.Read);
        try {
            DirectoryId(handle);
            directories.Add(path, handle);
        } catch { handle.Dispose(); throw; }
    }

    public void CheckDirectory(string path) {
        var guard = directories[path];
        if (path != fixture) CheckDirectory(Path.GetDirectoryName(path));
        using var current = OpenDirectory(path, ReadAttributes, FileShare.ReadWrite | FileShare.Delete);
        if (DirectoryId(current) != DirectoryId(guard)) throw new IOException();
    }

    public void NewDirectory(string path) {
        CheckDirectory(Path.GetDirectoryName(path));
        if (!CreateDirectoryW(path, IntPtr.Zero)) throw new Win32Exception();
        Pin(path);
    }

    public FileStream CreateNew(string path) {
        CheckDirectory(Path.GetDirectoryName(path));
        return new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None);
    }

    public static FileStream Lock(string path) {
        if ((File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0) throw new IOException();
        var stream = File.OpenRead(path);
        try {
            if (!GetFileInformationByHandle(stream.SafeFileHandle, out var info)) throw new Win32Exception();
            if (info.Links != 1 || (info.Attributes & FileAttributes.ReparsePoint) != 0) throw new IOException();
            return stream;
        } catch { stream.Dispose(); throw; }
    }

    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
    struct StreamInfo {
        public long Size;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst=296)] public string Name;
    }

    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, ExactSpelling=true, SetLastError=true)]
    static extern IntPtr FindFirstStreamW(string path, int level, out StreamInfo data, uint flags);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, ExactSpelling=true, SetLastError=true)]
    static extern bool FindNextStreamW(IntPtr handle, out StreamInfo data);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool FindClose(IntPtr handle);

    public static void CheckStreams(string path, bool directory) {
        const int ErrorHandleEof = 38;
        var h = FindFirstStreamW(path, 0, out var data, 0);
        if (h == new IntPtr(-1)) {
            if (Marshal.GetLastWin32Error() == ErrorHandleEof && directory) return;
            throw new Win32Exception();
        }
        try {
            if (directory || data.Name != "::$DATA" || FindNextStreamW(h, out data)) throw new IOException();
            if (Marshal.GetLastWin32Error() != ErrorHandleEof) throw new Win32Exception();
        } finally {
            if (!FindClose(h)) throw new Win32Exception();
        }
    }

    static readonly uint[] table = MakeTable();
    static uint[] MakeTable() {
        var values = new uint[256];
        for (uint i = 0; i < values.Length; ++i) {
            uint c = i;
            for (int j = 0; j < 8; ++j) c = (c >> 1) ^ ((c & 1) == 0 ? 0u : 0xedb88320u);
            values[i] = c;
        }
        return values;
    }

    public static uint Crc(byte[] data, int offset, int size) {
        uint crc = uint.MaxValue;
        foreach (byte b in data.AsSpan(offset, size)) crc = table[(crc ^ b) & 255] ^ (crc >> 8);
        return ~crc;
    }

    // Check all signature candidates independently of the proposed offset and PE certificate table.
    public static int FindHeader(byte[] data) {
        const int header = 32;
        byte[] magic = {0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c};
        int found = -1;
        for (int start = 0; start <= data.Length - header; start++) {
            int delta = data.AsSpan(start).IndexOf(magic);
            if (delta < 0) break;
            start += delta;
            if (start > data.Length - header) break;
            if (Crc(data, start + 12, 20) != BitConverter.ToUInt32(data, start + 8)) continue;
            ulong available = (ulong)(data.Length - start - header);
            ulong offset = BitConverter.ToUInt64(data, start + 12);
            ulong size = BitConverter.ToUInt64(data, start + 20);
            if (offset > available || size == 0 || size > available - offset) continue;
            int next = start + header + (int)offset;
            if (Crc(data, next, (int)size) != BitConverter.ToUInt32(data, start + 28)) continue;
            if (found >= 0) throw new InvalidDataException("Ambiguous header");
            found = start;
        }
        if (found < 0) throw new InvalidDataException("No valid header");
        return found;
    }

    // Never let the archiver choose filesystem destinations. Check stream boundaries against every CRC.
    public string WriteEntry(Stream input, string path, int size, uint expectedCrc) {
        var data = new byte[size];
        input.ReadExactly(data);
        if (Crc(data, 0, size) != expectedCrc) throw new InvalidDataException();
        using (var file = CreateNew(path))
            file.Write(data, 0, size);
        return Convert.ToHexString(SHA256.HashData(data)).ToLowerInvariant();
    }
}
'@
}

function Get-Hash([IO.Stream] $Stream) {
    $Stream.Position = 0
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($Stream)).ToLowerInvariant()
}

function Receive-Asset {
    # GitHub responds with one signed asset redirect. No retry, mirror, cached file or HTTP fallback.
    $handler = [Net.Http.HttpClientHandler]::new()
    $handler.AllowAutoRedirect = $false
    $client = [Net.Http.HttpClient]::new($handler)
    $client.MaxResponseContentBufferSize = $asset.bytes
    $client.Timeout = [TimeSpan]::FromMinutes(4)
    $response = $null
    try {
        $response = $client.GetAsync($release + $asset.name).GetAwaiter().GetResult()
        if ($response.StatusCode -eq [Net.HttpStatusCode]::Found) {
            $redirect = $response.Headers.Location
            if ($redirect.Scheme -cne 'https' -or !$redirect.IsDefaultPort -or $redirect.UserInfo -or
                $redirect.Host -cne 'release-assets.githubusercontent.com') { throw 'Unapproved redirect' }
            $response.Dispose()
            $response = $client.GetAsync($redirect).GetAwaiter().GetResult()
        }
        if ($response.StatusCode -ne [Net.HttpStatusCode]::OK -or $response.Content.Headers.ContentLength -ne $asset.bytes) {
            throw 'Incomplete release asset'
        }
        $file = $storage.CreateNew($sourcePath)
        try { $response.Content.ReadAsStream().CopyTo($file) } finally { $file.Dispose() }
    } finally {
        if ($response) { $response.Dispose() }
        $client.Dispose()
    }
}

function Read-Signature([byte[]] $Bytes) {
    $signature = Get-AuthenticodeSignature -LiteralPath $sourcePath
    if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
        !$signature.SignerCertificate -or !$signature.TimeStamperCertificate) { throw 'Missing valid timestamped signature' }

    # IMAGE_OPTIONAL_HEADER.DataDirectory[IMAGE_DIRECTORY_ENTRY_SECURITY] uses a file offset, not RVA.
    $pe = [long][BitConverter]::ToUInt32($Bytes, 60)
    if ([BitConverter]::ToUInt16($Bytes, 0) -ne 0x5a4d -or $pe -lt 64 -or $pe -gt $Bytes.Length - 24 -or
        [BitConverter]::ToUInt32($Bytes, $pe) -ne 0x4550) { throw 'Invalid PE' }
    $optional = $pe + 24
    $optionalSize = [BitConverter]::ToUInt16($Bytes, $pe + 20)
    $directory = switch ([BitConverter]::ToUInt16($Bytes, $optional)) {
        { $_ -eq 0x10b } { 96 }
        { $_ -eq 0x20b } { 112 }
        default { throw 'Unknown PE format' }
    }
    $security = $optional + $directory + 4 * 8
    if ($optionalSize -lt $directory + 5 * 8 -or $optional + $optionalSize -gt $Bytes.Length -or
        [BitConverter]::ToUInt32($Bytes, $optional + $directory - 4) -lt 5) { throw 'Missing PE directory' }
    $position = [long][BitConverter]::ToUInt32($Bytes, $security)
    $size = [long][BitConverter]::ToUInt32($Bytes, $security + 4)
    if ($position % 8 -or $size % 8 -or $size -le 8 -or $position + $size -ne $Bytes.Length) { throw 'Invalid PE tail' }
    $length = [long][BitConverter]::ToUInt32($Bytes, $position)
    # Only one WIN_CERTIFICATE, revision 2, PKCS signed data.
    if ($length -le 8 -or $length -gt $size -or $size - $length -ge 8 -or
        [BitConverter]::ToUInt16($Bytes, $position + 4) -ne 0x200 -or
        [BitConverter]::ToUInt16($Bytes, $position + 6) -ne 2) { throw 'Unsupported certificate table' }
    # dwLength can include alignment. Do not let the CMS decoder silently ignore unknown trailing data.
    $payload = [ReadOnlyMemory[byte]]::new($Bytes, $position + 8, $length - 8)
    $asn = [Formats.Asn1.AsnReader]::new($payload, [Formats.Asn1.AsnEncodingRules]::BER, [Formats.Asn1.AsnReaderOptions]::new())
    $encoded = $asn.ReadEncodedValue()
    $certEnd = $position + 8 + $encoded.Length
    if ($Bytes.Length - $certEnd -ge 8) { throw 'Unexpected data in certificate table' }
    for ($i = $certEnd; $i -lt $Bytes.Length; $i++) {
        if ($Bytes[$i]) { throw 'Unexpected certificate padding' }
    }
    $cms = [Security.Cryptography.Pkcs.SignedCms]::new()
    $cms.Decode($encoded.ToArray())
    if ($cms.SignerInfos.Count -ne 1 -or !$cms.SignerInfos[0].Certificate.Equals($signature.SignerCertificate)) {
        throw 'Ambiguous signer'
    }
    $timestamps = @($cms.SignerInfos[0].UnsignedAttributes | Where-Object {
        $_.Oid.Value -in '1.3.6.1.4.1.311.3.3.1', '1.2.840.113549.1.9.16.2.14'
    })
    if ($timestamps.Count -ne 1 -or $timestamps[0].Values.Count -ne 1) { throw 'Expected one RFC3161 timestamp' }
    $raw = [ReadOnlyMemory[byte]]::new($timestamps[0].Values[0].RawData)
    $token = $authority = $null
    $used = 0
    if (![Security.Cryptography.Pkcs.Rfc3161TimestampToken]::TryDecode($raw, [ref]$token, [ref]$used) -or
        $used -ne $raw.Length -or !$token.VerifySignatureForSignerInfo($cms.SignerInfos[0], [ref]$authority, $null) -or
        !$authority.Equals($signature.TimeStamperCertificate)) { throw 'Invalid timestamp' }
    $sha = [Security.Cryptography.HashAlgorithmName]::SHA256
    return @{
        status = $signature.Status.ToString(); policy = 'Unverified'
        publisher = $signature.SignerCertificate.Subject
        certificateSHA256 = $signature.SignerCertificate.GetCertHashString($sha).ToLowerInvariant()
        timestampUTC = $token.TokenInfo.Timestamp.UtcDateTime.ToString('O')
        timestampAuthority = $authority.Subject
        timestampCertificateSHA256 = $authority.GetCertHashString($sha).ToLowerInvariant()
        offset = $position; bytes = $size
    }
}

function Read-Configuration([byte[]] $Bytes, [int] $Start) {
    # Latin-1 preserves byte positions. Match complete marker lines, not literals embedded in the stub.
    $prefix = [Text.Encoding]::Latin1.GetString($Bytes, 0, $Start)
    $open = [regex]::Matches($prefix, ';!@Install@!UTF-8!\r?\n')
    $close = [regex]::Matches($prefix, '(?m)^;!@InstallEnd@!\r?\n')
    if ($open.Count -ne 1 -or $close.Count -ne 1 -or $close[0].Index + $close[0].Length -ne $Start) {
        throw 'Ambiguous installer configuration'
    }
    $body = $open[0].Index + $open[0].Length
    $values = @{}
    foreach ($line in ($prefix.Substring($body, $close[0].Index - $body) -split '\r?\n')) {
        if (!$line) { continue }
        if ($line -cnotmatch '\A([a-zA-Z]+)="([^"\x00-\x1f\x7f-\xff]*)"\z' -or
            $Matches[1] -cnotin 'Title','BeginPrompt','CancelPrompt','ExtractDialogText','ExtractPathText',
                'ExtractTitle','GUIFlags','GUIMode','InstallPath','OverwriteMode','RunProgram') { throw 'Unknown SFX directive' }
        $values.Add($Matches[1], $Matches[2])
    }
    $command = 'git-bash.exe --needs-console --hide --no-cd --command=post-install.bat'
    if ($values.RunProgram -cne $command) { throw 'Unexpected SFX command' }
    return @{ offset = $open[0].Index; bytes = $Start - $open[0].Index; runProgram = $command }
}

function New-Slice([byte[]] $Bytes, [hashtable] $Signature) {
    $start = [PortableEvidence]::FindHeader($Bytes)
    if ($start -ne $asset.candidate) { throw "Review candidate: observed S=$start" }
    $config = Read-Configuration $Bytes $start
    # FindHeader bounded both unsigned fields by the pinned file length before narrowing.
    $offset = [int][BitConverter]::ToUInt64($Bytes, $start + 12)
    $size = [int][BitConverter]::ToUInt64($Bytes, $start + 20)
    $next = $start + 32 + $offset
    $end = $next + $size
    $length = $end - $start
    if ($Bytes[$start + 6] -ne 0 -or $Bytes[$start + 7] -gt 4 -or $Bytes[$next] -notin 1, 23) {
        throw 'Unknown 7z version or Next Header type'
    }
    $padding = $Signature.offset - $end
    if ($padding -lt 0 -or $padding -ge 8) { throw 'Unknown tail or overlapping certificate' }
    for ($i = $end; $i -lt $Signature.offset; $i++) {
        if ($Bytes[$i]) { throw 'Nonzero PE padding' }
    }
    $region = [IO.MemoryStream]::new($Bytes, $start, $length, $false)
    try { $digest = Get-Hash $region } finally { $region.Dispose() }
    $out = $storage.CreateNew($slicePath)
    try { $out.Write($Bytes, $start, $length) } finally { $out.Dispose() }
    return @{
        start = $start; nextOffset = $offset; nextSize = $size; nextStart = $next; end = $end; bytes = $length
        headerHex = [Convert]::ToHexString($Bytes, $start, 32).ToLowerInvariant()
        magic = [Convert]::ToHexString($Bytes, $start, 6); version = [Convert]::ToHexString($Bytes, $start + 6, 2)
        startCRC32 = [BitConverter]::ToUInt32($Bytes, $start + 8).ToString('x8')
        nextCRC32 = [BitConverter]::ToUInt32($Bytes, $start + 28).ToString('x8')
        encodedHeader = $Bytes[$next] -eq 23; tailBytes = $Bytes.Length - $end; zeroPadding = $padding
        sha256 = $digest; config = $config
    }
}

function Invoke-ArchiveReader([hashtable] $Index, [switch] $CheckNames) {
    # Never pass archive member names from the listing to a process.
    $info = [Diagnostics.ProcessStartInfo]::new($reader)
    $info.UseShellExecute = $false
    $info.WorkingDirectory = $PSScriptRoot
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardError = $true
    $info.RedirectStandardOutput = $true
    $info.StandardOutputEncoding = $utf8
    $info.Environment.Clear()
    $info.Environment['SystemRoot'] = [Environment]::GetFolderPath('Windows')
    $info.Environment['PATH'] = [Environment]::SystemDirectory
    $info.Environment['TEMP'] = $info.Environment['TMP'] = $Work
    $mode = if ($Index) {
        'x', '-so'
    } elseif ($CheckNames) {
        # StdOutStream.cpp maps CR/LF to '_'. Ask the archive matcher before display normalization.
        # A positive control checks that filtering ran, not that every raw name is lossless.
        'l', '-slt', '-ba', '-r', '-ssc', '-i!post-install.bat', "-i!*`r*", "-i!*`n*"
    } else {
        'l', '-slt'
    }
    foreach ($arg in $mode + @('-bd', '-sccUTF-8', '-t7z', '--', $slicePath)) { $info.ArgumentList.Add($arg) }
    $process = [Diagnostics.Process]::Start($info)
    try {
        $process.StandardInput.Close()
        $errorText = $process.StandardError.ReadToEndAsync()
        if ($Index) {
            Write-ReferenceTree $process.StandardOutput.BaseStream $Index
        } else {
            $listing = $process.StandardOutput.ReadToEnd()
        }
        if (!$process.WaitForExit(30000) -or $process.ExitCode -ne 0 -or $errorText.GetAwaiter().GetResult()) {
            throw 'Archive reader failed'
        }
        if (!$Index) { return $listing }
    } finally {
        if (!$process.HasExited) { $process.Kill($true); $process.WaitForExit() }
        $process.Dispose()
    }
}

function Read-Properties([string] $Record, [string[]] $Allowed) {
    $fields = @{}
    foreach ($line in $Record.Split("`n")) {
        if ($line -cnotmatch '\A([A-Za-z ]+) = ([^\p{Cc}]*)\z' -or $Matches[1] -cnotin $Allowed) {
            throw 'Unsupported technical listing field'
        }
        $fields.Add($Matches[1], $Matches[2])
    }
    return $fields
}

function Assert-Method([string] $Method) {
    # These are observations only. Display names say nothing about coder connections or the encoded header.
    foreach ($token in $Method.Split(' ')) {
        if ($token -cnotmatch '\A(?:Copy|LZMA2?|Delta|BCJ2?|PPC|IA64|SPARC|ARM64|ARM|ARMT|RISCV)(?::[0-9a-zA-Z]+)*\z') {
            throw 'Unknown archive method'
        }
    }
}

function Add-Path([hashtable] $Index, [hashtable] $Entry) {
    $path = $Entry.path
    if (!$path -or $path.Length -gt 512 -or $path -match '[<>:"|?*\p{Cc}\p{Cf}\ufffd]' -or
        !$path.IsNormalized()) { throw 'Invalid archive path' }
    $prefix = ''
    foreach ($part in $path.Split('/')) {
        $device = $part.Split('.')[0].TrimEnd(' ')
        if (!$part -or $part.Length -gt 255 -or $part -match '[. ]\z|~[0-9]' -or
            $device -match '\A(?:CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|CLOCK\$|(?:COM|LPT)[0-9¹²³])\z') {
            throw 'Invalid path segment'
        }
        $prefix = if ($prefix) { "$prefix/$part" } else { $part }
        $leaf = $prefix.Equals($path)
        $prior = $null
        [void]$Index.items.TryGetValue($prefix, [ref]$prior)
        if ($prior -and (!$prior.path.Equals($prefix) -or !$prior.directory)) { throw 'Windows path collision' }
        if ($leaf) {
            if ($prior -and ($prior.explicit -or !$Entry.directory)) { throw 'Duplicate or conflicting entry' }
            $Index.items[$prefix] = $Entry
        } elseif (!$prior) {
            $Index.items.Add($prefix, @{ path = $prefix; directory = $true; explicit = $false })
        }
    }
    if ($Index.items.Count -gt 50000) { throw 'Entry limit exceeded' }
    $Index.maxRelativeLength = [Math]::Max($Index.maxRelativeLength, $path.Length)
}

function Add-Record([hashtable] $Index, [hashtable] $Record) {
    # Only plain Windows attributes. No reparse, Unix mode, anti-item, link or alternate-stream fields.
    if ($Record.Attributes -cnotmatch '\A[RHSDAIN]+\z' -or $Record.Encrypted -cne '-' -or
        $Record.Size -cnotmatch '\A[0-9]+\z') { throw 'Unsupported entry metadata' }
    $entry = @{
        path = $Record.Path.Replace('\', '/'); directory = $Record.Attributes.Contains('D')
        explicit = $true; size = [int]$Record.Size; crc = 0u; block = $null
    }
    if ($Record.Block -ceq '') {
        if ($entry.size -or $Record.Method -or $Record.CRC -cnotin '', '00000000') { throw 'Invalid empty entry' }
    } else {
        if ($entry.directory -or $Record.Block -cnotmatch '\A[0-9]+\z' -or $Record.CRC -cnotmatch '\A[0-9a-fA-F]{8}\z') {
            throw 'Unknown block, directory stream or missing CRC'
        }
        $entry.block = [int]$Record.Block
        $entry.crc = [Convert]::ToUInt32($Record.CRC, 16)
        if ($entry.block -eq $Index.blocks.Count) {
            Assert-Method $Record.Method
            $Index.blocks.Add(@{ block = $entry.block; method = $Record.Method; bytes = 0L; files = 0 })
        }
        if ($entry.block -ne $Index.blocks.Count - 1) { throw 'Unexpected block order' }
        $block = $Index.blocks[$entry.block]
        if ($block.method -cne $Record.Method) { throw 'Inconsistent method in block' }
        $block.bytes += $entry.size
        $block.files++
        $Index.unpackedBytes += $entry.size
        # CI resource ceilings, not guarantees about Setup memory consumption.
        if ($block.bytes -gt 256MB -or $Index.unpackedBytes -gt 1GB) { throw 'Expansion needs review' }
    }
    Add-Path $Index $entry
    if (!$entry.directory) { $Index.files.Add($entry) }
}

function Read-Index([string] $Listing, [int] $Length) {
    $sections = $Listing.Replace("`r`n", "`n").TrimEnd("`n") -csplit '\n(?:--|----------)\n'
    if ($sections.Count -ne 3 -or $sections[0] -cnotmatch '(?m)^7-Zip[^\n]*\b26\.02\b') { throw 'Unexpected tool banner' }
    $archive = Read-Properties $sections[1].TrimEnd("`n") @('Path','Type','Physical Size','Headers Size','Method','Solid','Blocks')
    if ($archive.Type -cne '7z' -or $archive.'Physical Size' -cne $Length.ToString() -or
        $archive.Blocks -cnotmatch '\A[1-9][0-9]*\z' -or $archive.Solid -cnotin '+', '-') { throw 'Wrong archive' }
    Assert-Method $archive.Method
    $index = @{
        items = [Collections.Generic.Dictionary[string,hashtable]]::new([StringComparer]::OrdinalIgnoreCase)
        files = [Collections.Generic.List[hashtable]]::new()
        blocks = [Collections.Generic.List[hashtable]]::new()
        unpackedBytes = 0L; maxRelativeLength = 0; solid = $archive.Solid; method = $archive.Method
    }
    $fields = 'Path','Size','Packed Size','Modified','Created','Accessed','Attributes','CRC','Encrypted','Method','Block'
    # Commit the per-entry observations in listing order without exporting a full file list.
    $observations = [Text.StringBuilder]::new()
    foreach ($record in ($sections[2] -csplit '\n\n')) {
        $item = Read-Properties $record $fields
        Add-Record $index $item
        [void]$observations.Append("$($item.Path)|$($item.Block)|$($item.Size)|$($item.Encrypted)`n")
    }
    if ($index.blocks.Count -ne [int]$archive.Blocks) { throw 'Missing blocks' }
    $index.blockMapSHA256 = Get-UnicodeHash $observations.ToString()
    return $index
}

function Write-ReferenceTree([IO.Stream] $Stream, [hashtable] $Index) {
    $storage.NewDirectory($tree)
    foreach ($path in $Index.paths) {
        if ($Index.items[$path].directory) { $storage.NewDirectory("$tree\$($path.Replace('/', '\'))") }
    }
    foreach ($file in $Index.files) {
        $path = [IO.Path]::Combine($tree, $file.path.Replace('/', '\'))
        $file.sha256 = $storage.WriteEntry($Stream, $path, $file.size, $file.crc)
    }
    if ($Stream.ReadByte() -ne -1) { throw 'Extra unpacked data' }
}

function Assert-ReferenceTree([hashtable] $Index) {
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($tree)
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    while ($pending.Count) {
        $directory = $pending.Pop()
        $storage.CheckDirectory($directory)
        [PortableEvidence]::CheckStreams($directory, $true)
        foreach ($path in [IO.Directory]::EnumerateFileSystemEntries($directory)) {
            $relative = $path.Substring($tree.Length + 1).Replace('\', '/')
            $entry = $Index.items[$relative]
            $attributes = [IO.File]::GetAttributes($path)
            if (!$entry -or !$relative.Equals($entry.path) -or !$seen.Add($relative) -or
                ($attributes -band [IO.FileAttributes]::ReparsePoint) -or
                $entry.directory -ne [bool]($attributes -band [IO.FileAttributes]::Directory)) { throw 'Tree mismatch' }
            if ($entry.directory) { $pending.Push($path); continue }
            $file = [PortableEvidence]::Lock($path)
            try {
                [PortableEvidence]::CheckStreams($path, $false)
                if ($file.Length -ne $entry.size -or (Get-Hash $file) -cne $entry.sha256) { throw 'Changed file' }
            } finally { $file.Dispose() }
        }
    }
    if ($seen.Count -ne $Index.items.Count) { throw 'Incomplete tree' }
}

function Get-UnicodeHash([string] $Text) {
    $bytes = [Text.Encoding]::Unicode.GetBytes($Text)
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
}

function Get-TreeDigest([hashtable] $Index, [string] $SliceSHA256) {
    $manifest = [Text.StringBuilder]::new("GIT1|$Target|$($asset.sha256)|$SliceSHA256`n")
    foreach ($path in $Index.paths) {
        $item = $Index.items[$path]
        if ($item.directory) {
            [void]$manifest.Append("D|$path`n")
        } else {
            [void]$manifest.Append("F|$path|$($item.size)|$($item.sha256)`n")
        }
    }
    Get-UnicodeHash $manifest.ToString()
}

function Get-ReviewPaths([hashtable] $Index) {
    $runtime = $asset.runtime
    $bat = 'post-install.bat'
    $docs = 'README.portable', 'etc/package-versions.txt'
    $programs = 'cmd/git.exe', 'bin/bash.exe', 'usr/bin/bash.exe', 'git-bash.exe', 'LICENSE.txt', "$runtime/bin/git.exe"
    foreach ($required in @($bat) + $docs + $programs) {
        $item = $Index.items[$required]
        if (!$item -or $item.directory -or !$item.path.Equals($required) -or !$item.size) { throw 'Missing required file' }
    }
    $bat
    # ASCII basenames sort identically under ordinal UTF-16 and LC_COLLATE=C.
    foreach ($path in $Index.paths) {
        if ($path -notmatch '\Aetc/post-install/.*\.post\z') { continue }
        if ($path -cnotmatch '\Aetc/post-install/[a-zA-Z0-9_.-]+\.post\z' -or $Index.items[$path].directory) {
            throw 'Unsupported post-install path'
        }
        $path
    }
    $docs
}

function Read-ReviewFile([hashtable] $Entry) {
    $stream = [PortableEvidence]::Lock([IO.Path]::Combine($tree, $Entry.path))
    try {
        if (!$stream.Length -or $stream.Length -gt 4MB -or (Get-Hash $stream) -cne $Entry.sha256) {
            throw 'Invalid review input'
        }
        $stream.Position = 0
        $data = [byte[]]::new($stream.Length)
        $stream.ReadExactly($data, 0, $data.Length)
        $text = $utf8.GetString($data)
        if ($text.Contains("`0") -or [string]::IsNullOrWhiteSpace($text)) { throw 'Expected review text' }
        # Content and branch semantics require separate human review, never export the text.
        return @{ path = $Entry.path; bytes = $data.Length; sha256 = $Entry.sha256 }
    } finally { $stream.Dispose() }
}

function Get-RuntimeEvidence([hashtable] $Index) {
    $bin = $asset.runtime + '/bin/'
    $core = $asset.runtime + '/libexec/git-core/'
    $marker = $null
    [void]$Index.items.TryGetValue($core + 'dlls-copied', [ref]$marker)
    if ($marker -and $marker.directory) { throw 'Unexpected marker type' }
    $inventory = [Text.StringBuilder]::new()
    $dlls = 0
    foreach ($path in $Index.paths) {
        if (!$path.EndsWith('.dll', [StringComparison]::OrdinalIgnoreCase)) { continue }
        if ([IO.Path]::GetDirectoryName($path).Replace('\','/') + '/' -notin $bin, $core) { continue }
        $entry = $Index.items[$path]
        if ($entry.directory) { throw 'Unexpected DLL type' }
        [void]$inventory.Append("$path|$($entry.size)|$($entry.sha256)`n")
        $dlls++
    }
    return @{
        prefix = $asset.runtime; nativeGitSHA256 = $Index.items[$bin + 'git.exe'].sha256
        markerPresent = [bool]$marker; markerSHA256 = if ($marker) { $marker.sha256 }
        dllCount = $dlls; dllInventorySHA256 = Get-UnicodeHash $inventory.ToString()
    }
}

$phase = 'fixture'
$storage = $tool = $source = $slice = $null
try {
    Assert-Fixture
    Initialize-Reader
    $fixture = [IO.Path]::GetDirectoryName($Work)
    $storage = [PortableEvidence]::new($fixture)
    $owner = [Security.Principal.WindowsIdentity]::GetCurrent().User
    Assert-Private $fixture $owner
    $storage.NewDirectory($Work)
    Assert-Private $Work $owner
    $phase = 'archive tool identity'
    $tool = [PortableEvidence]::Lock($reader)
    if ($tool.Length -ne 602112 -or (Get-Hash $tool) -cne $readerSHA256) { throw 'Untrusted tool' }

    $phase = 'release download'
    Receive-Asset
    $phase = 'source digest'
    $source = [PortableEvidence]::Lock($sourcePath)
    [PortableEvidence]::CheckStreams($sourcePath, $false)
    if ($source.Length -ne $asset.bytes -or (Get-Hash $source) -cne $asset.sha256) { throw 'Untrusted asset' }
    $bytes = [byte[]]::new($source.Length)
    $source.Position = 0
    $source.ReadExactly($bytes, 0, $bytes.Length)
    $phase = 'Authenticode and PE'
    $signature = Read-Signature $bytes
    $phase = 'SFX, header and tail'
    $range = New-Slice $bytes $signature
    $bytes = $null
    $slice = [PortableEvidence]::Lock($slicePath)
    [PortableEvidence]::CheckStreams($slicePath, $false)
    if ($slice.Length -ne $range.bytes -or (Get-Hash $slice) -cne $range.sha256) { throw 'Changed slice' }

    $phase = '7z listing'
    $index = Read-Index (Invoke-ArchiveReader) $range.bytes
    $index.paths = [string[]]$index.items.Keys
    [Array]::Sort($index.paths, [StringComparer]::Ordinal)
    $phase = 'review paths'
    $review = @(Get-ReviewPaths $index)
    $phase = 'archive name filter'
    $matchesFound = [regex]::Matches((Invoke-ArchiveReader -CheckNames), '(?m)^Path = ([^\r\n]*)\r?$')
    if ($matchesFound.Count -ne 1 -or $matchesFound[0].Groups[1].Value -cne 'post-install.bat') {
        throw 'Cannot rule out normalized controls'
    }
    $phase = 'reference extraction'
    Invoke-ArchiveReader $index
    $phase = 'reference tree'
    Assert-ReferenceTree $index
    $phase = 'M0 and review inputs'
    $vector = "D|docs`nF|docs/中文.txt|0|e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`n"
    return @{
        target = $Target; status = 'Unverified'; assetID = $asset.id; asset = $asset.name
        sourceSHA256 = $asset.sha256; sourceBytes = $source.Length; signature = $signature
        sliceSHA256 = $range.sha256; slice = $range
        toolVersion = '26.02'; toolSHA256 = $readerSHA256; physicalSize = $slice.Length
        solid = $index.solid; method = $index.method; blocks = $index.blocks.ToArray()
        blockMapSHA256 = $index.blockMapSHA256; encryptedEntries = 0
        rawNameFidelity = 'Unverified'; coderTopology = 'Unverified'; basicCompatibility = 'Unverified'
        entryCount = $index.items.Count; fileCount = $index.files.Count; maxRelativeLength = $index.maxRelativeLength
        unpackedBytes = $index.unpackedBytes; treeSHA256 = Get-TreeDigest $index $range.sha256
        unicodeVectorSHA256 = Get-UnicodeHash $vector
        reviewFiles = @(foreach ($path in $review) { Read-ReviewFile $index.items[$path] })
        runtimeBefore = Get-RuntimeEvidence $index; scriptReview = 'Unverified'; initialization = 'Unverified'
    }
} catch {
    # Do not include exception messages, redirect tokens, command output or local paths in CI logs.
    if ($_.Exception.Message -cmatch '\AReview candidate: observed S=[0-9]+\z') { throw }
    throw "PortableGit evidence blocked: $phase"
} finally {
    foreach ($lock in $slice, $source, $tool, $storage) { if ($lock) { $lock.Dispose() } }
}
