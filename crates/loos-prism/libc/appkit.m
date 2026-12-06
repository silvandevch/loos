/* AppKit for macOS programs on LoOS, built on the win32k window bridge.
 *
 * This is the first slice: NSApplication, NSWindow, NSView, NSResponder, NSColor, NSFont,
 * NSBezierPath, NSEvent and the drawing helpers. A window is a LoOS window; painting forwards
 * rectangles, lines and text through `__prism_win_*`. Coordinates are the AppKit top-left space
 * (the default view is flipped), which is also the bridge's space. */
#include "foundation.h"

@class NSWindow;

@interface NSString (PrismUTF8)
+ (id)stringWithUTF8String:(const char *)s;
@end
@interface NSObject (NSControlTextDelegate)
- (void)controlTextDidEndEditing:(id)note;
@end
@interface NSObject (PrismErrorDescription)
- (id)localizedDescription;
@end
@interface NSObject (PrismConstraintApply)
- (void)apply;
@end

typedef double CGFloat;
typedef struct { CGFloat x, y; } NSPoint;
typedef struct { CGFloat width, height; } NSSize;
typedef struct { NSPoint origin; NSSize size; } NSRect;

#define NSMakePoint(x, y) ((NSPoint){(x), (y)})
#define NSMakeSize(w, h) ((NSSize){(w), (h)})
#define NSMakeRect(x, y, w, h) ((NSRect){{(x), (y)}, {(w), (h)}})
#define NSZeroRect NSMakeRect(0, 0, 0, 0)
#define NSWidth(r) ((r).size.width)
#define NSHeight(r) ((r).size.height)
#define NSMinX(r) ((r).origin.x)
#define NSMinY(r) ((r).origin.y)
#define NSMaxX(r) ((r).origin.x + (r).size.width)
#define NSMaxY(r) ((r).origin.y + (r).size.height)

#define NSBackingStoreBuffered 2
#define NSWindowStyleMaskBorderless 0
#define NSWindowStyleMaskTitled 1
#define NSWindowStyleMaskClosable 2
#define NSWindowStyleMaskMiniaturizable 4
#define NSWindowStyleMaskResizable 8
#define NSApplicationActivationPolicyRegular 0
#define NSApplicationActivationPolicyAccessory 1

#define WM_DESTROY 0x0002
#define WM_PAINT 0x000F
#define WM_CLOSE 0x0010
#define WM_QUIT 0x0012
#define WM_KEYDOWN 0x0100
#define WM_KEYUP 0x0101
#define WM_MOUSEMOVE 0x0200
#define WM_LBUTTONDOWN 0x0201
#define WM_LBUTTONUP 0x0202

struct prism_win_event {
    unsigned int hwnd, message;
    unsigned long long wparam;
    long long lparam;
    int x, y;
};

extern long __prism_win_create(const char *, int, int, int, int, unsigned);
extern long __prism_win_show(unsigned, int);
extern long __prism_win_next_event(unsigned, struct prism_win_event *);
extern long __prism_win_fill(unsigned, int, int, int, int, unsigned);
extern long __prism_win_text(unsigned, int, int, const char *, unsigned);
extern long __prism_win_text_ex(unsigned, int, int, const char *, unsigned, int);
extern long __prism_win_text_width(unsigned, const char *, int);
extern long __prism_win_line(unsigned, int, int, int, int, unsigned);
extern long __prism_win_destroy(unsigned);
extern long __prism_win_invalidate(unsigned);
extern long __prism_win_set_title(unsigned, const char *);
extern long __prism_win_post_quit(int);

static unsigned g_paint_hwnd;
static double g_base_x, g_base_y;
static unsigned g_fill_color = 0x00ffffff, g_stroke_color = 0x00000000;

static unsigned colorref(id color) {
    if (!color) return 0;
    struct prism_color { Class isa; double r, g, b, a; };
    struct prism_color *c = (struct prism_color *)color;
    int r = (int)(c->r * 255.0 + 0.5), g = (int)(c->g * 255.0 + 0.5), b = (int)(c->b * 255.0 + 0.5);
    if (r < 0) r = 0; if (r > 255) r = 255;
    if (g < 0) g = 0; if (g > 255) g = 255;
    if (b < 0) b = 0; if (b > 255) b = 255;
    return ((unsigned)b << 16) | ((unsigned)g << 8) | (unsigned)r;
}

void NSRectFill(NSRect r);
extern id g_modal_alert;
void prism_alert_draw(NSWindow *w);

static const double UI_FONT = 13.0;
static unsigned rgb(double r, double g, double b) {
    int ri = (int)(r * 255.0 + 0.5), gi = (int)(g * 255.0 + 0.5), bi = (int)(b * 255.0 + 0.5);
    if (ri < 0) ri = 0; if (ri > 255) ri = 255;
    if (gi < 0) gi = 0; if (gi > 255) gi = 255;
    if (bi < 0) bi = 0; if (bi > 255) bi = 255;
    return ((unsigned)bi << 16) | ((unsigned)gi << 8) | (unsigned)ri;
}
static const unsigned C_TEXT = 0x00202020, C_DIM = 0x00707070, C_WHITE = 0x00FFFFFF;
static const unsigned C_ACCENT = 0x00FF7A00; /* macOS blue, stored BGR in a COLORREF */
static const unsigned C_TRACK = 0x00E0E0E0, C_BORDER = 0x00B0B0B0, C_FIELD = 0x00FFFFFF;

static double text_w(const char *s, int size) {
    if (!g_paint_hwnd || !s) return (double)strlen(s) * (double)size * 0.58;
    long w = __prism_win_text_width(g_paint_hwnd, s, size);
    return w > 0 ? (double)w : (double)strlen(s) * (double)size * 0.58;
}
static void text_at(const char *s, double x, double y, unsigned color, double size) {
    if (!g_paint_hwnd || !s) return;
    __prism_win_text_ex(g_paint_hwnd, (int)x, (int)y, s, color, (int)size);
}
static void text_in(const char *s, NSRect r, int align, unsigned color, double size) {
    if (!s) return;
    double w = text_w(s, (int)size);
    double x = r.origin.x + 4;
    if (align == 1) x = r.origin.x + (r.size.width - w) / 2;
    else if (align == 2) x = r.origin.x + r.size.width - w - 4;
    if (x < r.origin.x + 2) x = r.origin.x + 2;
    double y = r.origin.y + (r.size.height - size * 1.25) / 2;
    text_at(s, x, y, color, size);
}
static void fill_rect_c(unsigned c, double x, double y, double w, double h) {
    NSRectFill(NSMakeRect(x, y, w, h));
}

/* ---------------------------------------------------------------- NSResponder */

@interface NSResponder : NSObject { @public id _next; }
- (id)init;
- (id)nextResponder;
- (void)setNextResponder:(id)r;
- (BOOL)acceptsFirstResponder;
- (void)keyDown:(id)e;
- (void)keyUp:(id)e;
- (void)mouseDown:(id)e;
- (void)mouseUp:(id)e;
- (void)mouseMoved:(id)e;
- (void)mouseDragged:(id)e;
@end

@implementation NSResponder
- (id)init { return self; }
- (id)nextResponder { return _next; }
- (void)setNextResponder:(id)r { _next = r; }
- (BOOL)acceptsFirstResponder { return NO; }
- (void)keyDown:(id)e { (void)e; }
- (void)keyUp:(id)e { (void)e; }
- (void)mouseDown:(id)e { (void)e; }
- (void)mouseUp:(id)e { (void)e; }
- (void)mouseMoved:(id)e { (void)e; }
- (void)mouseDragged:(id)e { (void)e; }
@end

/* ---------------------------------------------------------------- NSColor */

@interface NSColor : NSObject { @public double r, g, b, a; }
+ (id)colorWithCalibratedRed:(CGFloat)r green:(CGFloat)g blue:(CGFloat)b alpha:(CGFloat)a;
+ (id)colorWithDeviceRed:(CGFloat)r green:(CGFloat)g blue:(CGFloat)b alpha:(CGFloat)a;
+ (id)colorWithWhite:(CGFloat)w alpha:(CGFloat)a;
+ (id)blackColor;
+ (id)whiteColor;
+ (id)grayColor;
+ (id)lightGrayColor;
+ (id)darkGrayColor;
+ (id)redColor;
+ (id)greenColor;
+ (id)blueColor;
+ (id)yellowColor;
+ (id)orangeColor;
+ (id)purpleColor;
+ (id)brownColor;
+ (id)cyanColor;
+ (id)magentaColor;
+ (id)clearColor;
- (void)set;
- (void)setFill;
- (void)setStroke;
- (id)colorUsingColorSpaceName:(id)name;
@end

@implementation NSColor
+ (id)colorWithCalibratedRed:(CGFloat)r green:(CGFloat)g blue:(CGFloat)b alpha:(CGFloat)a {
    NSColor *c = [[self alloc] init];
    c->r = r; c->g = g; c->b = b; c->a = a;
    return [c autorelease];
}
+ (id)colorWithDeviceRed:(CGFloat)r green:(CGFloat)g blue:(CGFloat)b alpha:(CGFloat)a { return [self colorWithCalibratedRed:r green:g blue:b alpha:a]; }
+ (id)colorWithWhite:(CGFloat)w alpha:(CGFloat)a { return [self colorWithCalibratedRed:w green:w blue:w alpha:a]; }
+ (id)blackColor { return [self colorWithWhite:0.0 alpha:1.0]; }
+ (id)whiteColor { return [self colorWithWhite:1.0 alpha:1.0]; }
+ (id)grayColor { return [self colorWithWhite:0.5 alpha:1.0]; }
+ (id)lightGrayColor { return [self colorWithWhite:0.667 alpha:1.0]; }
+ (id)darkGrayColor { return [self colorWithWhite:0.333 alpha:1.0]; }
+ (id)redColor { return [self colorWithCalibratedRed:1 green:0 blue:0 alpha:1]; }
+ (id)greenColor { return [self colorWithCalibratedRed:0 green:1 blue:0 alpha:1]; }
+ (id)blueColor { return [self colorWithCalibratedRed:0 green:0 blue:1 alpha:1]; }
+ (id)yellowColor { return [self colorWithCalibratedRed:1 green:1 blue:0 alpha:1]; }
+ (id)orangeColor { return [self colorWithCalibratedRed:1 green:0.5 blue:0 alpha:1]; }
+ (id)purpleColor { return [self colorWithCalibratedRed:0.5 green:0 blue:0.5 alpha:1]; }
+ (id)brownColor { return [self colorWithCalibratedRed:0.6 green:0.4 blue:0.2 alpha:1]; }
+ (id)cyanColor { return [self colorWithCalibratedRed:0 green:1 blue:1 alpha:1]; }
+ (id)magentaColor { return [self colorWithCalibratedRed:1 green:0 blue:1 alpha:1]; }
+ (id)clearColor { return [self colorWithCalibratedRed:0 green:0 blue:0 alpha:0]; }
- (void)set { g_fill_color = colorref(self); g_stroke_color = colorref(self); }
- (void)setFill { g_fill_color = colorref(self); }
- (void)setStroke { g_stroke_color = colorref(self); }
- (id)colorUsingColorSpaceName:(id)name { (void)name; return self; }
@end

/* ---------------------------------------------------------------- NSFont */

@interface NSFont : NSObject { @public double _size; id _name; }
+ (id)systemFontOfSize:(CGFloat)s;
+ (id)boldSystemFontOfSize:(CGFloat)s;
+ (id)systemFontOfSize:(CGFloat)s weight:(CGFloat)w;
+ (id)fontWithName:(id)name size:(CGFloat)s;
+ (id)userFixedPitchFontOfSize:(CGFloat)s;
+ (id)labelFontOfSize:(CGFloat)s;
- (CGFloat)pointSize;
- (id)fontName;
- (CGFloat)ascender;
- (CGFloat)descender;
- (CGFloat)capHeight;
- (CGFloat)xHeight;
@end

@implementation NSFont
+ (id)systemFontOfSize:(CGFloat)s {
    NSFont *f = [[self alloc] init];
    f->_size = s;
    f->_name = [@"Helvetica" retain];
    return [f autorelease];
}
+ (id)boldSystemFontOfSize:(CGFloat)s { return [self systemFontOfSize:s]; }
+ (id)systemFontOfSize:(CGFloat)s weight:(CGFloat)w { (void)w; return [self systemFontOfSize:s]; }
+ (id)fontWithName:(id)name size:(CGFloat)s { NSFont *f = [self systemFontOfSize:s]; f->_name = [name retain]; return f; }
+ (id)userFixedPitchFontOfSize:(CGFloat)s { return [self systemFontOfSize:s]; }
+ (id)labelFontOfSize:(CGFloat)s { return [self systemFontOfSize:s]; }
- (CGFloat)pointSize { return _size; }
- (id)fontName { return _name; }
- (CGFloat)ascender { return _size * 0.8; }
- (CGFloat)descender { return -_size * 0.2; }
- (CGFloat)capHeight { return _size * 0.7; }
- (CGFloat)xHeight { return _size * 0.5; }
- (void)dealloc { [_name release]; [super dealloc]; }
@end

/* ---------------------------------------------------------------- NSString drawing */

@interface NSObject (NSApplicationDelegate)
- (void)applicationWillFinishLaunching:(id)n;
- (void)applicationDidFinishLaunching:(id)n;
@end

@interface NSString (PrismAppKitInit)
- (id)initWithUTF8String:(const char *)s;
@end

@interface NSString (AppKit)
- (void)drawAtPoint:(NSPoint)p withAttributes:(id)attrs;
- (void)drawInRect:(NSRect)r withAttributes:(id)attrs;
- (NSSize)sizeWithAttributes:(id)attrs;
@end

@implementation NSString (AppKit)
- (void)drawAtPoint:(NSPoint)p withAttributes:(id)attrs {
    (void)attrs;
    if (!g_paint_hwnd) return;
    __prism_win_text(g_paint_hwnd, (int)(g_base_x + p.x), (int)(g_base_y + p.y), [self UTF8String], g_stroke_color);
}
- (void)drawInRect:(NSRect)r withAttributes:(id)attrs {
    (void)r;
    [self drawAtPoint:r.origin withAttributes:attrs];
}
- (NSSize)sizeWithAttributes:(id)attrs {
    (void)attrs;
    NSUInteger n = [self length];
    return NSMakeSize((CGFloat)n * 8.0, 16.0);
}
@end

/* ---------------------------------------------------------------- NSView */

extern unsigned prism_window_hwnd(id);

@interface NSView : NSResponder {
  @public
    NSRect _frame;
    id _window;
    id _superview;
    id _subviews;
    BOOL _needs;
    BOOL _flipped;
    BOOL _hidden;
    BOOL _translates;
    NSUInteger _autoresize;
    id _constraints;
}
- (id)initWithFrame:(NSRect)r;
- (NSRect)frame;
- (void)setFrame:(NSRect)r;
- (void)setFrameSize:(NSSize)s;
- (void)setFrameOrigin:(NSPoint)p;
- (NSPoint)frameOrigin;
- (NSRect)bounds;
- (void)addSubview:(id)v;
- (void)removeFromSuperview;
- (void)replaceSubview:(id)old with:(id)new;
- (id)subviews;
- (id)window;
- (id)superview;
- (void)setNeedsDisplay:(BOOL)b;
- (void)setNeedsDisplayInRect:(NSRect)r;
- (void)display;
- (void)displayIfNeeded;
- (void)drawRect:(NSRect)r;
- (BOOL)isFlipped;
- (void)setWantsLayer:(BOOL)b;
- (id)layer;
- (void)setAutoresizingMask:(NSUInteger)m;
- (NSUInteger)autoresizingMask;
- (BOOL)isHidden;
- (void)setHidden:(BOOL)h;
- (id)hitTest:(NSPoint)p;
- (NSPoint)convertPoint:(NSPoint)p fromView:(id)v;
- (NSPoint)convertPoint:(NSPoint)p toView:(id)v;
- (void)viewDidMoveToWindow;
- (void)layout;
- (void)layoutSubtreeIfNeeded;
- (BOOL)needsLayout;
- (void)setNeedsLayout:(BOOL)b;
- (NSSize)intrinsicContentSize;
- (NSSize)fittingSize;
- (void)sizeToFit;
- (void)setTranslatesAutoresizingMaskIntoConstraints:(BOOL)b;
- (BOOL)translatesAutoresizingMaskIntoConstraints;
- (void)addConstraint:(id)c;
- (void)addConstraints:(id)c;
- (void)removeConstraint:(id)c;
- (void)removeConstraints:(id)c;
- (id)constraints;
- (void)setContentHuggingPriority:(float)p forOrientation:(NSInteger)o;
- (void)setContentCompressionResistancePriority:(float)p forOrientation:(NSInteger)o;
- (BOOL)acceptsFirstResponder;
- (BOOL)becomeFirstResponder;
- (BOOL)resignFirstResponder;
- (void)scrollWheel:(id)e;
@end

