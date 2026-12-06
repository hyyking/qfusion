use super::Fnv;

#[test]
fn binary_hash_is_deterministic() {
    let encode = || {
        let mut hash = Fnv::new();
        hash.str("objective");
        hash.slice(&[1_i64, 2, 3], Fnv::i64_ref);
        hash.vec2([12.5, -3.25]);
        hash.0
    };
    assert_eq!(encode(), encode());
}

#[test]
fn signed_zero_has_canonical_float_bits() {
    let mut positive = Fnv::new();
    positive.f32_bits(0.0);
    positive.f64_bits(0.0);
    let mut negative = Fnv::new();
    negative.f32_bits(-0.0);
    negative.f64_bits(-0.0);
    assert_eq!(positive.0, negative.0);
}
