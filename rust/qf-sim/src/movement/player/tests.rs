use super::*;

fn test_player() -> NoclipPlayer {
    NoclipPlayer {
        position: Vec3::ZERO,
        view_angles: ViewAngles::ZERO,
    }
}

#[test]
fn noclip_moves_forward_at_fixed_speed_without_collision() {
    let mut player = test_player();
    let command = PlayerCommand {
        forward: 1.0,
        ..Default::default()
    };
    for _ in 0..TICK_RATE_HZ {
        player.step(command).unwrap();
    }
    assert!((player.position[0] - NOCLIP_SPEED).abs() < 0.001);
    assert!(player.position[1].abs() < 0.001);
    assert!(player.position[2].abs() < 0.001);
    player
        .step(PlayerCommand {
            up: 1.0,
            ..Default::default()
        })
        .unwrap();
    assert!((player.position[2] - NOCLIP_SPEED / TICK_RATE_HZ as f32).abs() < 1e-5);
}

#[test]
fn view_angles_direct_movement_and_diagonal_speed() {
    let mut player = test_player();
    player
        .step(PlayerCommand {
            forward: 1.0,
            view_angles: ViewAngles::new(0.0, 90.0, 0.0),
            ..Default::default()
        })
        .unwrap();
    assert!(player.position[0].abs() < 1e-5);
    assert!((player.position[1] - NOCLIP_SPEED / TICK_RATE_HZ as f32).abs() < 1e-5);
    assert_eq!(player.view_angles, ViewAngles::new(0.0, 90.0, 0.0));

    let mut diagonal = test_player();
    diagonal
        .step(PlayerCommand {
            forward: 1.0,
            right: 1.0,
            ..Default::default()
        })
        .unwrap();
    assert!((diagonal.position.length() - NOCLIP_SPEED / TICK_RATE_HZ as f32).abs() < 1e-5);
}

#[test]
fn rejects_non_finite_commands_without_changing_player() {
    let mut player = test_player();
    let before = player;
    assert_eq!(
        player.step(PlayerCommand {
            forward: f32::NAN,
            ..Default::default()
        }),
        Err(StepError::NonFiniteInput)
    );
    assert_eq!(player, before);
}
