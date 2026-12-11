use crate::Engine;
use anyhow::{bail, Context, Result};
use std::{
    ffi::OsString,
    io::{Cursor, Write},
    num::NonZeroU64,
};

pub fn arguments() -> Vec<OsString> {
    let mut value = false;
    let mut literal = false;
    std::env::args_os()
        .map(|a| {
            if value {
                value = false;
                return a;
            }
            if literal {
                return a;
            }
            if a == "--" {
                literal = true;
                return a;
            }
            if a == "--text" || a == "--format" {
                value = true;
                return a;
            }
            match a.to_str() {
                Some("-zi") => "--zopfli-iterations".into(),
                Some("-ziwi") => "--zopfli-iterations-without-improvement".into(),
                _ => a,
            }
        })
        .collect()
}
pub fn summary(before: u128, after: u128) {
    let saved = before as f64 - after as f64;
    eprintln!(
        "TOTAL: {:.3} MiB / {:.3} MiB ({:.2}% saved); {} / {} bytes",
        before as f64 / 1048576.0,
        after as f64 / 1048576.0,
        if before == 0 {
            0.0
        } else {
            100.0 * saved / before as f64
        },
        before,
        after
    );
}
pub fn zopfli_options(e: &Engine<'_>) -> zopfli::Options {
    zopfli::Options {
        iteration_count: NonZeroU64::new(e.args.zopfli_iterations).unwrap(),
        iterations_without_improvement: NonZeroU64::new(
            e.args.zopfli_iterations_without_improvement,
        )
        .unwrap_or(NonZeroU64::new(u64::MAX).unwrap()),
        ..Default::default()
    }
}
pub fn encode(e: &Engine<'_>, data: &[u8], format: zopfli::Format) -> Result<Vec<u8>> {
    let options = zopfli_options(e);
    let mut out = Vec::new();
    zopfli::compress(options, format, Cursor::new(data), &mut out)?;
    Ok(out)
}
/// Replace a single stored ZIP entry's payload with raw Deflate. Metadata and CRC
/// come from ZipWriter. The bounded staging archive has no ZIP64 or comments.
pub fn zip_entry(e: &Engine<'_>, data: &[u8], stored: Vec<u8>) -> Result<Vec<u8>> {
    if data.len() > u32::MAX as usize {
        bail!("Zopfli entry exceeds 4 GiB");
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(&stored))?;
    let file = archive.by_index(0)?;
    let start = usize::try_from(file.data_start().context("missing ZIP staging data")?)?;
    let central = usize::try_from(file.central_header_start())?;
    if file.header_start() != 0
        || start.checked_add(data.len()) != Some(central)
        || stored.get(..4) != Some(b"PK\x03\x04".as_slice())
        || stored.get(central..central + 4) != Some(b"PK\x01\x02".as_slice())
        || stored
            .get(stored.len().saturating_sub(22)..)
            .and_then(|end| end.get(..4))
            != Some(b"PK\x05\x06".as_slice())
    {
        bail!("unexpected ZIP staging layout");
    }
    drop(file);
    drop(archive);
    let packed = encode(e, data, zopfli::Format::Deflate)?;
    let packed_len = u32::try_from(packed.len())?;
    let mut out = stored[..start].to_vec();
    out.extend_from_slice(&packed);
    let new_central = out.len();
    out.extend_from_slice(&stored[central..]);
    out[8..10].copy_from_slice(&8u16.to_le_bytes());
    out[18..22].copy_from_slice(&packed_len.to_le_bytes());
    out[new_central + 10..new_central + 12].copy_from_slice(&8u16.to_le_bytes());
    out[new_central + 20..new_central + 24].copy_from_slice(&packed_len.to_le_bytes());
    let end = out.len() - 22;
    out[end + 16..end + 20].copy_from_slice(&u32::try_from(new_central)?.to_le_bytes());
    Ok(out)
}
fn protected(o: &lopdf::Object) -> bool {
    match o {
        lopdf::Object::Dictionary(d) => {
            d.has(b"ByteRange")
                || d.has(b"Linearized")
                || d.iter().any(|(k, v)| {
                    ((k == b"Type" || k == b"FT") && v.as_name().is_ok_and(|n| n == b"Sig"))
                        || protected(v)
                })
        }
        lopdf::Object::Stream(s) => protected(&lopdf::Object::Dictionary(s.dict.clone())),
        lopdf::Object::Array(a) => a.iter().any(protected),
        _ => false,
    }
}
pub fn load_pdf(data: &[u8], budget: u64) -> Result<lopdf::Document> {
    let mut options = lopdf::LoadOptions::default();
    let budget = usize::try_from(budget).unwrap_or(usize::MAX);
    options.max_decompressed_size = options.max_decompressed_size.map(|limit| limit.min(budget));
    Ok(lopdf::Document::load_mem_with_options(data, options)?)
}

