#![cfg(feature = "aeon")]

use aeon_native::{AeonNativeSession, NodeId};
use dioxus::{html::input_data::MouseButton, prelude::VirtualDom};
use handcash_app::{AppServices, HandCashApp};

fn find_class(session: &AeonNativeSession, class: &str) -> NodeId {
    session.tree.nodes.iter().flatten().find(|n| {
        n.attr("class").is_some_and(|c| c.split_whitespace().any(|c| c == class))
    }).unwrap_or_else(|| panic!("missing class {class}")).id
}

fn find_part(session: &AeonNativeSession, part: &str) -> NodeId {
    session.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-part") == Some(part))
        .unwrap_or_else(|| panic!("missing part {part}")).id
}

fn click(session: &mut AeonNativeSession, id: NodeId, height: f32) {
    for _ in 0..16 {
        let rect = session.layout.get(id).expect("control layout").abs_rect;
        let (x, y) = (rect.x + rect.width / 2., rect.y + rect.height / 2.);
        if rect.y >= 0. && rect.y + rect.height <= height + 1.
            && session.hit_test(x, y).is_some_and(|hit| session.tree.ancestors(hit).contains(&id)) { break; }
        let scroller = session.tree.ancestors(id).into_iter().find(|&ancestor| {
            session.tree.get(ancestor).is_some_and(|n| n.scroll.max_scroll_y() > 0.)
        }).expect("offscreen control needs a scroller");
        let bounds = session.layout.get(scroller).unwrap().abs_rect;
        let scroll_y = (bounds.y.max(0.) + (bounds.y + bounds.height).min(height)) / 2.;
        let dy = if y < scroll_y { 80. } else { -80. };
        assert!(session.dispatch_wheel(bounds.x + bounds.width / 2., scroll_y, 0., dy),
            "offscreen control must be reachable by scrolling");
    }
    let rect = session.layout.get(id).expect("control layout").abs_rect;
    assert!(rect.width > 0. && rect.height > 0., "control must have size: {rect:?}");
    assert!(rect.y >= 0. && rect.y + rect.height <= height + 1.,
        "control must be reachable without clipping: {rect:?}");
    let (x, y) = (rect.x + rect.width / 2., rect.y + rect.height / 2.);
    session.dispatch_pointer_move(x, y);
    let hit = session.hit_test(x, y).expect("control hit");
    assert!(session.tree.ancestors(hit).contains(&id), "control is covered or clipped: target={:?} rect={rect:?} hit={:?}", session.tree.get(id).and_then(|n| n.attr("class")), session.tree.get(hit).and_then(|n| n.attr("class")));

    session.dispatch_pointer_down(x, y, MouseButton::Primary);
    assert!(session.dispatch_pointer_up(x, y, MouseButton::Primary), "click delivered");
}

fn action_in(session: &AeonNativeSession, part: &str) -> NodeId {
    let parent = find_part(session, part);
    session.tree.nodes.iter().flatten().find(|n| {
        n.tag() == Some("button") && session.tree.ancestors(n.id).contains(&parent)
    }).expect("action button").id
}

fn button_named(session: &AeonNativeSession, label: &str) -> NodeId {
    session.tree.nodes.iter().flatten().find(|n| {
        n.tag() == Some("button") && session.tree.nodes.iter().flatten().any(|text| {
            text.text() == Some(label) && session.tree.ancestors(text.id).contains(&n.id)
        })
    }).unwrap_or_else(|| panic!("missing action {label}")).id
}

