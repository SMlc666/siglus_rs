// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at http://mozilla.org/MPL/2.0/.

//! Native blocking MWND selection. Its actual choice list, pointer capture,
//! result and delayed return are independent of SELBTN and stage GROUP.

use super::{CommandContext, Value, forms::stage, globals, input::VmMouseButton};

type Owner = (u32, i64, usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MwndChoice {
    pub slot: usize,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MwndWait {
    pub generation: u64,
    pub choices: Vec<MwndChoice>,
    pub hovered: Option<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectedMwnd {
    pub generation: u64,
    pub slot: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MwndTarget {
    owner: Owner,
    result: SelectedMwnd,
    viewport: (u32, u32),
}

#[derive(Default)]
pub(super) struct MwndInputLedger {
    sequence: u64,
    retired: bool,
    pointer: Option<MwndTarget>,
    releasing: Option<MwndTarget>,
    delivered: Option<MwndTarget>,
}

impl CommandContext {
    pub(super) fn start_observed_mwnd_wait(&mut self, owner: Owner) {
        self.invalidate_mwnd_pointer_proof();
        self.mwnd_input.sequence = self.mwnd_input.sequence.saturating_add(1);
        self.mwnd_input.retired = false;
        self.wait.wait_mwnd_selection(owner);
        if self.mwnd_input.sequence < u64::MAX {
            self.wait
                .stamp_mwnd_selection_wait(self.mwnd_input.sequence);
        }
    }

    fn observed_mwnd(&self, owner: Owner) -> Option<&globals::MwndState> {
        self.globals
            .stage_forms
            .get(&owner.0)?
            .mwnd_lists
            .get(&owner.1)?
            .get(owner.2)
    }

    fn mwnd_observation_owner(&self) -> Option<(Owner, u64)> {
        let (owner, generation) = self.wait.exclusive_mwnd_selection_wait()?;
        let m = self.observed_mwnd(owner)?;
        (generation == self.mwnd_input.sequence
            && !self.mwnd_input.retired
            && self.globals.focused_stage_mwnd == Some(owner)
            && self.has_active_mwnd_selection()
            && m.open
            && m.selection.is_some())
        .then_some((owner, generation))
    }

    pub fn observe_mwnd_wait_identity(&self) -> Option<u64> {
        self.mwnd_observation_owner()
            .map(|(_, generation)| generation)
    }

    pub(crate) fn mwnd_return_generation(&self) -> Option<u64> {
        self.observe_mwnd_wait_identity()
    }

    fn mwnd_pointer_owner(&self) -> Option<(Owner, u64)> {
        let (owner, generation) = self.mwnd_observation_owner()?;
        let selection = self.observed_mwnd(owner)?.selection.as_ref()?;
        (self.globals.system.active_flag
            && self.globals.system.messagebox_modal.is_none()
            && !self.globals.syscom.menu_open
            && !self.globals.syscom.msg_back_open
            && !self.globals.syscom.hide_mwnd.onoff
            // The ordinary SELBTN handler has priority only when a selector
            // is actually active/captured, not merely enabled by EXCALL.
            && !self.globals.selbtn.started
            && self.globals.selbtn.pressed_index.is_none()
            && self.globals.selbtn.decide_anime_type <= 0
            && self.globals.selbtn.close_anime_type <= 0
            && self.globals.focused_stage_group.is_none()
            && self.globals.focused_editbox.is_none()
            && self.globals.editbox_lists.is_empty()
            && self.pending_cursor_position.is_none()
            && !self.excall_state.ex_call_flag
            && !self.runtime_is_skipping()
            && !self.globals.syscom.read_skip.onoff
            && !self.globals.script.skip_trigger
            && !self.controller.has_held_action()
            && selection.choices.len() <= 128)
            .then_some((owner, generation))
    }

    fn mwnd_hit(&self) -> Option<MwndTarget> {
        let (owner, generation) = self.mwnd_pointer_owner()?;
        let slot = self.mwnd_choice_at_pointer()?;
        Some(MwndTarget {
            owner,
            result: SelectedMwnd { generation, slot },
            viewport: (self.screen_w, self.screen_h),
        })
    }

    pub fn observe_mwnd_wait(&self) -> Option<MwndWait> {
        let (owner, generation) = self.mwnd_pointer_owner()?;
        let m = self.observed_mwnd(owner)?;
        let sel = m.selection.as_ref()?;
        if self.decide_input.pointer_held
            || self.input.is_mouse_down(VmMouseButton::Left)
            || sel.pressed_index.is_some()
        {
            return None;
        }
        let mut choices = Vec::new();
        for slot in 0..sel.choices.len() {
            let Some((lx, ly)) = stage::mwnd_choice_hit_point(m, slot) else {
                continue;
            };
            let Some((x, y)) =
                self.ui
                    .observed_message_screen_point(lx, ly, self.screen_w, self.screen_h)
            else {
                continue;
            };
            let Some((actual_x, actual_y)) =
                self.ui
                    .message_local_point(x, y, self.screen_w, self.screen_h)
            else {
                continue;
            };
            if stage::mwnd_selection_hit(m, actual_x.floor() as i64, actual_y.floor() as i64)
                == Some(slot)
            {
                choices.push(MwndChoice { slot, x, y });
            }
        }
        if choices.is_empty() {
            return None;
        }
        let hovered = self.mwnd_hit().and_then(|hit| {
            choices
                .iter()
                .any(|c| c.slot == hit.result.slot)
                .then_some(hit.result.slot)
        });
        Some(MwndWait {
            generation,
            choices,
            hovered,
        })
    }

    pub(super) fn fresh_mwnd_target(&self) -> Option<MwndTarget> {
        let hit = self.mwnd_hit()?;
        self.observed_mwnd(hit.owner)?
            .selection
            .as_ref()?
            .pressed_index
            .is_none()
            .then_some(hit)
    }

    fn mwnd_press_matches(&self, target: MwndTarget) -> bool {
        self.decide_input.pointer_held
            && self.input.is_mouse_down(VmMouseButton::Left)
            && self.mwnd_hit() == Some(target)
            && self
                .observed_mwnd(target.owner)
                .and_then(|m| m.selection.as_ref())
                .is_some_and(|s| s.pressed_index == Some(target.result.slot))
    }

    pub(super) fn record_mwnd_press(&mut self, expected: Option<MwndTarget>) {
        self.mwnd_input.pointer = expected.filter(|t| self.mwnd_press_matches(*t));
    }

    pub fn observe_held_mwnd(&self) -> Option<SelectedMwnd> {
        let target = self.mwnd_input.pointer?;
        self.mwnd_press_matches(target).then_some(target.result)
    }

    pub(super) fn revalidate_mwnd_pointer(&mut self) {
        if self
            .mwnd_input
            .pointer
            .is_some_and(|t| !self.mwnd_press_matches(t))
        {
            self.mwnd_input.pointer = None;
        }
    }

    pub(crate) fn expire_mwnd_delivery(&mut self) {
        self.mwnd_input.delivered = None;
    }

    pub(super) fn invalidate_mwnd_pointer_proof(&mut self) {
        self.mwnd_input.pointer = None;
        self.mwnd_input.releasing = None;
        self.expire_mwnd_delivery();
    }

    pub(super) fn prepare_mwnd_release(&mut self, button: VmMouseButton, valid: bool) {
        self.expire_mwnd_delivery();
        let pointer = self.mwnd_input.pointer.take();
        self.mwnd_input.releasing = pointer
            .filter(|t| valid && button == VmMouseButton::Left && self.mwnd_press_matches(*t));
    }

    pub(super) fn record_mwnd_delivery(&mut self, owner: Owner, result: i64) {
        // Called only at the actual native successful decision, after it
        // cleared the owning window selection and queued its integer result.
        let proof = self
            .mwnd_input
            .releasing
            .take()
            .filter(|t| t.owner == owner && i64::try_from(t.result.slot).ok() == Some(result));
        self.mwnd_input.delivered = proof;
        // A completed native decision retires its offer even if a later
        // restored wait carries the old serialized owner/generation.
        self.mwnd_input.retired = true;
    }

    fn mwnd_delivery_matches(&self, target: MwndTarget) -> bool {
        self.mwnd_input.sequence == target.result.generation
            && self.wait.mwnd_selection.is_none()
            && self.globals.focused_stage_mwnd.is_none()
            && self
                .observed_mwnd(target.owner)
                .is_some_and(|m| m.selection.is_none())
            && matches!(&self.wait.pending_value, Some(Value::Int(n)) if i64::try_from(target.result.slot).ok()==Some(*n))
    }

    pub(super) fn finish_mwnd_release(&mut self) -> Option<SelectedMwnd> {
        self.mwnd_input.releasing = None;
        let target = self.mwnd_input.delivered?;
        if self.mwnd_delivery_matches(target) {
            Some(target.result)
        } else {
            self.expire_mwnd_delivery();
            None
        }
    }

    pub(crate) fn take_pending_mwnd_delivery(&mut self, selected: SelectedMwnd) -> bool {
        self.mwnd_input
            .delivered
            .take()
            .is_some_and(|t| t.result == selected && self.mwnd_delivery_matches(t))
    }
}
