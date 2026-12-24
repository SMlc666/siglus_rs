// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at http://mozilla.org/MPL/2.0/.

//! Generated, normal Scene.pck. No game, private binary, window or original trace.

#[path = "support/scene_fixture.rs"]
mod scene_fixture;

use scene_fixture::{Code, put, scene_chunk, scene_pack};
use siglus_assets::scene_pck::{ScenePck, ScenePckDecodeOptions};
use siglus_scene_vm::{
    runtime::{
        CommandContext, PointerReceipt, SelbtnWait, SelectedChoice, Value,
        constants::{cd, op},
        forms::{codes, global, stage},
        input::{VmKey, VmMouseButton::Left},
        tables::SelBtnTemplate,
    },
    scene_stream::SceneStream,
    vm::SceneVm,
};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

// Duplicate strings use the same string-table index on purpose. An OFF slot
// separates the ON entries, and a READ entry still has visible geometry.
fn program(exact_second: i32, sync_type: i32) -> Vec<u8> {
    let mut c = Code::default();
    c.line(42);
    let mut args = vec![
        (codes::FM_STR, 0),
        (codes::FM_INT, 1),
        (codes::FM_STR, 0),
        (codes::FM_INT, 0),
        (codes::FM_STR, 0),
        (codes::FM_INT, 1),
        (codes::FM_STR, 0),
        (codes::FM_INT, 2),
    ];
    if sync_type != 0 {
        args.push((codes::FM_INT, sync_type));
    }
    c.0.push(cd::ELM_POINT);
    for (ty, word) in
        std::iter::once((codes::FM_INT, codes::ELM_GLOBAL_SELBTN)).chain(args.iter().copied())
    {
        c.0.push(cd::PUSH);
        c.0.extend(ty.to_le_bytes());
        c.0.extend(word.to_le_bytes());
    }
    c.0.push(cd::COMMAND);
    c.0.extend(0i32.to_le_bytes());
    c.0.extend((args.len() as i32).to_le_bytes());
    for (ty, _) in args.iter().rev() {
        c.0.extend(ty.to_le_bytes());
    }
    c.0.extend(i32::from(sync_type != 0).to_le_bytes());
    if sync_type != 0 {
        c.0.extend(4i32.to_le_bytes()); // native named synchronization mode
    }
    c.0.extend(codes::FM_INT.to_le_bytes());
    c.0.extend(0i32.to_le_bytes()); // the SELBTN command's native read flag on line 42
    // Check the VM's returned integer, independently of the receipt.
    // A compressed result 1 must not take the same path as the true slot 2.
    c.0.push(cd::COPY);
    c.0.extend(codes::FM_INT.to_le_bytes());
    c.0.push(cd::GOTO_FALSE);
    c.0.extend(1i32.to_le_bytes());
    c.0.push(cd::PUSH);
    c.0.extend(codes::FM_INT.to_le_bytes());
    c.0.extend(exact_second.to_le_bytes());
    c.0.push(cd::OPERATE_2);
    c.0.extend(codes::FM_INT.to_le_bytes());
    c.0.extend(codes::FM_INT.to_le_bytes());
    c.0.push(op::EQUAL);
    c.0.push(cd::GOTO_TRUE);
    c.0.extend(2i32.to_le_bytes());
    c.line(999);
    c.0.push(cd::EOF);
    let zero = c.0.len() as i32;
    c.0.push(cd::POP);
    c.0.extend(codes::FM_INT.to_le_bytes());
    let wait = [codes::ELM_GLOBAL_KEY, codes::ELM_KEYLIST_WAIT_FORCE];
    c.line(100).command(&wait, &[]);
    c.0.push(cd::EOF);
    let second = c.0.len() as i32;
    c.line(200)
        .command(
            &[codes::ELM_GLOBAL_SCRIPT, codes::ELM_SCRIPT_SET_KEY_DISABLE],
            &[13],
        )
        .command(&wait, &[]);
    let mut body = scene_chunk(&c.eof(), &["row"]);
    let labels = body.len();
    for address in [0, zero, second] {
        body.extend(address.to_le_bytes());
    }
    put(&mut body, 7, labels);
    put(&mut body, 8, 3);
    scene_pack(&[("start", body)])
}

