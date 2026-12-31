mod common;

use ai_council::compat::{
    decode_surrogate, is_printable, json_dumps, percent_encode, repr_str, round_half_even, shell_quote,
    splitlines, thousands,
};
use serde_json::json;

// The expected values below were produced by Python 3.14 from the same inputs.

#[test]
fn json_dumps_matches_python_defaults() {
    assert_eq!(json_dumps(&json!({})), "{}");
    assert_eq!(json_dumps(&json!([])), "[]");
    assert_eq!(json_dumps(&json!(null)), "null");
    assert_eq!(json_dumps(&json!(true)), "true");
    assert_eq!(json_dumps(&json!(false)), "false");
    assert_eq!(
        json_dumps(&json!({"x": [1, 2, 3], "y": {}})),
        r#"{"x": [1, 2, 3], "y": {}}"#
    );
    assert_eq!(
        json_dumps(&json!(9223372036854775807_i64)),
        "9223372036854775807"
    );
    assert_eq!(
        json_dumps(&json!(18446744073709551615_u64)),
        "18446744073709551615"
    );
}

#[test]
fn json_dumps_escapes_strings_like_python() {
    let value = json!({
        "a": "b",
        "é": [1.0, true, null, "\u{2028}\u{0000}\u{007f}\n\t\"\\/"],
        "😀": 2,
    });
    let expected = r#"{"a": "b", "\u00e9": [1.0, true, null, "\u2028\u0000\u007f\n\t\"\\/"], "\ud83d\ude00": 2}"#;
    assert_eq!(json_dumps(&value), expected);
    assert_eq!(json_dumps(&json!("\u{08}\u{0c}")), r#""\b\f""#);
}

#[test]
fn json_dumps_formats_floats_like_python() {
    let cases: &[(f64, &str)] = &[
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (1.0, "1.0"),
        (1.5, "1.5"),
        (123456789.0, "123456789.0"),
        (1e20, "1e+20"),
        (1e19, "1e+19"),
        (1e16, "1e+16"),
        (1e15, "1000000000000000.0"),
        (1e-4, "0.0001"),
        (1e-5, "1e-05"),
        (1.2e-7, "1.2e-07"),
        (1.2345678901234567, "1.2345678901234567"),
        (-2.5, "-2.5"),
        (3.5, "3.5"),
        (1e100, "1e+100"),
        (5e-324, "5e-324"),
        (2.2250738585072014e-308, "2.2250738585072014e-308"),
        (123.456, "123.456"),
        (1e21, "1e+21"),
        (9007199254740992.0, "9007199254740992.0"),
        (834371945472649.2, "834371945472649.2"),
        (834371945472649.3, "834371945472649.2"),
    ];
    for (input, expected) in cases {
        assert_eq!(json_dumps(&json!(input)), *expected, "input {input:?}");
    }
}

#[test]
fn is_printable_matches_python() {
    let printable = [' ', 'a', '~', 'é', '😀', '中', '\u{0301}', '€'];
    let nonprintable = [
        '\n', '\t', '\r', '\0', '\u{1f}', '\u{7f}', '\u{00a0}', '\u{2028}', '\u{2029}', '\u{00ad}',
        '\u{200b}', '\u{e000}', '\u{0378}',
    ];
    for ch in printable {
        assert!(is_printable(ch), "{ch:?} should be printable");
    }
    for ch in nonprintable {
        assert!(!is_printable(ch), "{ch:?} should not be printable");
    }
}

#[test]
fn splitlines_matches_python() {
    let all = "a\nb\r\nc\rd\x0be\x0cf\x1cg\x1dh\x1ei\u{85}j\u{2028}k\u{2029}l";
    assert_eq!(
        splitlines(all),
        vec!["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"]
    );
    assert_eq!(splitlines(""), Vec::<&str>::new());
    assert_eq!(splitlines("a\n"), vec!["a"]);
    assert_eq!(splitlines("\n"), vec![""]);
    assert_eq!(splitlines("a\n\n"), vec!["a", ""]);
    assert_eq!(splitlines("\r\n"), vec![""]);
    assert_eq!(splitlines("a\r\nb"), vec!["a", "b"]);
    assert_eq!(splitlines("a\u{2028}b\u{2029}c"), vec!["a", "b", "c"]);
}

#[test]
fn repr_str_matches_python() {
    let cases: &[(&str, &str)] = &[
        ("", "''"),
        ("abc", "'abc'"),
        ("a b", "'a b'"),
        ("a'b", "\"a'b\""),
        ("a\"b", "'a\"b'"),
        ("a'b\"c", "'a\\'b\"c'"),
        ("a\nb", "'a\\nb'"),
        ("a\\b", "'a\\\\b'"),
        ("\t\r", "'\\t\\r'"),
        ("é", "'é'"),
        ("😀", "'😀'"),
        ("\0", "'\\x00'"),
        ("\u{7f}", "'\\x7f'"),
        ("\u{b}", "'\\x0b'"),
        ("\u{2028}", "'\\u2028'"),
        ("\u{e0001}", "'\\U000e0001'"),
    ];
    for (input, expected) in cases {
        assert_eq!(repr_str(input), *expected, "input {input:?}");
    }
}

#[test]
fn shell_quote_matches_python() {
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("abc_@%+=:,./-"), "abc_@%+=:,./-");
    assert_eq!(shell_quote("a b"), "'a b'");
    assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
    assert_eq!(shell_quote("é"), "'é'");
    assert_eq!(shell_quote("a\nb"), "'a\nb'");
}

