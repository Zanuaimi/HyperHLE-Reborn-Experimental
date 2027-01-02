/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIAlertView`.
//!
//! Resources:
//! - Apple's [UIAlertView](https://developer.apple.com/documentation/uikit/uialertview)
//!   and [UIAlertViewDelegate](https://developer.apple.com/documentation/uikit/uialertviewdelegate)

use super::ui_alert_panel::{self, Button, ButtonStyle, Contents, Kind};
use crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform;
use crate::frameworks::core_graphics::CGFloat;
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, ClassExports, NSZonePtr,
};
use crate::Environment;

pub type UIAlertViewStyle = NSInteger;
pub const UIAlertViewStyleDefault: UIAlertViewStyle = 0;
pub const UIAlertViewStyleSecureTextInput: UIAlertViewStyle = 1;
pub const UIAlertViewStylePlainTextInput: UIAlertViewStyle = 2;
pub const UIAlertViewStyleLoginAndPasswordInput: UIAlertViewStyle = 3;

const TAPPED: &str = "_touchHLE_alertButtonTapped:";

#[derive(Default)]
struct UIAlertViewHostObject {
    superclass: super::UIViewHostObject,
    /// `NSString*`, copied
    title: id,
    /// `NSString*`, copied
    message: id,
    /// Weak reference
    delegate: id,
    /// `NSMutableArray<NSString*>*`
    button_titles: id,
    cancel_button_index: NSInteger,
    visible: bool,
    style: UIAlertViewStyle,
    /// The text fields that the style asks for. Strong references.
    style_fields: Vec<id>,
    /// Labels, buttons and so on. They are subviews, so these are weak
    /// references, and the app may have removed some.
    views: Vec<id>,
}
impl_HostObject_with_superclass!(UIAlertViewHostObject);

#[derive(Default)]
pub struct State {
    #[cfg(target_os = "android")]
    native: Option<NativeAlert>,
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
    buttons: usize,
}

#[cfg(target_os = "android")]
impl Drop for NativeAlert {
    fn drop(&mut self) {
        crate::android_web_view::close_game_alert(self.token);
    }
}

/// Presents the host-rendered panel for an alert that is already visible.
fn present(env: &mut Environment, this: id) {
    () = msg![env; this _touchHLE_layOut];
    let delegate = env.objc.borrow::<UIAlertViewHostObject>(this).delegate;
    ui_alert_panel::open(env, this, Kind::Alert);
    ui_alert_panel::notify_shown(env, delegate, "willPresentAlertView:", this);
    if !env.objc.borrow::<UIAlertViewHostObject>(this).visible {
        return;
    }
    let field = ui_alert_panel::first_text_input(env, this);
    if field != nil {
        let _: bool = msg![env; field becomeFirstResponder];
    }
    let presented = env
        .objc
        .register_host_selector("_touchHLE_didPresent".to_string(), &mut env.mem);
    () = msg![env; this performSelector:presented withObject:nil afterDelay:0.0f64];
}

#[cfg(target_os = "android")]
pub(crate) fn poll_native_alert(env: &mut crate::Environment) -> Option<std::time::Instant> {
    let (alert, result, buttons) = {
        let native = env
            .framework_state
            .uikit
            .ui_alert_view
            .native
            .as_ref()?;
        let result = crate::android_web_view::poll_game_alert(native.token);
        (native.alert, result, native.buttons)
    };
    let hidden: bool = msg![env; alert isHidden];
    let alpha: CGFloat = msg![env; alert alpha];
    if result == 0 && native_alert_supported(hidden, alpha, buttons) {
        return Some(std::time::Instant::now() + std::time::Duration::from_millis(16));
    }
    let native = env
        .framework_state
        .uikit
        .ui_alert_view
        .native
        .take()?;
    if let Some(index) = native_button_index(result, native.buttons) {
        // Detach before calling guest code, which can immediately show another alert.
        drop(native);
        log!("UIAlertView: Android selected button {index}");
        let _: () = msg![env; alert dismissWithClickedButtonIndex:index animated:false];
        log!("UIAlertView: finished dismissal callbacks for button {index}");
    } else {
        // Android can't represent a guest visibility change. Use the host
        // panel as the fallback, without inventing a click.
        drop(native);
        if env.objc.borrow::<UIAlertViewHostObject>(alert).visible {
            present(env, alert);
        }
    }
    // A delegate can show the next alert from a dismissal callback.
    env.framework_state
        .uikit
        .ui_alert_view
        .native
        .as_ref()
        .map(|_| std::time::Instant::now() + std::time::Duration::from_millis(16))
}

/// The visible alert whose text field this is, or nil.
fn alert_of_text_field(env: &mut Environment, field: id) -> id {
    if field == nil {
        return nil;
    }
    let mut view = field;
    while view != nil {
        let Some(host) = env.objc.get_host_object(view) else {
            return nil;
        };
        if let Some(alert) = host.as_any().downcast_ref::<UIAlertViewHostObject>() {
            return if alert.visible { view } else { nil };
        }
        view = msg![env; view superview];
    }
    nil
}

/// Whether `field` belongs to an alert. Used to turn a newline that arrives as
/// typed text into a confirmation.
pub fn is_active_text_field(env: &mut Environment, field: id) -> bool {
    alert_of_text_field(env, field) != nil
}

/// Press the alert's default button after its text field accepted Return.
pub fn handle_return(env: &mut Environment, field: id) {
    let alert = alert_of_text_field(env, field);
    if alert == nil {
        return;
    }
    let first_other: NSInteger = msg![env; alert firstOtherButtonIndex];
    let cancel: NSInteger = msg![env; alert cancelButtonIndex];
    let index = if first_other >= 0 { first_other } else { cancel.max(0) };
    click(env, alert, index);
}

/// The user pressed a button.
fn click(env: &mut Environment, alert: id, index: NSInteger) {
    if !env.objc.borrow::<UIAlertViewHostObject>(alert).visible {
        return;
    }
    retain(env, alert);
    let delegate = env.objc.borrow::<UIAlertViewHostObject>(alert).delegate;
    let selector = "alertView:clickedButtonAtIndex:";
    ui_alert_panel::notify(env, delegate, selector, alert, index);
    // The delegate may have dismissed it itself.
    if env.objc.borrow::<UIAlertViewHostObject>(alert).visible {
        () = msg![env; alert dismissWithClickedButtonIndex:index animated:true];
    }
    release(env, alert);
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIAlertView: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIAlertViewHostObject {
        cancel_button_index: -1,
        ..Default::default()
    });
    // Guest subclasses can store C++ callback containers whose empty state
    // includes self-pointers. Zero-filled ivars alone are not sufficient.
    let object = env.objc.alloc_object(this, host_object, &mut env.mem);
    crate::frameworks::foundation::ns_object::invoke_cxx_constructors(env, object)
}

- (id)initWithTitle:(id)title // NSString*
            message:(id)message // NSString*
           delegate:(id)delegate
  cancelButtonTitle:(id)cancel_title // NSString*
  otherButtonTitles:(id)other_titles, ...rest { // NSString*, ..., nil
    let this: id = msg_super![env; this init];
    if this == nil {
        return nil;
    }
    () = msg![env; this setTitle:title];
    () = msg![env; this setMessage:message];
    () = msg![env; this setDelegate:delegate];
    if cancel_title != nil {
        let index: NSInteger = msg![env; this addButtonWithTitle:cancel_title];
        () = msg![env; this setCancelButtonIndex:index];
    }
    if other_titles != nil {
        let _: NSInteger = msg![env; this addButtonWithTitle:other_titles];
        let mut rest = rest.start();
        loop {
            let title: id = rest.next(env);
            if title == nil {
                break;
            }
            let _: NSInteger = msg![env; this addButtonWithTitle:title];
        }
    }
    this
}

- (())dealloc {
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    let (title, message, titles) = (host.title, host.message, host.button_titles);
    let fields = std::mem::take(&mut host.style_fields);
    release(env, title);
    release(env, message);
    release(env, titles);
    for field in fields {
        release(env, field);
    }
    msg_super![env; this dealloc]
}

- (id)title { env.objc.borrow::<UIAlertViewHostObject>(this).title }
- (())setTitle:(id)title {
    let title: id = msg![env; title copy];
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    let old = std::mem::replace(&mut host.title, title);
    release(env, old);
    () = msg![env; this _touchHLE_layOutIfVisible];
}
- (id)message { env.objc.borrow::<UIAlertViewHostObject>(this).message }
- (())setMessage:(id)message {
    let message: id = msg![env; message copy];
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    let old = std::mem::replace(&mut host.message, message);
    release(env, old);
    () = msg![env; this _touchHLE_layOutIfVisible];
}
- (id)delegate { env.objc.borrow::<UIAlertViewHostObject>(this).delegate }
- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).delegate = delegate;
}
- (bool)isVisible { env.objc.borrow::<UIAlertViewHostObject>(this).visible }

- (UIAlertViewStyle)alertViewStyle {
    env.objc.borrow::<UIAlertViewHostObject>(this).style
}
- (())setAlertViewStyle:(UIAlertViewStyle)style {
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    if host.style == style {
        return;
    }
    host.style = style;
    for field in std::mem::take(&mut host.style_fields) {
        release(env, field);
    }
    let secure: &[bool] = match style {
        UIAlertViewStylePlainTextInput => &[false],
        UIAlertViewStyleSecureTextInput => &[true],
        UIAlertViewStyleLoginAndPasswordInput => &[false, true],
        _ => &[],
    };
    for &secure in secure {
        let field: id = msg_class![env; UITextField new];
        let white: id = msg_class![env; UIColor whiteColor];
        let font: id = msg_class![env; UIFont systemFontOfSize:(16.0 as CGFloat)];
        () = msg![env; field setBackgroundColor:white];
        () = msg![env; field setFont:font];
        () = msg![env; field setSecureTextEntry:secure];
        let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
        host.style_fields.push(field);
    }
}
- (id)textFieldAtIndex:(NSInteger)index {
    let fields = &env.objc.borrow::<UIAlertViewHostObject>(this).style_fields;
    if fields.is_empty() && index == 0 {
        // Before iOS 5, apps added their own field.
        return ui_alert_panel::first_text_input(env, this);
    }
    usize::try_from(index)
        .ok()
        .and_then(|index| fields.get(index).copied())
        .unwrap_or(nil)
}

- (NSInteger)addButtonWithTitle:(id)title { // NSString*
    if env.objc.borrow::<UIAlertViewHostObject>(this).button_titles == nil {
        let titles: id = msg_class![env; NSMutableArray new];
        env.objc.borrow_mut::<UIAlertViewHostObject>(this).button_titles = titles;
    }
    let titles = env.objc.borrow::<UIAlertViewHostObject>(this).button_titles;
    let index: NSUInteger = msg![env; titles count];
    let title = if title == nil {
        crate::frameworks::foundation::ns_string::get_static_str(env, "")
    } else {
        title
    };
    () = msg![env; titles addObject:title];
    () = msg![env; this _touchHLE_layOutIfVisible];
    index as NSInteger
}
- (NSInteger)numberOfButtons {
    let titles = env.objc.borrow::<UIAlertViewHostObject>(this).button_titles;
    let count: NSUInteger = msg![env; titles count];
    count as NSInteger
}
- (id)buttonTitleAtIndex:(NSInteger)index {
    let count: NSInteger = msg![env; this numberOfButtons];
    if !(0..count).contains(&index) {
        return nil;
    }
    let titles = env.objc.borrow::<UIAlertViewHostObject>(this).button_titles;
    msg![env; titles objectAtIndex:(index as NSUInteger)]
}
- (NSInteger)cancelButtonIndex {
    env.objc.borrow::<UIAlertViewHostObject>(this).cancel_button_index
}
- (())setCancelButtonIndex:(NSInteger)index {
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).cancel_button_index = index;
}
- (NSInteger)firstOtherButtonIndex {
    let count: NSInteger = msg![env; this numberOfButtons];
    let cancel = env.objc.borrow::<UIAlertViewHostObject>(this).cancel_button_index;
    (0..count).find(|&index| index != cancel).unwrap_or(-1)
}

- (())setTransform:(CGAffineTransform)transform {
    () = msg_super![env; this setTransform:transform];
    ui_alert_panel::card_moved(env, this);
}

- (())_touchHLE_layOutIfVisible {
    if env.objc.borrow::<UIAlertViewHostObject>(this).visible {
        () = msg![env; this _touchHLE_layOut];
        ui_alert_panel::card_moved(env, this);
    }
}
- (())_touchHLE_layOut {
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    let old = std::mem::take(&mut host.views);
    let (title, message, titles, cancel, fields) = (
        host.title,
        host.message,
        host.button_titles,
        host.cancel_button_index,
        host.style_fields.clone(),
    );
    let subviews = env.objc.borrow::<super::UIViewHostObject>(this).subviews.clone();
    for view in old {
        if subviews.contains(&view) {
            () = msg![env; view removeFromSuperview];
        }
    }
    let contents = Contents {
        kind: Kind::Alert,
        title: ui_alert_panel::text(env, title),
        message: ui_alert_panel::text(env, message),
        fields,
        buttons: ui_alert_panel::titles(env, titles)
            .into_iter()
            .enumerate()
            .map(|(index, title)| Button {
                title,
                style: if index as NSInteger == cancel {
                    ButtonStyle::Cancel
                } else {
                    ButtonStyle::Normal
                },
                enabled: true,
            })
            .collect(),
        target: this,
        action: TAPPED,
    };
    let views = ui_alert_panel::lay_out(env, this, &contents);
    env.objc.borrow_mut::<UIAlertViewHostObject>(this).views = views;
}

- (())show {
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    if std::mem::replace(&mut host.visible, true) {
        return;
    }
    let (title, message) = (host.title, host.message);
    let title = ui_alert_panel::text(env, title);
    let message = ui_alert_panel::text(env, message);
    log!("UIAlertView show: {title:?}: {message:?}");
    #[cfg(target_os = "android")]
    {
        let hidden: bool = msg![env; this isHidden];
        let alpha: CGFloat = msg![env; this alpha];
        let button_titles = env.objc.borrow::<UIAlertViewHostObject>(this).button_titles;
        let titles = ui_alert_panel::titles(env, button_titles);
        if env.window.is_some()
            && native_alert_supported(hidden, alpha, titles.len())
            && env.framework_state.uikit.ui_alert_view.native.is_none()
        {
            if let Some(token) =
                crate::android_web_view::show_game_alert(&title, &message, &titles)
            {
                env.framework_state.uikit.ui_alert_view.native = Some(NativeAlert {
                    alert: this,
                    token,
                    buttons: titles.len(),
                });
                return;
            }
        }
    }
    present(env, this);
}
- (())_touchHLE_didPresent {
    let host = env.objc.borrow::<UIAlertViewHostObject>(this);
    if host.visible {
        let delegate = host.delegate;
        ui_alert_panel::notify_shown(env, delegate, "didPresentAlertView:", this);
    }
}

- (())_touchHLE_alertButtonTapped:(id)sender {
    let index: NSInteger = msg![env; sender tag];
    click(env, this, index);
}

// "In iOS 4.0, you may want to call this method whenever your application moves
// to the background." An app that dismisses its alert is not told that a button
// was clicked.
- (())dismissWithClickedButtonIndex:(NSInteger)index animated:(bool)_animated {
    let host = env.objc.borrow::<UIAlertViewHostObject>(this);
    if !host.visible {
        return;
    }
    let delegate = host.delegate;
    retain(env, this);
    let selector = "alertView:willDismissWithButtonIndex:";
    ui_alert_panel::notify(env, delegate, selector, this, index);
    let host = env.objc.borrow_mut::<UIAlertViewHostObject>(this);
    if std::mem::replace(&mut host.visible, false) {
        let delegate = host.delegate;
        #[cfg(target_os = "android")]
        {
            // Dropping the native request closes Android's dialog.
            let _ = env.framework_state.uikit.ui_alert_view.native.take();
        }
        ui_alert_panel::close(env, this);
        let selector = "alertView:didDismissWithButtonIndex:";
        ui_alert_panel::notify(env, delegate, selector, this, index);
    }
    release(env, this);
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

}
