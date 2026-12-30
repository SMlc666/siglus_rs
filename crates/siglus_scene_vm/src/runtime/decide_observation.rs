// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at http://mozilla.org/MPL/2.0/.

use super::{CommandContext, globals, input};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecideAction {
    Enter,
    PrimaryPointer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecideScope {
    Hard,
    MessageKey,
}

/// A currently observed native decide wait, not a completed action or full catalog.
/// The generation belongs only to this VM instance; it is not a scene ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecideWait {
    pub scope: DecideScope,
    pub generation: u64,
    pub enter: bool,
    pub primary_pointer: bool,
}

/// One normal down/up consumed by the observed wait's own branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecidedWait {
    pub generation: u64,
    pub action: DecideAction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PointerScope {
    generation: u64,
    form: u32,
    width: u32,
    height: u32,
}

#[derive(Default)]
pub(super) struct DecideInputLedger {
    // These are host event phases, not the gameplay engine's key stocks.
    // Keep held phases through a restore, but never carry a proof across it.
    enter_held: bool,
    pub(super) pointer_held: bool,
    // Never backed up with the gameplay wait or included in a save.
    last_wait_sequence: u64,
    enter: Option<u64>,
    pointer: Option<PointerScope>,
}

impl CommandContext {
    /// Create the ordinary KEYLIST.WAIT/WAIT_FORCE and allocate an independent
    /// observation identity which lives with this CommandContext, not a save
    /// point, scheduler counter, or temporarily replaced VmWait.
    pub fn wait_for_keylist_decide(&mut self, skip_disabled: bool) {
        self.wait.wait_input_key(skip_disabled);
        let serial = self.next_decide_generation();
        if serial < u64::MAX {
            self.wait.stamp_decide_wait(serial);
        }
    }

    /// Called only at the actual reveal-procedure pop exposing MESSAGE_KEY_WAIT.
    pub(super) fn stamp_observed_message_key_wait(&mut self) {
        let serial = self.next_decide_generation();
        if serial < u64::MAX {
            self.wait.stamp_message_key_wait(serial);
        }
    }

    fn next_decide_generation(&mut self) -> u64 {
        self.decide_input.enter = None;
        self.decide_input.pointer = None;
        let serial = self.decide_input.last_wait_sequence.saturating_add(1);
        self.decide_input.last_wait_sequence = serial;
        // Reserve MAX as permanent exhaustion rather than reuse a prior ID.
        serial
    }

    fn current_decide(&self) -> Option<(DecideScope, u64)> {
        let hard = self.wait.exclusive_hard_decide_generation();
        let message = self.wait.exclusive_message_decide_generation();
        match (hard, message) {
            (Some(generation), None) => Some((DecideScope::Hard, generation)),
            (None, Some(generation)) => Some((DecideScope::MessageKey, generation)),
            _ => None,
        }
        .filter(|&(_, generation)| generation == self.decide_input.last_wait_sequence)
    }

    /// Inspect a conservative subset of native input offers without pumping
    /// time, running the VM, using stock input, or updating hover state.
    ///
    /// Message reveals, selections, skip, modals, external/native input
    /// interception, and pointer targets that could be controls are not
    /// enumerated. A zero-offer wait is not a terminal state.
    pub fn observe_decide_wait(&self) -> Option<DecideWait> {
        let (scope, generation) = self.offered_decide()?;
        Some(DecideWait {
            scope,
            generation,
            enter: !self.is_vm_key_disabled(input::VmKey::Enter),
            // The message scope may have real MWND controls. Do not invent a
            // free click target; only its independently routable Enter is admitted.
            primary_pointer: scope == DecideScope::Hard && self.closed_pointer_scope(),
        })
    }

