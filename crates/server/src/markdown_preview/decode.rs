mod webp;

use super::{ImageData, InvalidImage, Limit, MAX_BYTES, PreviewError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{PngDecoder, PngEncoder};
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageError, Limits};
use std::io::{self, Cursor, Write};

// Bound the decoded raster, including the RGBA canvas of an animation. Leave room
// for transform/codec scratch buffers, the input, the output and its base64 copy.
const RASTER_BYTES: u64 = 128 << 20;
const ANIMATION_WORK: u64 = 512 << 20;
const FRAME_OVERHEAD: u64 = 64 << 10;

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(RASTER_BYTES);
    limits
}

fn raster(width: u32, height: u32) -> Result<u64> {
    if width == 0 || height == 0 {
        return Err(InvalidImage);
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > RASTER_BYTES / 4 {
        return Err(Limit);
    }
    Ok(pixels * 4)
}

fn check(decoder: &mut impl ImageDecoder) -> Result<()> {
    let (w, h) = decoder.dimensions();
    raster(w, h)?;
    if decoder.total_bytes() > RASTER_BYTES {
        return Err(Limit);
    }
    decoder.set_limits(limits()).map_err(image_error)
}

fn image_error(error: ImageError) -> PreviewError {
    match error {
        ImageError::Limits(_) => Limit,
        _ => InvalidImage,
    }
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    full: bool,
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > MAX_BYTES - self.bytes.len() {
            self.full = true;
            return Err(io::Error::other("image output limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn decode_jpeg(bytes: &[u8]) -> Result<DynamicImage> {
    use image::metadata::Orientation;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    // The image wrapper sets strict_mode(false) and may accept a truncated scan.
    if !bytes.ends_with(&[0xff, 0xd9]) {
        return Err(InvalidImage);
    }
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(u16::MAX as usize)
        .set_max_height(u16::MAX as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|_| InvalidImage)?;
    let (w, h) = decoder.dimensions().ok_or(InvalidImage)?;
    let (w, h) = (w as u32, h as u32);
    raster(w, h)?;
    let data = decoder.decode().map_err(|_| InvalidImage)?;
    let mut image = match decoder.output_colorspace() {
        Some(ColorSpace::Luma) => {
            DynamicImage::ImageLuma8(image::GrayImage::from_raw(w, h, data).ok_or(InvalidImage)?)
        }
        Some(ColorSpace::RGB) => {
            DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, data).ok_or(InvalidImage)?)
        }
        _ => return Err(InvalidImage),
    };
    if let Some(orientation) = decoder
        .exif()
        .and_then(|data| Orientation::from_exif_chunk(data))
    {
        image.apply_orientation(orientation);
    }
    Ok(image)
}

fn jpeg(bytes: &[u8], output: &mut Output) -> Result<()> {
    decode_jpeg(bytes)?
        .write_with_encoder(JpegEncoder::new_with_quality(output, 92))
        .map_err(image_error)
}

fn still(mut decoder: impl ImageDecoder, output: &mut Output) -> Result<()> {
    let orientation = decoder.orientation().map_err(image_error)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(image_error)?;
    image.apply_orientation(orientation);
    image
        .write_with_encoder(PngEncoder::new(output))
        .map_err(image_error)
}

/// Preserve palette indices, transparency, disposal and timing, but not arbitrary extensions.
fn gif(bytes: &[u8], output: &mut Output) -> Result<()> {
    let mut options = gif::DecodeOptions::new();
    options.check_frame_consistency(true);
    options.check_lzw_end_code(true);
    let mut decoder = options.read_info(bytes).map_err(|_| InvalidImage)?;
    let (w, h) = (decoder.width(), decoder.height());
    let cost = raster(w.into(), h.into())? + FRAME_OVERHEAD;
    let palette = decoder.global_palette().unwrap_or_default();
    let mut encoder = gif::Encoder::new(output, w, h, palette).map_err(|_| InvalidImage)?;
    encoder
        .set_repeat(decoder.repeat())
        .map_err(|_| InvalidImage)?;
    let mut work = 0;
    while let Some(frame) = decoder.read_next_frame().map_err(|_| InvalidImage)? {
        work += cost;
        if work > ANIMATION_WORK {
            return Err(Limit);
        }
        encoder.write_frame(frame).map_err(|_| InvalidImage)?;
    }
    if work == 0 {
        return Err(InvalidImage);
    }
    encoder.into_inner().map_err(|_| InvalidImage)?;
    Ok(())
}

fn animation_raster(decoder: &impl ImageDecoder) -> Result<u64> {
    let (width, height) = decoder.dimensions();
    raster(width, height)
}

fn animation<'a>(decoder: impl AnimationDecoder<'a>, cost: u64) -> Result<usize> {
    let mut count = 0;
    for frame in decoder.into_frames() {
        frame.map_err(image_error)?;
        count += 1;
        if count as u64 * (cost + FRAME_OVERHEAD) > ANIMATION_WORK {
            return Err(Limit);
        }
    }
    if count == 0 {
        return Err(InvalidImage);
    }
    Ok(count)
}

struct AnimationSpec {
    canvas: (u32, u32),
    plays: u32,
    delays: Vec<(u16, u16)>,
}

// png can ignore a malformed acTL. Don't silently serve only the default image.
fn check_static_png(bytes: &[u8]) -> Result<()> {
    let mut chunks = bytes.get(8..).ok_or(InvalidImage)?;
    while !chunks.is_empty() {
        let (head, rest) = chunks.split_at_checked(8).ok_or(InvalidImage)?;
        if matches!(&head[4..], b"acTL" | b"fcTL" | b"fdAT") {
            return Err(InvalidImage);
        }
        let len = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        let rest = rest.get(len..).ok_or(InvalidImage)?;
        chunks = rest.get(4..).ok_or(InvalidImage)?;
    }
    Ok(())
}

fn apng_spec(bytes: &[u8], limit: usize) -> Result<AnimationSpec> {
    let mut chunks = bytes.get(8..).ok_or(InvalidImage)?;
    let mut canvas = None;
    let mut control = None;
    let mut delays = Vec::new();
    while !chunks.is_empty() {
        let (head, rest) = chunks.split_at_checked(8).ok_or(InvalidImage)?;
        let len = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        let (body, rest) = rest.split_at_checked(len).ok_or(InvalidImage)?;
        let (checksum, rest) = rest.split_at_checked(4).ok_or(InvalidImage)?;
        chunks = rest;
        let tag = &head[4..];
        let mut crc = flate2::Crc::new();
        crc.update(tag);
        crc.update(body);
        if crc.sum().to_be_bytes() != checksum {
            return Err(InvalidImage);
        }
        match tag {
            b"IHDR" if canvas.is_none() && len == 13 => {
                let width = u32::from_be_bytes(body[..4].try_into().unwrap());
                let height = u32::from_be_bytes(body[4..8].try_into().unwrap());
                canvas = Some((width, height));
            }
            b"acTL" if control.is_none() && len == 8 => {
                let count = u32::from_be_bytes(body[..4].try_into().unwrap()) as usize;
                let plays = u32::from_be_bytes(body[4..].try_into().unwrap());
                if count > limit {
                    return Err(Limit);
                }
                control = Some((count, plays));
            }
            b"fcTL" if control.is_some() && len == 26 => {
                if delays.len() >= limit {
                    return Err(Limit);
                }
                let num = u16::from_be_bytes([body[20], body[21]]);
                let den = u16::from_be_bytes([body[22], body[23]]);
                delays.push((num, if den == 0 { 100 } else { den }));
            }
            b"IEND" if chunks.is_empty() && len == 0 => {
                let (count, plays) = control.ok_or(InvalidImage)?;
                if delays.is_empty() || count != delays.len() {
                    return Err(InvalidImage);
                }
                return Ok(AnimationSpec {
                    canvas: canvas.ok_or(InvalidImage)?,
                    plays,
                    delays,
                });
            }
            b"IHDR" | b"acTL" | b"fcTL" | b"IEND" => return Err(InvalidImage),
            _ => {}
        }
    }
    Err(InvalidImage)
}

fn webp_delay(ms: u32) -> Result<(u16, u16)> {
    let (mut a, mut b) = (ms, 1000);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let num = u16::try_from(ms / a).map_err(|_| Limit)?;
    Ok((num, (1000 / a) as u16))
}

// preflight already checked the VP8X, unique ANIM and all nested frame bounds.
fn webp_spec(bytes: &[u8], limit: usize) -> Result<AnimationSpec> {
    fn u24(b: &[u8]) -> u32 {
        u32::from_le_bytes([b[0], b[1], b[2], 0])
    }

    let mut chunks = &bytes[12..];
    let mut canvas = None;
    let mut plays = None;
    let mut delays = Vec::new();
    while !chunks.is_empty() {
        let (head, rest) = chunks.split_at_checked(8).ok_or(InvalidImage)?;
        let len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
        let (body, rest) = rest.split_at_checked(len).ok_or(InvalidImage)?;
        chunks = rest.get(len % 2..).ok_or(InvalidImage)?;
        match &head[..4] {
            b"VP8X" => canvas = Some((1 + u24(&body[4..]), 1 + u24(&body[7..]))),
            b"ANIM" => plays = Some(u32::from(u16::from_le_bytes([body[4], body[5]]))),
            b"ANMF" => {
                if delays.len() >= limit {
                    return Err(Limit);
                }
                delays.push(webp_delay(u24(&body[12..]))?);
            }
            _ => {}
        }
    }
    Ok(AnimationSpec {
        canvas: canvas.ok_or(InvalidImage)?,
        plays: plays.ok_or(InvalidImage)?,
        delays,
    })
}

fn animation_copy<'a>(
    bytes: &[u8],
    decoder: impl AnimationDecoder<'a>,
    webp: bool,
    cost: u64,
    output: &mut Output,
) -> Result<()> {
    use image::metadata::LoopCount;

    let limit = (ANIMATION_WORK / (cost + FRAME_OVERHEAD)) as usize;
    let spec = if webp {
        webp_spec(bytes, limit)?
    } else {
        apng_spec(bytes, limit)?
    };
    let plays = match decoder.loop_count() {
        LoopCount::Infinite => 0,
        LoopCount::Finite(n) => n.get(),
    };
    let (width, height) = spec.canvas;
    if plays != spec.plays || raster(width, height)? != cost {
        return Err(InvalidImage);
    }

    let mut encoder = png::Encoder::new(output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.validate_sequence(true);
    encoder
        .set_animated(spec.delays.len() as u32, plays)
        .map_err(|_| InvalidImage)?;
    encoder
        .set_blend_op(png::BlendOp::Source)
        .map_err(|_| InvalidImage)?;
    encoder
        .set_dispose_op(png::DisposeOp::None)
        .map_err(|_| InvalidImage)?;
    let mut writer = encoder.write_header().map_err(|_| InvalidImage)?;
    let mut frames = decoder.into_frames();
    for (num, den) in spec.delays {
        let frame = frames.next().ok_or(InvalidImage)?.map_err(image_error)?;
        let delay = image::Delay::from_numer_denom_ms(u32::from(num) * 1000, u32::from(den));
        if frame.delay() != delay || frame.buffer().dimensions() != spec.canvas {
            return Err(InvalidImage);
        }
        let mut pixels = frame.into_buffer().into_raw();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            if pixel[3] == 0 {
                pixel[..3].fill(0);
            }
        }
        writer.set_frame_delay(num, den).map_err(|_| InvalidImage)?;
        writer.write_image_data(&pixels).map_err(|_| InvalidImage)?;
    }
    if frames.next().is_some() {
        return Err(InvalidImage);
    }
    writer.finish().map_err(|_| InvalidImage)
}

