//! Chromium Pickle-framed ASAR. No filesystem extraction or execution.
use crate::{formats, Engine};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
fn word(data: &[u8], pos: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(
        data.get(pos..pos + 4)
            .context("truncated ASAR pickle")?
            .try_into()?,
    ) as usize)
}
pub fn parse(data: &[u8]) -> Result<(Value, usize)> {
    if word(data, 0)? != 4 {
        bail!("invalid ASAR size pickle");
    }
    let header_size = word(data, 4)?;
    let body = 8usize
        .checked_add(header_size)
        .context("ASAR header overflow")?;
    if header_size < 8 || body > data.len() || word(data, 8)?.checked_add(4) != Some(header_size) {
        bail!("invalid ASAR header size");
    }
    let len = word(data, 12)?;
    let end = 16usize.checked_add(len).context("ASAR JSON overflow")?;
    if end > body || body - end > 3 {
        bail!("invalid ASAR JSON framing");
    }
    let h: Value = serde_json::from_slice(&data[16..end])?;
    if !h.get("files").is_some_and(Value::is_object) {
        bail!("ASAR header missing files");
    }
    Ok((h, body))
}
fn range<'a>(node: &Value, body: &'a [u8]) -> Result<&'a [u8]> {
    let size = node
        .get("size")
        .and_then(Value::as_u64)
        .context("ASAR entry size missing")?;
    let offset = node
        .get("offset")
        .and_then(Value::as_str)
        .context("ASAR entry offset missing")?
        .parse::<u64>()?;
    let end = offset.checked_add(size).context("ASAR entry overflow")?;
    let start = usize::try_from(offset)?;
    let end = usize::try_from(end)?;
    body.get(start..end).context("ASAR entry outside body")
}
fn digest(data: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(data))
}
fn integrity(data: &[u8], old: &Value) -> Result<Value> {
    if old.get("algorithm").and_then(Value::as_str) != Some("SHA256") {
        bail!("unsupported ASAR integrity algorithm");
    }
    let n = old
        .get("blockSize")
        .and_then(Value::as_u64)
        .context("ASAR integrity blockSize missing")?;
    if n == 0 {
        bail!("zero ASAR integrity block size");
    }
    let n = usize::try_from(n)?;
    let mut blocks = data
        .chunks(n)
        .map(|b| Value::String(digest(b)))
        .collect::<Vec<_>>();
    if data.is_empty() {
        blocks.push(Value::String(digest(data)));
    }
    let mut value = old.clone();
    value["hash"] = Value::String(digest(data));
    value["blocks"] = Value::Array(blocks);
    Ok(value)
}
fn verify(data: &[u8], entry: &Value) -> Result<()> {
    if let Some(i) = entry.get("integrity") {
        let expected = integrity(data, i)?;
        if i.get("hash") != expected.get("hash") || i.get("blocks") != expected.get("blocks") {
            bail!("ASAR SHA256 integrity mismatch");
        }
    }
    Ok(())
}
fn walk<'a>(
    node: &Value,
    body: &'a [u8],
    name: &str,
    out: &mut Vec<(String, &'a [u8])>,
    used: &mut usize,
    level: usize,
) -> Result<()> {
    if level > 128 {
        bail!("ASAR directory nesting too deep");
    }
    if let Some(files) = node.get("files").and_then(Value::as_object) {
        for (n, v) in files {
            walk(v, body, &format!("{name}/{n}"), out, used, level + 1)?;
        }
    } else if node.get("link").is_some()
        || node.get("unpacked").and_then(Value::as_bool) == Some(true)
    {
    } else {
        let bytes = range(node, body)?;
        *used = used
            .checked_add(bytes.len())
            .context("ASAR member size overflow")?;
        if *used > body.len() {
            bail!("ASAR aliased payload exceeds body budget");
        }
        verify(bytes, node)?;
        out.push((name.trim_start_matches('/').into(), bytes));
    }
    Ok(())
}
pub fn entries(data: &[u8]) -> Result<Vec<(String, &[u8])>> {
    let (h, start) = parse(data)?;
    let mut out = Vec::new();
    walk(&h, &data[start..], "", &mut out, &mut 0, 0)?;
    Ok(out)
}
fn unpacked(n: &Value) -> bool {
    n.get("unpacked").and_then(Value::as_bool) == Some(true)
        || n.get("files")
            .and_then(Value::as_object)
            .is_some_and(|f| f.values().any(unpacked))
}
fn rewrite(
    e: &mut Engine<'_>,
    node: &mut Value,
    body: &[u8],
    name: &str,
    depth: usize,
    out: &mut Vec<u8>,
    level: usize,
) -> Result<()> {
    if level > 128 {
        bail!("ASAR tree too deep");
    }
    if let Some(files) = node.get_mut("files").and_then(Value::as_object_mut) {
        for (n, v) in files {
            rewrite(e, v, body, &format!("{name}/{n}"), depth, out, level + 1)?;
        }
        return Ok(());
    }
    if node.get("link").is_some() || node.get("unpacked").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let original = range(node, body)?;
    verify(original, node)?;
    let input = e.read(std::io::Cursor::new(original))?;
    let optimized = e.member(&input, name, &formats::extension(name), depth + 1);
    node["offset"] = Value::String(out.len().to_string());
    node["size"] = Value::from(optimized.len() as u64);
    if let Some(i) = node.get("integrity") {
        let i = integrity(&optimized, i)?;
        node["integrity"] = i;
    }
    out.extend_from_slice(&optimized);
    Ok(())
}
pub fn pack(header: &Value, body: &[u8]) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(header)?;
    let aligned = json
        .len()
        .checked_add(3)
        .context("ASAR JSON size overflow")?
        & !3;
    let size = aligned
        .checked_add(8)
        .context("ASAR pickle size overflow")?;
    let mut out = Vec::new();
    for n in [4usize, size, size - 4, json.len()] {
        out.extend_from_slice(&u32::try_from(n)?.to_le_bytes());
    }
    out.extend_from_slice(&json);
    out.resize(8 + size, 0);
    out.extend_from_slice(body);
    Ok(out)
}
pub fn optimize(e: &mut Engine<'_>, data: &[u8], name: &str, depth: usize) -> Result<Vec<u8>> {
    entries(data)?;
    let (mut header, start) = parse(data)?;
    if depth == 0 && !e.args.force && unpacked(&header) {
        eprintln!(
            "{name}: ASAR has .unpacked sidecars; use -f to keep their path, original retained"
        );
        return Ok(data.to_vec());
    }
    let mut body = Vec::new();
    rewrite(
        e,
        &mut header,
        &data[start..],
        &format!("{name}!"),
        depth,
        &mut body,
        0,
    )?;
    pack(&header, &body)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framing_integrity_and_bounds() {
        let data = b"{ \"x\": 1 }";
        let mut node = serde_json::json!({"size":data.len(),"offset":"0"});
        let seed = serde_json::json!({"algorithm":"SHA256","blockSize":4});
        node["integrity"] = integrity(data, &seed).unwrap();
        let h = serde_json::json!({"files":{"a.json":node,"alias":{"link":"a.json"},"external":{"size":2,"unpacked":true}}});
        let out = pack(&h, data).unwrap();
        assert_eq!(entries(&out).unwrap()[0].1, data);
        let mut bad = out.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(entries(&bad).is_err());
        assert!(parse(&out[..15]).is_err());
        let bad = pack(
            &serde_json::json!({"files":{"a":{"offset":"99999","size":4}}}),
            data,
        )
        .unwrap();
        assert!(entries(&bad).is_err());
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    use clap::Parser;
    #[test]
    fn optimization_updates_offsets_and_hashes() {
        let a = crate::Args::parse_from(["MinifyAll", "a.asar", "-f", "--check"]);
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let data = format!("{{{}\"label\": \"Привет 😀\"}}", " ".repeat(3000)).into_bytes();
        let seed = serde_json::json!({"algorithm":"SHA256","blockSize":1024});
        let header = serde_json::json!({"files":{"a.json":{"size":data.len(),"offset":"0","integrity":integrity(&data,&seed).unwrap()},"b.bin":{"size":3,"offset":data.len().to_string(),"executable":true}}});
        let body = [data, b"BIN".to_vec()].concat();
        let source = pack(&header, &body).unwrap();
        let out = e.process(&source, "a.asar", "asar", 0).unwrap();
        assert!(out.len() < source.len());
        let entries = entries(&out).unwrap();
        assert_eq!(
            std::str::from_utf8(entries[0].1).unwrap(),
            "{\"label\":\"Привет 😀\"}"
        );
        assert_eq!(entries[1].1, b"BIN");
        let (h, _) = parse(&out).unwrap();
        assert_eq!(
            h["files"]["b.bin"]["offset"],
            entries[0].1.len().to_string()
        );
        assert_eq!(h["files"]["b.bin"]["executable"], true);
    }
    #[test]
    fn unpacked_sidecar_name_is_not_broken() {
        let a = crate::Args::parse_from(["MinifyAll", "a.asar"]);
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let header = serde_json::json!({"files":{"native.node":{"unpacked":true,"size":10},"x.json":{"size":8,"offset":"0"}}});
        let source = pack(&header, b"{\"a\": 1}").unwrap();
        assert_eq!(e.process(&source, "a.asar", "asar", 0).unwrap(), source);
    }
}

/// Sidecar bytes may be covered by ASAR integrity records. Preserve them even
/// when an enclosing directory or another archive is processed independently.
pub fn sidecar(name: &str) -> bool {
    name.split(['/', '\\', '!'])
        .any(|s| s.ends_with(".asar.unpacked"))
}