    fn offered_decide(&self) -> Option<(DecideScope, u64)> {
        let (scope, generation) = self.current_decide()?;
        if !self.globals.system.active_flag
            || self.platform_shortcuts_blocked()
            || self.globals.syscom.hide_mwnd.onoff
            || self.globals.focused_stage_group.is_some()
            || !self.bounded_message_windows_without_selection()
            || self.excall_state.ex_call_flag
            || self.runtime_is_skipping()
            || self.globals.syscom.read_skip.onoff
            || self.globals.script.skip_trigger
            || self.controller.has_held_action()
        {
            return None;
        }
        match scope {
            DecideScope::Hard
                if self.globals.focused_stage_mwnd.is_some() || self.ui.mwnd.msg.waiting =>
            {
                return None;
            }
            DecideScope::MessageKey
                if !self.ui.message_waiting()
                    || !self.ui.message_wait_text_fully_revealed()
                    || self.stage_button_focus.is_some()
                    || self.globals.script.msg_nowait
                    || self.globals.script.auto_mode_flag
                    || self.globals.syscom.auto_mode.onoff
                    || (self.ui.mwnd.msg.wait_for_voice
                        && self.globals.syscom.original_config.koe_mode == 2) =>
            {
                return None;
            }
            _ => {}
        }
        Some((scope, generation))
    }

    pub(super) fn bounded_message_selection_clear(&self) -> bool {
        self.globals.focused_stage_mwnd.is_none()
            && self.bounded_message_windows_without_selection()
    }

    fn bounded_message_windows_without_selection(&self) -> bool {
        if self.globals.stage_forms.len() > 16 {
            return false;
        }
        let mut remaining = 256;
        self.globals.stage_forms.values().all(|stage| {
            stage.mwnd_lists.len() <= 16
                && stage.mwnd_lists.values().all(|list| {
                    if list.len() > remaining {
                        return false;
                    }
                    remaining -= list.len();
                    !list.iter().any(|m| m.open && m.selection.is_some())
                })
        })
    }

    fn closed_pointer_scope(&self) -> bool {
        // Do not guess a free coordinate or reuse an old mouse hit. Only
        // admit an in-viewport primary click in a bounded, control-free
        // normal stage. A nonempty editbox/selection scope needs its own
        // adapter. Unknown or oversized trees fail closed.
        if !self.globals.editbox_lists.is_empty() || self.pending_cursor_position.is_some() {
            return false;
        }
        let Some(form) = self.active_button_stage_form_id() else {
            return false;
        };
        let Some(stage) = self.globals.stage_forms.get(&form) else {
            return false;
        };
        if stage.group_lists.len() > 16
            || stage
                .group_lists
                .values()
                .any(|groups| groups.len() > 256 || groups.iter().any(|g| g.is_doing()))
            || stage.mwnd_lists.values().flatten().any(|m| m.open)
            || stage.object_lists.len() > 16
            || self.ui.mwnd.projection_active
        {
            return false;
        }
        let mut budget = 4096;
        stage
            .object_lists
            .values()
            .all(|objects| control_free(objects, &mut budget, 0))
    }

    fn offered_enter_generation(&self) -> Option<u64> {
        if self.is_vm_key_disabled(input::VmKey::Enter) {
            return None;
        }
        self.offered_decide().map(|(_, generation)| generation)
    }

    fn offered_pointer_scope(&self) -> Option<PointerScope> {
        let (scope, generation) = self.offered_decide()?;
        if scope != DecideScope::Hard {
            return None;
        }
        let x = u32::try_from(self.input.mouse_x).ok()?;
        let y = u32::try_from(self.input.mouse_y).ok()?;
        if x >= self.screen_w || y >= self.screen_h || !self.closed_pointer_scope() {
            return None;
        }
        Some(PointerScope {
            generation,
            form: self.active_button_stage_form_id()?,
            width: self.screen_w,
            height: self.screen_h,
        })
    }

