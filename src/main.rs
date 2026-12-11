mod asar;
mod check;
mod compression;
mod drawio;
mod embedded;
mod formats;
mod guard;
mod media;
mod source_code;
mod text;
use anyhow::{bail, Context, Result};
use clap::Parser;
use rayon::prelude::*;
use std::{
    fs,
    io::{Cursor, Read, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    time::Instant,
};

/// MinifyAll — conservative text and recursive archive optimizer.
/// Unknown formats are preserved. Only strictly smaller results are written.
/// XML text whitespace, JSON numbers and duplicate keys are preserved.
#[derive(Parser, Debug)]
#[command(
    version,
    after_help = "Examples:\n  MinifyAll data.json -v\n  MinifyAll package.zip -f -v\n  MinifyAll ./documents -r -v\n  MinifyAll app.asar -f --embedded-images --check\n  MinifyAll diagram.drawio --embedded-images -z --check\n  MinifyAll --text '{ \"a\": 1 }' --format json\n\nArchives: ASAR, ZIP/DOCX/XLSX/PPTX/ODT, TAR, GZ/TGZ, 7Z. Legacy DOC is preserved.\nXML text nodes are never trimmed. TOML comments are retained; multiline TOML is\npreserved. Use --formats for the full list. JS/CSS/HTML require --minify-code.\nPNG optimization uses the built-in oxipng library (--png-level 0..6, default 4); no external executable needed.\n-f replaces files atomically; without it, writes NAME.min.EXT.\nEncrypted/signed archives and documents should not be optimized: signatures\nand archive metadata are not guaranteed to survive repacking."
)]
struct Args {
    /// Input files or directories (directories always recurse)
    #[arg(value_name="FILE", required_unless_present_any=["text", "formats"], conflicts_with="text")]
    files: Vec<PathBuf>,
    /// Literal UTF-8 input; result goes to stdout, diagnostics to stderr
    #[arg(long, requires = "format")]
    text: Option<String>,
    /// Compatibility flag: directory inputs always recurse; symlinks are never followed
    #[arg(short = 'r', long, conflicts_with = "text")]
    recursive: bool,
    /// Use built-in Zopfli for ZIP/GZIP/PDF/PNG deflate streams (slower)
    #[arg(short = 'z', long)]
    zopfli: bool,
    /// Zopfli maximum iterations (-zi N is also accepted)
    #[arg(long, default_value_t=15, value_parser=clap::value_parser!(u64).range(1..=100000))]
    zopfli_iterations: u64,
    /// Stop after N iterations without improvement (-ziwi N); 0 disables early stop
    #[arg(long, default_value_t=5, value_parser=clap::value_parser!(u64).range(0..=100000))]
    zopfli_iterations_without_improvement: u64,
    /// Experimentally recompress PDF streams; encrypted/signed PDFs are retained
    #[arg(long)]
    pdf: bool,
    /// PNG effort 0..6: 0 fastest, 1-3 faster, 4 default thorough, 5-6 slowest.
    /// Higher levels try more compression/filter strategies, may save more bytes,
    /// but do not guarantee a smaller result. All levels are lossless.
    #[arg(short='o', long, default_value_t=4, value_parser=clap::value_parser!(u8).range(0..=6))]
    png_level: u8,
    /// Run Zopfli on every PNG filter instead of screening filters first (much slower)
    #[arg(long, requires = "zopfli")]
    png_zopfli_all_filters: bool,
    /// Reparse final output before writing (including supported archive members).
    /// Failure preserves the original; adds CPU/I/O. Not schema/runtime validation.
    /// Unsupported formats are skipped; HTML uses a tolerant DOM parser.
    #[arg(short = 'c', long)]
    check: bool,
    /// Optimize PNG/SVG in data URI Base64/Base32 and bare encoded PNG strings
    #[arg(long)]
    embedded_images: bool,
    /// List supported formats and exit
    #[arg(long)]
    formats: bool,
    /// Enable source-code minification (see --formats)
    /// Existing code optimizers (may remove comments and change HTML whitespace)
    #[arg(long)]
    minify_code: bool,
    /// Text encoding: automatic UTF-8/UTF-16/UTF-32 BOM, or explicit label (e.g. windows-1251)
    #[arg(long, conflicts_with = "text")]
    encoding: Option<String>,
    /// Override format (see --formats); otherwise use the filename extension
    #[arg(long)]
    format: Option<String>,
    /// Replace input file; otherwise create NAME.min.EXT
    #[arg(short = 'f', long, conflicts_with = "text")]
    force: bool,
    /// Per-input/member content sizes, ZIP stored sizes, savings and elapsed time
    #[arg(short, long)]
    verbose: bool,
    /// Maximum nested archive depth
    #[arg(long, default_value_t = 8)]
    max_depth: usize,
    /// Worker threads shared by files and parallel codecs (default: available CPUs)
    #[arg(short = 'j', long)]
    jobs: Option<NonZeroUsize>,
    /// Cumulative decompressed bytes per input (archive bomb guard)
    #[arg(long, default_value_t = 268435456)]
    max_bytes: u64,
}
#[derive(Debug)]
struct Stat {
    name: String,
    before: usize,
    after: usize,
    elapsed_ms: f64,
    depth: usize,
    stored: Option<(u64, u64)>,
    note: String,
}
struct Engine<'a> {
    args: &'a Args,
    remaining: u64,
    stats: Vec<Stat>,
    retained: check::RetainedMembers,
}
impl Engine<'_> {
    fn rollback(&mut self, start: usize, reason: &str) {
        for stat in &mut self.stats[start..] {
            stat.after = stat.before;
            if let Some((before, _)) = stat.stored {
                stat.stored = Some((before, before));
            }
            stat.note = format!("retained: {reason}");
        }
    }
    fn report(&mut self) {
        let mut stderr = std::io::stderr().lock();
        for s in self.stats.drain(..) {
            let saved = s.before as i128 - s.after as i128;
            let _ = write!(
                stderr,
                "{}: content {} -> {} bytes; saved {} ({:.2}%); {:.3} ms; depth {}",
                s.name,
                s.before,
                s.after,
                saved,
                100.0 * saved as f64 / s.before.max(1) as f64,
                s.elapsed_ms,
                s.depth
            );
            if let Some((before, after)) = s.stored {
                let saved = before as i128 - after as i128;
                let _ = write!(
                    stderr,
                    "; stored {} -> {} bytes; saved {} ({:.2}%)",
                    before,
                    after,
                    saved,
                    100.0 * saved as f64 / before.max(1) as f64
                );
            }
            if !s.note.is_empty() {
                let _ = write!(stderr, "; {}", s.note);
            }
            let _ = writeln!(stderr);
        }
    }
}
fn ext(name: &str) -> String {
    formats::extension(name)
}
fn json_min(s: &str) -> Result<Vec<u8>> {
    let _: serde_json::Value = serde_json::from_str(s)?;
    let mut out = Vec::new();
    let (mut string, mut escape) = (false, false);
    for b in s.bytes() {
        if string {
            out.push(b);
            if escape {
                escape = false
            } else if b == b'\\' {
                escape = true
            } else if b == b'"' {
                string = false
            }
        } else if b == b'"' {
            string = true;
            out.push(b)
        } else if !b.is_ascii_whitespace() {
            out.push(b)
        }
    }
    Ok(out)
}
fn xml_min(s: &str) -> Result<Vec<u8>> {
    let mut reader = quick_xml::Reader::from_str(s);
    let mut result = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        let end = reader.buffer_position() as usize;
        match event {
            quick_xml::events::Event::Eof => break,
            quick_xml::events::Event::Start(_)
            | quick_xml::events::Event::Empty(_)
            | quick_xml::events::Event::End(_) => result.extend(compact_tag(&s[start..end])),
            _ => result.extend_from_slice(&s.as_bytes()[start..end]),
        }
    }
    Ok(result)
}
fn compact_tag(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 1 < bytes.len() && !matches!(bytes[i + 1], b'!' | b'?') {
            out.push(b'<');
            i += 1;
            let mut quote = 0;
            while i < bytes.len() {
                let b = bytes[i];
                if quote != 0 {
                    out.push(b);
                    if b == quote {
                        quote = 0;
                    }
                    i += 1;
                } else if b == b'\'' || b == b'"' {
                    quote = b;
                    out.push(b);
                    i += 1;
                } else if b.is_ascii_whitespace() {
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if !bytes
                        .get(i)
                        .is_some_and(|b| matches!(b, b'=' | b'>' | b'/'))
                        && out.last() != Some(&b'=')
                    {
                        out.push(b' ');
                    }
                } else {
                    out.push(b);
                    i += 1;
                    if b == b'>' {
                        break;
                    }
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}
impl Engine<'_> {
    fn read(&mut self, r: impl Read) -> Result<Vec<u8>> {
        let mut v = Vec::new();
        r.take(self.remaining.saturating_add(1))
            .read_to_end(&mut v)?;
        if v.len() as u64 > self.remaining {
            self.remaining = 0;
            bail!("decompression budget exceeded");
        }
        self.remaining -= v.len() as u64;
        Ok(v)
    }
    fn process(&mut self, data: &[u8], name: &str, format: &str, depth: usize) -> Result<Vec<u8>> {
        guard::run(|| {
            if asar::sidecar(name) {
                if self.args.verbose {
                    self.stats.push(Stat {
                        name: name.into(),
                        before: data.len(),
                        after: data.len(),
                        elapsed_ms: 0.0,
                        depth,
                        stored: None,
                        note: "ASAR sidecar bytes preserved".into(),
                    });
                }
                return Ok(data.to_vec());
            }
            let result = self.process_unchecked(data, name, format, depth)?;
            if self.args.check && depth == 0 {
                let timer = Instant::now();
                let mut budget = self.args.max_bytes;
                let checked = if formats::canonical(format) == "jpeg"
                    && result == data
                    && media::jpeg_exceeds_budget(data, budget)
                {
                    Ok("check skipped: unchanged JPEG exceeds --max-bytes for coefficient decoding")
                } else {
                    check::validate_with_retained(&result, name, format, 0, &mut budget, self.args, &self.retained)
                        .map(|known| {
                            if self.retained.skipped() > 0 {
                                "check passed for container and other supported entries; preserved entries skipped"
                            } else if known {
                                "check passed (parse/integrity, supported formats only)"
                            } else {
                                "check skipped: unsupported format"
                            }
                        })
                        .with_context(|| format!("--check failed for {name}; original preserved"))
                };
                match checked {
                    Ok(note) => {
                        if let Some(stat) = self.stats.last_mut() {
                            stat.elapsed_ms += timer.elapsed().as_secs_f64() * 1000.0;
                            if !stat.note.is_empty() {
                                stat.note.push_str("; ");
                            }
                            stat.note.push_str(note);
                        }
                    }
                    Err(e) => {
                        self.rollback(0, "output check failed");
                        return Err(e);
                    }
                }
            }
            Ok(result)
        })
    }
    fn process_unchecked(
        &mut self,
        data: &[u8],
        name: &str,
        format: &str,
        depth: usize,
    ) -> Result<Vec<u8>> {
        guard::run(|| {
            if !text::supported(formats::canonical(format), self.args.minify_code)
                && !(self.args.embedded_images && embedded::eligible(formats::canonical(format)))
            {
                return self.process_inner(data, name, format, depth);
            }
            let decoded = text::Text::decode(data, self.args.encoding.as_deref())?;
            let start = self.stats.len();
            let source = if self.args.embedded_images {
                embedded::optimize(self, &decoded.value, name, depth)?
            } else {
                decoded.value.as_bytes().to_vec()
            };
            let optimized = self.process_inner(&source, name, format, depth)?;
            if let Some(stat) = self.stats[start..].last_mut() {
                stat.before = data.len();
                stat.after = data.len();
            }
            let candidate = decoded.encode(&optimized)?;
            let out = if candidate.len() < data.len() || depth > 0 && candidate.len() == data.len()
            {
                candidate
            } else {
                data.to_vec()
            };
            if out == data {
                self.rollback(start, "original text representation retained");
            }
            if let Some(stat) = self.stats[start..].last_mut() {
                stat.before = data.len();
                stat.after = out.len();
            }
            Ok(out)
        })
    }
    fn process_inner(
        &mut self,
        data: &[u8],
        name: &str,
        format: &str,
        depth: usize,
    ) -> Result<Vec<u8>> {
        let start = Instant::now();
        let stat_start = self.stats.len();
        let kind = formats::canonical(format);
        let candidate = match kind {
            "json" => json_min(std::str::from_utf8(data)?)?,
            "jsonl" => formats::json_lines(std::str::from_utf8(data)?)?,
            "json5" => formats::json5_min(std::str::from_utf8(data)?)?,
            "jsonc" => formats::jsonc(std::str::from_utf8(data)?)?,
            "xml" => {
                let s = drawio::optimize(self, std::str::from_utf8(data)?, name, depth)?;
                let compact = xml_min(std::str::from_utf8(&s)?)?;
                if matches!(format, "svg") {
                    match media::svg(&compact) {
                        Ok(optimized) => optimized,
                        Err(err) => {
                            if self.args.verbose {
                                eprintln!("{name}: SVG candidate skipped: {err:#}");
                            }
                            compact
                        }
                    }
                } else {
                    compact
                }
            }
            "toml" => formats::toml_min(std::str::from_utf8(data)?)?,
            "csv" | "tsv" => formats::csv_min(data, if kind == "csv" { b',' } else { b'\t' })?,
            "js" | "module" if self.args.minify_code => formats::js_min(data, kind == "module")?,
            "css" if self.args.minify_code => formats::css_min(std::str::from_utf8(data)?)?,
            "html" if self.args.minify_code => minify_html::minify(
                data,
                &minify_html::Cfg {
                    keep_comments: true,
                    keep_closing_tags: true,
                    keep_html_and_head_opening_tags: true,
                    keep_input_type_text_attr: true,
                    keep_ssi_comments: true,
                    preserve_brace_template_syntax: true,
                    preserve_chevron_percent_template_syntax: true,
                    ..Default::default()
                },
            ),
            "asar" if depth < self.args.max_depth => asar::optimize(self, data, name, depth)?,
            "zip" if depth < self.args.max_depth => self.zip(data, name, depth)?,
            "tar" if depth < self.args.max_depth => self.tar(data, name, depth)?,
            "gz" | "tgz" | "svgz" | "bz2" | "tbz2" | "xz" | "txz" | "zst" | "tzst" | "br"
                if depth < self.args.max_depth =>
            {
                self.compressed(data, name, kind, depth)?
            }
            "7z" if depth < self.args.max_depth => self.seven(data, name, depth)?,
            "pdf" if self.args.pdf => compression::pdf(self, data)?,
            "png" => self.png(data)?,
            "jpeg" => media::jpeg(data, self.remaining)?,
            "gif" => media::gif(data, &mut self.remaining, true)?,
            "bash" | "posix" | "lua" if self.args.minify_code => source_code::compact(kind, data)?,
            _ => data.to_vec(),
        };
        let out = if candidate.len() < data.len() || depth > 0 && candidate.len() == data.len() {
            candidate
        } else {
            data.to_vec()
        };
        if out == data {
            self.rollback(stat_start, "parent archive candidate not smaller");
        }
        if self.args.verbose {
            let note = match kind {
                "7z" => "archive total; member stored sizes unavailable for solid blocks",
                "asar" | "tar" | "zip" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "txz" | "zst"
                | "tzst" | "br" | "svgz" => {
                    "archive total includes compression and container headers"
                }
                "js" | "module" | "css" | "html" | "bash" | "posix" | "lua"
                    if !self.args.minify_code =>
                {
                    "skipped: enable --minify-code"
                }
                "pdf" if !self.args.pdf => "skipped: enable --pdf (experimental)",

                _ => "",
            };
            self.stats.push(Stat {
                name: name.into(),
                before: data.len(),
                after: out.len(),
                elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                depth,
                stored: None,
                note: note.into(),
            });
        }
        Ok(out)
    }
    fn zip(&mut self, data: &[u8], name: &str, depth: usize) -> Result<Vec<u8>> {
        let mut src = zip::ZipArchive::new(Cursor::new(data))?;
        // Some archives contain an empty end record after other data.
        // Its inferred prefix would be lost if we repacked the resulting archive.
        if src.is_empty() && src.offset() != 0 {
            bail!(
                "ZIP contains an empty central directory after existing data; original preserved"
            );
        }
        if src.has_duplicate_names() {
            bail!("ZIP contains duplicate entry names; original preserved");
        }
        if src.offset() != 0 {
            if self.args.verbose {
                eprintln!("{name}: ZIP with a prepended data segment preserved");
            }
            return Ok(data.to_vec());
        }
        for n in src.file_names() {
            let n = n?.to_ascii_lowercase();
            if n.starts_with("_xmlsignatures/")
                || n.starts_with("_codesignature/")
                || n.ends_with("appxsignature.p7x")
                || n.starts_with("meta-inf/")
                    && [".sf", ".rsa", ".dsa", ".ec"]
                        .iter()
                        .any(|s| n.ends_with(s))
            {
                if self.args.verbose {
                    eprintln!("{name}: signed container preserved");
                }
                return Ok(data.to_vec());
            }
        }
        let mut dst = zip::ZipWriter::new(Cursor::new(Vec::new()));
        dst.set_raw_comment(src.comment().into())?;
        for i in 0..src.len() {
            let member_start = Instant::now();
            let mut f = src.by_index(i)?;
            let n = f.name()?.into_owned();
            let stored_before = f.compressed_size();
            if n == "mimetype"
                || f.is_dir()
                || f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
            {
                dst.raw_copy_file(f)?;
                continue;
            }
            let v = self.read(&mut f)?;
            let stat_start = self.stats.len();
            let Some(optimized) = self.try_member(&v, &format!("{name}!{n}"), &ext(&n), depth + 1)
            else {
                drop(f);
                dst.raw_copy_file(src.by_index_raw(i)?)?;
                continue;
            };
            // With Zopfli, first stage uncompressed data to obtain its ZIP metadata.
            let (method, level) = if self.args.zopfli {
                (zip::CompressionMethod::Stored, None)
            } else {
                (zip::CompressionMethod::Deflated, Some(9))
            };
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(method)
                .compression_level(level)
                .last_modified_time(f.last_modified().unwrap_or_default())
                .unix_permissions(f.unix_mode().unwrap_or(0o644))
                .large_file(optimized.len() as u64 > u32::MAX as u64);
            drop(f);
            // Stage each entry so we can measure real compressed bytes and retain
            // the original method/payload if recompression would increase it.
            let mut one = zip::ZipWriter::new(Cursor::new(Vec::new()));
            one.start_file(&n, options)?;
            one.write_all(&optimized)?;
            let bytes = one.finish()?.into_inner();
            let bytes = if self.args.zopfli {
                compression::zip_entry(self, &optimized, bytes)?
            } else {
                bytes
            };
            let mut one = zip::ZipArchive::new(Cursor::new(bytes))?;
            let stored_candidate = one.by_index(0)?.compressed_size();
            let accept = stored_candidate < stored_before
                || stored_candidate == stored_before && optimized.len() < v.len();
            let stored_after = if accept {
                dst.raw_copy_file(one.by_index(0)?)?;
                stored_candidate
            } else {
                self.rollback(stat_start, "entry recompression not smaller");
                dst.raw_copy_file(src.by_index(i)?)?;
                stored_before
            };
            if self.args.verbose {
                if let Some(stat) = self.stats[stat_start..].last_mut() {
                    stat.stored = Some((stored_before, stored_after));
                    stat.elapsed_ms = member_start.elapsed().as_secs_f64() * 1000.0;
                }
            }
        }
        let candidate = dst.finish()?.into_inner();
        let rebuilt = zip::ZipArchive::new(Cursor::new(&candidate))?;
        if rebuilt.len() != src.len() {
            bail!("ZIP entry count changed during repacking; original preserved");
        }
        Ok(candidate)
    }
    fn compressed(&mut self, data: &[u8], name: &str, kind: &str, depth: usize) -> Result<Vec<u8>> {
        let inner = match kind {
            "gz" | "tgz" | "svgz" => self.read(flate2::read::MultiGzDecoder::new(data))?,
            "bz2" | "tbz2" => self.read(bzip2::read::MultiBzDecoder::new(data))?,
            "xz" | "txz" => self.read(xz2::read::XzDecoder::new_multi_decoder(data))?,
            "zst" | "tzst" => self.read(zstd::stream::read::Decoder::new(data)?)?,
            "br" => self.read(brotli::Decompressor::new(data, 4096))?,
            _ => unreachable!(),
        };
        let leaf = name.rsplit('!').next().unwrap_or(name);
        let stem = Path::new(formats::format_name(leaf))
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let child = match kind {
            "tgz" | "tbz2" | "txz" | "tzst" => "tar".into(),
            "svgz" => "svg".into(),
            _ => ext(&stem),
        };
        let inner_name = match kind {
            "svgz" => format!("{stem}.svg"),
            "tgz" | "tbz2" | "txz" | "tzst" => format!("{stem}.tar"),
            _ => stem.into_owned(),
        };
        let v = self.member(&inner, &format!("{name}!{inner_name}"), &child, depth + 1);
        Ok(match kind {
            "gz" | "tgz" | "svgz" => {
                if self.args.zopfli {
                    return compression::encode(self, &v, zopfli::Format::Gzip);
                }
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(9));
                e.write_all(&v)?;
                e.finish()?
            }
            "bz2" | "tbz2" => {
                let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::best());
                e.write_all(&v)?;
                e.finish()?
            }
            "xz" | "txz" => {
                let mut e = xz2::write::XzEncoder::new(Vec::new(), 9);
                e.write_all(&v)?;
                e.finish()?
            }
            "zst" | "tzst" => zstd::stream::encode_all(Cursor::new(v), 19)?,
            "br" => {
                let mut out = Vec::new();
                {
                    let mut e = brotli::CompressorWriter::new(&mut out, 4096, 11, 22);
                    e.write_all(&v)?;
                }
                out
            }
            _ => unreachable!(),
        })
    }
    fn member(&mut self, v: &[u8], name: &str, format: &str, depth: usize) -> Vec<u8> {
        self.try_member(v, name, format, depth)
            .unwrap_or_else(|| v.to_vec())
    }

    fn try_member(&mut self, v: &[u8], name: &str, format: &str, depth: usize) -> Option<Vec<u8>> {
        let timer = Instant::now();
        let start = self.stats.len();
        let kind = formats::canonical(format);
        let mut result = self.process(v, name, format, depth);
        if self.args.check && text::supported(kind, true) {
            result = result.and_then(|candidate| {
                let mut budget = self.args.max_bytes;
                guard::run(|| {
                    check::validate(&candidate, name, format, depth, &mut budget, self.args)
                })?;
                Ok(candidate)
            });
        }
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                self.rollback(start, "member processing failed");
                if self.args.check
                    && (text::supported(kind, true)
                        || matches!(kind, "png" | "jpeg" | "gif" | "pdf"))
                {
                    self.retained.record(v, kind);
                }
                eprintln!("{name}: preserved: {e:#}");
                if self.args.verbose {
                    self.stats.push(Stat {
                        name: name.into(),
                        before: v.len(),
                        after: v.len(),
                        elapsed_ms: timer.elapsed().as_secs_f64() * 1000.0,
                        depth,
                        stored: None,
                        note: format!("preserved after error: {e}"),
                    });
                }
                None
            }
        }
    }
    fn tar(&mut self, data: &[u8], name: &str, depth: usize) -> Result<Vec<u8>> {
        let mut src = tar::Archive::new(data);
        let mut dst = tar::Builder::new(Vec::new());
        for entry in src.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let mut header = entry.header().clone();
            let v = self.read(&mut entry)?;
            let v = if header.entry_type().is_file() {
                self.member(
                    &v,
                    &format!("{name}!{}", path.display()),
                    &ext(&path.to_string_lossy()),
                    depth + 1,
                )
            } else {
                v
            };
            header.set_size(v.len() as u64);
            header.set_cksum();
            dst.append(&header, Cursor::new(v))?;
        }
        dst.finish()?;
        Ok(dst.into_inner()?)
    }
    fn seven(&mut self, data: &[u8], name: &str, depth: usize) -> Result<Vec<u8>> {
        let mut src =
            sevenz_rust2::ArchiveReader::new(Cursor::new(data), sevenz_rust2::Password::empty())?;
        src.set_thread_count(1);
        let mut dst = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new()))?;
        src.for_each_entries(|entry, reader| {
            let v = self
                .read(reader)
                .map_err(|e| sevenz_rust2::Error::Other(e.to_string().into()))?;
            let v = if entry.is_directory {
                v
            } else {
                self.member(
                    &v,
                    &format!("{name}!{}", entry.name),
                    &ext(&entry.name),
                    depth + 1,
                )
            };
            let mut e = sevenz_rust2::ArchiveEntry::new();
            e.name = entry.name.clone();
            e.is_directory = entry.is_directory;
            e.is_anti_item = entry.is_anti_item;
            e.has_creation_date = entry.has_creation_date;
            e.creation_date = entry.creation_date;
            e.has_last_modified_date = entry.has_last_modified_date;
            e.last_modified_date = entry.last_modified_date;
            e.has_access_date = entry.has_access_date;
            e.access_date = entry.access_date;
            e.has_windows_attributes = entry.has_windows_attributes;
            e.windows_attributes = entry.windows_attributes;
            if e.is_directory {
                dst.push_archive_entry(e, None::<Cursor<Vec<u8>>>)?;
            } else {
                dst.push_archive_entry(e, Some(Cursor::new(v)))?;
            }
            Ok(true)
        })?;
        Ok(dst.finish()?.into_inner())
    }
    fn png(&self, data: &[u8]) -> Result<Vec<u8>> {
        let mut options = oxipng::Options::from_preset(self.args.png_level);
        options.strip = oxipng::StripChunks::None;
        options.optimize_alpha = false;
        options.scale_16 = false;
        options.max_decompressed_size = Some(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        if self.args.zopfli {
            // Preserve the preset's filter set, but rank it with libdeflate before
            // running Zopfli. Presets 5 and 6 otherwise run Zopfli on every filter.
            options.fast_evaluation = !self.args.png_zopfli_all_filters;
            options.deflater = oxipng::Deflater::Zopfli(compression::zopfli_options(self));
        }
        Ok(oxipng::optimize_from_memory(data, &options)?)
    }
}
fn collect_files(
    path: &Path,
    recursive: bool,
    explicit: bool,
    out: &mut Vec<PathBuf>,
    seen: &mut std::collections::HashSet<PathBuf>,
    verbose: bool,
) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        if explicit {
            bail!("symlink inputs are not followed");
        }
        if verbose {
            eprintln!("{}: skipped symlink", path.display());
        }
        return Ok(());
    }
    if meta.is_file() {
        let n = path.file_name().unwrap_or_default().to_string_lossy();
        if !explicit && (n.contains(".min.") || n.ends_with(".min")) {
            if verbose {
                eprintln!("{}: skipped generated output", path.display());
            }
            return Ok(());
        }
        let canonical = fs::canonicalize(path)?;
        if seen.insert(canonical) {
            out.push(path.into());
        }
        return Ok(());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    let mut children = fs::read_dir(path)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    children.sort();
    let mut errors = Vec::new();
    for child in children {
        match fs::symlink_metadata(&child) {
            Ok(m) if m.is_dir() && !recursive => continue,
            Err(e) => {
                errors.push(format!("{}: {e}", child.display()));
                continue;
            }
            _ => {}
        }
        if let Err(e) = collect_files(&child, recursive, false, out, seen, verbose) {
            errors.push(format!("{}: {e:#}", child.display()));
        }
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("; "));
    }
    Ok(())
}
fn output_path(path: &Path) -> PathBuf {
    let leaf = path.file_name().unwrap_or_default().to_string_lossy();
    let logical_name = Path::new(formats::format_name(&leaf));
    let stem = logical_name
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    path.with_file_name(format!("{stem}.min{}", &leaf[stem.len()..]))
}

