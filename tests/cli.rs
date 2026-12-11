use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_MinifyAll"))
        .args(args)
        .output()
        .unwrap()
}
fn name(p: &Path) -> &str {
    p.to_str().unwrap()
}
#[test]
fn folder_recursion_and_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("sub")).unwrap();
    let a = root.join("a.json");
    let b = root.join("sub/b.json");
    fs::write(&a, "{ \"x\": 1 }").unwrap();
    fs::write(&b, "{ \"y\": 2 }").unwrap();
    let first = cli(&[name(root), "-v"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(root.join("a.min.json").is_file());
    assert!(root.join("sub/b.min.json").exists());
    fs::remove_file(root.join("sub/b.min.json")).unwrap();
    fs::remove_file(root.join("a.min.json")).unwrap();
    let run = cli(&[name(root), name(&b), "-r", "-v"]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("sub/b.min.json")).unwrap(),
        "{\"y\":2}"
    );
    assert_eq!(fs::read_to_string(&a).unwrap(), "{ \"x\": 1 }");
    let log = String::from_utf8(run.stderr).unwrap();
    assert_eq!(log.matches("b.json: content").count(), 1);
    // Recursive snapshots skip old generated outputs. -f only replaces sources.
    assert!(cli(&[name(root), "-r", "-f"]).status.success());
    assert_eq!(fs::read_to_string(&a).unwrap(), "{\"x\":1}");
    assert!(!root.join("a.min.min.json").exists());
}
#[test]
fn formats_and_explicit_code_opt_in() {
    assert!(cli(&["--formats"]).status.success());
    let unchanged = cli(&["--text", "a { color: red; }", "--format", "css"]);
    assert!(unchanged.status.success());
    assert_eq!(unchanged.stdout, b"a { color: red; }");
    let changed = cli(&[
        "--text",
        "a { color: red; }",
        "--format",
        "css",
        "--minify-code",
    ]);
    assert!(changed.status.success());
    assert!(changed.stdout.len() < unchanged.stdout.len());
}
#[cfg(unix)]
#[test]
fn symlink_cycles_are_not_followed() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("a.json"), "{ \"a\": 1 }").unwrap();
    symlink(tmp.path(), tmp.path().join("loop")).unwrap();
    let out = cli(&[name(tmp.path()), "-r", "-v"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("skipped symlink"));
}

