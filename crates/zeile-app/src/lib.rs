//! Tiny AppKit bridge for the macOS binary. The editor itself forbids unsafe code.
#![cfg(target_os = "macos")]

unsafe extern "C" {
    fn zeile_prepare_launch();
    fn zeile_menu_poll(dirty: bool) -> u8;
    fn zeile_menu_check_updates();
    fn zeile_menu_install_cli();
}

/// Prepares AppKit for the first window: held letters repeat, and the window comes to the front
/// even while another app, such as a second Zeile, is active. Call it once, before the event
/// loop starts.
pub fn prepare_launch() {
    // SAFETY: registers a default and a one-time AppKit observer, and takes no arguments.
    unsafe { zeile_prepare_launch() }
}

/// Called on the Rune event loop. AppKit checks the thread before touching the menu.
pub fn poll_mac_menu(dirty: bool) -> u8 {
    // SAFETY: the linked native/menu.m function takes a C bool and borrows nothing.
    unsafe { zeile_menu_poll(dirty) }
}

pub fn install_mac_cli() {
    // SAFETY: no arguments or references cross the boundary. The action is
    // queued onto the main thread, outside the editor's command dispatch.
    unsafe { zeile_menu_install_cli() }
}

pub fn check_mac_updates() {
    // SAFETY: this queues the AppKit action on the main thread and takes no pointers.
    unsafe { zeile_menu_check_updates() }
}
