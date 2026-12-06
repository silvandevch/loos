/* The AppKit subset the Prism GUI probe uses. Declared here so the probe builds on Linux with
 * ld64.lld and links against whatever AppKit the runtime provides (the loader resolves these). */
typedef signed char BOOL;
typedef unsigned long NSUInteger;
typedef long NSInteger;
typedef double CGFloat;
typedef struct { CGFloat x, y; } NSPoint;
typedef struct { CGFloat width, height; } NSSize;
typedef struct { NSPoint origin; NSSize size; } NSRect;

#define NSMakePoint(x, y) ((NSPoint){(x), (y)})
#define NSMakeSize(w, h) ((NSSize){(w), (h)})
#define NSMakeRect(x, y, w, h) ((NSRect){{(x), (y)}, {(w), (h)}})
#define NSWidth(r) ((r).size.width)
#define NSHeight(r) ((r).size.height)

__attribute__((objc_root_class))
@interface NSObject { Class isa; }
+ (id)alloc;
+ (id)new;
- (id)init;
- (void)dealloc;
- (id)retain;
- (void)release;
- (id)autorelease;
@end

@interface NSApplication : NSObject
+ (id)sharedApplication;
- (void)setActivationPolicy:(NSInteger)p;
- (void)run;
- (void)terminate:(id)s;
- (BOOL)isRunning;
@end

@interface NSWindow : NSObject
- (id)initWithContentRect:(NSRect)r styleMask:(NSUInteger)m backing:(NSUInteger)b defer:(BOOL)d;
- (void)setTitle:(id)t;
- (void)setContentView:(id)v;
- (void)makeKeyAndOrderFront:(id)s;
- (void)close;
@end

@interface NSView : NSObject
- (id)initWithFrame:(NSRect)r;
- (void)setFrame:(NSRect)r;
- (NSRect)frame;
- (void)addSubview:(id)v;
- (void)removeFromSuperview;
- (void)setNeedsDisplay:(BOOL)b;
- (void)sizeToFit;
- (void)drawRect:(NSRect)r;
@end

@interface NSArray : NSObject
+ (id)array;
+ (id)arrayWithObjects:(id)first, ...;
- (NSUInteger)count;
@end

@interface NSColor : NSObject
+ (id)redColor;
+ (id)whiteColor;
+ (id)blackColor;
+ (id)colorWithCalibratedRed:(CGFloat)r green:(CGFloat)g blue:(CGFloat)b alpha:(CGFloat)a;
- (void)set;
@end

@interface NSString : NSObject
+ (id)stringWithFormat:(id)f, ...;
- (const char *)UTF8String;
@end

@interface NSString (PrismDraw)
- (void)drawAtPoint:(NSPoint)p withAttributes:(id)a;
- (void)drawInRect:(NSRect)r withAttributes:(id)a;
@end

void NSRectFill(NSRect r);
void NSFrameRect(NSRect r);

#define nil ((id)0)

/* Controls and containers from the expanded AppKit shim. */
@interface NSControl : NSView
- (id)target;
- (void)setTarget:(id)t;
- (SEL)action;
- (void)setAction:(SEL)a;
- (void)sendAction;
- (BOOL)isEnabled;
- (void)setEnabled:(BOOL)b;
- (int)intValue;
- (void)setIntValue:(int)v;
@end

@interface NSButton : NSControl
+ (id)buttonWithTitle:(id)title target:(id)t action:(SEL)a;
+ (id)checkboxWithTitle:(id)title target:(id)t action:(SEL)a;
+ (id)radioButtonWithTitle:(id)title target:(id)t action:(SEL)a;
- (void)setTitle:(id)t;
- (id)title;
- (void)setButtonType:(NSInteger)t;
- (NSInteger)state;
- (void)setState:(NSInteger)s;
- (void)setBordered:(BOOL)b;
- (void)setAlternateTitle:(id)t;
- (void)performClick:(id)sender;
@end

@interface NSTextField : NSControl
+ (id)labelWithString:(id)s;
+ (id)textFieldWithString:(id)s;
- (id)stringValue;
- (void)setStringValue:(id)s;
- (void)setEditable:(BOOL)b;
- (void)setSelectable:(BOOL)b;
- (void)setBezeled:(BOOL)b;
- (void)setDrawsBackground:(BOOL)b;
- (void)setPlaceholderString:(id)s;
@end

@interface NSSlider : NSControl
+ (id)sliderWithValue:(double)v minValue:(double)lo maxValue:(double)hi target:(id)t action:(SEL)a;
- (double)doubleValue;
- (void)setDoubleValue:(double)v;
- (double)minValue;
- (void)setMinValue:(double)v;
- (double)maxValue;
- (void)setMaxValue:(double)v;
- (void)setVertical:(BOOL)b;
@end

@interface NSProgressIndicator : NSView
- (void)setDoubleValue:(double)v;
- (double)doubleValue;
- (void)setMinValue:(double)v;
- (void)setMaxValue:(double)v;
- (void)setIndeterminate:(BOOL)b;
- (void)startAnimation:(id)s;
- (void)stopAnimation:(id)s;
- (void)setStyle:(NSInteger)s;
@end

@interface NSImage : NSObject
+ (id)imageNamed:(id)name;
- (NSSize)size;
- (void)setSize:(NSSize)s;
@end

@interface NSImageView : NSView
+ (id)imageViewWithImage:(id)i;
- (void)setImage:(id)i;
@end

@interface NSBox : NSView
- (void)setTitle:(id)t;
- (void)setFillColor:(id)c;
- (void)setBoxType:(NSInteger)t;
@end

@interface NSStackView : NSView
+ (id)stackViewWithViews:(id)views;
- (void)setOrientation:(NSInteger)o;
- (void)setSpacing:(double)s;
- (void)setFrame:(NSRect)r;
- (void)addArrangedSubview:(id)v;
@end

@interface NSTableColumn : NSObject
+ (id)tableColumnWithIdentifier:(id)ident;
- (void)setTitle:(id)t;
- (void)setWidth:(double)w;
@end

@interface NSTableView : NSView
+ (id)tableView;
- (void)addTableColumn:(id)c;
- (void)setDataSource:(id)ds;
- (void)setRowHeight:(double)h;
- (NSInteger)numberOfRows;
@end

@interface NSTabViewItem : NSObject
+ (id)tabViewItemWithIdentifier:(id)i;
- (void)setLabel:(id)l;
- (void)setView:(id)v;
@end

@interface NSTabView : NSView
- (void)addTabViewItem:(id)item;
- (void)selectTabViewItemAtIndex:(NSInteger)i;
- (NSInteger)numberOfTabViewItems;
@end

@interface NSSplitView : NSView
- (void)setVertical:(BOOL)b;
- (void)adjustSubviews;
@end

@interface NSAlert : NSObject
- (void)setMessageText:(id)s;
- (void)setInformativeText:(id)s;
- (void)addButtonWithTitle:(id)t;
- (id)buttons;
- (NSInteger)runModal;
@end
