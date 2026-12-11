use crate::Engine;
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
fn unpercent(s: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' {
            let a = *s.get(i + 1).context("truncated drawio URI escape")?;
            let b = *s.get(i + 2).context("truncated drawio URI escape")?;
            out.push(
                hex(a).context("invalid drawio URI escape")? * 16
                    + hex(b).context("invalid drawio URI escape")?,
            );
            i += 3;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    Ok(out)
}
fn percent(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in s {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b);
        } else {
            out.extend_from_slice(format!("%{b:02X}").as_bytes());
        }
    }
    out
}
fn root(s: &str) -> Result<String> {
    let mut r = quick_xml::Reader::from_str(s);
    loop {
        match r.read_event()? {
            quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e) => {
                return Ok(e.local_name().as_ref().to_owned())
            }
            quick_xml::events::Event::Eof => bail!("missing XML root"),
            _ => {}
        }
    }
}
fn unpack(e: &mut Engine<'_>, s: &str) -> Result<(Vec<u8>, bool, bool)> {
    let s = s.trim();
    if s.starts_with('<') {
        return Ok((s.as_bytes().to_vec(), false, false));
    }
    if s.len() as u64 > e.remaining.saturating_mul(2).saturating_add(16) {
        bail!("drawio encoded data exceeds budget");
    }
    let clean = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    let deflated = STANDARD.decode(&clean).context("drawio diagram Base64")?;
    let raw = e.read(flate2::read::DeflateDecoder::new(&deflated[..]))?;
    let uri = !raw.starts_with(b"<");
    let decoded = if uri { unpercent(&raw)? } else { raw };
    Ok((decoded, true, uri))
}
fn diagram(e: &mut Engine<'_>, s: &str, name: &str, depth: usize) -> Result<Vec<u8>> {
    let (raw, compressed, uri) = unpack(e, s)?;
    let text = std::str::from_utf8(&raw)?;
    if root(text)? != "mxGraphModel" {
        bail!("drawio diagram root is not mxGraphModel");
    }
    let mut budget = e.args.max_bytes;
    crate::check::validate(&raw, name, "xml", 0, &mut budget, e.args)?;
    let optimized = e.member(&raw, &format!("{name}!mxGraphModel"), "xml", depth + 1);
    if !compressed {
        return Ok(optimized);
    }
    let payload = if uri { percent(&optimized) } else { optimized };
    let bytes = if e.args.zopfli {
        crate::compression::encode(e, &payload, zopfli::Format::Deflate)?
    } else {
        use std::io::Write;
        let mut w = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(9));
        w.write_all(&payload)?;
        w.finish()?
    };
    Ok(STANDARD.encode(bytes).into_bytes())
}
// A character-data run may be split into Text and GeneralRef events.
fn diagram_text_end(reader: &mut quick_xml::Reader<&[u8]>, source: &str) -> Result<usize> {
    let end = reader.buffer_position() as usize;
    let rest = &source[end..];
    let end = end + rest.find('<').unwrap_or(rest.len());
    while (reader.buffer_position() as usize) < end {
        reader.read_event()?;
    }
    Ok(end)
}
/// Preserve all outer XML bytes except independently smaller diagram payloads.
pub fn optimize(e: &mut Engine<'_>, s: &str, name: &str, depth: usize) -> Result<Vec<u8>> {
    if depth >= e.args.max_depth {
        return Ok(s.as_bytes().to_vec());
    }
    let kind = root(s)?;
    if kind != "mxfile" && kind != "svg" {
        return Ok(s.as_bytes().to_vec());
    }
    let mut reader = quick_xml::Reader::from_str(s);
    let mut edits = Vec::new();
    let mut stack = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        let end = reader.buffer_position() as usize;
        match event {
            quick_xml::events::Event::Start(ref tag) | quick_xml::events::Event::Empty(ref tag) => {
                let local = tag.local_name().as_ref().to_owned();
                if kind == "svg" && local == "svg" {
                    for a in tag.attributes().with_checks(true) {
                        let a = a?;
                        if a.key.as_ref() != "content" {
                            continue;
                        }
                        let value = quick_xml::escape::unescape(&a.value)?;
                        if !value.contains("<mxfile") {
                            continue;
                        }
                        let offset = (a.value.as_ptr() as usize)
                            .checked_sub(s.as_ptr() as usize)
                            .context("drawio SVG attribute offset")?;
                        let finish = offset
                            .checked_add(a.value.len())
                            .context("drawio SVG attribute overflow")?;
                        if offset < start || finish > end || s.get(offset..finish).is_none() {
                            bail!("drawio SVG attribute bounds");
                        }
                        let stat = e.stats.len();
                        let source = e.read(std::io::Cursor::new(value.as_bytes()))?;
                        let new = e.member(
                            &source,
                            &format!("{name}!content.drawio"),
                            "drawio",
                            depth + 1,
                        );
                        let escaped = quick_xml::escape::escape(std::str::from_utf8(&new)?)
                            .into_owned()
                            .into_bytes();
                        if escaped.len() < finish - offset {
                            edits.push((offset, finish, escaped));
                        } else {
                            e.rollback(stat, "SVG drawio attribute not smaller");
                        }
                    }
                }
                if matches!(event, quick_xml::events::Event::Start(_)) {
                    stack.push(local);
                }
            }
            quick_xml::events::Event::End(_) => {
                stack.pop();
            }
            quick_xml::events::Event::Text(_) | quick_xml::events::Event::GeneralRef(_)
                if kind == "mxfile" && stack.last().is_some_and(|s| s == "diagram") =>
            {
                let end = diagram_text_end(&mut reader, s)?;
                let value = quick_xml::escape::unescape(&s[start..end])?;
                if value.trim().is_empty() {
                    continue;
                }
                let stat = e.stats.len();
                let new = diagram(e, &value, &format!("{name}!diagram@{start}"), depth)?;
                let escaped = quick_xml::escape::escape(std::str::from_utf8(&new)?)
                    .into_owned()
                    .into_bytes();
                if escaped.len() < end - start {
                    edits.push((start, end, escaped));
                } else {
                    e.rollback(stat, "drawio payload not smaller");
                }
            }
            quick_xml::events::Event::CData(t)
                if kind == "mxfile" && stack.last().is_some_and(|s| s == "diagram") =>
            {
                let stat = e.stats.len();
                let new = diagram(e, &t, name, depth)?;
                if new.len() < t.len() {
                    edits.push((start + 9, end - 3, new));
                } else {
                    e.rollback(stat, "drawio CDATA not smaller");
                }
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
    }
    edits.sort_by_key(|e| e.0);
    let mut out = Vec::new();
    let mut last = 0;
    for (a, b, replacement) in edits {
        if a < last {
            bail!("overlapping drawio XML edits");
        }
        out.extend_from_slice(&s.as_bytes()[last..a]);
        out.extend(replacement);
        last = b;
    }
    out.extend_from_slice(&s.as_bytes()[last..]);
    Ok(out)
}
/// --check also validates the editable diagram, not just the surrounding SVG/XML.
pub fn validate(
    s: &str,
    name: &str,
    depth: usize,
    budget: &mut u64,
    args: &crate::Args,
) -> Result<()> {
    let kind = root(s)?;
    if kind != "mxfile" && kind != "svg" {
        return Ok(());
    }
    let mut e = Engine {
        args,
        remaining: *budget,
        stats: Vec::new(),
        retained: Default::default(),
    };
    let mut r = quick_xml::Reader::from_str(s);
    let mut stack = Vec::new();
    loop {
        let start = r.buffer_position() as usize;
        let event = r.read_event()?;
        match event {
            quick_xml::events::Event::Start(ref tag) | quick_xml::events::Event::Empty(ref tag) => {
                let n = tag.local_name().as_ref().to_owned();
                if kind == "svg" && n == "svg" {
                    for a in tag.attributes() {
                        let a = a?;
                        if a.key.as_ref() == "content" {
                            let v = quick_xml::escape::unescape(&a.value)?;
                            if v.contains("<mxfile") {
                                if depth >= args.max_depth {
                                    bail!("drawio check depth exceeded");
                                }
                                let raw = e.read(std::io::Cursor::new(v.as_bytes()))?;
                                let mut remaining = e.remaining;
                                crate::check::validate(
                                    &raw,
                                    &format!("{name}!content.drawio"),
                                    "drawio",
                                    depth + 1,
                                    &mut remaining,
                                    args,
                                )?;
                                e.remaining = remaining;
                            }
                        }
                    }
                }
                if matches!(event, quick_xml::events::Event::Start(_)) {
                    stack.push(n);
                }
            }
            quick_xml::events::Event::End(_) => {
                stack.pop();
            }
            quick_xml::events::Event::Text(_) | quick_xml::events::Event::GeneralRef(_)
                if kind == "mxfile" && stack.last().is_some_and(|n| n == "diagram") =>
            {
                if depth >= args.max_depth {
                    bail!("drawio check depth exceeded");
                }
                let end = diagram_text_end(&mut r, s)?;
                let value = quick_xml::escape::unescape(&s[start..end])?;
                if value.trim().is_empty() {
                    continue;
                }
                let (raw, _, _) = unpack(&mut e, &value)?;
                let text = std::str::from_utf8(&raw)?;
                if root(text)? != "mxGraphModel" {
                    bail!("invalid drawio model root");
                }
                let mut remaining = e.remaining;
                crate::check::validate(&raw, name, "xml", depth + 1, &mut remaining, args)?;
                e.remaining = remaining;
            }
            quick_xml::events::Event::CData(t)
                if kind == "mxfile" && stack.last().is_some_and(|n| n == "diagram") =>
            {
                if depth >= args.max_depth {
                    bail!("drawio check depth exceeded");
                }
                let (raw, _, _) = unpack(&mut e, &t)?;
                if root(std::str::from_utf8(&raw)?)? != "mxGraphModel" {
                    bail!("invalid drawio CDATA root");
                }
                let mut remaining = e.remaining;
                crate::check::validate(&raw, name, "xml", depth + 1, &mut remaining, args)?;
                e.remaining = remaining;
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
    }
    *budget = e.remaining;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uri_roundtrip() {
        let s = "<mxGraphModel><root label=\"Привет 😀 + %\"/></mxGraphModel>";
        assert_eq!(unpercent(&percent(s.as_bytes())).unwrap(), s.as_bytes());
        assert!(unpercent(b"%QZ").is_err());
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    use clap::Parser;
    use std::io::{Read, Write};
    pub fn fixture() -> String {
        let xml=format!("<mxGraphModel   dx = '100' ><root><mxCell id='0'/><mxCell id='1' parent='0' value='Привет 😀 {}'/></root></mxGraphModel>","long-label ".repeat(100));
        let raw = percent(xml.as_bytes());
        let mut w = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        w.write_all(&raw).unwrap();
        format!(
            "<mxfile host='app.diagrams.net'><diagram id='1' name='Page'>{}</diagram></mxfile>",
            STANDARD.encode(w.finish().unwrap())
        )
    }
    #[test]
    fn compressed_drawio_and_editable_svg() {
        let a = crate::Args::parse_from(["MinifyAll", "a.drawio", "--check"]);
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let source = fixture();
        let out = e
            .process(source.as_bytes(), "a.drawio", "drawio", 0)
            .unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        validate(s, "a", 0, &mut a.max_bytes.clone(), &a).unwrap();
        assert!(s.contains("id='1' name='Page'"));
        let mut r = quick_xml::Reader::from_str(s);
        let mut model = String::new();
        loop {
            match r.read_event().unwrap() {
                quick_xml::events::Event::Text(t) => {
                    let bin = STANDARD.decode(t.as_bytes()).unwrap();
                    let mut raw = Vec::new();
                    flate2::read::DeflateDecoder::new(&bin[..])
                        .read_to_end(&mut raw)
                        .unwrap();
                    model = String::from_utf8(unpercent(&raw).unwrap()).unwrap();
                }
                quick_xml::events::Event::Eof => break,
                _ => {}
            }
        }
        assert!(model.contains("Привет 😀"));
        assert!(model.contains("parent='0'"));
        let svg=format!("<svg xmlns='http://www.w3.org/2000/svg' content=\"{}\"><rect width='10' height='10'/></svg>",quick_xml::escape::escape(&source));
        e.remaining = a.max_bytes;
        let result = e.process(svg.as_bytes(), "diagram.svg", "svg", 0).unwrap();
        let s = std::str::from_utf8(&result).unwrap();
        validate(s, "a", 0, &mut a.max_bytes.clone(), &a).unwrap();
        assert!(s.contains("<rect width='10' height='10'/>"));
    }
}
