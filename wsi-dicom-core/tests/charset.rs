use wsi_dicom_core::CharacterSet;

#[test]
fn default_and_unicode_decoding_are_strict() {
    assert_eq!(
        CharacterSet::default().decode(b"Optical Path").unwrap(),
        "Optical Path"
    );
    assert!(CharacterSet::default().decode(&[0xFF]).is_err());

    let utf8 = CharacterSet::from_bytes(b"ISO_IR 192 ").unwrap();
    assert_eq!(utf8.decode("蛍光".as_bytes()).unwrap(), "蛍光");
    assert!(utf8.decode(&[0xC0, 0x80]).is_err());
}

#[test]
fn decodes_single_byte_and_chinese_values() {
    let latin = CharacterSet::from_bytes(b"ISO_IR 100").unwrap();
    assert_eq!(latin.decode(b"caf\xE9").unwrap(), "café");

    let gbk = CharacterSet::from_bytes(b"GBK").unwrap();
    assert_eq!(gbk.decode(b"\xD6\xD0\xCE\xC4").unwrap(), "中文");

    let gb18030 = CharacterSet::from_bytes(b"GB18030").unwrap();
    assert_eq!(gb18030.decode(b"\x94\x39\xFC\x36").unwrap(), "😀");

    let korean = CharacterSet::from_bytes(b"ISO_IR 149").unwrap();
    assert_eq!(korean.decode(b"\xB0\xA1").unwrap(), "가");
}

#[test]
fn decodes_dicom_annex_japanese_and_korean_names() {
    let japanese = CharacterSet::from_bytes(b"\\ISO 2022 IR 87").unwrap();
    let japanese_name =
        b"Yamada^Tarou=\x1b$B;3ED\x1b(B^\x1b$BB@O:\x1b(B=\x1b$B$d$^$@\x1b(B^\x1b$B$?$m$&\x1b(B";
    assert_eq!(
        japanese.decode(japanese_name).unwrap(),
        "Yamada^Tarou=山田^太郎=やまだ^たろう"
    );

    let korean = CharacterSet::from_bytes(b"\\ISO 2022 IR 149").unwrap();
    let korean_name = b"Hong^Gildong=\x1b$)C\xFB\xF3^\x1b$)C\xD1\xCE\xD4\xD7=\x1b$)C\xC8\xAB^\x1b$)C\xB1\xE6\xB5\xBF";
    assert_eq!(
        korean.decode(korean_name).unwrap(),
        "Hong^Gildong=洪^吉洞=홍^길동"
    );
}

#[test]
fn code_extensions_preserve_the_declared_initial_sets() {
    let japanese = CharacterSet::from_bytes(b"ISO 2022 IR 13\\ISO 2022 IR 87").unwrap();
    assert_eq!(
        japanese.decode(b"\x1b)I\xD4\xCF\x1b$B;3ED\x1b(B").unwrap(),
        "ﾔﾏ山田"
    );
    assert_eq!(japanese.decode(b"\x1b$B^!\x1b(B").unwrap(), "沺");

    let korean = CharacterSet::from_bytes(b"ISO 2022 IR 100\\ISO 2022 IR 149").unwrap();
    assert_eq!(
        korean.decode(b"caf\xE9=\x1b$)C\xB0\xA1\x1b-A").unwrap(),
        "café=가"
    );
}

#[test]
fn rejects_undeclared_or_malformed_code_extensions() {
    assert!(CharacterSet::from_bytes(b"ISO 2022 IR 149\\ISO 2022 IR 100").is_err());
    let japanese = CharacterSet::from_bytes(b"\\ISO 2022 IR 87").unwrap();
    assert!(japanese
        .decode(b"\x1b)I\xD4")
        .unwrap_err()
        .to_string()
        .contains("undeclared"));

    let korean = CharacterSet::from_bytes(b"\\ISO 2022 IR 149").unwrap();
    assert!(korean
        .decode(b"A\x1b$A")
        .unwrap_err()
        .to_string()
        .contains("unsupported"));
    assert!(korean
        .decode(b"A^\xB0\xA1")
        .unwrap_err()
        .to_string()
        .contains("no active"));
}

#[test]
fn iso_ir_13_admits_only_jis_x0201_bytes() {
    let katakana = CharacterSet::from_bytes(b"ISO_IR 13").unwrap();
    assert_eq!(katakana.decode(b"\xD4\xCF").unwrap(), "ﾔﾏ");
    assert!(katakana.decode(b"\x8A\xBF").is_err());
}

#[test]
fn direct_encoding_is_strict_and_round_trips() {
    assert_eq!(
        CharacterSet::default().encode("Optical Path").unwrap(),
        b"Optical Path"
    );
    assert!(CharacterSet::default().encode("蛍光").is_err());

    let latin = CharacterSet::from_bytes(b"ISO_IR 100").unwrap();
    assert_eq!(latin.encode("café").unwrap(), b"caf\xE9");
    assert!(latin.encode("😀").is_err());

    let katakana = CharacterSet::from_bytes(b"ISO_IR 13").unwrap();
    assert_eq!(katakana.encode("ﾔﾏ").unwrap(), b"\xD4\xCF");
    assert!(katakana.encode("漢").is_err());

    let gbk = CharacterSet::from_bytes(b"GBK").unwrap();
    assert_eq!(gbk.encode("中文").unwrap(), b"\xD6\xD0\xCE\xC4");
    let gb18030 = CharacterSet::from_bytes(b"GB18030").unwrap();
    assert_eq!(gb18030.encode("😀").unwrap(), b"\x94\x39\xFC\x36");
}

#[test]
fn iso2022_encoding_is_canonical_and_resets_at_boundaries() {
    let japanese = CharacterSet::from_bytes(b"ISO 2022 IR 13\\ISO 2022 IR 87").unwrap();
    let encoded = japanese.encode("ﾔﾏ山田").unwrap();
    assert_eq!(encoded, b"\xD4\xCF\x1B$B;3ED\x1B(B");
    assert_eq!(japanese.decode(&encoded).unwrap(), "ﾔﾏ山田");

    let latin_korean = CharacterSet::from_bytes(b"ISO 2022 IR 100\\ISO 2022 IR 149").unwrap();
    let encoded = latin_korean.encode("café=가").unwrap();
    assert_eq!(encoded, b"caf\xE9=\x1B$)C\xB0\xA1\x1B-A");
    assert_eq!(latin_korean.decode(&encoded).unwrap(), "café=가");

    let korean = CharacterSet::from_bytes(b"\\ISO 2022 IR 149").unwrap();
    let encoded = korean.encode("가^가").unwrap();
    assert_eq!(encoded, b"\x1B$)C\xB0\xA1^\x1B$)C\xB0\xA1");
    assert_eq!(korean.decode(&encoded).unwrap(), "가^가");
}
