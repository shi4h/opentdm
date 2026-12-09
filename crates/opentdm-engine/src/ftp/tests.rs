use super::*;

#[test]
fn schemes_map_to_security_and_default_ports() {
    let plain = parse("ftp://example.com/a/b.bin").unwrap();
    assert_eq!((plain.security, plain.port), (Security::None, 21));
    let explicit = parse("ftpes://example.com/a.bin").unwrap();
    assert_eq!((explicit.security, explicit.port), (Security::Explicit, 21));
    let implicit = parse("ftps://example.com/a.bin").unwrap();
    assert_eq!((implicit.security, implicit.port), (Security::Implicit, 990));
}

#[test]
fn credentials_are_decoded_and_stripped_from_the_locator() {
    let raw = format!("ftp://{}:{}@example.com:2121/dir/f%20x.bin", "us%40er", "p%3Ass");
    let location = parse(&raw).unwrap();
    let credentials = location.credentials.clone().unwrap();
    assert_eq!(credentials.user, "us@er");
    assert_eq!(credentials.secret, "p:ss");
    assert_eq!(location.path, "/dir/f x.bin");
    let locator = redacted_locator(&raw).unwrap();
    assert!(!locator.contains("us%40er") && !locator.contains("p%3Ass") && !locator.contains('@'));
    assert!(!format!("{credentials:?} {location:?}").contains("p:ss"));
}

#[test]
fn rejects_other_schemes_directories_and_control_characters() {
    for raw in [
        "http://example.com/a.bin",
        "ftp://example.com",
        "ftp://example.com/dir/",
        "ftp://example.com/a%0D%0Ab",
        "ftp:///a.bin",
    ] {
        assert_eq!(parse(raw).unwrap_err().failure, Failure::InvalidInput, "{raw}");
    }
}
