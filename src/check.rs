//! Independent parse/read validation of final, re-encoded output. Never optimizes.
use crate::{formats, text, Args};
use anyhow::{bail, Context, Result};
use std::io::{Cursor, Read};
#[derive(Default)]
pub(crate) struct RetainedMembers {
    content: std::collections::HashMap<String, std::collections::HashSet<[u8; 32]>>,
    skipped: std::cell::Cell<usize>,
}

impl RetainedMembers {
    pub fn record(&mut self, data: &[u8], kind: &str) {
        use sha2::{Digest, Sha256};
        self.content
            .entry(kind.into())
            .or_default()
            .insert(Sha256::digest(data).into());
    }

    pub fn skipped(&self) -> usize {
        self.skipped.get()
    }

    fn matches(&self, data: &[u8], kind: &str) -> bool {
        use sha2::{Digest, Sha256};
        let matches = self.content.get(kind).is_some_and(|members| {
            let hash: [u8; 32] = Sha256::digest(data).into();
            members.contains(&hash)
        });
        if matches {
            self.skipped.set(self.skipped.get() + 1);
        }
        matches
    }
}

fn read(r: impl Read, budget: &mut u64) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let result = r.take(budget.saturating_add(1)).read_to_end(&mut out);
    let over = out.len() as u64 > *budget;
    *budget = budget.saturating_sub(out.len() as u64);
    result?;
    if over {
        bail!("check decompression budget exceeded");
    }
    Ok(out)
}
pub(crate) fn xml(s: &str) -> Result<()> {
    let mut reader = quick_xml::Reader::from_str(s);
    let mut depth = 0usize;
    let mut roots = 0usize;
    loop {
        use quick_xml::events::Event;
        match reader.read_event()? {
            Event::Start(e) => {
                for a in e.attributes().with_checks(true) {
                    a?;
                }
                if depth == 0 {
                    roots += 1;
                }
                depth += 1;
            }
            Event::Empty(e) => {
                for a in e.attributes().with_checks(true) {
                    a?;
                }
                if depth == 0 {
                    roots += 1;
                }
            }
            Event::End(_) => {
                if depth == 0 {
                    bail!("unexpected XML end tag");
                }
                depth -= 1;
            }
            Event::Text(t) if depth == 0 => {
                if !t.as_bytes().iter().all(u8::is_ascii_whitespace) {
                    bail!("XML text outside document root");
                }
            }
            Event::GeneralRef(_) if depth == 0 => bail!("XML reference outside document root"),
            Event::CData(_) if depth == 0 => bail!("XML CDATA outside document root"),
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 || roots != 1 {
        bail!("XML must have one complete root element");
    }
    Ok(())
}
pub fn validate(
    data: &[u8],
    name: &str,
    format: &str,
    depth: usize,
    budget: &mut u64,
    args: &Args,
) -> Result<bool> {
    validate_with_retained(
        data,
        name,
        format,
        depth,
        budget,
        args,
        &RetainedMembers::default(),
    )
}

pub(crate) fn validate_with_retained(
    data: &[u8],
    name: &str,
    format: &str,
    depth: usize,
    budget: &mut u64,
    args: &Args,
    retained: &RetainedMembers,
) -> Result<bool> {
    let kind = formats::canonical(format);
    // Container readers have already read these exact original bytes, including ZIP CRC.
    if depth > 0 && retained.matches(data, kind) {
        return Ok(false);
    }

    if text::supported(kind, true) {
        let text = text::Text::decode(data, args.encoding.as_deref())?;
        let s = text.value.as_str();
        match kind {
            "json" => {
                let _: serde_json::Value = serde_json::from_str(s)?;
            }
            "jsonl" => {
                for line in s.lines() {
                    if !line.trim().is_empty() {
                        let _: serde_json::Value = serde_json::from_str(line)?;
                    }
                }
            }
            "json5" => {
                let _: serde_json::Value = json5::from_str(s)?;
            }
            "jsonc" => {
                formats::jsonc(s)?;
            }
            "toml" => {
                let _: toml::Value = toml::from_str(s)?;
            }
            "xml" => {
                xml(s)?;
                crate::drawio::validate(s, name, depth, budget, args)?;
            }
            "csv" | "tsv" => {
                let mut r = csv::ReaderBuilder::new()
                    .has_headers(false)
                    .flexible(true)
                    .delimiter(if kind == "csv" { b',' } else { b'\t' })
                    .from_reader(s.as_bytes());
                for record in r.byte_records() {
                    record?;
                }
            }
            "js" | "module" => {
                parse_js::parse(s.as_bytes()).map_err(|e| anyhow::anyhow!("JS reparse: {e:?}"))?;
            }
            "css" => {
                lightningcss::stylesheet::StyleSheet::parse(
                    s,
                    lightningcss::stylesheet::ParserOptions::default(),
                )
                .map_err(|e| anyhow::anyhow!("CSS reparse: {e}"))?;
            }
            "bash" | "posix" | "lua" => {
                crate::source_code::check(kind, s.as_bytes())?;
            }
            "html" => {
                use html5ever::tendril::TendrilSink;
                let _dom = html5ever::parse_document(
                    markup5ever_rcdom::RcDom::default(),
                    Default::default(),
                )
                .one(s);
            }
            _ => unreachable!(),
        }
        return Ok(true);
    }
    if kind == "jpeg" {
        return crate::media::check_jpeg(data, budget);
    }
    if kind == "gif" {
        crate::media::gif(data, budget, false)?;
        return Ok(true);
    }
    if kind == "png" {
        let mut decoder = png::Decoder::new(Cursor::new(data));
        decoder.set_limits(png::Limits {
            bytes: usize::try_from(*budget).unwrap_or(usize::MAX),
        });
        let mut reader = decoder.read_info()?;
        let frames = reader
            .info()
            .animation_control
            .map(|a| {
                a.num_frames
                    .saturating_add(u32::from(reader.info().frame_control.is_none()))
            })
            .unwrap_or(1);
        let size = reader
            .output_buffer_size()
            .context("PNG check exceeds memory budget")?;
        if size as u64 > *budget {
            bail!("PNG check exceeds memory budget");
        }
        let mut buf = vec![0; size];
        for _ in 0..frames {
            let info = reader.next_frame(&mut buf)?;
            let used = info.buffer_size() as u64;
            if used > *budget {
                bail!("PNG check exceeds decoded-byte budget");
            }
            *budget -= used;
        }
        reader.finish()?;
        return Ok(true);
    }
    if kind == "pdf" {
        let doc = crate::compression::load_pdf(data, *budget)?;
        if let Ok(root) = doc.trailer.get(b"Root") {
            let id = root
                .as_reference()
                .context("PDF Root must be an indirect reference")?;
            doc.get_dictionary(id)?;
        } else {
            bail!("PDF missing Root");
        }
        for object in doc.objects.values() {
            if let lopdf::Object::Stream(s) = object {
                if s.dict
                    .get(b"Filter")
                    .and_then(|v| v.as_name())
                    .is_ok_and(|n| n == b"FlateDecode")
                {
                    read(flate2::read::ZlibDecoder::new(&s.content[..]), budget)?;
                } else if s.dict.get(b"Filter").and_then(lopdf::Object::as_name).ok()
                    == Some(b"DCTDecode".as_slice())
                    && s.dict.get(b"Subtype").and_then(lopdf::Object::as_name).ok()
                        == Some(b"Image".as_slice())
                {
                    crate::media::check_jpeg(&s.content, budget)?;
                }
            }
        }
        return Ok(true);
    }
    if !matches!(
        kind,
        "asar"
            | "zip"
            | "tar"
            | "7z"
            | "gz"
            | "tgz"
            | "svgz"
            | "bz2"
            | "tbz2"
            | "xz"
            | "txz"
            | "zst"
            | "tzst"
            | "br"
    ) {
        return Ok(false);
    }
    if depth >= args.max_depth {
        bail!("--check reached --max-depth before validating nested container");
    }
    match kind {
        "asar" => {
            for (n, raw) in crate::asar::entries(data)? {
                let bytes = read(Cursor::new(raw), budget)?;
                validate_with_retained(
                    &bytes,
                    &format!("{name}!{n}"),
                    &formats::extension(&n),
                    depth + 1,
                    budget,
                    args,
                    retained,
                )?;
            }
        }
        "zip" => {
            let mut z = zip::ZipArchive::new(Cursor::new(data))?;
            if z.is_empty() && z.offset() != 0 {
                bail!("ZIP contains an empty central directory after existing data");
            }
            if z.has_duplicate_names() {
                bail!("ZIP contains duplicate entry names");
            }
            for i in 0..z.len() {
                let mut f = z.by_index(i)?;
                let n = f.name()?.into_owned();
                if f.is_dir() {
                    continue;
                }
                let bytes =
                    read(&mut f, budget).with_context(|| format!("CRC/read of {name}!{n}"))?;
                if f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
                    continue;
                }
                validate_with_retained(
                    &bytes,
                    &format!("{name}!{n}"),
                    &formats::extension(&n),
                    depth + 1,
                    budget,
                    args,
                    retained,
                )
                .with_context(|| format!("reparse {name}!{n}"))?;
            }
        }
        "tar" => {
            let mut a = tar::Archive::new(data);
            for e in a.entries()? {
                let mut e = e?;
                let n = e.path()?.to_string_lossy().into_owned();
                let file = e.header().entry_type().is_file();
                let bytes = read(&mut e, budget)?;
                if file {
                    validate_with_retained(
                        &bytes,
                        &format!("{name}!{n}"),
                        &formats::extension(&n),
                        depth + 1,
                        budget,
                        args,
                        retained,
                    )
                    .with_context(|| format!("reparse {name}!{n}"))?;
                }
            }
        }
        "7z" => {
            let mut a = sevenz_rust2::ArchiveReader::new(
                Cursor::new(data),
                sevenz_rust2::Password::empty(),
            )?;
            a.set_thread_count(1);
            a.for_each_entries(|entry, r| {
                let bytes = read(r, budget)
                    .map_err(|e| sevenz_rust2::Error::Other(e.to_string().into()))?;
                if !entry.is_directory {
                    validate_with_retained(
                        &bytes,
                        &format!("{name}!{}", entry.name),
                        &formats::extension(&entry.name),
                        depth + 1,
                        budget,
                        args,
                        retained,
                    )
                    .map_err(|e| {
                        sevenz_rust2::Error::Other(format!("{}: {e:#}", entry.name).into())
                    })?;
                }
                Ok(true)
            })?;
        }
        _ => {
            let bytes = match kind {
                "gz" | "tgz" | "svgz" => read(flate2::read::MultiGzDecoder::new(data), budget)?,
                "bz2" | "tbz2" => read(bzip2::read::MultiBzDecoder::new(data), budget)?,
                "xz" | "txz" => read(xz2::read::XzDecoder::new_multi_decoder(data), budget)?,
                "zst" | "tzst" => read(zstd::stream::read::Decoder::new(data)?, budget)?,
                "br" => read(brotli::Decompressor::new(data, 4096), budget)?,
                _ => unreachable!(),
            };
            let leaf = name.rsplit('!').next().unwrap_or(name);
            let stem = std::path::Path::new(formats::format_name(leaf))
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            let child = match kind {
                "tgz" | "tbz2" | "txz" | "tzst" => "tar".to_string(),
                "svgz" => "svg".to_string(),
                _ => formats::extension(&stem),
            };
            let n = format!("{name}!{stem}");
            validate_with_retained(&bytes, &n, &child, depth + 1, budget, args, retained)?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::io::Write;
    fn args() -> Args {
        Args::parse_from(["MinifyAll", "a.json", "--check"])
    }
    #[test]
    fn strict_document_reparse() {
        let a = args();
        for (format, data) in [
            ("json", &b"{bad}"[..]),
            ("xml", &b"<a>"[..]),
            ("xml", &b"<a/><b/>"[..]),
            ("xml", &b"<a x='1' x='2'/>"[..]),
            ("toml", &b"a = ["[..]),
            ("js", &b"const = ;"[..]),
        ] {
            let mut budget = a.max_bytes;
            assert!(
                validate(data, "bad", format, 0, &mut budget, &a).is_err(),
                "{format}"
            );
        }
    }
    #[test]
    fn archive_crc_and_child_structure() {
        let a = args();
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file(
            "bad.json",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        w.write_all(b"{bad}").unwrap();
        let bytes = w.finish().unwrap().into_inner();
        assert!(validate(&bytes, "a.zip", "zip", 0, &mut a.max_bytes.clone(), &a).is_err());
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file(
            "data.bin",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        w.write_all(b"abc").unwrap();
        let mut bytes = w.finish().unwrap().into_inner();
        let offset = zip::ZipArchive::new(Cursor::new(&bytes))
            .unwrap()
            .by_index(0)
            .unwrap()
            .data_start()
            .unwrap() as usize;
        bytes[offset] ^= 1;
        assert!(validate(&bytes, "a.zip", "zip", 0, &mut a.max_bytes.clone(), &a).is_err());
    }
    #[test]
    fn all_codecs_reparse() {
        let a = args();
        for format in ["gz", "bz2", "xz", "zst", "br", "7z"] {
            let data = match format {
                "gz" => {
                    let mut w =
                        flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                    w.write_all(b"{\"a\":1}").unwrap();
                    w.finish().unwrap()
                }
                "bz2" => {
                    let mut w =
                        bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
                    w.write_all(b"{\"a\":1}").unwrap();
                    w.finish().unwrap()
                }
                "xz" => {
                    let mut w = xz2::write::XzEncoder::new(Vec::new(), 1);
                    w.write_all(b"{\"a\":1}").unwrap();
                    w.finish().unwrap()
                }
                "zst" => zstd::stream::encode_all(&b"{\"a\":1}"[..], 1).unwrap(),
                "br" => {
                    let mut out = Vec::new();
                    {
                        let mut w = brotli::CompressorWriter::new(&mut out, 4096, 1, 22);
                        w.write_all(b"{\"a\":1}").unwrap();
                    }
                    out
                }
                "7z" => {
                    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
                    let mut e = sevenz_rust2::ArchiveEntry::new();
                    e.name = "a.json".into();
                    w.push_archive_entry(e, Some(Cursor::new(b"{\"a\":1}")))
                        .unwrap();
                    w.finish().unwrap().into_inner()
                }
                _ => unreachable!(),
            };
            let mut budget = a.max_bytes;
            assert!(validate(
                &data,
                &format!("a.json.{format}"),
                format,
                0,
                &mut budget,
                &a
            )
            .unwrap());
            let mut tiny = 1;
            assert!(
                validate(&data, &format!("a.json.{format}"), format, 0, &mut tiny, &a).is_err()
            );
        }
    }
    #[test]
    fn unsupported_is_explicit() {
        let a = args();
        assert!(!validate(b"opaque", "a.bin", "bin", 0, &mut a.max_bytes.clone(), &a).unwrap());
    }
    #[test]
    fn apng_with_separate_default_image() {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_animated(2, 0).unwrap();
            encoder.set_sep_def_img(true).unwrap();
            let mut w = encoder.write_header().unwrap();
            for color in [[0, 0, 0, 255], [255, 0, 0, 255], [0, 255, 0, 255]] {
                w.write_image_data(&color).unwrap();
            }
        }
        let a = args();
        let mut budget = a.max_bytes;
        assert!(validate(&bytes, "a.png", "png", 0, &mut budget, &a).unwrap());
        assert_eq!(a.max_bytes - budget, 12);
    }
}
