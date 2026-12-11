//! CommonMark CJK-friendly emphasis preprocessor (`tats-u/markdown-cjk-friendly`, Unicode 18).
//!
//! `pulldown-cmark 0.13.5` implements CommonMark 0.31.2 flanking rules, which reject
//! emphasis delimiters like `想要**“一”**吗` when one side is punctuation and the
//! other side is non-punctuation. Injecting an unused Unicode `Po` punctuation sentinel
//! adjacent to such `*` / `~~` runs lets `pulldown-cmark` compute exact CJK-friendly
//! `(can_open = true, can_close = true)` flanking (including Rule of 3, nested emphasis,
//! links, tables, headings, and lists), after which the renderer strips the sentinel.

use std::borrow::Cow;
use std::cmp::Ordering;

/// Unused BMP Unicode `Po` punctuation candidates (verified in `pulldown-cmark 0.13.5`).
pub(super) const SENTINEL_CANDIDATES: [char; 8] = [
    '\u{2CF9}', '\u{2E30}', '\u{07F9}', '\u{083E}', '\u{10FB}', '\u{1800}', '\u{1B5A}', '\u{A877}',
];

/// Lowest codepoint in `CJK_RANGES`.
const MIN_CJK_CHAR: char = '\u{1100}';
/// Highest codepoint in `UNICODE_PUNCT_RANGES` (`pulldown-cmark 0.13.5`).
const MAX_PUNCT_CODEPOINT: u32 = 0x1FBCA;
/// CommonMark URI autolink scheme length bounds (2..=32 ASCII characters).
const MIN_AUTOLINK_SCHEME_LEN: usize = 2;
const MAX_AUTOLINK_SCHEME_LEN: usize = 32;
/// Maximum leading spaces allowed before container markers / top-level fences.
const MAX_CONTAINER_INDENT: usize = 3;
/// Maximum leading spaces for a closing fence inside a list item.
const LIST_FENCE_MAX_INDENT: usize = 4;
/// Exact 64-entry Unicode 18 CJK ranges (`tats-u/markdown-cjk-friendly` `ranges.md`),
/// sorted ascending and non-overlapping.
const CJK_RANGES: &[(char, char)] = &[
    ('\u{1100}', '\u{11FF}'),
    ('\u{20A9}', '\u{20A9}'),
    ('\u{2329}', '\u{232A}'),
    ('\u{2630}', '\u{2637}'),
    ('\u{268A}', '\u{268F}'),
    ('\u{2E80}', '\u{2E99}'),
    ('\u{2E9B}', '\u{2EF3}'),
    ('\u{2F00}', '\u{2FD5}'),
    ('\u{2FF0}', '\u{303E}'),
    ('\u{3041}', '\u{3096}'),
    ('\u{3099}', '\u{30FF}'),
    ('\u{3105}', '\u{312F}'),
    ('\u{3131}', '\u{318E}'),
    ('\u{3190}', '\u{31E5}'),
    ('\u{31EF}', '\u{321E}'),
    ('\u{3220}', '\u{3247}'),
    ('\u{3250}', '\u{A48C}'),
    ('\u{A490}', '\u{A4C6}'),
    ('\u{A960}', '\u{A97C}'),
    ('\u{AC00}', '\u{D7A3}'),
    ('\u{D7B0}', '\u{D7C6}'),
    ('\u{D7CB}', '\u{D7FB}'),
    ('\u{F900}', '\u{FAFF}'),
    ('\u{FE10}', '\u{FE19}'),
    ('\u{FE30}', '\u{FE52}'),
    ('\u{FE54}', '\u{FE66}'),
    ('\u{FE68}', '\u{FE6B}'),
    ('\u{FF01}', '\u{FFBE}'),
    ('\u{FFC2}', '\u{FFC7}'),
    ('\u{FFCA}', '\u{FFCF}'),
    ('\u{FFD2}', '\u{FFD7}'),
    ('\u{FFDA}', '\u{FFDC}'),
    ('\u{FFE0}', '\u{FFE6}'),
    ('\u{FFE8}', '\u{FFEE}'),
    ('\u{16FE0}', '\u{16FE4}'),
    ('\u{16FF0}', '\u{16FF6}'),
    ('\u{17000}', '\u{18CDA}'),
    ('\u{18CFF}', '\u{18D20}'),
    ('\u{18D80}', '\u{18DF2}'),
    ('\u{18E00}', '\u{19191}'),
    ('\u{191A0}', '\u{191D2}'),
    ('\u{1AFF0}', '\u{1AFF3}'),
    ('\u{1AFF5}', '\u{1AFFB}'),
    ('\u{1AFFD}', '\u{1AFFE}'),
    ('\u{1B000}', '\u{1B128}'),
    ('\u{1B132}', '\u{1B132}'),
    ('\u{1B150}', '\u{1B152}'),
    ('\u{1B155}', '\u{1B155}'),
    ('\u{1B164}', '\u{1B168}'),
    ('\u{1B170}', '\u{1B2FB}'),
    ('\u{1D300}', '\u{1D356}'),
    ('\u{1D360}', '\u{1D376}'),
    ('\u{1F1AE}', '\u{1F1AE}'),
    ('\u{1F200}', '\u{1F200}'),
    ('\u{1F202}', '\u{1F202}'),
    ('\u{1F210}', '\u{1F219}'),
    ('\u{1F21B}', '\u{1F22E}'),
    ('\u{1F230}', '\u{1F231}'),
    ('\u{1F237}', '\u{1F237}'),
    ('\u{1F23B}', '\u{1F23B}'),
    ('\u{1F240}', '\u{1F248}'),
    ('\u{1F260}', '\u{1F265}'),
    ('\u{1F7DA}', '\u{1F7DA}'),
    ('\u{20000}', '\u{3FFFD}'),
];

