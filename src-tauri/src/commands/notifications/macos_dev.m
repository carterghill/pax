#import <AppKit/AppKit.h>
#include <stdbool.h>

extern void pax_mac_message_open(const char *target);
static NSMutableArray<NSPanel *> *banners;
static void layoutBanners(void);

// AppKit draws the card in the current appearance, including when the user
// switches between light and dark mode while a banner is on screen.
@interface PaxMessageCard : NSView
@property(nonatomic, copy) NSString *notificationTarget;
@property(nonatomic, copy) NSString *roomId;
@end

@implementation PaxMessageCard
- (void)openMessage:(id)sender {
    NSPanel *panel = (NSPanel *)self.window;
    [panel orderOut:nil];
    [banners removeObject:panel];
    layoutBanners();
    pax_mac_message_open(self.notificationTarget.UTF8String);
}

- (void)drawRect:(NSRect)dirtyRect {
    BOOL dark = NO;
    if (@available(macOS 10.14, *)) {
        dark = [[self.effectiveAppearance bestMatchFromAppearancesWithNames:
            @[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]] isEqualToString:NSAppearanceNameDarkAqua];
    }
    NSColor *leading = dark ? [NSColor colorWithSRGBRed:0.19 green:0.17 blue:0.25 alpha:1]
                            : [NSColor colorWithSRGBRed:0.94 green:0.92 blue:0.99 alpha:1];
    NSColor *trailing = dark ? [NSColor colorWithSRGBRed:0.14 green:0.14 blue:0.17 alpha:1]
                             : [NSColor colorWithSRGBRed:0.99 green:0.99 blue:1 alpha:1];
    NSBezierPath *shape = [NSBezierPath bezierPathWithRoundedRect:NSInsetRect(self.bounds, 0.5, 0.5)
                                                          xRadius:18 yRadius:18];
    [[[NSGradient alloc] initWithStartingColor:leading endingColor:trailing] drawInBezierPath:shape angle:0];
    [[NSColor.labelColor colorWithAlphaComponent:0.12] setStroke];
    [shape stroke];
}
@end

// A tauri dev executable has no application bundle to register with Notification Center.
static void layoutBanners(void) {
    NSScreen *screen = NSApp.mainWindow.screen ?: NSScreen.mainScreen;
    NSRect area = screen.visibleFrame;
    CGFloat y = NSMaxY(area) - 12;
    for (NSPanel *panel in banners.reverseObjectEnumerator) {
        [panel setFrameTopLeftPoint:NSMakePoint(NSMaxX(area) - NSWidth(panel.frame) - 12, y)];
        y -= NSHeight(panel.frame) + 8;
    }
}