fn with_menu(test: impl FnOnce(&mut SceneVm<'_>, SelbtnWait)) {
    with_expected_slot(2, test);
}

fn with_expected_slot(exact_second: i32, test: impl FnOnce(&mut SceneVm<'_>, SelbtnWait)) {
    with_menu_config(exact_second, 0, test);
}

fn with_menu_config(exact_second: i32, sync_type: i32, test: impl FnOnce(&mut SceneVm<'_>, SelbtnWait)) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "siglus-selbtn-offer-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    let path = root.join("Scene.pck");
    fs::write(&path, program(exact_second, sync_type)).unwrap();
    let pck = ScenePck::load_and_rebuild(&path, &ScenePckDecodeOptions::default()).unwrap();
    let scene = pck
        .scn_data_slice(pck.find_scene_no("start").unwrap())
        .unwrap();
    let stream = SceneStream::new_with_string_codec(scene.as_ref(), pck.string_codec).unwrap();
    let mut ctx = CommandContext::new(root.clone());
    ctx.set_screen_size(640, 480);
    // Set only the authored style parameters; the script builds real rows,
    // starts native SELBTN, and supplies its normal integer return value.
    ctx.tables.sel_btn_templates = vec![SelBtnTemplate {
        base_pos: (12, 12),
        rep_pos: (0, 60),
        open_anime_type: 0,
        close_anime_type: 0,
        decide_anime_type: 0,
        ..Default::default()
    }];
    let mut vm = SceneVm::new(stream, ctx);
    let offered = await_menu(&mut vm);
    assert_eq!(
        offered.choices.iter().map(|r| r.slot).collect::<Vec<_>>(),
        [0, 2]
    );
    assert_eq!(vm.ctx.observe_decide_wait(), None);
    assert_eq!(vm.ctx.observe_selbtn_wait(), Some(offered.clone()));
    test(&mut vm, offered);
    drop(vm);
    fs::remove_dir_all(root).unwrap();
}

fn await_menu(vm: &mut SceneVm<'_>) -> SelbtnWait {
    (0..32)
        .find_map(|_| {
            vm.run_script_proc().unwrap();
            vm.tick_frame().unwrap();
            vm.ctx.observe_selbtn_wait()
        })
        .expect("file-backed script opened the native selector")
}

fn press(vm: &mut SceneVm<'_>, point: (i32, i32)) {
    vm.ctx.on_mouse_move(point.0, point.1);
    vm.ctx.on_mouse_down_observed(Left, true);
}

fn branch(vm: &mut SceneVm<'_>, slot: usize) {
    let next = (0..32)
        .find_map(|_| {
            vm.run_script_proc().unwrap();
            vm.tick_frame().unwrap();
            vm.ctx.observe_decide_wait()
        })
        .expect("compiled branch reached a real KEYLIST successor");
    assert_eq!(vm.current_line_no(), if slot == 0 { 100 } else { 200 });
    assert_eq!(next.enter, slot == 0);
    assert_eq!(vm.ctx.observe_selbtn_wait(), None);
}

#[test]
fn file_backed_pointer_selects_actual_uncompressed_slots() {
    for slot in [0, 2] {
        with_menu(|vm, wait| {
            let hit = wait
                .choices
                .iter()
                .find(|r| r.slot == slot)
                .unwrap()
                .center();
            assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
            press(vm, hit);
            assert_eq!(vm.ctx.observe_selbtn_wait(), None);
            assert_eq!(vm.ctx.observe_held_selbtn(), Some((wait.generation, slot)));
            let expected = SelectedChoice {
                generation: wait.generation,
                slot,
            };
            assert_eq!(
                vm.ctx.on_pointer_up_observed(Left, true),
                Some(PointerReceipt::Selection(expected))
            );
            assert_eq!(vm.ctx.observe_held_selbtn(), None);
            assert_eq!(
                vm.run_script_proc_observed_selection(expected).unwrap().1,
                Some(expected)
            );
            assert_eq!(vm.run_script_proc_observed_selection(expected).unwrap().1, None);
            branch(vm, slot);
            assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        });
    }
}

#[test]
fn missing_duplicate_foreign_and_invalid_down_cannot_claim_a_result() {
    with_menu(|vm, wait| {
        let first = wait.choices[0].center();
        let second = wait.choices[1].center();
        let read = &vm.ctx.globals.selbtn.choices[3];
        let disabled = ((read.pos.0 + 1) as i32, (read.pos.1 + 1) as i32);
        press(vm, disabled);
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        assert_eq!(vm.ctx.observe_selbtn_wait(), Some(wait.clone()));
        press(vm, first);
        vm.ctx.on_mouse_move(second.0, second.1);
        assert_eq!(vm.ctx.observe_held_selbtn(), None);
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        assert_eq!(vm.ctx.observe_selbtn_wait(), Some(wait));
        press(vm, first);
        vm.ctx.on_mouse_down_observed(Left, true);
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        branch(vm, 0); // duplicate invalidates only the proof, not gameplay
    });

    with_menu(|vm, wait| {
        let (x, y) = wait.choices[1].center();
        vm.ctx.on_mouse_move(x, y);
        vm.ctx.on_mouse_down_observed(Left, false); // raw sample not certified
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        branch(vm, 2);
    });
}

#[test]
fn missing_visual_owner_overlap_and_keyboard_are_not_pointer_evidence() {
    with_menu(|vm, wait| {
        let form = match vm.ctx.ids.form_global_stage {
            0 => codes::FORM_GLOBAL_STAGE,
            form => form,
        };
        let first = vm.ctx.globals.selbtn.choices[0].pos;
        let read = vm.ctx.globals.selbtn.choices[3].pos;
        vm.ctx.globals.selbtn.choices[3].pos = first;
        let items = vm
            .ctx
            .globals
            .stage_forms
            .get_mut(&form)
            .unwrap()
            .btnselitem_lists
            .get_mut(&1)
            .unwrap();
        items[3].pos = first;
        assert_eq!(
            vm.ctx.observe_selbtn_wait().unwrap().choices,
            [wait.choices[1]]
        );
        vm.ctx.globals.selbtn.choices[3].pos = read; // projected owner now disagrees
        assert_eq!(vm.ctx.observe_selbtn_wait(), None);
        vm.ctx
            .globals
            .stage_forms
            .get_mut(&form)
            .unwrap()
            .btnselitem_lists
            .get_mut(&1)
            .unwrap()[3]
            .pos = read;
        let item = &mut vm
            .ctx
            .globals
            .stage_forms
            .get_mut(&form)
            .unwrap()
            .btnselitem_lists
            .get_mut(&1)
            .unwrap()[0];
        // The ordinary producer copies text. Identical geometry and item type
        // alone cannot certify a foreign projected row.
        let text = std::mem::replace(&mut item.text, "foreign row".into());
        assert_eq!(vm.ctx.observe_selbtn_wait(), None);
        vm.ctx
            .globals
            .stage_forms
            .get_mut(&form)
            .unwrap()
            .btnselitem_lists
            .get_mut(&1)
            .unwrap()[0]
            .text = text;
        assert_eq!(vm.ctx.observe_selbtn_wait(), Some(wait));
        vm.ctx.on_key_down_observed(VmKey::Enter, false); // native chooses on DOWN
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        branch(vm, 0);
    });
}

#[test]
fn prior_press_cannot_claim_reopened_menu_or_restored_geometry() {
    with_menu(|vm, first| {
        let (x, y) = first.choices[1].center();
        press(vm, (x, y));
        let style = vm.ctx.tables.sel_btn_templates.clone();
        vm.restart_scene_name("start", 0).unwrap();
        vm.ctx.tables.sel_btn_templates = style;
        // No observed UP between these two generations. Even if the old
        // physical point also names an ON row here it cannot claim a result.
        for _ in 0..4 {
            vm.run_script_proc().unwrap();
            vm.tick_frame().unwrap();
        }
        assert_eq!(vm.ctx.observe_selbtn_wait(), None);
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        let reopened = await_menu(vm);
        assert_ne!(reopened.generation, first.generation);
        assert_eq!(reopened.choices, first.choices);
        press(vm, reopened.choices[1].center());
        assert_eq!(
            vm.ctx.on_pointer_up_observed(Left, true),
            Some(PointerReceipt::Selection(SelectedChoice {
                generation: reopened.generation,
                slot: 2,
            }))
        );
        branch(vm, 2);
    });

    with_menu(|vm, wait| {
        let (x, y) = wait.choices[1].center();
        press(vm, (x, y));
        vm.ctx.set_screen_size(641, 480);
        vm.ctx.set_screen_size(640, 480);
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        branch(vm, 2);
    });

    with_menu(|vm, wait| {
        let hit = wait.choices[0].center();
        press(vm, hit);
        vm.ctx.on_mouse_move(-1, -1);
        vm.ctx.on_mouse_move(hit.0, hit.1);
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        branch(vm, 0);
    });
}

#[test]
fn expecting_compressed_index_changes_script_outcome_not_native_receipt() {
    with_expected_slot(1, |vm, wait| {
        press(vm, wait.choices[1].center());
        assert_eq!(
            vm.ctx.on_pointer_up_observed(Left, true),
            Some(PointerReceipt::Selection(SelectedChoice {
                generation: wait.generation,
                slot: 2,
            }))
        );
        for _ in 0..32 {
            vm.run_script_proc().unwrap();
            vm.tick_frame().unwrap();
            if vm.is_halted() {
                break;
            }
        }
        assert!(vm.is_halted());
        assert_eq!(vm.current_line_no(), 999);
        assert_eq!(vm.ctx.observe_decide_wait(), None);
    });
}

#[test]
fn ready_without_start_retires_even_identical_front() {
    with_menu(|vm, wait| {
        let args: Vec<_> = [1, 0, 1, 2]
            .into_iter()
            .flat_map(|kind| [Value::Str("row".into()), Value::Int(kind)])
            .collect();
        // READY is a real form command and does not create another wait.
        assert!(
            global::dispatch_global_form(
                &mut vm.ctx,
                codes::ELM_GLOBAL_SELBTN_READY as u32,
                &args,
            )
            .unwrap()
        );
        assert!(vm.ctx.globals.selbtn.started);
        assert_eq!(vm.ctx.observe_selbtn_wait(), None);
        press(vm, wait.choices[1].center());
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
        branch(vm, 2);
    });
}

#[test]
fn wipe_replaces_same_geometry_owner_and_retires_suspended_wait() {
    for held_and_suspended in [false, true] {
        with_menu(|vm, wait| {
            let point = wait.choices[1].center();
            if held_and_suspended {
                press(vm, point);
            }
            let form = match vm.ctx.ids.form_global_stage {
                0 => codes::FORM_GLOBAL_STAGE,
                form => form,
            };
            // Construct an equivalent BACK owner for the actual native wipe.
            // This is a deliberately adversarial fixture, not a simulated
            // selection response. The wipe and release execute real handlers.
            let back = vm.ctx.globals.selbtn.clone();
            let st = vm.ctx.globals.stage_forms.get_mut(&form).unwrap();
            let items = st.btnselitem_lists[&1].clone();
            st.btnselitem_lists.insert(0, items);
            st.btn_select_states.insert(0, back);
            let saved = held_and_suspended.then(|| std::mem::take(&mut vm.ctx.wait));
            assert_eq!(
                stage::apply_stage_wipe(
                    &mut vm.ctx,
                    i32::MIN,
                    i32::MAX,
                    i32::MIN,
                    i32::MAX,
                ),
                form
            );
            if let Some(saved) = saved {
                vm.ctx.wait = saved;
            }
            assert!(vm.ctx.globals.selbtn.started);
            assert_eq!(
                vm.ctx.globals.selbtn.pressed_index,
                held_and_suspended.then_some(2)
            );
            assert_eq!(vm.ctx.observe_selbtn_wait(), None);
            if !held_and_suspended {
                press(vm, point);
            }
            assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), None);
            branch(vm, 2);
        });
    }
}

#[test]
fn synchronous_vm_return_proof_requires_real_pending_ticket() {
    for forged in [false, true] {
        with_menu(|vm, wait| {
            let hit = wait.choices[1].center();
            let expected = SelectedChoice { generation: wait.generation, slot: 2 };
            press(vm, hit);
            assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), Some(PointerReceipt::Selection(expected)));
            let requested = if forged {
                SelectedChoice { slot: 1, ..expected }
            } else {
                vm.ctx.on_mouse_move(hit.0, hit.1); // an intervening actual event
                expected
            };
            assert_eq!(vm.run_script_proc_observed_selection(requested).unwrap().1, None);
            branch(vm, 2);
        });
    }
}

