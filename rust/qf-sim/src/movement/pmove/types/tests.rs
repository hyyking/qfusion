use super::*;

#[test]
fn clipping_never_increases_speed() {
    let velocity = Vec3::new(-10.0, 5.0, 0.0);
    let clipped = clip_velocity(velocity, Vec3::X * 1.5, 1.01);
    assert!(clipped.length() <= velocity.length());
}
