// Built into the app and standalone CLI. Only the direct-download app loads
// its embedded Sparkle framework. Keep standalone CLI startup independent of it.
#import <AppKit/AppKit.h>
#import <dispatch/dispatch.h>
#import <stdbool.h>

// The subset of Sparkle's Objective-C interface we use. No link-time dependency.
@protocol ZEUpdater <NSObject>
@property BOOL automaticallyChecksForUpdates;
@end
@protocol ZEController <NSObject>
- (instancetype)initWithStartingUpdater:(BOOL)start updaterDelegate:(id)delegate userDriverDelegate:(id)driver;
@property (readonly) id<ZEUpdater> updater;
- (void)checkForUpdates:(id)sender;
@end

// Homebrew leaves Caskroom/zeile/<version>/Zeile.app pointing at the
// installed bundle. Match the destination so a second direct copy is independent.
static BOOL ownsBundle(NSString *prefix, NSString *bundle) {
    NSFileManager *fm = NSFileManager.defaultManager;
    NSString *room = [prefix stringByAppendingPathComponent:@"Caskroom/zeile"];
    for (NSString *version in [fm contentsOfDirectoryAtPath:room error:NULL]) {
        NSString *receipt = [[room stringByAppendingPathComponent:version] stringByAppendingPathComponent:@"Zeile.app"];
        if ([fm destinationOfSymbolicLinkAtPath:receipt error:NULL] &&
            [receipt.stringByResolvingSymlinksInPath isEqualToString:bundle.stringByResolvingSymlinksInPath])
            return YES;
    }
    return NO;
}

static BOOL managed(NSString *bundle) {
    NSDictionary *env = NSProcessInfo.processInfo.environment;
    NSMutableSet *prefixes = [NSMutableSet setWithObjects:@"/opt/homebrew", @"/usr/local", nil];
    if ([env[@"HOMEBREW_PREFIX"] isAbsolutePath]) [prefixes addObject:env[@"HOMEBREW_PREFIX"]];
    for (NSString *dir in [env[@"PATH"] componentsSeparatedByString:@":"]) {
        if (dir.isAbsolutePath && [dir.lastPathComponent isEqualToString:@"bin"])
            [prefixes addObject:dir.stringByDeletingLastPathComponent];
    }
    for (NSString *prefix in prefixes)
        if (ownsBundle(prefix, bundle)) return YES;
    return NO;
}

static void notice(NSString *title, NSString *message, NSString *copy) {
    NSAlert *alert = [NSAlert new];
    alert.messageText = title;
    alert.informativeText = message;
    [alert addButtonWithTitle:@"OK"];
    if (copy) [alert addButtonWithTitle:@"Copy Command"];
    if ([alert runModal] == NSAlertSecondButtonReturn && copy) {
        [NSPasteboard.generalPasteboard clearContents];
        [NSPasteboard.generalPasteboard setString:copy forType:NSPasteboardTypeString];
    }
}

// Creation is exclusive, including when a dangling symlink occupies the name.
static BOOL linkCLI(NSString *executable, NSString *link, NSError **error) {
    NSFileManager *fm = NSFileManager.defaultManager;
    if ([[fm destinationOfSymbolicLinkAtPath:link error:NULL] isEqualToString:executable]) return YES;
    if (![fm createDirectoryAtPath:link.stringByDeletingLastPathComponent
          withIntermediateDirectories:YES attributes:nil error:error]) return NO;
    return [fm createSymbolicLinkAtPath:link withDestinationPath:executable error:error];
}

void zeile_menu_install_cli(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        NSBundle *bundle = NSBundle.mainBundle;
        if (![bundle.bundlePath.pathExtension isEqualToString:@"app"]) {
            notice(@"Zeile is running from the CLI", @"Open Zeile.app from Applications to link its command.", nil);
            return;
        }
        if (managed(bundle.bundlePath)) {
            notice(@"Homebrew manages this installation", @"The Zeile cask already provides the zeile command. Run brew info --cask zeile to check it.", @"brew info --cask zeile");
            return;
        }
        if ([bundle.bundlePath hasPrefix:@"/Volumes/"] || [bundle.bundlePath containsString:@"/AppTranslocation/"]) {
            notice(@"Move Zeile to Applications first", @"Then reopen the app and install the command again.", nil);
            return;
        }
        NSString *link = [NSHomeDirectory() stringByAppendingPathComponent:@".local/bin/zeile"];
        NSError *error = nil;
        if (!linkCLI(bundle.executablePath, link, &error)) {
            notice(@"Could not install zeile", [NSString stringWithFormat:@"%@\n%@\nNo existing command was replaced.", link, error.localizedDescription], nil);
            return;
        }
        NSString *line = @"export PATH=\"$HOME/.local/bin:$PATH\"";
        notice(@"Installed ~/.local/bin/zeile",
               [NSString stringWithFormat:@"Try zeile --version in Terminal. If you need to add the directory to PATH, put this line in ~/.zshrc and open a new terminal window.\n\n%@", line], line);
    });
}