#[test]
fn pending_native_result_is_not_a_delayed_vm_consumption_proof() {
    with_menu(|vm, wait| {
        let expected = SelectedChoice { generation: wait.generation, slot: 2 };
        // Test authored late sync rather than fabricating a pending result.
        vm.ctx.tables.sel_btn_templates[0].close_anime_type = 1;
        vm.ctx.tables.sel_btn_templates[0].close_anime_time = 500;
        press(vm, wait.choices[1].center());
        assert_eq!(vm.ctx.on_pointer_up_observed(Left, true), Some(PointerReceipt::Selection(expected)));
        assert_eq!(vm.run_script_proc_observed_selection(expected).unwrap().1, None);
        assert!(vm.is_blocked());
        assert_eq!(vm.run_script_proc_observed_selection(expected).unwrap().1, None);
    });
}

#[test]
fn foreign_native_producer_does_not_own_the_main_delayed_return() {
    with_menu(|vm, old| {
        let args: Vec<_> = [1, 0, 1, 2]
            .into_iter()
            .flat_map(|kind| [Value::Str("row".into()), Value::Int(kind)])
            .collect();
        // Actual second form invocation outside the main script's original
        // CD_COMMAND (as a separate callback could do). Same option layout.
        assert!(
            global::dispatch_global_form(
                &mut vm.ctx,
                codes::ELM_GLOBAL_SELBTN as u32,
                &args,
            )
            .unwrap()
        );
        vm.ctx.discard_read_flag_no_request();
        let new = vm.ctx.observe_selbtn_wait().unwrap();
        assert_ne!(old.generation, new.generation);
        assert_eq!(old.choices, new.choices);
        press(vm, new.choices[1].center());
        let delivered = SelectedChoice { generation: new.generation, slot: 2 };
        assert_eq!(
            vm.ctx.on_pointer_up_observed(Left, true),
            Some(PointerReceipt::Selection(delivered))
        );
        assert_eq!(vm.run_script_proc_observed_selection(delivered).unwrap().1, None);
        // The game still executes its pre-existing delayed return path; that
        // does not certify it as the return of the new observed producer.
        branch(vm, 2);
    });
}