    /// Revalidate outstanding proofs across ordinary events and frame ticks.
    /// Input routing and stock consumption never depend on these proofs.
    pub fn revalidate_decide_input_proofs(&mut self) {
        self.revalidate_selbtn_pointer();
        self.revalidate_group_pointer();
        self.revalidate_mwnd_pointer();
        if self.decide_input.enter.is_some()
            && self.decide_input.enter != self.offered_enter_generation()
        {
            self.decide_input.enter = None;
        }
        if self.decide_input.pointer.is_some()
            && self.decide_input.pointer != self.offered_pointer_scope()
        {
            self.decide_input.pointer = None;
        }
    }

    /// An out-of-scope raw pointer sample cannot be normalized into proof.
    pub fn invalidate_decide_pointer_proof(&mut self) {
        self.selbtn_input.delivery = None;
        self.selbtn_input.pointer = None;
        self.invalidate_group_pointer_proof();
        self.invalidate_mwnd_pointer_proof();
        self.decide_input.pointer = None;
    }

    /// Deliver the ordinary key down/repeat, only arming a fresh actual down.
    pub fn on_key_down_observed(&mut self, key: input::VmKey, repeat: bool) {
        self.revalidate_decide_input_proofs();
        let candidate = if key == input::VmKey::Enter
            && !repeat
            && !std::mem::replace(&mut self.decide_input.enter_held, true)
            && !self.input.is_key_down(key)
        {
            self.offered_enter_generation()
        } else {
            None
        };
        self.on_key_down(key);
        if let Some(generation) = candidate
            && self.input.is_key_down(key)
            && self.offered_enter_generation() == Some(generation)
        {
            self.decide_input.enter = Some(generation);
        }
        self.revalidate_decide_input_proofs();
    }

    /// Deliver the ordinary pointer down. The host must also certify its
    /// unrounded raw point; the VM independently checks the mapped point.
    pub fn on_mouse_down_observed(&mut self, button: input::VmMouseButton, position_valid: bool) {
        if !position_valid {
            self.invalidate_decide_pointer_proof();
        }
        self.revalidate_decide_input_proofs();
        let fresh = button == input::VmMouseButton::Left
            && !std::mem::replace(&mut self.decide_input.pointer_held, true)
            && !self.input.is_mouse_down(button)
            && position_valid;
        let candidate = fresh.then(|| self.offered_pointer_scope()).flatten();
        let choice = if fresh
            && self.globals.selbtn.pressed_index.is_none()
            && !self.globals.selbtn.pressed_inside
        {
            self.selbtn_pointer_target()
        } else {
            None
        };
        let group = fresh.then(|| self.fresh_group_target()).flatten();
        let mwnd = fresh.then(|| self.fresh_mwnd_target()).flatten();
        self.on_mouse_down(button);
        self.record_group_press(group);
        self.record_mwnd_press(mwnd);
        if let Some(target) = choice
            && self.input.is_mouse_down(button)
            && self.globals.selbtn.pressed_index == Some(target.choice.slot)
            && self.globals.selbtn.pressed_inside
            && self.selbtn_pointer_target() == Some(target)
        {
            self.selbtn_input.pointer = Some(target);
        }
        if let Some(scope) = candidate
            && self.input.is_mouse_down(button)
            && self.offered_pointer_scope() == Some(scope)
        {
            self.decide_input.pointer = Some(scope);
        }
        self.revalidate_decide_input_proofs();
    }

    pub(super) fn take_decide_enter_release(
        &mut self,
        key: input::VmKey,
        observed: bool,
    ) -> Option<DecidedWait> {
        if key != input::VmKey::Enter {
            return None;
        }
        let held = std::mem::take(&mut self.decide_input.enter_held);
        let generation = self.decide_input.enter.take()?;
        (observed
            && held
            && self.input.is_key_down(key)
            && self.offered_enter_generation() == Some(generation))
        .then_some(DecidedWait {
            generation,
            action: DecideAction::Enter,
        })
    }