/// Only retain structural and pixel chunks of a validated animation. WebP uses
/// little-endian RIFF chunks padded to even lengths, PNG big-endian chunks with CRC.
fn clean_animation(bytes: &[u8], webp: bool, frames: usize, output: &mut Output) -> Result<()> {
    let header = if webp { 12 } else { 8 };
    let mut chunks = bytes.get(header..).ok_or(InvalidImage)?;
    output.bytes.extend_from_slice(&bytes[..header]);
    let mut count = 0;
    while !chunks.is_empty() {
        let head = chunks.get(..8).ok_or(InvalidImage)?;
        let (tag, len) = if webp {
            let size = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
            (&head[..4], 8 + size + size % 2)
        } else {
            let size = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
            (&head[4..], 12 + size)
        };
        let chunk = chunks.get(..len).ok_or(InvalidImage)?;
        chunks = &chunks[len..];
        let keep = if webp {
            count += usize::from(tag == b"ANMF");
            matches!(tag, b"VP8X" | b"ANIM" | b"ANMF")
        } else {
            count += usize::from(tag == b"fcTL");
            matches!(
                tag,
                b"IHDR" | b"PLTE" | b"tRNS" | b"IDAT" | b"IEND" | b"acTL" | b"fcTL" | b"fdAT"
            )
        };
        if keep {
            output.bytes.extend_from_slice(chunk);
        }
    }
    if count != frames {
        return Err(InvalidImage);
    }
    if webp {
        let len = output.bytes.len() - 8;
        output.bytes[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        let flags = output.bytes.get_mut(20).ok_or(InvalidImage)?;
        *flags &= 0x12; // alpha + animation, no ICC/EXIF/XMP
    }
    Ok(())
}

enum OutputMode {
    Markdown,
    Gui,
    Observer,
}

fn transcode(bytes: &[u8], output: &mut Output, mode: OutputMode) -> Result<()> {
    let input = Cursor::new(bytes);
    match ref_tools::image_mime(bytes) {
        Some("image/gif") => gif(bytes, output),
        Some("image/jpeg") => jpeg(bytes, output),
        Some("image/png") => {
            if !bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82") {
                return Err(InvalidImage);
            }
            let mut decoder = PngDecoder::with_limits(input, limits()).map_err(image_error)?;
            check(&mut decoder)?;
            if !decoder.is_apng().map_err(image_error)? {
                if matches!(mode, OutputMode::Observer) {
                    check_static_png(bytes)?;
                }
                return still(decoder, output);
            }
            let cost = animation_raster(&decoder)?;
            let decoder = decoder.apng().map_err(image_error)?;
            if matches!(mode, OutputMode::Observer) {
                return animation_copy(bytes, decoder, false, cost, output);
            }
            let frames = animation(decoder, cost)?;
            clean_animation(bytes, false, frames, output)
        }
        Some("image/webp") => {
            webp::preflight(bytes)?;
            let mut decoder = WebPDecoder::new(input).map_err(image_error)?;
            check(&mut decoder)?;
            if !decoder.has_animation() {
                return still(decoder, output);
            }
            let cost = animation_raster(&decoder)?;
            if matches!(mode, OutputMode::Observer) {
                // With no background the decoder skips disposal between frames.
                decoder
                    .set_background_color(image::Rgba([0; 4]))
                    .map_err(image_error)?;
                return animation_copy(bytes, decoder, true, cost, output);
            }
            let frames = animation(decoder, cost)?;
            if matches!(mode, OutputMode::Gui) {
                // Qt packages without qwebp still get the composed first frame.
                let first = WebPDecoder::new(Cursor::new(bytes)).map_err(image_error)?;
                return still(first, output);
            }
            clean_animation(bytes, true, frames, output)
        }
        _ => Err(InvalidImage),
    }
}

