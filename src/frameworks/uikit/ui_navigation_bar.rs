/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UINavigationBar`.

use crate::frameworks::uikit::legacy::{self, Surface};
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::frameworks::foundation::NSInteger;
use crate::frameworks::uikit::ui_view::UIViewHostObject;
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, ClassExports, HostObject, NSZonePtr,
};
use crate::Environment;
use std::collections::HashMap;

type UIBarStyle = NSInteger;
const UIBarStyleDefault: UIBarStyle = 0;
const UIBarStyleBlack: UIBarStyle = 1;
const UIBarStyleBlackOpaque: UIBarStyle = 2;
const UIBarStyleBlackTranslucent: UIBarStyle = 3;

#[derive(Default)]
struct UINavigationBarHostObject {
    /// Embedded `UIView` host state. `UINavigationBar` is a `UIView` subclass,
    /// so it must carry the superclass host object; without it every `UIView`
    /// method (frame, subviews, layout, ...) sent to a nav bar fails to borrow
    /// and falls back to a zeroed phantom.
    superclass: UIViewHostObject,
    /// UINavigationBarDelegate — weak reference
    delegate: id,
    bar_style: UIBarStyle,
    translucent: bool,
    tint_color: id,            // UIColor* — retained
    bar_tint_color: id,        // UIColor* — retained
    title_text_attributes: id, // NSDictionary* — retained
    /// NSMutableArray* of UINavigationItem* — retained
    items: id,
    /// UIImage* — retained
    shadow_image: id,
    /// UIImage* background — retained
    background_images: HashMap<NSInteger, id>,
    background_view: id,
    title_adjustments: HashMap<NSInteger, f32>,
    title_label: id,
    prompt_label: id,
    back_button: id,
    /// Weak references; the view hierarchy and navigation items own them.
    displayed_views: Vec<id>,
}
impl_HostObject_with_superclass!(UINavigationBarHostObject);

// MARK: - UINavigationItem

#[derive(Default)]
struct UINavigationItemHostObject {
    title: id,        // NSString* — retained
    title_view: id,   // UIView* — retained
    prompt: id,       // NSString* — retained
    back_button: id,  // UIBarButtonItem* — retained
    left_button: id,  // UIBarButtonItem* — retained
    right_button: id, // UIBarButtonItem* — retained
    left_items: id,   // NSArray* — retained
    right_items: id,  // NSArray* — retained
    hides_back_button: bool,
    left_items_supplemented: bool,
    /// The bar currently displaying this item, without retaining it.
    navigation_bar: id,
}
impl HostObject for UINavigationItemHostObject {}

fn item_did_change(env: &mut Environment, item: id) {
    let bar = env
        .objc
        .borrow::<UINavigationItemHostObject>(item)
        .navigation_bar;
    if bar != nil {
        () = msg![env; bar layoutSubviews];
    }
}

fn button_items(env: &mut Environment, item: id, left: bool) -> Vec<id> {
    let host = env.objc.borrow::<UINavigationItemHostObject>(item);
    let (array, single) = if left {
        (host.left_items, host.left_button)
    } else {
        (host.right_items, host.right_button)
    };
    if array != nil {
        let count: u32 = msg![env; array count];
        (0..count)
            .map(|index| msg![env; array objectAtIndex:index])
            .collect()
    } else if single != nil {
        vec![single]
    } else {
        Vec::new()
    }
}

fn layout_buttons(
    env: &mut Environment,
    bar: id,
    buttons: Vec<id>,
    left: bool,
    bounds: CGRect,
) -> f32 {
    let mut edge = if left {
        bounds.origin.x + 5.0
    } else {
        bounds.origin.x + bounds.size.width - 5.0
    };
    let mut height = (bounds.size.height - 8.0).max(0.0);
    if legacy::enabled(env) { height = height.min(30.0); }
    for button in buttons {
        let fitting = CGSize {
            width: bounds.size.width,
            height,
        };
        let size: CGSize = msg![env; button sizeThatFits:fitting];
        let width = size.width.min((bounds.size.width - 10.0).max(0.0));
        let x = if left { edge } else { edge - width };
        let frame = CGRect {
            origin: CGPoint {
                x,
                y: bounds.origin.y + (bounds.size.height - height) * 0.5,
            },
            size: CGSize { width, height },
        };
        () = msg![env; button setFrame:frame];
        () = msg![env; button layoutSubviews];
        () = msg![env; bar addSubview:button];
        env.objc
            .borrow_mut::<UINavigationBarHostObject>(bar)
            .displayed_views
            .push(button);
        edge = if left { x + width + 5.0 } else { x - 5.0 };
    }
    edge
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UINavigationBar: UIView

+ (id)appearance {
    crate::frameworks::uikit::ui_appearance::proxy(env, this)
}


+ (id)allocWithZone:(NSZonePtr)_zone {
    let items = msg_class![env; NSMutableArray new];
    let host_object = Box::new(UINavigationBarHostObject {
        superclass: Default::default(),
        delegate: nil,
        bar_style: UIBarStyleDefault,
        // Legacy UIKit (iOS <= 6) defaults to an opaque navigation bar.
        translucent: false,
        tint_color: nil,
        bar_tint_color: nil,
        title_text_attributes: nil,
        items,
        shadow_image: nil,
        background_images: HashMap::new(),
        background_view: nil,
        title_adjustments: HashMap::new(),
        title_label: nil,
        prompt_label: nil,
        back_button: nil,
        displayed_views: Vec::new(),
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)init {
    // Run UIView's initializer so the backing layer and view state are set up.
    let this: id = msg_super![env; this init];
    let color: id = msg_class![env; UIColor darkGrayColor];
    () = msg![env; this setBackgroundColor:color];
    this
}

- (id)initWithFrame:(CGRect)frame {
    msg_super![env; this initWithFrame:frame]
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    let key = get_static_str(env, "UIBarStyle");
    let style: NSInteger = msg![env; coder decodeIntegerForKey:key];
    () = msg![env; this setBarStyle:style];
    let key = get_static_str(env, "UITranslucent");
    let has: bool = msg![env; coder containsValueForKey:key];
    if has {
        let value: bool = msg![env; coder decodeBoolForKey:key];
        () = msg![env; this setTranslucent:value];
    }
    let key = get_static_str(env, "UITintColor");
    let tint: id = msg![env; coder decodeObjectForKey:key];
    if tint != nil { () = msg![env; this setTintColor:tint]; }
    let key = get_static_str(env, "UIItems");
    let items: id = msg![env; coder decodeObjectForKey:key];
    if items != nil { () = msg![env; this setItems:items]; }
    () = msg![env; this layoutSubviews];
    this
}

- (())dealloc {
    let host = env.objc.borrow::<UINavigationBarHostObject>(this);
    let images = host.background_images.values().copied().collect::<Vec<_>>();
    let (
        tint_color,
        bar_tint_color,
        title_attrs,
        items,
        shadow,
        bg,
        title_label,
        prompt_label,
        back_button,
    ) = (
        host.tint_color,
        host.bar_tint_color,
        host.title_text_attributes,
        host.items,
        host.shadow_image,
        host.background_view,
        host.title_label,
        host.prompt_label,
        host.back_button,
    );
    let count: u32 = msg![env; items count];
    for index in 0..count {
        let item: id = msg![env; items objectAtIndex:index];
        let host = env.objc.borrow_mut::<UINavigationItemHostObject>(item);
        if host.navigation_bar == this { host.navigation_bar = nil; }
    }
    release(env, tint_color);
    release(env, bar_tint_color);
    release(env, title_attrs);
    release(env, items);
    release(env, shadow);
    release(env, bg);
    for image in images { release(env, image); }
    release(env, title_label);
    release(env, prompt_label);
    release(env, back_button);
    // delegate is weak — no release
    () = msg_super![env; this dealloc];
}

// MARK: - Delegate

- (id)delegate {
    env.objc.borrow::<UINavigationBarHostObject>(this).delegate
}

- (())setDelegate:(id)delegate {
    // Weak reference — no retain.
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).delegate = delegate;
}

// MARK: - Style

- (UIBarStyle)barStyle {
    env.objc.borrow::<UINavigationBarHostObject>(this).bar_style
}

- (())setBarStyle:(UIBarStyle)style {
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).bar_style = style;
    let color: id = if style == UIBarStyleDefault {
        msg_class![env; UIColor colorWithRed:0.35f32 green:0.47f32 blue:0.62f32 alpha:1.0f32]
    } else {
        msg_class![env; UIColor blackColor]
    };
    () = msg![env; this setBackgroundColor:color];
}

- (bool)isTranslucent {
    env.objc.borrow::<UINavigationBarHostObject>(this).translucent
}

- (())setTranslucent:(bool)value {
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).translucent = value;
}

// MARK: - Colors

- (id)tintColor {
    env.objc.borrow::<UINavigationBarHostObject>(this).tint_color
}

- (())setTintColor:(id)color {
    let old = env.objc.borrow::<UINavigationBarHostObject>(this).tint_color;
    release(env, old);
    retain(env, color);
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).tint_color = color;
}

- (id)barTintColor {
    env.objc.borrow::<UINavigationBarHostObject>(this).bar_tint_color
}

- (())setBarTintColor:(id)color {
    let old = env.objc.borrow::<UINavigationBarHostObject>(this).bar_tint_color;
    release(env, old);
    retain(env, color);
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).bar_tint_color = color;
}

// MARK: - Title attributes

- (id)titleTextAttributes {
    env.objc.borrow::<UINavigationBarHostObject>(this).title_text_attributes
}

- (())setTitleTextAttributes:(id)attrs {
    let old = env.objc.borrow::<UINavigationBarHostObject>(this).title_text_attributes;
    release(env, old);
    retain(env, attrs);
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).title_text_attributes = attrs;
    () = msg![env; this setNeedsLayout];
}

// MARK: - Background / shadow images

- (id)shadowImage {
    env.objc.borrow::<UINavigationBarHostObject>(this).shadow_image
}

- (())setShadowImage:(id)image {
    let old = env.objc.borrow::<UINavigationBarHostObject>(this).shadow_image;
    release(env, old);
    retain(env, image);
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).shadow_image = image;
}

- (id)backgroundImageForBarMetrics:(NSInteger)metrics {
    env.objc.borrow::<UINavigationBarHostObject>(this).background_images
        .get(&metrics).copied().unwrap_or(nil)
}

- (())setBackgroundImage:(id)image forBarMetrics:(NSInteger)metrics {
    retain(env, image);
    let host = env.objc.borrow_mut::<UINavigationBarHostObject>(this);
    let old = host.background_images.insert(metrics, image).unwrap_or(nil);
    release(env, old);
    () = msg![env; this setNeedsLayout];
}

- (f32)titleVerticalPositionAdjustmentForBarMetrics:(NSInteger)metrics {
    env.objc.borrow::<UINavigationBarHostObject>(this).title_adjustments
        .get(&metrics).copied().unwrap_or(0.0)
}

- (())setTitleVerticalPositionAdjustment:(f32)offset forBarMetrics:(NSInteger)metrics {
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).title_adjustments.insert(metrics, offset);
    () = msg![env; this setNeedsLayout];
}

- (())setBackgroundImage:(id)image
         forBarPosition:(NSInteger)_position
             barMetrics:(NSInteger)_metrics {
    () = msg![env; this setBackgroundImage:image forBarMetrics:_metrics];
}

// MARK: - Items stack

- (id)items {
    env.objc.borrow::<UINavigationBarHostObject>(this).items
}

- (())setItems:(id)items { // NSArray*
    let old_items = env.objc.borrow::<UINavigationBarHostObject>(this).items;
    let new_items: id = msg_class![env; NSMutableArray alloc];
    let new_items: id = msg![env; new_items initWithArray:items];
    let old_count: u32 = msg![env; old_items count];
    for index in 0..old_count {
        let item: id = msg![env; old_items objectAtIndex:index];
        let host = env.objc.borrow_mut::<UINavigationItemHostObject>(item);
        if host.navigation_bar == this { host.navigation_bar = nil; }
    }
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).items = new_items;
    let count: u32 = msg![env; new_items count];
    for index in 0..count {
        let item: id = msg![env; new_items objectAtIndex:index];
        env.objc.borrow_mut::<UINavigationItemHostObject>(item).navigation_bar = this;
    }
    // Remove the old displayed subviews while their items are still alive.
    () = msg![env; this layoutSubviews];
    release(env, old_items);
}

- (())setItems:(id)items animated:(bool)_animated {
    () = msg![env; this setItems:items];
}

- (id)topItem {
    let items = env.objc.borrow::<UINavigationBarHostObject>(this).items;
    let count: u32 = msg![env; items count];
    if count == 0 { return nil; }
    msg![env; items objectAtIndex:(count - 1)]
}

- (id)backItem {
    let items = env.objc.borrow::<UINavigationBarHostObject>(this).items;
    let count: u32 = msg![env; items count];
    if count < 2 { return nil; }
    msg![env; items objectAtIndex:(count - 2)]
}

- (())pushNavigationItem:(id)item animated:(bool)_animated {
    let delegate = env.objc.borrow::<UINavigationBarHostObject>(this).delegate;
    // Ask delegate if we should push.
    if delegate != nil {
        let sel = env.objc.register_host_selector(
            "navigationBar:shouldPushItem:".to_string(), &mut env.mem,
        );
        let responds: bool = msg![env; delegate respondsToSelector:sel];
        if responds {
            let should: bool = msg![env; delegate navigationBar:this shouldPushItem:item];
            if !should { return; }
        }
    }
    let items = env.objc.borrow::<UINavigationBarHostObject>(this).items;
    () = msg![env; items addObject:item];
    env.objc.borrow_mut::<UINavigationItemHostObject>(item).navigation_bar = this;
    () = msg![env; this layoutSubviews];

    if delegate != nil {
        let sel = env.objc.register_host_selector(
            "navigationBar:didPushItem:".to_string(), &mut env.mem,
        );
        let responds: bool = msg![env; delegate respondsToSelector:sel];
        if responds {
            () = msg![env; delegate navigationBar:this didPushItem:item];
        }
    }
}

- (id)popNavigationItemAnimated:(bool)_animated {
    let items = env.objc.borrow::<UINavigationBarHostObject>(this).items;
    let count: u32 = msg![env; items count];
    if count == 0 { return nil; }

    let top: id = msg![env; items objectAtIndex:(count - 1)];

    let delegate = env.objc.borrow::<UINavigationBarHostObject>(this).delegate;
    if delegate != nil {
        let sel = env.objc.register_host_selector(
            "navigationBar:shouldPopItem:".to_string(), &mut env.mem,
        );
        let responds: bool = msg![env; delegate respondsToSelector:sel];
        if responds {
            let should: bool = msg![env; delegate navigationBar:this shouldPopItem:top];
            if !should { return nil; }
        }
    }

    retain(env, top);
    env.objc.borrow_mut::<UINavigationItemHostObject>(top).navigation_bar = nil;
    () = msg![env; items removeLastObject];
    () = msg![env; this layoutSubviews];

    if delegate != nil {
        let sel = env.objc.register_host_selector(
            "navigationBar:didPopItem:".to_string(), &mut env.mem,
        );
        let responds: bool = msg![env; delegate respondsToSelector:sel];
        if responds {
            () = msg![env; delegate navigationBar:this didPopItem:top];
        }
    }
    crate::objc::autorelease(env, top)
}

// MARK: - Size

- (CGSize)sizeThatFits:(CGSize)size {
    // The legacy iPhone bar is compact in landscape; iPad uses 44 points.
    let ipad = env.options.device_family.is_some_and(|family| family.is_ipad());
    let bar_height = if size.width > size.height && !ipad { 32.0 } else { 44.0 };
    let top: id = msg![env; this topItem];
    let prompt: id = msg![env; top prompt];
    let prompt_height = if prompt != nil { 30.0 } else { 0.0 };
    CGSize { width: size.width, height: bar_height + prompt_height }
}

- (())layoutSubviews {
    // A bar displays the top item's title/buttons and the preceding item's
    // back button, as specified by Apple's legacy navigation controller guide.
    // https://developer.apple.com/library/archive/documentation/WindowsViews/Conceptual/ViewControllerPGforiOSLegacy/NavigationControllers/NavigationControllers.html
    let old_views = std::mem::take(&mut env.objc.borrow_mut::<UINavigationBarHostObject>(this).displayed_views);
    for view in old_views {
        () = msg![env; view removeFromSuperview];
    }
    let bounds: CGRect = msg![env; this bounds];
    let metrics = i32::from(bounds.size.height <= 32.0);
    let host = env.objc.borrow::<UINavigationBarHostObject>(this);
    let image = host.background_images.get(&metrics)
        .or_else(|| host.background_images.get(&0)).copied().unwrap_or(nil);
    let mut background = host.background_view;
    if image != nil {
        if background == nil {
            background = msg_class![env; UIImageView new];
            env.objc.borrow_mut::<UINavigationBarHostObject>(this).background_view = background;
            () = msg![env; this insertSubview:background atIndex:0i32];
        }
        () = msg![env; background setHidden:false];
        () = msg![env; background setImage:image];
        () = msg![env; background setFrame:bounds];
    } else {
        () = msg![env; background setHidden:true];
        let host = env.objc.borrow::<UINavigationBarHostObject>(this);
        if legacy::enabled(env) && host.bar_style == UIBarStyleDefault && host.bar_tint_color == nil {
            legacy::paint(env, this, Surface::Bar);
        }
    }
    let top: id = msg![env; this topItem];
    if top == nil { return; }
    // A prompt occupies its own 30-point row above the bar's content.
    let prompt: id = msg![env; top prompt];
    let prompt_height = if prompt != nil { 30.0 } else { 0.0 };
    let content = CGRect {
        origin: CGPoint { x: bounds.origin.x, y: bounds.origin.y + prompt_height },
        size: CGSize {
            width: bounds.size.width,
            height: (bounds.size.height - prompt_height).max(0.0),
        },
    };
    let mut left = button_items(env, top, true);
    let back: id = msg![env; this backItem];
    let hides_back: bool = msg![env; top hidesBackButton];
    if left.is_empty() && back != nil && !hides_back {
        let custom_back: id = msg![env; back backBarButtonItem];
        let mut title: id = if custom_back != nil { msg![env; custom_back title] } else { msg![env; back title] };
        if title == nil { title = get_static_str(env, "Back"); }
        let mut button = env.objc.borrow::<UINavigationBarHostObject>(this).back_button;
        if button == nil {
            let action = env.objc.register_host_selector("touchHLEBackButtonPressed".to_owned(), &mut env.mem);
            button = msg_class![env; UIBarButtonItem alloc];
            button = msg![env; button initWithTitle:title style:0i32 target:nil action:action];
            crate::frameworks::uikit::ui_view::ui_control::ui_bar_button_item::mark_back(env, button);
            // UIControl keeps its targets weak. Avoid a bar/item retain cycle
            // in the emulator's existing UIBarButtonItem implementation.
            () = msg![env; button addTarget:this action:action forControlEvents:(1u32 << 6)];
            env.objc.borrow_mut::<UINavigationBarHostObject>(this).back_button = button;
        } else {
            () = msg![env; button setTitle:title];
        }
        left.push(button);
    }
    let right = button_items(env, top, false);
    let left_edge = layout_buttons(env, this, left, true, content);
    let right_edge = layout_buttons(env, this, right, false, content);
    let custom_title: id = msg![env; top titleView];
    let title_view = if custom_title != nil {
        custom_title
    } else {
        let mut label = env.objc.borrow::<UINavigationBarHostObject>(this).title_label;
        if label == nil {
            label = msg_class![env; UILabel new];
            let size = if legacy::enabled(env) {
                legacy::shadow(env, label, false);
                20.0f32
            } else { 17.0f32 };
            let font: id = msg_class![env; UIFont boldSystemFontOfSize:size];
            let color: id = msg_class![env; UIColor whiteColor];
            let clear: id = msg_class![env; UIColor clearColor];
            () = msg![env; label setFont:font];
            () = msg![env; label setTextColor:color];
            () = msg![env; label setBackgroundColor:clear];
            () = msg![env; label setTextAlignment:1i32];
            env.objc.borrow_mut::<UINavigationBarHostObject>(this).title_label = label;
        }
        let title: id = msg![env; top title];
        () = msg![env; label setText:title];
        let attrs = env.objc.borrow::<UINavigationBarHostObject>(this).title_text_attributes;
        let (font, color) = super::ui_appearance::title_font_and_color(env, attrs);
        // The bar is lower in a landscape interface, and so is its title.
        let default_size = match legacy::enabled(env) {
            true if bounds.size.height < 40.0 => 16.0f32,
            true => 20.0,
            false => 17.0,
        };
        let font = if font == nil { msg_class![env; UIFont boldSystemFontOfSize:default_size] } else { font };
        let color = if color == nil { msg_class![env; UIColor whiteColor] } else { color };
        () = msg![env; label setFont:font];
        () = msg![env; label setTextColor:color];
        label
    };
    let margin = (left_edge - content.origin.x)
        .max(content.origin.x + content.size.width - right_edge);
    let y_adjustment: f32 = msg![env; this titleVerticalPositionAdjustmentForBarMetrics:metrics];
    let frame = CGRect {
        origin: CGPoint { x: content.origin.x + margin, y: content.origin.y + y_adjustment },
        size: CGSize { width: (content.size.width - margin * 2.0).max(0.0), height: content.size.height },
    };
    () = msg![env; title_view setFrame:frame];
    () = msg![env; this addSubview:title_view];
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).displayed_views.push(title_view);
    if prompt_height > 0.0 {
        let mut label = env.objc.borrow::<UINavigationBarHostObject>(this).prompt_label;
        if label == nil {
            label = msg_class![env; UILabel new];
            let font: id = msg_class![env; UIFont systemFontOfSize:12.0f32];
            let color: id = msg_class![env; UIColor whiteColor];
            let clear: id = msg_class![env; UIColor clearColor];
            () = msg![env; label setFont:font];
            () = msg![env; label setTextColor:color];
            () = msg![env; label setBackgroundColor:clear];
            () = msg![env; label setTextAlignment:1i32];
            env.objc.borrow_mut::<UINavigationBarHostObject>(this).prompt_label = label;
        }
        () = msg![env; label setText:prompt];
        () = msg![env; label setFrame:(CGRect {
            origin: bounds.origin,
            size: CGSize { width: bounds.size.width, height: prompt_height },
        })];
        () = msg![env; this addSubview:label];
        env.objc.borrow_mut::<UINavigationBarHostObject>(this).displayed_views.push(label);
    }
}

- (())touchHLEBackButtonPressed {
    let _: id = msg![env; this popNavigationItemAnimated:true];
}

@end

@implementation UINavigationItem: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UINavigationItemHostObject {
        title: nil,
        title_view: nil,
        prompt: nil,
        back_button: nil,
        left_button: nil,
        right_button: nil,
        left_items: nil,
        right_items: nil,
        hides_back_button: false,
        left_items_supplemented: false,
        navigation_bar: nil,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithTitle:(id)title {
    retain(env, title);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).title = title;
    this
}

- (id)init {
    this
}

// --- ДОБАВЛЕНО: Поддержка загрузки из NIB-файла ---
- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this init];
    // Archived navigation metadata must supply the same title and controls
    // as programmatic items. The bar's back-reference is weak, not owned.
    // https://developer.apple.com/documentation/uikit/uinavigationitem
    for (key, setter) in [
        ("UITitle", "setTitle:"), ("UIPrompt", "setPrompt:"),
        ("UITitleView", "setTitleView:"),
        ("UIBackBarButtonItem", "setBackBarButtonItem:"),
        ("UILeftBarButtonItem", "setLeftBarButtonItem:"),
        ("UIRightBarButtonItem", "setRightBarButtonItem:"),
    ] {
        let key = get_static_str(env, key);
        let value: id = msg![env; coder decodeObjectForKey:key];
        if value != nil {
            let selector = env.objc.lookup_selector(setter).unwrap();
            let _: () = crate::objc::msg_send_no_type_checking(env, (this, selector, value));
        }
    }
    let key = get_static_str(env, "UIHidesBackButton");
    let hidden: bool = msg![env; coder decodeBoolForKey:key];
    () = msg![env; this setHidesBackButton:hidden];
    this
}
// --------------------------------------------------

- (())dealloc {
    let host = env.objc.borrow::<UINavigationItemHostObject>(this);
    let (title, title_view, prompt, back, left, right, left_items, right_items) = (
        host.title, host.title_view, host.prompt,
        host.back_button, host.left_button, host.right_button,
        host.left_items, host.right_items,
    );
    release(env, title);
    release(env, title_view);
    release(env, prompt);
    release(env, back);
    release(env, left);
    release(env, right);
    release(env, left_items);
    release(env, right_items);
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)title {
    env.objc.borrow::<UINavigationItemHostObject>(this).title
}

- (())setTitle:(id)title {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).title;
    retain(env, title);
    release(env, old);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).title = title;
    item_did_change(env, this);
}

- (id)titleView {
    env.objc.borrow::<UINavigationItemHostObject>(this).title_view
}

- (())setTitleView:(id)view {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).title_view;
    release(env, old);
    retain(env, view);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).title_view = view;
    item_did_change(env, this);
}

- (id)prompt {
    env.objc.borrow::<UINavigationItemHostObject>(this).prompt
}

- (())setPrompt:(id)prompt {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).prompt;
    release(env, old);
    retain(env, prompt);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).prompt = prompt;
    item_did_change(env, this);
}

- (id)backBarButtonItem {
    env.objc.borrow::<UINavigationItemHostObject>(this).back_button
}

- (())setBackBarButtonItem:(id)item {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).back_button;
    release(env, old);
    retain(env, item);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).back_button = item;
    item_did_change(env, this);
}

- (id)leftBarButtonItem {
    env.objc.borrow::<UINavigationItemHostObject>(this).left_button
}

- (())setLeftBarButtonItem:(id)item {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).left_button;
    retain(env, item);
    release(env, old);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).left_button = item;
    item_did_change(env, this);
}

- (())setLeftBarButtonItem:(id)item animated:(bool)_animated {
    () = msg![env; this setLeftBarButtonItem:item];
}

- (id)rightBarButtonItem {
    env.objc.borrow::<UINavigationItemHostObject>(this).right_button
}

- (())setRightBarButtonItem:(id)item {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).right_button;
    retain(env, item);
    release(env, old);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).right_button = item;
    item_did_change(env, this);
}

- (())setRightBarButtonItem:(id)item animated:(bool)_animated {
    () = msg![env; this setRightBarButtonItem:item];
}

- (id)leftBarButtonItems {
    env.objc.borrow::<UINavigationItemHostObject>(this).left_items
}

- (())setLeftBarButtonItems:(id)items {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).left_items;
    release(env, old);
    retain(env, items);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).left_items = items;
    // Sync single-item accessor to first element.
    if items != nil {
        let count: u32 = msg![env; items count];
        let first: id = if count > 0 { msg![env; items objectAtIndex:0u32] } else { nil };
        () = msg![env; this setLeftBarButtonItem:first];
    }
}

- (id)rightBarButtonItems {
    env.objc.borrow::<UINavigationItemHostObject>(this).right_items
}

- (())setRightBarButtonItems:(id)items {
    let old = env.objc.borrow::<UINavigationItemHostObject>(this).right_items;
    release(env, old);
    retain(env, items);
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).right_items = items;
    if items != nil {
        let count: u32 = msg![env; items count];
        let first: id = if count > 0 { msg![env; items objectAtIndex:0u32] } else { nil };
        () = msg![env; this setRightBarButtonItem:first];
    }
}

- (bool)hidesBackButton {
    env.objc.borrow::<UINavigationItemHostObject>(this).hides_back_button
}

- (())setHidesBackButton:(bool)value {
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).hides_back_button = value;
    item_did_change(env, this);
}

- (())setHidesBackButton:(bool)value animated:(bool)_animated {
    () = msg![env; this setHidesBackButton:value];
}

- (bool)leftItemsSupplementBackButton {
    env.objc.borrow::<UINavigationItemHostObject>(this).left_items_supplemented
}

- (())setLeftItemsSupplementBackButton:(bool)value {
    env.objc.borrow_mut::<UINavigationItemHostObject>(this).left_items_supplemented = value;
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::Environment;

    fn label_texts(env: &mut Environment, bar: id) -> Vec<String> {
        let subviews: id = msg![env; bar subviews];
        let count: u32 = msg![env; subviews count];
        let mut texts = Vec::new();
        for i in 0..count {
            let view: id = msg![env; subviews objectAtIndex:i];
            let class: id = msg_class![env; UILabel class];
            if msg![env; view isKindOfClass:class] {
                let text: id = msg![env; view text];
                if text != nil {
                    texts.push(
                        crate::frameworks::foundation::ns_string::to_rust_string(env, text)
                            .into_owned(),
                    );
                }
            }
        }
        texts
    }

    #[test]
    fn item_title_changes_reach_the_bar() {
        let mut environment = crate::environment::touch_test_environment();
        let env = &mut environment;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let bar: id = msg_class![env; UINavigationBar alloc];
        let frame = CGRect {
            origin: CGPoint::default(),
            size: CGSize {
                width: 320.0,
                height: 44.0,
            },
        };
        let bar: id = msg![env; bar initWithFrame:frame];
        let item: id = msg_class![env; UINavigationItem new];
        let title = get_static_str(env, "Settings");
        () = msg![env; item setTitle:title];
        let items: id = msg_class![env; NSArray arrayWithObject:item];
        () = msg![env; bar setItems:items];
        assert_eq!(label_texts(env, bar), vec!["Settings".to_string()]);

        // A title set after the bar has laid out must still reach the screen.
        let later = get_static_str(env, "Advanced");
        () = msg![env; item setTitle:later];
        assert_eq!(label_texts(env, bar), vec!["Advanced".to_string()]);

        release(env, pool);
    }
    #[test]
    fn prompt_gets_its_own_row() {
        let mut environment = crate::environment::touch_test_environment();
        let env = &mut environment;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let bar: id = msg_class![env; UINavigationBar alloc];
        let frame = CGRect {
            origin: CGPoint::default(),
            size: CGSize {
                width: 320.0,
                height: 44.0,
            },
        };
        let bar: id = msg![env; bar initWithFrame:frame];
        let item: id = msg_class![env; UINavigationItem new];
        let title = get_static_str(env, "Settings");
        () = msg![env; item setTitle:title];
        let items: id = msg_class![env; NSArray arrayWithObject:item];
        () = msg![env; bar setItems:items];
        let portrait = CGSize {
            width: 320.0,
            height: 480.0,
        };
        let fitting: CGSize = msg![env; bar sizeThatFits:portrait];
        let height = fitting.height;
        assert_eq!(height, 44.0);
        // A prompt gets its own 30-point row, as on iOS <= 6.
        let prompt = get_static_str(env, "Choose a network");
        () = msg![env; item setPrompt:prompt];
        let texts = label_texts(env, bar);
        assert!(texts.contains(&"Choose a network".to_string()));
        let fitting: CGSize = msg![env; bar sizeThatFits:portrait];
        let height = fitting.height;
        assert_eq!(height, 74.0);
        release(env, pool);
    }
}
