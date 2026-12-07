//! The resource compiler consumes these records verbatim for both Windows binaries.
#![allow(clippy::disallowed_types)]
include!("../../../../build-support/resource_script.rs");

#[test]
fn resource_compiler_receives_the_binary_identity_and_release_version() {
    for (bin, description) in [
        ("tamma", "Tamma command-line tool"),
        ("tammad", "Tamma background service"),
    ] {
        let script = resource_script(
            bin,
            description,
            "C:/source tree/icon.ico",
            "1.23.4-beta",
            [1, 23, 4],
        );
        let records: Vec<_> = script.lines().map(str::trim).collect();
        for field in [
            r#"1 ICON "C:/source tree/icon.ico""#.into(),
            "FILEVERSION 1,23,4,0".into(),
            "PRODUCTVERSION 1,23,4,0".into(),
            format!(r#"VALUE "FileDescription", "{description}""#),
            format!(r#"VALUE "InternalName", "{bin}""#),
            format!(r#"VALUE "OriginalFilename", "{bin}.exe""#),
            r#"VALUE "ProductName", "Tamma""#.into(),
            r#"VALUE "FileVersion", "1.23.4-beta""#.into(),
            r#"VALUE "ProductVersion", "1.23.4-beta""#.into(),
        ] {
            assert!(records.contains(&field.as_str()), "missing {field}");
        }
    }
}