/// Non-ASCII Unicode `P*` + `S*` punctuation ranges matching `pulldown-cmark 0.13.5` (`puncttable.rs`).
#[rustfmt::skip]
const UNICODE_PUNCT_RANGES: &[(u32, u32)] = &[
    (0x00A1, 0x00A9), (0x00AB, 0x00AC), (0x00AE, 0x00B1), (0x00B4, 0x00B4),
    (0x00B6, 0x00B8), (0x00BB, 0x00BB), (0x00BF, 0x00BF), (0x00D7, 0x00D7),
    (0x00F7, 0x00F7), (0x02C2, 0x02C5), (0x02D2, 0x02DF), (0x02E5, 0x02EB),
    (0x02ED, 0x02ED), (0x02EF, 0x02FF), (0x0375, 0x0375), (0x037E, 0x037E),
    (0x0384, 0x0385), (0x0387, 0x0387), (0x03F6, 0x03F6), (0x0482, 0x0482),
    (0x055A, 0x055F), (0x0589, 0x058A), (0x058D, 0x058F), (0x05BE, 0x05BE),
    (0x05C0, 0x05C0), (0x05C3, 0x05C3), (0x05C6, 0x05C6), (0x05F3, 0x05F4),
    (0x0606, 0x060F), (0x061B, 0x061B), (0x061D, 0x061F), (0x066A, 0x066D),
    (0x06D4, 0x06D4), (0x06DE, 0x06DE), (0x06E9, 0x06E9), (0x06FD, 0x06FE),
    (0x0700, 0x070D), (0x07F6, 0x07F9), (0x07FE, 0x07FF), (0x0830, 0x083E),
    (0x085E, 0x085E), (0x0888, 0x0888), (0x0964, 0x0965), (0x0970, 0x0970),
    (0x09F2, 0x09F3), (0x09FA, 0x09FB), (0x09FD, 0x09FD), (0x0A76, 0x0A76),
    (0x0AF0, 0x0AF1), (0x0B70, 0x0B70), (0x0BF3, 0x0BFA), (0x0C77, 0x0C77),
    (0x0C7F, 0x0C7F), (0x0C84, 0x0C84), (0x0D4F, 0x0D4F), (0x0D79, 0x0D79),
    (0x0DF4, 0x0DF4), (0x0E3F, 0x0E3F), (0x0E4F, 0x0E4F), (0x0E5A, 0x0E5B),
    (0x0F01, 0x0F17), (0x0F1A, 0x0F1F), (0x0F34, 0x0F34), (0x0F36, 0x0F36),
    (0x0F38, 0x0F38), (0x0F3A, 0x0F3D), (0x0F85, 0x0F85), (0x0FBE, 0x0FC5),
    (0x0FC7, 0x0FCC), (0x0FCE, 0x0FDA), (0x104A, 0x104F), (0x109E, 0x109F),
    (0x10FB, 0x10FB), (0x1360, 0x1368), (0x1390, 0x1399), (0x1400, 0x1400),
    (0x166D, 0x166E), (0x169B, 0x169C), (0x16EB, 0x16ED), (0x1735, 0x1736),
    (0x17D4, 0x17D6), (0x17D8, 0x17DB), (0x1800, 0x180A), (0x1940, 0x1940),
    (0x1944, 0x1945), (0x19DE, 0x19FF), (0x1A1E, 0x1A1F), (0x1AA0, 0x1AA6),
    (0x1AA8, 0x1AAD), (0x1B5A, 0x1B6A), (0x1B74, 0x1B7E), (0x1BFC, 0x1BFF),
    (0x1C3B, 0x1C3F), (0x1C7E, 0x1C7F), (0x1CC0, 0x1CC7), (0x1CD3, 0x1CD3),
    (0x1FBD, 0x1FBD), (0x1FBF, 0x1FC1), (0x1FCD, 0x1FCF), (0x1FDD, 0x1FDF),
    (0x1FED, 0x1FEF), (0x1FFD, 0x1FFE), (0x2010, 0x2027), (0x2030, 0x205E),
    (0x207A, 0x207E), (0x208A, 0x208E), (0x20A0, 0x20C0), (0x2100, 0x2101),
    (0x2103, 0x2106), (0x2108, 0x2109), (0x2114, 0x2114), (0x2116, 0x2118),
    (0x211E, 0x2123), (0x2125, 0x2125), (0x2127, 0x2127), (0x2129, 0x2129),
    (0x212E, 0x212E), (0x213A, 0x213B), (0x2140, 0x2144), (0x214A, 0x214D),
    (0x214F, 0x214F), (0x218A, 0x218B), (0x2190, 0x2426), (0x2440, 0x244A),
    (0x249C, 0x24E9), (0x2500, 0x2775), (0x2794, 0x2B73), (0x2B76, 0x2B95),
    (0x2B97, 0x2BFF), (0x2CE5, 0x2CEA), (0x2CF9, 0x2CFC), (0x2CFE, 0x2CFF),
    (0x2D70, 0x2D70), (0x2E00, 0x2E2E), (0x2E30, 0x2E5D), (0x2E80, 0x2E99),
    (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5), (0x2FF0, 0x2FFF), (0x3001, 0x3004),
    (0x3008, 0x3020), (0x3030, 0x3030), (0x3036, 0x3037), (0x303D, 0x303F),
    (0x309B, 0x309C), (0x30A0, 0x30A0), (0x30FB, 0x30FB), (0x3190, 0x3191),
    (0x3196, 0x319F), (0x31C0, 0x31E3), (0x31EF, 0x31EF), (0x3200, 0x321E),
    (0x322A, 0x3247), (0x3250, 0x3250), (0x3260, 0x327F), (0x328A, 0x32B0),
    (0x32C0, 0x33FF), (0x4DC0, 0x4DFF), (0xA490, 0xA4C6), (0xA4FE, 0xA4FF),
    (0xA60D, 0xA60F), (0xA673, 0xA673), (0xA67E, 0xA67E), (0xA6F2, 0xA6F7),
    (0xA700, 0xA716), (0xA720, 0xA721), (0xA789, 0xA78A), (0xA828, 0xA82B),
    (0xA836, 0xA839), (0xA874, 0xA877), (0xA8CE, 0xA8CF), (0xA8F8, 0xA8FA),
    (0xA8FC, 0xA8FC), (0xA92E, 0xA92F), (0xA95F, 0xA95F), (0xA9C1, 0xA9CD),
    (0xA9DE, 0xA9DF), (0xAA5C, 0xAA5F), (0xAA77, 0xAA79), (0xAADE, 0xAADF),
    (0xAAF0, 0xAAF1), (0xAB5B, 0xAB5B), (0xAB6A, 0xAB6B), (0xABEB, 0xABEB),
    (0xFB29, 0xFB29), (0xFBB2, 0xFBC2), (0xFD3E, 0xFD4F), (0xFDCF, 0xFDCF),
    (0xFDFC, 0xFDFF), (0xFE10, 0xFE19), (0xFE30, 0xFE52), (0xFE54, 0xFE66),
    (0xFE68, 0xFE6B), (0xFF01, 0xFF0F), (0xFF1A, 0xFF20), (0xFF3B, 0xFF40),
    (0xFF5B, 0xFF65), (0xFFE0, 0xFFE6), (0xFFE8, 0xFFEE), (0xFFFC, 0xFFFD),
    (0x10100, 0x10102), (0x10137, 0x1013F), (0x10179, 0x10189), (0x1018C, 0x1018E),
    (0x10190, 0x1019C), (0x101A0, 0x101A0), (0x101D0, 0x101FC), (0x1039F, 0x1039F),
    (0x103D0, 0x103D0), (0x1056F, 0x1056F), (0x10857, 0x10857), (0x10877, 0x10878),
    (0x1091F, 0x1091F), (0x1093F, 0x1093F), (0x10A50, 0x10A58), (0x10A7F, 0x10A7F),
    (0x10AC8, 0x10AC8), (0x10AF0, 0x10AF6), (0x10B39, 0x10B3F), (0x10B99, 0x10B9C),
    (0x10EAD, 0x10EAD), (0x10F55, 0x10F59), (0x10F86, 0x10F89), (0x11047, 0x1104D),
    (0x110BB, 0x110BC), (0x110BE, 0x110C1), (0x11140, 0x11143), (0x11174, 0x11175),
    (0x111C5, 0x111C8), (0x111CD, 0x111CD), (0x111DB, 0x111DB), (0x111DD, 0x111DF),
    (0x11238, 0x1123D), (0x112A9, 0x112A9), (0x1144B, 0x1144F), (0x1145A, 0x1145B),
    (0x1145D, 0x1145D), (0x114C6, 0x114C6), (0x115C1, 0x115D7), (0x11641, 0x11643),
    (0x11660, 0x1166C), (0x116B9, 0x116B9), (0x1173C, 0x1173F), (0x1183B, 0x1183B),
    (0x11944, 0x11946), (0x119E2, 0x119E2), (0x11A3F, 0x11A46), (0x11A9A, 0x11A9C),
    (0x11A9E, 0x11AA2), (0x11B00, 0x11B09), (0x11C41, 0x11C45), (0x11C70, 0x11C71),
    (0x11EF7, 0x11EF8), (0x11F43, 0x11F4F), (0x11FD5, 0x11FF1), (0x11FFF, 0x11FFF),
    (0x12470, 0x12474), (0x12FF1, 0x12FF2), (0x16A6E, 0x16A6F), (0x16AF5, 0x16AF5),
    (0x16B37, 0x16B3F), (0x16B44, 0x16B45), (0x16E97, 0x16E9A), (0x16FE2, 0x16FE2),
    (0x1BC9C, 0x1BC9C), (0x1BC9F, 0x1BC9F), (0x1CF50, 0x1CFC3), (0x1D000, 0x1D0F5),
    (0x1D100, 0x1D126), (0x1D129, 0x1D164), (0x1D16A, 0x1D16C), (0x1D183, 0x1D184),
    (0x1D18C, 0x1D1A9), (0x1D1AE, 0x1D1EA), (0x1D200, 0x1D241), (0x1D245, 0x1D245),
    (0x1D300, 0x1D356), (0x1D6C1, 0x1D6C1), (0x1D6DB, 0x1D6DB), (0x1D6FB, 0x1D6FB),
    (0x1D715, 0x1D715), (0x1D735, 0x1D735), (0x1D74F, 0x1D74F), (0x1D76F, 0x1D76F),
    (0x1D789, 0x1D789), (0x1D7A9, 0x1D7A9), (0x1D7C3, 0x1D7C3), (0x1D800, 0x1D9FF),
    (0x1DA37, 0x1DA3A), (0x1DA6D, 0x1DA74), (0x1DA76, 0x1DA83), (0x1DA85, 0x1DA8B),
    (0x1E14F, 0x1E14F), (0x1E2FF, 0x1E2FF), (0x1E95E, 0x1E95F), (0x1ECAC, 0x1ECAC),
    (0x1ECB0, 0x1ECB0), (0x1ED2E, 0x1ED2E), (0x1EEF0, 0x1EEF1), (0x1F000, 0x1F02B),
    (0x1F030, 0x1F093), (0x1F0A0, 0x1F0AE), (0x1F0B1, 0x1F0BF), (0x1F0C1, 0x1F0CF),
    (0x1F0D1, 0x1F0F5), (0x1F10D, 0x1F1AD), (0x1F1E6, 0x1F202), (0x1F210, 0x1F23B),
    (0x1F240, 0x1F248), (0x1F250, 0x1F251), (0x1F260, 0x1F265), (0x1F300, 0x1F6D7),
    (0x1F6DC, 0x1F6EC), (0x1F6F0, 0x1F6FC), (0x1F700, 0x1F776), (0x1F77B, 0x1F7D9),
    (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F800, 0x1F80B), (0x1F810, 0x1F847),
    (0x1F850, 0x1F859), (0x1F860, 0x1F887), (0x1F890, 0x1F8AD), (0x1F8B0, 0x1F8B1),
    (0x1F900, 0x1FA53), (0x1FA60, 0x1FA6D), (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA88),
    (0x1FA90, 0x1FABD), (0x1FABF, 0x1FAC5), (0x1FACE, 0x1FADB), (0x1FAE0, 0x1FAE8),
    (0x1FAF0, 0x1FAF8), (0x1FB00, 0x1FB92), (0x1FB94, 0x1FBCA),
];

