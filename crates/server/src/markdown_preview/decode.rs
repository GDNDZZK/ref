use super::{ImageData, InvalidImage, Limit, MAX_BYTES, PreviewError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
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

fn still(mut decoder: impl ImageDecoder, jpeg: bool, output: &mut Output) -> Result<()> {
    let orientation = decoder.orientation().map_err(image_error)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(image_error)?;
    image.apply_orientation(orientation);
    if jpeg {
        image.write_with_encoder(JpegEncoder::new_with_quality(output, 92))
    } else {
        image.write_with_encoder(PngEncoder::new(output))
    }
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

fn transcode(bytes: &[u8], output: &mut Output, gui: bool) -> Result<()> {
    let input = Cursor::new(bytes);
    match ref_tools::image_mime(bytes) {
        Some("image/gif") => gif(bytes, output),
        Some("image/jpeg") => {
            if !bytes.windows(2).any(|b| b == [0xff, 0xd9]) {
                return Err(InvalidImage);
            }
            let mut decoder = JpegDecoder::new(input).map_err(image_error)?;
            check(&mut decoder)?;
            still(decoder, true, output)
        }
        Some("image/png") => {
            if !bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82") {
                return Err(InvalidImage);
            }
            let mut decoder = PngDecoder::with_limits(input, limits()).map_err(image_error)?;
            check(&mut decoder)?;
            if !decoder.is_apng().map_err(image_error)? {
                return still(decoder, false, output);
            }
            let cost = decoder.total_bytes();
            let frames = animation(decoder.apng().map_err(image_error)?, cost)?;
            clean_animation(bytes, false, frames, output)
        }
        Some("image/webp") => {
            let len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
            if len + 8 != bytes.len() {
                return Err(InvalidImage);
            }
            let mut decoder = WebPDecoder::new(input).map_err(image_error)?;
            check(&mut decoder)?;
            if !decoder.has_animation() {
                return still(decoder, false, output);
            }
            let (width, height) = decoder.dimensions();
            let frames = animation(decoder, raster(width, height)?)?;
            if gui {
                // Qt packages without qwebp still get the composed first frame.
                let first = WebPDecoder::new(Cursor::new(bytes)).map_err(image_error)?;
                return still(first, false, output);
            }
            clean_animation(bytes, true, frames, output)
        }
        _ => Err(InvalidImage),
    }
}

pub(super) fn decode_preview(bytes: &[u8], gui: bool) -> Result<ImageData> {
    if bytes.len() > MAX_BYTES {
        return Err(Limit);
    }
    let mut output = Output::default();
    let result = transcode(bytes, &mut output, gui);
    if output.full {
        return Err(Limit);
    }
    result?;
    let mime = ref_tools::image_mime(&output.bytes).ok_or(InvalidImage)?;
    Ok(ImageData::new(mime, STANDARD.encode(output.bytes)))
}
