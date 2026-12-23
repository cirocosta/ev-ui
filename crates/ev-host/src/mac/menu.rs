//! The menu bar: the host's application menu (About, Hide, Quit)
//! followed by the handler's menus. Handler items send `menuItemChosen:`
//! to the app delegate, with the command id in the item's tag. A menu key
//! equivalent is claimed by `AppKit` before the view sees the key.

use objc2::MainThreadMarker;
use objc2::MainThreadOnly;
use objc2::runtime::{AnyObject, Sel};
use objc2::sel;
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{NSProcessInfo, NSString};

use super::app::AppDelegate;
use super::guard::try_appkit;
use crate::types::QUIT;
use crate::{Menu, MenuItem, Modifiers};

/// Replaces the menu bar with the application menu plus `menus`.
pub(super) fn install(mtm: MainThreadMarker, target: &AppDelegate, menus: &[Menu], quit_key: bool) {
    // titles and key equivalents come from the application: a bad one
    // keeps the old menu bar rather than end the process.
    try_appkit("menu construction", || build(mtm, target, menus, quit_key));
}

fn build(mtm: MainThreadMarker, target: &AppDelegate, menus: &[Menu], quit_key: bool) {
    let bar = NSMenu::new(mtm);
    bar.addItem(&application_menu(mtm, quit_key));
    for menu in menus {
        let item = NSMenuItem::new(mtm);
        let submenu = new_menu(mtm, &menu.title);
        for entry in &menu.items {
            submenu.addItem(&build_item(mtm, target, entry));
        }
        item.setSubmenu(Some(&submenu));
        bar.addItem(&item);
    }
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
}

fn new_menu(mtm: MainThreadMarker, title: &str) -> objc2::rc::Retained<NSMenu> {
    NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title))
}

fn build_item(
    mtm: MainThreadMarker,
    target: &AppDelegate,
    entry: &MenuItem,
) -> objc2::rc::Retained<NSMenuItem> {
    match entry {
        MenuItem::Separator => NSMenuItem::separatorItem(mtm),
        MenuItem::Item {
            title,
            command,
            shortcut,
        } => {
            let key = shortcut.map(|s| s.key.to_string()).unwrap_or_default();
            let item = system_item(mtm, title, Some(AppDelegate::action()), &key);
            if let Some(shortcut) = shortcut {
                item.setKeyEquivalentModifierMask(flags(shortcut.modifiers));
            }
            let target: &AnyObject = target;
            // SAFETY: the delegate outlives the menu: the host owns both
            // and replaces the menu before it drops the delegate; the
            // target is also a weak reference in AppKit.
            unsafe { item.setTarget(Some(target)) };
            item.setTag(isize::try_from(*command).unwrap_or(0));
            item
        }
    }
}

fn system_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
) -> objc2::rc::Retained<NSMenuItem> {
    // SAFETY: `action` is a selector that the responder chain or the
    // target implements; AppKit validates it again when the item is used.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    }
}

/// The first menu, named after the process, with the items every Mac
/// application has. Their actions go to the responder chain, not to us.
/// Quit's `terminate:` asks the handler (`Command::QuitRequested`), as
/// the Dock's Quit and a logout do; the scripted host models its key.
fn application_menu(mtm: MainThreadMarker, quit_key: bool) -> objc2::rc::Retained<NSMenuItem> {
    let name = NSProcessInfo::processInfo().processName().to_string();
    let menu = new_menu(mtm, &name);
    let command = NSEventModifierFlags::Command;
    let about = system_item(
        mtm,
        &format!("About {name}"),
        Some(sel!(orderFrontStandardAboutPanel:)),
        "",
    );
    menu.addItem(&about);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let hide = system_item(mtm, &format!("Hide {name}"), Some(sel!(hide:)), "h");
    let others = system_item(mtm, "Hide Others", Some(sel!(hideOtherApplications:)), "h");
    others.setKeyEquivalentModifierMask(command | NSEventModifierFlags::Option);
    let all = system_item(mtm, "Show All", Some(sel!(unhideAllApplications:)), "");
    let key = if quit_key {
        QUIT.key.to_string()
    } else {
        String::new()
    };
    let quit = system_item(mtm, &format!("Quit {name}"), Some(sel!(terminate:)), &key);
    quit.setKeyEquivalentModifierMask(flags(QUIT.modifiers));
    for item in [&hide, &others, &all] {
        menu.addItem(item);
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&quit);
    let item = NSMenuItem::new(mtm);
    item.setSubmenu(Some(&menu));
    item
}

/// `AppKit` modifier flags for a shortcut.
fn flags(modifiers: Modifiers) -> NSEventModifierFlags {
    let mut flags = NSEventModifierFlags::empty();
    for (ours, theirs) in [
        (Modifiers::META, NSEventModifierFlags::Command),
        (Modifiers::ALT, NSEventModifierFlags::Option),
        (Modifiers::CTRL, NSEventModifierFlags::Control),
        (Modifiers::SHIFT, NSEventModifierFlags::Shift),
    ] {
        if modifiers.contains(ours) {
            flags |= theirs;
        }
    }
    flags
}