/// Injects a punctuation sentinel adjacent to CJK-flanking `*` and `~~` runs so
/// `pulldown-cmark` produces exact CommonMark CJK-friendly emphasis flanking.
pub(super) fn preprocess(src: &str) -> (Cow<'_, str>, Option<char>) {
    if src.is_ascii() || (!src.contains('*') && !src.contains('~')) {
        return (Cow::Borrowed(src), None);
    }
    let Some(sentinel) = SENTINEL_CANDIDATES
        .iter()
        .copied()
        .find(|&c| !src.contains(c))
    else {
        return (Cow::Borrowed(src), None);
    };

    let mut out = String::with_capacity(src.len() + 16);
    // (fence_char, fence_len, quote_depth, max_indent)
    let mut fence: Option<(u8, usize, usize, usize)> = None;
    let mut normal_start: Option<usize> = None;
    let mut prev_allows_indented_code = true;
    let mut inserted = false;
    let mut i = 0usize;

    while i < src.len() {
        let line_end = src[i..].find('\n').map_or(src.len(), |p| i + p);
        let has_nl = line_end < src.len();
        let next_i = if has_nl { line_end + 1 } else { line_end };
        let line = &src[i..line_end];

        if let Some((fc, flen, f_qdepth, f_max_indent)) = fence {
            if let Some((_, rest_in_quote)) = strip_n_quotes(line, f_qdepth) {
                if is_closing_fence_with_indent(rest_in_quote, fc, flen, f_max_indent) {
                    fence = None;
                    prev_allows_indented_code = true;
                }
                push_line(&mut out, line, has_nl);
                i = next_i;
                continue;
            }
            fence = None;
            prev_allows_indented_code = true;
        }

        let (_, rest, quote_depth, had_list_marker) = strip_container_prefixes(line);

        if rest.trim().is_empty() {
            inserted |= flush_normal(src, i, &mut normal_start, sentinel, &mut out);
            push_line(&mut out, line, has_nl);
            prev_allows_indented_code = true;
            i = next_i;
            continue;
        }

        if is_indented_code_line(rest, had_list_marker, prev_allows_indented_code) {
            inserted |= flush_normal(src, i, &mut normal_start, sentinel, &mut out);
            push_line(&mut out, line, has_nl);
            prev_allows_indented_code = true;
            i = next_i;
            continue;
        }

        if let Some((fc, flen)) = parse_opening_fence(rest) {
            inserted |= flush_normal(src, i, &mut normal_start, sentinel, &mut out);
            let max_indent = if had_list_marker {
                LIST_FENCE_MAX_INDENT
            } else {
                MAX_CONTAINER_INDENT
            };
            fence = Some((fc, flen, quote_depth, max_indent));
            push_line(&mut out, line, has_nl);
            prev_allows_indented_code = true;
            i = next_i;
            continue;
        }

        if is_link_ref_def_start(rest) {
            inserted |= flush_normal(src, i, &mut normal_start, sentinel, &mut out);
            push_line(&mut out, line, has_nl);
            prev_allows_indented_code = false;
            i = next_i;
            continue;
        }

        if normal_start.is_none() {
            normal_start = Some(i);
        }
        prev_allows_indented_code = is_atx_heading_or_thematic_break(rest);
        i = next_i;
    }

    inserted |= flush_normal(src, src.len(), &mut normal_start, sentinel, &mut out);

    if inserted {
        (Cow::Owned(out), Some(sentinel))
    } else {
        (Cow::Borrowed(src), None)
    }
}

