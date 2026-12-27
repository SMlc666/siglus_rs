// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, you can obtain one at http://mozilla.org/MPL/2.0/.

//! Observation of the real blocking stage GROUP selector. This is not MWND,
//! GLOBAL.SELBTN or nonblocking GROUP.Start. It never affects native input.

use super::{CommandContext, Value, globals, input::VmMouseButton};

type Owner = (u32, i64, usize);

pub const MAX_GROUP_CHOICES: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GroupChoice {
    pub number: i32,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GroupWait {
    pub generation: u64,
    // Candidates in the native renderer's hit region, not actual hits.
    pub choices: Vec<GroupChoice>,
    // Present only when the real hover owner/slot matches an eligible row.
    pub hovered: Option<i32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectedGroup {
    pub generation: u64,
    pub number: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct GroupTarget {
    owner: Owner,
    slot: usize,
    result: SelectedGroup,
    viewport: (u32, u32),
}

impl GroupTarget {
    pub(super) fn matches(self, owner: Owner, slot: usize, number: i64) -> bool {
        self.owner == owner && self.slot == slot && i64::from(self.result.number) == number
    }
}

#[derive(Default)]
pub(super) struct GroupInputLedger {
    // Never serialized; a temporarily restored VmWait cannot revive a
    // retired generation, and a restored viewport/owner must be revalidated.
    sequence: u64,
    pointer: Option<GroupTarget>,
    pub(super) releasing: Option<GroupTarget>,
    pub(super) delivered: Option<GroupTarget>,
}

impl CommandContext {
    pub(super) fn start_observed_group_wait(&mut self, form: u32, stage: i64, group: usize) {
        self.invalidate_group_pointer_proof();
        self.group_input.sequence = self.group_input.sequence.saturating_add(1);
        self.wait.wait_group_selection(form, stage, group);
        if self.group_input.sequence < u64::MAX {
            self.wait.stamp_group_wait(self.group_input.sequence);
        }
    }

    fn group_observation_owner(&self) -> Option<(Owner, u64)> {
        let (owner, generation) = self.wait.exclusive_group_wait()?;
        let g = self.observed_group(owner)?;
        (generation == self.group_input.sequence
            && self.globals.focused_stage_group == Some(owner)
            && self.active_button_stage_form_id() == Some(owner.0)
            && g.wait_flag
            && g.is_doing())
        .then_some((owner, generation))
    }

    fn observed_group(&self, owner: Owner) -> Option<&globals::GroupState> {
        self.globals
            .stage_forms
            .get(&owner.0)?
            .group_lists
            .get(&owner.1)?
            .get(owner.2)
    }

    fn group_pointer_owner(&self) -> Option<(Owner, u64)> {
        let owner = self.group_observation_owner()?;
        (self.globals.system.active_flag
            && self.globals.system.messagebox_modal.is_none()
            && !self.globals.syscom.menu_open
            && !self.globals.syscom.msg_back_open
            && !self.globals.syscom.hide_mwnd.onoff
            && self.globals.focused_editbox.is_none()
            && self.globals.editbox_lists.is_empty()
            && self.pending_cursor_position.is_none()
            && self.bounded_message_selection_clear()
            && !self.excall_state.ex_call_flag
            && !self.runtime_is_skipping()
            && !self.globals.syscom.read_skip.onoff
            && !self.globals.script.skip_trigger
            && !self.ui.mwnd.msg.waiting
            && !self.controller.has_held_action())
        .then_some(owner)
    }

    fn group_hit(&self) -> Option<GroupTarget> {
        let (owner, generation) = self.group_pointer_owner()?;
        let g = self.observed_group(owner)?;
        let number = i32::try_from(g.hit_button_no)
            .ok()
            .filter(|number| *number >= 0)?;
        (!g.hit_message_button).then_some(GroupTarget {
            owner,
            slot: g.hit_runtime_slot?,
            result: SelectedGroup { generation, number },
            viewport: (self.screen_w, self.screen_h),
        })
    }

    pub fn observe_group_wait(&mut self) -> Option<GroupWait> {
        let (owner, generation) = self.group_pointer_owner()?;
        let g = self.observed_group(owner)?;
        if self.decide_input.pointer_held
            || self.input.is_mouse_down(VmMouseButton::Left)
            || g.pushed_runtime_slot.is_some()
            || g.pushed_message_button
            || self.button_decide_capture
        {
            return None;
        }
        let hit = self.group_hit();
        let rows = self.stage_group_points(owner)?;
        let hovered = hit.and_then(|hit| {
            rows.iter()
                .find(|(slot, row)| hit.matches(owner, *slot, i64::from(row.number)))
                .map(|(_, row)| row.number)
        });
        Some(GroupWait {
            generation,
            choices: rows.into_iter().map(|(_, row)| row).collect(),
            hovered,
        })
    }

    pub(super) fn fresh_group_target(&self) -> Option<GroupTarget> {
        let expected = self.group_hit()?;
        let g = self.observed_group(expected.owner)?;
        (g.pushed_runtime_slot.is_none() && !g.pushed_message_button && !self.button_decide_capture)
            .then_some(expected)
    }

    fn group_press_matches(&self, target: GroupTarget) -> bool {
        self.decide_input.pointer_held
            && self.input.is_mouse_down(VmMouseButton::Left)
            && self.button_decide_capture
            && self.group_hit() == Some(target)
            && self.observed_group(target.owner).is_some_and(|g| {
                !g.pushed_message_button
                    && g.pushed_runtime_slot == Some(target.slot)
                    && g.pushed_button_no == i64::from(target.result.number)
            })
    }

    pub(super) fn record_group_press(&mut self, expected: Option<GroupTarget>) {
        self.group_input.pointer = expected.filter(|target| self.group_press_matches(*target));
    }

    pub fn observe_held_group(&self) -> Option<SelectedGroup> {
        let target = self.group_input.pointer?;
        self.group_press_matches(target).then_some(target.result)
    }

    pub(super) fn revalidate_group_pointer(&mut self) {
        if self
            .group_input
            .pointer
            .is_some_and(|target| !self.group_press_matches(target))
        {
            self.group_input.pointer = None;
        }
    }

    pub(crate) fn expire_group_delivery(&mut self) {
        self.group_input.delivered = None;
    }

    pub(super) fn invalidate_group_pointer_proof(&mut self) {
        self.group_input.pointer = None;
        self.group_input.releasing = None;
        self.expire_group_delivery();
    }

    pub(super) fn prepare_group_release(&mut self, button: VmMouseButton, position_valid: bool) {
        self.expire_group_delivery();
        let pointer = self.group_input.pointer.take();
        self.group_input.releasing = pointer.filter(|target| {
            position_valid && button == VmMouseButton::Left && self.group_press_matches(*target)
        });
    }

    pub(super) fn finish_group_release(&mut self) -> Option<SelectedGroup> {
        self.group_input.releasing = None;
        let target = self.group_input.delivered?;
        if self.group_delivery_matches(target) {
            return Some(target.result);
        }
        self.expire_group_delivery();
        None
    }

    fn group_delivery_matches(&self, target: GroupTarget) -> bool {
        self.wait.exclusive_group_wait() == Some((target.owner, target.result.generation))
            && self.group_input.sequence == target.result.generation
            && self.globals.focused_stage_group.is_none()
            && self.observed_group(target.owner).is_some_and(|g| {
                !g.wait_flag
                    && !g.started
                    && g.result == globals::TNM_GROUP_RESULT_DECIDED
                    && g.decided_button_no == i64::from(target.result.number)
                    && g.result_button_no == g.decided_button_no
            })
            && matches!(self.stack.as_slice(), [Value::Int(n)] if *n == i64::from(target.result.number))
    }

    /// Actual exclusive blocking owner, without discovering candidates or
    /// claiming that this group can currently receive an observed click.
    pub fn observe_group_wait_identity(&self) -> Option<u64> {
        let (_, generation) = self.group_observation_owner()?;
        Some(generation)
    }

    pub(crate) fn group_return_generation(&self) -> Option<u64> {
        self.observe_group_wait_identity()
    }

    pub(crate) fn take_pending_group_delivery(&mut self, selected: SelectedGroup) -> bool {
        self.group_input
            .delivered
            .take()
            .is_some_and(|target| target.result == selected && self.group_delivery_matches(target))
    }
}