@implementation NSView
- (id)initWithFrame:(NSRect)r {
    _frame = r;
    _flipped = YES;
    _translates = YES;
    return self;
}
- (NSRect)frame { return _frame; }
- (void)setFrame:(NSRect)r { _frame = r; [self setNeedsLayout:YES]; }
- (void)setFrameSize:(NSSize)s { _frame.size = s; [self setNeedsLayout:YES]; }
- (void)setFrameOrigin:(NSPoint)p { _frame.origin = p; }
- (NSPoint)frameOrigin { return _frame.origin; }
- (NSRect)bounds { return NSMakeRect(0, 0, _frame.size.width, _frame.size.height); }
- (void)addSubview:(id)v {
    if (!v) return;
    ((NSView *)v)->_superview = self;
    ((NSView *)v)->_window = _window;
    if (!_subviews) _subviews = [[NSMutableArray alloc] init];
    [_subviews addObject:v];
    [v viewDidMoveToWindow];
    [v setNeedsLayout:YES];
    [self setNeedsDisplay:YES];
}
- (void)removeFromSuperview {
    if (_superview) {
        [((NSView *)_superview)->_subviews removeObject:self];
        _superview = nil;
    }
}
- (void)replaceSubview:(id)old with:(id)new {
    if (!_subviews || !new) return;
    NSUInteger n = [_subviews count];
    for (NSUInteger i = 0; i < n; i++) {
        if ([_subviews objectAtIndex:i] == old) {
            [_subviews removeObjectAtIndex:i];
            [self addSubview:new];
            return;
        }
    }
}
- (id)subviews { return _subviews ? _subviews : [NSArray array]; }
- (id)window { return _window; }
- (id)superview { return _superview; }
- (void)setNeedsDisplay:(BOOL)b {
    _needs = b;
    if (b && _window) __prism_win_invalidate(prism_window_hwnd(_window));
}
- (void)setNeedsDisplayInRect:(NSRect)r { (void)r; [self setNeedsDisplay:YES]; }
- (void)display { if (_window) { g_paint_hwnd = prism_window_hwnd(_window); [self drawRect:[self bounds]]; g_paint_hwnd = 0; } }
- (void)displayIfNeeded { if (_needs) [self display]; }
- (void)drawRect:(NSRect)r { (void)r; }
- (BOOL)isFlipped { return _flipped; }
- (void)setWantsLayer:(BOOL)b { (void)b; }
- (id)layer { return nil; }
- (void)setAutoresizingMask:(NSUInteger)m { _autoresize = m; }
- (NSUInteger)autoresizingMask { return _autoresize; }
- (BOOL)isHidden { return _hidden; }
- (void)setHidden:(BOOL)h { _hidden = h; [self setNeedsDisplay:YES]; }
- (id)hitTest:(NSPoint)p {
    if (_hidden) return nil;
    if (p.x < 0 || p.y < 0 || p.x >= _frame.size.width || p.y >= _frame.size.height) return nil;
    NSUInteger n = _subviews ? [_subviews count] : 0;
    for (NSUInteger i = n; i > 0; i--) {
        NSView *c = [_subviews objectAtIndex:i - 1];
        NSPoint q = NSMakePoint(p.x - c->_frame.origin.x, p.y - c->_frame.origin.y);
        id hit = [c hitTest:q];
        if (hit) return hit;
    }
    return self;
}
- (NSPoint)convertPoint:(NSPoint)p fromView:(id)v {
    if (!v || v == self) return p;
    NSPoint q = p;
    for (NSView *k = self; k && k != v; k = (NSView *)k->_superview) {
        q.x -= k->_frame.origin.x;
        q.y -= k->_frame.origin.y;
    }
    return q;
}
- (NSPoint)convertPoint:(NSPoint)p toView:(id)v {
    if (!v || v == self) return p;
    NSPoint q = p;
    for (NSView *k = self; k && k != v; k = (NSView *)k->_superview) {
        q.x += k->_frame.origin.x;
        q.y += k->_frame.origin.y;
    }
    return q;
}
- (void)viewDidMoveToWindow { }
- (void)layout {
    NSUInteger n = _constraints ? [_constraints count] : 0;
    for (NSUInteger i = 0; i < n; i++) [[_constraints objectAtIndex:i] apply];
}
- (void)layoutSubtreeIfNeeded {
    [self layout];
    NSUInteger n = _subviews ? [_subviews count] : 0;
    for (NSUInteger i = 0; i < n; i++) [[_subviews objectAtIndex:i] layoutSubtreeIfNeeded];
}
- (BOOL)needsLayout { return _needs; }
- (void)setNeedsLayout:(BOOL)b { _needs = b; }
- (NSSize)intrinsicContentSize { return _frame.size; }
- (NSSize)fittingSize {
    NSSize s = _frame.size;
    if (s.width > 0 && s.height > 0) return s;
    double w = 0, h = 0;
    NSUInteger n = _subviews ? [_subviews count] : 0;
    for (NSUInteger i = 0; i < n; i++) {
        NSView *c = [_subviews objectAtIndex:i];
        NSRect r = c->_frame;
        if (r.origin.x + r.size.width > w) w = r.origin.x + r.size.width;
        if (r.origin.y + r.size.height > h) h = r.origin.y + r.size.height;
    }
    return (w > 0 || h > 0) ? NSMakeSize(w + 8, h + 8) : NSMakeSize(100, 24);
}
- (void)sizeToFit { _frame.size = [self fittingSize]; }
- (void)setTranslatesAutoresizingMaskIntoConstraints:(BOOL)b { _translates = b; }
- (BOOL)translatesAutoresizingMaskIntoConstraints { return _translates; }
- (void)addConstraint:(id)c { if (!_constraints) _constraints = [[NSMutableArray alloc] init]; [_constraints addObject:c]; }
- (void)addConstraints:(id)c {
    NSUInteger n = [c count];
    for (NSUInteger i = 0; i < n; i++) [self addConstraint:[c objectAtIndex:i]];
}
- (void)removeConstraint:(id)c { [_constraints removeObject:c]; }
- (void)removeConstraints:(id)c { NSUInteger n = [c count]; for (NSUInteger i = 0; i < n; i++) [self removeConstraint:[c objectAtIndex:i]]; }
- (id)constraints { return _constraints ? _constraints : [NSArray array]; }
- (void)setContentHuggingPriority:(float)p forOrientation:(NSInteger)o { (void)p; (void)o; }
- (void)setContentCompressionResistancePriority:(float)p forOrientation:(NSInteger)o { (void)p; (void)o; }
- (BOOL)acceptsFirstResponder { return NO; }
- (BOOL)becomeFirstResponder { return YES; }
- (BOOL)resignFirstResponder { return YES; }
- (void)scrollWheel:(id)e { (void)e; }
@end

/* ---------------------------------------------------------------- NSBezierPath */

@interface NSBezierPath : NSObject { @public int _n; double _pts[512][2]; double _lw; }
+ (id)bezierPath;
+ (id)bezierPathWithRect:(NSRect)r;
+ (id)bezierPathWithRoundedRect:(NSRect)r xRadius:(CGFloat)xr yRadius:(CGFloat)yr;
- (void)moveToPoint:(NSPoint)p;
- (void)lineToPoint:(NSPoint)p;
- (void)closePath;
- (void)stroke;
- (void)fill;
- (void)setLineWidth:(CGFloat)w;
- (CGFloat)lineWidth;
- (void)setLineCapStyle:(NSUInteger)s;
- (void)setLineJoinStyle:(NSUInteger)s;
@end

@implementation NSBezierPath
+ (id)bezierPath { return [[[self alloc] init] autorelease]; }
+ (id)bezierPathWithRect:(NSRect)r {
    NSBezierPath *p = [self bezierPath];
    [p moveToPoint:r.origin];
    [p lineToPoint:NSMakePoint(NSMaxX(r), NSMinY(r))];
    [p lineToPoint:NSMakePoint(NSMaxX(r), NSMaxY(r))];
    [p lineToPoint:NSMakePoint(NSMinX(r), NSMaxY(r))];
    [p closePath];
    return p;
}
+ (id)bezierPathWithRoundedRect:(NSRect)r xRadius:(CGFloat)xr yRadius:(CGFloat)yr { (void)xr; (void)yr; return [self bezierPathWithRect:r]; }
- (void)moveToPoint:(NSPoint)p { _n = 0; [self lineToPoint:p]; }
- (void)lineToPoint:(NSPoint)p { if (_n < 512) { _pts[_n][0] = p.x; _pts[_n][1] = p.y; _n++; } }
- (void)closePath { }
- (void)stroke {
    if (!g_paint_hwnd) return;
    for (int i = 1; i < _n; i++)
        __prism_win_line(g_paint_hwnd, (int)(g_base_x + _pts[i - 1][0]), (int)(g_base_y + _pts[i - 1][1]),
                         (int)(g_base_x + _pts[i][0]), (int)(g_base_y + _pts[i][1]), g_stroke_color);
}
- (void)fill {
    if (!g_paint_hwnd || _n == 0) return;
    double x0 = _pts[0][0], y0 = _pts[0][1], x1 = x0, y1 = y0;
    for (int i = 1; i < _n; i++) {
        if (_pts[i][0] < x0) x0 = _pts[i][0];
        if (_pts[i][1] < y0) y0 = _pts[i][1];
        if (_pts[i][0] > x1) x1 = _pts[i][0];
        if (_pts[i][1] > y1) y1 = _pts[i][1];
    }
    __prism_win_fill(g_paint_hwnd, (int)(g_base_x + x0), (int)(g_base_y + y0), (int)(g_base_x + x1), (int)(g_base_y + y1), g_fill_color);
}
- (void)setLineWidth:(CGFloat)w { _lw = w; }
- (CGFloat)lineWidth { return _lw; }
- (void)setLineCapStyle:(NSUInteger)s { (void)s; }
- (void)setLineJoinStyle:(NSUInteger)s { (void)s; }
@end

void NSRectFill(NSRect r) {
    if (!g_paint_hwnd) return;
    __prism_win_fill(g_paint_hwnd, (int)(g_base_x + NSMinX(r)), (int)(g_base_y + NSMinY(r)),
                     (int)(g_base_x + NSMaxX(r)), (int)(g_base_y + NSMaxY(r)), g_fill_color);
}
void NSFrameRect(NSRect r) {
    if (!g_paint_hwnd) return;
    NSRectFill(NSMakeRect(NSMinX(r), NSMinY(r), NSWidth(r), 1));
    NSRectFill(NSMakeRect(NSMinX(r), NSMaxY(r) - 1, NSWidth(r), 1));
    NSRectFill(NSMakeRect(NSMinX(r), NSMinY(r), 1, NSHeight(r)));
    NSRectFill(NSMakeRect(NSMaxX(r) - 1, NSMinY(r), 1, NSHeight(r)));
}
void NSRectClip(NSRect r) { (void)r; }
NSRect NSInsetRect(NSRect r, CGFloat dx, CGFloat dy) { return NSMakeRect(NSMinX(r) + dx, NSMinY(r) + dy, NSWidth(r) - 2 * dx, NSHeight(r) - 2 * dy); }

/* ---------------------------------------------------------------- NSGraphicsContext */

@interface NSGraphicsContext : NSObject
+ (id)currentContext;
+ (void)saveGraphicsState;
+ (void)restoreGraphicsState;
+ (void)setCurrentContext:(id)c;
@end
@implementation NSGraphicsContext
+ (id)currentContext { return nil; }
+ (void)saveGraphicsState {}
+ (void)restoreGraphicsState {}
+ (void)setCurrentContext:(id)c { (void)c; }
@end

/* ---------------------------------------------------------------- NSEvent */

#define NSEventTypeLeftMouseDown 1
#define NSEventTypeLeftMouseUp 2
#define NSEventTypeMouseMoved 5
#define NSEventTypeKeyDown 10
#define NSEventTypeKeyUp 11
#define NSEventTypeFlagsChanged 12

@interface NSEvent : NSObject { @public int _type; NSPoint _loc; unsigned _flags; unsigned short _key; id _chars; id _window; }
+ (NSPoint)mouseLocation;
- (int)type;
- (NSPoint)locationInWindow;
- (unsigned)modifierFlags;
- (unsigned short)keyCode;
- (id)characters;
- (id)charactersIgnoringModifiers;
- (id)window;
- (double)timestamp;
- (BOOL)isARepeat;
@end

@implementation NSEvent
+ (NSPoint)mouseLocation { return NSMakePoint(0, 0); }
- (int)type { return _type; }
- (NSPoint)locationInWindow { return _loc; }
- (unsigned)modifierFlags { return _flags; }
- (unsigned short)keyCode { return _key; }
- (id)characters { return _chars ? _chars : @""; }
- (id)charactersIgnoringModifiers { return [self characters]; }
- (id)window { return _window; }
- (double)timestamp { return 0.0; }
- (BOOL)isARepeat { return NO; }
@end

/* ---------------------------------------------------------------- NSWindow */

@interface NSWindow : NSResponder {
  @public
    NSRect _frame;
    NSUInteger _style;
    id _content;
    id _delegate;
    id _title;
    id _background;
    BOOL _visible;
    unsigned _hwnd;
    id _first;
}
- (id)initWithContentRect:(NSRect)r styleMask:(NSUInteger)style backing:(NSUInteger)backing defer:(BOOL)defer;
- (id)contentView;
- (void)setContentView:(id)v;
- (void)makeKeyAndOrderFront:(id)sender;
- (void)orderFront:(id)sender;
- (void)orderFrontRegardless;
- (void)orderOut:(id)sender;
- (void)close;
- (void)center;
- (id)title;
- (void)setTitle:(id)t;
- (NSUInteger)styleMask;
- (NSRect)frame;
- (void)setFrame:(NSRect)r display:(BOOL)display;
- (void)setContentSize:(NSSize)s;
- (void)setBackgroundColor:(id)c;
- (id)backgroundColor;
- (BOOL)isVisible;
- (void)setReleasedWhenClosed:(BOOL)b;
- (id)delegate;
- (void)setDelegate:(id)d;
- (void)makeFirstResponder:(id)r;
- (id)firstResponder;
- (CGFloat)backingScaleFactor;
- (id)screen;
- (void)setMinSize:(NSSize)s;
- (void)setNeedsDisplay:(BOOL)b;
- (void)paint;
- (void)drawView:(id)v atX:(double)x atY:(double)y;
- (void)sendEvent:(id)e;
@end

unsigned prism_window_hwnd(id w) { return w ? ((NSWindow *)w)->_hwnd : 0; }

