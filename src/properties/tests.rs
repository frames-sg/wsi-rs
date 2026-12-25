use super::*;

#[test]
fn insert_and_get() {
    let mut props = Properties::new();
    props.insert("openslide.vendor", "aperio");
    assert_eq!(props.vendor(), Some("aperio"));
    assert_eq!(props.get("missing"), None);
}

#[test]
fn mpp_parsing() {
    let mut props = Properties::new();
    props.insert("openslide.mpp-x", "0.2528");
    props.insert("openslide.mpp-y", "0.2528");
    let (x, y) = props.mpp().unwrap();
    assert!((x - 0.2528).abs() < 1e-6);
    assert!((y - 0.2528).abs() < 1e-6);
}

#[test]
fn physical_metadata_rejects_non_positive_and_non_finite_values() {
    for invalid in ["0", "-1", "NaN", "inf"] {
        let mut props = Properties::new();
        props.insert("openslide.mpp-x", invalid);
        props.insert("openslide.mpp-y", "0.25");
        props.insert("openslide.objective-power", invalid);
        assert_eq!(props.mpp(), None, "mpp value {invalid}");
        assert_eq!(props.objective_power(), None, "objective value {invalid}");
    }
}

#[test]
fn background_color_default_white() {
    let props = Properties::new();
    assert_eq!(props.background_color(), [255, 255, 255]);
}

#[test]
fn background_color_hex() {
    let mut props = Properties::new();
    props.insert("openslide.background-color", "#FF0000");
    assert_eq!(props.background_color(), [255, 0, 0]);
}

#[test]
fn background_color_ignores_malformed_values() {
    // The last value is six bytes with a character straddling two pairs.
    for malformed in ["", "#FFF", "#GG0000", "#FF00000", "a\u{e9}123"] {
        let mut props = Properties::new();
        props.insert("openslide.background-color", malformed);
        assert_eq!(props.background_color(), [255, 255, 255], "{malformed:?}");
    }
}

#[test]
fn rgb_hex_parses_six_digits_only() {
    assert_eq!(parse_rgb_hex("0a1B2c"), Some([0x0a, 0x1b, 0x2c]));
    assert_eq!(parse_rgb_hex("#0a1B2c"), None);
    assert_eq!(parse_rgb_hex("0a1B2"), None);
    assert_eq!(parse_rgb_hex("\u{e9}\u{e9}\u{e9}"), None);
}

#[test]
fn names_sorted() {
    let mut props = Properties::new();
    props.insert("z.last", "1");
    props.insert("a.first", "2");
    let names = props.names();
    assert_eq!(names, vec!["a.first", "z.last"]);
}
