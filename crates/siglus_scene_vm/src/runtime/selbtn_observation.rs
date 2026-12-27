// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at http://mozilla.org/MPL/2.0/.

//! Optional observation of ordinary front-stage GLOBAL.SELBTN pointer input.
//! Geometry is evidence of a native hit target, not of pixels on the display.

use super::{
    CommandContext, DecidedWait, TNM_SEL_ITEM_TYPE_ON_I64, TNM_SEL_ITEM_TYPE_READ_I64,
    TNM_STAGE_FRONT_I64, input::VmMouseButton,
};

/// Native uncompressed result slot and its half-open viewport rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelbtnChoice {
    pub slot: usize,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl SelbtnChoice {
    pub fn center(self) -> (i32, i32) {
        (
            self.left.midpoint(self.right),
            self.top.midpoint(self.bottom),
        )
    }

    fn overlaps(self, other: Self) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

/// A partial native catalog. The sequence belongs to this context; it is not a
/// scene/content ID, and an empty set never certifies a terminal branch. A host
/// must match the intended generation and slot to the actual release receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelbtnWait {
    pub generation: u64,
    pub choices: Vec<SelbtnChoice>,
}

/// Native SELBTN result delivery on this release, not a settled successor:
/// the integer was queued in VmWait by the real native consumer. The host
/// must prove that normal polling resumed the intended VM and compare its
/// successor/frame/audio evidence separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectedChoice {
    pub generation: u64,
    pub slot: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerReceipt {
    Decide(DecidedWait),
    Selection(SelectedChoice),
    Group(super::SelectedGroup),
    Mwnd(super::SelectedMwnd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SelbtnTarget {
    generation: u64,
    form: u32,
    viewport: (u32, u32),
    pub(super) choice: SelbtnChoice,
}

#[derive(Default)]
pub(super) struct SelbtnInputLedger {
    // Lives outside VmWait and serialized game data, as in the KEYLIST ledger.
    sequence: u64,
    pub(super) pointer: Option<SelbtnTarget>,
    pub(super) delivery: Option<SelectedChoice>,
}

impl CommandContext {
    /// Retire an identity at a real front-selector replacement. Advancing
    /// the sequence prevents a temporarily suspended VmWait from reviving
    /// the old receipt scope when the game restores it. Gameplay waits and
    /// result delivery are unchanged.
    pub(super) fn retire_observed_selbtn_wait(&mut self) {
        self.selbtn_input.pointer = None;
        self.selbtn_input.delivery = None;
        self.selbtn_input.sequence = self.selbtn_input.sequence.saturating_add(1);
        self.wait.stamp_selbtn_wait(0);
    }

    pub(super) fn start_observed_selbtn_wait(&mut self) {
        self.retire_observed_selbtn_wait();
        self.wait.wait_selbtn();
        if self.selbtn_input.sequence < u64::MAX {
            self.wait.stamp_selbtn_wait(self.selbtn_input.sequence);
        }
    }

    /// Read the same front-stage records and hit boxes native selection uses.
    /// Never offer keyboard/MWND/group inputs, hidden or disabled slots, or an
    /// ambiguous overlap. No pumping, synthesis or inferred choice labels.
    /// Hosts must revalidate input proofs after each native event/step and
    /// invalidate them on uncertified raw samples or interrupted input.
    pub fn observe_selbtn_wait(&self) -> Option<SelbtnWait> {
        if self.decide_input.pointer_held
            || self.input.is_mouse_down(VmMouseButton::Left)
            || self.globals.selbtn.pressed_index.is_some()
            || self.globals.selbtn.pressed_inside
        {
            return None;
        }
        self.selbtn_wait_targets(None)
    }

    // Pointer revalidation only checks overlap for the one hit row.
    fn selbtn_wait_targets(&self, point: Option<(i32, i32)>) -> Option<SelbtnWait> {
        let generation = self.wait.exclusive_selbtn_generation()?;
        let sel = &self.globals.selbtn;
        if generation != self.selbtn_input.sequence
            || !self.selbtn_accepts_input()
            || !self.globals.system.active_flag
            || self.globals.system.messagebox_modal.is_some()
            || self.globals.syscom.menu_open
            || self.globals.syscom.msg_back_open
            || self.globals.syscom.hide_mwnd.onoff
            || self.globals.focused_stage_group.is_some()
            || self.globals.focused_editbox.is_some()
            || !self.globals.editbox_lists.is_empty()
            || self.pending_cursor_position.is_some()
            || !self.bounded_message_selection_clear()
            || self.excall_state.ex_call_flag
            || self.runtime_is_skipping()
            || self.globals.syscom.read_skip.onoff
            || self.globals.script.skip_trigger
            || self.ui.mwnd.msg.waiting
            || self.controller.has_held_action()
            || sel.capture_flag
            || sel.result_delivered
            || !(sel.processing_flag_0 && sel.processing_flag_1 && sel.processing_flag_2)
            || !sel.sel_start_call_scn.is_empty()
            || !matches!(sel.sync_type, 0..=2)
            || sel.choices.len() > 128
        {
            return None;
        }

        let form = self.active_button_stage_form_id()?;
        let items = self
            .globals
            .stage_forms
            .get(&form)?
            .btnselitem_lists
            .get(&TNM_STAGE_FRONT_I64)?;
        if items.len() != sel.choices.len() {
            return None;
        }
        let mut visible = Vec::new();
        for (slot, (choice, item)) in sel.choices.iter().zip(items).enumerate() {
            if item.item_type != choice.item_type
                || item.pos != choice.pos
                || item.size != choice.size
                || item.text != choice.text
            {
                return None;
            }
            if choice.item_type == 0 && !item.visible {
                continue;
            }
            if !matches!(
                choice.item_type,
                TNM_SEL_ITEM_TYPE_ON_I64 | TNM_SEL_ITEM_TYPE_READ_I64
            ) || !item.visible
                || item.animation_offset != (0, 0)
                || item.animation_tr != Some(255)
            {
                return None;
            }
            let (x, y) = choice.pos;
            let (w, h) = choice.size;
            let (r, b) = (x.checked_add(w)?, y.checked_add(h)?);
            if x < 0
                || y < 0
                || w <= 0
                || h <= 0
                || r > i64::from(self.screen_w)
                || b > i64::from(self.screen_h)
            {
                return None;
            }
            let bounds = SelbtnChoice {
                slot,
                left: i32::try_from(x).ok()?,
                top: i32::try_from(y).ok()?,
                right: i32::try_from(r).ok()?,
                bottom: i32::try_from(b).ok()?,
            };
            visible.push((choice.item_type == TNM_SEL_ITEM_TYPE_ON_I64, bounds));
        }
        let hit_slot = match point {
            Some((x, y)) => Some(self.selbtn_hit_index(x, y)?),
            None => None,
        };
        let choices = visible
            .iter()
            .filter_map(|&(on, row)| {
                if !on
                    || hit_slot.is_some_and(|slot| slot != row.slot)
                    || visible
                        .iter()
                        .any(|&(_, other)| row.slot != other.slot && row.overlaps(other))
                {
                    return None;
                }
                let (x, y) = row.center();
                (self.selbtn_hit_index(x, y) == Some(row.slot)).then_some(row)
            })
            .collect();
        Some(SelbtnWait { generation, choices })
    }

    pub(super) fn selbtn_pointer_target(&self) -> Option<SelbtnTarget> {
        let wait = self.selbtn_wait_targets(Some((self.input.mouse_x, self.input.mouse_y)))?;
        let choice = wait.choices.first().copied()?;
        Some(SelbtnTarget {
            generation: wait.generation,
            form: self.active_button_stage_form_id()?,
            viewport: (self.screen_w, self.screen_h),
            choice,
        })
    }

    /// Exact ordinary selector producer (including its opening animation),
    /// for the VM's own delayed-return continuation binding only.
    pub(crate) fn selbtn_return_generation(&self) -> Option<u64> {
        self.wait
            .exclusive_selbtn_generation()
            .filter(|&generation| generation == self.selbtn_input.sequence)
    }

    pub(crate) fn expire_selbtn_delivery(&mut self) {
        self.selbtn_input.delivery = None;
    }

    /// Claim the real release ticket before the next ordinary SCRIPT pump.
    /// Never synthesize provenance from a pending integer alone; a later pump
    /// after an animation or interruption has no such synchronous proof.
    pub(crate) fn take_pending_selbtn_delivery(&mut self, expected: SelectedChoice) -> bool {
        self.selbtn_input.delivery.take() == Some(expected)
            && self.wait.matches_pending_selbtn(expected.slot)
            && self.stack.is_empty()
    }

    /// A currently held native primary-pointer press, never an offer or a
    /// release receipt. Its row belongs to the same revalidated front owner.
    /// Used by an external explorer to check a fresh down before it sends up.
    pub fn observe_held_selbtn(&self) -> Option<(u64, usize)> {
        let expected = self.selbtn_input.pointer?;
        (self.decide_input.pointer_held
            && self.input.is_mouse_down(VmMouseButton::Left)
            && self.globals.selbtn.pressed_index == Some(expected.choice.slot)
            && self.globals.selbtn.pressed_inside
            && self.selbtn_pointer_target() == Some(expected))
        .then_some((expected.generation, expected.choice.slot))
    }

    pub(super) fn revalidate_selbtn_pointer(&mut self) {
        if self.selbtn_input.pointer.is_some()
            && self.selbtn_input.pointer != self.selbtn_pointer_target()
        {
            self.selbtn_input.pointer = None;
        }
    }

    pub(super) fn take_selbtn_pointer_release(
        &mut self,
        button: VmMouseButton,
        position_valid: bool,
    ) -> Option<SelectedChoice> {
        if button != VmMouseButton::Left {
            return None;
        }
        let expected = self.selbtn_input.pointer.take()?;
        (position_valid
            && self.decide_input.pointer_held
            && self.input.is_mouse_down(button)
            && self.globals.selbtn.pressed_index == Some(expected.choice.slot)
            && self.globals.selbtn.pressed_inside
            && self.selbtn_pointer_target() == Some(expected))
        .then_some(SelectedChoice {
            generation: expected.generation,
            slot: expected.choice.slot,
        })
    }
}