@implementation NSWindow
- (id)initWithContentRect:(NSRect)r styleMask:(NSUInteger)style backing:(NSUInteger)backing defer:(BOOL)defer {
    (void)backing; (void)defer;
    _frame = r;
    _style = style;
    _background = [[NSColor whiteColor] retain];
    _content = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, r.size.width, r.size.height)];
    ((NSView *)_content)->_window = self;
    return self;
}
- (id)contentView { return _content; }
- (void)setContentView:(id)v { _content = v; ((NSView *)v)->_window = self; if (!_first) _first = v; }
- (void)makeKeyAndOrderFront:(id)sender {
    (void)sender;
    if (!_hwnd) {
        const char *t = _title ? [_title UTF8String] : "LoOS App";
        long h = __prism_win_create(t, (int)_frame.origin.x, (int)_frame.origin.y, (int)_frame.size.width, (int)_frame.size.height, (unsigned)_style);
        if (h <= 0) return;
        _hwnd = (unsigned)h;
        extern void prism_app_add_window(NSWindow *);
        prism_app_add_window(self);
    }
    __prism_win_show(_hwnd, 5);
    __prism_win_invalidate(_hwnd);
    _visible = YES;
}
- (void)orderFront:(id)sender { [self makeKeyAndOrderFront:sender]; }
- (void)orderFrontRegardless { [self makeKeyAndOrderFront:nil]; }
- (void)orderOut:(id)sender { (void)sender; if (_hwnd) __prism_win_show(_hwnd, 0); _visible = NO; }
- (void)close {
    if (_hwnd) { __prism_win_destroy(_hwnd); _hwnd = 0; }
    _visible = NO;
    extern void prism_app_window_closed(NSWindow *);
    prism_app_window_closed(self);
}
- (void)center { }
- (id)title { return _title; }
- (void)setTitle:(id)t { _title = [t copy]; if (_hwnd) __prism_win_set_title(_hwnd, [_title UTF8String]); }
- (NSUInteger)styleMask { return _style; }
- (NSRect)frame { return _frame; }
- (void)setFrame:(NSRect)r display:(BOOL)display { (void)display; _frame = r; if (_content) ((NSView *)_content)->_frame.size = r.size; }
- (void)setContentSize:(NSSize)s { _frame.size = s; if (_content) ((NSView *)_content)->_frame.size = s; }
- (void)setBackgroundColor:(id)c { _background = [c retain]; }
- (id)backgroundColor { return _background; }
- (BOOL)isVisible { return _visible; }
- (void)setReleasedWhenClosed:(BOOL)b { (void)b; }
- (id)delegate { return _delegate; }
- (void)setDelegate:(id)d { _delegate = d; }
- (void)makeFirstResponder:(id)r { _first = r; }
- (id)firstResponder { return _first ? _first : _content; }
- (CGFloat)backingScaleFactor { return 1.0; }
- (id)screen { return nil; }
- (void)setMinSize:(NSSize)s { (void)s; }
- (void)setNeedsDisplay:(BOOL)b { if (b && _hwnd) __prism_win_invalidate(_hwnd); }
- (void)paint {
    if (!_content) return;
    ((NSView *)_content)->_frame.size = _frame.size;
    [_content layoutSubtreeIfNeeded];
    g_fill_color = colorref(_background);
    NSRectFill(NSMakeRect(0, 0, _frame.size.width, _frame.size.height));
    [self drawView:_content atX:0 atY:0];
    if (g_modal_alert) prism_alert_draw(self);
}
- (void)sendEvent:(id)eid {
    NSEvent *e = (NSEvent *)eid;
    if (e->_type == NSEventTypeKeyDown || e->_type == NSEventTypeKeyUp || e->_type == NSEventTypeFlagsChanged) {
        id t = [self firstResponder];
        if (e->_type == NSEventTypeKeyDown && [t respondsToSelector:@selector(keyDown:)]) [t keyDown:e];
        else if (e->_type == NSEventTypeKeyUp && [t respondsToSelector:@selector(keyUp:)]) [t keyUp:e];
        return;
    }
    NSPoint p = e->_loc;
    id hit = _content ? [_content hitTest:p] : nil;
    if (!hit) hit = _content;
    if (hit && [hit acceptsFirstResponder]) [self makeFirstResponder:hit];
    if (hit) e->_loc = [hit convertPoint:p fromView:_content];
    if (e->_type == NSEventTypeLeftMouseDown && [hit respondsToSelector:@selector(mouseDown:)]) [hit mouseDown:e];
    else if (e->_type == NSEventTypeLeftMouseUp && [hit respondsToSelector:@selector(mouseUp:)]) [hit mouseUp:e];
    else if (e->_type == NSEventTypeMouseMoved && [hit respondsToSelector:@selector(mouseMoved:)]) [hit mouseMoved:e];
}
- (void)drawView:(id)v atX:(double)x atY:(double)y {
    if (!v) return;
    double save_x = g_base_x, save_y = g_base_y;
    g_base_x = x;
    g_base_y = y;
    NSRect b = ((NSView *)v)->_frame;
    g_base_x = x + b.origin.x;
    g_base_y = y + b.origin.y;
    [v drawRect:[v bounds]];
    id subs = [v subviews];
    NSUInteger n = [subs count];
    for (NSUInteger i = 0; i < n; i++) {
        NSView *c = [subs objectAtIndex:i];
        if (c->_hidden) continue;
        [self drawView:c atX:g_base_x atY:g_base_y];
    }
    g_base_x = save_x;
    g_base_y = save_y;
}
- (void)dealloc { [_title release]; [_background release]; [super dealloc]; }
@end

/* ---------------------------------------------------------------- controls */

typedef struct { double top, left, bottom, right; } NSEdgeInsets;
static NSEdgeInsets NSEdgeInsetsMake(double t, double l, double b, double r) { NSEdgeInsets e = {t, l, b, r}; return e; }

@interface NSControl : NSView {
  @public
    id _target;
    SEL _action;
    BOOL _enabled;
    long _tag;
}
- (id)initWithFrame:(NSRect)r;
- (id)target;
- (void)setTarget:(id)t;
- (SEL)action;
- (void)setAction:(SEL)a;
- (BOOL)isEnabled;
- (void)setEnabled:(BOOL)b;
- (long)tag;
- (void)setTag:(long)t;
- (id)stringValue;
- (void)setStringValue:(id)s;
- (int)intValue;
- (void)setIntValue:(int)v;
- (double)doubleValue;
- (void)setDoubleValue:(double)v;
- (BOOL)sendAction:(SEL)a to:(id)t;
- (void)sendAction;
- (void)takeStringValueFrom:(id)s;
- (void)takeIntValueFrom:(id)s;
- (void)takeDoubleValueFrom:(id)s;
- (BOOL)isContinuous;
- (void)setContinuous:(BOOL)b;
@end

@implementation NSControl
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _enabled = YES; return self; }
- (id)target { return _target ? _target : self; }
- (void)setTarget:(id)t { _target = t; }
- (SEL)action { return _action; }
- (void)setAction:(SEL)a { _action = a; }
- (BOOL)isEnabled { return _enabled; }
- (void)setEnabled:(BOOL)b { _enabled = b; [self setNeedsDisplay:YES]; }
- (long)tag { return _tag; }
- (void)setTag:(long)t { _tag = t; }
- (id)stringValue { return @""; }
- (void)setStringValue:(id)s { (void)s; }
- (int)intValue { return 0; }
- (void)setIntValue:(int)v { (void)v; }
- (double)doubleValue { return 0; }
- (void)setDoubleValue:(double)v { (void)v; }
- (BOOL)sendAction:(SEL)a to:(id)t {
    if (!a || !t) return NO;
    extern id objc_msgSend(id, SEL, ...);
    ((void (*)(id, SEL, id))objc_msgSend)(t, a, self);
    return YES;
}
- (void)sendAction { [self sendAction:[self action] to:[self target]]; }
- (void)takeStringValueFrom:(id)s { [self setStringValue:[s stringValue]]; }
- (void)takeIntValueFrom:(id)s { [self setIntValue:[s intValue]]; }
- (void)takeDoubleValueFrom:(id)s { [self setDoubleValue:[s doubleValue]]; }
- (BOOL)isContinuous { return NO; }
- (void)setContinuous:(BOOL)b { (void)b; }
@end

/* ---------------------------------------------------------------- NSButton */

#define NSMomentaryLightButton 0
#define NSMomentaryPushInButton 1
#define NSPushOnPushOffButton 2
#define NSToggleButton 3
#define NSSwitchButton 4
#define NSRadioButton 5

@interface NSButton : NSControl {
  @public
    id _title;
    id _alternateTitle;
    NSInteger _buttonType;
    NSInteger _bezelStyle;
    NSInteger _state;
    BOOL _bordered;
    BOOL _transparent;
    id _keyEquivalent;
    id _image;
    BOOL _pressed;
    NSInteger _controlSize;
    id _contentTint;
}
+ (id)buttonWithTitle:(id)title target:(id)t action:(SEL)a;
+ (id)checkboxWithTitle:(id)title target:(id)t action:(SEL)a;
+ (id)radioButtonWithTitle:(id)title target:(id)t action:(SEL)a;
- (id)title;
- (void)setTitle:(id)t;
- (id)alternateTitle;
- (void)setAlternateTitle:(id)t;
- (void)setButtonType:(NSInteger)t;
- (NSInteger)buttonType;
- (void)setBezelStyle:(NSInteger)s;
- (NSInteger)bezelStyle;
- (NSInteger)state;
- (void)setState:(NSInteger)s;
- (BOOL)isBordered;
- (void)setBordered:(BOOL)b;
- (BOOL)isTransparent;
- (void)setTransparent:(BOOL)b;
- (void)setKeyEquivalent:(id)k;
- (id)keyEquivalent;
- (void)setImage:(id)i;
- (id)image;
- (void)setControlSize:(NSInteger)s;
- (NSInteger)controlSize;
- (void)setContentTintColor:(id)c;
- (id)contentTintColor;
- (void)performClick:(id)sender;
- (void)highlight:(BOOL)b;
@end

@implementation NSButton
+ (id)buttonWithTitle:(id)title target:(id)t action:(SEL)a {
    NSButton *b = [[self alloc] initWithFrame:NSMakeRect(0, 0, 100, 26)];
    [b setTitle:title]; [b setTarget:t]; [b setAction:a]; [b sizeToFit];
    return [b autorelease];
}
+ (id)checkboxWithTitle:(id)title target:(id)t action:(SEL)a {
    NSButton *b = [self buttonWithTitle:title target:t action:a];
    b->_buttonType = NSSwitchButton;
    [b sizeToFit];
    return b;
}
+ (id)radioButtonWithTitle:(id)title target:(id)t action:(SEL)a {
    NSButton *b = [self buttonWithTitle:title target:t action:a];
    b->_buttonType = NSRadioButton;
    [b sizeToFit];
    return b;
}
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _bordered = YES; return self; }
- (id)title { return _title ? _title : @""; }
- (void)setTitle:(id)t { _title = [t copy]; [self setNeedsDisplay:YES]; }
- (id)alternateTitle { return _alternateTitle; }
- (void)setAlternateTitle:(id)t { _alternateTitle = [t copy]; }
- (void)setButtonType:(NSInteger)t { _buttonType = t; [self setNeedsDisplay:YES]; }
- (NSInteger)buttonType { return _buttonType; }
- (void)setBezelStyle:(NSInteger)s { _bezelStyle = s; }
- (NSInteger)bezelStyle { return _bezelStyle; }
- (NSInteger)state { return _state; }
- (void)setState:(NSInteger)s { _state = s ? 1 : 0; [self setNeedsDisplay:YES]; }
- (BOOL)isBordered { return _bordered; }
- (void)setBordered:(BOOL)b { _bordered = b; [self setNeedsDisplay:YES]; }
- (BOOL)isTransparent { return _transparent; }
- (void)setTransparent:(BOOL)b { _transparent = b; [self setNeedsDisplay:YES]; }
- (void)setKeyEquivalent:(id)k { _keyEquivalent = [k copy]; }
- (id)keyEquivalent { return _keyEquivalent ? _keyEquivalent : @""; }
- (void)setImage:(id)i { _image = i; [self setNeedsDisplay:YES]; }
- (id)image { return _image; }
- (void)setControlSize:(NSInteger)s { _controlSize = s; }
- (NSInteger)controlSize { return _controlSize; }
- (void)setContentTintColor:(id)c { _contentTint = c; }
- (id)contentTintColor { return _contentTint; }
- (void)highlight:(BOOL)b { _pressed = b; [self setNeedsDisplay:YES]; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    id title = _state && _alternateTitle ? _alternateTitle : [self title];
    const char *t = [title UTF8String];
    BOOL box = _buttonType == NSSwitchButton || _buttonType == NSRadioButton;
    if (box) {
        double s = 14, y = (b.size.height - s) / 2;
        NSRect boxr = NSMakeRect(1, y, s, s);
        if (_buttonType == NSRadioButton) {
            fill_rect_c(C_FIELD, boxr.origin.x, boxr.origin.y, s, s);
            NSFrameRect(boxr);
            if (_state) fill_rect_c(C_ACCENT, boxr.origin.x + 4, boxr.origin.y + 4, s - 8, s - 8);
        } else {
            fill_rect_c(C_FIELD, boxr.origin.x, boxr.origin.y, s, s);
            NSFrameRect(boxr);
            if (_state) {
                g_stroke_color = C_ACCENT;
                __prism_win_line(g_paint_hwnd, (int)(g_base_x + 3), (int)(g_base_y + y + 7),
                                 (int)(g_base_x + 6), (int)(g_base_y + y + 10), C_ACCENT);
                __prism_win_line(g_paint_hwnd, (int)(g_base_x + 6), (int)(g_base_y + y + 10),
                                 (int)(g_base_x + 12), (int)(g_base_y + y + 3), C_ACCENT);
            }
        }
        text_in(t, NSMakeRect(20, 0, b.size.width - 20, b.size.height), 0, _enabled ? C_TEXT : C_DIM, UI_FONT);
        return;
    }
    unsigned fill = _pressed ? rgb(0.82, 0.82, 0.82) : (_state && _buttonType != NSMomentaryLightButton ? C_ACCENT : rgb(0.94, 0.94, 0.94));
    if (!_transparent) {
        fill_rect_c(fill, 0.5, 0.5, b.size.width - 1, b.size.height - 1);
        if (_bordered) {
            g_stroke_color = C_BORDER;
            NSFrameRect(NSMakeRect(0.5, 0.5, b.size.width - 1, b.size.height - 1));
        }
    }
    unsigned tc = (_state && _buttonType != NSMomentaryLightButton) ? C_WHITE : (_enabled ? C_TEXT : C_DIM);
    text_in(t, b, 1, tc, UI_FONT);
}
- (void)mouseDown:(id)e {
    (void)e;
    if (!_enabled) return;
    if (_buttonType == NSSwitchButton || _buttonType == NSRadioButton) {
        if (_buttonType == NSRadioButton) {
            NSArray *sibs = [(NSView *)_superview subviews];
            NSUInteger n = [sibs count];
            for (NSUInteger i = 0; i < n; i++) {
                id v = [sibs objectAtIndex:i];
                if (v != self && [v isKindOfClass:objc_getClass("NSButton")] && ((NSButton *)v)->_buttonType == NSRadioButton)
                    [v setState:0];
            }
        }
        [self setState:!_state];
        [self sendAction];
        return;
    }
    _pressed = YES;
    [self setNeedsDisplay:YES];
    [self sendAction];
    _pressed = NO;
    [self setNeedsDisplay:YES];
}
- (void)performClick:(id)sender {
    (void)sender;
    if (_buttonType == NSSwitchButton || _buttonType == NSRadioButton) [self setState:!_state];
    [self sendAction];
}
- (NSSize)fittingSize {
    double w = text_w([[self title] UTF8String], (int)UI_FONT) + ((_buttonType == NSSwitchButton || _buttonType == NSRadioButton) ? 26 : 20);
    return NSMakeSize(w < 40 ? 40 : w, 26);
}
@end

/* ---------------------------------------------------------------- NSTextField */

@interface NSTextField : NSControl {
  @public
    char _text[512];
    char _placeholder[256];
    BOOL _editable;
    BOOL _selectable;
    BOOL _bezeled;
    BOOL _drawsBackground;
    id _textColor;
    id _font;
    NSInteger _alignment;
    id _delegate;
    BOOL _secure;
    BOOL _focus;
}
+ (id)labelWithString:(id)s;
+ (id)textFieldWithString:(id)s;
+ (id)wrappingLabelWithString:(id)s;
- (id)stringValue;
- (void)setStringValue:(id)s;
- (id)placeholderString;
- (void)setPlaceholderString:(id)s;
- (BOOL)isEditable;
- (void)setEditable:(BOOL)b;
- (BOOL)isSelectable;
- (void)setSelectable:(BOOL)b;
- (BOOL)isBezeled;
- (void)setBezeled:(BOOL)b;
- (BOOL)drawsBackground;
- (void)setDrawsBackground:(BOOL)b;
- (id)textColor;
- (void)setTextColor:(id)c;
- (id)font;
- (void)setFont:(id)f;
- (NSInteger)alignment;
- (void)setAlignment:(NSInteger)a;
- (id)delegate;
- (void)setDelegate:(id)d;
- (void)selectAll:(id)sender;
- (void)insertText:(id)s;
- (void)deleteBackward:(id)s;
- (void)insertNewline:(id)s;
- (void)abortEditing;
@end

