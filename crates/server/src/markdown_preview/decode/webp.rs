//! Preflight before the codec: VP8X dimensions do not bound the nested VP8 decoder
//! and metadata readers trust chunk lengths even when the underlying input is short.

use super::{ANIMATION_WORK, FRAME_OVERHEAD, InvalidImage, Limit, Result, raster};

type Size = (u32, u32);

fn u24(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], 0])
}

fn chunk<'a>(input: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8])> {
    let header = input.get(..8).ok_or(InvalidImage)?;
    let len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    let data = &input[8..];
    let body = data.get(..len).ok_or(InvalidImage)?;
    if !len.is_multiple_of(2) && data.get(len) != Some(&0) {
        return Err(InvalidImage);
    }
    *input = &data[len + len % 2..];
    Ok((&header[..4], body))
}

fn stream_size(tag: &[u8], data: &[u8]) -> Result<Size> {
    let (width, height) = match tag {
        b"VP8 " if data.len() >= 10 && data[3..6] == [0x9d, 1, 0x2a] => {
            let width = u16::from_le_bytes([data[6], data[7]]) & 0x3fff;
            let height = u16::from_le_bytes([data[8], data[9]]) & 0x3fff;
            (u32::from(width), u32::from(height))
        }
        b"VP8L" if data.len() >= 5 && data[0] == 0x2f => {
            let bits = u32::from_le_bytes(data[1..5].try_into().unwrap());
            (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff))
        }
        _ => return Err(InvalidImage),
    };
    raster(width, height)?;
    Ok((width, height))
}

fn frame(body: &[u8], canvas: Size) -> Result<()> {
    let mut nested = body.get(16..).ok_or(InvalidImage)?;
    let w = 1 + u24(&body[6..]);
    let h = 1 + u24(&body[9..]);
    if u24(body) * 2 + w > canvas.0 || u24(&body[3..]) * 2 + h > canvas.1 {
        return Err(InvalidImage);
    }
    let (mut tag, mut data) = chunk(&mut nested)?;
    if tag == b"ALPH" {
        if data.is_empty() {
            return Err(InvalidImage);
        }
        (tag, data) = chunk(&mut nested)?;
        if tag != b"VP8 " {
            return Err(InvalidImage);
        }
    }
    if stream_size(tag, data)? != (w, h) || !nested.is_empty() {
        return Err(InvalidImage);
    }
    Ok(())
}

pub(super) fn preflight(bytes: &[u8]) -> Result<()> {
    let len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    if len != bytes.len() - 8 {
        return Err(InvalidImage);
    }
    let mut input = &bytes[12..];
    let (tag, data) = chunk(&mut input)?;
    if tag != b"VP8X" {
        stream_size(tag, data)?;
        return if input.is_empty() {
            Ok(())
        } else {
            Err(InvalidImage)
        };
    }
    if data.len() != 10 {
        return Err(InvalidImage);
    }
    let canvas = (1 + u24(&data[4..]), 1 + u24(&data[7..]));
    let cost = raster(canvas.0, canvas.1)? + FRAME_OVERHEAD;
    let animated = data[0] & 2 != 0;
    let mut animation_header = false;
    let mut alpha = false;
    let mut work = 0;
    while !input.is_empty() {
        let (tag, data) = chunk(&mut input)?;
        match tag {
            b"ANIM" if animated && !animation_header && data.len() == 6 => animation_header = true,
            b"ANMF" if animation_header => {
                frame(data, canvas)?;
                work += cost;
                if work > ANIMATION_WORK {
                    return Err(Limit);
                }
            }
            b"ALPH" if !animated && !alpha && work == 0 && !data.is_empty() => alpha = true,
            b"VP8 " | b"VP8L" if !animated && work == 0 => {
                if (alpha && tag != b"VP8 ") || stream_size(tag, data)? != canvas {
                    return Err(InvalidImage);
                }
                work = cost;
            }
            b"ICCP" | b"EXIF" | b"XMP " => {}
            _ => return Err(InvalidImage),
        }
    }
    if work == 0 {
        return Err(InvalidImage);
    }
    Ok(())
}
