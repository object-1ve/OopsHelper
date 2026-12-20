use super::blink::BlinkClock;
use super::*;

#[test]
fn paste_sanitizes_newlines() {
    assert_eq!(sanitize_pasted_text("a\r\nb\nc"), "a  b c");
    assert_eq!(sanitize_pasted_text("plain"), "plain");
}

#[test]
fn blink_clock_toggles_and_resets_on_activity() {
    let mut clock = BlinkClock::default();
    let mut visible = true;
    // First tick activates without toggling.
    assert_eq!(clock.tick(true, 0, visible, 0), None);
    for _ in 0..10 {
        assert_eq!(clock.tick(true, 0, visible, 50), None);
    }
    assert_eq!(clock.tick(true, 0, visible, 50), Some(false));
    visible = false;
    for _ in 0..10 {
        assert_eq!(clock.tick(true, 0, visible, 50), None);
    }
    assert_eq!(clock.tick(true, 0, visible, 50), Some(true));
    visible = true;

    // Caret activity (new epoch) restarts the blink interval.
    for _ in 0..8 {
        assert_eq!(clock.tick(true, 0, visible, 50), None);
    }
    assert_eq!(clock.tick(true, 1, visible, 0), None);
    for _ in 0..10 {
        assert_eq!(clock.tick(true, 1, visible, 50), None);
    }
    assert_eq!(clock.tick(true, 1, visible, 50), Some(false));
}

#[test]
fn blink_clock_restores_caret_when_inactive() {
    let mut clock = BlinkClock::default();
    assert_eq!(clock.tick(false, 0, false, 0), Some(true));
    assert_eq!(clock.tick(false, 0, true, 0), None);
}

#[test]
fn ctrl_shortcuts_are_registered() {
    let bindings = key_bindings();
    let has_ctrl = |key: &str| {
        bindings.iter().any(|binding| {
            binding.keystrokes().first().is_some_and(|keystroke| {
                let inner = keystroke.inner();
                inner.key == key
                    && inner.modifiers.control
                    && !inner.modifiers.platform
                    && !inner.modifiers.alt
                    && !inner.modifiers.shift
            })
        })
    };
    assert!(has_ctrl("v"), "ctrl-v paste binding missing");
    assert!(has_ctrl("c"), "ctrl-c copy binding missing");
    assert!(has_ctrl("x"), "ctrl-x cut binding missing");
    assert!(has_ctrl("a"), "ctrl-a select-all binding missing");
    assert!(bindings.iter().any(|binding| {
        binding
            .keystrokes()
            .first()
            .is_some_and(|keystroke| keystroke.inner().key == "escape")
    }));
}