@implementation NSTextField
+ (id)labelWithString:(id)s { NSTextField *f = [[self alloc] initWithFrame:NSMakeRect(0, 0, 100, 20)]; [f setStringValue:s]; [f setEditable:NO]; [f setBezeled:NO]; [f setDrawsBackground:NO]; return [f autorelease]; }
+ (id)textFieldWithString:(id)s { NSTextField *f = [[self alloc] initWithFrame:NSMakeRect(0, 0, 180, 26)]; [f setStringValue:s]; [f setEditable:YES]; [f setSelectable:YES]; [f setBezeled:YES]; [f setDrawsBackground:YES]; return [f autorelease]; }
+ (id)wrappingLabelWithString:(id)s { return [self labelWithString:s]; }
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _editable = NO; _selectable = YES; _drawsBackground = NO; _alignment = 0; return self; }
- (id)stringValue { return [NSString stringWithUTF8String:_text]; }
- (void)setStringValue:(id)s {
    const char *u = [s UTF8String];
    if (!u) u = "";
    size_t n = strlen(u);
    if (n > sizeof _text - 1) n = sizeof _text - 1;
    memcpy(_text, u, n); _text[n] = 0;
    [self setNeedsDisplay:YES];
}
- (id)placeholderString { return _placeholder[0] ? [NSString stringWithUTF8String:_placeholder] : @""; }
- (void)setPlaceholderString:(id)s {
    const char *u = [s UTF8String]; if (!u) u = "";
    size_t n = strlen(u); if (n > sizeof _placeholder - 1) n = sizeof _placeholder - 1;
    memcpy(_placeholder, u, n); _placeholder[n] = 0;
    [self setNeedsDisplay:YES];
}
- (BOOL)isEditable { return _editable; }
- (void)setEditable:(BOOL)b { _editable = b; }
- (BOOL)isSelectable { return _selectable; }
- (void)setSelectable:(BOOL)b { _selectable = b; }
- (BOOL)isBezeled { return _bezeled; }
- (void)setBezeled:(BOOL)b { _bezeled = b; [self setNeedsDisplay:YES]; }
- (BOOL)drawsBackground { return _drawsBackground; }
- (void)setDrawsBackground:(BOOL)b { _drawsBackground = b; [self setNeedsDisplay:YES]; }
- (id)textColor { return _textColor; }
- (void)setTextColor:(id)c { _textColor = c; [self setNeedsDisplay:YES]; }
- (id)font { return _font; }
- (void)setFont:(id)f { _font = f; [self setNeedsDisplay:YES]; }
- (NSInteger)alignment { return _alignment; }
- (void)setAlignment:(NSInteger)a { _alignment = a; [self setNeedsDisplay:YES]; }
- (id)delegate { return _delegate; }
- (void)setDelegate:(id)d { _delegate = d; }
- (void)selectAll:(id)sender { (void)sender; }
- (void)abortEditing { }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    if (_bezeled || _drawsBackground) {
        fill_rect_c(C_FIELD, 0.5, 0.5, b.size.width - 1, b.size.height - 1);
        if (_bezeled) { g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(0.5, 0.5, b.size.width - 1, b.size.height - 1)); }
    }
    const char *t = _text;
    if (!t[0] && !_editable && _placeholder[0]) t = _placeholder;
    unsigned color = _textColor ? colorref(_textColor) : (t == _placeholder ? C_DIM : C_TEXT);
    if (_secure && t[0]) {
        char stars[512];
        size_t n = strlen(t); if (n > 255) n = 255;
        for (size_t i = 0; i < n; i++) stars[i] = '*';
        stars[n] = 0;
        t = stars;
    }
    text_in(t, NSMakeRect(4, 0, b.size.width - 8, b.size.height), (int)_alignment, color, UI_FONT);
}
- (BOOL)acceptsFirstResponder { return _editable || _selectable; }
- (BOOL)becomeFirstResponder { _focus = YES; [self setNeedsDisplay:YES]; return YES; }
- (BOOL)resignFirstResponder { _focus = NO; [self setNeedsDisplay:YES]; return YES; }
- (void)mouseDown:(id)e { (void)e; [[self window] makeFirstResponder:self]; }
- (void)keyDown:(id)e {
    unsigned short key = [e keyCode];
    id chars = [e characters];
    const char *u = [chars UTF8String];
    if (key == 51 || key == 117) { [self deleteBackward:nil]; return; }
    if (key == 36 || key == 76) { [self insertNewline:nil]; return; }
    if (key == 48) { return; }
    if (key == 53) { [[self window] makeFirstResponder:nil]; return; }
    if (u && u[0]) [self insertText:[NSString stringWithUTF8String:u]];
}
- (void)insertText:(id)s {
    if (!_editable) return;
    const char *u = [s UTF8String]; if (!u) return;
    size_t n = strlen(_text);
    size_t add = strlen(u);
    if (n + add > sizeof _text - 1) add = sizeof _text - 1 - n;
    memcpy(_text + n, u, add); _text[n + add] = 0;
    [self setNeedsDisplay:YES];
}
- (void)deleteBackward:(id)s {
    (void)s;
    if (!_editable) return;
    size_t n = strlen(_text);
    if (n) _text[n - 1] = 0;
    [self setNeedsDisplay:YES];
}
- (void)insertNewline:(id)s {
    (void)s;
    if (_delegate && [_delegate respondsToSelector:@selector(controlTextDidEndEditing:)]) [_delegate controlTextDidEndEditing:nil];
    [self sendAction];
}
@end

@interface NSSecureTextField : NSTextField @end
@implementation NSSecureTextField
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _secure = YES; return self; }
@end

/* ---------------------------------------------------------------- NSSlider */

@interface NSSlider : NSControl {
  @public
    double _min, _max, _value;
    BOOL _vertical;
    NSInteger _ticks;
    BOOL _tickOnly;
    NSInteger _sliderType;
    double _knob;
}
+ (id)sliderWithValue:(double)v minValue:(double)lo maxValue:(double)hi target:(id)t action:(SEL)a;
- (double)doubleValue;
- (void)setDoubleValue:(double)v;
- (double)minValue;
- (void)setMinValue:(double)v;
- (double)maxValue;
- (void)setMaxValue:(double)v;
- (BOOL)isVertical;
- (void)setVertical:(BOOL)b;
- (void)setNumberOfTickMarks:(NSInteger)n;
- (NSInteger)numberOfTickMarks;
- (void)setAllowsTickMarkValuesOnly:(BOOL)b;
- (BOOL)allowsTickMarkValuesOnly;
- (void)setSliderType:(NSInteger)t;
- (NSInteger)sliderType;
- (void)setKnobThickness:(double)t;
- (double)knobThickness;
@end

@implementation NSSlider
+ (id)sliderWithValue:(double)v minValue:(double)lo maxValue:(double)hi target:(id)t action:(SEL)a {
    NSSlider *s = [[self alloc] initWithFrame:NSMakeRect(0, 0, 180, 24)];
    s->_min = lo; s->_max = hi; s->_value = v; s->_knob = 12;
    [s setTarget:t]; [s setAction:a];
    return [s autorelease];
}
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _min = 0; _max = 1; _value = 0; _knob = 12; return self; }
- (double)doubleValue { return _value; }
- (void)setDoubleValue:(double)v { if (v < _min) v = _min; if (v > _max) v = _max; _value = v; [self setNeedsDisplay:YES]; }
- (double)minValue { return _min; }
- (void)setMinValue:(double)v { _min = v; [self setDoubleValue:_value]; }
- (double)maxValue { return _max; }
- (void)setMaxValue:(double)v { _max = v; [self setDoubleValue:_value]; }
- (BOOL)isVertical { return _vertical; }
- (void)setVertical:(BOOL)b { _vertical = b; [self setNeedsDisplay:YES]; }
- (void)setNumberOfTickMarks:(NSInteger)n { _ticks = n; }
- (NSInteger)numberOfTickMarks { return _ticks; }
- (void)setAllowsTickMarkValuesOnly:(BOOL)b { _tickOnly = b; }
- (BOOL)allowsTickMarkValuesOnly { return _tickOnly; }
- (void)setSliderType:(NSInteger)t { _sliderType = t; }
- (NSInteger)sliderType { return _sliderType; }
- (void)setKnobThickness:(double)t { _knob = t; }
- (double)knobThickness { return _knob; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    double span = _max - _min;
    double frac = span != 0 ? (_value - _min) / span : 0;
    if (_vertical) {
        double x = b.size.width / 2 - 2;
        fill_rect_c(C_TRACK, x, 2, 4, b.size.height - 4);
        double h = (b.size.height - 4) * frac;
        fill_rect_c(C_ACCENT, x, b.size.height - 2 - h, 4, h);
        fill_rect_c(C_FIELD, x - 6, b.size.height - 2 - h - _knob / 2, _knob + 4, _knob);
        g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(x - 6, b.size.height - 2 - h - _knob / 2, _knob + 4, _knob));
    } else {
        double y = b.size.height / 2 - 2;
        fill_rect_c(C_TRACK, 2, y, b.size.width - 4, 4);
        double w = (b.size.width - 4) * frac;
        fill_rect_c(C_ACCENT, 2, y, w, 4);
        fill_rect_c(C_FIELD, 2 + w - _knob / 2, y - _knob / 2 + 2, _knob, _knob);
        g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(2 + w - _knob / 2, y - _knob / 2 + 2, _knob, _knob));
    }
}
- (void)setFromPoint:(NSPoint)p {
    NSRect b = [self bounds];
    double f = _vertical ? 1.0 - (p.y - 2) / (b.size.height - 4) : (p.x - 2) / (b.size.width - 4);
    if (f < 0) f = 0; if (f > 1) f = 1;
    if (_tickOnly && _ticks > 1) f = ((double)((int)(f * (_ticks - 1) + 0.5))) / (_ticks - 1);
    [self setDoubleValue:_min + f * (_max - _min)];
}
- (void)mouseDown:(id)e { [self setFromPoint:[e locationInWindow]]; [self sendAction]; }
- (void)mouseDragged:(id)e { [self setFromPoint:[e locationInWindow]]; [self sendAction]; }
- (void)mouseUp:(id)e { (void)e; }
@end

/* ---------------------------------------------------------------- NSProgressIndicator */

@interface NSProgressIndicator : NSView {
  @public
    double _pmin, _pmax, _pvalue;
    BOOL _indeterminate;
    NSInteger _pstyle;
    NSInteger _psize;
    BOOL _animating;
    BOOL _displayed;
}
- (void)setIndeterminate:(BOOL)b;
- (BOOL)isIndeterminate;
- (void)startAnimation:(id)s;
- (void)stopAnimation:(id)s;
- (void)setDoubleValue:(double)v;
- (double)doubleValue;
- (void)setMinValue:(double)v;
- (double)minValue;
- (void)setMaxValue:(double)v;
- (double)maxValue;
- (void)incrementBy:(double)v;
- (void)setStyle:(NSInteger)s;
- (NSInteger)style;
- (void)setControlSize:(NSInteger)s;
- (NSInteger)controlSize;
- (void)setDisplayedWhenStopped:(BOOL)b;
- (BOOL)isDisplayedWhenStopped;
- (void)setUsesThreadedAnimation:(BOOL)b;
- (BOOL)usesThreadedAnimation;
@end

@implementation NSProgressIndicator
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _pmax = 100; _displayed = YES; return self; }
- (void)setIndeterminate:(BOOL)b { _indeterminate = b; [self setNeedsDisplay:YES]; }
- (BOOL)isIndeterminate { return _indeterminate; }
- (void)startAnimation:(id)s { (void)s; _animating = YES; [self setNeedsDisplay:YES]; }
- (void)stopAnimation:(id)s { (void)s; _animating = NO; [self setNeedsDisplay:YES]; }
- (void)setDoubleValue:(double)v { if (v < _pmin) v = _pmin; if (v > _pmax) v = _pmax; _pvalue = v; [self setNeedsDisplay:YES]; }
- (double)doubleValue { return _pvalue; }
- (void)setMinValue:(double)v { _pmin = v; [self setDoubleValue:_pvalue]; }
- (double)minValue { return _pmin; }
- (void)setMaxValue:(double)v { _pmax = v; [self setDoubleValue:_pvalue]; }
- (double)maxValue { return _pmax; }
- (void)incrementBy:(double)v { [self setDoubleValue:_pvalue + v]; }
- (void)setStyle:(NSInteger)s { _pstyle = s; [self setNeedsDisplay:YES]; }
- (NSInteger)style { return _pstyle; }
- (void)setControlSize:(NSInteger)s { _psize = s; [self setNeedsDisplay:YES]; }
- (NSInteger)controlSize { return _psize; }
- (void)setDisplayedWhenStopped:(BOOL)b { _displayed = b; [self setNeedsDisplay:YES]; }
- (BOOL)isDisplayedWhenStopped { return _displayed; }
- (void)setUsesThreadedAnimation:(BOOL)b { (void)b; }
- (BOOL)usesThreadedAnimation { return NO; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    if (_pstyle == 1) {
        fill_rect_c(C_TRACK, 0, 0, 12, 12);
        g_stroke_color = C_ACCENT;
        __prism_win_line(g_paint_hwnd, (int)(g_base_x + 2), (int)(g_base_y + 6), (int)(g_base_x + 6), (int)(g_base_y + 9), C_ACCENT);
        __prism_win_line(g_paint_hwnd, (int)(g_base_x + 6), (int)(g_base_y + 9), (int)(g_base_x + 10), (int)(g_base_y + 3), C_ACCENT);
        return;
    }
    fill_rect_c(C_TRACK, 0, b.size.height / 2 - 4, b.size.width, 8);
    if (_indeterminate) {
        if (_animating || _displayed)
            fill_rect_c(C_ACCENT, b.size.width * 0.35, b.size.height / 2 - 4, b.size.width * 0.3, 8);
        return;
    }
    if (!_displayed && !_animating) return;
    double span = _pmax - _pmin;
    double f = span != 0 ? (_pvalue - _pmin) / span : 0;
    if (f < 0) f = 0; if (f > 1) f = 1;
    fill_rect_c(C_ACCENT, 0, b.size.height / 2 - 4, b.size.width * f, 8);
}
@end

/* ---------------------------------------------------------------- NSImage / NSImageView */

@interface NSImage : NSObject { @public double _iw, _ih; id _name; }
+ (id)imageNamed:(id)name;
- (id)initWithContentsOfFile:(id)path;
- (NSSize)size;
- (void)setSize:(NSSize)s;
- (BOOL)isValid;
- (id)TIFFRepresentation;
@end
@implementation NSImage
+ (id)imageNamed:(id)name { NSImage *i = [[[self alloc] init] autorelease]; i->_name = [name copy]; return i; }
- (id)initWithContentsOfFile:(id)path { (void)path; return [super init]; }
- (NSSize)size { return NSMakeSize(_iw, _ih); }
- (void)setSize:(NSSize)s { _iw = s.width; _ih = s.height; }
- (BOOL)isValid { return NO; }
- (id)TIFFRepresentation { return nil; }
@end

@interface NSImageView : NSView { @public id _image; NSInteger _scaling; BOOL _editable; }
+ (id)imageViewWithImage:(id)i;
- (id)image;
- (void)setImage:(id)i;
- (NSInteger)imageScaling;
- (void)setImageScaling:(NSInteger)s;
- (BOOL)isEditable;
- (void)setEditable:(BOOL)b;
@end
@implementation NSImageView
+ (id)imageViewWithImage:(id)i { NSImageView *v = [[self alloc] initWithFrame:NSMakeRect(0, 0, 64, 64)]; [v setImage:i]; return [v autorelease]; }
- (id)image { return _image; }
- (void)setImage:(id)i { _image = i; [self setNeedsDisplay:YES]; }
- (NSInteger)imageScaling { return _scaling; }
- (void)setImageScaling:(NSInteger)s { _scaling = s; [self setNeedsDisplay:YES]; }
- (BOOL)isEditable { return _editable; }
- (void)setEditable:(BOOL)b { _editable = b; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    fill_rect_c(rgb(0.90, 0.90, 0.93), 0, 0, b.size.width, b.size.height);
    g_stroke_color = C_BORDER;
    NSFrameRect(NSMakeRect(0.5, 0.5, b.size.width - 1, b.size.height - 1));
    g_stroke_color = C_DIM;
    __prism_win_line(g_paint_hwnd, (int)g_base_x, (int)g_base_y, (int)(g_base_x + b.size.width), (int)(g_base_y + b.size.height), C_DIM);
    __prism_win_line(g_paint_hwnd, (int)(g_base_x + b.size.width), (int)g_base_y, (int)g_base_x, (int)(g_base_y + b.size.height), C_DIM);
}
@end

/* ---------------------------------------------------------------- NSScrollView */

#define NSNoBorder 0
#define NSBezelBorder 2
#define NSLineBorder 3

