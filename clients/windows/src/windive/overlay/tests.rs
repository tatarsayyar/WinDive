use crate::i18n::Lang;
use super::*;

#[test]
fn overlay_controls_and_surfaces_render_premultiplied() {
    let _runtime = render::Runtime::start().unwrap();
    for w in [254, 318, 508] {
        assert_eq!(control_action(w / 3, w), crate::ui::RESTORE_MAIN);
        assert_eq!(control_action(w * ribbon::STOP / ribbon::WIDTH, w), END_SESSION);
        assert_eq!(control_action(w * ribbon::CLOSE / ribbon::WIDTH, w), POWER);
    }
    let dark = Surface::floating(2, Lang::Ru, 1.5, 0, 0., 0., false, false).unwrap();
    let light = Surface::floating(2, Lang::Ru, 1.5, 0, 0., 0., false, true).unwrap();
    assert_eq!(dark.size, light.size);
    assert_ne!(dark.bytes(), light.bytes());
    let bubble = Surface::bubble("Готово", Kind::Answer, Lang::Ru, 1.25, 1000, 600).unwrap();
    assert!(bubble.bytes().chunks_exact(4).all(|p| p[..3].iter().all(|&v| v <= p[3])));
    let (_, mark) = Surface::animated(Mark::Rect([20, 20, 140, 60]), 1.25, "Здесь", RECT { left: 0, top: 0, right: 800, bottom: 600 }, render::REVEAL_MS).unwrap();
    assert!(mark.bytes().chunks_exact(4).any(|p| p[3] > 200));
    assert_eq!(answer_ms("ёж"), 5120);
}
