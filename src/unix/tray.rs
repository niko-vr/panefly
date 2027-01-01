use crate::safety::KillSwitch;

pub struct Hooks {
    pub busy: Box<dyn Fn() -> Option<bool> + Send>,
    pub close_all: Box<dyn Fn() + Send>,
}

pub fn spawn(_hooks: Hooks) {
    // StatusNotifier / NSStatusItem tray is not wired. The daemon still runs headless.
    let _ = KillSwitch::new();
}

pub fn remove() {}

pub fn focus_viewer() -> bool {
    false
}