#[test]
fn prior_ordinary_poll_and_tick_expire_the_synchronous_return_ticket() {
    with_menu_config(2, 1, |vm, menu| {
        assert_eq!(vm.ctx.globals.selbtn.sync_type, 1);
        let template = &mut vm.ctx.tables.sel_btn_templates[0];
        template.decide_anime_type = 1;
        template.decide_anime_time = 2;
        template.close_anime_type = 1;
        template.close_anime_time = 5000;
        press(vm, menu.choices[1].center());
        let delivered = SelectedChoice { generation: menu.generation, slot: 2 };
        assert_eq!(
            vm.ctx.on_pointer_up_observed(Left, true),
            Some(PointerReceipt::Selection(delivered))
        );
        // Ordinary main poll and frame advancement occur first; the release
        // ticket cannot survive until a later selector synchronization point.
        vm.run_script_proc().unwrap();
        for _ in 0..32 {
            #[cfg(feature = "virtual-clock")]
            siglus_scene_vm::platform_time::advance_virtual_clock(std::time::Duration::from_millis(2));
            #[cfg(not(feature = "virtual-clock"))]
            std::thread::sleep(std::time::Duration::from_millis(2));
            vm.tick_frame().unwrap();
            if !vm.ctx.globals.selbtn.processing_flag_1 {
                break;
            }
        }
        assert!(!vm.ctx.globals.selbtn.processing_flag_1);
        assert!(vm.ctx.globals.selbtn.close_anime_type > 0);
        assert_eq!(vm.run_script_proc_observed_selection(delivered).unwrap().1, None);
        // The native close animation is still active, so the conservative
        // hard-wait catalog is not yet offered. The real script nevertheless
        // reached exactly its integer==2 branch and is blocked there.
        assert_eq!(vm.current_line_no(), 200);
        assert!(vm.is_blocked());
    });
}
