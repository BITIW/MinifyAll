use anyhow::{bail, Result};

pub const LIST: &str = "Text: json, jsonl/ndjson/jsonlines, jsonc, json5, geojson, ipynb, map,\n  gltf, webmanifest, jsonld, har, avsc/avpr, mcmeta;\n  XML: xml, drawio, svg (including editable drawio content), xsd, xsl/xslt, wsdl, rss/atom, kml/gpx, xhtml,\n  csproj/vbproj/fsproj/vcxproj, props/targets, resx/resw, nuspec, plist(XML),\n  rels/vml/opf/ncx/fb2/dae/gml/musicxml/fodt/fods/fodp, rsd, xlf/xliff;\n  toml, csv, tsv. With --minify-code: js/mjs/cjs, css, html/htm, sh/bash, lua.\nArchives: asar, zip, 7z, tar, gz/tgz/tar.gz/svgz, bz2/tbz/tbz2/tar.bz2,\n  xz/txz/tar.xz, zst/zstd/tzst/tar.zst, br;\n  docx/docm/dotx/dotm, xlsx/xlsm/xltx/xltm, pptx/pptm/potx/potm/ppsx/ppsm,\n  odt/ods/odp/odg/ott/ots/otp, epub, jar/war/ear, xpi, cbz, vsix, nupkg, mxl.\nVSDX/VSDM/VSTX/VSTM: ZIP containers. PDF: experimental --pdf.\nPNG: built-in oxipng --png-level/-o 0..6 (default 4); Zopfli supported with -z/-zi/-ziwi.\nJPEG, GIF and SVG optimizers are built in.\nUnsupported: legacy DOC/XLS/PPT, RAR, YAML, arbitrary TXT, INI,\n  encrypted archives, binary plist.\n--embedded-images enables PNG/SVG data URI Base64/Base32 and bare encoded PNG.\nUnknown formats are preserved; no byte-level guessing for text.";

pub fn format_name(name: &str) -> &str {
    let leaf = name.rsplit('/').next().unwrap_or(name);
    if let Some((base, _)) = leaf.split_once(['?', '#']) {
        let kind = extension_of(base);
        let kind = canonical(&kind);
        if crate::text::supported(kind, true)
            || matches!(
                kind,
                "png"
                    | "jpeg"
                    | "gif"
                    | "pdf"
                    | "asar"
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
            )
        {
            return base;
        }
    }
    leaf
}

pub fn extension(name: &str) -> String {
    extension_of(format_name(name))
}

