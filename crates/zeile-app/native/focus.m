// Brings a newly started Zeile to the front.
#import <AppKit/AppKit.h>
#import <dispatch/dispatch.h>

// Rune asks with -[NSApplication activate], which macOS can refuse while another app is
// active. A window opened from a Zeile in front then stays behind it. Starting Zeile is the
// person's own request, so ask once more without that condition.
void zeile_focus_at_launch(void) {
    // Rune's switch for tools that must not take the focus.
    if (NSProcessInfo.processInfo.environment[@"RUNE_OPEN_INACTIVE"]) return;
    __block id token = nil;
    token = [NSNotificationCenter.defaultCenter
        addObserverForName:NSApplicationDidFinishLaunchingNotification
                    object:nil
                     queue:nil
                usingBlock:^(__unused NSNotification *note) {
        [NSNotificationCenter.defaultCenter removeObserver:token];
        token = nil;
        // Rune sets the activation policy in its own handler of this notification. Run after it.
        dispatch_async(dispatch_get_main_queue(), ^{
            if (NSApp.active || NSApp.activationPolicy != NSApplicationActivationPolicyRegular) return;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
            [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
        });
    }];
}