@interface NSScrollView : NSView {
  @public
    id _document;
    BOOL _hasV, _hasH;
    NSInteger _border;
    BOOL _scrollDraws;
    id _scrollBG;
}
- (void)setDocumentView:(id)v;
- (id)documentView;
- (void)setHasVerticalScroller:(BOOL)b;
- (BOOL)hasVerticalScroller;
- (void)setHasHorizontalScroller:(BOOL)b;
- (BOOL)hasHorizontalScroller;
- (void)setBorderType:(NSInteger)t;
- (NSInteger)borderType;
- (id)contentView;
- (NSRect)documentVisibleRect;
- (void)setDrawsBackground:(BOOL)b;
- (BOOL)drawsBackground;
- (void)setBackgroundColor:(id)c;
- (id)backgroundColor;
- (id)verticalScroller;
- (id)horizontalScroller;
- (void)flashScrollers;
- (void)reflectScrolledClipView:(id)v;
- (void)scrollPoint:(NSPoint)p;
- (void)scrollToPoint:(NSPoint)p;
@end
@implementation NSScrollView
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _border = NSBezelBorder; _scrollDraws = YES; return self; }
- (void)setDocumentView:(id)v {
    _document = v;
    if (v) { [self addSubview:v]; ((NSView *)v)->_frame.origin = NSMakePoint(0, 0); }
}
- (id)documentView { return _document; }
- (void)setHasVerticalScroller:(BOOL)b { _hasV = b; }
- (BOOL)hasVerticalScroller { return _hasV; }
- (void)setHasHorizontalScroller:(BOOL)b { _hasH = b; }
- (BOOL)hasHorizontalScroller { return _hasH; }
- (void)setBorderType:(NSInteger)t { _border = t; [self setNeedsDisplay:YES]; }
- (NSInteger)borderType { return _border; }
- (id)contentView { return self; }
- (NSRect)documentVisibleRect { NSRect b = [self bounds]; NSPoint o = _document ? ((NSView *)_document)->_frame.origin : NSMakePoint(0, 0); return NSMakeRect(-o.x, -o.y, b.size.width, b.size.height); }
- (void)setDrawsBackground:(BOOL)b { _scrollDraws = b; [self setNeedsDisplay:YES]; }
- (BOOL)drawsBackground { return _scrollDraws; }
- (void)setBackgroundColor:(id)c { _scrollBG = c; [self setNeedsDisplay:YES]; }
- (id)backgroundColor { return _scrollBG; }
- (id)verticalScroller { return nil; }
- (id)horizontalScroller { return nil; }
- (void)flashScrollers { }
- (void)reflectScrolledClipView:(id)v { (void)v; }
- (void)scrollPoint:(NSPoint)p { [self scrollToPoint:p]; }
- (void)scrollToPoint:(NSPoint)p {
    if (!_document) return;
    ((NSView *)_document)->_frame.origin = NSMakePoint(-p.x, -p.y);
    [self setNeedsDisplay:YES];
}
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    if (_scrollDraws) fill_rect_c(_scrollBG ? colorref(_scrollBG) : C_FIELD, 0, 0, b.size.width, b.size.height);
    if (_border != NSNoBorder) { g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(0.5, 0.5, b.size.width - 1, b.size.height - 1)); }
}
@end

/* ---------------------------------------------------------------- NSStackView */

#define NSUserInterfaceLayoutOrientationHorizontal 0
#define NSUserInterfaceLayoutOrientationVertical 1

@interface NSStackView : NSView {
  @public
    NSInteger _orientation;
    NSInteger _alignment;
    NSInteger _distribution;
    double _spacing;
    id _arranged;
    double _edgeT, _edgeL, _edgeB, _edgeR;
}
+ (id)stackViewWithViews:(id)views;
- (NSInteger)orientation;
- (void)setOrientation:(NSInteger)o;
- (NSInteger)alignment;
- (void)setAlignment:(NSInteger)a;
- (NSInteger)distribution;
- (void)setDistribution:(NSInteger)d;
- (double)spacing;
- (void)setSpacing:(double)s;
- (void)setEdgeInsets:(NSEdgeInsets)e;
- (NSEdgeInsets)edgeInsets;
- (void)addArrangedSubview:(id)v;
- (void)removeArrangedSubview:(id)v;
- (id)arrangedSubviews;
- (void)setHuggingPriority:(float)p forOrientation:(NSInteger)o;
- (void)setClippingResistancePriority:(float)p forOrientation:(NSInteger)o;
@end
@implementation NSStackView
+ (id)stackViewWithViews:(id)views {
    NSStackView *s = [[self alloc] initWithFrame:NSMakeRect(0, 0, 0, 0)];
    NSUInteger n = [views count];
    for (NSUInteger i = 0; i < n; i++) [s addArrangedSubview:[views objectAtIndex:i]];
    return [s autorelease];
}
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _spacing = 8; _arranged = [[NSMutableArray alloc] init]; return self; }
- (NSInteger)orientation { return _orientation; }
- (void)setOrientation:(NSInteger)o { _orientation = o; [self setNeedsLayout:YES]; }
- (NSInteger)alignment { return _alignment; }
- (void)setAlignment:(NSInteger)a { _alignment = a; }
- (NSInteger)distribution { return _distribution; }
- (void)setDistribution:(NSInteger)d { _distribution = d; }
- (double)spacing { return _spacing; }
- (void)setSpacing:(double)s { _spacing = s; [self setNeedsLayout:YES]; }
- (void)setEdgeInsets:(NSEdgeInsets)e { _edgeT = e.top; _edgeL = e.left; _edgeB = e.bottom; _edgeR = e.right; [self setNeedsLayout:YES]; }
- (NSEdgeInsets)edgeInsets { NSEdgeInsets e = {_edgeT, _edgeL, _edgeB, _edgeR}; return e; }
- (void)addArrangedSubview:(id)v { [_arranged addObject:v]; [self addSubview:v]; [self setNeedsLayout:YES]; }
- (void)removeArrangedSubview:(id)v { [_arranged removeObject:v]; [v removeFromSuperview]; [self setNeedsLayout:YES]; }
- (id)arrangedSubviews { return _arranged; }
- (void)setHuggingPriority:(float)p forOrientation:(NSInteger)o { (void)p; (void)o; }
- (void)setClippingResistancePriority:(float)p forOrientation:(NSInteger)o { (void)p; (void)o; }
- (void)layout {
    NSUInteger n = [_arranged count];
    if (n == 0) return;
    double x = _edgeL, y = _edgeT, total = 0, cross = 0;
    for (NSUInteger i = 0; i < n; i++) {
        NSView *v = [_arranged objectAtIndex:i];
        NSSize s = v->_frame.size;
        if (s.width <= 0 || s.height <= 0) { [v sizeToFit]; s = v->_frame.size; }
        if (_orientation == NSUserInterfaceLayoutOrientationVertical) {
            v->_frame.origin = NSMakePoint(x, y);
            y += s.height + _spacing;
            total = y - _spacing + _edgeB;
            if (s.width > cross) cross = s.width;
        } else {
            v->_frame.origin = NSMakePoint(x, y);
            x += s.width + _spacing;
            total = x - _spacing + _edgeR;
            if (s.height > cross) cross = s.height;
        }
    }
    if (_frame.size.width <= 0 || _frame.size.height <= 0) {
        if (_orientation == NSUserInterfaceLayoutOrientationVertical)
            _frame.size = NSMakeSize(cross + _edgeL + _edgeR, total);
        else
            _frame.size = NSMakeSize(total, cross + _edgeT + _edgeB);
    }
}
@end

/* ---------------------------------------------------------------- NSBox */

#define NSBoxPrimary 0
#define NSBoxSeparator 2
#define NSBoxCustom 4

@interface NSBox : NSView {
  @public
    id _boxTitle;
    NSInteger _boxType;
    NSInteger _boxBorder;
    id _boxFill;
    double _boxMargin;
}
- (id)title;
- (void)setTitle:(id)t;
- (void)setBoxType:(NSInteger)t;
- (NSInteger)boxType;
- (void)setBorderType:(NSInteger)t;
- (NSInteger)borderType;
- (void)setFillColor:(id)c;
- (id)fillColor;
- (void)setContentViewMargins:(NSSize)s;
- (NSSize)contentViewMargins;
- (id)contentView;
@end
@implementation NSBox
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _boxMargin = 6; return self; }
- (id)title { return _boxTitle ? _boxTitle : @""; }
- (void)setTitle:(id)t { _boxTitle = [t copy]; [self setNeedsDisplay:YES]; }
- (void)setBoxType:(NSInteger)t { _boxType = t; [self setNeedsDisplay:YES]; }
- (NSInteger)boxType { return _boxType; }
- (void)setBorderType:(NSInteger)t { _boxBorder = t; [self setNeedsDisplay:YES]; }
- (NSInteger)borderType { return _boxBorder; }
- (void)setFillColor:(id)c { _boxFill = c; [self setNeedsDisplay:YES]; }
- (id)fillColor { return _boxFill; }
- (void)setContentViewMargins:(NSSize)s { _boxMargin = s.width; }
- (NSSize)contentViewMargins { return NSMakeSize(_boxMargin, _boxMargin); }
- (id)contentView { return self; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    if (_boxFill) fill_rect_c(colorref(_boxFill), 0, 0, b.size.width, b.size.height);
    g_stroke_color = _boxType == NSBoxSeparator ? C_TRACK : C_BORDER;
    NSFrameRect(NSMakeRect(0.5, 0.5, b.size.width - 1, b.size.height - 1));
    if (_boxTitle) text_in([_boxTitle UTF8String], NSMakeRect(6, 2, b.size.width - 12, 18), 0, C_TEXT, UI_FONT);
}
@end

/* US-layout virtual key codes → ASCII (lowercase; shift is not carried by the bridge yet). */
static const char *key_char(unsigned short k) {
    static char b[2];
    b[0] = 0; b[1] = 0;
    if (k >= 0 && k <= 46) {
        static const char map[] = "asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj\'k;\\,./nm.";
        if (map[k]) b[0] = map[k];
    }
    if (k == 49) b[0] = ' ';
    if (k == 36) b[0] = '\n';
    if (k == 48) b[0] = '\t';
    return b;
}

/* ---------------------------------------------------------------- NSTableColumn / NSTableView */

@interface NSTableColumn : NSObject { @public id _identifier; id _ctitle; double _width; double _minw, _maxw; id _header; }
+ (id)tableColumnWithIdentifier:(id)ident;
- (id)identifier;
- (void)setIdentifier:(id)i;
- (id)title;
- (void)setTitle:(id)t;
- (double)width;
- (void)setWidth:(double)w;
- (double)minWidth;
- (void)setMinWidth:(double)w;
- (double)maxWidth;
- (void)setMaxWidth:(double)w;
- (id)headerCell;
- (void)setHeaderCell:(id)c;
@end
@implementation NSTableColumn
+ (id)tableColumnWithIdentifier:(id)ident { NSTableColumn *c = [[[self alloc] init] autorelease]; c->_identifier = [ident copy]; c->_width = 120; return c; }
- (id)init { self = [super init]; _width = 120; _minw = 20; _maxw = 1000; return self; }
- (id)identifier { return _identifier; }
- (void)setIdentifier:(id)i { _identifier = [i copy]; }
- (id)title { return _ctitle ? _ctitle : (_identifier ? _identifier : @""); }
- (void)setTitle:(id)t { _ctitle = [t copy]; }
- (double)width { return _width; }
- (void)setWidth:(double)w { _width = w; }
- (double)minWidth { return _minw; }
- (void)setMinWidth:(double)w { _minw = w; }
- (double)maxWidth { return _maxw; }
- (void)setMaxWidth:(double)w { _maxw = w; }
- (id)headerCell { return _header; }
- (void)setHeaderCell:(id)c { _header = c; }
@end

@interface NSTableView : NSView {
  @public
    id _cols;
    double _rowHeight, _headerHeight;
    NSInteger _selected;
    id _dataSource, _tableDelegate;
    SEL _tableAction, _doubleAction;
    BOOL _usesAlternating;
}
+ (id)tableView;
- (void)addTableColumn:(id)c;
- (void)removeTableColumn:(id)c;
- (id)tableColumns;
- (NSInteger)numberOfColumns;
- (void)setDataSource:(id)ds;
- (id)dataSource;
- (void)setDelegate:(id)d;
- (id)delegate;
- (void)reloadData;
- (void)noteNumberOfRowsChanged;
- (NSInteger)numberOfRows;
- (void)setRowHeight:(double)h;
- (double)rowHeight;
- (void)setHeaderView:(id)v;
- (id)headerView;
- (NSInteger)selectedRow;
- (void)selectRowIndexes:(id)set byExtendingSelection:(BOOL)ext;
- (void)selectRowIndex:(NSInteger)r byExtendingSelection:(BOOL)ext;
- (void)deselectAll:(id)s;
- (void)deselectRow:(NSInteger)r;
- (void)setAction:(SEL)a;
- (SEL)action;
- (void)setDoubleAction:(SEL)a;
- (SEL)doubleAction;
- (void)setAllowsEmptySelection:(BOOL)b;
- (BOOL)allowsEmptySelection;
- (void)setUsesAlternatingRowBackgroundColors:(BOOL)b;
- (BOOL)usesAlternatingRowBackgroundColors;
- (void)setGridStyleMask:(NSUInteger)m;
- (NSUInteger)gridStyleMask;
- (NSInteger)rowAtPoint:(NSPoint)p;
- (NSInteger)columnAtPoint:(NSPoint)p;
- (id)viewAtColumn:(NSInteger)c row:(NSInteger)r makeIfNecessary:(BOOL)m;
- (void)setIntercellSpacing:(NSSize)s;
- (NSSize)intercellSpacing;
@end
@implementation NSTableView
+ (id)tableView { return [[[self alloc] initWithFrame:NSMakeRect(0, 0, 300, 200)] autorelease]; }
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _cols = [[NSMutableArray alloc] init]; _rowHeight = 20; _headerHeight = 24; _selected = -1; _usesAlternating = YES; return self; }
- (void)addTableColumn:(id)c { [_cols addObject:c]; [self setNeedsDisplay:YES]; }
- (void)removeTableColumn:(id)c { [_cols removeObject:c]; }
- (id)tableColumns { return _cols; }
- (NSInteger)numberOfColumns { return (NSInteger)[_cols count]; }
- (void)setDataSource:(id)ds { _dataSource = ds; }
- (id)dataSource { return _dataSource; }
- (void)setDelegate:(id)d { _tableDelegate = d; }
- (id)delegate { return _tableDelegate; }
- (void)reloadData { [self setNeedsDisplay:YES]; }
- (void)noteNumberOfRowsChanged { [self setNeedsDisplay:YES]; }
- (NSInteger)numberOfRows {
    if (_dataSource && [_dataSource respondsToSelector:@selector(numberOfRowsInTableView:)]) {
        extern id objc_msgSend(id, SEL, ...);
        return ((NSInteger (*)(id, SEL, id))objc_msgSend)(_dataSource, @selector(numberOfRowsInTableView:), self);
    }
    return 0;
}
- (void)setRowHeight:(double)h { _rowHeight = h; [self setNeedsDisplay:YES]; }
- (double)rowHeight { return _rowHeight; }
- (void)setHeaderView:(id)v { (void)v; }
- (id)headerView { return nil; }
- (NSInteger)selectedRow { return _selected; }
- (void)selectRowIndexes:(id)set byExtendingSelection:(BOOL)ext { (void)set; (void)ext; }
- (void)selectRowIndex:(NSInteger)r byExtendingSelection:(BOOL)ext { (void)ext; _selected = r; [self setNeedsDisplay:YES]; }
- (void)deselectAll:(id)s { (void)s; _selected = -1; [self setNeedsDisplay:YES]; }
- (void)deselectRow:(NSInteger)r { if (_selected == r) _selected = -1; [self setNeedsDisplay:YES]; }
- (void)setAction:(SEL)a { _tableAction = a; }
- (SEL)action { return _tableAction; }
- (void)setDoubleAction:(SEL)a { _doubleAction = a; }
- (SEL)doubleAction { return _doubleAction; }
- (void)setAllowsEmptySelection:(BOOL)b { (void)b; }
- (BOOL)allowsEmptySelection { return YES; }
- (void)setUsesAlternatingRowBackgroundColors:(BOOL)b { _usesAlternating = b; }
- (BOOL)usesAlternatingRowBackgroundColors { return _usesAlternating; }
- (void)setGridStyleMask:(NSUInteger)m { (void)m; }
- (NSUInteger)gridStyleMask { return 0; }
- (NSInteger)rowAtPoint:(NSPoint)p { return (NSInteger)((p.y - _headerHeight) / _rowHeight); }
- (NSInteger)columnAtPoint:(NSPoint)p {
    double x = 0;
    NSUInteger n = [_cols count];
    for (NSUInteger i = 0; i < n; i++) {
        NSTableColumn *c = [_cols objectAtIndex:i];
        if (p.x >= x && p.x < x + c->_width) return (NSInteger)i;
        x += c->_width;
    }
    return -1;
}
- (id)viewAtColumn:(NSInteger)c row:(NSInteger)r makeIfNecessary:(BOOL)m { (void)c; (void)r; (void)m; return nil; }
- (void)setIntercellSpacing:(NSSize)s { (void)s; }
- (NSSize)intercellSpacing { return NSMakeSize(0, 0); }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    NSUInteger nc = [_cols count];
    double total = 0;
    for (NSUInteger i = 0; i < nc; i++) total += ((NSTableColumn *)[_cols objectAtIndex:i])->_width;
    fill_rect_c(rgb(0.96, 0.96, 0.98), 0, 0, total > b.size.width ? total : b.size.width, b.size.height);
    fill_rect_c(C_TRACK, 0, 0, total > b.size.width ? total : b.size.width, _headerHeight);
    double x = 0;
    for (NSUInteger i = 0; i < nc; i++) {
        NSTableColumn *c = [_cols objectAtIndex:i];
        g_stroke_color = C_BORDER;
        __prism_win_line(g_paint_hwnd, (int)(g_base_x + x + c->_width - 1), (int)g_base_y,
                         (int)(g_base_x + x + c->_width - 1), (int)(g_base_y + b.size.height), C_BORDER);
        text_in([[c title] UTF8String], NSMakeRect(x + 4, 0, c->_width - 8, _headerHeight), 0, C_TEXT, UI_FONT);
        x += c->_width;
    }
    NSInteger rows = [self numberOfRows];
    for (NSInteger row = 0; row < rows; row++) {
        double y = _headerHeight + row * _rowHeight;
        if (y > b.size.height) break;
        if (row == _selected) fill_rect_c(C_ACCENT, 0, y, total > b.size.width ? total : b.size.width, _rowHeight);
        else if (_usesAlternating && (row & 1)) fill_rect_c(rgb(0.97, 0.97, 0.99), 0, y, total > b.size.width ? total : b.size.width, _rowHeight);
        x = 0;
        for (NSUInteger i = 0; i < nc; i++) {
            NSTableColumn *c = [_cols objectAtIndex:i];
            id val = nil;
            if (_dataSource && [_dataSource respondsToSelector:@selector(tableView:objectValueForTableColumn:row:)]) {
                extern id objc_msgSend(id, SEL, ...);
                val = ((id (*)(id, SEL, id, id, NSInteger))objc_msgSend)(_dataSource, @selector(tableView:objectValueForTableColumn:row:), self, c, row);
            }
            const char *t = val ? [[val description] UTF8String] : "";
            text_in(t, NSMakeRect(x + 4, y, c->_width - 8, _rowHeight), 0, row == _selected ? C_WHITE : C_TEXT, UI_FONT);
            x += c->_width;
        }
    }
}
- (void)mouseDown:(id)e {
    NSPoint p = [e locationInWindow];
    NSInteger row = [self rowAtPoint:p];
    if (row >= 0 && row < [self numberOfRows]) {
        _selected = row;
        [self setNeedsDisplay:YES];
        if (_tableAction) {
            extern id objc_msgSend(id, SEL, ...);
            ((void (*)(id, SEL, id))objc_msgSend)([[self window] delegate], _tableAction, self);
        }
    }
}
- (NSSize)fittingSize {
    double w = 0, h = _headerHeight;
    NSUInteger n = [_cols count];
    for (NSUInteger i = 0; i < n; i++) w += ((NSTableColumn *)[_cols objectAtIndex:i])->_width;
    h += [self numberOfRows] * _rowHeight;
    return NSMakeSize(w, h);
}
@end