pub(super) fn decode_preview(bytes: &[u8], gui: bool) -> Result<ImageData> {
    let mode = if gui {
        OutputMode::Gui
    } else {
        OutputMode::Markdown
    };
    decode(bytes, mode)
}

pub(super) fn decode_observer(bytes: &[u8]) -> Result<ImageData> {
    decode(bytes, OutputMode::Observer)
}

pub(super) fn validate_image(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err(Limit);
    }
    let input = Cursor::new(bytes);
    match ref_tools::image_mime(bytes) {
        Some("image/gif") => {
            let mut options = gif::DecodeOptions::new();
            options.check_frame_consistency(true);
            options.check_lzw_end_code(true);
            let mut decoder = options.read_info(bytes).map_err(|_| InvalidImage)?;
            let (w, h) = (decoder.width(), decoder.height());
            let cost = raster(w.into(), h.into())? + FRAME_OVERHEAD;
            let mut work = 0;
            while decoder
                .read_next_frame()
                .map_err(|_| InvalidImage)?
                .is_some()
            {
                work += cost;
                if work > ANIMATION_WORK {
                    return Err(Limit);
                }
            }
            if work == 0 {
                return Err(InvalidImage);
            }
            Ok(())
        }
        Some("image/jpeg") => {
            let _ = decode_jpeg(bytes)?;
            Ok(())
        }
        Some("image/png") => {
            if !bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82") {
                return Err(InvalidImage);
            }
            let mut decoder = PngDecoder::with_limits(input, limits()).map_err(image_error)?;
            check(&mut decoder)?;
            if !decoder.is_apng().map_err(image_error)? {
                let _ = decoder.orientation().map_err(image_error)?;
                let _ = DynamicImage::from_decoder(decoder).map_err(image_error)?;
                return Ok(());
            }
            let cost = animation_raster(&decoder)?;
            let decoder = decoder.apng().map_err(image_error)?;
            animation(decoder, cost)?;
            Ok(())
        }
        Some("image/webp") => {
            webp::preflight(bytes)?;
            let mut decoder = WebPDecoder::new(input).map_err(image_error)?;
            check(&mut decoder)?;
            if !decoder.has_animation() {
                let _ = decoder.orientation().map_err(image_error)?;
                let _ = DynamicImage::from_decoder(decoder).map_err(image_error)?;
                return Ok(());
            }
            let cost = animation_raster(&decoder)?;
            animation(decoder, cost)?;
            Ok(())
        }
        _ => Err(InvalidImage),
    }
}

fn decode(bytes: &[u8], mode: OutputMode) -> Result<ImageData> {
    if bytes.len() > MAX_BYTES {
        return Err(Limit);
    }
    let mut output = Output::default();
    let result = transcode(bytes, &mut output, mode);
    if output.full {
        return Err(Limit);
    }
    result?;
    let mime = ref_tools::image_mime(&output.bytes).ok_or(InvalidImage)?;
    Ok(ImageData::new(mime, STANDARD.encode(output.bytes)))
}

#[cfg(test)]
#[test]
fn grayscale_apng_is_charged_for_composited_rgba() {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 8, 8);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0; 64]).unwrap();
        writer.write_image_data(&[1; 64]).unwrap();
        writer.finish().unwrap();
    }
    let decoder = PngDecoder::new(Cursor::new(&bytes)).unwrap();
    assert_eq!(decoder.total_bytes(), 64);
    assert_eq!(animation_raster(&decoder), Ok(256));
    let image = decode_preview(&bytes, false).unwrap();
    assert_eq!(image.mime, "image/png");
}