fn output_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn process_file(args: &Args, path: &Path) -> (u128, u128, bool) {
    let input_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut output_size = input_size;
    let mut engine = Engine {
        args,
        remaining: args.max_bytes,
        stats: Vec::new(),
        retained: Default::default(),
    };
    let result = (|| -> Result<()> {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            bail!("input must be a regular file (not a symlink)");
        }
        if asar::sidecar(&path.to_string_lossy()) {
            if args.verbose {
                eprintln!(
                    "{}: content {} -> {} bytes; ASAR sidecar preserved",
                    path.display(),
                    meta.len(),
                    meta.len()
                );
            }
            return Ok(());
        }
        if meta.len() > args.max_bytes {
            bail!("input exceeds --max-bytes");
        }
        let data = fs::read(path)?;
        let name = path.to_string_lossy();
        let format = args
            .format
            .clone()
            .unwrap_or_else(|| ext(&name))
            .to_lowercase();
        if args.verbose {
            eprintln!("{name}: processing");
        }
        let v = engine.process(&data, &name, &format, 0)?;
        if v == data {
            if args.verbose {
                eprintln!("{}: unchanged; no output written", path.display());
            }
            return Ok(());
        }
        let output = if args.force {
            path.to_owned()
        } else {
            output_path(path)
        };
        let parent = output_parent(&output);
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(&v)?;
        tmp.as_file().set_permissions(meta.permissions())?;
        if args.force {
            tmp.persist(&output)?;
        } else {
            tmp.persist_noclobber(&output)?;
        }
        output_size = v.len() as u64;
        eprintln!("{}", output.display());
        Ok(())
    })();
    if result.is_err() {
        engine.rollback(0, "input not written due to error");
    }
    engine.report();
    let failed = result.is_err();
    if let Err(e) = result {
        eprintln!("{}: {e:#}", path.display());
    }
    (input_size as u128, output_size as u128, failed)
}

