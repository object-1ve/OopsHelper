//! Caret blink timing state machine for `TextInput`.

pub(super) const BLINK_INTERVAL_MS: u64 = 530;
pub(super) const BLINK_ACTIVE_TICK_MS: u64 = 50;
pub(super) const BLINK_IDLE_POLL_MS: u64 = 180;

/// Pure caret-blink state machine: toggles visibility every
/// `BLINK_INTERVAL_MS` while active and restarts the phase whenever the
/// input's epoch changes (typing, caret move, click).
#[derive(Default)]
pub(super) struct BlinkClock {
    elapsed_ms: u64,
    last_epoch: u64,
    was_active: bool,
}

impl BlinkClock {
    /// Returns `Some(new_visible)` when visibility should flip.
    pub(super) fn tick(
        &mut self,
        active: bool,
        epoch: u64,
        visible: bool,
        tick_ms: u64,
    ) -> Option<bool> {
        if !active {
            self.elapsed_ms = 0;
            self.last_epoch = epoch;
            self.was_active = false;
            return (!visible).then_some(true);
        }
        if !self.was_active {
            self.was_active = true;
            self.elapsed_ms = 0;
            self.last_epoch = epoch;
            return (!visible).then_some(true);
        }
        if epoch != self.last_epoch {
            self.last_epoch = epoch;
            self.elapsed_ms = 0;
            return (!visible).then_some(true);
        }
        self.elapsed_ms += tick_ms;
        if self.elapsed_ms >= BLINK_INTERVAL_MS {
            self.elapsed_ms = 0;
            return Some(!visible);
        }
        None
    }
}