fn push_line(out: &mut String, line: &str, has_nl: bool) {
    out.push_str(line);
    if has_nl {
        out.push('\n');
    }
}

fn flush_normal(
    src: &str,
    end: usize,
    normal_start: &mut Option<usize>,
    sentinel: char,
    out: &mut String,
) -> bool {
    let Some(start) = normal_start.take() else {
        return false;
    };
    preprocess_inline_run(&src[start..end], sentinel, out)
}

fn preprocess_inline_run(run: &str, sentinel: char, out: &mut String) -> bool {
    if !run.contains('*') && !run.contains('~') {
        out.push_str(run);
        return false;
    }
    let bytes = run.as_bytes();
    let mut i = 0usize;
    let mut at_line_start = true;
    let mut prev = ' ';
    let mut two_prev: Option<char> = None;
    let mut inserted = false;

    while i < bytes.len() {
        if at_line_start {
            at_line_start = false;
            let line_end = run[i..].find('\n').map_or(run.len(), |p| i + p);
            let (prefix, _, _, _) = strip_container_prefixes(&run[i..line_end]);
            if !prefix.is_empty() {
                out.push_str(prefix);
                i += prefix.len();
                prev = ' ';
                two_prev = None;
                continue;
            }
        }

        match bytes[i] {
            b'\n' => {
                out.push('\n');
                i += 1;
                at_line_start = true;
                prev = ' ';
                two_prev = None;
            }
            b'\\' if bytes.get(i + 1).is_some_and(u8::is_ascii_punctuation) => {
                let esc = bytes[i + 1] as char;
                out.push('\\');
                out.push(esc);
                i += 2;
                prev = esc;
                two_prev = None;
            }
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                let end = find_closing_backticks(bytes, i + ticks, ticks)
                    .map_or(i + ticks, |c| c + ticks);
                out.push_str(&run[i..end]);
                i = end;
                prev = '`';
                two_prev = None;
            }
            b'$' => {
                let end = match_math_span(run, i).unwrap_or(i + 1);
                out.push_str(&run[i..end]);
                i = end;
                prev = '$';
                two_prev = None;
            }
            b'<' => {
                if let Some(end) = match_angle_autolink_or_html(run, i) {
                    out.push_str(&run[i..end]);
                    i = end;
                    prev = '>';
                } else {
                    out.push('<');
                    i += 1;
                    prev = '<';
                }
                two_prev = None;
            }
            b']' if bytes.get(i + 1) == Some(&b'(') => {
                if let Some(end) = match_inline_link_dest(run, i) {
                    out.push_str(&run[i..end]);
                    i = end;
                    prev = ')';
                } else {
                    out.push(']');
                    i += 1;
                    prev = ']';
                }
                two_prev = None;
            }
            delim @ (b'*' | b'~') => {
                let run_len = bytes[i..].iter().take_while(|&&b| b == delim).count();
                let delim_run = &run[i..i + run_len];
                if delim == b'~' && run_len != 2 {
                    out.push_str(delim_run);
                } else {
                    let mut after = run[i + run_len..].chars();
                    let next = after.next().unwrap_or(' ');
                    let after_next = after.next();
                    if emit_delim_with_sentinel(
                        delim_run, prev, two_prev, next, after_next, sentinel, out,
                    ) {
                        inserted = true;
                    }
                }
                i += run_len;
                prev = delim as char;
                two_prev = None;
            }
            _ => {
                let ch = run[i..].chars().next().expect("valid utf8 boundary");
                out.push(ch);
                i += ch.len_utf8();
                two_prev = if is_non_emoji_general_use_vs(ch) {
                    Some(prev)
                } else {
                    None
                };
                prev = ch;
            }
        }
    }

    inserted
}