    pub(super) fn take_decide_pointer_release(
        &mut self,
        button: input::VmMouseButton,
        position_valid: bool,
    ) -> Option<DecidedWait> {
        if button != input::VmMouseButton::Left {
            return None;
        }
        let held = std::mem::take(&mut self.decide_input.pointer_held);
        let scope = self.decide_input.pointer.take()?;
        (position_valid
            && held
            && self.input.is_mouse_down(button)
            && self.offered_pointer_scope() == Some(scope))
        .then_some(DecidedWait {
            generation: scope.generation,
            action: DecideAction::PrimaryPointer,
        })
    }

    pub(super) fn notify_decide_release(
        &mut self,
        expected: Option<DecidedWait>,
    ) -> Option<DecidedWait> {
        // Called only at the live consumption branch after normal routing.
        let admitted =
            expected.filter(|p| self.current_decide() == Some((DecideScope::Hard, p.generation)));
        self.notify_wait_key();
        self.revalidate_decide_input_proofs();
        if self.wait.waiting_for_key() {
            return None;
        }
        admitted
    }

    /// Called from the normal keyboard/pointer release branches only, after
    /// other real consumers have been given their usual priority. An input
    /// merely finishing reveal, auto/skip or modal handling is not a receipt.
    pub(super) fn dispatch_observed_decide_release(
        &mut self,
        expected: Option<DecidedWait>,
    ) -> Option<DecidedWait> {
        let message = expected.filter(|p| {
            self.current_decide() == Some((DecideScope::MessageKey, p.generation))
                && self.ui.message_waiting()
                && self.ui.message_wait_text_fully_revealed()
        });
        if self.advance_message_wait(true) {
            return None;
        }
        // Preserve the normal post-message generic notification. It may
        // attest only its own hard scope, never the message scope.
        let hard = self.notify_decide_release(expected);
        if !self.wait.message_key_waiting() && !self.ui.message_waiting() {
            message.or(hard)
        } else {
            hard
        }
    }
}

