use anyhow::{bail, Context, Result};
use quick_xml::{events::Event, Reader};
use weezl::{decode::Decoder, encode::Encoder, BitOrder, LzwStatus};

// Walk JPEG markers through the first EOI. Compare metadata and refuse trailing
// payloads, including compound JPEGs with appended gain maps or motion video.
fn jpeg_metadata(mut data: &[u8]) -> Option<(u64, Vec<(u8, &[u8])>)> {
    data = data.strip_prefix(b"\xff\xd8")?;
    let mut metadata = Vec::new();
    let mut memory = None;
    let mut scan = false;
    let mut saw_scan = false;
    loop {
        if scan {
            data = &data[data.iter().position(|&b| b == 0xff)?..];
        }
        data = data.strip_prefix(b"\xff")?;
        while data.first() == Some(&0xff) {
            data = &data[1..];
        }
        let (&marker, rest) = data.split_first()?;
        data = rest;
        match marker {
            0x00 | 0xd0..=0xd7 if scan => continue,
            0xd9 if saw_scan => {
                if !data.is_empty() {
                    return None;
                }
                metadata.sort_unstable();
                return Some((memory?, metadata));
            }
            0x00 | 0xd0..=0xd9 => return None,
            _ => {}
        }
        let len = u16::from_be_bytes(data.get(..2)?.try_into().ok()?) as usize;
        let payload = data.get(2..len)?;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            if memory.is_some() {
                return None;
            }
            memory = Some(jpeg_coefficient_bytes(payload)?);
        }
        if matches!(marker, 0xe0..=0xef | 0xfe) {
            if marker == 0xe2 && payload.starts_with(b"MPF\0") {
                return None;
            }
            metadata.push((marker, payload));
        }
        data = data.get(len..)?;
        scan = marker == 0xda;
        saw_scan |= scan;
    }
}

fn jpeg_coefficient_bytes(frame: &[u8]) -> Option<u64> {
    let height = u16::from_be_bytes(frame.get(1..3)?.try_into().ok()?) as u64;
    let width = u16::from_be_bytes(frame.get(3..5)?.try_into().ok()?) as u64;
    let count = *frame.get(5)? as usize;
    if width == 0 || height == 0 || count == 0 {
        return None;
    }
    let (mut max_h, mut max_v, mut blocks) = (0, 0, 0);
    for component in frame.get(6..6 + 3 * count)?.chunks_exact(3) {
        let h = u64::from(component[1] >> 4);
        let v = u64::from(component[1] & 15);
        if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
            return None;
        }
        max_h = max_h.max(h);
        max_v = max_v.max(v);
        blocks += h * v;
    }

    // The decoder allocates one 64-element i16 block per sampled block in each MCU.
    Some(width.div_ceil(8 * max_h) * height.div_ceil(8 * max_v) * blocks * 128)
}

pub fn jpeg_exceeds_budget(data: &[u8], budget: u64) -> bool {
    jpeg_metadata(data).is_some_and(|(size, _)| size > budget)
}

pub fn jpeg(data: &[u8], budget: u64) -> Result<Vec<u8>> {
    let Some((memory, metadata)) = jpeg_metadata(data) else {
        return Ok(data.to_vec());
    };
    if memory > budget {
        return Ok(data.to_vec());
    }
    let candidate = |progressive| {
        let options = libjpeg_turbo_rs::TransformOptions {
            optimize: true,
            progressive,
            ..Default::default()
        };
        libjpeg_turbo_rs::transform_jpeg_with_options(data, &options)
            .ok()
            .filter(|candidate| {
                candidate.len() < data.len()
                    && jpeg_metadata(candidate)
                        .is_some_and(|(size, markers)| size == memory && markers == metadata)
            })
    };
    let (baseline, progressive) = if memory <= budget / 2 && rayon::current_num_threads() > 1 {
        rayon::join(|| candidate(false), || candidate(true))
    } else {
        (candidate(false), candidate(true))
    };
    Ok([baseline, progressive]
        .into_iter()
        .flatten()
        .min_by_key(Vec::len)
        .unwrap_or_else(|| data.to_vec()))
}

pub fn check_jpeg(data: &[u8], budget: &mut u64) -> Result<bool> {
    let Some((size, _)) = jpeg_metadata(data) else {
        return Ok(false);
    };
    *budget = budget
        .checked_sub(size)
        .context("JPEG coefficient data exceeds --max-bytes")?;
    libjpeg_turbo_rs::read_coefficients(data)?;
    Ok(true)
}

fn palette_size(flags: u8) -> usize {
    if flags & 0x80 == 0 {
        0
    } else {
        3 * (2 << (flags & 7))
    }
}

