#![cfg(feature = "aeon")]

use aeon_native::{AeonNativeSession, Code, Key, Modifiers};
use aeon_ui::{AeonMode, AeonTheme, AeonThemeProvider};
use dioxus::{html::input_data::MouseButton, prelude::*};
use handcash_app::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use handcash_app::theme::{build_theme_override_css, ResolvedTheme};
use handcash_app::{AppServices, HandCashApp};
use std::cell::RefCell;
use std::rc::Rc;

#[component]
fn HandCashSelectionHarness() -> Element {
    let theme_css = build_theme_override_css(&ResolvedTheme::dark_handcash());
    let scoped: &str = &SCOPED_SHEETS;
    rsx! {
        AeonThemeProvider {
            theme: AeonTheme::Emerald,
            mode: AeonMode::Dark,
            style { "{scoped}" }
            style { "{theme_css}" }
            div {
                class: ROOT_CLASSES,
                "data-hc": "",
                "data-aeon-mode": "dark",
                "data-aeon-platform": PLATFORM,
                div {
                    style: "display: flex; flex-direction: column; gap: 12px; padding: 20px; width: 640px;",
                    input {
                        id: "hc-handle-input",
                        value: "$brandon handcash wallet",
                        style: "width: 360px; height: 36px; padding: 6px;",
                    }
                    div {
                        style: "display: flex; flex-direction: row; gap: 12px;",
                        span { id: "hc-tx-label", "Transaction ID" }
                        span { id: "hc-tx-id", "9f8e7d6c5b4a3210fedcba" }
                    }
                    p {
                        id: "hc-note",
                        "Sent "
                        strong { "$12.50" }
                        " to $alice"
                    }
                    button { id: "hc-btn", r#type: "button", "Send" }
                }
            }
        }
    }
}

#[test]
fn handcash_shell_supports_pointer_selection_double_and_triple_click() {
    let mut session = AeonNativeSession::new(HandCashSelectionHarness, 800.0, 500.0);
    let clip = Rc::new(RefCell::new(String::new()));
    let clip_w = Rc::clone(&clip);
    session.set_clipboard_writer(move |s| *clip_w.borrow_mut() = s);

    let find_id = |s: &AeonNativeSession, id: &str| {
        s.tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("id") == Some(id))
            .unwrap_or_else(|| panic!("missing #{id}"))
            .id
    };

    let base_paths = session.paint_scene().encoding().path_tags.len();

    // Input: double-click word, triple-click entire value, drag selection, and cached highlight paint.
    let inp = find_id(&session, "hc-handle-input");
    let irect = session.layout.get(inp).unwrap().abs_rect;
    let ix = irect.x + 28.0;
    let iy = irect.y + irect.height * 0.5;
    session.dispatch_pointer_down(ix, iy, MouseButton::Primary);
    session.dispatch_pointer_up(ix, iy, MouseButton::Primary);
    session.dispatch_pointer_down(ix, iy, MouseButton::Primary);
    session.dispatch_pointer_up(ix, iy, MouseButton::Primary);
    assert_eq!(session.selected_text().as_deref(), Some("brandon"));
    session.dispatch_pointer_down(ix, iy, MouseButton::Primary);
    session.dispatch_pointer_up(ix, iy, MouseButton::Primary);
    assert_eq!(session.selected_text().as_deref(), Some("$brandon handcash wallet"));
    assert!(session.paint_scene().encoding().path_tags.len() > base_paths);

    // Static txid in flex row: triple-click selects full txid and Ctrl+C copies it.
    let tx = find_id(&session, "hc-tx-id");
    let txr = session.layout.get(tx).unwrap().abs_rect;
    let (tx_x, tx_y) = (txr.x + 16.0, txr.y + txr.height * 0.5);
    for _ in 0..3 {
        session.dispatch_pointer_down(tx_x, tx_y, MouseButton::Primary);
        session.dispatch_pointer_up(tx_x, tx_y, MouseButton::Primary);
    }
    assert_eq!(session.selected_text().as_deref(), Some("9f8e7d6c5b4a3210fedcba"));
    session.modifiers = Modifiers::CONTROL;
    session.dispatch_key_down(Key::Character("c".into()), Code::KeyC, None, false);
    session.modifiers = Modifiers::empty();
    assert_eq!(clip.borrow().as_str(), "9f8e7d6c5b4a3210fedcba");

    // Static paragraph with inline <strong>: drag and triple-click work.
    let note = find_id(&session, "hc-note");
    let nrect = session.layout.get(note).unwrap().abs_rect;
    let ny = nrect.y + 8.0;
    session.dispatch_pointer_down(nrect.x + 1.0, ny, MouseButton::Primary);
    let mv = session.dispatch_pointer_move(nrect.x + 80.0, ny);
    assert!(mv.changed);
    session.dispatch_pointer_up(nrect.x + 80.0, ny, MouseButton::Primary);
    assert!(session.selected_text().is_some_and(|s| s.starts_with("Sent")));

    let (nx, ncy) = (nrect.x + 12.0, nrect.y + 8.0);
    for _ in 0..3 {
        session.dispatch_pointer_down(nx, ncy, MouseButton::Primary);
        session.dispatch_pointer_up(nx, ncy, MouseButton::Primary);
    }
    assert_eq!(session.selected_text().as_deref(), Some("Sent $12.50 to $alice"));

    // Button remains non-selectable.
    let btn = find_id(&session, "hc-btn");
    let brect = session.layout.get(btn).unwrap().abs_rect;
    let (bx, by) = (brect.x + brect.width * 0.5, brect.y + brect.height * 0.5);
    for _ in 0..3 {
        session.dispatch_pointer_down(bx, by, MouseButton::Primary);
        session.dispatch_pointer_up(bx, by, MouseButton::Primary);
    }
    assert_eq!(session.selected_text(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn live_handcash_app_static_heading_supports_triple_click_selection() {
    tokio::task::block_in_place(|| {
        let dir = std::env::temp_dir().join(format!(
            "handcash-text-sel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let services = AppServices::open_in(dir.clone(), false).unwrap();
        let dom = VirtualDom::new(HandCashApp);
        dom.provide_root_context(services);
        let mut session = AeonNativeSession::from_virtual_dom(dom, 984.0, 652.0);

        // Find any visible selectable non-button heading/paragraph text in the real HandCashApp view.
        let target = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find_map(|n| {
                let text = n.text()?.trim();
                if text.len() < 4 || !text.contains(' ') {
                    return None;
                }
                let parent = n.parent?;
                let parent_node = session.tree.get(parent)?;
                if !matches!(parent_node.tag(), Some("h1" | "h2" | "h3" | "p")) {
                    return None;
                }
                let rect = session.layout.get(n.id)?.abs_rect;
                if rect.width <= 10.0 || rect.height <= 4.0 || rect.y < 0.0 || rect.y >= 652.0 {
                    return None;
                }
                Some((n.id, text.to_owned(), rect))
            })
            .expect("expected a visible heading or paragraph in HandCashApp");

        let (_tid, expected, rect) = target;
        let (x, y) = (rect.x + (rect.width * 0.25).min(24.0), rect.y + rect.height * 0.5);
        for _ in 0..3 {
            session.dispatch_pointer_down(x, y, MouseButton::Primary);
            session.dispatch_pointer_up(x, y, MouseButton::Primary);
        }
        let selected = session.selected_text().expect("triple-click must select HandCashApp text");
        assert!(
            selected.contains(&expected),
            "expected selection to include {expected:?}, got {selected:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    });
}