fn assert_step(session: &AeonNativeSession, state: &str) {
    assert!(session.tree.nodes.iter().flatten().any(|n| {
        n.attr("data-aeon-scope") == Some("auth") && n.attr("data-aeon-state") == Some(state)
    }), "expected onboarding step {state}, got {:?}", session.tree.nodes.iter().flatten().filter(|n| n.attr("data-aeon-scope") == Some("auth")).filter_map(|n| n.attr("data-aeon-state")).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn complete_create_onboarding_is_reachable() {
    tokio::task::block_in_place(|| {
    for (width, height) in [(984., 652.), (640., 652.)] {
        // Fresh disposable, unfunded wallet. Never touch the installed profile or clipboard.
        let dir = std::env::temp_dir().join(format!(
            "handcash-alpha-complete-auth-{}-{}-{width}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let services = AppServices::open_in(dir.clone(), false).unwrap();
        let dom = VirtualDom::new(HandCashApp);
        dom.provide_root_context(services.clone());
        let mut session = AeonNativeSession::from_virtual_dom(dom, width, height);
        let create = find_part(&session, "create");
        click(&mut session, create, height);
        let submit = find_class(&session, "auth-submit");
        click(&mut session, submit, height);
        assert_step(&session, "keys-backup");
        // Backup defaults to Key slices (recommended); switch to 24-word phrase to verify phrase layout.
        let phrase_tab = session.tree.nodes.iter().flatten().find(|n| {
            n.attr("role") == Some("tab") && n.attr("aria-selected") == Some("false")
        }).expect("24-word phrase tab").id;
        click(&mut session, phrase_tab, height);
        let words = session.tree.nodes.iter().flatten().filter(|n| {
            n.attr("class") == Some("recovery-phrase-word")
        }).count();
        assert!(matches!(words, 12 | 24), "phrase must be present, never log its contents");
        // Every recovery word needs a usable box, not just an existing DOM node.
        let word_ids: Vec<_> = session.tree.nodes.iter().flatten().filter(|n| {
            n.attr("class") == Some("recovery-phrase-word")
        }).map(|n| n.id).collect();
        for id in word_ids {
            let rect = session.layout.get(id).expect("word layout").abs_rect;
            assert!(rect.width > 0. && rect.height > 0. && rect.x >= 0.
                && rect.x + rect.width <= width + 1., "recovery word must fit");
        }
        let slices = session.tree.nodes.iter().flatten().find(|n| {
            n.attr("role") == Some("tab") && n.attr("aria-selected") == Some("false")
        }).expect("key slice tab").id;
        click(&mut session, slices, height);
        // Select the default-expanded slice explicitly; slab freelist order after switching tabs is not index order.
        let slice = session.tree.nodes.iter().flatten().find(|n| {
            n.attr("class") == Some("key-slice-trigger") && n.attr("aria-expanded") == Some("true")
        }).expect("default-expanded key slice").id;
        // First slice is expanded by default; exercise closing and reopening it.
        click(&mut session, slice, height);
        click(&mut session, slice, height);
        assert!(session.tree.nodes.iter().flatten().any(|n| {
            n.attr("class").is_some_and(|c| c.split_whitespace().any(|c| c == "split-backup-share"))
        }), "key slice must open; expanded={:?}", session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("key-slice-trigger")).map(|n| n.attr("aria-expanded")).collect::<Vec<_>>());
        if width > 800. {
            let saved = button_named(&session, "I saved this slice");
            click(&mut session, saved, height);
            let next = session.tree.nodes.iter().flatten().find(|n| {
                n.attr("class") == Some("key-slice-trigger") && n.attr("aria-expanded") == Some("false")
            }).unwrap().id;
            click(&mut session, next, height);
            let saved = button_named(&session, "I saved this slice");
            click(&mut session, saved, height);
            let confirm = button_named(&session, "I’ve saved it — continue");
            click(&mut session, confirm, height);
            assert!(services.is_keys_backup_confirmed(), "backup confirmation persists");
        } else {
            let later = find_part(&session, "backup-later");
            click(&mut session, later, height);
        }
        assert_step(&session, "accept");
        let accept = action_in(&session, "onboard-accept-actions");
        click(&mut session, accept, height);
        assert_step(&session, "fiat");
        let fiat = action_in(&session, "onboard-fiat-actions");
        click(&mut session, fiat, height);
        assert_step(&session, "protect");
        // Use a real supported password factor, without relying on the host keyring.
        let radio = session.tree.nodes.iter().flatten().find(|n| {
            n.attr("name") == Some("onboard-lock") && n.attr("value") == Some("password")
        }).expect("password option").id;
        let label = session.tree.ancestors(radio).into_iter().find(|&id| {
            session.tree.get(id).is_some_and(|n| n.tag() == Some("label"))
        }).unwrap();
        click(&mut session, label, height);
        let password = session.tree.nodes.iter().flatten().find(|n| {
            n.attr("id") == Some("onboard-lock-password")
        }).expect("password field").id;
        let confirm = session.tree.nodes.iter().flatten().find(|n| {
            n.attr("id") == Some("onboard-lock-password-confirm")
        }).expect("confirmation field").id;
        for id in [password, confirm] {
            session.tree.set_focus(Some(id));
            session.dispatch_key_down(
                dioxus::html::Key::Character("OnboardTest123!".into()),
                dioxus::html::Code::Unidentified,
                Some("OnboardTest123!"), false,
            );
        }
        let finish = action_in(&session, "onboard-protect-actions");
        click(&mut session, finish, height);
        // `apply_onboard_lock` runs in `spawn_blocking`; poll until the completion future drains.
        for _ in 0..120 {
            session.sync();
            if services.has_memorable_password()
                && !session.tree.nodes.iter().flatten().any(|n| {
                    n.attr("data-aeon-scope") == Some("onboard-protect")
                })
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(services.has_memorable_password(), "protection must persist");
        assert!(!session.tree.nodes.iter().flatten().any(|n| {
            n.attr("data-aeon-scope") == Some("onboard-protect")
        }), "must leave onboarding");
        drop(session);
        services.lock();
        services.unlock_with_password("OnboardTest123!").expect("password survives onboarding");
        assert!(services.current_session_summary().is_some());
        // Restore each supported recovery format into a separate unfunded profile.
        // Values stay in memory and are never printed or included in assertions.
        let phrase = services.current_mnemonic().expect("test recovery material");
        let slices = services.load_or_issue_brc140_set().expect("test slices").shares.join("\n");
        let root = services.current_root_key_hex().expect("test recovery key");
        for (tab, field, material) in [(0, "mnemonic", phrase), (1, "shares", slices), (2, "root-key", root.clone())] {
            let recovered = AppServices::open_in(dir.join(format!("restore-{tab}")), false).unwrap();
            let dom = VirtualDom::new(HandCashApp);
            dom.provide_root_context(recovered.clone());
            let mut restored = AeonNativeSession::from_virtual_dom(dom, width, height);
            let signin = find_part(&restored, "sign-in");
            click(&mut restored, signin, height);
            assert!(
                !restored.tree.nodes.iter().flatten().any(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|c| c == "scan-login-qr"))),
                "obsolete scan-login-qr must not render"
            );
            let other = button_named(&restored, "Other restore methods");
            click(&mut restored, other, height);
            let tab_id = button_named(&restored, ["Phrase", "Key slices", "Key"][tab]);
            click(&mut restored, tab_id, height);
            let input = restored.tree.nodes.iter().flatten().find(|n| n.attr("id") == Some(field)).unwrap().id;
            restored.tree.set_focus(Some(input));
            restored.dispatch_key_down(dioxus::html::Key::Character(material.clone()),
                dioxus::html::Code::Unidentified, Some(&material), false);
            let submit = find_class(&restored, "auth-submit");
            click(&mut restored, submit, height);
            // HC-S02-01: BRC-140 slice recovery previews the recovered identity and requires a second confirm click.
            if tab == 1 {
                let _ = find_part(&restored, "brc140-identity-confirm");
                let confirm_submit = find_class(&restored, "auth-submit");
                click(&mut restored, confirm_submit, height);
            }
            assert_step(&restored, "history-recovery");
            assert!(recovered.current_root_key_hex().as_deref() == Some(root.as_str()),
                "recovery must preserve wallet identity");
            let skip = button_named(&restored, "Continue without history");
            click(&mut restored, skip, height);
            assert_step(&restored, "protect");
        }
        // Deliberately retain only disposable test directories for failure inspection.
    }
    });
}

#[tokio::test]
async fn onboarding_layout_and_actions() {
    for width in [984., 640.] {
        for (part, target) in [("sign-in", "device-signin"), ("create", "auth-form")] {
            // Empty isolated services: navigation only, no vault creation or signing.
            let dir = std::env::temp_dir().join(format!(
                "handcash-alpha-auth-test-{}-{width}-{part}", std::process::id()
            ));
            let services = AppServices::open_in(dir, false).unwrap();
            let dom = VirtualDom::new(HandCashApp);
            dom.provide_root_context(services);
            let mut session = AeonNativeSession::from_virtual_dom(dom, width, 652.);
            let id = session.tree.nodes.iter().flatten()
                .find(|n| n.attr("data-aeon-part") == Some(part)).expect("entry action").id;
            let rect = session.layout.get(id).expect("action layout").abs_rect;
            assert!(rect.width > 100. && rect.height > 20., "usable {part}: {rect:?}");
            assert!((rect.x + rect.width / 2. - width / 2.).abs() < 2.,
                "centered {part} at {width}: {rect:?}");
            let label_id = session.tree.nodes.iter().flatten().find(|n| {
                n.attr("data-aeon-part") == Some("label")
                    && session.tree.ancestors(n.id).contains(&id)
            }).expect("button label").id;
            let label_rect = session.layout.get(label_id).expect("label layout").abs_rect;
            assert!(
                ((label_rect.x + label_rect.width / 2.) - (rect.x + rect.width / 2.)).abs() < 2.,
                "centered label inside {part} at {width}: btn={rect:?} label={label_rect:?}"
            );
            let (x, y) = (rect.x + rect.width / 2., rect.y + rect.height / 2.);
            session.dispatch_pointer_move(x, y);
            let hit = session.hit_test(x, y).expect("hovered action hit");
            assert!(session.tree.ancestors(hit).contains(&id), "hover must retain action target");
            session.dispatch_pointer_down(x, y, MouseButton::Primary);
            assert!(session.dispatch_pointer_up(x, y, MouseButton::Primary), "click delivered");
            let states: Vec<_> = session.tree.nodes.iter().flatten()
                .filter_map(|n| n.attr("data-aeon-state")).collect();
            let has_target = session.tree.nodes.iter().flatten().any(|n| {
                n.attr("data-aeon-scope") == Some(target)
                    || n.attr("class").is_some_and(|c| c.split_whitespace().any(|c| c == target))
            });
            assert!(has_target, "{part} must open {target}: {states:?}");
            assert!(!states.contains(&"onboard-entry"), "{part} must leave entry state");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn brc100_migration_onboarding_retires_scan_login_qr_and_opens_create() {
    let dir = std::env::temp_dir().join(format!(
        "handcash-alpha-migration-ui-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).unwrap();
    services.brc100.set_device_peer_port(0);
    let dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(services.clone());
    let mut session = AeonNativeSession::from_virtual_dom(dom, 984., 652.);

    let signin = find_part(&session, "sign-in");
    click(&mut session, signin, 652.);
    assert!(
        !services.brc100.is_device_peer_online(),
        "LAN device-peer listener must stay offline (sign-in QR receiver retired)"
    );
    assert!(
        !session.tree.nodes.iter().flatten().any(|n| {
            n.attr("class").is_some_and(|c| c.split_whitespace().any(|c| c == "scan-login-qr"))
        }),
        "obsolete scan-login-qr must not render"
    );
    assert!(
        session.tree.nodes.iter().flatten().any(|n| {
            n.attr("data-aeon-scope") == Some("device-signin")
                && n.attr("data-aeon-state") == Some("migration")
        }),
        "expected BRC-100 migration entry state"
    );

    let start_mig = button_named(&session, "Start BRC-100 migration");
    click(&mut session, start_mig, 652.);
    assert!(
        session.tree.nodes.iter().flatten().any(|n| {
            n.attr("class").is_some_and(|c| c.split_whitespace().any(|c| c == "auth-form"))
        }),
        "Start BRC-100 migration must advance to creating a receiving wallet"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn clipboard_paste_works_in_handcash_text_inputs() {
    use std::sync::{Arc, Mutex};

    let dir = std::env::temp_dir().join(format!(
        "handcash-aeon-paste-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let services = AppServices::open_in(dir.clone(), false).unwrap();
    let dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(services);
    let mut session = AeonNativeSession::from_virtual_dom(dom, 984., 760.);

    let clip = Arc::new(Mutex::new(Some("alpha beta\r\ngamma".to_string())));
    let clip_reader = Arc::clone(&clip);
    session.set_clipboard_reader(move || clip_reader.lock().unwrap().clone());

    let signin = find_part(&session, "sign-in");
    click(&mut session, signin, 760.);
    let other = button_named(&session, "Other restore methods");
    click(&mut session, other, 760.);
    // Other restore methods defaults to Key slices; switch to Phrase tab for mnemonic field.
    let phrase_tab = button_named(&session, "Phrase");
    click(&mut session, phrase_tab, 760.);

    // Phrase field (textarea): Ctrl+V pastes and normalizes CRLF to LF.
    let mnemonic_id = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("id") == Some("mnemonic"))
        .expect("mnemonic field")
        .id;
    session.tree.set_focus(Some(mnemonic_id));
    session.modifiers = dioxus::html::Modifiers::CONTROL;
    assert!(session.dispatch_key_down(
        dioxus::html::Key::Character("v".into()),
        dioxus::html::Code::KeyV,
        None,
        false,
    ));
    assert_eq!(
        session.tree.get(mnemonic_id).unwrap().input_value,
        "alpha beta\ngamma"
    );

    // Root key field (textarea): Shift+Insert pastes and normalizes CRLF to LF.
    let key_tab = button_named(&session, "Key");
    click(&mut session, key_tab, 760.);
    let root_id = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("id") == Some("root-key"))
        .expect("root-key field")
        .id;
    *clip.lock().unwrap() = Some("0123\r\nabcd".to_string());
    session.tree.set_focus(Some(root_id));
    session.modifiers = dioxus::html::Modifiers::SHIFT;
    assert!(session.dispatch_key_down(
        dioxus::html::Key::Insert,
        dioxus::html::Code::Insert,
        None,
        false,
    ));
    assert_eq!(session.tree.get(root_id).unwrap().input_value, "0123\nabcd");

    let _ = std::fs::remove_dir_all(&dir);
}