fn emit_delim_with_sentinel(
    delim_run: &str,
    prev: char,
    two_prev: Option<char>,
    next: char,
    after_next: Option<char>,
    sentinel: char,
    out: &mut String,
) -> bool {
    let prev_is_ws = prev.is_whitespace()
        || (is_non_emoji_general_use_vs(prev) && two_prev.is_some_and(char::is_whitespace));
    if prev_is_ws || next.is_whitespace() {
        out.push_str(delim_run);
        return false;
    }

    let prev_is_punct = is_unicode_punctuation(prev);
    let next_is_punct = is_unicode_punctuation(next);
    let next_cjk =
        is_cjk(next) || after_next.is_some_and(|vs| is_cjk_ambiguous_punctuation(next, vs));
    let either_cjk = next_cjk || is_prev_cjk(prev, two_prev);

    if !prev_is_punct && next_is_punct && either_cjk {
        out.push(sentinel);
        out.push_str(delim_run);
        true
    } else if prev_is_punct && !next_is_punct && either_cjk {
        out.push_str(delim_run);
        out.push(sentinel);
        true
    } else {
        out.push_str(delim_run);
        false
    }
}

fn is_cjk(c: char) -> bool {
    if c < MIN_CJK_CHAR {
        return false;
    }
    CJK_RANGES
        .binary_search_by(|&(lo, hi)| {
            if c < lo {
                Ordering::Greater
            } else if c > hi {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

fn is_unicode_punctuation(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_punctuation();
    }
    let cp = c as u32;
    if cp > MAX_PUNCT_CODEPOINT {
        return false;
    }
    UNICODE_PUNCT_RANGES
        .binary_search_by(|&(lo, hi)| {
            if cp < lo {
                Ordering::Greater
            } else if cp > hi {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

fn is_ideographic_vs(c: char) -> bool {
    ('\u{E0100}'..='\u{E01EF}').contains(&c)
}

fn is_non_emoji_general_use_vs(c: char) -> bool {
    ('\u{FE00}'..='\u{FE0E}').contains(&c)
}

fn is_cjk_ambiguous_punctuation(base: char, vs: char) -> bool {
    vs == '\u{FE01}' && matches!(base, '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}')
}

fn is_prev_cjk(last: char, two_prev: Option<char>) -> bool {
    if let Some(tp) = two_prev {
        is_cjk(tp) || is_cjk_ambiguous_punctuation(tp, last)
    } else {
        is_cjk(last) || is_ideographic_vs(last)
    }
}

fn match_math_span(run: &str, start: usize) -> Option<usize> {
    let bytes = run.as_bytes();
    if bytes.get(start + 1) == Some(&b'$') {
        let mut j = start + 2;
        while j + 1 < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b'\n' && is_next_line_blank(bytes, j + 1) {
                return None;
            }
            if bytes[j] == b'$' && bytes[j + 1] == b'$' {
                return Some(j + 2);
            }
            j += 1;
        }
        return None;
    }

    let next = *bytes.get(start + 1)?;
    if next.is_ascii_whitespace() {
        return None;
    }
    let mut j = start + 1;
    let mut brace_depth = 0i32;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' if j + 1 < bytes.len() => j += 2,
            b'{' => {
                brace_depth += 1;
                j += 1;
            }
            b'}' => {
                brace_depth -= 1;
                if brace_depth < 0 {
                    return None;
                }
                j += 1;
            }
            b'\n' => {
                if is_next_line_blank(bytes, j + 1) {
                    return None;
                }
                j += 1;
            }
            b'$' => {
                if bytes.get(j + 1) == Some(&b'$') || bytes[j - 1].is_ascii_whitespace() {
                    return None;
                }
                return (brace_depth == 0).then_some(j + 1);
            }
            _ => j += 1,
        }
    }
    None
}

fn match_angle_autolink_or_html(run: &str, start: usize) -> Option<usize> {
    let tail = &run[start..];
    if let Some(rest) = tail.strip_prefix("<!--") {
        if rest.starts_with('>') {
            return Some(start + 5);
        }
        if rest.starts_with("->") {
            return Some(start + 6);
        }
        return rest.find("-->").map(|p| start + 4 + p + 3);
    }
    if let Some(rest) = tail.strip_prefix("<?") {
        return rest.find("?>").map(|p| start + 2 + p + 2);
    }
    if let Some(rest) = tail.strip_prefix("<![CDATA[") {
        return rest.find("]]>").map(|p| start + 9 + p + 3);
    }

    let bytes = run.as_bytes();
    let after = *bytes.get(start + 1)?;
    if let Some(end) = match_autolink(run, start) {
        return Some(end);
    }

    if after == b'/' {
        let mut j = start + 2;
        if !bytes.get(j).is_some_and(u8::is_ascii_alphabetic) {
            return None;
        }
        j += 1;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        return (bytes.get(j) == Some(&b'>')).then_some(j + 1);
    }

    let is_decl = after == b'!' && bytes.get(start + 2).is_some_and(u8::is_ascii_alphabetic);
    if !is_decl && !after.is_ascii_alphabetic() {
        return None;
    }

    let mut j = start + 2;
    let mut quote: Option<u8> = None;
    while j < bytes.len() {
        let b = bytes[j];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(j + 1),
                b'<' | b'*' | b'~' => return None,
                b if !b.is_ascii() => return None,
                b'\n' if is_next_line_blank(bytes, j + 1) => return None,
                _ => {}
            }
        }
        j += 1;
    }
    None
}

fn match_autolink(run: &str, start: usize) -> Option<usize> {
    let bytes = run.as_bytes();
    let mut j = start + 1;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'>' {
            let inner = &run[start + 1..j];
            if is_uri_autolink(inner) || is_email_autolink(inner) {
                return Some(j + 1);
            }
            return None;
        }
        if b == b'<' || b.is_ascii_whitespace() {
            return None;
        }
        j += 1;
    }
    None
}

fn is_uri_autolink(inner: &str) -> bool {
    let Some(colon) = inner.find(':') else {
        return false;
    };
    let scheme = &inner[..colon];
    let mut chars = scheme.bytes();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && (MIN_AUTOLINK_SCHEME_LEN..=MAX_AUTOLINK_SCHEME_LEN).contains(&scheme.len())
        && chars.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_email_autolink(inner: &str) -> bool {
    let Some((local, domain)) = inner.split_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.is_empty() && !domain.contains('@') && domain.contains('.')
}

fn match_inline_link_dest(run: &str, start: usize) -> Option<usize> {
    let bytes = run.as_bytes();
    let mut j = start + 2;
    let mut depth = 1usize;
    let mut in_angle = false;
    let mut quote: Option<u8> = None;

    while j < bytes.len() {
        let b = bytes[j];
        if b == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if b == b'\n' {
            if is_next_line_blank(bytes, j + 1) {
                return None;
            }
            j += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            j += 1;
            continue;
        }
        if in_angle {
            if b == b'>' {
                in_angle = false;
            } else if b == b'<' {
                return None;
            }
            j += 1;
            continue;
        }
        match b {
            b'<' => in_angle = true,
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(j + 1);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn is_next_line_blank(bytes: &[u8], next_start: usize) -> bool {
    let rest = &bytes[next_start..];
    let line_end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
    rest[..line_end].iter().all(|&b| b == b' ' || b == b'\t')
}

pub(super) fn find_closing_backticks(bytes: &[u8], start: usize, ticks: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            if is_next_line_blank(bytes, j + 1) {
                return None;
            }
            j += 1;
            continue;
        }
        if bytes[j] == b'`' {
            let n = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            if n == ticks {
                return Some(j);
            }
            j += n;
            continue;
        }
        j += 1;
    }
    None
}

fn is_link_ref_def_start(rest: &str) -> bool {
    let trimmed = strip_up_to_3_spaces(rest);
    let Some(after_open) = trimmed.strip_prefix('[') else {
        return false;
    };
    let bytes = after_open.as_bytes();
    let mut j = 0usize;
    let mut close = None;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'[' => return false,
            b']' => {
                close = Some(j);
                break;
            }
            _ => j += 1,
        }
    }
    let Some(close_idx) = close else {
        return false;
    };
    if after_open[..close_idx].trim().is_empty() {
        return false;
    }
    let Some(after_colon) = after_open[close_idx + 1..].strip_prefix(':') else {
        return false;
    };
    let dest = after_colon.trim_start_matches([' ', '\t']);
    if dest.is_empty() {
        return true;
    }
    let after_dest = if let Some(inner) = dest.strip_prefix('<') {
        let Some(gt) = find_unescaped_gt(inner) else {
            return false;
        };
        &inner[gt + 1..]
    } else {
        let end = dest.find([' ', '\t']).unwrap_or(dest.len());
        &dest[end..]
    };
    let title = after_dest.trim_start_matches([' ', '\t']);
    if title.is_empty() {
        return true;
    }
    if after_dest.len() == title.len() {
        return false;
    }
    let close_quote = match title.as_bytes()[0] {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return false,
    };
    let Some(end_title) = find_unescaped_byte(&title.as_bytes()[1..], close_quote) else {
        return false;
    };
    title[1 + end_title + 1..]
        .trim_matches([' ', '\t'])
        .is_empty()
}

fn find_unescaped_gt(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut j = 0usize;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'<' => return None,
            b'>' => return Some(j),
            _ => j += 1,
        }
    }
    None
}