#[test]
fn zopfli_aliases_and_totals() {
    let out = cli(&[
        "--text",
        "{ \"a\": 1 }",
        "--format",
        "json",
        "-z",
        "-zi",
        "1",
        "-ziwi",
        "1",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"{\"a\":1}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("TOTAL:"));
    assert!(!cli(&["--text", "{}", "--format", "json", "-zi", "0"])
        .status
        .success());
}

#[test]
fn unicode_encodings_and_batch_survival() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bad = root.join("a-invalid.json");
    fs::write(&bad, b"{\"x\":\"\x81\"}").unwrap();
    let good = root.join("b-Привет-中文-😀.json");
    fs::write(&good, "{ \"ключ\": \"Привет 中文 😀\u{0081}\u{10ffff}\" }").unwrap();
    let utf16 = root.join("c-utf16.json");
    let text = "{ \"ключ\": \"中文 😀\" }";
    let mut bytes = vec![0xff, 0xfe];
    for u in text.encode_utf16() {
        bytes.extend(u.to_le_bytes());
    }
    fs::write(&utf16, &bytes).unwrap();
    let r = cli(&[name(root), "-f", "-v", "--check"]);
    assert_eq!(
        r.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&r.stderr)
    );
    assert!(String::from_utf8_lossy(&r.stderr).contains("TOTAL:"));
    assert_eq!(fs::read(&bad).unwrap(), b"{\"x\":\"\x81\"}");
    assert_eq!(
        fs::read_to_string(&good).unwrap(),
        "{\"ключ\":\"Привет 中文 😀\u{0081}\u{10ffff}\"}"
    );
    let out = fs::read(&utf16).unwrap();
    assert!(out.starts_with(&[0xff, 0xfe]));
    let units = out[2..]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect::<Vec<_>>();
    assert_eq!(
        String::from_utf16(&units).unwrap(),
        "{\"ключ\":\"中文 😀\"}"
    );
}
#[test]
fn explicit_cp1251_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("legacy.json");
    let (encoded, _, errors) = encoding_rs::WINDOWS_1251.encode("{ \"ключ\": \"Привет\" }");
    assert!(!errors);
    fs::write(&p, &encoded).unwrap();
    let r = cli(&[name(&p), "--encoding", "windows-1251", "-f", "--check"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let data = fs::read(&p).unwrap();
    assert_eq!(
        encoding_rs::WINDOWS_1251
            .decode_without_bom_handling_and_without_replacement(&data)
            .unwrap(),
        "{\"ключ\":\"Привет\"}"
    );
}

#[test]
fn png_level_range_and_help() {
    for level in ["0", "4", "6"] {
        assert!(
            cli(&["--text", "{}", "--format", "json", "--png-level", level])
                .status
                .success()
        );
    }
    assert!(
        !cli(&["--text", "{}", "--format", "json", "--png-level", "7"])
            .status
            .success()
    );
    assert!(
        !cli(&["--text", "{}", "--format", "json", "--png-level", "-1"])
            .status
            .success()
    );
    let out = cli(&["--help"]);
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("--png-level"));
    assert!(help.contains("0..6"));
    assert!(help.contains("default 4") || help.contains("4 default"));
}
#[test]
fn check_gates_writes_and_continues() {
    let tmp = tempfile::tempdir().unwrap();
    let bad = tmp.path().join("a.xml");
    let good = tmp.path().join("b.json");
    let original = "<root   value = '1'>";
    fs::write(&bad, original).unwrap();
    fs::write(&good, "{ \"ключ\": 1 }").unwrap();
    let r = cli(&[name(tmp.path()), "-f", "--check", "-v"]);
    assert_eq!(r.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&bad).unwrap(), original);
    assert_eq!(fs::read_to_string(&good).unwrap(), "{\"ключ\":1}");
    let log = String::from_utf8_lossy(&r.stderr);
    assert!(log.contains("--check failed"));
    assert!(log.contains("check passed"));
    let r = cli(&[name(&bad), "--check"]);
    assert!(!r.status.success());
    assert!(!bad.with_file_name("a.min.xml").exists());
}
#[test]
fn check_final_encoding_and_code() {
    let r = cli(&[
        "--text",
        "{ \"s\": \"Привет😀\" }",
        "--format",
        "json",
        "--check",
    ]);
    assert!(r.status.success());
    assert_eq!(r.stdout, "{\"s\":\"Привет😀\"}".as_bytes());
    for (f, s) in [
        ("js", "function f() { return '😀'; }"),
        ("css", "a { color: red; }"),
        ("html", "<p> Hello </p>"),
    ] {
        let r = cli(&["--text", s, "--format", f, "--minify-code", "--check"]);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    }
}

#[test]
fn asar_sidecar_is_preserved_during_directory_walk() {
    let tmp = tempfile::tempdir().unwrap();
    let side = tmp.path().join("app.asar.unpacked");
    fs::create_dir(&side).unwrap();
    let p = side.join("asset.json");
    fs::write(&p, "{ \"a\": 1 }").unwrap();
    let r = cli(&[name(tmp.path()), "-f", "--embedded-images", "--check", "-v"]);
    assert!(r.status.success());
    assert_eq!(fs::read_to_string(&p).unwrap(), "{ \"a\": 1 }");
    assert!(String::from_utf8_lossy(&r.stderr).contains("sidecar preserved"));
}

#[test]
fn mirrored_suffixes_and_metadata_formats() {
    let tmp = tempfile::tempdir().unwrap();
    let cases = [
        ("config.JSON?rev=1.2", "config.min.JSON?rev=1.2"),
        ("load.php?skin=vector.json", "load.php?skin=vector.min.json"),
        ("texture.png.mcmeta#backup", "texture.png.min.mcmeta#backup"),
    ];
    for (input, _) in cases {
        fs::write(tmp.path().join(input), "{ \"a\": 1 }").unwrap();
    }
    let run = cli(&[name(tmp.path()), "-c"]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    for (_, output) in cases {
        assert_eq!(fs::read(tmp.path().join(output)).unwrap(), b"{\"a\":1}");
    }
}

#[test]
fn empty_zip_footer_in_comment_cannot_replace_archive() {
    use std::io::{Cursor, Write};

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("pack.mcmeta", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"{ \"pack\": {} }").unwrap();
    let empty_zip = zip::ZipWriter::new(Cursor::new(Vec::new()))
        .finish()
        .unwrap()
        .into_inner();
    assert_eq!(empty_zip.len(), 22);
    zip.set_raw_comment(empty_zip.clone().into_boxed_slice())
        .unwrap();
    let original = zip.finish().unwrap().into_inner();

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("resource-pack.zip");
    fs::write(&path, &empty_zip).unwrap();
    assert!(cli(&[name(&path), "-f", "--check"]).status.success());
    assert_eq!(fs::read(&path).unwrap(), empty_zip);

    for flags in [&["-f"][..], &["-f", "--check"][..]] {
        fs::write(&path, &original).unwrap();
        let run = cli(&[&[name(&path)][..], flags].concat());
        assert_eq!(run.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&run.stderr).contains("empty central directory"));
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}

#[test]
fn codec_panic_preserves_input_and_batch_continues() {
    let tmp = tempfile::tempdir().unwrap();
    let js = tmp.path().join("a.js");
    let json = tmp.path().join("b.json");
    let original = b"function f(a){if(a){foo()}else{bar()}}";
    fs::write(&js, original).unwrap();
    fs::write(&json, b"{ \"a\": 1 }").unwrap();
    let run = cli(&[name(tmp.path()), "-f", "--minify-code"]);
    assert_eq!(run.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&run.stderr).contains("codec panic contained"));
    assert_eq!(fs::read(&js).unwrap(), original);
    assert_eq!(fs::read(&json).unwrap(), b"{\"a\":1}");
}

