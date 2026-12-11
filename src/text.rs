use anyhow::{bail, Context, Result};
pub fn supported(k: &str, code: bool) -> bool {
    matches!(
        k,
        "json" | "jsonl" | "jsonc" | "json5" | "xml" | "toml" | "csv" | "tsv"
    ) || code
        && matches!(
            k,
            "js" | "module" | "css" | "html" | "bash" | "posix" | "lua"
        )
}
enum Encoding {
    Utf8,
    Utf16(bool),
    Utf32(bool),
    Legacy(&'static encoding_rs::Encoding),
}
pub struct Text {
    pub value: String,
    encoding: Encoding,
    bom: Vec<u8>,
}
impl Text {
    pub fn decode(data: &[u8], label: Option<&str>) -> Result<Self> {
        let (encoding, bom_len) = if data.starts_with(b"\xff\xfe\0\0") {
            (Encoding::Utf32(true), 4)
        } else if data.starts_with(b"\0\0\xfe\xff") {
            (Encoding::Utf32(false), 4)
        } else if data.starts_with(b"\xff\xfe") {
            (Encoding::Utf16(true), 2)
        } else if data.starts_with(b"\xfe\xff") {
            (Encoding::Utf16(false), 2)
        } else if data.starts_with(b"\xef\xbb\xbf") {
            (Encoding::Utf8, 3)
        } else if let Some(label) = label {
            match label.to_ascii_lowercase().as_str() {
                "utf-32le" => (Encoding::Utf32(true), 0),
                "utf-32be" => (Encoding::Utf32(false), 0),
                _ => {
                    let enc = encoding_rs::Encoding::for_label(label.as_bytes())
                        .context("unknown --encoding label")?;
                    if enc == encoding_rs::UTF_16LE {
                        (Encoding::Utf16(true), 0)
                    } else if enc == encoding_rs::UTF_16BE {
                        (Encoding::Utf16(false), 0)
                    } else {
                        (Encoding::Legacy(enc), 0)
                    }
                }
            }
        } else {
            (Encoding::Utf8, 0)
        };
        let raw = &data[bom_len..];
        let value=match encoding{
   Encoding::Utf8=>std::str::from_utf8(raw).context("invalid UTF-8: use --encoding windows-1251 (or the actual source encoding); no lossy conversion is performed")?.to_owned(),
   Encoding::Utf16(le)=>{if raw.len()%2!=0{bail!("truncated UTF-16");}let units=raw.chunks_exact(2).map(|b|if le{u16::from_le_bytes([b[0],b[1]])}else{u16::from_be_bytes([b[0],b[1]])}).collect::<Vec<_>>();String::from_utf16(&units).context("invalid UTF-16 surrogate pair")?},
   Encoding::Utf32(le)=>{if raw.len()%4!=0{bail!("truncated UTF-32");}raw.chunks_exact(4).map(|b|{let a=[b[0],b[1],b[2],b[3]];char::from_u32(if le{u32::from_le_bytes(a)}else{u32::from_be_bytes(a)}).context("invalid UTF-32 code point")}).collect::<Result<String>>()?},
   Encoding::Legacy(enc)=>enc.decode_without_bom_handling_and_without_replacement(raw).context("invalid byte sequence for selected encoding")?.into_owned(),
  };
        let text = Self {
            value,
            encoding,
            bom: data[..bom_len].to_vec(),
        };
        if text.encode(text.value.as_bytes())? != data {
            bail!("source encoding does not round-trip exactly; original preserved");
        }
        Ok(text)
    }
    pub fn encode(&self, utf8: &[u8]) -> Result<Vec<u8>> {
        let s = std::str::from_utf8(utf8)?;
        let mut out = self.bom.clone();
        match self.encoding {
            Encoding::Utf8 => out.extend_from_slice(utf8),
            Encoding::Utf16(le) => {
                for unit in s.encode_utf16() {
                    out.extend_from_slice(&if le {
                        unit.to_le_bytes()
                    } else {
                        unit.to_be_bytes()
                    });
                }
            }
            Encoding::Utf32(le) => {
                for c in s.chars() {
                    out.extend_from_slice(&if le {
                        (c as u32).to_le_bytes()
                    } else {
                        (c as u32).to_be_bytes()
                    });
                }
            }
            Encoding::Legacy(enc) => {
                let (bytes, _, errors) = enc.encode(s);
                if errors {
                    bail!("optimized text is not representable in source encoding; original preserved");
                }
                out.extend_from_slice(&bytes);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_formats_and_boms() {
        let sample = "{ \"s\": \"Привет 中文 😀\u{0080}\u{0081}\u{10ffff}\" }";
        for encoding in [
            Encoding::Utf8,
            Encoding::Utf16(true),
            Encoding::Utf16(false),
            Encoding::Utf32(true),
            Encoding::Utf32(false),
        ] {
            let bom = match encoding {
                Encoding::Utf8 => vec![0xef, 0xbb, 0xbf],
                Encoding::Utf16(true) => vec![0xff, 0xfe],
                Encoding::Utf16(false) => vec![0xfe, 0xff],
                Encoding::Utf32(true) => vec![0xff, 0xfe, 0, 0],
                Encoding::Utf32(false) => vec![0, 0, 0xfe, 0xff],
                _ => unreachable!(),
            };
            let source = Text {
                value: sample.into(),
                encoding,
                bom,
            };
            let bytes = source.encode(sample.as_bytes()).unwrap();
            let decoded = Text::decode(&bytes, None).unwrap();
            assert_eq!(decoded.value, sample);
            let out = decoded
                .encode(&crate::json_min(decoded.value.as_str()).unwrap())
                .unwrap();
            assert_eq!(
                Text::decode(&out, None).unwrap().value,
                "{\"s\":\"Привет 中文 😀\u{0080}\u{0081}\u{10ffff}\"}"
            );
        }
    }
    #[test]
    fn invalid_sequences_rejected() {
        for d in [
            &b"\x81"[..],
            &b"\xff\xfe\0\xd8"[..],
            &b"\xff\xfe\0\0\0\0\x11\0"[..],
        ] {
            assert!(Text::decode(d, None).is_err());
        }
    }
}