fn find_unescaped_byte(bytes: &[u8], target: u8) -> Option<usize> {
    let mut j = 0usize;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        if bytes[j] == target {
            return Some(j);
        }
        j += 1;
    }
    None
}

pub(super) fn strip_container_prefixes(line: &str) -> (&str, &str, usize, bool) {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut quote_depth = 0usize;
    let mut had_list_marker = false;
    loop {
        if bytes.get(pos) == Some(&b'\t') {
            break;
        }
        let indent = bytes[pos..].iter().take_while(|&&b| b == b' ').count();
        if indent > MAX_CONTAINER_INDENT {
            break;
        }
        let after = pos + indent;
        if bytes.get(after) == Some(&b'>') {
            quote_depth += 1;
            pos = after + 1;
            if bytes.get(pos) == Some(&b' ') {
                pos += 1;
            }
            continue;
        }
        if matches!(bytes.get(after), Some(b'-' | b'+' | b'*'))
            && matches!(bytes.get(after + 1), Some(b' ' | b'\t'))
        {
            pos = after + 2;
            had_list_marker = true;
            continue;
        }
        let digits = bytes[after..]
            .iter()
            .take(10)
            .take_while(|b| b.is_ascii_digit())
            .count();
        if (1..=9).contains(&digits)
            && matches!(bytes.get(after + digits), Some(b'.' | b')'))
            && matches!(bytes.get(after + digits + 1), Some(b' ' | b'\t'))
        {
            pos = after + digits + 2;
            had_list_marker = true;
            continue;
        }
        break;
    }
    (&line[..pos], &line[pos..], quote_depth, had_list_marker)
}

