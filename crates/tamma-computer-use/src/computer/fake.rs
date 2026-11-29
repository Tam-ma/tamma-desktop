//! A deterministic in-memory desktop for tests and demos.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use super::backend::*;
use crate::audit::lock;
use crate::error::{CuError, Result};

/// One effect the fake desktop received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeEffect {
    Perform(u64, String, AxAction),
    Inject(u64, InputEvent),
}

#[derive(Debug, Default)]
struct State {
    windows: Vec<WindowInfo>,
    elements: HashMap<u64, Vec<AxElement>>,
    focused: Option<u64>,
    /// window -> (overlay window id) covering everything.
    covered_by: HashMap<u64, u64>,
    human: VecDeque<HumanSignal>,
    effects: Vec<FakeEffect>,
    pressed: BTreeSet<String>,
    frame_seq: u64,
    hooks: Option<SafetyHooks>,
    isolated: bool,
}

/// The fake desktop; clones share state.
#[derive(Debug, Clone, Default)]
pub struct FakeDesktop {
    state: Arc<Mutex<State>>,
}

impl FakeDesktop {
    pub fn new() -> Self {
        FakeDesktop::default()
    }

    /// Adds a window with its elements; the first window added gets focus.
    pub fn add_window(&self, window: WindowInfo, elements: Vec<AxElement>) {
        let mut st = lock(&self.state);
        if st.focused.is_none() {
            st.focused = Some(window.window_id);
        }
        st.elements.insert(window.window_id, elements);
        st.windows.push(window);
    }

    pub fn remove_window(&self, window_id: u64) {
        let mut st = lock(&self.state);
        st.windows.retain(|w| w.window_id != window_id);
        st.elements.remove(&window_id);
    }

    pub fn replace_process(&self, window_id: u64, process: ProcessInstance) {
        if let Some(w) = lock(&self.state)
            .windows
            .iter_mut()
            .find(|w| w.window_id == window_id)
        {
            w.process = process;
        }
    }

    pub fn focus(&self, window_id: u64) {
        lock(&self.state).focused = Some(window_id);
    }

    pub fn cover(&self, window_id: u64, overlay_id: u64) {
        lock(&self.state).covered_by.insert(window_id, overlay_id);
    }

    pub fn uncover(&self, window_id: u64) {
        lock(&self.state).covered_by.remove(&window_id);
    }

    /// Queues a human / environment signal for the broker's next poll.
    pub fn human(&self, signal: HumanSignal) {
        lock(&self.state).human.push_back(signal);
    }

    /// Simulates synthetic keys left pressed mid-chord.
    pub fn simulate_pressed(&self, keys: &[&str]) {
        let mut st = lock(&self.state);
        for k in keys {
            st.pressed.insert((*k).to_owned());
        }
    }

    pub fn pressed(&self) -> Vec<String> {
        lock(&self.state).pressed.iter().cloned().collect()
    }

    pub fn effects(&self) -> Vec<FakeEffect> {
        lock(&self.state).effects.clone()
    }

    pub fn set_hooks(&self, hooks: SafetyHooks) {
        lock(&self.state).hooks = Some(hooks);
    }

    pub fn set_isolated(&self, isolated: bool) {
        lock(&self.state).isolated = isolated;
    }

    fn require_window(st: &State, window_id: u64) -> Result<()> {
        if st.windows.iter().any(|w| w.window_id == window_id) {
            Ok(())
        } else {
            Err(CuError::not_found("window is gone"))
        }
    }
}

impl DesktopBackend for FakeDesktop {
    fn adapter(&self) -> AdapterKind {
        AdapterKind::Fake
    }

    fn availability(&self) -> std::result::Result<(), String> {
        Ok(())
    }

    fn safety_hooks(&self) -> SafetyHooks {
        lock(&self.state).hooks.unwrap_or(SafetyHooks {
            kill_switch: true,
            pause_on_human_input: true,
            capture_boundary: true,
        })
    }

    fn isolated(&self) -> bool {
        lock(&self.state).isolated
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(lock(&self.state).windows.clone())
    }

    fn focused_window(&self) -> Result<Option<u64>> {
        Ok(lock(&self.state).focused)
    }

    fn ax_tree(&self, window_id: u64) -> Result<Vec<AxElement>> {
        let st = lock(&self.state);
        Self::require_window(&st, window_id)?;
        Ok(st.elements.get(&window_id).cloned().unwrap_or_default())
    }

    fn capture(&self, window_id: u64) -> Result<WindowFrame> {
        let mut st = lock(&self.state);
        Self::require_window(&st, window_id)?;
        st.frame_seq += 1;
        let w = st
            .windows
            .iter()
            .find(|w| w.window_id == window_id)
            .map(|w| w.bounds)
            .ok_or_else(|| CuError::not_found("window is gone"))?;
        Ok(WindowFrame {
            window_id,
            seq: st.frame_seq,
            width: w.width,
            height: w.height,
        })
    }

    fn hit_test(&self, window_id: u64, x: i32, y: i32) -> Result<HitTest> {
        let st = lock(&self.state);
        Self::require_window(&st, window_id)?;
        if let Some(overlay) = st.covered_by.get(&window_id) {
            return Ok(HitTest {
                window_id: *overlay,
                element_id: None,
                occluded: true,
            });
        }
        let element = st.elements.get(&window_id).and_then(|els| {
            els.iter()
                .find(|e| {
                    let b = e.bounds;
                    x >= b.x
                        && y >= b.y
                        && x < b.x + i32::try_from(b.width).unwrap_or(0)
                        && y < b.y + i32::try_from(b.height).unwrap_or(0)
                })
                .map(|e| e.element_id.clone())
        });
        Ok(HitTest {
            window_id,
            element_id: element,
            occluded: false,
        })
    }

    fn perform(&self, window_id: u64, element_id: &str, action: &AxAction) -> Result<()> {
        let mut st = lock(&self.state);
        Self::require_window(&st, window_id)?;
        if let (AxAction::SetValue(v), Some(els)) = (action, st.elements.get_mut(&window_id)) {
            if let Some(e) = els.iter_mut().find(|e| e.element_id == element_id) {
                e.value = Some(v.clone());
            }
        }
        st.effects.push(FakeEffect::Perform(
            window_id,
            element_id.to_owned(),
            action.clone(),
        ));
        Ok(())
    }

    fn inject(&self, window_id: u64, event: &InputEvent) -> Result<()> {
        let mut st = lock(&self.state);
        Self::require_window(&st, window_id)?;
        st.effects
            .push(FakeEffect::Inject(window_id, event.clone()));
        Ok(())
    }

    fn release_all(&self) -> Result<Vec<String>> {
        let mut st = lock(&self.state);
        let released: Vec<String> = st.pressed.iter().cloned().collect();
        st.pressed.clear();
        Ok(released)
    }

    fn poll_human(&self) -> Vec<HumanSignal> {
        lock(&self.state).human.drain(..).collect()
    }
}