/* ---------------------------------------------------------------- NSTabView */

@interface NSTabViewItem : NSObject { @public id _label; id _tabview; }
+ (id)tabViewItemWithIdentifier:(id)i;
- (id)label;
- (void)setLabel:(id)l;
- (id)view;
- (void)setView:(id)v;
@end
@implementation NSTabViewItem
+ (id)tabViewItemWithIdentifier:(id)i { NSTabViewItem *t = [[[self alloc] init] autorelease]; [t setLabel:i]; return t; }
- (id)label { return _label ? _label : @""; }
- (void)setLabel:(id)l { _label = [l copy]; }
- (id)view { return _tabview; }
- (void)setView:(id)v { _tabview = v; }
@end

@interface NSTabView : NSView { @public id _tabs; NSInteger _tsel; double _tabH; }
- (void)addTabViewItem:(id)item;
- (void)insertTabViewItem:(id)item atIndex:(NSInteger)i;
- (void)removeTabViewItem:(id)item;
- (id)tabViewItems;
- (NSInteger)numberOfTabViewItems;
- (id)selectedTabViewItem;
- (void)selectTabViewItem:(id)item;
- (void)selectTabViewItemAtIndex:(NSInteger)i;
- (void)selectFirstTabViewItem:(id)s;
- (void)selectLastTabViewItem:(id)s;
- (NSInteger)indexOfTabViewItem:(id)item;
- (void)setTabViewType:(NSInteger)t;
- (NSInteger)tabViewType;
@end
@implementation NSTabView
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _tabs = [[NSMutableArray alloc] init]; _tsel = 0; _tabH = 28; return self; }
- (void)reflow {
    NSRect b = [self bounds];
    NSUInteger n = [_tabs count];
    for (NSUInteger i = 0; i < n; i++) {
        NSTabViewItem *it = [_tabs objectAtIndex:i];
        NSView *v = [it view];
        if (v) {
            v->_frame = NSMakeRect(0, _tabH, b.size.width, b.size.height - _tabH);
            v->_hidden = ((NSInteger)i != _tsel);
        }
    }
}
- (void)addTabViewItem:(id)item {
    [_tabs addObject:item];
    NSView *v = [item view];
    if (v) [self addSubview:v];
    if ([_tabs count] == 1) _tsel = 0;
    [self reflow];
    [self setNeedsDisplay:YES];
}
- (void)insertTabViewItem:(id)item atIndex:(NSInteger)i { [_tabs insertObject:item atIndex:(NSUInteger)i]; [self addTabViewItem:item]; }
- (void)removeTabViewItem:(id)item { [_tabs removeObject:item]; [[item view] removeFromSuperview]; [self reflow]; }
- (id)tabViewItems { return _tabs; }
- (NSInteger)numberOfTabViewItems { return (NSInteger)[_tabs count]; }
- (id)selectedTabViewItem { return [_tabs count] ? [_tabs objectAtIndex:(NSUInteger)_tsel] : nil; }
- (void)selectTabViewItem:(id)item { NSInteger i = [self indexOfTabViewItem:item]; if (i >= 0) [self selectTabViewItemAtIndex:i]; }
- (void)selectTabViewItemAtIndex:(NSInteger)i { _tsel = i; [self reflow]; [self setNeedsDisplay:YES]; }
- (void)selectFirstTabViewItem:(id)s { (void)s; [self selectTabViewItemAtIndex:0]; }
- (void)selectLastTabViewItem:(id)s { (void)s; [self selectTabViewItemAtIndex:(NSInteger)[_tabs count] - 1]; }
- (NSInteger)indexOfTabViewItem:(id)item { NSUInteger n = [_tabs count]; for (NSUInteger i = 0; i < n; i++) if ([_tabs objectAtIndex:i] == item) return (NSInteger)i; return -1; }
- (void)setTabViewType:(NSInteger)t { (void)t; }
- (NSInteger)tabViewType { return 0; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    fill_rect_c(rgb(0.94, 0.94, 0.96), 0, 0, b.size.width, _tabH);
    double x = 4;
    NSUInteger n = [_tabs count];
    for (NSUInteger i = 0; i < n; i++) {
        NSTabViewItem *it = [_tabs objectAtIndex:i];
        const char *t = [[it label] UTF8String];
        double w = text_w(t, (int)UI_FONT) + 24;
        if ((NSInteger)i == _tsel) fill_rect_c(C_FIELD, x, 2, w, _tabH - 2);
        if ((NSInteger)i == _tsel) { g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(x + 0.5, 2.5, w - 1, _tabH - 3)); }
        text_in(t, NSMakeRect(x, 2, w, _tabH - 2), 1, C_TEXT, UI_FONT);
        x += w + 2;
    }
    if (n) { g_stroke_color = C_BORDER; __prism_win_line(g_paint_hwnd, (int)g_base_x, (int)(g_base_y + _tabH), (int)(g_base_x + b.size.width), (int)(g_base_y + _tabH), C_BORDER); }
}
- (void)mouseDown:(id)e {
    NSPoint p = [e locationInWindow];
    if (p.y > _tabH) return;
    double x = 4;
    NSUInteger n = [_tabs count];
    for (NSUInteger i = 0; i < n; i++) {
        NSTabViewItem *it = [_tabs objectAtIndex:i];
        double w = text_w([[it label] UTF8String], (int)UI_FONT) + 24;
        if (p.x >= x && p.x <= x + w) { _tsel = (NSInteger)i; [self reflow]; [self setNeedsDisplay:YES]; return; }
        x += w + 2;
    }
}
- (void)layout { [self reflow]; }
@end

/* ---------------------------------------------------------------- NSSplitView */

@interface NSSplitView : NSView { @public BOOL _verticalSplit; NSInteger _dividerStyle; double _divider; }
- (void)setVertical:(BOOL)b;
- (BOOL)isVertical;
- (void)setDividerStyle:(NSInteger)s;
- (NSInteger)dividerStyle;
- (void)adjustSubviews;
- (void)setPosition:(double)p ofDividerAtIndex:(NSInteger)i;
- (double)positionOfDividerAtIndex:(NSInteger)i;
- (void)setAutosaveName:(id)n;
- (id)autosaveName;
@end
@implementation NSSplitView
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _divider = 1; return self; }
- (void)setVertical:(BOOL)b { _verticalSplit = b; [self adjustSubviews]; }
- (BOOL)isVertical { return _verticalSplit; }
- (void)setDividerStyle:(NSInteger)s { _dividerStyle = s; }
- (NSInteger)dividerStyle { return _dividerStyle; }
- (void)adjustSubviews {
    NSRect b = [self bounds];
    id subs = [self subviews];
    NSUInteger n = [subs count];
    if (!n) return;
    if (_verticalSplit) {
        double w = (b.size.width - _divider * (n - 1)) / n;
        for (NSUInteger i = 0; i < n; i++) {
            NSView *v = [subs objectAtIndex:i];
            v->_frame = NSMakeRect(i * (w + _divider), 0, w, b.size.height);
        }
    } else {
        double h = (b.size.height - _divider * (n - 1)) / n;
        for (NSUInteger i = 0; i < n; i++) {
            NSView *v = [subs objectAtIndex:i];
            v->_frame = NSMakeRect(0, i * (h + _divider), b.size.width, h);
        }
    }
}
- (void)setPosition:(double)p ofDividerAtIndex:(NSInteger)i { (void)p; (void)i; }
- (double)positionOfDividerAtIndex:(NSInteger)i { (void)i; return 0; }
- (void)setAutosaveName:(id)n { (void)n; }
- (id)autosaveName { return @""; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    id subs = [self subviews];
    NSUInteger n = [subs count];
    g_stroke_color = C_BORDER;
    if (_verticalSplit) {
        for (NSUInteger i = 1; i < n; i++) {
            NSView *v = [subs objectAtIndex:i];
            __prism_win_line(g_paint_hwnd, (int)(g_base_x + v->_frame.origin.x - _divider), (int)g_base_y,
                             (int)(g_base_x + v->_frame.origin.x - _divider), (int)(g_base_y + b.size.height), C_BORDER);
        }
    } else {
        for (NSUInteger i = 1; i < n; i++) {
            NSView *v = [subs objectAtIndex:i];
            __prism_win_line(g_paint_hwnd, (int)g_base_x, (int)(g_base_y + v->_frame.origin.y - _divider),
                             (int)(g_base_x + b.size.width), (int)(g_base_y + v->_frame.origin.y - _divider), C_BORDER);
        }
    }
}
- (void)layout { [self adjustSubviews]; }
@end

/* ---------------------------------------------------------------- NSLayoutConstraint (simple) */

#define NSLayoutAttributeLeft 1
#define NSLayoutAttributeRight 2
#define NSLayoutAttributeTop 3
#define NSLayoutAttributeBottom 4
#define NSLayoutAttributeLeading 5
#define NSLayoutAttributeTrailing 6
#define NSLayoutAttributeWidth 7
#define NSLayoutAttributeHeight 8
#define NSLayoutAttributeCenterX 9
#define NSLayoutAttributeCenterY 10
#define NSLayoutAttributeNotAnAttribute 0

@interface NSLayoutConstraint : NSObject {
  @public
    id _first, _second;
    NSInteger _fattr, _sattr, _relation;
    double _mult, _const;
    float _priority;
    BOOL _active;
}
+ (id)constraintWithItem:(id)first attribute:(NSInteger)fa relatedBy:(NSInteger)rel toItem:(id)second attribute:(NSInteger)sa multiplier:(double)m constant:(double)c;
+ (void)activateConstraints:(id)cs;
+ (void)deactivateConstraints:(id)cs;
- (void)setActive:(BOOL)b;
- (BOOL)isActive;
- (id)firstItem;
- (id)secondItem;
- (NSInteger)firstAttribute;
- (NSInteger)secondAttribute;
- (double)constant;
- (void)setConstant:(double)c;
- (double)multiplier;
- (NSInteger)relation;
- (float)priority;
- (void)setPriority:(float)p;
- (void)apply;
@end
@implementation NSLayoutConstraint
+ (id)constraintWithItem:(id)first attribute:(NSInteger)fa relatedBy:(NSInteger)rel toItem:(id)second attribute:(NSInteger)sa multiplier:(double)m constant:(double)c {
    NSLayoutConstraint *k = [[[self alloc] init] autorelease];
    k->_first = first; k->_second = second; k->_fattr = fa; k->_sattr = sa; k->_relation = rel; k->_mult = m; k->_const = c; k->_priority = 1000;
    return k;
}
+ (void)activateConstraints:(id)cs { NSUInteger n = [cs count]; for (NSUInteger i = 0; i < n; i++) [[cs objectAtIndex:i] setActive:YES]; }
+ (void)deactivateConstraints:(id)cs { NSUInteger n = [cs count]; for (NSUInteger i = 0; i < n; i++) [[cs objectAtIndex:i] setActive:NO]; }
- (void)setActive:(BOOL)b {
    _active = b;
    NSView *f = (NSView *)_first;
    if (b && f) [f addConstraint:self];
}
- (BOOL)isActive { return _active; }
- (id)firstItem { return _first; }
- (id)secondItem { return _second; }
- (NSInteger)firstAttribute { return _fattr; }
- (NSInteger)secondAttribute { return _sattr; }
- (double)constant { return _const; }
- (void)setConstant:(double)c { _const = c; }
- (double)multiplier { return _mult; }
- (NSInteger)relation { return _relation; }
- (float)priority { return _priority; }
- (void)setPriority:(float)p { _priority = p; }
- (void)apply {
    NSView *a = (NSView *)_first;
    if (!a) return;
    NSView *b = _second ? (NSView *)_second : (NSView *)a->_superview;
    if (!b) return;
    if (_relation != 0) return; /* only equality is solved */
    switch (_fattr) {
        case NSLayoutAttributeWidth:
            a->_frame.size.width = _const * _mult;
            break;
        case NSLayoutAttributeHeight:
            a->_frame.size.height = _const * _mult;
            break;
        case NSLayoutAttributeLeading:
        case NSLayoutAttributeLeft:
            a->_frame.origin.x = (_second ? b->_frame.origin.x : 0) + _const;
            break;
        case NSLayoutAttributeTop:
            a->_frame.origin.y = (_second ? b->_frame.origin.y : 0) + _const;
            break;
        case NSLayoutAttributeTrailing:
        case NSLayoutAttributeRight:
            a->_frame.origin.x = (_second ? b->_frame.origin.x + b->_frame.size.width : b->_frame.size.width) - a->_frame.size.width - _const;
            break;
        case NSLayoutAttributeBottom:
            a->_frame.origin.y = (_second ? b->_frame.origin.y + b->_frame.size.height : b->_frame.size.height) - a->_frame.size.height - _const;
            break;
        case NSLayoutAttributeCenterX:
            a->_frame.origin.x = (_second ? b->_frame.origin.x + (b->_frame.size.width - a->_frame.size.width) / 2 : (b->_frame.size.width - a->_frame.size.width) / 2) + _const;
            break;
        case NSLayoutAttributeCenterY:
            a->_frame.origin.y = (_second ? b->_frame.origin.y + (b->_frame.size.height - a->_frame.size.height) / 2 : (b->_frame.size.height - a->_frame.size.height) / 2) + _const;
            break;
    }
}
@end

