//! Tiny AppKit bridge for the macOS binary. The editor itself forbids unsafe code.
#![cfg(target_os = "macos")]

unsafe extern "C" {
    fn zeile_menu_poll(dirty: bool);
    fn zeile_menu_install_cli();
}

/// Called on the Rune event loop. AppKit checks the thread before touching the menu.
pub fn poll_mac_menu(dirty: bool) {
    // SAFETY: the linked native/menu.m function takes a C bool and borrows nothing.
    unsafe { zeile_menu_poll(dirty) }
}

pub fn install_mac_cli() {
    // SAFETY: no arguments or references cross the boundary. The action is
    // queued onto the main thread, outside the editor's command dispatch.
    unsafe { zeile_menu_install_cli() }
}