#[test]
fn svg_and_code_work_with_an_empty_path() {
    for (format, source, expected) in [
        (
            "svg",
            "<svg><!-- redundant --><path id=\"x\"/></svg>",
            "<svg><path id=\"x\"/></svg>",
        ),
        ("sh", "printf    '%s'    'a  b'\n", "printf '%s' 'a  b'\n"),
        ("lua", "local    value = 'a  b'\n", "local value = 'a  b'\n"),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_MinifyAll"))
            .env("PATH", "")
            .args(["--format", format, "--text", source, "--minify-code", "-c"])
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(run.stdout, expected.as_bytes());
    }
}

#[test]
fn jpeg_budget_accounts_for_chroma_subsampling() {
    use libjpeg_turbo_rs::{compress, PixelFormat, Subsampling};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("photo.jpg");
    let source = compress(
        &vec![128; 128 * 128 * 3],
        128,
        128,
        PixelFormat::Rgb,
        90,
        Subsampling::S420,
    )
    .unwrap();
    fs::write(&path, &source).unwrap();

    let skipped = cli(&[name(&path), "-fcv", "--max-bytes", "40000"]);
    assert!(skipped.status.success());
    assert_eq!(fs::read(&path).unwrap(), source);
    assert!(String::from_utf8_lossy(&skipped.stderr).contains("unchanged JPEG exceeds --max-bytes"));

    let optimized = cli(&[name(&path), "-fcv", "--max-bytes", "50000"]);
    assert!(
        optimized.status.success(),
        "{}",
        String::from_utf8_lossy(&optimized.stderr)
    );
    assert!(String::from_utf8_lossy(&optimized.stderr).contains("check passed"));
    assert!(fs::read(&path).unwrap().len() < source.len());
}

#[test]
fn parallel_and_serial_batches_agree() {
    fn batch(jobs: &str) -> (Vec<Vec<u8>>, String) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for name in ["a.json", "b.json", "c.json", "d.json"] {
            fs::write(root.join(name), "{ \"x\": [ 1, 2, 3 ] }").unwrap();
        }
        let invalid = root.join("invalid.json");
        fs::write(&invalid, b"{").unwrap();
        let run = cli(&[name(root), "-fc", "-j", jobs]);
        let log = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(1), "{log}");
        assert_eq!(fs::read(&invalid).unwrap(), b"{");
        let files = ["a.json", "b.json", "c.json", "d.json"]
            .map(|name| fs::read(root.join(name)).unwrap())
            .to_vec();
        assert!(files.iter().all(|data| data == b"{\"x\":[1,2,3]}"));
        let summary = log.lines().find(|line| line.starts_with("TOTAL:")).unwrap();
        (files, summary.to_owned())
    }
    assert_eq!(batch("1"), batch("4"));
    assert!(!cli(&["--jobs", "0", "file.json"]).status.success());
}