/* ---------------------------------------------------------------- NSApplication */

@interface NSApplication : NSResponder { @public id _delegate; id _windows; BOOL _running; id _menu; id _first; int _policy; }
+ (id)sharedApplication;
- (id)init;
- (void)setDelegate:(id)d;
- (id)delegate;
- (void)run;
- (void)stop:(id)sender;
- (void)terminate:(id)sender;
- (void)activateIgnoringOtherApps:(BOOL)b;
- (BOOL)isRunning;
- (void)setActivationPolicy:(NSInteger)p;
- (NSInteger)activationPolicy;
- (id)windows;
- (id)mainWindow;
- (id)keyWindow;
- (void)setMainMenu:(id)m;
- (id)mainMenu;
- (void)setApplicationIconImage:(id)i;
- (void)postEvent:(id)e atStart:(BOOL)b;
- (id)nextEventMatchingMask:(NSUInteger)mask untilDate:(id)d inMode:(id)mode dequeue:(BOOL)dequeue;
- (void)sendEvent:(id)e;
@end

static NSApplication *g_app;

/* The window list is an NSMutableArray of retained windows. */
static void app_remove(NSWindow *w) {
    if (!g_app || !g_app->_windows) return;
    [g_app->_windows removeObject:w];
}

void prism_app_add_window(NSWindow *w) {
    if (!g_app) return;
    if (!g_app->_windows) g_app->_windows = [[NSMutableArray alloc] init];
    if (![g_app->_windows containsObject:w]) [g_app->_windows addObject:w];
}
void prism_app_window_closed(NSWindow *w) {
    app_remove(w);
    if (g_app && [g_app->_windows count] == 0) [g_app stop:nil];
}

@implementation NSApplication
+ (id)sharedApplication {
    if (!g_app) g_app = [[NSApplication alloc] init];
    return g_app;
}
- (id)init {
    if (g_app) return g_app;
    _windows = [[NSMutableArray alloc] init];
    g_app = self;
    return self;
}
- (void)setDelegate:(id)d { _delegate = d; }
- (id)delegate { return _delegate; }
- (void)run {
    _running = YES;
    extern id NSApp;
    NSApp = self;
    if (_delegate && [_delegate respondsToSelector:@selector(applicationWillFinishLaunching:)])
        [_delegate applicationWillFinishLaunching:nil];
    if (_delegate && [_delegate respondsToSelector:@selector(applicationDidFinishLaunching:)])
        [_delegate applicationDidFinishLaunching:nil];
    struct prism_win_event ev;
    while (_running) {
        BOOL any = NO;
        for (NSUInteger i = 0; i < [_windows count] && _running; i++) {
            NSWindow *w = [_windows objectAtIndex:i];
            if (!w || !w->_hwnd) continue;
            long r = __prism_win_next_event(w->_hwnd, &ev);
            if (r < 0) { _running = NO; break; }
            if (r == 0) continue;
            any = YES;
            if (ev.message == WM_PAINT) {
                g_paint_hwnd = w->_hwnd;
                [w paint];
                g_paint_hwnd = 0;
            } else if (ev.message == WM_CLOSE) {
                [w close];
            } else if (ev.message == WM_DESTROY) {
                [w close];
            } else if (ev.message == WM_KEYDOWN || ev.message == WM_KEYUP || ev.message == WM_LBUTTONDOWN || ev.message == WM_LBUTTONUP || ev.message == WM_MOUSEMOVE) {
                NSEvent *e = [[NSEvent alloc] init];
                e->_window = w;
                e->_loc = NSMakePoint(ev.x, ev.y);
                e->_key = (unsigned short)ev.wparam;
                if (ev.message == WM_KEYDOWN) { e->_type = NSEventTypeKeyDown; e->_chars = [NSString stringWithUTF8String:key_char((unsigned short)ev.wparam)]; }
                else if (ev.message == WM_KEYUP) { e->_type = NSEventTypeKeyUp; e->_chars = @""; }
                else if (ev.message == WM_LBUTTONDOWN) e->_type = NSEventTypeLeftMouseDown;
                else if (ev.message == WM_LBUTTONUP) e->_type = NSEventTypeLeftMouseUp;
                else e->_type = NSEventTypeMouseMoved;
                [w sendEvent:e];
                [e release];
            }
        }
        if (!any) {
            struct timespec ts = {0, 10 * 1000 * 1000};
            nanosleep(&ts, 0);
        }
    }
}
- (void)stop:(id)sender { (void)sender; _running = NO; }
- (void)terminate:(id)sender { (void)sender; _running = NO; __prism_win_post_quit(0); }
- (void)activateIgnoringOtherApps:(BOOL)b { (void)b; }
- (BOOL)isRunning { return _running; }
- (void)setActivationPolicy:(NSInteger)p { _policy = (int)p; }
- (NSInteger)activationPolicy { return _policy; }
- (id)windows { return _windows; }
- (id)mainWindow { return [_windows count] ? [_windows objectAtIndex:0] : nil; }
- (id)keyWindow { return [self mainWindow]; }
- (void)setMainMenu:(id)m { _menu = m; }
- (id)mainMenu { return _menu; }
- (void)setApplicationIconImage:(id)i { (void)i; }
- (void)postEvent:(id)e atStart:(BOOL)b { (void)e; (void)b; }
- (id)nextEventMatchingMask:(NSUInteger)mask untilDate:(id)d inMode:(id)mode dequeue:(BOOL)dequeue { (void)mask; (void)d; (void)mode; (void)dequeue; return nil; }
- (void)sendEvent:(id)e { (void)e; }
@end

id NSApp;

/* ---------------------------------------------------------------- view controllers */

@interface NSViewController : NSResponder {
  @public
    id _vcView;
    id _vcTitle;
    id _vcRep;
    id _vcNib;
    BOOL _vcLoaded;
}
- (id)initWithNibName:(id)name bundle:(id)bundle;
- (void)loadView;
- (id)view;
- (void)setView:(id)v;
- (void)viewDidLoad;
- (void)viewWillAppear;
- (void)viewDidAppear;
- (void)viewWillDisappear;
- (void)viewDidDisappear;
- (id)title;
- (void)setTitle:(id)t;
- (id)representedObject;
- (void)setRepresentedObject:(id)o;
- (id)nibName;
- (id)nibBundle;
@end
@implementation NSViewController
- (id)initWithNibName:(id)name bundle:(id)bundle { self = [super init]; _vcNib = [name copy]; (void)bundle; return self; }
- (void)loadView { if (!_vcView) _vcView = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 320, 240)]; }
- (id)view {
    if (!_vcView) { [self loadView]; if (!_vcLoaded) { _vcLoaded = YES; [self viewDidLoad]; } }
    return _vcView;
}
- (void)setView:(id)v { _vcView = v; if (!_vcLoaded) { _vcLoaded = YES; [self viewDidLoad]; } }
- (void)viewDidLoad { }
- (void)viewWillAppear { }
- (void)viewDidAppear { }
- (void)viewWillDisappear { }
- (void)viewDidDisappear { }
- (id)title { return _vcTitle ? _vcTitle : @""; }
- (void)setTitle:(id)t { _vcTitle = [t copy]; }
- (id)representedObject { return _vcRep; }
- (void)setRepresentedObject:(id)o { _vcRep = o; }
- (id)nibName { return _vcNib; }
- (id)nibBundle { return nil; }
@end

@interface NSWindowController : NSResponder {
  @public
    id _wcWindow;
    id _wcNib;
    id _wcOwner;
    BOOL _wcLoaded;
}
- (id)initWithWindow:(id)w;
- (id)initWithWindowNibName:(id)name owner:(id)owner;
- (id)window;
- (void)setWindow:(id)w;
- (void)loadWindow;
- (void)windowWillLoad;
- (void)windowDidLoad;
- (void)showWindow:(id)sender;
- (void)close;
- (id)windowNibName;
@end
@implementation NSWindowController
- (id)initWithWindow:(id)w { self = [super init]; _wcWindow = w; return self; }
- (id)initWithWindowNibName:(id)name owner:(id)owner { self = [super init]; _wcNib = [name copy]; _wcOwner = owner; return self; }
- (id)window { if (!_wcWindow) [self loadWindow]; return _wcWindow; }
- (void)setWindow:(id)w { _wcWindow = w; }
- (void)loadWindow {
    [self windowWillLoad];
    if (!_wcWindow) _wcWindow = [[NSWindow alloc] initWithContentRect:NSMakeRect(80, 80, 480, 320) styleMask:3 backing:2 defer:0];
    if (!_wcLoaded) { _wcLoaded = YES; [self windowDidLoad]; }
}
- (void)windowWillLoad { }
- (void)windowDidLoad { }
- (void)showWindow:(id)sender { [self loadWindow]; if (!_wcLoaded) { _wcLoaded = YES; [self windowDidLoad]; } [(NSWindow *)_wcWindow makeKeyAndOrderFront:sender]; }
- (void)close { [(NSWindow *)_wcWindow close]; }
- (id)windowNibName { return _wcNib; }
@end

/* ---------------------------------------------------------------- NSTextView (multi-line) */

@interface NSTextView : NSView {
  @public
    char _tvText[16384];
    BOOL _tvEditable, _tvSelectable, _tvRich, _tvBG;
    id _tvFont, _tvColor, _tvBack;
    double _tvInset;
}
+ (id)textView;
- (id)string;
- (void)setString:(id)s;
- (void)setEditable:(BOOL)b;
- (BOOL)isEditable;
- (void)setSelectable:(BOOL)b;
- (BOOL)isSelectable;
- (void)setRichText:(BOOL)b;
- (BOOL)isRichText;
- (void)setFont:(id)f;
- (id)font;
- (void)setTextColor:(id)c;
- (id)textColor;
- (void)setBackgroundColor:(id)c;
- (id)backgroundColor;
- (void)setDrawsBackground:(BOOL)b;
- (BOOL)drawsBackground;
- (void)setHorizontallyResizable:(BOOL)b;
- (BOOL)isHorizontallyResizable;
- (void)setVerticallyResizable:(BOOL)b;
- (BOOL)isVerticallyResizable;
- (void)setMinSize:(NSSize)s;
- (NSSize)minSize;
- (void)setMaxSize:(NSSize)s;
- (NSSize)maxSize;
- (void)setTextContainerInset:(NSSize)s;
- (NSSize)textContainerInset;
- (id)textContainer;
- (id)layoutManager;
- (id)textStorage;
- (void)insertText:(id)s;
- (void)deleteBackward:(id)s;
- (void)insertNewline:(id)s;
- (void)setString:(id)s;
@end
@implementation NSTextView
+ (id)textView { return [[[self alloc] initWithFrame:NSMakeRect(0, 0, 320, 200)] autorelease]; }
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _tvEditable = YES; _tvSelectable = YES; _tvBG = YES; _tvInset = 4; return self; }
- (id)string { return [NSString stringWithUTF8String:_tvText]; }
- (void)setString:(id)s {
    const char *u = [s UTF8String]; if (!u) u = "";
    size_t n = strlen(u); if (n > sizeof _tvText - 1) n = sizeof _tvText - 1;
    memcpy(_tvText, u, n); _tvText[n] = 0; [self setNeedsDisplay:YES];
}
- (void)setEditable:(BOOL)b { _tvEditable = b; }
- (BOOL)isEditable { return _tvEditable; }
- (void)setSelectable:(BOOL)b { _tvSelectable = b; }
- (BOOL)isSelectable { return _tvSelectable; }
- (void)setRichText:(BOOL)b { _tvRich = b; }
- (BOOL)isRichText { return _tvRich; }
- (void)setFont:(id)f { _tvFont = f; }
- (id)font { return _tvFont; }
- (void)setTextColor:(id)c { _tvColor = c; [self setNeedsDisplay:YES]; }
- (id)textColor { return _tvColor; }
- (void)setBackgroundColor:(id)c { _tvBack = c; [self setNeedsDisplay:YES]; }
- (id)backgroundColor { return _tvBack; }
- (void)setDrawsBackground:(BOOL)b { _tvBG = b; [self setNeedsDisplay:YES]; }
- (BOOL)drawsBackground { return _tvBG; }
- (void)setHorizontallyResizable:(BOOL)b { (void)b; }
- (BOOL)isHorizontallyResizable { return NO; }
- (void)setVerticallyResizable:(BOOL)b { (void)b; }
- (BOOL)isVerticallyResizable { return YES; }
- (void)setMinSize:(NSSize)s { (void)s; }
- (NSSize)minSize { return NSMakeSize(0, 0); }
- (void)setMaxSize:(NSSize)s { (void)s; }
- (NSSize)maxSize { return NSMakeSize(10000, 10000); }
- (void)setTextContainerInset:(NSSize)s { _tvInset = s.height; }
- (NSSize)textContainerInset { return NSMakeSize(_tvInset, _tvInset); }
- (id)textContainer { return nil; }
- (id)layoutManager { return nil; }
- (id)textStorage { return nil; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    if (_tvBG) fill_rect_c(_tvBack ? colorref(_tvBack) : C_FIELD, 0, 0, b.size.width, b.size.height);
    g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(0.5, 0.5, b.size.width - 1, b.size.height - 1));
    unsigned color = _tvColor ? colorref(_tvColor) : C_TEXT;
    double y = _tvInset;
    const char *p = _tvText;
    char line[512];
    while (*p && y < b.size.height) {
        size_t n = 0;
        while (*p && *p != '\n' && n < sizeof line - 1) line[n++] = *p++;
        if (*p == '\n') p++;
        line[n] = 0;
        text_at(line, _tvInset, y, color, UI_FONT);
        y += UI_FONT * 1.35;
    }
}
- (BOOL)acceptsFirstResponder { return _tvEditable || _tvSelectable; }
- (BOOL)becomeFirstResponder { return YES; }
- (void)mouseDown:(id)e { (void)e; [[self window] makeFirstResponder:self]; }
- (void)keyDown:(id)e {
    unsigned short key = [e keyCode];
    if (key == 51 || key == 117) { [self deleteBackward:nil]; return; }
    if (key == 36 || key == 76) { [self insertNewline:nil]; return; }
    id ch = [e characters];
    const char *u = ch ? [ch UTF8String] : 0;
    if (u && u[0]) [self insertText:ch];
}
- (void)insertText:(id)s {
    if (!_tvEditable) return;
    const char *u = [s UTF8String]; if (!u) return;
    size_t n = strlen(_tvText), add = strlen(u);
    if (n + add > sizeof _tvText - 1) add = sizeof _tvText - 1 - n;
    memcpy(_tvText + n, u, add); _tvText[n + add] = 0;
    [self setNeedsDisplay:YES];
}
- (void)deleteBackward:(id)s { (void)s; size_t n = strlen(_tvText); if (n) _tvText[n - 1] = 0; [self setNeedsDisplay:YES]; }
- (void)insertNewline:(id)s { (void)s; size_t n = strlen(_tvText); if (n + 1 < sizeof _tvText) { _tvText[n] = '\n'; _tvText[n + 1] = 0; } [self setNeedsDisplay:YES]; }
- (NSSize)fittingSize { return NSMakeSize(320, 200); }
@end

/* ---------------------------------------------------------------- NSPopUpButton */