fn run() -> Result<()> {
    let args = Args::parse_from(compression::arguments());
    if args.formats {
        println!("{}", formats::LIST);
        return Ok(());
    }
    let mut pool = rayon::ThreadPoolBuilder::new();
    if let Some(jobs) = args.jobs {
        pool = pool.num_threads(jobs.get());
    }
    let pool = pool.build().context("creating worker pool")?;
    if let Some(s) = &args.text {
        let mut engine = Engine {
            args: &args,
            remaining: args.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let v = pool.install(|| {
            engine.process(
                s.as_bytes(),
                "<text>",
                &args.format.as_deref().unwrap().to_lowercase(),
                0,
            )
        })?;
        std::io::stdout().write_all(&v)?;
        engine.report();
        compression::summary(s.len() as u128, v.len() as u128);
        return Ok(());
    }
    let mut failed = false;
    let mut files = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for input in &args.files {
        if let Err(e) = collect_files(input, true, true, &mut files, &mut seen, args.verbose) {
            eprintln!("{}: {e:#}", input.display());
            failed = true;
        }
    }
    // Snapshot and de-duplicate all paths before writing any result.
    let process = |path: &PathBuf| process_file(&args, path);
    let sum = |(a, b, failed), (c, d, other_failed)| (a + c, b + d, failed || other_failed);
    let (total_before, total_after, file_failed) = pool.install(|| {
        // Keep the original write order if generated names can collide.
        let mut outputs = std::collections::HashSet::new();
        let independent = args.force
            || files.iter().all(|path| {
                let output = output_path(path);
                fs::canonicalize(output_parent(&output)).is_ok_and(|parent| {
                    let key = parent.join(output.file_name().unwrap_or_default());
                    // Windows paths are generally case-insensitive.
                    if cfg!(windows) {
                        outputs.insert(PathBuf::from(key.to_string_lossy().to_lowercase()))
                    } else {
                        outputs.insert(key)
                    }
                })
            });
        if independent && rayon::current_num_threads() > 1 {
            files.par_iter().map(process).reduce(|| (0, 0, false), sum)
        } else {
            files.iter().map(process).fold((0, 0, false), sum)
        }
    });
    failed |= file_failed;
    compression::summary(total_before, total_after);
    if failed {
        bail!("one or more inputs failed");
    }
    Ok(())
}
fn main() {
    guard::install_hook();
    if let Err(e) = run().context("MinifyAll") {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_preserves_lexemes() {
        assert_eq!(
            json_min("{ \"n\": 1e999, \"n\": -0, \"s\": \" a \\\" b \" }").unwrap(),
            br#"{"n":1e999,"n":-0,"s":" a \" b "}"#
        );
    }
    #[test]
    fn xml_preserves_text() {
        assert_eq!(
            xml_min("<a   x = 'a  b'>  text <b/> </a>").unwrap(),
            b"<a x='a  b'>  text <b/> </a>"
        );
    }
    #[test]
    fn invalid_json() {
        assert!(json_min("{oops}").is_err());
    }
    fn args() -> Args {
        Args::parse_from(["MinifyAll", "dummy.json"])
    }
    #[test]
    fn recursive_zip_and_tar() {
        let a = args();
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let json = format!("{{{}\"x\": 1}}", " ".repeat(4096)).into_bytes();
        let mut t = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_path("data.json").unwrap();
        h.set_size(json.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        t.append(&h, &json[..]).unwrap();
        let t = t.into_inner().unwrap();
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file(
            "inside.tar",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        z.write_all(&t).unwrap();
        let z = z.finish().unwrap().into_inner();
        let out = e.process(&z, "test.zip", "zip", 0).unwrap();
        let mut z = zip::ZipArchive::new(Cursor::new(out)).unwrap();
        let mut inner = Vec::new();
        z.by_index(0).unwrap().read_to_end(&mut inner).unwrap();
        let mut t = tar::Archive::new(&inner[..]);
        let mut v = Vec::new();
        t.entries()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .read_to_end(&mut v)
            .unwrap();
        assert_eq!(v, br#"{"x":1}"#);
    }
    #[test]
    fn seven_roundtrip() {
        let a = args();
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let mut z = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        let mut entry = sevenz_rust2::ArchiveEntry::new();
        entry.name = "data.json".into();
        z.push_archive_entry(entry, Some(Cursor::new(b"{  \"x\": 1 }")))
            .unwrap();
        let data = z.finish().unwrap().into_inner();
        let out = e.seven(&data, "test.7z", 0).unwrap();
        let mut z =
            sevenz_rust2::ArchiveReader::new(Cursor::new(&out), sevenz_rust2::Password::empty())
                .unwrap();
        z.for_each_entries(|_, r| {
            let mut v = Vec::new();
            r.read_to_end(&mut v)?;
            assert_eq!(v, br#"{"x":1}"#);
            Ok(true)
        })
        .unwrap();
    }
    #[test]
    fn xml_cdata_untouched() {
        let s = "<a><![CDATA[<b   c='d'>]]><!-- <b  > --></a>";
        assert_eq!(xml_min(s).unwrap(), s.as_bytes());
    }
    #[test]
    fn budget_guard() {
        let a = args();
        let mut e = Engine {
            args: &a,
            remaining: 2,
            stats: Vec::new(),
            retained: Default::default(),
        };
        assert!(e.read(&b"abcd"[..]).is_err());
    }
    #[test]
    fn zip_reports_storage_savings_without_content_change() {
        let a = Args::parse_from(["MinifyAll", "dummy.zip", "-v"]);
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let data = vec![b'x'; 4096];
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file(
            "data.bin",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        z.write_all(&data).unwrap();
        let before = z.finish().unwrap().into_inner();
        let out = e.process(&before, "test.zip", "zip", 0).unwrap();
        assert!(out.len() < before.len());
        let stat = e
            .stats
            .iter()
            .find(|s| s.name.ends_with("!data.bin"))
            .unwrap();
        assert_eq!(stat.before, stat.after);
        let (old, new) = stat.stored.unwrap();
        assert_eq!(old, 4096);
        assert!(new < old);
        let mut z = zip::ZipArchive::new(Cursor::new(out)).unwrap();
        let mut restored = Vec::new();
        z.by_index(0).unwrap().read_to_end(&mut restored).unwrap();
        assert_eq!(restored, data);
    }
    #[test]
    fn retained_parent_rolls_back_child_statistics() {
        let a = Args::parse_from(["MinifyAll", "dummy.tar", "-v"]);
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let json = b"{ \"x\": 1 }";
        let mut t = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_path("data.json").unwrap();
        h.set_size(json.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        t.append(&h, &json[..]).unwrap();
        let data = t.into_inner().unwrap();
        let out = e.process(&data, "test.tar", "tar", 0).unwrap();
        assert_eq!(out, data);
        assert!(e.stats.iter().all(|s| s.before == s.after));
        assert!(e.stats[0].note.contains("retained"));
    }
    #[test]
    fn new_compression_formats_and_nested_gzip() {
        let a = args();
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let input = b"{ \"value\": 1 }";
        for kind in ["gz", "bz2", "xz", "zst", "br"] {
            let data = match kind {
                "gz" => {
                    let mut w =
                        flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                    w.write_all(input).unwrap();
                    w.finish().unwrap()
                }
                "bz2" => {
                    let mut w =
                        bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
                    w.write_all(input).unwrap();
                    w.finish().unwrap()
                }
                "xz" => {
                    let mut w = xz2::write::XzEncoder::new(Vec::new(), 1);
                    w.write_all(input).unwrap();
                    w.finish().unwrap()
                }
                "zst" => zstd::stream::encode_all(&input[..], 1).unwrap(),
                "br" => {
                    let mut v = Vec::new();
                    {
                        let mut w = brotli::CompressorWriter::new(&mut v, 4096, 1, 22);
                        w.write_all(input).unwrap();
                    }
                    v
                }
                _ => unreachable!(),
            };
            let out = e
                .compressed(&data, &format!("data.json.{kind}"), kind, 0)
                .unwrap();
            let decoded = match kind {
                "gz" => e.read(flate2::read::GzDecoder::new(&out[..])),
                "bz2" => e.read(bzip2::read::BzDecoder::new(&out[..])),
                "xz" => e.read(xz2::read::XzDecoder::new(&out[..])),
                "zst" => e.read(zstd::stream::read::Decoder::new(&out[..]).unwrap()),
                "br" => e.read(brotli::Decompressor::new(&out[..], 4096)),
                _ => unreachable!(),
            }
            .unwrap();
            assert_eq!(decoded, br#"{"value":1}"#, "{kind}");
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(input).unwrap();
        let once = gz.finish().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&once).unwrap();
        let twice = gz.finish().unwrap();
        let out = e.compressed(&twice, "data.json.gz.gz", "gz", 0).unwrap();
        let once = e.read(flate2::read::GzDecoder::new(&out[..])).unwrap();
        let plain = e.read(flate2::read::GzDecoder::new(&once[..])).unwrap();
        assert_eq!(plain, br#"{"value":1}"#);
    }
    pub(super) fn png_fixture() -> (Vec<u8>, Vec<u8>) {
        let mut rgba = Vec::new();
        for y in 0..32 {
            for x in 0..32 {
                rgba.extend_from_slice(&[
                    (x % 4 * 60) as u8,
                    (y % 4 * 60) as u8,
                    17,
                    if x % 3 == 0 { 0 } else { 180 },
                ]);
            }
        }
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 32, 32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            encoder
                .add_text_chunk("Note".into(), "Keep exactly".into())
                .unwrap();
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&rgba).unwrap();
        }
        (bytes, rgba)
    }
    fn decode_png(data: &[u8]) -> Vec<u8> {
        let mut decoder = png::Decoder::new(Cursor::new(data));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().unwrap();
        assert!(reader
            .info()
            .uncompressed_latin1_text
            .iter()
            .any(|t| t.keyword == "Note" && t.text == "Keep exactly"));
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        pixels.truncate(info.buffer_size());
        pixels
    }
    #[test]
    fn embedded_oxipng_preserves_pixels_and_metadata() {
        let (data, rgba) = png_fixture();
        for flags in [
            vec!["MinifyAll", "file.png", "--png-level", "0", "--check"],
            vec!["MinifyAll", "file.png", "--png-level", "4", "--check"],
            vec!["MinifyAll", "file.png", "--png-level", "6", "--check"],
            vec![
                "MinifyAll",
                "file.png",
                "--check",
                "-z",
                "--zopfli-iterations",
                "1",
                "--zopfli-iterations-without-improvement",
                "1",
            ],
            vec![
                "MinifyAll",
                "file.png",
                "--png-level",
                "6",
                "--check",
                "-z",
                "--zopfli-iterations",
                "1",
                "--png-zopfli-all-filters",
            ],
        ] {
            let a = Args::parse_from(flags);
            let mut e = Engine {
                args: &a,
                remaining: a.max_bytes,
                stats: Vec::new(),
                retained: Default::default(),
            };
            let out = e.process(&data, "file.png", "png", 0).unwrap();
            assert!(out.len() <= data.len());
            assert_eq!(decode_png(&out), rgba);
        }
    }
    #[test]
    fn embedded_oxipng_nested_zip_and_limit() {
        let (data, rgba) = png_fixture();
        let a = args();
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file(
            "picture.png",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        z.write_all(&data).unwrap();
        let input = z.finish().unwrap().into_inner();
        let out = e.process(&input, "input.zip", "zip", 0).unwrap();
        let mut z = zip::ZipArchive::new(Cursor::new(out)).unwrap();
        let mut image = Vec::new();
        z.by_index(0).unwrap().read_to_end(&mut image).unwrap();
        assert_eq!(decode_png(&image), rgba);
        e.remaining = 1;
        assert!(e.png(&data).is_err());
        assert!(e.png(b"invalid PNG").is_err());
    }
}