@interface ZEMenu : NSObject
@property (strong) id<ZEController> controller;
@property (strong) NSMenuItem *automatic;
@property (copy) void (^resumeInstall)(void);
@property BOOL dirty;
@end

@implementation ZEMenu
- (void)installCLI:(id)sender { zeile_menu_install_cli(); }
- (void)check:(id)sender { [self.controller checkForUpdates:sender]; }
- (void)toggle:(id)sender {
    id<ZEUpdater> updater = self.controller.updater;
    updater.automaticallyChecksForUpdates = !updater.automaticallyChecksForUpdates;
}
- (BOOL)validateMenuItem:(NSMenuItem *)item {
    if (item == self.automatic)
        item.state = self.controller.updater.automaticallyChecksForUpdates ? NSControlStateValueOn : NSControlStateValueOff;
    return YES;
}
- (BOOL)updater:(id)updater shouldPostponeRelaunchForUpdate:(id)item untilInvokingBlock:(void (^)(void))install {
    if (!self.dirty) return NO;
    self.resumeInstall = install;
    dispatch_async(dispatch_get_main_queue(), ^{
        notice(@"Save your changes to finish updating", @"Zeile will restart when all edited files are saved.", nil);
    });
    return YES;
}
- (void)attach:(NSMenu *)menu bundle:(NSBundle *)bundle start:(BOOL)start {
    if (managed(bundle.bundlePath)) return;
    NSInteger slot = MIN(1, menu.numberOfItems);
    [menu insertItem:NSMenuItem.separatorItem atIndex:slot++];
    if ([bundle objectForInfoDictionaryKey:@"SUPublicEDKey"]) {
        NSString *path = [bundle.privateFrameworksPath stringByAppendingPathComponent:@"Sparkle.framework"];
        NSBundle *framework = [NSBundle bundleWithPath:path];
        if ([framework load]) {
            Class cls = [framework classNamed:@"SPUStandardUpdaterController"];
            self.controller = [(id<ZEController>)[cls alloc] initWithStartingUpdater:start updaterDelegate:self userDriverDelegate:nil];
        }
        if (self.controller) {
            [menu insertItemWithTitle:@"Check for Updates…" action:@selector(check:) keyEquivalent:@"" atIndex:slot++].target = self;
            self.automatic = [menu insertItemWithTitle:@"Automatically Check for Updates" action:@selector(toggle:) keyEquivalent:@"" atIndex:slot++];
            self.automatic.target = self;
        } else {
            NSLog(@"Zeile could not load its embedded Sparkle framework");
        }
    }
    [menu insertItemWithTitle:@"Install zeile Command in PATH…" action:@selector(installCLI:) keyEquivalent:@"" atIndex:slot].target = self;
}
@end

void zeile_menu_poll(bool dirty) {
    if (!NSThread.isMainThread) return;
    static ZEMenu *bridge;
    if (!bridge) {
        NSMenu *root = NSApp.mainMenu;
        if (!root.numberOfItems) return;
        NSMenu *menu = [root itemAtIndex:0].submenu;
        if (!menu) return;
        bridge = [ZEMenu new];
        bridge.dirty = dirty;
        NSBundle *bundle = NSBundle.mainBundle;
        if ([bundle.bundleIdentifier isEqualToString:@"com.niklasheer.zeile"])
            [bridge attach:menu bundle:bundle start:YES];
    }
    bridge.dirty = dirty;
    if (!dirty && bridge.resumeInstall) {
        dispatch_async(dispatch_get_main_queue(), bridge.resumeInstall);
        bridge.resumeInstall = nil;
    }
}
