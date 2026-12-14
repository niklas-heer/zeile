// Run with scripts/check-macos on the release Mac. No update requests or real
// CLI links, and no preference writes to the installed application.
#import "menu.m"
#import <assert.h>

int main(int argc, const char **argv) {
    @autoreleasepool {
        assert(argc == 3);
        NSString *root = [NSString stringWithUTF8String:argv[1]];
        NSBundle *app = [NSBundle bundleWithPath:[NSString stringWithUTF8String:argv[2]]];
        assert(app && [app objectForInfoDictionaryKey:@"SUPublicEDKey"]);
        NSFileManager *fm = NSFileManager.defaultManager;
        NSString *command = [root stringByAppendingPathComponent:@"bin/zeile"];
        assert(linkCLI(app.executablePath, command, NULL));
        assert(linkCLI(app.executablePath, command, NULL));
        assert(!linkCLI(@"/other/zeile", command, NULL));
        assert([fm removeItemAtPath:command error:NULL]);
        assert(linkCLI(@"/missing/zeile", command, NULL));
        assert(!linkCLI(app.executablePath, command, NULL));
        assert([fm removeItemAtPath:command error:NULL]);
        assert([fm createFileAtPath:command contents:nil attributes:nil]);
        assert(!linkCLI(app.executablePath, command, NULL));

        [NSApplication sharedApplication];
        NSMenu *menu = [NSMenu new];
        ZEMenu *bridge = [ZEMenu new];
        [bridge attach:menu bundle:app start:NO];
        assert(bridge.controller);
        assert([menu itemWithTitle:@"Check for Updates…"].target == bridge);
        assert([menu itemWithTitle:@"Automatically Check for Updates"].target == bridge);
        assert([menu itemWithTitle:@"Install zeile Command in PATH…"].target == bridge);
        assert(![bridge updater:nil shouldPostponeRelaunchForUpdate:nil untilInvokingBlock:^{}]);

        NSString *receipt = [root stringByAppendingPathComponent:@"Caskroom/zeile/1.4.0,1/Zeile.app"];
        assert(linkCLI(app.bundlePath, receipt, NULL));
        assert(managed(app.bundlePath));
        assert(!ownsBundle(root, @"/Applications/Another.app"));
        NSMenu *brewMenu = [NSMenu new];
        ZEMenu *brew = [ZEMenu new];
        [brew attach:brewMenu bundle:app start:NO];
        assert(!brew.controller && brewMenu.numberOfItems == 0);
        puts("Sparkle loaded. Direct and managed menus and exclusive CLI links passed.");
    }
}