pub fn pdf(e: &mut Engine<'_>, data: &[u8]) -> Result<Vec<u8>> {
    let mut doc = load_pdf(data, e.remaining)?;
    if doc.is_encrypted()
        || doc.trailer.has(b"Encrypt")
        || doc.encryption_state.is_some()
        || doc.objects.values().any(protected)
    {
        return Ok(data.to_vec());
    }
    let mut changed = false;
    for object in doc.objects.values_mut() {
        let lopdf::Object::Stream(s) = object else {
            continue;
        };
        if s.dict
            .get(b"Type")
            .and_then(|v| v.as_name())
            .is_ok_and(|n| n == b"XRef" || n == b"ObjStm")
        {
            continue;
        }
        let filter = s.dict.get(b"Filter").and_then(lopdf::Object::as_name).ok();
        if matches!(filter, Some(b"DCTDecode"))
            && !s.dict.has(b"DecodeParms")
            && s.dict.get(b"Subtype").and_then(lopdf::Object::as_name).ok()
                == Some(b"Image".as_slice())
        {
            let candidate = crate::media::jpeg(&s.content, e.remaining)?;
            if candidate.len() < s.content.len() {
                s.set_content(candidate);
                changed = true;
            }
            continue;
        }
        let raw = match s.dict.get(b"Filter") {
            Err(_) if !s.dict.has(b"DecodeParms") => e.read(Cursor::new(&s.content))?,
            Ok(lopdf::Object::Name(n)) if n == b"FlateDecode" => {
                e.read(flate2::read::ZlibDecoder::new(&s.content[..]))?
            }
            _ => continue,
        };
        let compressed = if e.args.zopfli {
            encode(e, &raw, zopfli::Format::Zlib)?
        } else {
            let mut w = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(9));
            w.write_all(&raw)?;
            w.finish()?
        };
        // Account for adding a Filter entry to an originally uncompressed stream.
        let overhead = if s.dict.has(b"Filter") { 0 } else { 24 };
        if compressed.len() + overhead < s.content.len() {
            s.set_content(compressed);
            s.dict
                .set("Filter", lopdf::Object::Name(b"FlateDecode".to_vec()));
            changed = true;
        }
    }
    if !changed {
        return Ok(data.to_vec());
    }
    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::io::Read;
    fn args() -> crate::Args {
        crate::Args::parse_from([
            "MinifyAll",
            "a.zip",
            "-z",
            "--zopfli-iterations",
            "1",
            "--zopfli-iterations-without-improvement",
            "1",
        ])
    }
    #[test]
    fn zip_zopfli_roundtrip() {
        let a = args();
        let e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let data = b"hello hello hello hello";
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file(
            "a.json",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        w.write_all(data).unwrap();
        let stored = w.finish().unwrap().into_inner();
        let packed = zip_entry(&e, data, stored).unwrap();
        let mut a = zip::ZipArchive::new(Cursor::new(packed)).unwrap();
        let mut f = a.by_index(0).unwrap();
        assert_eq!(f.compression(), zip::CompressionMethod::Deflated);
        let mut out = Vec::new();
        f.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }
    #[test]
    fn gzip_zopfli_roundtrip() {
        let a = args();
        let e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let out = encode(&e, b"hello", zopfli::Format::Gzip).unwrap();
        let mut raw = Vec::new();
        flate2::read::GzDecoder::new(&out[..])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw, b"hello");
    }
    #[test]
    fn pdf_stream_and_signature() {
        use lopdf::{dictionary, Document, Object, Stream};
        let a = args();
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let mut doc = Document::with_version("1.5");
        let raw = b"BT (hello) Tj ET\n".repeat(200);
        let id = doc.add_object(Stream::new(dictionary! {}, raw.clone()));
        let predicted = vec![0; 129 * 128];
        let mut unoptimized =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
        unoptimized.write_all(&predicted).unwrap();
        let image = doc.add_object(Stream::new(
            dictionary! {"Subtype"=>"Image", "Filter"=>"FlateDecode",
            "DecodeParms"=>dictionary! {"Predictor"=>12, "Columns"=>128}},
            unoptimized.finish().unwrap(),
        ));
        let root = doc.add_object(dictionary! {"Type"=>"Catalog"});
        doc.trailer.set("Root", root);
        let mut data = Vec::new();
        doc.save_to(&mut data).unwrap();
        let out = pdf(&mut e, &data).unwrap();
        assert!(out.len() < data.len());
        let d = Document::load_mem(&out).unwrap();
        assert_eq!(
            d.get_object(id)
                .unwrap()
                .as_stream()
                .unwrap()
                .decompressed_content()
                .unwrap(),
            raw
        );
        let image = d.get_object(image).unwrap().as_stream().unwrap();
        assert_eq!(
            image
                .dict
                .get(b"DecodeParms")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Predictor")
                .unwrap()
                .as_i64()
                .unwrap(),
            12
        );
        let mut restored = Vec::new();
        flate2::read::ZlibDecoder::new(image.content.as_slice())
            .read_to_end(&mut restored)
            .unwrap();
        assert_eq!(restored, predicted);
        doc.add_object(dictionary! {"Type"=>"Sig","ByteRange"=>Object::Array(vec![])});
        let mut signed = Vec::new();
        doc.save_to(&mut signed).unwrap();
        assert_eq!(pdf(&mut e, &signed).unwrap(), signed);
    }
}