fn sub_blocks(mut data: &[u8], mut consume: impl FnMut(&[u8])) -> Result<&[u8]> {
    loop {
        let (&len, rest) = data.split_first().context("missing GIF block length")?;
        if len == 0 {
            return Ok(rest);
        }
        let block = rest.get(..len as usize).context("truncated GIF block")?;
        consume(block);
        data = &rest[len as usize..];
    }
}

/// Repack only frame LZW data. All descriptors, palettes and extensions are copied verbatim.
pub fn gif(data: &[u8], budget: &mut u64, optimize: bool) -> Result<Vec<u8>> {
    if !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        bail!("invalid GIF signature");
    }
    let header = 13 + palette_size(*data.get(10).context("truncated GIF screen descriptor")?);
    let mut rest = data.get(header..).context("truncated GIF global palette")?;
    let mut out = if optimize {
        data[..header].to_vec()
    } else {
        Vec::new()
    };
    let mut has_image = false;
    loop {
        let (&block, body) = rest.split_first().context("missing GIF trailer")?;
        let mut candidate = None;
        let next = match block {
            0x3b if has_image && body.is_empty() => {
                if optimize {
                    out.push(block);
                }
                return Ok(out);
            }
            0x21 => sub_blocks(body.get(1..).context("missing GIF extension type")?, |_| {})?,
            0x2c => {
                has_image = true;
                let desc = body.get(..9).context("truncated GIF image descriptor")?;
                let width = u16::from_le_bytes([desc[4], desc[5]]) as usize;
                let height = u16::from_le_bytes([desc[6], desc[7]]) as usize;
                let size = width * height;
                *budget = budget
                    .checked_sub(size as u64)
                    .context("GIF exceeds pixel budget")?;
                let prefix = 9 + palette_size(desc[8]);
                let (&bits, blocks) = body
                    .get(prefix..)
                    .and_then(|b| b.split_first())
                    .context("missing GIF LZW code size")?;
                if !(2..=8).contains(&bits) || size == 0 {
                    bail!("invalid GIF frame parameters");
                }
                let mut packed = Vec::new();
                let next = sub_blocks(blocks, |block| packed.extend_from_slice(block))?;
                let mut pixels = vec![0; size + 1];
                let mut decoder = Decoder::new(BitOrder::Lsb, bits);
                let (mut consumed, mut written) = (0, 0);
                loop {
                    let result = decoder.decode_bytes(&packed[consumed..], &mut pixels[written..]);
                    consumed += result.consumed_in;
                    written += result.consumed_out;
                    if written > size {
                        bail!("GIF LZW output exceeds frame dimensions");
                    }
                    match result.status? {
                        LzwStatus::Done if written == size => break,
                        LzwStatus::Done | LzwStatus::NoProgress => {
                            bail!("GIF LZW output does not match frame dimensions");
                        }
                        LzwStatus::Ok if result.consumed_in == 0 && result.consumed_out == 0 => {
                            bail!("incomplete GIF LZW stream");
                        }
                        LzwStatus::Ok => {}
                    }
                }
                if optimize {
                    let encoded = Encoder::new(BitOrder::Lsb, bits).encode(&pixels[..size])?;
                    let bytes = encoded.len() + encoded.len().div_ceil(255) + 1;
                    if bytes < blocks.len() - next.len() {
                        candidate = Some((prefix + 2, encoded));
                    }
                }
                next
            }
            _ => bail!("invalid GIF block or trailing data"),
        };
        if optimize {
            if let Some((prefix, encoded)) = candidate {
                out.extend_from_slice(&rest[..prefix]);
                for chunk in encoded.chunks(255) {
                    out.push(chunk.len() as u8);
                    out.extend_from_slice(chunk);
                }
                out.push(0);
            } else {
                out.extend_from_slice(&rest[..rest.len() - next.len()]);
            }
        }
        rest = next;
    }
}

pub fn svg(data: &[u8]) -> Result<Vec<u8>> {
    let mut reader = Reader::from_reader(data);
    let mut out = Vec::with_capacity(data.len());
    let mut copied = 0;
    let mut root = false;
    loop {
        let start = reader.buffer_position() as usize;
        match reader.read_event()? {
            Event::DocType(_) => return Ok(data.to_vec()),
            Event::Start(tag) | Event::Empty(tag) => {
                if !root && tag.local_name().as_ref() != "svg" {
                    return Ok(data.to_vec());
                }
                root = true;
                if matches!(tag.local_name().as_ref(), "script" | "foreignObject")
                    || tag
                        .attributes()
                        .any(|a| a.is_ok_and(|a| a.key.as_ref() == "content"))
                {
                    return Ok(data.to_vec());
                }
            }
            Event::Comment(comment) if !comment.starts_with('!') => {
                out.extend_from_slice(&data[copied..start]);
                copied = reader.buffer_position() as usize;
            }
            Event::Eof => {
                out.extend_from_slice(&data[copied..]);
                return Ok(out);
            }
            _ => {}
        }
    }
}