#[test]
#[cfg(unix)]
fn mirrored_jpeg_and_gif_enter_the_image_handlers() {
    use libjpeg_turbo_rs::{compress, PixelFormat, Subsampling};
    let temp = tempfile::tempdir().unwrap();
    let jpeg = temp.path().join("thumb.jpg?b41c1f");
    let source = compress(
        &vec![128; 128 * 128 * 3],
        128,
        128,
        PixelFormat::Rgb,
        90,
        Subsampling::S420,
    )
    .unwrap();
    fs::write(&jpeg, &source).unwrap();
    let gif = temp.path().join("frame.gif?a57ccf");
    fs::write(&gif, b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00;").unwrap();
    for path in [&jpeg, &gif] {
        let run = cli(&[name(path), "-fcv"]);
        let log = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{log}");
        assert!(log.contains("check passed"), "{log}");
    }
    assert!(fs::read(jpeg).unwrap().len() < source.len());
}

#[test]
fn zip_duplicate_names_preserve_both_original_entries() {
    use std::io::{Cursor, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for name in ["data-a.json", "data-b.json"] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"{ \"foo\": true }").unwrap();
    }
    let mut bytes = zip.finish().unwrap().into_inner();
    let offsets: Vec<_> = bytes
        .windows(11)
        .enumerate()
        .filter_map(|(i, part)| (part == b"data-b.json").then_some(i))
        .collect();
    assert_eq!(offsets.len(), 2);
    for offset in offsets {
        bytes[offset + 5] = b'a';
    }

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("duplicates.zip");
    fs::write(&path, &bytes).unwrap();
    let result = cli(&[name(&path), "-f"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("duplicate entry names"));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn drawio_escaped_xml_model_survives_xml_event_migration() {
    let run = cli(&["--format", "drawio", "-c", "--text",
        "<mxfile><diagram>&lt;mxGraphModel    a = &quot;A &amp;amp; B&quot;/&gt;</diagram></mxfile>"]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        run.stdout,
        b"<mxfile><diagram>&lt;mxGraphModel a=&quot;A &amp;amp; B&quot;/&gt;</diagram></mxfile>"
    );
}

#[test]
fn zopfli_can_reprocess_zip_with_nested_docx() {
    use std::io::{Cursor, Read, Write};

    let mut docx = zip::ZipWriter::new(Cursor::new(Vec::new()));
    docx.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    let xml = format!(
        "<document>{}</document>",
        "<p   id = '1'>Text</p>".repeat(100)
    );
    docx.write_all(xml.as_bytes()).unwrap();
    let docx = docx.finish().unwrap().into_inner();

    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    archive
        .start_file(
            "work.docx",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
    archive.write_all(&docx).unwrap();
    let archive = archive.finish().unwrap().into_inner();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("archive.zip");
    fs::write(&path, &archive).unwrap();

    for _ in 0..2 {
        let run = cli(&[name(&path), "-fcv", "-z", "-zi", "1", "-j", "1"]);
        let log = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{log}");
        assert!(log.contains("check passed"), "{log}");
        assert!(!log.contains("preserved:"), "{log}");
    }

    let result = fs::read(&path).unwrap();
    assert!(result.len() < archive.len());
    let mut archive = zip::ZipArchive::new(Cursor::new(result)).unwrap();
    let mut restored_docx = Vec::new();
    archive
        .by_name("work.docx")
        .unwrap()
        .read_to_end(&mut restored_docx)
        .unwrap();
    let mut docx = zip::ZipArchive::new(Cursor::new(restored_docx)).unwrap();
    let mut restored_xml = String::new();
    docx.by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut restored_xml)
        .unwrap();
    assert_eq!(restored_xml, xml.replace("   id = ", " id="));
}

#[test]
fn zip_check_keeps_bad_members_and_writes_valid_changes() {
    use std::io::{Cursor, Read, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let broken: &[(&str, &[u8])] = &[
        ("bad.png.mcmeta", b"{\"animation\":{}}\n}"),
        ("bad.xml", b"<root>"),
    ];
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for &(name, data) in broken {
        zip.start_file(name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.start_file("good.json", options).unwrap();
    let good = format!("[ {} 0 ]", " 1, ".repeat(100));
    zip.write_all(good.as_bytes()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("pack.zip");
    fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();

    let run = cli(&[name(&path), "-fcv"]);
    let log = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{log}");
    assert!(log.contains("preserved entries skipped"), "{log}");
    let mut result = zip::ZipArchive::new(Cursor::new(fs::read(&path).unwrap())).unwrap();
    for &(name, data) in broken {
        let mut member = result.by_name(name).unwrap();
        assert_eq!(member.compression(), zip::CompressionMethod::Stored);
        let mut bytes = Vec::new();
        member.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, data);
    }
    let mut output = String::new();
    result
        .by_name("good.json")
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert_eq!(output, good.replace(' ', ""));
}
