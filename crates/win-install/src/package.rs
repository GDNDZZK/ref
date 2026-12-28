//! The installed all-ZIP profile. No path opens, shell extraction or candidate execution.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};

use flate2::{Decompress, FlushDecompress, Status};
use rawzip::{CompressionMethod, CreatorSystem, ReaderAt, ZipArchive, ZipFileHeaderRecord};
use serde::{Deserialize, Serialize};
use sha2::{Digest as ShaDigest, Sha256};

use crate::fs::{Rel, parse_rel, validate_tree};
use crate::{Digest, ErrorKind, MaintenanceError, R};

pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 4096;
const CHUNK: usize = 64 * 1024;
const SERVER: &str = "ref-server.exe";
const GUI: &str = "ref-gui.exe";
const EXES: [&str; 4] = ["ref.exe", SERVER, "ref-web.exe", GUI];
const REQUIRED: [&str; 6] = [
    "README.md",
    "README.zh-CN.md",
    "LICENSE",
    "Qt6Core.dll",
    "Qt6Quick.dll",
    "plugins/platforms/qwindows.dll",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackageSpec {
    pub tag: String,
    pub display_version: String,
    pub target: String,
    pub archive_name: String,
    pub archive_sha256: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    pub spec: PackageSpec,
    pub files: Vec<PackageFile>,
    pub dirs: Vec<Rel>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageFile {
    pub path: Rel,
    pub bytes: u64,
    pub sha256: Digest,
    // Never restore a seek range from the build manifest or state slots.
    #[serde(skip)]
    payload: Payload,
}

fn invalid(stage: &'static str) -> MaintenanceError {
    MaintenanceError::new(ErrorKind::InvalidPackage, stage)
}

fn zip_error(error: rawzip::Error) -> MaintenanceError {
    match error.into_kind() {
        rawzip::ErrorKind::IO(e) if e.kind() != io::ErrorKind::UnexpectedEof => e.into(),
        _ => invalid("ZIP structure"),
    }
}

// A workflow_dispatch SHA is opaque even when it looks like a numeric SemVer
// identifier with leading zeroes. Only the workflow's exact -dev.<sha> qualifies.
fn dispatch_sha(version: &str) -> Option<&str> {
    let (core, sha) = version.split_once("-dev.")?;
    if sha.len() != 7 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let version = semver::Version::parse(core).ok()?;
    (version.pre.is_empty() && version.build.is_empty()).then_some(sha)
}

impl PackageSpec {
    pub fn validate(&self) -> R<()> {
        machine(&self.target)?;
        let tag = self.tag.as_str();
        let display = self.display_version.as_str();
        if tag.len() > 128 || display.len() >= 128 {
            return Err(invalid("package version"));
        }
        let release = tag.strip_prefix(['v', 'V']).unwrap_or(tag) == display
            && semver::Version::parse(display).is_ok();
        let matches_version = release || dispatch_sha(display) == Some(tag);
        let name = format!("ref-all-{tag}-{}.zip", self.target);
        if !matches_version || self.archive_name != name {
            return Err(invalid("package name/version"));
        }
        Ok(())
    }
}

/// The caller keeps the archive handle pinned against writes/deletes through staging.
pub fn inspect(zip: &File, expected: &PackageSpec) -> R<Package> {
    inspect_archive(zip, expected)
}

fn inspect_archive(mut zip: impl Read + Seek, expected: &PackageSpec) -> R<Package> {
    expected.validate()?;
    let len = zip.seek(SeekFrom::End(0))?;
    if !(EOCD_SIZE as u64..=MAX_ARCHIVE_BYTES).contains(&len) {
        return Err(invalid("archive size"));
    }
    zip.rewind()?;
    let mut sha = Sha256::new();
    let actual = io::copy(&mut zip.by_ref().take(len), &mut sha)?;
    if actual != len || Digest(sha.finalize().into()) != expected.archive_sha256 {
        return Err(invalid("archive digest"));
    }

    let root = expected.archive_name.trim_end_matches(".zip");
    let index = Index::read(&mut zip, len, root)?;
    let mut files = Vec::with_capacity(index.files.len());
    for (path, (bytes, payload)) in index.files {
        let mut image = EXES
            .contains(&path.as_str())
            .then(|| ImageProbe::new(bytes));
        let sha256 = payload
            .stream(&mut zip, bytes, |chunk| {
                if let Some(image) = &mut image {
                    image.consume(chunk, path.as_str(), expected)?;
                }
                Ok(())
            })
            .map_err(|e| e.at(&path))?;
        if let Some(image) = image {
            image
                .finish(path.as_str(), expected)
                .map_err(|e| e.at(&path))?;
        }
        files.push(PackageFile {
            path,
            bytes,
            sha256,
            payload,
        });
    }
    Ok(Package {
        spec: expected.clone(),
        files,
        dirs: index.dirs.into_iter().collect(),
    })
}

impl PackageFile {
    /// `out` is a fresh private file; the owner verifies its ID, flushes and syncs it.
    pub(crate) fn extract(&self, mut zip: &File, out: &mut impl Write) -> R<()> {
        let digest = self
            .payload
            .stream(&mut zip, self.bytes, |chunk| {
                out.write_all(chunk)?;
                Ok(())
            })
            .map_err(|e| e.at(&self.path))?;
        if digest != self.sha256 {
            return Err(invalid("staged digest").at(&self.path));
        }
        Ok(())
    }
}

// rawzip exposes every original record. Check the single-disk framing as well:
// no rebasing, prelude, data descriptors, unlisted local records or trailers.
const EOCD_SIZE: usize = 22;
const CENTRAL_DISK_OFFSET: u64 = 34;
const EFS: u16 = 1 << 11;
const DEFLATE_OPTIONS: u16 = 0b110;
const DIRECTORY: u32 = 0x10;
const WINDOWS_ATTRIBUTES: u32 = DIRECTORY | 0x20 | 0x80 | 0x01; // archive, normal, read-only
const NTFS_TIME_HEADER: [u8; 12] = [10, 0, 32, 0, 0, 0, 0, 0, 1, 0, 24, 0];

fn word(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn dword(data: &[u8], offset: usize) -> u32 {
    u32::from(word(data, offset)) | (u32::from(word(data, offset + 2)) << 16)
}

fn check_directory(archive: &ZipArchive<impl ReaderAt>, len: u64) -> R<usize> {
    let offset = len - EOCD_SIZE as u64;
    let mut end = [0; EOCD_SIZE];
    archive.get_ref().read_exact_at(&mut end, offset)?;
    let count = word(&end, 10);
    let start = u64::from(dword(&end, 16));
    let size = u64::from(dword(&end, 12));
    let one_disk = dword(&end, 4) == 0 && word(&end, 8) == count;
    let exact = archive.eocd_offset() == offset
        && archive.end_offset() == len
        && start == archive.directory_offset()
        && start + size == offset;
    if !one_disk
        || !exact
        || usize::from(count) > MAX_ENTRIES
        || u64::from(count) != archive.entries_hint()
    {
        return Err(invalid("ZIP directory bounds"));
    }
    Ok(usize::from(count))
}

fn check_extra(raw: &[u8]) -> R<()> {
    // 7-Zip stores the three NTFS timestamps in the central header. An alternate
    // filename, Unix link target, encryption record or ZIP64 override is not metadata.
    if raw.is_empty() || (raw.len() == 36 && raw.starts_with(&NTFS_TIME_HEADER)) {
        return Ok(());
    }
    Err(invalid("ZIP extra field"))
}

fn check_header(record: &ZipFileHeaderRecord<'_>) -> R<()> {
    let allowed = match record.compression_method() {
        CompressionMethod::STORE
            if record.compressed_size_hint() == record.uncompressed_size_hint() =>
        {
            EFS
        }
        CompressionMethod::DEFLATE if !record.is_dir() => EFS | DEFLATE_OPTIONS,
        _ => return Err(invalid("ZIP compression")),
    };
    if record.flags().bits() & !allowed != 0 || !record.comment().as_bytes().is_empty() {
        return Err(invalid("ZIP flags/comment"));
    }
    let system = record.version_made_by().creator_system();
    let attrs = record.external_attributes();
    let ordinary = matches!(system, CreatorSystem::FAT | CreatorSystem::NTFS)
        && attrs & !WINDOWS_ATTRIBUTES == 0;
    if !ordinary || (attrs & DIRECTORY != 0) != record.is_dir() {
        return Err(invalid("ZIP entry type"));
    }
    if record.is_dir() && (record.uncompressed_size_hint() != 0 || record.crc32() != 0) {
        return Err(invalid("nonempty ZIP directory"));
    }
    check_extra(record.extra_fields().remaining_bytes())
}

#[derive(Default)]
struct Index {
    files: BTreeMap<Rel, (u64, Payload)>,
    dirs: BTreeSet<Rel>,
}

// These names come from the archive, not from a live filesystem conflict.
fn member_path(raw: &str) -> R<Rel> {
    parse_rel(raw).map_err(|_| invalid("archive"))
}

impl Index {
    fn read(zip: &mut (impl Read + Seek), len: u64, root: &str) -> R<Self> {
        let mut buffer = vec![0; CHUNK];
        let mut local = vec![0; CHUNK];
        let archive = ZipArchive::from_seekable(zip, &mut buffer).map_err(zip_error)?;
        let count = check_directory(&archive, len)?;
        let mut entries = archive.entries(&mut buffer);
        let mut spans = Vec::with_capacity(count);
        let mut index = Self::default();
        let mut explicit_root = false;
        let mut remaining = MAX_UNPACKED_BYTES;
        for _ in 0..count {
            let record = entries
                .next_entry()
                .map_err(zip_error)?
                .ok_or_else(|| invalid("ZIP count"))?;
            check_header(&record)?;
            let bytes = record.uncompressed_size_hint();
            remaining = remaining
                .checked_sub(bytes)
                .ok_or_else(|| invalid("ZIP expansion"))?;
            let payload = Payload::locate(&archive, &record, &mut local)?;
            spans.push((record.local_header_offset(), payload.start + payload.packed));

            let raw = record.file_path().as_bytes();
            if !record.flags().is_utf8() && !raw.is_ascii() {
                return Err(invalid("ZIP legacy encoding"));
            }
            let name = std::str::from_utf8(raw).map_err(|_| invalid("ZIP UTF-8"))?;
            let tail = name
                .strip_prefix(root)
                .and_then(|s| s.strip_prefix('/'))
                .ok_or_else(|| invalid("ZIP root"))?;
            let unique = if tail.is_empty() {
                !std::mem::replace(&mut explicit_root, true)
            } else if let Some(dir) = tail.strip_suffix('/') {
                index.dirs.insert(member_path(dir)?)
            } else {
                index
                    .files
                    .insert(member_path(tail)?, (bytes, payload))
                    .is_none()
            };
            if !unique {
                return Err(invalid("duplicate ZIP path"));
            }
        }
        if entries.next_offset() != archive.eocd_offset() {
            return Err(invalid("ZIP directory extent"));
        }
        spans.sort_unstable();
        let mut next = 0;
        for (start, end) in spans {
            if start != next {
                return Err(invalid("overlapping or unlisted ZIP records"));
            }
            next = end;
        }
        if next != archive.directory_offset() {
            return Err(invalid("ZIP data extent"));
        }
        index.complete()?;
        Ok(index)
    }

    fn complete(&mut self) -> R<()> {
        // Explicit records must be unique even if an earlier child implied the directory.
        let explicit = self.dirs.clone();
        for path in self.files.keys().chain(&explicit) {
            let mut tail = path.as_str();
            while let Some((parent, _)) = tail.rsplit_once('/') {
                if !self.dirs.insert(member_path(parent)?) {
                    break;
                }
                tail = parent;
                if self.files.len() + self.dirs.len() > MAX_ENTRIES {
                    return Err(invalid("ZIP implicit directory limit"));
                }
            }
        }
        validate_tree(self.files.keys(), &self.dirs).map_err(|_| invalid("archive"))?;
        self.check_layout()
    }

    fn check_layout(&self) -> R<()> {
        let names = self
            .files
            .iter()
            .filter(|(_, (bytes, _))| *bytes != 0)
            .map(|(path, _)| path.as_str());
        for name in EXES.into_iter().chain(REQUIRED) {
            if !names.clone().any(|p| p == name) {
                return Err(invalid("incomplete all ZIP"));
            }
        }
        for module in [
            "org/kde/syntaxhighlighting/qmldir",
            "QtQuick/Controls/Basic/qmldir",
            "QtQuick/Dialogs/qmldir",
        ] {
            if !names.clone().any(|p| matches_path_suffix(p, module)) {
                return Err(invalid("missing GUI module"));
            }
        }
        let runtime = names.clone().any(|p| {
            let base = p.rsplit('/').next().unwrap().to_ascii_lowercase();
            base.starts_with("vcruntime140") && base.ends_with(".dll")
        });
        let syntax = names.clone().any(|p| {
            p.rsplit('/')
                .next()
                .unwrap()
                .eq_ignore_ascii_case("KF6SyntaxHighlighting.dll")
        });
        if !runtime || !syntax || !names.clone().any(|p| p.starts_with("docs/")) {
            return Err(invalid("missing runtime or documentation"));
        }
        // Match verify-gui-package.sh: only Basic and its implementation ship.
        for dir in &self.dirs {
            if let Some((parent, style)) = dir.as_str().rsplit_once('/')
                && matches_path_suffix(parent, "QtQuick/Controls")
                && !matches!(style, "impl" | "Basic")
            {
                return Err(invalid("unexpected GUI style"));
            }
        }
        for path in self.files.keys() {
            let base = path.as_str().rsplit('/').next().unwrap();
            if let Some((_, style)) = base.split_once("QuickControls2")
                && [
                    "Fusion",
                    "Imagine",
                    "Material",
                    "Universal",
                    "FluentWinUI3",
                    "Windows",
                    "MacOS",
                    "IOS",
                ]
                .iter()
                .any(|prefix| style.starts_with(*prefix))
            {
                return Err(invalid("unexpected GUI style library"));
            }
        }
        Ok(())
    }
}

fn matches_path_suffix(path: &str, suffix: &str) -> bool {
    path.strip_suffix(suffix)
        .is_some_and(|s| s.is_empty() || s.ends_with('/'))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Payload {
    start: u64,
    packed: u64,
    method: CompressionMethod,
    crc: u32,
}

impl Payload {
    fn locate(
        archive: &ZipArchive<impl ReaderAt>,
        record: &ZipFileHeaderRecord<'_>,
        buffer: &mut [u8],
    ) -> R<Self> {
        // The per-record start disk is not exposed by rawzip.
        let mut disk = [0; 2];
        let offset = record.central_directory_offset() + CENTRAL_DISK_OFFSET;
        archive.get_ref().read_exact_at(&mut disk, offset)?;
        if disk != [0; 2] || record.local_header_offset() >= archive.directory_offset() {
            return Err(invalid("ZIP local header offset"));
        }
        let entry = archive.get_entry(record.wayfinder()).map_err(zip_error)?;
        let (start, end) = entry.compressed_data_range();
        if end > archive.directory_offset() {
            return Err(invalid("ZIP payload bounds"));
        }
        let local = entry.local_header(buffer).map_err(zip_error)?;
        check_extra(local.extra_fields().remaining_bytes())?;
        let same_name = local.file_path().as_bytes() == record.file_path().as_bytes();
        let same_method = local.flags() == record.flags()
            && local.compression_method() == record.compression_method();
        let same_sizes = local.compressed_size_hint() == record.compressed_size_hint()
            && local.uncompressed_size_hint() == record.uncompressed_size_hint();
        if !same_name || !same_method || !same_sizes || local.crc32() != record.crc32() {
            return Err(invalid("inconsistent ZIP headers"));
        }
        Ok(Self {
            start,
            packed: end - start,
            method: record.compression_method(),
            crc: record.crc32(),
        })
    }

    fn stream(
        &self,
        zip: &mut (impl Read + Seek),
        bytes: u64,
        mut emit: impl FnMut(&[u8]) -> R<()>,
    ) -> R<Digest> {
        zip.seek(SeekFrom::Start(self.start))?;
        let mut input = BufReader::with_capacity(CHUNK, zip.take(self.packed));
        let mut remaining = bytes;
        let mut crc = crc32fast::Hasher::new();
        let mut sha = Sha256::new();
        let mut accept = |chunk: &[u8]| -> R<()> {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or_else(|| invalid("ZIP overrun"))?;
            crc.update(chunk);
            sha.update(chunk);
            emit(chunk)
        };
        if self.method == CompressionMethod::DEFLATE {
            inflate(&mut input, self.packed, accept)?;
        } else {
            loop {
                let chunk = input.fill_buf()?;
                let len = chunk.len();
                if len == 0 {
                    break;
                }
                accept(chunk)?;
                input.consume(len);
            }
        }
        if remaining != 0 || crc.finalize() != self.crc {
            return Err(invalid("ZIP length/CRC"));
        }
        Ok(Digest(sha.finalize().into()))
    }
}

// Require a real end-of-stream, not just EOF on a truncated compressed range.
fn inflate(input: &mut impl BufRead, packed: u64, mut accept: impl FnMut(&[u8]) -> R<()>) -> R<()> {
    let mut decoder = Decompress::new(false);
    let mut output = vec![0; CHUNK];
    loop {
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        let status = decoder
            .decompress(input.fill_buf()?, &mut output, FlushDecompress::None)
            .map_err(|_| invalid("invalid Deflate stream"))?;
        let used = decoder.total_in() - before_in;
        let produced = decoder.total_out() - before_out;
        input.consume(used as usize);
        if produced != 0 {
            accept(&output[..produced as usize])?;
        }
        if status == Status::StreamEnd {
            return if decoder.total_in() == packed {
                Ok(())
            } else {
                Err(invalid("Deflate trailer"))
            };
        }
        if used == 0 && produced == 0 {
            return Err(invalid("truncated Deflate stream"));
        }
    }
}

const PE_HEADERS: usize = 64 * 1024;
const DOS_HEADER: usize = 64;
const COFF_END: usize = 24; // includes the PE signature
const PE32_PLUS: u16 = 0x20b;
const OPTIONAL_SIZE: usize = 240;
const SECTION_SIZE: usize = 40;
const MAX_SECTIONS: usize = 96;
const EXECUTABLE: u16 = 0x0002;
const DLL: u16 = 0x2000;
const GUI_SUBSYSTEM: u16 = 2;
const CONSOLE_SUBSYSTEM: u16 = 3;
const MEM_EXECUTE: u32 = 0x2000_0000;
const MACHINE_ARM64: u16 = 0xaa64;
const PAGE_SIZE: u64 = 4096;
const FILE_ALIGNMENTS: std::ops::RangeInclusive<u64> = 512..=65536;
const READ_ONLY_DATA: u32 = 0x4000_0040;
const STAMP_SIZE: usize = 176;

fn machine(target: &str) -> R<u16> {
    match target {
        "x86_64-pc-windows-msvc" => Ok(0x8664),
        "aarch64-pc-windows-msvc" => Ok(MACHINE_ARM64),
        _ => Err(invalid("Windows target")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildStamp {
    pub display_version: String,
    pub target: String,
    pub state_min: u16,
    pub state_max: u16,
    pub recovery_min: u16,
    pub recovery_max: u16,
}

impl BuildStamp {
    fn parse(data: &[u8]) -> R<Self> {
        fn field(raw: &[u8]) -> R<String> {
            let end = raw
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| invalid("stamp terminator"))?;
            if raw[end..].iter().any(|&b| b != 0) {
                return Err(invalid("stamp encoding"));
            }
            String::from_utf8(raw[..end].to_vec()).map_err(|_| invalid("stamp text"))
        }

        if data.len() != STAMP_SIZE || &data[..8] != b"REFVER01" {
            return Err(invalid("server stamp"));
        }
        let stamp = Self {
            state_min: word(data, 8),
            state_max: word(data, 10),
            recovery_min: word(data, 12),
            recovery_max: word(data, 14),
            display_version: field(&data[16..144])?,
            target: field(&data[144..])?,
        };
        let state_v1 = stamp.state_min == 1 && stamp.state_max >= 1;
        let recovery_v1 = stamp.recovery_min == 1 && stamp.recovery_max >= 1;
        let version = semver::Version::parse(&stamp.display_version).is_ok()
            || dispatch_sha(&stamp.display_version).is_some();
        if !state_v1 || !recovery_v1 || !version {
            return Err(invalid("server compatibility"));
        }
        Ok(stamp)
    }
}

struct Image {
    machine: u16,
    stamp_at: Option<u64>,
}

impl Image {
    fn parse(header: &[u8], len: u64, name: &str) -> R<Self> {
        if header.len() < DOS_HEADER || &header[..2] != b"MZ" {
            return Err(invalid("DOS header"));
        }
        let offset = dword(header, 60) as usize;
        let pe = header.get(offset..).ok_or_else(|| invalid("PE offset"))?;
        if offset < DOS_HEADER || pe.len() < COFF_END + OPTIONAL_SIZE || &pe[..4] != b"PE\0\0" {
            return Err(invalid("PE header"));
        }
        let count = usize::from(word(pe, 6));
        let executable = word(pe, 22) & (EXECUTABLE | DLL) == EXECUTABLE;
        let optional = &pe[COFF_END..];
        let plus = usize::from(word(pe, 20)) == OPTIONAL_SIZE && word(optional, 0) == PE32_PLUS;
        if !executable || !plus || !(1..=MAX_SECTIONS).contains(&count) {
            return Err(invalid("PE32+ executable"));
        }
        let subsystem = if name == GUI {
            GUI_SUBSYSTEM
        } else {
            CONSOLE_SUBSYSTEM
        };
        if word(optional, 68) != subsystem {
            return Err(invalid("PE subsystem"));
        }
        let table = optional
            .get(OPTIONAL_SIZE..OPTIONAL_SIZE + SECTION_SIZE * count)
            .ok_or_else(|| invalid("PE section table"))?;
        let entry = u64::from(dword(optional, 16));
        let machine = word(pe, 4);
        let entry_width = if machine == MACHINE_ARM64 { 4 } else { 1 };
        // ImageBase is 64 KiB aligned. ARM64 entry must address a complete word.
        if word(optional, 24) != 0 || !entry.is_multiple_of(entry_width) {
            return Err(invalid("PE image/entry alignment"));
        }
        let section_align = u64::from(dword(optional, 32));
        let file_align = u64::from(dword(optional, 36));
        let image_size = u64::from(dword(optional, 56));
        let headers = u64::from(dword(optional, 60));
        let file_ok = file_align.is_power_of_two() && FILE_ALIGNMENTS.contains(&file_align);
        let section_ok = section_align.is_power_of_two() && section_align >= file_align;
        let low_alignment = section_align < PAGE_SIZE;
        if !file_ok || !section_ok || (low_alignment && section_align != file_align) {
            return Err(invalid("PE alignment"));
        }
        let table_end = offset + COFF_END + OPTIONAL_SIZE + table.len();
        if headers < table_end as u64 || headers > len || !headers.is_multiple_of(file_align) {
            return Err(invalid("PE headers extent"));
        }

        // Widen the 32-bit PE fields before adding or rounding up. Only the
        // intersection of the virtual section and its file data can back entry.
        let mut file_end = headers;
        let mut next_rva = headers.next_multiple_of(section_align);
        let mut executable_entry = false;
        let mut stamp_at = None;
        for section in table.chunks_exact(SECTION_SIZE) {
            let size = u64::from(dword(section, 8));
            let address = u64::from(dword(section, 12));
            let raw = u64::from(dword(section, 16));
            let start = u64::from(dword(section, 20));
            let flags = dword(section, 36);
            if raw != 0 {
                let aligned = start.is_multiple_of(file_align) && raw.is_multiple_of(file_align);
                let mapped = !low_alignment || address == start;
                if !aligned || !mapped || start < file_end || start + raw > len {
                    return Err(invalid("PE file section extent"));
                }
                file_end = start + raw;
            }
            if address != next_rva || size == 0 {
                return Err(invalid("PE virtual section extent"));
            }
            next_rva = (address + size.max(raw)).next_multiple_of(section_align);
            let entry_mapped = address <= entry && entry + entry_width <= address + size.min(raw);
            if flags & MEM_EXECUTE != 0 && entry_mapped {
                executable_entry = true;
            }
            if &section[..8] == b".refver\0" {
                let exact = size == STAMP_SIZE as u64 && raw >= size;
                if stamp_at.is_some() || !exact || flags != READ_ONLY_DATA {
                    return Err(invalid("ambiguous server stamp section"));
                }
                stamp_at = Some(start);
            }
        }
        if next_rva != image_size || !executable_entry {
            return Err(invalid("PE image size/entry point"));
        }
        Ok(Self { machine, stamp_at })
    }
}

/// Read the dedicated section without loading the executable or searching for magic bytes.
pub fn read_stamp(mut server: &File) -> R<BuildStamp> {
    let len = server.seek(SeekFrom::End(0))?;
    server.rewind()?;
    let mut header = vec![0; len.min(PE_HEADERS as u64) as usize];
    server.read_exact(&mut header)?;
    let image = Image::parse(&header, len, SERVER)?;
    let start = image
        .stamp_at
        .ok_or_else(|| invalid("missing server stamp"))?;
    let mut bytes = [0; STAMP_SIZE];
    server.seek(SeekFrom::Start(start))?;
    server.read_exact(&mut bytes)?;
    let stamp = BuildStamp::parse(&bytes)?;
    if image.machine != machine(&stamp.target)? {
        return Err(invalid("server stamp architecture"));
    }
    Ok(stamp)
}

// While hashing a compressed EXE retain only the header window and the stamp,
// which can start inside that window, span chunks or follow megabytes of code.
struct ImageProbe {
    len: u64,
    seen: u64,
    header: Vec<u8>,
    stamp_at: Option<u64>,
    stamp: Vec<u8>,
}

impl ImageProbe {
    fn new(len: u64) -> Self {
        Self {
            len,
            seen: 0,
            header: Vec::new(),
            stamp_at: None,
            stamp: Vec::new(),
        }
    }

    fn consume(&mut self, chunk: &[u8], name: &str, expected: &PackageSpec) -> R<()> {
        let limit = self.len.min(PE_HEADERS as u64) as usize;
        let mut read = 0;
        if self.header.len() < limit {
            read = chunk.len().min(limit - self.header.len());
            self.header.extend_from_slice(&chunk[..read]);
            self.seen += read as u64;
            if self.header.len() < limit {
                return Ok(());
            }
            let image = Image::parse(&self.header, self.len, name)?;
            if image.machine != machine(&expected.target)? {
                return Err(invalid("PE architecture"));
            }
            if name == SERVER {
                let start = image
                    .stamp_at
                    .ok_or_else(|| invalid("missing server stamp"))?;
                self.stamp_at = Some(start);
                if start < self.seen {
                    let end = self.seen.min(start + STAMP_SIZE as u64);
                    self.stamp
                        .extend_from_slice(&self.header[start as usize..end as usize]);
                }
            }
        }
        let tail = &chunk[read..];
        if let Some(start) = self.stamp_at {
            let skip = start.saturating_sub(self.seen).min(tail.len() as u64) as usize;
            let take = (STAMP_SIZE - self.stamp.len()).min(tail.len() - skip);
            self.stamp.extend_from_slice(&tail[skip..skip + take]);
        }
        self.seen += tail.len() as u64;
        Ok(())
    }

    fn finish(self, name: &str, expected: &PackageSpec) -> R<()> {
        if name != SERVER {
            return Ok(());
        }
        let stamp = BuildStamp::parse(&self.stamp)?;
        if stamp.target != expected.target || stamp.display_version != expected.display_version {
            return Err(invalid("server stamp version/target"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Cursor;

    const X64: &str = "x86_64-pc-windows-msvc";
    const ARM: &str = "aarch64-pc-windows-msvc";
    const VERSION: &str = "1.2.3-rc.2+build.7";
    const PE: usize = 128;
    const OPTIONAL: usize = PE + COFF_END;
    const SECTION: usize = OPTIONAL + OPTIONAL_SIZE;
    const STAMP_SECTION: usize = SECTION + SECTION_SIZE;
    const FILE_ALIGN: usize = 512;
    const STAMP_OFFSET: usize = FILE_ALIGN * 2;
    const TEXT_RVA: u32 = 0x1000;
    const CODE_RX: u32 = 0x6000_0020;

    fn spec(target: &str) -> PackageSpec {
        PackageSpec {
            tag: format!("v{VERSION}"),
            display_version: VERSION.into(),
            target: target.into(),
            archive_name: format!("ref-all-v{VERSION}-{target}.zip"),
            archive_sha256: Digest([0; 32]),
        }
    }

    fn put16(out: &mut [u8], start: usize, value: u16) {
        out[start..start + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(out: &mut [u8], start: usize, value: u32) {
        out[start..start + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn image(target: &str, name: &str, stamp_offset: usize) -> Vec<u8> {
        let server = name == SERVER;
        let code_size = (stamp_offset - FILE_ALIGN) as u32;
        let stamp_rva = (TEXT_RVA + code_size).next_multiple_of(TEXT_RVA);
        let image_size = if server {
            stamp_rva + TEXT_RVA
        } else {
            stamp_rva
        };
        let len = if server {
            stamp_offset + FILE_ALIGN
        } else {
            stamp_offset
        };
        let mut exe = vec![0; len];
        exe[..2].copy_from_slice(b"MZ");
        put32(&mut exe, 60, PE as u32);
        exe[PE..PE + 4].copy_from_slice(b"PE\0\0");
        put16(&mut exe, PE + 4, machine(target).unwrap());
        put16(&mut exe, PE + 6, if server { 2 } else { 1 });
        put16(&mut exe, PE + 20, OPTIONAL_SIZE as u16);
        put16(&mut exe, PE + 22, EXECUTABLE);
        put16(&mut exe, OPTIONAL, PE32_PLUS);
        put32(&mut exe, OPTIONAL + 4, code_size);
        put32(&mut exe, OPTIONAL + 16, TEXT_RVA + 16);
        put32(&mut exe, OPTIONAL + 20, TEXT_RVA);
        exe[OPTIONAL + 24..OPTIONAL + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        put32(&mut exe, OPTIONAL + 32, TEXT_RVA);
        put32(&mut exe, OPTIONAL + 36, FILE_ALIGN as u32);
        put32(&mut exe, OPTIONAL + 56, image_size);
        put32(&mut exe, OPTIONAL + 60, FILE_ALIGN as u32);
        put16(
            &mut exe,
            OPTIONAL + 68,
            if name == GUI {
                GUI_SUBSYSTEM
            } else {
                CONSOLE_SUBSYSTEM
            },
        );
        put32(&mut exe, OPTIONAL + 108, 16);

        exe[SECTION..SECTION + 5].copy_from_slice(b".text");
        put32(&mut exe, SECTION + 8, code_size);
        put32(&mut exe, SECTION + 12, TEXT_RVA);
        put32(&mut exe, SECTION + 16, code_size);
        put32(&mut exe, SECTION + 20, FILE_ALIGN as u32);
        put32(&mut exe, SECTION + 36, CODE_RX);
        if target == ARM {
            put32(&mut exe, FILE_ALIGN + 16, 0xd65f_03c0); // ret
        } else {
            exe[FILE_ALIGN + 16] = 0xc3; // ret
        }
        if server {
            exe[STAMP_SECTION..STAMP_SECTION + 8].copy_from_slice(b".refver\0");
            put32(&mut exe, STAMP_SECTION + 8, STAMP_SIZE as u32);
            put32(&mut exe, STAMP_SECTION + 12, stamp_rva);
            put32(&mut exe, STAMP_SECTION + 16, FILE_ALIGN as u32);
            put32(&mut exe, STAMP_SECTION + 20, stamp_offset as u32);
            put32(&mut exe, STAMP_SECTION + 36, READ_ONLY_DATA);
            exe[stamp_offset..stamp_offset + STAMP_SIZE]
                .copy_from_slice(&crate::build_stamp(VERSION, target));
        }
        exe
    }

    fn deflate(data: &[u8]) -> Vec<u8> {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn files(target: &str) -> Vec<(&'static str, Vec<u8>)> {
        let mut files = vec![("", vec![]), ("empty/", vec![])];
        for exe in EXES {
            files.push((exe, image(target, exe, STAMP_OFFSET)));
        }
        for name in REQUIRED.into_iter().chain([
            "docs/中文 path.txt",
            "VCRUNTIME140_1.dll",
            "KF6SyntaxHighlighting.dll",
            "qml/org/kde/syntaxhighlighting/qmldir",
            "qml/QtQuick/Controls/Basic/qmldir",
            "qml/QtQuick/Dialogs/qmldir",
        ]) {
            files.push((name, name.as_bytes().to_vec()));
        }
        files
    }

    // Synthetic Windows headers let tests corrupt one field without a ZIP writer
    // normalizing duplicate names, patching CRCs or adding data descriptors.
    fn archive(spec: &PackageSpec, items: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut zip = Vec::new();
        let mut directory = Vec::new();
        for (path, data) in items {
            let name = format!("{}/{path}", spec.archive_name.trim_end_matches(".zip"));
            let dir = name.ends_with('/');
            let compressed = path.ends_with(".exe");
            let body = if compressed {
                deflate(data)
            } else {
                data.clone()
            };
            let mut local = [0; 30];
            local[..4].copy_from_slice(b"PK\x03\x04");
            put16(&mut local, 4, 20);
            put16(&mut local, 6, if name.is_ascii() { 0 } else { EFS });
            put16(&mut local, 8, if compressed { 8 } else { 0 });
            put32(&mut local, 14, crc32fast::hash(data));
            put32(&mut local, 18, body.len() as u32);
            put32(&mut local, 22, data.len() as u32);
            put16(&mut local, 26, name.len() as u16);
            let mut central = [0; 46];
            central[..4].copy_from_slice(b"PK\x01\x02");
            put16(&mut central, 4, 63);
            central[6..32].copy_from_slice(&local[4..]);
            put16(&mut central, 30, 36);
            put32(&mut central, 38, if dir { DIRECTORY } else { 0x20 });
            put32(&mut central, 42, zip.len() as u32);
            zip.extend(local);
            zip.extend_from_slice(name.as_bytes());
            zip.extend(body);
            directory.extend(central);
            directory.extend_from_slice(name.as_bytes());
            directory.extend(NTFS_TIME_HEADER);
            directory.extend([0; 24]);
        }
        let mut end = [0; EOCD_SIZE];
        end[..4].copy_from_slice(b"PK\x05\x06");
        put16(&mut end, 8, items.len() as u16);
        put16(&mut end, 10, items.len() as u16);
        put32(&mut end, 12, directory.len() as u32);
        put32(&mut end, 16, zip.len() as u32);
        zip.extend(directory);
        zip.extend(end);
        zip
    }

    fn inspect_bytes(zip: &[u8], mut spec: PackageSpec) -> R<Package> {
        spec.archive_sha256 = Digest(Sha256::digest(zip).into());
        inspect_archive(Cursor::new(zip), &spec)
    }

    #[test]
    fn all_package_and_replay() {
        for target in [X64, ARM] {
            let expected = spec(target);
            let items = files(target);
            let zip = archive(&expected, &items);
            let pkg = inspect_bytes(&zip, expected.clone()).unwrap();
            assert_eq!(pkg.files.len(), items.len() - 2);
            for dir in ["empty", "docs", "qml/QtQuick/Controls/Basic"] {
                assert!(pkg.dirs.contains(&parse_rel(dir).unwrap()));
            }
            let json = serde_json::to_value(&pkg).unwrap();
            assert_eq!(json["spec"]["displayVersion"], VERSION);
            assert!(json["files"][0].get("payload").is_none());
            for item in pkg.files {
                let mut out = Vec::new();
                let hash = item
                    .payload
                    .stream(&mut Cursor::new(&zip), item.bytes, |chunk| {
                        out.extend_from_slice(chunk);
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(hash, item.sha256);
                let original = items
                    .iter()
                    .find(|(path, _)| *path == item.path.as_str())
                    .unwrap();
                assert_eq!(out, original.1);
            }
            assert!(inspect_archive(Cursor::new(&zip), &expected).is_err());
            let implicit = archive(&expected, &items[2..]);
            assert!(inspect_bytes(&implicit, expected).is_ok());
        }
    }

    #[test]
    fn exact_tag_and_dispatch_version() {
        let mut expected = spec(X64);
        expected.validate().unwrap();
        expected.display_version = "1.2.3-rc.2".into();
        assert!(expected.validate().is_err());
        expected.tag = "abc1234".into();
        expected.archive_name = format!("ref-all-abc1234-{X64}.zip");
        assert!(expected.validate().is_err());
        expected.display_version = "1.2.3-dev.abc1234".into();
        expected.validate().unwrap();
        expected.tag = "0123456".into();
        expected.archive_name = format!("ref-all-0123456-{X64}.zip");
        expected.display_version = "1.2.3-dev.0123456".into();
        expected.validate().unwrap();
        expected.target = "i686-pc-windows-msvc".into();
        assert!(expected.validate().is_err());
    }

    #[test]
    fn rejects_duplicates_aliases_and_implicit_conflicts() {
        let expected = spec(X64);
        for path in [
            "",
            "empty/",
            "ref.exe",
            "REF.EXE",
            "ref.exe/file",
            "docs",
            "Docs/new",
            "docs/../bad",
            "docs//bad",
            "docs/bad.",
            "docs/a:b",
            "docs/CON.txt",
            "docs/FILENA~1",
            ".REF-SETUP/bin/ref.exe",
            ".ref-backup/",
            ".ref-update-staging/new",
            "\\bad",
            "/bad",
            "qml/QtQuick/Controls/Fusion/",
            "Qt6QuickControls2WindowsStyleImpl.dll",
        ] {
            let mut items = files(X64);
            items.push((path, vec![]));
            let zip = archive(&expected, &items);
            let err = inspect_bytes(&zip, expected.clone()).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidPackage, "{path}");
            if matches!(path, "docs/CON.txt" | "REF.EXE" | ".ref-backup/") {
                assert_eq!(err.stage, "archive", "{path}");
            }
        }
    }

    #[test]
    fn rejects_forged_local_and_central_metadata() {
        let expected = spec(X64);
        let zip = archive(&expected, &files(X64));
        let end = zip.len() - EOCD_SIZE;
        let central = dword(&zip, end + 16) as usize;
        let extra = central + 46 + usize::from(word(&zip, central + 28));
        for (at, byte) in [
            (30, b'X'),
            (6, 1),
            (8, 8),
            (14, 1),
            (22, 1), // local header only
            (central + 5, 3),
            (central + 8, 1),
            (central + 8, 8),
            (central + 10, 9),
            (central + 34, 1),
            (central + 39, 4),
            (central + 41, 0xa0),
            (central + 42, 1),
            (extra, 1),
            (end + 4, 1),
            (end + 11, 0xff),
            (end + 19, 0xff),
        ] {
            let mut bad = zip.clone();
            bad[at] = byte;
            assert!(inspect_bytes(&bad, expected.clone()).is_err(), "{at}");
        }
        let mut other_root = zip.clone();
        other_root[30] = b'X';
        other_root[central + 46] = b'X';
        assert!(inspect_bytes(&other_root, expected.clone()).is_err());
        let mut broken_utf8 = zip;
        for offset in [30, central + 46] {
            broken_utf8[offset] = 0xff;
        }
        broken_utf8[7] = 8;
        broken_utf8[central + 9] = 8;
        assert!(inspect_bytes(&broken_utf8, expected).is_err());
    }

    #[test]
    fn rejects_false_counts_and_expansion_before_inflating() {
        let expected = spec(X64);
        let mut zip = archive(&expected, &files(X64)[2..]);
        let end = zip.len() - EOCD_SIZE;
        let central = dword(&zip, end + 16) as usize;
        put32(&mut zip, 22, MAX_UNPACKED_BYTES as u32);
        put32(&mut zip, central + 24, MAX_UNPACKED_BYTES as u32);
        let err = inspect_bytes(&zip, expected.clone()).unwrap_err();
        assert_eq!(err.stage, "ZIP expansion");
        put16(&mut zip, end + 8, MAX_ENTRIES as u16 + 1);
        put16(&mut zip, end + 10, MAX_ENTRIES as u16 + 1);
        assert!(inspect_bytes(&zip, expected).is_err());
    }

    #[test]
    fn requires_exact_stream_extent_crc_and_output_limit() {
        let plain = vec![42; 2 * CHUNK + 1];
        let packed = deflate(&plain);
        let mut payload = Payload {
            start: 0,
            packed: packed.len() as u64,
            method: CompressionMethod::DEFLATE,
            crc: crc32fast::hash(&plain),
        };
        let size = plain.len() as u64;
        let mut output = 0;
        let result = payload.stream(&mut Cursor::new(&packed), size - 1, |chunk| {
            output += chunk.len();
            Ok(())
        });
        assert!(result.is_err() && output < plain.len());
        let read = |payload: &Payload, input: &[u8]| {
            payload.stream(&mut Cursor::new(input), size, |_| Ok(()))
        };
        assert!(read(&payload, &packed).is_ok());
        payload.packed -= 1;
        assert!(read(&payload, &packed).is_err());
        payload.packed += 2;
        let mut extra = packed.clone();
        extra.push(0);
        assert!(read(&payload, &extra).is_err());
        payload.packed -= 1;
        payload.crc ^= 1;
        assert!(read(&payload, &packed).is_err());
    }

    #[test]
    fn requires_gui_dependencies_architecture_and_stamp() {
        let expected = spec(X64);
        for missing in [
            GUI,
            "Qt6Core.dll",
            "qml/QtQuick/Dialogs/qmldir",
            "VCRUNTIME140_1.dll",
        ] {
            let mut items = files(X64);
            items.retain(|(name, _)| *name != missing);
            assert!(inspect_bytes(&archive(&expected, &items), expected.clone()).is_err());
        }
        for (name, index) in [
            (GUI, OPTIONAL + 68),
            ("ref.exe", OPTIONAL + 68),
            (SERVER, OPTIONAL + 68),
            ("ref-web.exe", OPTIONAL + 68),
            ("ref.exe", PE + 4),
            (SERVER, STAMP_SECTION),
            (SERVER, STAMP_OFFSET),
            (SERVER, STAMP_OFFSET + 8),
            (SERVER, STAMP_OFFSET + 12),
            (SERVER, STAMP_OFFSET + 16),
            (SERVER, STAMP_OFFSET + 128),
            (SERVER, STAMP_OFFSET + 144),
        ] {
            let mut items = files(X64);
            let (_, exe) = items.iter_mut().find(|(path, _)| *path == name).unwrap();
            exe[index] ^= 1;
            assert!(
                inspect_bytes(&archive(&expected, &items), expected.clone()).is_err(),
                "{index}"
            );
        }
    }

    #[test]
    fn rejects_unmapped_or_non_executable_entry_and_bad_alignment() {
        let valid = image(X64, SERVER, STAMP_OFFSET);
        let len = valid.len() as u64;
        assert!(Image::parse(&valid, len, SERVER).is_ok());
        for (field, bad) in [
            (OPTIONAL + 24, 1),
            (OPTIONAL + 32, 0),
            (OPTIONAL + 32, 3072),
            (OPTIONAL + 32, 256),
            (OPTIONAL + 36, 0),
            (OPTIONAL + 36, 768),
            (OPTIONAL + 36, 256),
            (OPTIONAL + 56, 8192),
            (OPTIONAL + 56, 12289),
            (OPTIONAL + 56, 16384),
            (OPTIONAL + 60, 0),
            (OPTIONAL + 60, 511),
            (OPTIONAL + 60, 1024),
            (OPTIONAL + 16, 0),
            (OPTIONAL + 16, 512),
            (OPTIONAL + 16, TEXT_RVA + 512),
            (OPTIONAL + 16, 8192),
            (OPTIONAL + 16, u32::MAX),
            (SECTION + 8, 16),
            (SECTION + 12, TEXT_RVA + 1),
            (SECTION + 16, 0),
            (SECTION + 16, 511),
            (SECTION + 20, 513),
            (SECTION + 36, READ_ONLY_DATA),
            (STAMP_SECTION + 12, TEXT_RVA),
            (STAMP_SECTION + 20, 512),
        ] {
            let mut exe = valid.clone();
            put32(&mut exe, field, bad);
            assert!(
                Image::parse(&exe, len, SERVER).is_err(),
                "offset {field}, value {bad}"
            );
        }
        let mut bss_tail = valid;
        put32(&mut bss_tail, SECTION + 8, 1024);
        put32(&mut bss_tail, OPTIONAL + 16, TEXT_RVA + 512);
        assert!(Image::parse(&bss_tail, len, SERVER).is_err());
    }

    #[test]
    fn gui_entry_need_not_be_in_a_section_named_text() {
        let mut gui = image(ARM, GUI, STAMP_OFFSET);
        gui[SECTION..SECTION + 5].copy_from_slice(b".code");
        put32(&mut gui, SECTION + 8, 128);
        assert!(Image::parse(&gui, gui.len() as u64, GUI).is_ok());
        put32(&mut gui, OPTIONAL + 16, TEXT_RVA + 17);
        assert!(Image::parse(&gui, gui.len() as u64, GUI).is_err());
        put32(&mut gui, OPTIONAL + 16, TEXT_RVA + 16);
        put32(&mut gui, SECTION + 8, 19);
        assert!(Image::parse(&gui, gui.len() as u64, GUI).is_err());
    }

    #[test]
    fn stamp_window_crossing_and_duplicate_sections() {
        for start in [
            STAMP_OFFSET,
            PE_HEADERS - FILE_ALIGN,
            PE_HEADERS,
            2 * PE_HEADERS,
        ] {
            let exe = image(ARM, SERVER, start);
            let mut probe = ImageProbe::new(exe.len() as u64);
            for chunk in exe.chunks(137) {
                probe.consume(chunk, SERVER, &spec(ARM)).unwrap();
            }
            probe.finish(SERVER, &spec(ARM)).unwrap();
        }
        let mut exe = image(X64, SERVER, STAMP_OFFSET);
        let third = STAMP_SECTION + SECTION_SIZE;
        exe.copy_within(STAMP_SECTION..third, third);
        exe.resize(4 * FILE_ALIGN, 0);
        put16(&mut exe, PE + 6, 3);
        put32(&mut exe, OPTIONAL + 56, 4 * TEXT_RVA);
        put32(&mut exe, third + 12, 3 * TEXT_RVA);
        put32(&mut exe, third + 20, 3 * FILE_ALIGN as u32);
        assert!(Image::parse(&exe, exe.len() as u64, SERVER).is_err());
        exe[third..third + 8].copy_from_slice(b".rdata\0\0");
        assert!(Image::parse(&exe, exe.len() as u64, SERVER).is_ok());
        put32(&mut exe, 60, u32::MAX);
        assert!(Image::parse(&exe, exe.len() as u64, SERVER).is_err());
    }
}