pub(super) fn strip_n_quotes(line: &str, n: usize) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    for _ in 0..n {
        let indent = bytes[pos..].iter().take_while(|&&b| b == b' ').count();
        if indent > MAX_CONTAINER_INDENT || bytes.get(pos + indent) != Some(&b'>') {
            return None;
        }
        pos += indent + 1;
        if bytes.get(pos) == Some(&b' ') {
            pos += 1;
        }
    }
    Some((&line[..pos], &line[pos..]))
}

fn strip_up_to_n_spaces(line: &str, max_spaces: usize) -> &str {
    let spaces = line
        .bytes()
        .take(max_spaces)
        .take_while(|&b| b == b' ')
        .count();
    &line[spaces..]
}

fn strip_up_to_3_spaces(line: &str) -> &str {
    strip_up_to_n_spaces(line, MAX_CONTAINER_INDENT)
}

pub(super) fn is_indented_code_line(rest: &str, had_list_marker: bool, prev_allows: bool) -> bool {
    let leading_sp = rest.bytes().take_while(|&b| b == b' ').count();
    let starts_indented = leading_sp >= 4 || rest.starts_with('\t');
    starts_indented && (prev_allows || had_list_marker)
}

pub(super) fn is_atx_heading_or_thematic_break(rest: &str) -> bool {
    let trimmed = strip_up_to_3_spaces(rest);
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && matches!(trimmed.as_bytes().get(hashes), None | Some(b' ' | b'\t'))
    {
        return true;
    }
    let mut marker: Option<u8> = None;
    let mut count = 0usize;
    for &b in trimmed.as_bytes() {
        if b == b' ' || b == b'\t' {
            continue;
        }
        if matches!(b, b'-' | b'*' | b'_') {
            match marker {
                None => {
                    marker = Some(b);
                    count = 1;
                }
                Some(m) if m == b => count += 1,
                _ => return false,
            }
        } else {
            return false;
        }
    }
    count >= 3
}

pub(super) fn parse_opening_fence(line: &str) -> Option<(u8, usize)> {
    let rest = strip_up_to_3_spaces(line);
    let fc = rest.bytes().next()?;
    if fc != b'`' && fc != b'~' {
        return None;
    }
    let flen = rest.bytes().take_while(|&b| b == fc).count();
    if flen < 3 {
        return None;
    }
    if fc == b'`' && rest[flen..].contains('`') {
        return None;
    }
    Some((fc, flen))
}