fn extension_of(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    for (suffix, kind) in [
        (".tar.gz", "tgz"),
        (".tar.bz2", "tbz2"),
        (".tar.xz", "txz"),
        (".tar.zst", "tzst"),
        (".tar.zstd", "tzst"),
    ] {
        if name.ends_with(suffix) {
            return kind.into();
        }
    }
    std::path::Path::new(&name)
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub fn canonical(format: &str) -> &str {
    match format {
        "geojson" | "ipynb" | "map" | "gltf" | "webmanifest" | "jsonld" | "har" | "avsc"
        | "avpr" | "mcmeta" => "json",
        "code-workspace" | "code-snippets" => "jsonc",
        "ndjson" | "jsonlines" => "jsonl",
        "drawio" | "svg" | "xsd" | "xsl" | "xslt" | "wsdl" | "rss" | "atom" | "kml" | "gpx"
        | "xhtml" | "csproj" | "vbproj" | "fsproj" | "vcxproj" | "props" | "targets" | "resx"
        | "nuspec" | "plist" | "resw" | "rels" | "vml" | "opf" | "ncx" | "fb2" | "dae" | "gml"
        | "musicxml" | "fodt" | "fods" | "fodp" | "rsd" | "xlf" | "xliff" => "xml",
        "vsdx" | "vsdm" | "vstx" | "vstm" | "docx" | "docm" | "dotx" | "dotm" | "xlsx" | "xlsm"
        | "xltx" | "xltm" | "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" | "odt" | "ods"
        | "odp" | "odg" | "ott" | "ots" | "otp" | "epub" | "jar" | "war" | "ear" | "xpi"
        | "cbz" | "vsix" | "nupkg" | "mxl" => "zip",
        "jpg" | "jpe" => "jpeg",
        "sh" => "posix",
        "mjs" => "module",
        "cjs" => "js",
        "htm" => "html",
        "tbz" => "tbz2",
        "zstd" => "zst",
        other => other,
    }
}

/// JSONC scanner: comments and strings retain their exact bytes. Only structural
/// whitespace is removed. Validate a comment-free copy as strict JSON.
pub fn jsonc(s: &str) -> Result<Vec<u8>> {
    commented_json(s, false)
}
pub fn json5_min(s: &str) -> Result<Vec<u8>> {
    commented_json(s, true)
}
fn commented_json(s: &str, five: bool) -> Result<Vec<u8>> {
    let b = s.as_bytes();
    let mut result = Vec::new();
    let mut validate = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'"' || five && b[i] == b'\'' {
            let quote = b[i];
            let start = i;
            i += 1;
            loop {
                if i >= b.len() {
                    bail!("unterminated JSONC string");
                }
                if b[i] == b'\\' {
                    i += 2;
                } else if b[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            result.extend_from_slice(&b[start..i]);
            validate.extend_from_slice(&b[start..i]);
        } else if b[i..].starts_with(b"//") {
            let start = i;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            result.extend_from_slice(&b[start..i]);
            result.push(b'\n');
            validate.push(b' ');
            if i < b.len() {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            let start = i;
            i += 2;
            while i + 1 < b.len() && &b[i..i + 2] != b"*/" {
                i += 1;
            }
            if i + 1 >= b.len() {
                bail!("unterminated JSONC comment");
            }
            i += 2;
            result.extend_from_slice(&b[start..i]);
            validate.push(b' ');
        } else {
            validate.push(b[i]);
            if !b[i].is_ascii_whitespace() {
                result.push(b[i]);
            }
            i += 1;
        }
    }
    if five {
        let _: serde_json::Value = json5::from_str(s)?;
        let _: serde_json::Value = json5::from_str(std::str::from_utf8(&result)?)?;
    } else {
        let mut clean = Vec::new();
        let mut i = 0;
        let mut string = false;
        let mut escape = false;
        while i < validate.len() {
            let b = validate[i];
            if string {
                clean.push(b);
                if escape {
                    escape = false;
                } else if b == b'\\' {
                    escape = true;
                } else if b == b'"' {
                    string = false;
                }
            } else if b == b'"' {
                string = true;
                clean.push(b);
            } else if b == b','
                && validate[i + 1..]
                    .iter()
                    .copied()
                    .find(|b| !b.is_ascii_whitespace())
                    .is_some_and(|b| b == b'}' || b == b']')
            {
            } else {
                clean.push(b);
            }
            i += 1;
        }
        let _: serde_json::Value = serde_json::from_slice(&clean)?;
    }
    Ok(result)
}

pub fn json_lines(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for line in s.split_inclusive('\n') {
        let (body, end) = if let Some(body) = line.strip_suffix("\r\n") {
            (body, "\r\n")
        } else if let Some(body) = line.strip_suffix('\n') {
            (body, "\n")
        } else {
            (line, "")
        };
        if body.trim().is_empty() {
            out.extend_from_slice(body.as_bytes());
        } else {
            out.extend(crate::json_min(body)?);
        }
        out.extend_from_slice(end.as_bytes());
    }
    Ok(out)
}

/// TOML allows horizontal whitespace around punctuation and before keys.
/// Newlines, comments, and all strings remain exact. Multiline strings cause a
/// conservative no-op. Validate after editing to catch lexical interactions.
pub fn toml_min(s: &str) -> Result<Vec<u8>> {
    let _: toml::Value = toml::from_str(s)?;
    if s.contains("\"\"\"") || s.contains("'''") {
        return Ok(s.as_bytes().to_vec());
    }
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line_start = true;
    while i < b.len() {
        if b[i] == b'\'' || b[i] == b'"' {
            let q = b[i];
            let start = i;
            i += 1;
            while i < b.len() {
                if q == b'"' && b[i] == b'\\' {
                    i += 2;
                } else if b[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.extend_from_slice(&b[start..i]);
            line_start = false;
        } else if b[i] == b'#' {
            let start = i;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            out.extend_from_slice(&b[start..i]);
        } else if b[i] == b' ' || b[i] == b'\t' {
            let start = i;
            while i < b.len() && matches!(b[i], b' ' | b'\t') {
                i += 1;
            }
            let prev = out.last().copied();
            let next = b.get(i).copied();
            let punctuation = |c| matches!(c, b'=' | b',' | b'[' | b']' | b'{' | b'}');
            if !line_start
                && !prev.is_some_and(punctuation)
                && !next.is_some_and(|c| punctuation(c) || c == b'\r' || c == b'\n')
                && i < b.len()
            {
                out.extend_from_slice(&b[start..i]);
            }
        } else {
            out.push(b[i]);
            line_start = b[i] == b'\n';
            i += 1;
        }
    }
    let _: toml::Value = toml::from_str(std::str::from_utf8(&out)?)?;
    Ok(out)
}

pub fn csv_min(data: &[u8], delimiter: u8) -> Result<Vec<u8>> {
    // Enforce UTF-8; quoted field contents are never trimmed or reformatted.
    let _ = std::str::from_utf8(data)?;
    let (bom, data) = if data.starts_with(b"\xef\xbb\xbf") {
        (&b"\xef\xbb\xbf"[..], &data[3..])
    } else {
        (&b""[..], data)
    };
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter)
        .from_reader(data);
    let term = if data.windows(2).any(|w| w == b"\r\n") {
        csv::Terminator::CRLF
    } else {
        csv::Terminator::Any(b'\n')
    };
    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter)
        .terminator(term)
        .from_writer(Vec::new());
    for record in reader.byte_records() {
        writer.write_byte_record(&record?)?;
    }
    let mut out = bom.to_vec();
    out.extend(writer.into_inner()?);
    Ok(out)
}

pub fn js_min(data: &[u8], module: bool) -> Result<Vec<u8>> {
    let session = minify_js::Session::new();
    let mut out = Vec::new();
    let mode = if module {
        minify_js::TopLevelMode::Module
    } else {
        minify_js::TopLevelMode::Global
    };
    minify_js::minify(&session, mode, data, &mut out)
        .map_err(|e| anyhow::anyhow!("JS parser: {e:?}"))?;
    Ok(out)
}
pub fn css_min(s: &str) -> Result<Vec<u8>> {
    use lightningcss::{
        stylesheet::{ParserOptions, PrinterOptions, StyleSheet},
        targets::Targets,
    };
    let sheet = StyleSheet::parse(s, ParserOptions::default())
        .map_err(|e| anyhow::anyhow!("CSS parser: {e}"))?;
    let output = sheet
        .to_css(PrinterOptions {
            minify: true,
            targets: Targets::default(),
            ..Default::default()
        })
        .map_err(|e| anyhow::anyhow!("CSS printer: {e}"))?;
    Ok(output.code.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn comments_and_trailing_comma() {
        let input = "{ // keep me\n \"url\": \"https://x//y\", /* retain */ \"n\": 1e999, }";
        let out = jsonc(input).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("// keep me\n"));
        assert!(out.contains("/* retain */"));
        assert!(out.contains("1e999"));
        assert!(out.contains("https://x//y"));
        assert!(out.len() < input.len());
    }
    #[test]
    fn json5_preserves_literals() {
        let input = "{ unquoted : ' value ', /* comment */ hex: 0xFF, n: Infinity, }";
        let out = String::from_utf8(json5_min(input).unwrap()).unwrap();
        assert!(out.contains("' value '"));
        assert!(out.contains("0xFF"));
        assert!(out.contains("Infinity"));
        assert!(out.contains("/* comment */"));
    }
    #[test]
    fn jsonl_records() {
        assert_eq!(
            json_lines("{ \"a\": 1 }\r\n\r\n{ \"b\": 2 }").unwrap(),
            b"{\"a\":1}\r\n\r\n{\"b\":2}"
        );
    }
    #[test]
    fn toml_values_and_comments() {
        let s="  key   =  [ 1, 2, 3 ] # retain this comment\n  text = ' spaces inside ' \n date = 2024-01-01 12:00:00\n table = { a = 1, b = 2 }\n";
        let out = String::from_utf8(toml_min(s).unwrap()).unwrap();
        assert_eq!(
            toml::from_str::<toml::Value>(s).unwrap(),
            toml::from_str::<toml::Value>(&out).unwrap()
        );
        assert!(out.contains("# retain this comment"));
        assert!(out.len() < s.len());
    }
    #[test]
    fn toml_multiline_unchanged() {
        let s = "s = '''\n text  \n'''\n";
        assert_eq!(toml_min(s).unwrap(), s.as_bytes());
    }
    #[test]
    fn csv_records_preserved() {
        let s = b"\"name\",\"text\"\r\n\"a\",\"x,y\"\r\n\"b\",\"line\n break\"\r\n";
        let out = csv_min(s, b',').unwrap();
        let records = |d: &[u8]| {
            csv::ReaderBuilder::new()
                .has_headers(false)
                .from_reader(d)
                .byte_records()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(records(s), records(&out));
        assert!(out.len() < s.len());
    }
    #[test]
    fn csv_bom() {
        let s = b"\xef\xbb\xbf\"a\",\"b\"\n";
        assert_eq!(csv_min(s, b',').unwrap(), b"\xef\xbb\xbfa,b\n");
    }
    #[test]
    fn code_parsers() {
        assert!(
            js_min(b"function f() { return 1 + 2; }", false)
                .unwrap()
                .len()
                < 33
        );
        assert!(css_min("a { color: red; padding: 0px; }").unwrap().len() < 31);
    }
    #[test]
    fn aliases() {
        assert_eq!(canonical(&extension("data.TAR.XZ")), "txz");
        assert_eq!(canonical(&extension("Example.DOCM")), "zip");
        assert_eq!(canonical(&extension("data.GEOJSON")), "json");
        assert_eq!(canonical("rels"), "xml");
        assert_eq!(canonical("mxl"), "zip");
    }
}
