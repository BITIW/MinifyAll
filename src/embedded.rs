//! Opt-in replacement of complete, canonical encoded images; no generic Base-N guessing.
use crate::Engine;
use anyhow::Result;
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
#[derive(Clone, Copy)]
enum Base {
    B64,
    B32,
}
fn alphabet(b: u8, base: Base) -> bool {
    match base {
        Base::B64 => b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'),
        Base::B32 => b.is_ascii_alphabetic() || (b'2'..=b'7').contains(&b),
    }
}
pub fn complete_png(data: &[u8]) -> bool {
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut i = 8usize;
    while let Some(h) = data.get(i..i.saturating_add(8)) {
        let n = u32::from_be_bytes(h[..4].try_into().unwrap()) as usize;
        let Some(end) = i.checked_add(12).and_then(|p| p.checked_add(n)) else {
            return false;
        };
        if end > data.len() {
            return false;
        }
        if &h[4..8] == b"IEND" {
            return n == 0 && end == data.len();
        }
        i = end;
    }
    false
}
fn svg(data: &[u8], encoding: Option<&str>) -> bool {
    let Ok(text) = crate::text::Text::decode(data, encoding) else {
        return false;
    };
    let mut r = quick_xml::Reader::from_str(&text.value);
    loop {
        match r.read_event() {
            Ok(quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e)) => {
                return e.local_name().as_ref() == "svg"
            }
            Ok(quick_xml::events::Event::Eof) | Err(_) => return false,
            _ => {}
        }
    }
}
pub fn eligible(k: &str) -> bool {
    crate::text::supported(k, true)
        || matches!(
            k,
            "txt" | "md" | "markdown" | "yaml" | "yml" | "ini" | "cfg" | "properties"
        )
}
pub fn optimize(e: &mut Engine<'_>, text: &str, name: &str, depth: usize) -> Result<Vec<u8>> {
    if depth >= e.args.max_depth {
        return Ok(text.as_bytes().to_vec());
    }
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut last = 0;
    let mut i = 0usize;
    while i < b.len() {
        let mut start = i;
        let mut base = Base::B64;
        let mut typed = false;
        let mut svg_type = false;
        if b[i] == b'd' || b[i] == b'D' {
            for (prefix, kind, is_svg) in [
                ("data:image/png;base64,", Base::B64, false),
                ("data:image\\/png;base64,", Base::B64, false),
                ("data:image\\/png;base32,", Base::B32, false),
                ("data:image\\/png,", Base::B64, false),
                ("data:image\\/svg+xml;base64,", Base::B64, true),
                ("data:image\\/svg+xml;base32,", Base::B32, true),
                ("data:image/png;base32,", Base::B32, false),
                ("data:image/png,", Base::B64, false),
                ("data:image/svg+xml;base64,", Base::B64, true),
                ("data:image/svg+xml;base32,", Base::B32, true),
            ] {
                if b.get(i..i + prefix.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(prefix.as_bytes()))
                {
                    start = i + prefix.len();
                    base = kind;
                    typed = true;
                    svg_type = is_svg;
                    break;
                }
            }
        }
        if !typed {
            if i > 0 && alphabet(b[i - 1], Base::B64) {
                i += 1;
                continue;
            }
            if b[i..].starts_with(b"iVBORw0KGgo") {
                base = Base::B64;
            } else if b
                .get(i..i + 12)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"RFIE4RYNBINA"))
            {
                base = Base::B32;
            } else {
                i += 1;
                continue;
            }
        }
        let mut end = start;
        let mut unescaped = Vec::new();
        let mut escaped_slash = false;
        while end < b.len() {
            if alphabet(b[end], base) {
                unescaped.push(b[end]);
                end += 1;
            } else if matches!(base, Base::B64) && b.get(end..end + 2) == Some(&b"\\/"[..]) {
                unescaped.push(b'/');
                end += 2;
                escaped_slash = true;
            } else {
                break;
            }
        }
        while end < b.len() && b[end] == b'=' {
            unescaped.push(b'=');
            end += 1;
        }
        let original_run = &b[start..end];
        let raw = unescaped.as_slice();
        let max = e.remaining.saturating_mul(2).saturating_add(16);
        if raw.len() < 12 || raw.len() as u64 > max {
            i = end.max(i + 1);
            continue;
        }
        let block = match base {
            Base::B64 => 4,
            Base::B32 => 8,
        };
        let padded = raw.ends_with(b"=") || typed && raw.len() % block == 0;
        let url = raw.contains(&b'-') || raw.contains(&b'_');
        let decoded = match base {
            Base::B64 => match (url, padded) {
                (true, true) => URL_SAFE.decode(raw),
                (true, false) => URL_SAFE_NO_PAD.decode(raw),
                (false, true) => STANDARD.decode(raw),
                (false, false) => STANDARD_NO_PAD.decode(raw),
            }
            .ok(),
            Base::B32 => {
                let upper = raw.to_ascii_uppercase();
                if padded {
                    data_encoding::BASE32.decode(&upper).ok()
                } else {
                    data_encoding::BASE32_NOPAD.decode(&upper).ok()
                }
            }
        };
        let Some(decoded) = decoded else {
            i = end.max(i + 1);
            continue;
        };
        let format = if complete_png(&decoded) {
            "png"
        } else if typed && svg_type && svg(&decoded, e.args.encoding.as_deref()) {
            "svg"
        } else {
            i = end.max(i + 1);
            continue;
        };
        // Consume the same cumulative byte budget as archive members.
        let original = e.read(std::io::Cursor::new(&decoded))?;
        let stat_start = e.stats.len();
        let optimized = e.member(
            &original,
            &format!("{name}!embedded@{start}.{format}"),
            format,
            depth + 1,
        );
        if optimized == original {
            i = end.max(i + 1);
            continue;
        }
        if e.args.check || format == "svg" {
            let mut budget = e.args.max_bytes;
            crate::check::validate(&optimized, name, format, depth + 1, &mut budget, e.args)?;
        }
        let mut encoded = match base {
            Base::B64 => match (url, padded) {
                (true, true) => URL_SAFE.encode(&optimized),
                (true, false) => URL_SAFE_NO_PAD.encode(&optimized),
                (false, true) => STANDARD.encode(&optimized),
                (false, false) => STANDARD_NO_PAD.encode(&optimized),
            },
            Base::B32 => {
                let s = if padded {
                    data_encoding::BASE32.encode(&optimized)
                } else {
                    data_encoding::BASE32_NOPAD.encode(&optimized)
                };
                if raw.iter().all(|b| !b.is_ascii_uppercase()) {
                    s.to_ascii_lowercase()
                } else {
                    s
                }
            }
        };
        // Without a URI type or distinctive alphabet, do not invent an alphabet that
        // could break an application expecting URL-safe Base64.
        let ambiguous_padding = !typed
            && !raw.ends_with(b"=")
            && raw.len() % block == 0
            && optimized.len()
                % match base {
                    Base::B64 => 3,
                    Base::B32 => 5,
                }
                != 0;
        let ambiguous = matches!(base, Base::B64)
            && !typed
            && !url
            && !raw.contains(&b'+')
            && !raw.contains(&b'/')
            && (encoded.contains('+') || encoded.contains('/'));
        if escaped_slash {
            encoded = encoded.replace('/', "\\/");
        }
        if encoded.len() < original_run.len() && !ambiguous && !ambiguous_padding {
            out.extend_from_slice(&b[last..start]);
            out.extend_from_slice(encoded.as_bytes());
            last = end;
        } else {
            e.rollback(
                stat_start,
                "encoded image replacement not smaller or alphabet ambiguous",
            );
        }
        i = end.max(i + 1);
    }
    out.extend_from_slice(&b[last..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn encoded_images_and_no_false_positive() {
        let (png, _) = crate::tests::png_fixture();
        for (prefix, base) in [
            ("data:image/png;base64,", Base::B64),
            ("data:image/png;base32,", Base::B32),
            ("", Base::B32),
            ("data:image/png,", Base::B64),
        ] {
            let old = match base {
                Base::B64 => STANDARD.encode(&png),
                Base::B32 => data_encoding::BASE32.encode(&png),
            };
            let source = format!("{{\"image\":\"{prefix}{old}\",\"text\":\"Привет 😀\"}}");
            let a =
                crate::Args::parse_from(["MinifyAll", "a.json", "--embedded-images", "--check"]);
            let mut e = Engine {
                args: &a,
                remaining: a.max_bytes,
                stats: Vec::new(),
                retained: Default::default(),
            };
            let out = e.process(source.as_bytes(), "a.json", "json", 0).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(v["text"], "Привет 😀");
            let encoded = v["image"].as_str().unwrap().strip_prefix(prefix).unwrap();
            let decoded = match base {
                Base::B64 => STANDARD.decode(encoded).unwrap(),
                Base::B32 => data_encoding::BASE32.decode(encoded.as_bytes()).unwrap(),
            };
            assert!(decoded.len() < png.len());
            assert!(complete_png(&decoded));
        }
        let a = crate::Args::parse_from(["MinifyAll", "a.txt", "--embedded-images"]);
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        let blob = [png.clone(), b"unrelated bytes".to_vec()].concat();
        let s = format!("data:image/png;base64,{}", STANDARD.encode(blob));
        assert_eq!(optimize(&mut e, &s, "a.txt", 0).unwrap(), s.as_bytes());
        let text = "normal text Base64 SGVsbG8= and Base32 JBSWY3DP";
        assert_eq!(optimize(&mut e, text, "a.txt", 0).unwrap(), text.as_bytes());
    }
    #[test]
    fn embedding_is_opt_in() {
        let (png, _) = crate::tests::png_fixture();
        let s = format!(
            "{{\"image\":\"data:image/png;base64,{}\"}}",
            STANDARD.encode(&png)
        );
        let a = crate::Args::parse_from(["MinifyAll", "a.json"]);
        let mut e = Engine {
            args: &a,
            remaining: a.max_bytes,
            stats: Vec::new(),
            retained: Default::default(),
        };
        assert_eq!(
            e.process(s.as_bytes(), "a.json", "json", 0).unwrap(),
            s.as_bytes()
        );
    }
}
