/* A GUI probe for Prism's AppKit shim: window, controls, layout, actions and paint. */
#include "appkit.h"

extern int printf(const char *, ...);

@interface Controller : NSObject { @public int clicks; double slider; }
- (void)clicked:(id)s;
- (void)slid:(id)s;
@end
@implementation Controller
- (void)clicked:(id)s { (void)s; clicks++; printf("prism gui: clicked %d\n", clicks); }
- (void)slid:(id)s { slider = [(NSSlider *)s doubleValue]; printf("prism gui: slider %.0f\n", slider); }
@end

@interface DemoDataSource : NSObject @end
@implementation DemoDataSource
- (NSInteger)numberOfRowsInTableView:(id)t { (void)t; return 4; }
- (id)tableView:(id)t objectValueForTableColumn:(id)c row:(NSInteger)r {
    (void)t; (void)c;
    return [NSString stringWithFormat:@"row %d", (int)r];
}
@end

@interface DemoView : NSView
@end
@implementation DemoView
- (void)drawRect:(NSRect)r
{
    [[NSColor whiteColor] set];
    NSRectFill(r);
    [[NSColor blackColor] set];
    [@"AppKit controls" drawAtPoint:NSMakePoint(16, 14) withAttributes:nil];
    printf("prism gui: painted\n");
    static int once;
    if (!once) {
        once = 1;
        [[NSApplication sharedApplication] terminate:nil];
    }
}
@end

int main(void)
{
    NSApplication *app = [NSApplication sharedApplication];
    [app setActivationPolicy:0];
    NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(60, 60, 460, 380) styleMask:3 backing:2 defer:0];
    [w setTitle:@"Prism AppKit"];
    NSView *v = [[DemoView alloc] initWithFrame:NSMakeRect(0, 0, 460, 380)];
    [w setContentView:v];

    Controller *c = [[Controller alloc] init];

    NSBox *box = [[NSBox alloc] initWithFrame:NSMakeRect(12, 40, 436, 300)];
    [box setTitle:@"Form"];
    [box setFillColor:[NSColor whiteColor]];
    [v addSubview:box];

    NSTextField *label = [NSTextField labelWithString:@"Name:"];
    [label setFrame:NSMakeRect(28, 82, 90, 22)];
    [v addSubview:label];

    NSTextField *field = [NSTextField textFieldWithString:@"hello, prism"];
    [field setFrame:NSMakeRect(120, 82, 200, 26)];
    [field setPlaceholderString:@"type here"];
    [v addSubview:field];

    NSButton *button = [NSButton buttonWithTitle:@"Click me" target:c action:@selector(clicked:)];
    [button setFrame:NSMakeRect(28, 126, 110, 28)];
    [v addSubview:button];

    NSButton *check = [NSButton checkboxWithTitle:@"Enabled" target:c action:@selector(clicked:)];
    [check setFrame:NSMakeRect(152, 126, 110, 26)];
    [v addSubview:check];

    NSButton *radio = [NSButton radioButtonWithTitle:@"Choice" target:c action:@selector(clicked:)];
    [radio setFrame:NSMakeRect(270, 126, 110, 26)];
    [v addSubview:radio];

    NSSlider *slider = [NSSlider sliderWithValue:30 minValue:0 maxValue:100 target:c action:@selector(slid:)];
    [slider setFrame:NSMakeRect(28, 170, 260, 26)];
    [v addSubview:slider];

    NSProgressIndicator *progress = [[NSProgressIndicator alloc] initWithFrame:NSMakeRect(28, 210, 260, 14)];
    [progress setIndeterminate:0];
    [progress setStyle:0];
    [progress setDoubleValue:65];
    [v addSubview:progress];

    NSImageView *iv = [NSImageView imageViewWithImage:[NSImage imageNamed:@"logo"]];
    [iv setFrame:NSMakeRect(330, 160, 72, 72)];
    [v addSubview:iv];

    NSStackView *stack = [NSStackView stackViewWithViews:[NSArray arrayWithObjects:[NSTextField labelWithString:@"Stack A"], [NSTextField labelWithString:@"Stack B"], nil]];
    [stack setOrientation:1];
    [stack setSpacing:7];
    [stack setFrame:NSMakeRect(28, 236, 200, 60)];
    [v addSubview:stack];

    NSTableView *table = [NSTableView tableView];
    [table setFrame:NSMakeRect(20, 20, 360, 140)];
    NSTableColumn *c1 = [NSTableColumn tableColumnWithIdentifier:@"name"];
    [c1 setTitle:@"Name"]; [c1 setWidth:160];
    NSTableColumn *c2 = [NSTableColumn tableColumnWithIdentifier:@"value"];
    [c2 setTitle:@"Value"]; [c2 setWidth:160];
    [table addTableColumn:c1]; [table addTableColumn:c2];
    DemoDataSource *ds = [[DemoDataSource alloc] init];
    [table setDataSource:ds];
    [table setRowHeight:22];

    NSTabView *tabs = [[NSTabView alloc] initWithFrame:NSMakeRect(220, 40, 216, 190)];
    NSTabViewItem *ti1 = [NSTabViewItem tabViewItemWithIdentifier:@"One"];
    NSView *tab1 = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 216, 160)];
    [tab1 addSubview:table];
    [ti1 setView:tab1]; [ti1 setLabel:@"Package"];
    NSTabViewItem *ti2 = [NSTabViewItem tabViewItemWithIdentifier:@"Two"];
    NSView *tab2 = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 216, 160)];
    [tab2 addSubview:[NSTextField labelWithString:@"Second tab"]];
    [ti2 setView:tab2]; [ti2 setLabel:@"Info"];
    [tabs addTabViewItem:ti1]; [tabs addTabViewItem:ti2];
    [tabs selectTabViewItemAtIndex:1];
    [tabs selectTabViewItemAtIndex:0];
    [v addSubview:tabs];

    NSAlert *alert = [[NSAlert alloc] init];
    [alert setMessageText:@"Prism alert"];
    [alert setInformativeText:@"This is a sheet-style modal."];
    [alert addButtonWithTitle:@"OK"];
    [alert addButtonWithTitle:@"Cancel"];
    printf("prism gui: table rows=%d tabs=%d alert buttons=%lu\n", (int)[table numberOfRows], (int)[tabs numberOfTabViewItems], (unsigned long)[[alert buttons] count]);

    [w makeKeyAndOrderFront:nil];
    [button performClick:nil];
    [check performClick:nil];
    [radio performClick:nil];
    [slider setDoubleValue:75];
    [c slid:slider];
    [app run];
    printf("prism gui: done clicks=%d\n", c->clicks);
    return 0;
}