fn control_free(objects: &[globals::ObjectState], budget: &mut usize, depth: usize) -> bool {
    if depth >= 12 || objects.len() > *budget {
        return false;
    }
    *budget -= objects.len();
    objects.iter().all(|obj| {
        !obj.button.enabled
            && (obj.runtime.child_objects.is_empty()
                || control_free(&obj.runtime.child_objects, budget, depth + 1))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message_reveal(ctx: &mut CommandContext) {
        ctx.ui.append_message("Generated wait");
        ctx.ui.begin_wait_message();
        ctx.wait.wait_message_reveal_then_key();
    }

    fn promote_message(ctx: &mut CommandContext) {
        ctx.ui.reveal_message_now();
        let _ = ctx.wait_poll();
        assert!(ctx.wait.message_key_waiting());
    }

    #[test]
    fn message_decide_only_after_real_reveal_pop_and_release() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        message_reveal(&mut ctx);
        assert_eq!(ctx.observe_decide_wait(), None);
        promote_message(&mut ctx);
        let first = ctx
            .observe_decide_wait()
            .expect("promoted message key wait");
        assert_eq!(first.scope, DecideScope::MessageKey);
        assert!(first.enter);
        assert!(!first.primary_pointer);
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Enter), None);
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert_eq!(
            ctx.on_key_up_observed(input::VmKey::Enter),
            Some(DecidedWait {
                generation: first.generation,
                action: DecideAction::Enter
            }),
        );
        assert!(!ctx.wait.message_key_waiting());
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.wait_for_keylist_decide(true);
        let hard = ctx
            .observe_decide_wait()
            .expect("next independent hard wait");
        assert_eq!(hard.scope, DecideScope::Hard);
        assert!(hard.generation > first.generation);
    }

    #[test]
    fn message_reveal_held_key_auto_and_restored_wait_are_not_receipts() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        message_reveal(&mut ctx);
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        promote_message(&mut ctx);
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Enter), None);

        message_reveal(&mut ctx);
        promote_message(&mut ctx);
        let first = ctx.observe_decide_wait().unwrap();
        ctx.globals.script.auto_mode_flag = true;
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.globals.script.auto_mode_flag = false;

        let older = ctx.wait.clone();
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert!(ctx.on_key_up_observed(input::VmKey::Enter).is_some());
        message_reveal(&mut ctx);
        promote_message(&mut ctx);
        assert!(ctx.observe_decide_wait().unwrap().generation > first.generation);
        ctx.wait = older;
        assert_eq!(ctx.observe_decide_wait(), None);
    }

    #[test]
    fn restored_older_wait_and_exhausted_serial_do_not_offer() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        ctx.wait_for_keylist_decide(true);
        let before = ctx.observe_decide_wait().unwrap();
        let old = std::mem::take(&mut ctx.wait);
        ctx.wait_for_keylist_decide(true);
        assert!(ctx.observe_decide_wait().unwrap().generation > before.generation);
        ctx.wait = old;
        assert!(ctx.wait.waiting_for_key());
        assert_eq!(ctx.observe_decide_wait(), None);

        ctx.decide_input.last_wait_sequence = u64::MAX - 2;
        ctx.wait_for_keylist_decide(true);
        assert_eq!(ctx.observe_decide_wait().unwrap().generation, u64::MAX - 1);
        for _ in 0..2 {
            ctx.wait = super::super::wait::VmWait::default();
            ctx.wait_for_keylist_decide(true);
            assert!(ctx.wait.waiting_for_key());
            assert_eq!(ctx.observe_decide_wait(), None);
        }
    }

    #[test]
    fn captures_only_normal_matched_hard_wait_release() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        ctx.wait_for_keylist_decide(true);
        let wait = ctx.observe_decide_wait().unwrap();
        assert!(wait.enter);
        assert_eq!(ctx.observe_decide_wait(), Some(wait));
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Enter), None);
        ctx.on_key_down(input::VmKey::Letter('A'));
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Letter('A')), None);
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert_eq!(ctx.observe_decide_wait(), Some(wait));
        assert_eq!(
            ctx.on_key_up_observed(input::VmKey::Enter),
            Some(DecidedWait {
                generation: wait.generation,
                action: DecideAction::Enter,
            }),
        );
        assert_eq!(ctx.observe_decide_wait(), None);
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Enter), None);
    }

    #[test]
    fn timer_modal_focused_group_skip_and_disabled_enter_are_not_key_offers() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        ctx.wait.wait_ms(1000);
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.wait.clear();
        ctx.wait_for_keylist_decide(true);
        ctx.globals.focused_stage_group = Some((0, 0, 0));
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.globals.focused_stage_group = None;
        ctx.globals.script.skip_trigger = true;
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.globals.script.skip_trigger = false;
        ctx.globals.script.key_disable.insert(0x0d);
        assert!(!ctx.observe_decide_wait().unwrap().enter);
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Enter), None);
        ctx.wait.wait_system_modal();
        assert_eq!(ctx.observe_decide_wait(), None);
    }

    #[test]
    fn actual_modal_dismissal_is_not_a_receipt_or_new_hard_wait() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        ctx.wait_for_keylist_decide(true);
        let wait = ctx.observe_decide_wait().unwrap();
        ctx.request_internal_system_messagebox_no_return(
            0,
            false,
            "Generated modal".to_string(),
            vec![globals::SystemMessageBoxButton {
                label: "OK".to_string(),
                value: 1,
            }],
        );
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert!(ctx.globals.system.messagebox_modal.is_none());
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Enter), None);
        assert_eq!(ctx.observe_decide_wait(), Some(wait));
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert_eq!(
            ctx.on_key_up_observed(input::VmKey::Enter),
            Some(DecidedWait {
                generation: wait.generation,
                action: DecideAction::Enter,
            })
        );
    }

    #[test]
    fn hidden_window_key_release_consumes_without_receipt_then_fresh_enter_decides() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        ctx.wait_for_keylist_decide(true);
        let wait = ctx.observe_decide_wait().unwrap();
        ctx.globals.syscom.hide_mwnd.onoff = true;
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert_eq!(ctx.on_key_up_observed(input::VmKey::Enter), None);
        assert!(!ctx.globals.syscom.hide_mwnd.onoff);
        assert!(!ctx.input.vk_up_stock(0x0d));
        assert!(!ctx.input.vk_down_up_stock(0x0d));
        assert_eq!(ctx.observe_decide_wait(), Some(wait));
        ctx.on_key_down_observed(input::VmKey::Enter, false);
        assert_eq!(
            ctx.on_key_up_observed(input::VmKey::Enter),
            Some(DecidedWait {
                generation: wait.generation,
                action: DecideAction::Enter,
            })
        );
        assert_eq!(ctx.observe_decide_wait(), None);
    }

    #[test]
    fn hidden_window_pointer_release_consumes_without_receipt_then_fresh_click_decides() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        ctx.wait_for_keylist_decide(true);
        let form = ctx.active_button_stage_form_id().unwrap();
        ctx.globals.stage_forms.entry(form).or_default();
        let wait = ctx.observe_decide_wait().unwrap();
        assert!(wait.primary_pointer);
        ctx.on_mouse_move(16, 16);
        ctx.globals.syscom.hide_mwnd.onoff = true;
        assert_eq!(ctx.observe_decide_wait(), None);
        ctx.on_mouse_down_observed(input::VmMouseButton::Left, true);
        assert!(
            ctx.on_pointer_up_observed(input::VmMouseButton::Left, true)
                .is_none()
        );
        assert!(!ctx.globals.syscom.hide_mwnd.onoff);
        assert!(!ctx.input.vk_up_stock(0x01));
        assert!(!ctx.input.vk_down_up_stock(0x01));
        assert_eq!(ctx.observe_decide_wait(), Some(wait));
        ctx.on_mouse_down_observed(input::VmMouseButton::Left, true);
        assert_eq!(
            ctx.on_mouse_up_observed(input::VmMouseButton::Left, true),
            Some(DecidedWait {
                generation: wait.generation,
                action: DecideAction::PrimaryPointer,
            })
        );
        assert_eq!(ctx.observe_decide_wait(), None);
    }

    #[test]
    fn pointer_offer_requires_bounded_control_free_scope() {
        let mut ctx = CommandContext::new(std::env::temp_dir());
        ctx.wait_for_keylist_decide(true);
        let form = ctx.active_button_stage_form_id().unwrap();
        ctx.globals.stage_forms.entry(form).or_default();
        let wait = ctx.observe_decide_wait().unwrap();
        assert!(wait.primary_pointer);
        ctx.on_mouse_move(16, 16);
        assert_eq!(
            ctx.on_mouse_up_observed(input::VmMouseButton::Left, true),
            None
        );
        ctx.on_mouse_down_observed(input::VmMouseButton::Left, true);
        assert_eq!(ctx.observe_decide_wait(), Some(wait));
        assert_eq!(
            ctx.on_mouse_up_observed(input::VmMouseButton::Left, true),
            Some(DecidedWait {
                generation: wait.generation,
                action: DecideAction::PrimaryPointer,
            }),
        );
        ctx.wait_for_keylist_decide(true);
        let mut control = globals::ObjectState::default();
        control.button.enabled = true;
        ctx.globals
            .stage_forms
            .get_mut(&form)
            .unwrap()
            .object_lists
            .insert(1, vec![control]);
        assert!(!ctx.observe_decide_wait().unwrap().primary_pointer);
        let mut budget = 0;
        assert!(!control_free(
            &[globals::ObjectState::default()],
            &mut budget,
            0
        ));
    }
}