@interface NSPopUpButton : NSControl {
  @public
    id _popTitles;
    NSInteger _popSel;
    BOOL _pulls;
}
+ (id)popUpButtonWithFrame:(NSRect)r pullsDown:(BOOL)p;
- (void)addItemWithTitle:(id)t;
- (void)addItemsWithTitles:(id)ts;
- (void)removeAllItems;
- (void)removeItemWithTitle:(id)t;
- (void)removeItemAtIndex:(NSInteger)i;
- (void)selectItemWithTitle:(id)t;
- (void)selectItemAtIndex:(NSInteger)i;
- (NSInteger)indexOfSelectedItem;
- (id)titleOfSelectedItem;
- (id)itemTitleAtIndex:(NSInteger)i;
- (NSInteger)numberOfItems;
- (void)setPullsDown:(BOOL)b;
- (BOOL)pullsDown;
- (void)setAutoenablesItems:(BOOL)b;
@end
@implementation NSPopUpButton
+ (id)popUpButtonWithFrame:(NSRect)r pullsDown:(BOOL)p { NSPopUpButton *b = [[self alloc] initWithFrame:r]; b->_pulls = p; return [b autorelease]; }
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _popTitles = [[NSMutableArray alloc] init]; _popSel = 0; return self; }
- (void)addItemWithTitle:(id)t { [_popTitles addObject:[t copy]]; [self setNeedsDisplay:YES]; }
- (void)addItemsWithTitles:(id)ts { NSUInteger n = [ts count]; for (NSUInteger i = 0; i < n; i++) [self addItemWithTitle:[ts objectAtIndex:i]]; }
- (void)removeAllItems { [_popTitles removeAllObjects]; _popSel = 0; [self setNeedsDisplay:YES]; }
- (void)removeItemWithTitle:(id)t { [_popTitles removeObject:t]; [self setNeedsDisplay:YES]; }
- (void)removeItemAtIndex:(NSInteger)i { [_popTitles removeObjectAtIndex:(NSUInteger)i]; [self setNeedsDisplay:YES]; }
- (void)selectItemWithTitle:(id)t { NSUInteger n = [_popTitles count]; for (NSUInteger i = 0; i < n; i++) if ([[_popTitles objectAtIndex:i] isEqual:t]) { _popSel = (NSInteger)i; [self setNeedsDisplay:YES]; return; } }
- (void)selectItemAtIndex:(NSInteger)i { _popSel = i; [self setNeedsDisplay:YES]; }
- (NSInteger)indexOfSelectedItem { return _popSel; }
- (id)titleOfSelectedItem { return [_popTitles count] ? [_popTitles objectAtIndex:(NSUInteger)_popSel] : @""; }
- (id)itemTitleAtIndex:(NSInteger)i { return (i >= 0 && (NSUInteger)i < [_popTitles count]) ? [_popTitles objectAtIndex:(NSUInteger)i] : @""; }
- (NSInteger)numberOfItems { return (NSInteger)[_popTitles count]; }
- (void)setPullsDown:(BOOL)b { _pulls = b; }
- (BOOL)pullsDown { return _pulls; }
- (void)setAutoenablesItems:(BOOL)b { (void)b; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    fill_rect_c(rgb(0.94, 0.94, 0.94), 0.5, 0.5, b.size.width - 1, b.size.height - 1);
    g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(0.5, 0.5, b.size.width - 1, b.size.height - 1));
    text_in([[self titleOfSelectedItem] UTF8String], NSMakeRect(6, 0, b.size.width - 28, b.size.height), 0, C_TEXT, UI_FONT);
    double cx = b.size.width - 14, cy = b.size.height / 2;
    __prism_win_line(g_paint_hwnd, (int)(g_base_x + cx - 5), (int)(g_base_y + cy - 2),
                     (int)(g_base_x + cx), (int)(g_base_y + cy + 3), C_TEXT);
    __prism_win_line(g_paint_hwnd, (int)(g_base_x + cx), (int)(g_base_y + cy + 3),
                     (int)(g_base_x + cx + 5), (int)(g_base_y + cy - 2), C_TEXT);
}
- (void)mouseDown:(id)e {
    (void)e;
    NSInteger n = [self numberOfItems];
    if (n <= 0) return;
    _popSel = (_popSel + 1) % n;
    [self setNeedsDisplay:YES];
    [self sendAction];
}
- (NSSize)fittingSize {
    double w = 80;
    NSUInteger n = [_popTitles count];
    for (NSUInteger i = 0; i < n; i++) { double t = text_w([[ _popTitles objectAtIndex:i] UTF8String], (int)UI_FONT) + 36; if (t > w) w = t; }
    return NSMakeSize(w, 26);
}
@end

/* ---------------------------------------------------------------- NSSegmentedControl */

@interface NSSegmentedControl : NSControl {
  @public
    id _segLabels;
    NSInteger _segSel;
    NSInteger _segStyle;
}
+ (id)segmentedControlWithLabels:(id)labels trackingMode:(NSInteger)mode target:(id)t action:(SEL)a;
- (void)setLabel:(id)l forSegment:(NSInteger)i;
- (id)labelForSegment:(NSInteger)i;
- (NSInteger)segmentCount;
- (NSInteger)selectedSegment;
- (void)setSelectedSegment:(NSInteger)i;
- (void)setSegmentCount:(NSInteger)n;
- (void)setWidth:(double)w forSegment:(NSInteger)i;
- (void)setSegmentStyle:(NSInteger)s;
- (NSInteger)segmentStyle;
@end
@implementation NSSegmentedControl
+ (id)segmentedControlWithLabels:(id)labels trackingMode:(NSInteger)mode target:(id)t action:(SEL)a {
    NSSegmentedControl *c = [[self alloc] initWithFrame:NSMakeRect(0, 0, 200, 26)];
    c->_segLabels = [labels mutableCopy];
    c->_segSel = 0;
    (void)mode;
    [c setTarget:t]; [c setAction:a];
    return [c autorelease];
}
- (id)initWithFrame:(NSRect)r { self = [super initWithFrame:r]; _segLabels = [[NSMutableArray alloc] init]; return self; }
- (void)setLabel:(id)l forSegment:(NSInteger)i { if (i >= 0) [_segLabels insertObject:[l copy] atIndex:(NSUInteger)i]; [self setNeedsDisplay:YES]; }
- (id)labelForSegment:(NSInteger)i { return (i >= 0 && (NSUInteger)i < [_segLabels count]) ? [_segLabels objectAtIndex:(NSUInteger)i] : @""; }
- (NSInteger)segmentCount { return (NSInteger)[_segLabels count]; }
- (NSInteger)selectedSegment { return _segSel; }
- (void)setSelectedSegment:(NSInteger)i { _segSel = i; [self setNeedsDisplay:YES]; }
- (void)setSegmentCount:(NSInteger)n { while ((NSInteger)[_segLabels count] > n) [_segLabels removeLastObject]; while ((NSInteger)[_segLabels count] < n) [_segLabels addObject:@""]; }
- (void)setWidth:(double)w forSegment:(NSInteger)i { (void)w; (void)i; }
- (void)setSegmentStyle:(NSInteger)s { _segStyle = s; }
- (NSInteger)segmentStyle { return _segStyle; }
- (void)drawRect:(NSRect)r {
    (void)r;
    NSRect b = [self bounds];
    NSUInteger n = [_segLabels count];
    if (!n) return;
    double w = b.size.width / n;
    for (NSUInteger i = 0; i < n; i++) {
        if ((NSInteger)i == _segSel) fill_rect_c(C_ACCENT, i * w + 0.5, 0.5, w - 1, b.size.height - 1);
        else fill_rect_c(rgb(0.94, 0.94, 0.94), i * w + 0.5, 0.5, w - 1, b.size.height - 1);
        g_stroke_color = C_BORDER; NSFrameRect(NSMakeRect(i * w + 0.5, 0.5, w - 1, b.size.height - 1));
        text_in([[_segLabels objectAtIndex:i] UTF8String], NSMakeRect(i * w, 0, w, b.size.height), 1, (NSInteger)i == _segSel ? C_WHITE : C_TEXT, UI_FONT);
    }
}
- (void)mouseDown:(id)e {
    NSPoint p = [e locationInWindow];
    NSRect b = [self bounds];
    NSUInteger n = [_segLabels count];
    if (!n) return;
    NSInteger i = (NSInteger)(p.x / (b.size.width / n));
    if (i < 0 || (NSUInteger)i >= n) return;
    _segSel = i;
    [self setNeedsDisplay:YES];
    [self sendAction];
}
@end

/* ---------------------------------------------------------------- NSAlert (sheet-style modal) */

#define NSAlertFirstButtonReturn 1000
#define NSAlertSecondButtonReturn 1001
#define NSAlertThirdButtonReturn 1002
#define NSWarningAlertStyle 0
#define NSInformationalAlertStyle 1
#define NSCriticalAlertStyle 2

@interface NSAlert : NSObject {
  @public
    id _message;
    id _info;
    NSInteger _style;
    id _icon;
    id _titles;
    int _clicked;
    int _closed;
    double _bx[8], _by[8], _bw[8], _bh[8];
}
+ (id)alertWithMessageText:(id)m defaultButton:(id)d alternateButton:(id)a otherButton:(id)o informativeTextWithFormat:(id)f, ...;
+ (id)alertWithError:(id)e;
- (id)messageText;
- (void)setMessageText:(id)s;
- (id)informativeText;
- (void)setInformativeText:(id)s;
- (void)addButtonWithTitle:(id)t;
- (id)buttons;
- (void)setAlertStyle:(NSInteger)s;
- (NSInteger)alertStyle;
- (void)setIcon:(id)i;
- (id)icon;
- (NSInteger)runModal;
- (void)beginSheetModalForWindow:(id)w completionHandler:(id)h;
@end

id g_modal_alert;

@implementation NSAlert
+ (id)alertWithMessageText:(id)m defaultButton:(id)d alternateButton:(id)a otherButton:(id)o informativeTextWithFormat:(id)f, ... {
    NSAlert *al = [[[self alloc] init] autorelease];
    [al setMessageText:m];
    if (f) {
        va_list ap; va_start(ap, f);
        [al setInformativeText:_prism_cf_format(f, ap)];
        va_end(ap);
    }
    if (d) [al addButtonWithTitle:d];
    if (a) [al addButtonWithTitle:a];
    if (o) [al addButtonWithTitle:o];
    (void)al;
    return al;
}
+ (id)alertWithError:(id)e { NSAlert *a = [[[self alloc] init] autorelease]; [a setMessageText:[(id)e localizedDescription]]; [a addButtonWithTitle:@"OK"]; return a; }
- (id)init { self = [super init]; _titles = [[NSMutableArray alloc] init]; _clicked = -1; return self; }
- (id)messageText { return _message ? _message : @""; }
- (void)setMessageText:(id)s { _message = [s copy]; }
- (id)informativeText { return _info ? _info : @""; }
- (void)setInformativeText:(id)s { _info = [s copy]; }
- (void)addButtonWithTitle:(id)t { [_titles addObject:[t copy]]; }
- (id)buttons { return _titles; }
- (void)setAlertStyle:(NSInteger)s { _style = s; }
- (NSInteger)alertStyle { return _style; }
- (void)setIcon:(id)i { _icon = i; }
- (id)icon { return _icon; }
- (void)beginSheetModalForWindow:(id)w completionHandler:(id)h {
    (void)w;
    [self runModal];
    if (h) {
        SEL s = @selector(callWithObject:);
        (void)s;
    }
}

static void alert_layout(NSAlert *a, NSWindow *w) {
    double ww = w->_frame.size.width, wh = w->_frame.size.height;
    double pw = 440, ph = 190;
    double px = (ww - pw) / 2, py = (wh - ph) / 2;
    if (px < 0) px = 0;
    if (py < 0) py = 0;
    NSUInteger n = [a->_titles count];
    if (n == 0) n = 0;
    double bx = px + pw - 16, by = py + ph - 42;
    for (NSUInteger i = n; i > 0; i--) {
        const char *t = [[a->_titles objectAtIndex:i - 1] UTF8String];
        double bw = text_w(t, (int)UI_FONT) + 26;
        if (bw < 74) bw = 74;
        bx -= bw;
        a->_bx[i - 1] = bx; a->_by[i - 1] = by; a->_bw[i - 1] = bw; a->_bh[i - 1] = 28;
        bx -= 8;
    }
}
void prism_alert_draw(NSWindow *w) {
    NSAlert *a = (NSAlert *)g_modal_alert;
    if (!a) return;
    double save_x = g_base_x, save_y = g_base_y;
    g_base_x = 0; g_base_y = 0;
    double ww = w->_frame.size.width, wh = w->_frame.size.height;
    double pw = 440, ph = 190;
    double px = (ww - pw) / 2, py = (wh - ph) / 2;
    if (px < 0) px = 0;
    if (py < 0) py = 0;
    /* Dim the window behind the sheet. */
    fill_rect_c(rgb(0.20, 0.20, 0.24), 0, 0, ww, wh);
    fill_rect_c(C_FIELD, px, py, pw, ph);
    NSFrameRect(NSMakeRect(px, py, pw, ph));
    text_at([[a messageText] UTF8String], px + 20, py + 20, C_TEXT, 15);
    const char *info = [[a informativeText] UTF8String];
    text_at(info, px + 20, py + 50, C_DIM, 12);
    alert_layout(a, w);
    NSUInteger n = [a->_titles count];
    for (NSUInteger i = 0; i < n; i++) {
        fill_rect_c(i == 0 ? C_ACCENT : rgb(0.94, 0.94, 0.94), a->_bx[i], a->_by[i], a->_bw[i], a->_bh[i]);
        NSFrameRect(NSMakeRect(a->_bx[i], a->_by[i], a->_bw[i], a->_bh[i]));
        text_in([[a->_titles objectAtIndex:i] UTF8String], NSMakeRect(a->_bx[i], a->_by[i], a->_bw[i], a->_bh[i]), 1, i == 0 ? C_WHITE : C_TEXT, UI_FONT);
    }
    g_base_x = save_x; g_base_y = save_y;
}
- (NSInteger)runModal {
    NSWindow *host = [[NSApplication sharedApplication] mainWindow];
    if (!host || !host->_hwnd) return NSAlertFirstButtonReturn;
    if ([_titles count] == 0) [_titles addObject:@"OK"];
    _clicked = -1; _closed = 0;
    g_modal_alert = self;
    [host setNeedsDisplay:YES];
    struct prism_win_event ev;
    while (!_closed) {
        long r = __prism_win_next_event(host->_hwnd, &ev);
        if (r < 0) break;
        if (r == 0) {
            __prism_win_invalidate(host->_hwnd);
            struct timespec ts = {0, 10 * 1000 * 1000};
            nanosleep(&ts, 0);
            continue;
        }
        if (ev.message == WM_PAINT) {
            g_paint_hwnd = host->_hwnd;
            [host paint];
            g_paint_hwnd = 0;
        } else if (ev.message == WM_KEYDOWN && ev.wparam == 53) {
            _clicked = 0; _closed = 1;
        } else if (ev.message == WM_LBUTTONDOWN) {
            alert_layout(self, host);
            NSUInteger n = [_titles count];
            for (NSUInteger i = 0; i < n; i++) {
                if ((double)ev.x >= _bx[i] && (double)ev.x <= _bx[i] + _bw[i] && (double)ev.y >= _by[i] && (double)ev.y <= _by[i] + _bh[i]) {
                    _clicked = (int)i; _closed = 1; break;
                }
            }
        }
    }
    g_modal_alert = nil;
    [host setNeedsDisplay:YES];
    return NSAlertFirstButtonReturn + (_clicked > 0 ? _clicked : 0);
}
@end

/* ---------------------------------------------------------------- menu stubs */

@interface NSMenu : NSObject { @public id _items; id _title; }
+ (id)menu;
- (void)addItem:(id)i;
- (void)setTitle:(id)t;
- (id)title;
- (void)removeAllItems;
@end
@implementation NSMenu
+ (id)menu { return [[[self alloc] init] autorelease]; }
- (void)addItem:(id)i { if (!_items) _items = [[NSMutableArray alloc] init]; [_items addObject:i]; }
- (void)setTitle:(id)t { _title = [t copy]; }
- (id)title { return _title; }
- (void)removeAllItems { [_items removeAllObjects]; }
@end

@interface NSMenuItem : NSObject { @public id _title; SEL _action; id _target; id _key; }
+ (id)menuItemWithTitle:(id)t action:(SEL)a keyEquivalent:(id)k;
- (void)setTarget:(id)t;
- (id)target;
- (void)setAction:(SEL)a;
- (SEL)action;
- (id)title;
@end
@implementation NSMenuItem
+ (id)menuItemWithTitle:(id)t action:(SEL)a keyEquivalent:(id)k {
    NSMenuItem *m = [[[self alloc] init] autorelease];
    m->_title = [t copy];
    m->_action = a;
    m->_key = [k copy];
    return m;
}
- (void)setTarget:(id)t { _target = t; }
- (id)target { return _target; }
- (void)setAction:(SEL)a { _action = a; }
- (SEL)action { return _action; }
- (id)title { return _title; }
@end

/* ---------------------------------------------------------------- entry point */

int NSApplicationMain(int argc, const char **argv) {
    (void)argc; (void)argv;
    [[NSApplication sharedApplication] run];
    return 0;
}
