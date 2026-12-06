use super::parse_range;

#[test]
fn range_accepts_open_and_bounded_suffixes() {
    assert_eq!(parse_range("bytes=3-", 10), Ok((3, 9)));
    assert_eq!(parse_range("bytes=3-7", 10), Ok((3, 7)));
    assert!(parse_range("bytes=8-3", 10).is_err());
    assert!(parse_range("bytes=3-10", 10).is_err());
}
