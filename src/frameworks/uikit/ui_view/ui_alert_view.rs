/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIAlertView` — presents non-blocking alert panels in the emulated UI,
//! matching UIKit's asynchronous `-show` semantics.
//!
//! Apple documentation:
//! * https://developer.apple.com/documentation/uikit/uialertview
//! * https://developer.apple.com/documentation/uikit/uialertviewdelegate

use crate::frameworks::core_graphics::cg_affine_transform::{
    CGAffineTransform, CGAffineTransformIdentity,
};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::{ns_string, NSInteger, NSUInteger};
use crate::frameworks::uikit::ui_font::{UITextAlignmentCenter, UILineBreakModeWordWrap};
use super::ui_control::{UIControlEventTouchUpInside, UIControlStateNormal};
use crate::objc::{
    id, msg, msg_class, msg_super, nil, objc_classes, release, retain, Class, ClassExports,
    HostObject, NSZonePtr,
};

pub type UIAlertViewStyle = NSInteger;
pub const UIAlertViewStyleDefault: UIAlertViewStyle = 0;
pub const UIAlertViewStyleSecureTextInput: UIAlertViewStyle = 1;
pub const UIAlertViewStylePlainTextInput: UIAlertViewStyle = 2;
pub const UIAlertViewStyleLoginAndPasswordInput: UIAlertViewStyle = 3;

#[derive(Default)]
pub struct UIAlertViewHostObject {
    title: id,
    message: id,
    delegate: id,
    button_titles: id,
    cancel_button_index: NSInteger,
    visible: bool,
    alert_view_style: UIAlertViewStyle,
    tag: NSInteger,
    /// Views the app added with `-addSubview:`. Real `UIAlertView` is a
    /// `UIView`, so apps that need text input add their own `UITextField`
    /// (usually on top of a placeholder `@"\n\n"` message) — the classic
    /// pre-iOS 5 way of asking for a name.
    subviews: Vec<id>,
    /// The view among [Self::subviews] that input should be routed to.
    text_field: id,
    /// Host-rendered panel shown while the alert is visible.
    panel: id,
    /// True while the visible alert is retained by the host, balancing the
    /// retain taken in `-show` until dismissal.
    retained_by_host: bool,
    /// `-isHidden` / `-setHidden:`. The alert is not a real view, so this is
    /// only stored, and forwarded to the host panel when one exists.
    hidden: bool,
    /// `-alpha` / `-setAlpha:`, clamped to 0.0..=1.0 like `UIView`.
    alpha: CGFloat,
}
impl HostObject for UIAlertViewHostObject {}

#[derive(Default)]
pub struct State {
    /// The alert whose text field is currently the first responder, if any.
    pub active_text_alert: Option<id>,
    panels: Vec<id>,
    #[cfg(target_os = "android")]
    native: Option<NativeAlert>,
}

/// Builds a host-rendered alert panel and adds it to the app's key window.
///
/// Real iOS presents alerts asynchronously: `-show` returns immediately and
/// the app's run loop keeps running while the alert is visible. A native SDL
/// message box blocks the guest thread and nests delegate callbacks inside
/// `-show`, which froze games such as Epic Island after dismissing an alert.
/// Using real UIKit views keeps the guest responsive and delivers button
/// taps through the normal touch path.
pub(crate) fn present_alert_panel(
    env: &mut crate::Environment,
    target: id,
    button_selector: &str,
    title: &str,
    message: &str,
    buttons: &[String],
    text_field: id,
    hidden: bool,
    alpha: CGFloat,
) -> Option<id> {
    // Prefer the key window, but fall back to the topmost visible window: many
    // games (Heavy Mach 2 included) build their window from a NIB without
    // ever sending it `-makeKeyAndVisible`.
    let alert_window = env
        .framework_state
        .uikit
        .ui_view
        .ui_window
        .key_window
        .or_else(|| {
            env.framework_state
                .uikit
                .ui_view
                .ui_window
                .windows
                .last()
                .copied()
        });

    let window = alert_window.filter(|_| env.window.is_some())?;
    let window_bounds: CGRect = msg![env; window bounds];
    let button_titles: Vec<String> = if buttons.is_empty() {
        vec!["OK".to_string()]
    } else {
        buttons.to_vec()
    };
    let has_title = !title.trim().is_empty();
    let has_message = !message.trim().is_empty();
    let has_text_field = text_field != nil;
    let content_height = if has_text_field {
        132.0
    } else if has_message {
        120.0
    } else {
        52.0
    };
    let button_count = button_titles.len();
    let columns = if button_count == 2 { 2 } else { 1 };
    let button_rows = button_count.div_ceil(columns);
    let short_side = window_bounds.size.width.min(window_bounds.size.height);
    let panel_width = (short_side - 32.0).clamp(180.0, 280.0);
    let panel_height = content_height + button_rows as CGFloat * 40.0;
    let panel_rect = CGRect {
        origin: CGPoint {
            x: ((window_bounds.size.width - panel_width) / 2.0).max(0.0),
            y: ((window_bounds.size.height - panel_height) / 2.0).max(0.0),
        },
        size: CGSize {
            width: panel_width,
            height: panel_height,
        },
    };

    let panel: id = msg_class![env; UIView alloc];
    let panel: id = msg![env; panel initWithFrame:panel_rect];
    let panel_color: id = msg_class![env; UIColor colorWithRed:0.12f32 green:0.19f32 blue:0.31f32 alpha:0.98f32];
    let _: () = msg![env; panel setBackgroundColor:panel_color];
    let border: id = msg_class![env; UIColor colorWithRed:0.60f32 green:0.70f32 blue:0.83f32 alpha:1.0f32];
    let border: crate::frameworks::core_graphics::cg_color::CGColorRef = msg![env; border CGColor];
    let layer: id = msg![env; panel layer];
    () = msg![env; layer setCornerRadius:12.0f32];
    () = msg![env; layer setBorderWidth:1.0f32];
    () = msg![env; layer setBorderColor:border];

    let inner_width = panel_width - 24.0;
    if has_title {
        add_alert_label(
            env,
            panel,
            title,
            CGRect {
                origin: CGPoint { x: 12.0, y: 10.0 },
                size: CGSize { width: inner_width, height: 22.0 },
            },
            16.0,
            true,
            false,
        );
    }
    if has_message {
        let message_y = if has_title || has_text_field { 36.0 } else { 10.0 };
        let message_height = if has_text_field {
            42.0
        } else {
            (content_height - message_y - 10.0).max(24.0)
        };
        add_alert_label(
            env,
            panel,
            message,
            CGRect {
                origin: CGPoint {
                    x: 12.0,
                    y: message_y,
                },
                size: CGSize {
                    width: inner_width,
                    height: message_height,
                },
            },
            13.0,
            false,
            true,
        );
    }

    if has_text_field {
        // Keep the app's own text field, but place it inside the panel: apps
        // position it relative to the real alert, whose geometry we do not
        // reproduce.
        let field_frame: CGRect = msg![env; text_field frame];
        let field_height = if field_frame.size.height > 8.0 {
            field_frame.size.height
        } else {
            28.0
        };
        let field_rect = CGRect {
            origin: CGPoint {
                x: 12.0,
                y: content_height - field_height - 14.0,
            },
            size: CGSize {
                width: inner_width,
                height: field_height,
            },
        };
        let _: () = msg![env; text_field setFrame:field_rect];
        // `UIView::setFrame:` only forwards `-layoutSubviews` to a subview
        // whose size changed, so a text field whose label started at zero size
        // would keep an empty label frame (and therefore draw no text).
        let _: () = msg![env; text_field layoutSubviews];
        let _: () = msg![env; panel addSubview:text_field];
    }

    let action = env
        .objc
        .register_host_selector(button_selector.to_string(), &mut env.mem);
    let button_width =
        (inner_width - 8.0 * (columns - 1) as CGFloat) / columns as CGFloat;
    let background: id = msg_class![env; UIColor colorWithRed:0.29f32 green:0.40f32 blue:0.56f32 alpha:1.0f32];
    let white: id = msg_class![env; UIColor whiteColor];
    for (index, title) in button_titles.iter().enumerate() {
        let button_frame = CGRect {
            origin: CGPoint {
                x: 12.0 + (index % columns) as CGFloat * (button_width + 8.0),
                y: content_height + (index / columns) as CGFloat * 40.0,
            },
            size: CGSize { width: button_width, height: 32.0 },
        };
        let button: id = msg_class![env; UIButton alloc];
        let button: id = msg![env; button initWithFrame:button_frame];
        let title_id = ns_string::from_rust_string(env, title.clone());
        () = msg![env; button setTitle:title_id forState:UIControlStateNormal];
        release(env, title_id);
        () = msg![env; button setTitleColor:white forState:UIControlStateNormal];
        () = msg![env; button setBackgroundColor:background];
        let layer: id = msg![env; button layer];
        () = msg![env; layer setCornerRadius:6.0f32];
        let button_index = index as NSInteger;
        () = msg![env; button setTag:button_index];
        () = msg![env; button addTarget:target action:action
                               forControlEvents:UIControlEventTouchUpInside];
        () = msg![env; panel addSubview:button];
        release(env, button);
    }

    // Apply any hidden/alpha the app set before `-show`.
    let _: () = msg![env; panel setHidden:hidden];
    let _: () = msg![env; panel setAlpha:alpha];

    let _: () = msg![env; window addSubview:panel];
    env.framework_state.uikit.ui_alert_view.panels.push(panel);
    layout_alert_panels(env);
    crate::frameworks::core_animation::request_recomposite(env);
    log!(
        "Alert panel: showing {:?} with {} button(s) on window {:?}",
        target,
        button_titles.len(),
        window
    );
    Some(panel)
}

/// Keep alert drawing and hit testing in the compositor's canvas.
pub(crate) fn layout_alert_panels(env: &mut crate::Environment) {
    if env.framework_state.uikit.ui_alert_view.panels.is_empty() {
        return;
    }
    let panels = env.framework_state.uikit.ui_alert_view.panels.clone();
    let rotation = env.window().alert_canvas_angle();
    let landscape_readback = env.window().is_landscape_readback();
    let transform = if rotation == 0.0 {
        CGAffineTransformIdentity
    } else {
        CGAffineTransform::make_rotation(rotation)
    };
    for panel in panels {
        let window: id = msg![env; panel superview];
        if window == nil {
            continue;
        }
        let bounds: CGRect = msg![env; window bounds];
        let center = alert_panel_center(bounds, landscape_readback);
        let old_center: CGPoint = msg![env; panel center];
        let old_transform: CGAffineTransform = msg![env; panel transform];
        if old_center != center {
            () = msg![env; panel setCenter:center];
        }
        if old_transform != transform {
            () = msg![env; panel setTransform:transform];
        }
    }
}

fn alert_panel_center(bounds: CGRect, landscape_readback: bool) -> CGPoint {
    let CGSize { mut width, mut height } = bounds.size;
    if landscape_readback && width < height {
        std::mem::swap(&mut width, &mut height);
    }
    CGPoint {
        x: bounds.origin.x + width / 2.0,
        y: bounds.origin.y + height / 2.0,
    }
}

/// Removes a host alert panel from its window and releases it.
pub(crate) fn remove_alert_panel(env: &mut crate::Environment, panel: id) {
    if panel == nil {
        return;
    }
    env.framework_state.uikit.ui_alert_view.panels.retain(|&view| view != panel);
    let _: () = msg![env; panel removeFromSuperview];
    // Clear the last composited frame even if EAGL has stopped presenting.
    crate::frameworks::core_animation::request_recomposite(env);
    release(env, panel);
}

#[cfg(any(target_os = "android", test))]
fn native_alert_supported(hidden: bool, alpha: CGFloat, buttons: usize) -> bool {
    !hidden && alpha == 1.0 && (1..=3).contains(&buttons)
}

#[cfg(any(target_os = "android", test))]
fn native_button_index(result: i32, count: usize) -> Option<NSInteger> {
    // Android reserves zero for pending and negative values for errors.
    (result > 0 && result as usize <= count).then(|| (result - 1) as NSInteger)
}

#[cfg(target_os = "android")]
struct NativeAlert {
    alert: id,
    token: i32,
    title: String,
    message: String,
    buttons: Vec<String>,
}

#[cfg(target_os = "android")]
impl Drop for NativeAlert {
    fn drop(&mut self) {
        crate::android_web_view::close_game_alert(self.token);
    }
}

#[cfg(target_os = "android")]
pub(crate) fn poll_native_alert(env: &mut crate::Environment) -> Option<std::time::Instant> {
    let pending = &mut env.framework_state.uikit.ui_alert_view.native;
    let request = pending.as_ref()?;
    let result = crate::android_web_view::poll_game_alert(request.token);
    let host = env.objc.borrow::<UIAlertViewHostObject>(request.alert);
    let (hidden, alpha) = (host.hidden, host.alpha);
    if result == 0 && native_alert_supported(hidden, alpha, request.buttons.len()) {
        return Some(std::time::Instant::now() + std::time::Duration::from_millis(16));
    }
    let native = pending.take()?;
    let alert = native.alert;
    if let Some(index) = native_button_index(result, native.buttons.len()) {
        // Detach before calling guest code, which can immediately show another alert.
        drop(native);
        log!("UIAlertView: Android selected button {index}");
        let _: () = msg![env; alert dismissWithClickedButtonIndex:index animated:false];
        log!("UIAlertView: finished dismissal callbacks for button {index}");
    } else {
        // Android can't represent a guest visibility change. Use the same
        // fallback as a failed presentation, without inventing a click.
        if let Some(panel) = present_alert_panel(
            env, alert, "_touchHLE_alertButtonTapped:", &native.title,
            &native.message, &native.buttons, nil, hidden, alpha,
        ) {
            env.objc.borrow_mut::<UIAlertViewHostObject>(alert).panel = panel;
        }
    }
    // A delegate can show the next alert from a dismissal callback.
    env.framework_state.uikit.ui_alert_view.native.as_ref().map(|_| {
        std::time::Instant::now() + std::time::Duration::from_millis(16)
    })
}

fn alert_delegate_for(env: &mut crate::Environment, alert: id, selector: &str) -> Option<id> {
    let delegate = env.objc.borrow::<UIAlertViewHostObject>(alert).delegate;
    if delegate == nil || env.mem.read(delegate.cast::<u32>()) == 0 {
        return None;
    }
    let sel = env.objc.lookup_selector(selector)?;
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    responds.then_some(delegate)
}

/// Undoes [present_alert_panel] for a `UIAlertView`, stops editing. Safe to
/// call for alerts that never had a text field.
fn teardown_alert_view(env: &mut crate::Environment, alert: id) {
    #[cfg(target_os = "android")]
    {
        let pending = &mut env.framework_state.uikit.ui_alert_view.native;
        if pending.as_ref().is_some_and(|native| native.alert == alert) {
            *pending = None;
        }
    }
    let (panel, text_field) = {
        let host = env.objc.borrow::<UIAlertViewHostObject>(alert);
        (host.panel, host.text_field)
    };
    if env.framework_state.uikit.ui_alert_view.active_text_alert == Some(alert) {
        env.framework_state.uikit.ui_alert_view.active_text_alert = None;
        if text_field != nil
            && env.framework_state.uikit.ui_responder.first_responder == text_field
        {
            let _: bool = msg![env; text_field resignFirstResponder];
        }
    }
    if panel == nil {
        return;
    }
    if text_field != nil {
        let _: () = msg![env; text_field removeFromSuperview];
    }
    env.objc.borrow_mut::<UIAlertViewHostObject>(alert).panel = nil;
    remove_alert_panel(env, panel);
}

/// Creates the text field that `alertViewStyle` promises, for apps written
/// against iOS 5+ that never call `-addSubview:` themselves.
fn create_style_text_field(env: &mut crate::Environment, alert: id) {
    let frame = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 260.0, height: 28.0 },
    };
    let field: id = msg_class![env; UITextField alloc];
    let field: id = msg![env; field initWithFrame:frame];
    retain(env, field);
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(alert);
    host.text_field = field;
    host.subviews.push(field);
    log!("UIAlertView: created a text field for alertViewStyle");
}

/// Adds a white label to an alert panel. `UILabel` draws nothing without a
/// font and a text color (see its `-drawRect:`), so both are always set.
fn add_alert_label(
    env: &mut crate::Environment,
    panel: id,
    text: &str,
    frame: CGRect,
    font_size: CGFloat,
    bold: bool,
    wrap: bool,
) {
    let label: id = msg_class![env; UILabel alloc];
    let label: id = msg![env; label initWithFrame:frame];
    let clear: id = msg_class![env; UIColor clearColor];
    let white: id = msg_class![env; UIColor whiteColor];
    let font: id = if bold {
        msg_class![env; UIFont boldSystemFontOfSize:font_size]
    } else {
        msg_class![env; UIFont systemFontOfSize:font_size]
    };
    let _: () = msg![env; label setBackgroundColor:clear];
    let _: () = msg![env; label setTextColor:white];
    let _: () = msg![env; label setFont:font];
    () = msg![env; label setTextAlignment:UITextAlignmentCenter];
    if wrap {
        let _: () = msg![env; label setNumberOfLines:0i32];
        let _: () = msg![env; label setLineBreakMode:UILineBreakModeWordWrap];
    }
    let text_id = ns_string::from_rust_string(env, text.to_string());
    let _: () = msg![env; label setText:text_id];
    release(env, text_id);
    let _: () = msg![env; panel addSubview:label];
    release(env, label);
}

/// Whether a view the app added to an alert is something the user can type
/// into. `UITextField` and `UITextView` are UIKit's two text inputs, and
/// neither implements `-insertText:` itself (the emulator dispatches keyboard
/// text to them by class), so this has to be a class check.
fn view_accepts_text_input(env: &mut crate::Environment, view: id) -> bool {
    if view == nil {
        return false;
    }
    let class: Class = msg![env; view class];
    for name in ["UITextField", "UITextView"] {
        let known = env.objc.get_known_class(name, &mut env.mem);
        if known != nil && env.objc.class_is_subclass_of(class, known) {
            return true;
        }
    }
    false
}

/// Whether `responder` is the text field of the alert that is waiting for
/// input. Used to turn a newline arriving as typed text into a confirmation.
pub fn is_active_text_field(env: &mut crate::Environment, responder: id) -> bool {
    let Some(alert) = env.framework_state.uikit.ui_alert_view.active_text_alert else {
        return false;
    };
    env.objc.borrow::<UIAlertViewHostObject>(alert).text_field == responder
}

/// Activates the text alert's default button after the field accepts Return.
pub fn handle_return(env: &mut crate::Environment, responder: id) {
    let Some(alert) = env.framework_state.uikit.ui_alert_view.active_text_alert else {
        return;
    };
    if env.objc.borrow::<UIAlertViewHostObject>(alert).text_field != responder {
        return;
    }
    let first_other: NSInteger = msg![env; alert firstOtherButtonIndex];
    let button_index = if first_other >= 0 {
        first_other
    } else {
        let cancel: NSInteger = msg![env; alert cancelButtonIndex];
        cancel.max(0)
    };
    log!(
        "UIAlertView: return key confirmed the text-input alert; dismissing with button index {}",
        button_index
    );
    let _: () = msg![env; alert dismissWithClickedButtonIndex:button_index animated:false];
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIAlertView: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIAlertViewHostObject {
        title:               nil,
        message:             nil,
        delegate:            nil,
        button_titles:       nil,
        cancel_button_index: -1,
        visible:             false,
        alert_view_style:    UIAlertViewStyleDefault,
        tag:                 0,
        subviews:            Vec::new(),
        text_field:          nil,
        panel:               nil,
        retained_by_host:    false,
        hidden:              false,
        alpha:               1.0,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithTitle:(id)title
            message:(id)message
           delegate:(id)delegate
  cancelButtonTitle:(id)cancel_title
  otherButtonTitles:(id)other_titles, ...args {

    // ВАЖНО: Вызов базового инициализатора для корректной регистрации объекта
    let this: id = msg_super![env; this init];

    let buttons: id = msg_class![env; NSMutableArray new];
    retain(env, title);
    retain(env, message);
    {
        let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
        host.title    = title;
        host.message  = message;
        host.delegate = delegate;
        host.button_titles = buttons;
    }
    if cancel_title != nil {
        let idx: NSUInteger = msg![env; buttons count];
        let _: () = msg![env; buttons addObject:cancel_title];
        env.objc.borrow_mut::<UIAlertViewHostObject>(this).cancel_button_index = idx as NSInteger;
    }
    if other_titles != nil {
        let _: () = msg![env; buttons addObject:other_titles];
        let mut args = args.start();
        loop {
            let title: id = args.next(env);
            if title == nil { break; }
            let _: () = msg![env; buttons addObject:title];
        }
    }
    let title_str = if title != nil { ns_string::to_rust_string(env, title).into_owned() } else { "(nil)".into() };
    let msg_str   = if message != nil { ns_string::to_rust_string(env, message).into_owned() } else { "(nil)".into() };
    log!("UIAlertView init title={:?} message={:?}", title_str, msg_str);
    this
}

- (())dealloc {
    // Блокируем `host` в узком scope, чтобы снять заимствование до `release`
    let (title, message, buttons, subviews, panel) = {
        let host = env.objc.borrow::<UIAlertViewHostObject>(this);
        (host.title, host.message, host.button_titles, host.subviews.clone(), host.panel)
    };
    release(env, title);
    release(env, message);
    release(env, buttons);
    for subview in subviews {
        release(env, subview);
    }
    if panel != nil {
        remove_alert_panel(env, panel);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)title   { env.objc.borrow::<UIAlertViewHostObject>(this).title }
- (id)message { env.objc.borrow::<UIAlertViewHostObject>(this).message }
- (id)delegate { env.objc.borrow::<UIAlertViewHostObject>(this).delegate }
- (())setTitle:(id)title {
    let old = env.objc.borrow::<UIAlertViewHostObject>(this).title;
    release(env, old); retain(env, title);
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).title = title;
}
- (())setMessage:(id)message {
    let old = env.objc.borrow::<UIAlertViewHostObject>(this).message;
    release(env, old); retain(env, message);
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).message = message;
}
- (())setDelegate:(id)delegate {
    // Делегаты в UIKit не удерживаются!
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).delegate = delegate;
}
- (NSInteger)tag { env.objc.borrow::<UIAlertViewHostObject>(this).tag }
- (())setTag:(NSInteger)tag { env.objc.borrow_mut::<UIAlertViewHostObject>(this).tag = tag; }
- (UIAlertViewStyle)alertViewStyle { env.objc.borrow::<UIAlertViewHostObject>(this).alert_view_style }
- (())setAlertViewStyle:(UIAlertViewStyle)style { env.objc.borrow_mut::<UIAlertViewHostObject>(this).alert_view_style = style; }
- (bool)isVisible { env.objc.borrow::<UIAlertViewHostObject>(this).visible }

- (NSInteger)addButtonWithTitle:(id)title {
    let buttons = env.objc.borrow::<UIAlertViewHostObject>(this).button_titles;
    let idx: NSUInteger = msg![env; buttons count];
    let _: () = msg![env; buttons addObject:title];
    idx as NSInteger
}
- (NSUInteger)numberOfButtons {
    let buttons = env.objc.borrow::<UIAlertViewHostObject>(this).button_titles;
    msg![env; buttons count]
}
- (id)buttonTitleAtIndex:(NSInteger)index {
    let buttons = env.objc.borrow::<UIAlertViewHostObject>(this).button_titles;
    let count: NSUInteger = msg![env; buttons count];
    if index < 0 || index as NSUInteger >= count { return nil; }
    msg![env; buttons objectAtIndex:(index as NSUInteger)]
}
- (NSInteger)cancelButtonIndex { env.objc.borrow::<UIAlertViewHostObject>(this).cancel_button_index }
- (())setCancelButtonIndex:(NSInteger)index { env.objc.borrow_mut::<UIAlertViewHostObject>(this).cancel_button_index = index; }
- (NSInteger)firstOtherButtonIndex {
    let (buttons, cancel) = {
        let host = env.objc.borrow::<UIAlertViewHostObject>(this);
        (host.button_titles, host.cancel_button_index)
    };
    let count: NSUInteger = msg![env; buttons count];
    for i in 0..count { if i as NSInteger != cancel { return i as NSInteger; } }
    -1
}
- (id)textFieldAtIndex:(NSInteger)index {
    // iOS 5+ apps ask the alert for the text field it created for them when
    // `alertViewStyle` is one of the input styles; older apps add their own
    // field with `-addSubview:` instead. Support both.
    if index != 0 {
        return nil;
    }
    if env.objc.borrow::<UIAlertViewHostObject>(this).text_field == nil {
        let style: UIAlertViewStyle = msg![env; this alertViewStyle];
        if matches!(
            style,
            UIAlertViewStylePlainTextInput
                | UIAlertViewStyleSecureTextInput
                | UIAlertViewStyleLoginAndPasswordInput
        ) {
            create_style_text_field(env, this);
        }
    }
    env.objc.borrow::<UIAlertViewHostObject>(this).text_field
}

- (())addSubview:(id)view {
    if view == nil {
        return;
    }
    // Real UIAlertView is a UIView, and pre-iOS 5 apps put a UITextField in it
    // to ask the user for input. Keep the view so [show] can host it, and
    // remember the first text input among them as the field to edit.
    let is_text_input = view_accepts_text_input(env, view);
    retain(env, view);
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    if is_text_input && host.text_field == nil {
        host.text_field = view;
    }
    host.subviews.push(view);
    log!("UIAlertView addSubview:{:?} (text_input={})", view, is_text_input);
}
- (())removeFromSuperview {
    log_dbg!("UIAlertView removeFromSuperview: ignored");
}

// hidden / alpha — stored, and forwarded to the host panel if it exists.
- (bool)isHidden {
    env.objc.borrow::<UIAlertViewHostObject>(this).hidden
}
- (())setHidden:(bool)hidden {
    let panel = {
        let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
        if host.hidden == hidden {
            return;
        }
        host.hidden = hidden;
        host.panel
    };
    if panel != nil {
        let _: () = msg![env; panel setHidden:hidden];
        crate::frameworks::core_animation::request_recomposite(env);
    }
}
- (CGFloat)alpha {
    env.objc.borrow::<UIAlertViewHostObject>(this).alpha
}
- (())setAlpha:(CGFloat)alpha {
    let alpha = alpha.clamp(0.0, 1.0);
    let panel = {
        let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
        if host.alpha == alpha {
            return;
        }
        host.alpha = alpha;
        host.panel
    };
    if panel != nil {
        let _: () = msg![env; panel setAlpha:alpha];
        crate::frameworks::core_animation::request_recomposite(env);
    }
}

- (CGRect)frame {
    CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 0.0, height: 0.0 } }
}
- (())setFrame:(CGRect)_frame {
    log_dbg!("UIAlertView setFrame: ignored");
}

// UIAlertView inherits from UIView in real iOS.  We can't structurally
// derive from UIView here (the host panel is a separate view), so we stub
// the selectors that guest apps actually invoke on alert views.
- (())setTransform:(CGAffineTransform)_transform {
    // The host panel owns the alert's geometry; transforms on the alert
    // object itself are not applied.
    log_dbg!("UIAlertView setTransform: ignored (host panel)");
}

- (id)viewWithTag:(NSInteger)tag {
    // Real UIAlertView would search subviews, but touchHLE doesn't manage
    // a subview hierarchy for alerts.  Return self if the tag matches,
    // otherwise nil (Apple semantics: receiver is searched first).
    let own_tag: NSInteger = msg![env; this tag];
    if own_tag == tag { return this; }
    nil
}

- (CGSize)sizeThatFits:(CGSize)size {
    // The host panel chooses its own size; pass the requested size through.
    size
}

- (())sizeToFit {
    let frame: CGRect = msg![env; this frame];

    // Макрос msg! не принимает "frame.size" как аргумент после двоеточия.
    let current_size = frame.size;

    let new_size: CGSize = msg![env; this sizeThatFits:current_size];

    let new_frame = CGRect { origin: frame.origin, size: new_size };
    let _: () = msg![env; this setFrame:new_frame];
}

- (())show {
    if env.objc.borrow::<UIAlertViewHostObject>(this).visible {
        return;
    }
    log!("UIAlertView show");
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).visible = true;

    let (title, message, buttons, cancel_index, hidden, alpha, text_field) = {
        let h = env.objc.borrow::<UIAlertViewHostObject>(this);
        (
            h.title,
            h.message,
            h.button_titles,
            h.cancel_button_index,
            h.hidden,
            h.alpha,
            h.text_field,
        )
    };

    let raw_title: String = if title != nil {
        ns_string::to_rust_string(env, title).into_owned()
    } else { String::new() };
    let raw_message: String = if message != nil {
        ns_string::to_rust_string(env, message).into_owned()
    } else { String::new() };

    // Content-less alerts are transient placeholders some apps (notably
    // Outfit7 titles) dismiss programmatically once background work finishes.
    // Dismiss them immediately so they cannot cover the app. A text-input
    // alert is never a placeholder, even when its title and message are empty.
    if text_field == nil && raw_title.trim().is_empty() && raw_message.trim().is_empty() {
        log!(
            "UIAlertView show: empty title and message; \
             skipping alert panel and dismissing"
        );
        let dismiss_index = if cancel_index >= 0 { cancel_index } else { 0 };
        let _: () = msg![env; this dismissWithClickedButtonIndex:dismiss_index animated:false];
        return;
    }

    let btn_count: NSUInteger = msg![env; buttons count];
    let mut btn_strings: Vec<String> = Vec::new();
    for i in 0..btn_count {
        let btn: id = msg![env; buttons objectAtIndex:i];
        btn_strings.push(if btn != nil {
            ns_string::to_rust_string(env, btn).into_owned()
        } else { format!("Button {}", i) });
    }

    // Retain before presenting: view/responder callbacks can dismiss the alert
    // while `show` is still running, and the host retain must already exist
    // for that dismissal to balance it.
    retain(env, this);
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).retained_by_host = true;

    // Use Android's native dialog without blocking the guest inside -show.
    #[cfg(target_os = "android")]
    if env.window.is_some() && text_field == nil
        && native_alert_supported(hidden, alpha, btn_strings.len())
        && env.framework_state.uikit.ui_alert_view.native.is_none()
    {
        if let Some(token) = crate::android_web_view::show_game_alert(
            &raw_title, &raw_message, &btn_strings,
        ) {
            env.framework_state.uikit.ui_alert_view.native = Some(NativeAlert {
                alert: this, token, title: raw_title, message: raw_message, buttons: btn_strings,
            });
            return;
        }
    }

    let panel = present_alert_panel(
        env,
        this,
        "_touchHLE_alertButtonTapped:",
        &raw_title,
        &raw_message,
        &btn_strings,
        text_field,
        hidden,
        alpha,
    );
    if let Some(panel) = panel {
        env.objc.borrow_mut::<UIAlertViewHostObject>(this).panel = panel;
    } else if text_field != nil {
        log!(
            "UIAlertView: no key window; making the text field {:?} \
             the first responder without a panel",
            text_field
        );
    } else {
        log!("UIAlertView: no key window; showing alert without a panel");
    }

    if text_field != nil {
        env.framework_state.uikit.ui_alert_view.active_text_alert = Some(this);
        let became: bool = msg![env; text_field becomeFirstResponder];
        if !became
            && env.framework_state.uikit.ui_alert_view.active_text_alert
                == Some(this)
        {
            log!("UIAlertView: the text field refused to become the first responder");
            env.framework_state.uikit.ui_alert_view.active_text_alert = None;
        }
    }
}

- (())_touchHLE_alertButtonTapped:(id)sender {
    if !env.objc.borrow::<UIAlertViewHostObject>(this).visible {
        return;
    }
    let button_index: NSInteger = msg![env; sender tag];
    log!("UIAlertView: tapped button {button_index}, dismissing {this:?}");
    () = msg![env; this dismissWithClickedButtonIndex:button_index animated:false];
}

- (())dismissWithClickedButtonIndex:(NSInteger)button_index animated:(bool)_animated {
    if !env.objc.borrow::<UIAlertViewHostObject>(this).visible {
        return;
    }
    retain(env, this);
    let was_shown = {
        let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
        std::mem::take(&mut host.retained_by_host)
    };
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).visible = false;
    teardown_alert_view(env, this);
    // A guest callback may clear the non-owning delegate during teardown.
    // Recheck it before each message instead of reusing a stale pointer.
    if let Some(delegate) = alert_delegate_for(env, this, "alertView:clickedButtonAtIndex:") {
        log!("UIAlertView: entering clickedButtonAtIndex for button {button_index}");
        let _: () = msg![env; delegate alertView:this clickedButtonAtIndex:button_index];
        log!("UIAlertView: returned from clickedButtonAtIndex");
    }
    if let Some(delegate) = alert_delegate_for(env, this, "alertView:willDismissWithButtonIndex:") {
        log!("UIAlertView: entering willDismissWithButtonIndex for button {button_index}");
        let _: () = msg![env; delegate alertView:this willDismissWithButtonIndex:button_index];
        log!("UIAlertView: returned from willDismissWithButtonIndex");
    }
    if let Some(delegate) = alert_delegate_for(env, this, "alertView:didDismissWithButtonIndex:") {
        log!("UIAlertView: entering didDismissWithButtonIndex for button {button_index}");
        let _: () = msg![env; delegate alertView:this didDismissWithButtonIndex:button_index];
        log!("UIAlertView: returned from didDismissWithButtonIndex");
    }
    if was_shown {
        release(env, this);
    }
    release(env, this);
}

- (id)description {
    let (title, visible) = { let h = env.objc.borrow::<UIAlertViewHostObject>(this); (h.title, h.visible) };
    let title_str = if title != nil { ns_string::to_rust_string(env, title).into_owned() } else { "(nil)".into() };
    let s = format!("<UIAlertView: {:?}; title={:?}; visible={}>", this, title_str, visible);
    let cstr = env.mem.alloc_and_write_cstr(s.as_bytes());
    msg_class![env; NSString stringWithUTF8String:cstr]
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_alert_requires_an_opaque_visible_dialog_with_buttons() {
        for count in 1..=3 {
            assert!(native_alert_supported(false, 1.0, count));
        }
        assert!(!native_alert_supported(false, 1.0, 0));
        assert!(!native_alert_supported(false, 1.0, 4));
        assert!(!native_alert_supported(true, 1.0, 1));
        assert!(!native_alert_supported(false, 0.5, 1));
    }

    #[test]
    fn native_alert_results_preserve_guest_indices() {
        assert_eq!(native_button_index(1, 1), Some(0));
        assert_eq!(native_button_index(2, 3), Some(1));
        assert_eq!(native_button_index(3, 3), Some(2));
        for result in [-1, 0, 2] {
            assert_eq!(native_button_index(result, 1), None);
        }
    }

    #[test]
    fn alert_centers_on_the_active_compositor_canvas() {
        let portrait = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 320.0, height: 480.0 },
        };
        let landscape = CGRect {
            origin: portrait.origin,
            size: CGSize { width: 480.0, height: 320.0 },
        };
        assert_eq!(alert_panel_center(portrait, false), CGPoint { x: 160.0, y: 240.0 });
        assert_eq!(alert_panel_center(portrait, true), CGPoint { x: 240.0, y: 160.0 });
        assert_eq!(alert_panel_center(landscape, false), alert_panel_center(portrait, true));
    }
}