#[test]
fn thousands_matches_python() {
    let cases: &[(i64, &str)] = &[
        (0, "0"),
        (1, "1"),
        (-1, "-1"),
        (999, "999"),
        (1000, "1,000"),
        (1234567, "1,234,567"),
        (-1234567, "-1,234,567"),
        (1000000, "1,000,000"),
        (i64::MIN, "-9,223,372,036,854,775,808"),
    ];
    for (input, expected) in cases {
        assert_eq!(thousands(*input), *expected, "input {input}");
    }
}

#[test]
fn round_half_even_matches_python() {
    let cases: &[(f64, i64)] = &[
        (0.0, 0),
        (-0.0, 0),
        (0.5, 0),
        (1.5, 2),
        (2.5, 2),
        (3.5, 4),
        (-0.5, 0),
        (-1.5, -2),
        (-2.5, -2),
        (-3.5, -4),
        (2.675, 3),
        (0.15, 0),
        (2.4999999, 2),
        (123456789.5, 123456790),
    ];
    for (input, expected) in cases {
        assert_eq!(round_half_even(*input), *expected, "input {input}");
    }
}

#[test]
fn percent_encode_matches_python() {
    let cases: &[(&str, &str, &str)] = &[
        ("", "/", ""),
        ("a b/c?d", "/", "a%20b/c%3Fd"),
        ("a b/c?d", "", "a%20b%2Fc%3Fd"),
        ("é/😀", "/", "%C3%A9/%F0%9F%98%80"),
        ("~_.-!*'()", "/", "~_.-%21%2A%27%28%29"),
        ("\0\u{ff}", "/", "%00%C3%BF"),
        ("feature/a b&c=d", "/", "feature/a%20b%26c%3Dd"),
    ];
    for (input, safe, expected) in cases {
        assert_eq!(percent_encode(input, safe), *expected, "input {input:?}");
    }
}

#[test]
fn decode_surrogate_handles_utf8_and_invalid_bytes() {
    assert_eq!(decode_surrogate(b"hello"), "hello");
    assert_eq!(decode_surrogate("é😀".as_bytes()), "é😀");
    // Python's surrogateescape gives "a\udcffb" here; Rust strings cannot hold the
    // lone surrogate, so decode_surrogate uses U+FFFD as documented.
    assert_eq!(decode_surrogate(b"a\xffb"), "a\u{fffd}b");
    assert_eq!(decode_surrogate(b"a\xc3(b"), "a\u{fffd}(b");
    assert_eq!(
        decode_surrogate(b"line1\x80\nline2"),
        "line1\u{fffd}\nline2"
    );
    assert_eq!(decode_surrogate(&[0xc3]), "\u{fffd}");
}

#[test]
fn common_base_helpers_compile() {
    assert_eq!(
        common::base::KEY,
        concat!("AKIA", "ABCDEFGH", "ABCDEFGH")
    );
    assert_eq!(
        common::base::slice(),
        format!("aictest{}.slice", std::process::id())
    );
    let _ = common::base::sandbox_available();
    let _ = common::base::opencode_available();
}