bool pax_show_unbundled_message(const char *title, const char *body, const char *target, const char *roomId, const uint8_t *iconPNG, size_t iconLength) {
    if ([NSBundle.mainBundle.bundleURL.pathExtension.lowercaseString isEqualToString:@"app"]) return false;
    NSString *heading = @(title);
    NSString *preview = @(body);
    NSString *destination = @(target);
    NSString *room = (roomId && roomId[0]) ? @(roomId) : @"";
    // Rust passes an embedded, process-lifetime PNG. Decode it once on the UI thread.
    dispatch_async(dispatch_get_main_queue(), ^{
        static NSImage *paxIcon;
        if (!paxIcon) paxIcon = [[NSImage alloc] initWithData:[NSData dataWithBytes:iconPNG length:iconLength]];

        const CGFloat width = 360, inset = 16, iconSize = 44, gap = 12;
        const CGFloat textWidth = width - 2 * inset - iconSize - gap;
        NSPanel *panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, width, 90)
            styleMask:NSWindowStyleMaskNonactivatingPanel | NSWindowStyleMaskBorderless
            backing:NSBackingStoreBuffered defer:NO];
        panel.title = @"Pax message";
        panel.opaque = NO;
        panel.backgroundColor = NSColor.clearColor;
        panel.hasShadow = YES;
        panel.level = NSStatusWindowLevel;
        panel.hidesOnDeactivate = NO;
        panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
            NSWindowCollectionBehaviorFullScreenAuxiliary | NSWindowCollectionBehaviorIgnoresCycle;

        PaxMessageCard *card = [[PaxMessageCard alloc] initWithFrame:panel.contentView.bounds];
        card.notificationTarget = destination;
        card.roomId = room;
        panel.contentView = card;
        NSImageView *icon = [NSImageView imageViewWithImage:paxIcon];
        icon.imageScaling = NSImageScaleProportionallyUpOrDown;
        [icon setAccessibilityElement:NO];
        NSTextField *source = [NSTextField labelWithString:@"Pax"];
        source.font = [NSFont systemFontOfSize:11 weight:NSFontWeightSemibold];
        source.textColor = NSColor.secondaryLabelColor;
        NSTextField *name = [NSTextField labelWithString:heading];
        name.font = [NSFont systemFontOfSize:14 weight:NSFontWeightSemibold];
        name.lineBreakMode = NSLineBreakByTruncatingTail;
        name.maximumNumberOfLines = 1;
        NSTextField *text = [NSTextField wrappingLabelWithString:preview];
        text.font = [NSFont systemFontOfSize:13];
        text.textColor = NSColor.secondaryLabelColor;
        text.maximumNumberOfLines = 2;
        text.lineBreakMode = NSLineBreakByWordWrapping;
        text.cell.truncatesLastVisibleLine = YES;
        text.preferredMaxLayoutWidth = textWidth;

        for (NSView *view in @[icon, source, name, text]) {
            view.translatesAutoresizingMaskIntoConstraints = NO;
            [card addSubview:view];
        }
        [NSLayoutConstraint activateConstraints:@[
            [icon.leadingAnchor constraintEqualToAnchor:card.leadingAnchor constant:inset],
            [icon.centerYAnchor constraintEqualToAnchor:card.centerYAnchor],
            [icon.widthAnchor constraintEqualToConstant:iconSize],
            [icon.heightAnchor constraintEqualToConstant:iconSize],
            [source.leadingAnchor constraintEqualToAnchor:icon.trailingAnchor constant:gap],
            [source.topAnchor constraintEqualToAnchor:card.topAnchor constant:12],
            [name.leadingAnchor constraintEqualToAnchor:source.leadingAnchor],
            [name.trailingAnchor constraintEqualToAnchor:card.trailingAnchor constant:-inset],
            [name.topAnchor constraintEqualToAnchor:source.bottomAnchor constant:3],
            [text.leadingAnchor constraintEqualToAnchor:source.leadingAnchor],
            [text.widthAnchor constraintEqualToConstant:textWidth],
            [text.topAnchor constraintEqualToAnchor:name.bottomAnchor constant:2],
        ]];
        [card layoutSubtreeIfNeeded];
        [panel setContentSize:NSMakeSize(width, ceil(NSMaxY(card.bounds) - NSMinY(text.frame)) + 12)];
        NSButton *open = [NSButton buttonWithTitle:@"" target:card action:@selector(openMessage:)];
        open.transparent = YES;
        open.frame = card.bounds;
        open.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
        [open setAccessibilityLabel:[@"Open message from " stringByAppendingString:heading]];
        [card addSubview:open];

        if (!banners) banners = [[NSMutableArray alloc] init];
        if (banners.count >= 3) {
            [banners.firstObject orderOut:nil];
            [banners removeObjectAtIndex:0];
        }
        [banners addObject:panel];
        layoutBanners();
        [panel orderFrontRegardless];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            [panel orderOut:nil];
            [banners removeObject:panel];
            layoutBanners();
        });
    });
    return true;
}

bool pax_dismiss_unbundled_rooms(const char *roomsJson) {
    if ([NSBundle.mainBundle.bundleURL.pathExtension.lowercaseString isEqualToString:@"app"]) return false;
    if (!roomsJson || !roomsJson[0]) return true;
    NSData *data = [[NSData alloc] initWithBytes:roomsJson length:strlen(roomsJson)];
    dispatch_async(dispatch_get_main_queue(), ^{
        if (banners.count == 0) return;
        id parsed = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
        if (![parsed isKindOfClass:[NSArray class]]) return;
        NSSet<NSString *> *rooms = [NSSet setWithArray:(NSArray *)parsed];
        if (rooms.count == 0) return;
        NSMutableArray<NSPanel *> *toRemove = [NSMutableArray array];
        for (NSPanel *panel in banners) {
            if ([panel.contentView isKindOfClass:[PaxMessageCard class]]) {
                PaxMessageCard *card = (PaxMessageCard *)panel.contentView;
                if (card.roomId.length > 0 && [rooms containsObject:card.roomId]) {
                    [panel orderOut:nil];
                    [toRemove addObject:panel];
                }
            }
        }
        if (toRemove.count > 0) {
            [banners removeObjectsInArray:toRemove];
            layoutBanners();
        }
    });
    return true;
}

bool pax_dismiss_unbundled_all(void) {
    if ([NSBundle.mainBundle.bundleURL.pathExtension.lowercaseString isEqualToString:@"app"]) return false;
    dispatch_async(dispatch_get_main_queue(), ^{
        for (NSPanel *panel in banners) {
            [panel orderOut:nil];
        }
        [banners removeAllObjects];
    });
    return true;
}