pub(super) fn is_closing_fence_with_indent(
    line: &str,
    fc: u8,
    flen: usize,
    max_indent: usize,
) -> bool {
    let rest = strip_up_to_n_spaces(line, max_indent);
    let n = rest.bytes().take_while(|&b| b == fc).count();
    n >= flen && rest[n..].trim_matches(' ').is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_path_returns_borrowed_without_sentinel() {
        for input in [
            "",
            "plain ascii **bold** ~~strike~~",
            "纯中文没有星号也没有波浪号",
        ] {
            let (out, sentinel) = preprocess(input);
            assert!(matches!(out, Cow::Borrowed(_)));
            assert_eq!(out.as_ref(), input);
            assert_eq!(sentinel, None);
        }
    }

    #[test]
    fn sentinel_candidates_are_punctuation_and_non_cjk() {
        for c in SENTINEL_CANDIDATES {
            assert!(is_unicode_punctuation(c));
            assert!(!is_cjk(c));
        }
    }

    #[test]
    fn cjk_ranges_sorted_non_overlapping_and_cover_expected_chars() {
        for w in CJK_RANGES.windows(2) {
            assert!(w[0].0 <= w[0].1);
            assert!(w[0].1 < w[1].0);
        }
        assert_eq!(CJK_RANGES.len(), 64);

        for c in [
            '中', '文', 'あ', 'ア', '한', '「', '」', '，', '。', '〰', '㊗', '㊙', '🈂', '🈷',
        ] {
            assert!(is_cjk(c), "expected CJK for {c:?}");
        }
        for c in ['a', 'Z', '0', ' ', '"', '🚀', '“', '”'] {
            assert!(!is_cjk(c), "expected non-CJK for {c:?}");
        }
    }

    #[test]
    fn unicode_punctuation_matches_commonmark_expectations() {
        for c in [
            '!', '"', '(', ')', '*', '~', '|', '“', '”', '「', '」', '，', '。',
        ] {
            assert!(is_unicode_punctuation(c), "expected punct for {c:?}");
        }
        for c in [
            'a',
            '0',
            ' ',
            '\n',
            '中',
            'あ',
            '한',
            '\u{FE01}',
            '\u{E0101}',
        ] {
            assert!(!is_unicode_punctuation(c), "expected non-punct for {c:?}");
        }
    }

    #[test]
    fn vs_and_ambiguous_punctuation_helpers() {
        assert!(is_ideographic_vs('\u{E0100}'));
        assert!(is_ideographic_vs('\u{E0101}'));
        assert!(!is_ideographic_vs('\u{FE01}'));

        assert!(is_non_emoji_general_use_vs('\u{FE00}'));
        assert!(is_non_emoji_general_use_vs('\u{FE01}'));
        assert!(is_non_emoji_general_use_vs('\u{FE0E}'));
        assert!(!is_non_emoji_general_use_vs('\u{FE0F}'));

        assert!(is_cjk_ambiguous_punctuation('”', '\u{FE01}'));
        assert!(is_cjk_ambiguous_punctuation('“', '\u{FE01}'));
        assert!(is_cjk_ambiguous_punctuation('‘', '\u{FE01}'));
        assert!(is_cjk_ambiguous_punctuation('’', '\u{FE01}'));
        assert!(!is_cjk_ambiguous_punctuation('”', '\u{FE00}'));
        assert!(!is_cjk_ambiguous_punctuation('"', '\u{FE01}'));

        assert!(is_prev_cjk('\u{E0101}', None));
        assert!(is_prev_cjk('\u{FE01}', Some('”')));
        assert!(is_prev_cjk('\u{FE00}', Some('葛')));
        assert!(!is_prev_cjk('\u{FE01}', Some('a')));
        assert!(!is_prev_cjk('\u{FE01}', None));
    }

    #[test]
    fn sentinel_collision_picks_next_free_candidate() {
        let src = format!("{}想要**“一”**吗", SENTINEL_CANDIDATES[0]);
        let (out, sentinel) = preprocess(&src);
        assert_eq!(sentinel, Some(SENTINEL_CANDIDATES[1]));
        assert!(out.contains(SENTINEL_CANDIDATES[1]));

        let all_used: String = SENTINEL_CANDIDATES
            .iter()
            .copied()
            .chain("想要**“一”**吗".chars())
            .collect();
        let (out, sentinel) = preprocess(&all_used);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(sentinel, None);
    }

    #[test]
    fn single_and_triple_tildes_not_modified() {
        for s in ["大约10~20个", "（约~5分钟）", "~~~text~~~"] {
            let (out, sentinel) = preprocess(s);
            assert!(matches!(out, Cow::Borrowed(_)));
            assert_eq!(sentinel, None);
        }
    }

    #[test]
    fn link_ref_def_and_urls_not_modified() {
        let link_def = "[ref]: https://example.com/a**“b”**c\n";
        let (out, sentinel) = preprocess(link_def);
        assert_eq!(out.as_ref(), link_def);
        assert_eq!(sentinel, None);

        let angle_autolink = "<https://example.com/a**“b”**c>";
        let (out, sentinel) = preprocess(angle_autolink);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(out.as_ref(), angle_autolink);
        assert_eq!(sentinel, None);

        let inline_dest = "[label](https://example.com/a**“b”**c)";
        let (out, sentinel) = preprocess(inline_dest);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(out.as_ref(), inline_dest);
        assert_eq!(sentinel, None);

        let inline_link = "[想要**“链接”**吗](https://example.com/a**“b”**c)";
        let (out, sentinel) = preprocess(inline_link);
        let s = sentinel.unwrap();
        assert_eq!(
            out.as_ref(),
            format!("[想要{s}**“链接”**{s}吗](https://example.com/a**“b”**c)")
        );

        let bare_url = "**“https://a.com”**后";
        let (out, sentinel) = preprocess(bare_url);
        let s = sentinel.unwrap();
        assert_eq!(out.as_ref(), format!("**“https://a.com”**{s}后"));
    }
}
