use super::*;

// Reference canvases rendered in memory using 460fbe8's original
// motion/garden/{pixels,sprout,visitors}.ts at frame/12 seconds.
// Hash the entire 140x34 canvas row-major, including transparent pixels.
fn frame_hash(sprite: Sprite) -> u32 {
    sprite
        .pixels
        .iter()
        .flatten()
        .fold(2166136261u32, |acc, rgb| (acc ^ rgb).wrapping_mul(16777619))
}

#[test]
fn reference_pixels_match_each_visitor_across_the_animation() {
    for (paint, expected) in [
        (
            sprout::draw as fn(f64) -> Sprite,
            [
                0x983d89cb, 0x2a62b7b9, 0x7b12d7b1, 0xe718bba2, 0x7067bf1b, 0x14c6151f, 0x54868c2a,
                0xdc4f8560, 0xdb38e279,
            ],
        ),
        (
            visitors::moth,
            [
                0xcbfae4d5, 0x1f1a4261, 0x93ceaa2b, 0xc4f95b93, 0x9cb8b6a7, 0x3b5a5fe1, 0x757c07f9,
                0x2b403edd, 0x5883c0b1,
            ],
        ),
        (
            visitors::snail,
            [
                0xe6a4f6bc, 0x94ba4fd2, 0x9cd72d13, 0x2ec294b7, 0x0f135a88, 0x397948ff, 0x45a7d39f,
                0xb93b66aa, 0xada9a522,
            ],
        ),
    ] {
        let rendered = [0, 27, 48, 62, 90, 125, 160, 212, 248]
            .map(|frame| frame_hash(paint(frame as f64 / 12.)));
        assert_eq!(rendered, expected);
    }
}

#[test]
fn stable_chat_selection_and_integer_display_pixels() {
    assert_eq!(species(""), Species::Sprout);
    assert_eq!(species("chat+🧪2"), Species::Sprout);
    assert_eq!(species("chat+🧪3"), Species::Snail);
    assert_eq!(species("chat+🧪4"), Species::Moth);
    let mark = pos2(322.25, 220.5);
    for scale in [1., 1.25, 1.5, 2.] {
        let mesh = sprout::draw(0.).mesh(mark, scale);
        assert!(!mesh.vertices.is_empty());
        for v in mesh.vertices {
            let at = v.pos.to_vec2() * scale;
            assert!((at - at.round()).length() < 0.001);
            assert!(v.pos.y < mark.y - 17.);
        }
    }
}

#[test]
fn starts_at_the_first_pose_and_pauses_between_visible_frames() {
    let mut clock = Clock::default();
    assert_eq!(clock.tick(1, 25., true), 0.);
    assert_eq!(clock.tick(2, 25.05, true), 0.);
    let pose = clock.tick(3, 25.09, true);
    assert_eq!(pose, 1. / 12.);
    assert_eq!(clock.tick(4, 25.19, false), pose);
    assert_eq!(clock.tick(5, 105., true), pose);
    assert_eq!(clock.tick(10, 110., true), 0.);
}
