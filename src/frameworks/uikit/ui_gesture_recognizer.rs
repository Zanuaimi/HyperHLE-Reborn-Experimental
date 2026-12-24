/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIGestureRecognizer` and the tap/swipe recognizers available in iOS 3.2.

use std::collections::HashMap;
use std::time::{Duration, Instant};
use crate::frameworks::core_graphics::{CGPoint, CGFloat};
use super::ui_touch::{
    UITouchPhase, UITouchPhaseBegan, UITouchPhaseCancelled, UITouchPhaseEnded,
    UITouchPhaseMoved,
};
use crate::frameworks::foundation::{ns_string::get_static_str, NSInteger, NSUInteger};
use crate::objc::{id, msg, msg_class, msg_send, nil, release, retain, objc_classes, ClassExports, HostObject, NSZonePtr, SEL};
use crate::Environment;

pub type UIGestureRecognizerState = NSInteger;
pub const UIGestureRecognizerStatePossible: UIGestureRecognizerState = 0;
pub const UIGestureRecognizerStateBegan: UIGestureRecognizerState = 1;
pub const UIGestureRecognizerStateChanged: UIGestureRecognizerState = 2;
pub const UIGestureRecognizerStateRecognized: UIGestureRecognizerState = 3;
/// UIKit sends the action once more with this state when a system event
/// (incoming call, touch cancellation) interrupts the gesture.
pub const UIGestureRecognizerStateCancelled: UIGestureRecognizerState = 4;
pub const UIGestureRecognizerStateFailed: UIGestureRecognizerState = 5;

pub type UISwipeGestureRecognizerDirection = NSUInteger;
pub const UISwipeGestureRecognizerDirectionRight: UISwipeGestureRecognizerDirection = 1 << 0;
pub const UISwipeGestureRecognizerDirectionLeft: UISwipeGestureRecognizerDirection = 1 << 1;
pub const UISwipeGestureRecognizerDirectionUp: UISwipeGestureRecognizerDirection = 1 << 2;
pub const UISwipeGestureRecognizerDirectionDown: UISwipeGestureRecognizerDirection = 1 << 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GestureKind {
    Generic,
    Tap,
    Swipe,
    LongPress,
    Pan,
    Pinch,
    Rotation,
}

impl GestureKind {
    fn is_continuous(self) -> bool {
        matches!(self, Self::Pan | Self::Pinch)
    }
}

pub(super) struct UIGestureRecognizerHostObject {
    // UIKit does not retain targets, delegates or the associated view.
    targets: Vec<(id, SEL)>,
    delegate: id,
    pub(super) view: id,
    kind: GestureKind,
    state: UIGestureRecognizerState,
    enabled: bool,
    cancels_touches_in_view: bool,
    delays_touches_began: bool,
    delays_touches_ended: bool,
    number_of_taps_required: NSUInteger,
    number_of_touches_required: NSUInteger,
    direction: UISwipeGestureRecognizerDirection,
    initial_location: CGPoint,
    current_location: CGPoint,
    tracking: bool,
    minimum_press_duration: f64,
    allowable_movement: CGFloat,
    press_timer: id,
    completed_taps: NSUInteger,
    previous_tap: Option<(Instant, CGPoint)>,
    press_started: Option<Instant>,
    active_touches: HashMap<id, (CGPoint, CGPoint)>,
    // Keep positions, not UITouch pointers, through staggered finger lifts.
    lifted_touches: Vec<(CGPoint, CGPoint)>,
    min_touches: NSUInteger,
    max_touches: NSUInteger,
    previous_sample_time: f64,
    velocity: CGPoint,
    initial_distance: CGFloat,
    scale: CGFloat,
    scale_velocity: CGFloat,
    /// Recognizers that must fail before this one may recognize, in the
    /// order `-requireGestureRecognizerToFail:` was called. UIKit does not
    /// retain them (same as targets and the delegate).
    required_to_fail: Vec<id>,
    /// Pinch and rotation keep their values in the same object so every
    /// recognizer subclass shares one host type.
    pub(super) pinch_scale: CGFloat,
    pub(super) pinch_velocity: CGFloat,
    pub(super) pinch_start_distance: CGFloat,
    pub(super) two_finger_last_move: Option<Instant>,
    pub(super) two_finger_last_distance: CGFloat,
    pub(super) two_finger_last_angle: CGFloat,
    pub(super) rotation: CGFloat,
    pub(super) rotation_velocity: CGFloat,
    pub(super) rotation_start_angle: CGFloat,
}
impl HostObject for UIGestureRecognizerHostObject {}

impl UIGestureRecognizerHostObject {
    pub(super) fn new(kind: GestureKind) -> Self {
        Self {
            targets: Vec::new(),
            delegate: nil,
            view: nil,
            kind,
            state: UIGestureRecognizerStatePossible,
            enabled: true,
            cancels_touches_in_view: true,
            delays_touches_began: false,
            delays_touches_ended: true,
            number_of_taps_required: if kind == GestureKind::LongPress { 0 } else { 1 },
            number_of_touches_required: 1,
            direction: UISwipeGestureRecognizerDirectionRight,
            initial_location: CGPoint { x: 0.0, y: 0.0 },
            current_location: CGPoint { x: 0.0, y: 0.0 },
            tracking: false,
            minimum_press_duration: 0.5,
            allowable_movement: 10.0,
            press_timer: nil,
            completed_taps: 0,
            previous_tap: None,
            press_started: None,
            active_touches: HashMap::new(),
            lifted_touches: Vec::new(),
            min_touches: if kind == GestureKind::Pinch { 2 } else { 1 },
            max_touches: if kind == GestureKind::Pinch { 2 } else { NSUInteger::MAX },
            previous_sample_time: 0.0,
            velocity: CGPoint::default(),
            initial_distance: 0.0,
            scale: 1.0,
            scale_velocity: 0.0,
            required_to_fail: Vec::new(),
            pinch_scale: if kind == GestureKind::Pinch { 1.0 } else { 0.0 },
            pinch_velocity: 0.0,
            pinch_start_distance: 0.0,
            two_finger_last_move: None,
            two_finger_last_distance: 0.0,
            two_finger_last_angle: 0.0,
            rotation: 0.0,
            rotation_velocity: 0.0,
            rotation_start_angle: 0.0,
        }
    }
}

impl Default for UIGestureRecognizerHostObject {
    fn default() -> Self {
        Self::new(GestureKind::Generic)
    }
}

// Interface Builder writes only non-default properties. Preserve the
// subclass defaults set at allocation when a key is absent.
// https://github.com/ThatSkyOldServer/IOS2Android/blob/main/runtime/frameworks/uikit/nib.inc
fn decode_gesture(env: &mut Environment, this: id, coder: id) {
    macro_rules! decode {
        ($key:literal, $decoder:ident, $setter:ident, $ty:ty) => {{
            let key = get_static_str(env, $key);
            if msg![env; coder containsValueForKey:key] {
                let value: $ty = msg![env; coder $decoder:key];
                () = msg![env; this $setter:value];
            }
        }};
    }
    macro_rules! count {
        ($key:literal, $setter:ident) => {{
            let key = get_static_str(env, $key);
            if msg![env; coder containsValueForKey:key] {
                let value: NSInteger = msg![env; coder decodeIntegerForKey:key];
                if let Ok(count) = NSUInteger::try_from(value) {
                    () = msg![env; this $setter:count];
                }
            }
        }};
    }
    decode!("UIEnabled", decodeBoolForKey, setEnabled, bool);
    decode!("UICancelsTouchesInView", decodeBoolForKey, setCancelsTouchesInView, bool);
    decode!("UIDelaysTouchesBegan", decodeBoolForKey, setDelaysTouchesBegan, bool);
    decode!("UIDelaysTouchesEnded", decodeBoolForKey, setDelaysTouchesEnded, bool);

    let kind = env.objc.borrow::<UIGestureRecognizerHostObject>(this).kind;
    if matches!(kind, GestureKind::Tap | GestureKind::LongPress | GestureKind::Swipe) {
        count!("UINumberOfTouchesRequired", setNumberOfTouchesRequired);
    }
    if matches!(kind, GestureKind::Tap | GestureKind::LongPress) {
        count!("UINumberOfTapsRequired", setNumberOfTapsRequired);
        decode!("UIAllowableMovement", decodeFloatForKey, setAllowableMovement, CGFloat);
    }
    match kind {
        GestureKind::Pan => {
            count!("UIMinimumNumberOfTouches", setMinimumNumberOfTouches);
            count!("UIMaximumNumberOfTouches", setMaximumNumberOfTouches);
            count!("UIPanGestureRecognizer.minimumNumberOfTouches", setMinimumNumberOfTouches);
            count!("UIPanGestureRecognizer.maximumNumberOfTouches", setMaximumNumberOfTouches);
        }
        GestureKind::Swipe => {
            count!("UIDirection", setDirection);
            count!("UISwipeGestureRecognizer.direction", setDirection);
        }
        GestureKind::LongPress => {
            let key = get_static_str(env, "UIMinimumPressDuration");
            if msg![env; coder containsValueForKey:key] {
                let seconds: f32 = msg![env; coder decodeFloatForKey:key];
                () = msg![env; this setMinimumPressDuration:(f64::from(seconds))];
            }
        }
        _ => {}
    }
}

fn send_action(env: &mut Environment, recognizer: id) {
    // Guest actions may modify their own registrations.
    let targets = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer).targets.clone();
    for (target, action) in targets {
        send_to_target(env, recognizer, target, action);
    }
}

fn send_to_target(env: &mut Environment, recognizer: id, target: id, action: SEL) {
    let colon_count = action
        .as_str(&env.mem)
        .bytes()
        .filter(|&b| b == b':')
        .count();
    match colon_count {
        0 => () = msg_send(env, (target, action)),
        1 => () = msg_send(env, (target, action, recognizer)),
        // The selector comes straight from guest code; a malformed selector
        // must not take down the host. Log and skip, like UIControl does.
        _ => log!(
            "Warning: gesture recognizer action {:?} has unsupported \
             argument count {}; skipping.",
            action.as_str(&env.mem),
            colon_count
        ),
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIGestureRecognizer: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIGestureRecognizerHostObject::new(GestureKind::Generic));
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithTarget:(id)target action:(SEL)action {
    () = msg![env; this addTarget:target action:action];
    this
}

- (id)initWithCoder:(id)coder {
    decode_gesture(env, this, coder);
    this
}

// https://developer.apple.com/documentation/uikit/uigesturerecognizer/addtarget(_:action:)
- (())addTarget:(id)target action:(SEL)action {
    if target == nil || action.is_null() { return; }
    let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this);
    if !host.targets.contains(&(target, action)) {
        host.targets.push((target, action));
    }
}

// nil and NULL are wildcards for their respective fields.
// https://developer.apple.com/documentation/uikit/uigesturerecognizer/removetarget(_:action:)
- (())removeTarget:(id)target action:(SEL)action {
    let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this);
    host.targets.retain(|&(t, a)| {
        (target != nil && target != t) || (!action.is_null() && action != a)
    });
}

- (id)delegate { env.objc.borrow::<UIGestureRecognizerHostObject>(this).delegate }
- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).delegate = delegate;
}
- (id)view { env.objc.borrow::<UIGestureRecognizerHostObject>(this).view }
- (())setView:(id)view {
    set_view(env, this, view);
}
- (UIGestureRecognizerState)state {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).state
}
// Apple: "Creates a dependency relationship between the receiver and
// another gesture recognizer ... the receiver will not recognize until the
// other recognizer fails." Recognition is driven per recognizer here, so we
// record the dependency and consult it when the receiver would recognize.
// <https://developer.apple.com/documentation/uikit/uigesturerecognizer/1624410-requiregesturerecognizertofail>
- (())requireGestureRecognizerToFail:(id)other {
    if other == nil || other == this { return; }
    let mut host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this);
    if !host.required_to_fail.contains(&other) {
        host.required_to_fail.push(other);
    }
}
- (bool)isEnabled { env.objc.borrow::<UIGestureRecognizerHostObject>(this).enabled }
- (())setEnabled:(bool)enabled {
    if env.objc.borrow::<UIGestureRecognizerHostObject>(this).enabled == enabled {
        return;
    }
    if !enabled {
        cancel_long_press(env, this);
        cancel_continuous(env, this);
        cancel_discrete(env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this));
    }
    let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this);
    host.enabled = enabled;
    host.tracking = false;
    host.state = UIGestureRecognizerStatePossible;
}
- (bool)cancelsTouchesInView {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).cancels_touches_in_view
}
- (())setCancelsTouchesInView:(bool)value {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).cancels_touches_in_view = value;
}
- (bool)delaysTouchesBegan {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).delays_touches_began
}
- (())setDelaysTouchesBegan:(bool)value {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).delays_touches_began = value;
}
- (bool)delaysTouchesEnded {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).delays_touches_ended
}
- (())setDelaysTouchesEnded:(bool)value {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).delays_touches_ended = value;
}
- (CGPoint)locationInView:(id)view {
    let (current_location, own_view, continuous) = {
        let host = env.objc.borrow::<UIGestureRecognizerHostObject>(this);
        (host.current_location, host.view, host.kind.is_continuous())
    };
    if continuous {
        if view == nil {
            current_location
        } else {
            msg![env; view convertPoint:current_location fromView:nil]
        }
    } else if view == nil || view == own_view {
        current_location
    } else {
        msg![env; view convertPoint:current_location fromView:own_view]
    }
}

@end

@implementation UILongPressGestureRecognizer: UIGestureRecognizer
+ (id)allocWithZone:(NSZonePtr)_zone {
    let host = UIGestureRecognizerHostObject::new(GestureKind::LongPress);
    env.objc.alloc_object(this, Box::new(host), &mut env.mem)
}
- (f64)minimumPressDuration { env.objc.borrow::<UIGestureRecognizerHostObject>(this).minimum_press_duration }
- (())setMinimumPressDuration:(f64)value {
    if value.is_finite() && value >= 0.0 {
        env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).minimum_press_duration = value;
    }
}
- (CGFloat)allowableMovement { env.objc.borrow::<UIGestureRecognizerHostObject>(this).allowable_movement }
- (())setAllowableMovement:(CGFloat)value {
    if value.is_finite() && value >= 0.0 {
        env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).allowable_movement = value;
    }
}
- (NSUInteger)numberOfTapsRequired { env.objc.borrow::<UIGestureRecognizerHostObject>(this).number_of_taps_required }
- (())setNumberOfTapsRequired:(NSUInteger)value {
    cancel_long_press(env, this);
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).number_of_taps_required = value;
}
- (NSUInteger)numberOfTouchesRequired { env.objc.borrow::<UIGestureRecognizerHostObject>(this).number_of_touches_required }
- (())setNumberOfTouchesRequired:(NSUInteger)value {
    cancel_long_press(env, this);
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).number_of_touches_required = value.max(1);
}
- (())_touchHLE_longPressTimer:(id)timer { long_press_timer(env, this, timer); }
- (())reset {
    cancel_long_press(env, this);
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).state = UIGestureRecognizerStatePossible;
}
- (())dealloc {
    stop_press_timer(env, this);
    env.objc.dealloc_object(this, &mut env.mem)
}
@end

@implementation UIPanGestureRecognizer: UIGestureRecognizer

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIGestureRecognizerHostObject::new(GestureKind::Pan));
    env.objc.alloc_object(this, host_object, &mut env.mem)
}
- (NSUInteger)minimumNumberOfTouches {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).min_touches
}
- (())setMinimumNumberOfTouches:(NSUInteger)count {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).min_touches = count.max(1);
}
- (NSUInteger)maximumNumberOfTouches {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).max_touches
}
- (())setMaximumNumberOfTouches:(NSUInteger)count {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).max_touches = count.max(1);
}
- (CGPoint)translationInView:(id)view {
    let host = env.objc.borrow::<UIGestureRecognizerHostObject>(this);
    let translation = difference(host.current_location, host.initial_location);
    convert_vector(env, translation, view, false)
}
- (())setTranslation:(CGPoint)translation inView:(id)view {
    let translation = convert_vector(env, translation, view, true);
    let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this);
    host.initial_location = difference(host.current_location, translation);
    host.velocity = CGPoint::default();
}
- (CGPoint)velocityInView:(id)view {
    let velocity = env.objc.borrow::<UIGestureRecognizerHostObject>(this).velocity;
    convert_vector(env, velocity, view, false)
}

@end

@implementation UIPinchGestureRecognizer: UIGestureRecognizer

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIGestureRecognizerHostObject::new(GestureKind::Pinch));
    env.objc.alloc_object(this, host_object, &mut env.mem)
}
- (CGFloat)scale { env.objc.borrow::<UIGestureRecognizerHostObject>(this).scale }
- (())setScale:(CGFloat)scale {
    let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this);
    if host.scale > 0.0 && scale > 0.0 && scale.is_finite() {
        host.initial_distance *= host.scale / scale;
        host.scale = scale;
        host.scale_velocity = 0.0;
    }
}
- (CGFloat)velocity { env.objc.borrow::<UIGestureRecognizerHostObject>(this).scale_velocity }

@end

@implementation UITapGestureRecognizer: UIGestureRecognizer

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIGestureRecognizerHostObject::new(GestureKind::Tap));
    env.objc.alloc_object(this, host_object, &mut env.mem)
}
- (CGFloat)allowableMovement { env.objc.borrow::<UIGestureRecognizerHostObject>(this).allowable_movement }
- (())setAllowableMovement:(CGFloat)value {
    if value.is_finite() && value >= 0.0 {
        env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).allowable_movement = value;
    }
}

- (NSUInteger)numberOfTapsRequired {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).number_of_taps_required
}
- (())setNumberOfTapsRequired:(NSUInteger)value {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).number_of_taps_required = value;
}
- (NSUInteger)numberOfTouchesRequired {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).number_of_touches_required
}
- (())setNumberOfTouchesRequired:(NSUInteger)value {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).number_of_touches_required = value;
}

@end


@implementation UITextTapRecognizer: UITapGestureRecognizer
@end

@implementation UISwipeGestureRecognizer: UIGestureRecognizer

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIGestureRecognizerHostObject::new(GestureKind::Swipe));
    env.objc.alloc_object(this, host_object, &mut env.mem)
}
- (UISwipeGestureRecognizerDirection)direction {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).direction
}
- (())setDirection:(UISwipeGestureRecognizerDirection)value {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).direction = value;
}
- (NSUInteger)numberOfTouchesRequired {
    env.objc.borrow::<UIGestureRecognizerHostObject>(this).number_of_touches_required
}
- (())setNumberOfTouchesRequired:(NSUInteger)value {
    env.objc.borrow_mut::<UIGestureRecognizerHostObject>(this).number_of_touches_required = value;
}

@end

};

pub(super) fn set_view(env: &mut Environment, recognizer: id, view: id) {
    retain(env, recognizer);
    if env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer).view != view {
        cancel_long_press(env, recognizer);
        cancel_continuous(env, recognizer);
        cancel_discrete(env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer));
    }
    env.objc
        .borrow_mut::<UIGestureRecognizerHostObject>(recognizer)
        .view = view;
    release(env, recognizer);
}

fn delegate_allows_touch(env: &mut Environment, recognizer: id, touch: id) -> bool {
    let delegate = env
        .objc
        .borrow::<UIGestureRecognizerHostObject>(recognizer)
        .delegate;
    if delegate == nil {
        return true;
    }
    let Some(selector) = env
        .objc
        .lookup_selector("gestureRecognizer:shouldReceiveTouch:")
    else {
        return true;
    };
    if msg![env; delegate respondsToSelector:selector] {
        msg_send(env, (delegate, selector, recognizer, touch))
    } else {
        true
    }
}

fn delegate_allows_begin(env: &mut Environment, recognizer: id) -> bool {
    let delegate = env
        .objc
        .borrow::<UIGestureRecognizerHostObject>(recognizer)
        .delegate;
    if delegate == nil {
        return true;
    }
    let Some(selector) = env.objc.lookup_selector("gestureRecognizerShouldBegin:") else {
        return true;
    };
    if msg![env; delegate respondsToSelector:selector] {
        msg_send(env, (delegate, selector, recognizer))
    } else {
        true
    }
}

pub(super) fn touches_began(env: &mut Environment, view: id, touches: id) {
    recognizer_touches(env, view, touches, UITouchPhaseBegan);
}

pub(super) fn touches_moved(env: &mut Environment, view: id, touches: id) {
    recognizer_touches(env, view, touches, UITouchPhaseMoved);
}

pub(super) fn touches_ended(env: &mut Environment, view: id, touches: id) {
    recognizer_touches(env, view, touches, UITouchPhaseEnded);
}

fn recognizer_touches(env: &mut Environment, view: id, touches: id, phase: UITouchPhase) {
    let recognizers = recognizers_in_chain(env, view);
    for &recognizer in &recognizers {
        retain(env, recognizer);
    }
    for recognizer in recognizers {
        let kind = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer).kind;
        match kind {
            GestureKind::Pan | GestureKind::Pinch => {
                continuous_touches(env, recognizer, touches, phase);
            }
            GestureKind::Rotation => match phase {
                UITouchPhaseBegan => two_finger_touches(env, recognizer, touches, 0),
                UITouchPhaseMoved => two_finger_touches(env, recognizer, touches, 1),
                UITouchPhaseEnded => two_finger_touches(env, recognizer, touches, 2),
                _ => {}
            },
            GestureKind::LongPress => match phase {
                UITouchPhaseBegan => long_press_touches(env, recognizer, touches, 0),
                UITouchPhaseMoved => long_press_touches(env, recognizer, touches, 1),
                UITouchPhaseEnded => long_press_touches(env, recognizer, touches, 2),
                _ => cancel_long_press(env, recognizer),
            },
            _ => discrete_touches(env, recognizer, touches, phase),
        }
        release(env, recognizer);
    }
}

fn cancel_discrete(host: &mut UIGestureRecognizerHostObject) {
    if host.kind.is_continuous() || host.kind == GestureKind::LongPress {
        return;
    }
    host.active_touches.clear();
    host.lifted_touches.clear();
    host.previous_tap = None;
    host.completed_taps = 0;
    host.tracking = false;
    host.state = UIGestureRecognizerStatePossible;
}

fn swipe_direction(start: CGPoint, end: CGPoint) -> UISwipeGestureRecognizerDirection {
    let delta = difference(end, start);
    if delta.x.abs().max(delta.y.abs()) < 24.0 {
        0
    } else if delta.x.abs() >= delta.y.abs() {
        if delta.x > 0.0 {
            UISwipeGestureRecognizerDirectionRight
        } else {
            UISwipeGestureRecognizerDirectionLeft
        }
    } else if delta.y > 0.0 {
        UISwipeGestureRecognizerDirectionDown
    } else {
        UISwipeGestureRecognizerDirectionUp
    }
}

// Match each sample to its own contact. A view can accept only one finger
// while a recognizer attached to it receives all fingers, in any set order.
// https://developer.apple.com/documentation/uikit/uitapgesturerecognizer
// https://developer.apple.com/documentation/uikit/uiswipegesturerecognizer
fn update_discrete(
    host: &mut UIGestureRecognizerHostObject,
    touch: id,
    phase: UITouchPhase,
    point: CGPoint,
) -> bool {
    if phase == UITouchPhaseBegan {
        if host.active_touches.is_empty() {
            host.lifted_touches.clear();
            host.state = UIGestureRecognizerStatePossible;
            host.tracking = true;
        }
        host.active_touches.insert(touch, (point, point));
    } else if let Some((start, current)) = host.active_touches.get_mut(&touch) {
        if phase == UITouchPhaseCancelled {
            cancel_discrete(host);
            host.state = UIGestureRecognizerStateFailed;
            return false;
        }
        *current = point;
        if host.kind == GestureKind::Tap
            && !movement_allowed(*start, point, host.allowable_movement)
        {
            host.tracking = false;
        }
        if phase == UITouchPhaseEnded {
            host.lifted_touches.push(host.active_touches.remove(&touch).unwrap());
        }
    } else {
        // A delegate may have rejected this contact at the start.
        return false;
    }

    let count = host.active_touches.len() + host.lifted_touches.len();
    let required = host.number_of_touches_required as usize;
    if !host.tracking || count > required || (!host.lifted_touches.is_empty() && count < required) {
        // Drain the remaining contacts before accepting a fresh gesture.
        host.state = UIGestureRecognizerStateFailed;
        host.lifted_touches.clear();
        host.previous_tap = None;
        host.completed_taps = 0;
        host.tracking = false;
        return false;
    }

    let mut start = CGPoint::default();
    let mut current = CGPoint::default();
    for &(a, b) in host.active_touches.values().chain(&host.lifted_touches) {
        start.x += a.x;
        start.y += a.y;
        current.x += b.x;
        current.y += b.y;
    }
    let centroid = |sum: CGPoint| CGPoint {
        x: sum.x / count as f32,
        y: sum.y / count as f32,
    };
    host.initial_location = centroid(start);
    host.current_location = centroid(current);
    if !host.active_touches.is_empty() {
        return false;
    }

    host.tracking = false;
    let recognized = match host.kind {
        GestureKind::Tap => finish_tap(host, Instant::now()),
        GestureKind::Swipe => {
            // Every contact must swipe far enough in the same direction.
            host.lifted_touches.iter().fold(host.direction, |mask, &(a, b)| {
                mask & swipe_direction(a, b)
            }) != 0
        }
        _ => false,
    };
    host.lifted_touches.clear();
    if recognized {
        host.current_location = host.initial_location;
    } else {
        host.state = UIGestureRecognizerStateFailed;
    }
    recognized
}

fn discrete_touches(env: &mut Environment, recognizer: id, touches: id, phase: UITouchPhase) {
    let host = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer);
    if !host.enabled || host.view == nil {
        return;
    }
    let view = host.view;
    let array: id = msg![env; touches allObjects];
    let count: NSUInteger = msg![env; array count];
    for index in 0..count {
        let touch: id = msg![env; array objectAtIndex:index];
        if phase == UITouchPhaseBegan && !delegate_allows_touch(env, recognizer, touch) {
            continue;
        }
        let point: CGPoint = msg![env; touch locationInView:view];
        let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
        if !host.enabled || host.view != view {
            return;
        }
        if !update_discrete(host, touch, phase, point) {
            continue;
        }

        // A recognizer gated by `-requireGestureRecognizerToFail:` may only
        // recognize while none of its dependencies has begun or recognized.
        let host = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer);
        let superseded = host.required_to_fail.iter().any(|&other| {
            env.objc
                .get_host_object(other)
                .and_then(|host| host.as_any().downcast_ref::<UIGestureRecognizerHostObject>())
                .is_some_and(|host| {
                    matches!(
                        host.state,
                        UIGestureRecognizerStateBegan
                            | UIGestureRecognizerStateChanged
                            | UIGestureRecognizerStateRecognized
                    )
                })
        });
        let allowed = !superseded && delegate_allows_begin(env, recognizer);
        let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
        if allowed && host.enabled && host.view == view {
            host.state = UIGestureRecognizerStateRecognized;
            send_action(env, recognizer);
        } else {
            host.state = UIGestureRecognizerStateFailed;
        }
        return;
    }
}

fn difference(a: CGPoint, b: CGPoint) -> CGPoint {
    CGPoint { x: a.x - b.x, y: a.y - b.y }
}

fn convert_vector(env: &mut Environment, point: CGPoint, view: id, to_window: bool) -> CGPoint {
    if view == nil {
        return point;
    }
    let zero = CGPoint::default();
    let (origin, endpoint) = if to_window {
        let origin: CGPoint = msg![env; view convertPoint:zero toView:nil];
        let endpoint: CGPoint = msg![env; view convertPoint:point toView:nil];
        (origin, endpoint)
    } else {
        let origin: CGPoint = msg![env; view convertPoint:zero fromView:nil];
        let endpoint: CGPoint = msg![env; view convertPoint:point fromView:nil];
        (origin, endpoint)
    };
    difference(endpoint, origin)
}

fn cancel_continuous(env: &mut Environment, recognizer: id) {
    let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
    if !host.kind.is_continuous() {
        return;
    }
    host.active_touches.clear();
    host.tracking = false;
    if matches!(host.state, UIGestureRecognizerStateBegan | UIGestureRecognizerStateChanged) {
        host.state = UIGestureRecognizerStateCancelled;
        send_action(env, recognizer);
    } else {
        host.state = UIGestureRecognizerStateFailed;
    }
}

fn continuous_touches(env: &mut Environment, recognizer: id, touches: id, phase: UITouchPhase) {
    let host = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer);
    if !host.kind.is_continuous() || !host.enabled {
        return;
    }
    let array: id = msg![env; touches allObjects];
    let count: NSUInteger = msg![env; array count];
    let mut timestamp = 0.0_f64;
    for index in 0..count {
        let touch: id = msg![env; array objectAtIndex:index];
        if phase == UITouchPhaseBegan && !delegate_allows_touch(env, recognizer, touch) {
            continue;
        }
        let point: CGPoint = msg![env; touch locationInView:nil];
        let time: f64 = msg![env; touch timestamp];
        let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
        timestamp = timestamp.max(time);
        if phase == UITouchPhaseBegan {
            if host.active_touches.is_empty() {
                host.state = UIGestureRecognizerStatePossible;
                host.tracking = true;
                host.initial_distance = 0.0;
                host.scale = 1.0;
                host.velocity = CGPoint::default();
                host.scale_velocity = 0.0;
            }
            host.active_touches.insert(touch, (point, point));
        } else if let Some(tracked) = host.active_touches.get_mut(&touch) {
            if phase == UITouchPhaseCancelled {
                cancel_continuous(env, recognizer);
                return;
            }
            tracked.1 = point;
            if phase == UITouchPhaseEnded {
                host.active_touches.remove(&touch);
            }
        }
    }

    let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
    if !host.tracking {
        return;
    }
    let active = matches!(host.state, UIGestureRecognizerStateBegan | UIGestureRecognizerStateChanged);
    let fingers = host.active_touches.len() as NSUInteger;
    if fingers > host.max_touches {
        cancel_continuous(env, recognizer);
        return;
    }
    if fingers < host.min_touches {
        if phase == UITouchPhaseEnded {
            host.state = if active { UIGestureRecognizerStateRecognized } else { UIGestureRecognizerStateFailed };
            host.tracking = false;
            if active {
                if timestamp - host.previous_sample_time > 0.15 {
                    host.velocity = CGPoint::default();
                    host.scale_velocity = 0.0;
                }
                send_action(env, recognizer);
            }
        }
        return;
    }

    let mut points = host.active_touches.values().map(|&(_, point)| point);
    let first = points.next().unwrap();
    let second = points.next().unwrap_or(first);
    let pinch = host.kind == GestureKind::Pinch;
    let separation = difference(first, second);
    let distance = separation.x.hypot(separation.y);
    let sum = host.active_touches.values().fold(CGPoint::default(), |sum, &(_, point)| {
        CGPoint { x: sum.x + point.x, y: sum.y + point.y }
    });
    let current = CGPoint { x: sum.x / fingers as f32, y: sum.y / fingers as f32 };
    if phase == UITouchPhaseBegan {
        if !active {
            host.initial_location = current;
            host.initial_distance = distance;
        } else {
            let translation = difference(host.current_location, host.initial_location);
            host.initial_location = difference(current, translation);
        }
        host.current_location = current;
        host.previous_sample_time = timestamp;
        return;
    }

    if phase != UITouchPhaseMoved {
        return;
    }
    let elapsed = (timestamp - host.previous_sample_time) as f32;
    let delta = difference(current, host.current_location);
    host.current_location = current;
    if elapsed > 0.0 {
        host.velocity = CGPoint { x: delta.x / elapsed, y: delta.y / elapsed };
    }
    if pinch && host.initial_distance > 0.0 {
        let scale = distance / host.initial_distance;
        if elapsed > 0.0 {
            host.scale_velocity = (scale - host.scale) / elapsed;
        }
        host.scale = scale;
    }
    host.previous_sample_time = timestamp;
    if active {
        host.state = UIGestureRecognizerStateChanged;
        send_action(env, recognizer);
        return;
    }
    let moved = if pinch {
        host.initial_distance > 0.0 && (distance - host.initial_distance).abs() > 2.0
    } else {
        !movement_allowed(host.initial_location, current, 6.0)
    };
    if moved {
        let allowed = delegate_allows_begin(env, recognizer);
        let host = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
        if !allowed || !host.enabled || !host.tracking {
            host.state = UIGestureRecognizerStateFailed;
            host.tracking = false;
            return;
        }
        host.state = UIGestureRecognizerStateBegan;
        if host.cancels_touches_in_view {
            let touches: Vec<_> = host.active_touches.keys().copied().collect();
            super::ui_touch::cancel_for_gesture(env, &touches);
        }
        send_action(env, recognizer);
    }
}

// A recognizer on a container observes touches hitting any descendant.
fn recognizers_in_chain(env: &mut Environment, mut view: id) -> Vec<id> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while view != nil && seen.insert(view) {
        for r in super::ui_view::gesture_recognizers(env, view) {
            if !result.contains(&r) { result.push(r); }
        }
        view = msg![env; view superview];
    }
    result
}

fn stop_press_timer(env: &mut Environment, recognizer: id) {
    let timer = std::mem::replace(&mut env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer).press_timer, nil);
    if timer != nil {
        () = msg![env; timer invalidate];
        release(env, timer);
    }
}

fn cancel_long_press(env: &mut Environment, recognizer: id) {
    let h = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer);
    if h.kind != GestureKind::LongPress { return; }
    retain(env, recognizer);
    stop_press_timer(env, recognizer);
    let h = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
    let active = matches!(h.state, 1 | 2);
    h.state = if active { 4 } else { UIGestureRecognizerStateFailed };
    h.active_touches.clear();
    h.completed_taps = 0;
    h.previous_tap = None;
    h.press_started = None;
    h.tracking = false;
    if active { send_action(env, recognizer); }
    release(env, recognizer);
}

// Use the same inter-tap window as long presses preceded by taps.
fn finish_tap(host: &mut UIGestureRecognizerHostObject, now: Instant) -> bool {
    let location = host.current_location;
    let limit = host.allowable_movement;
    if !movement_allowed(host.initial_location, location, limit) {
        host.previous_tap = None;
        host.completed_taps = 0;
        return false;
    }
    let first = host.previous_tap.filter(|&(when, at)| {
        now.duration_since(when) <= Duration::from_millis(300)
            && movement_allowed(at, host.initial_location, limit)
    });
    if let Some((_, at)) = first {
        host.completed_taps += 1;
        // A multi-tap gesture reports the centroid of the first tap.
        host.initial_location = at;
    } else {
        host.completed_taps = 1;
    }
    if host.completed_taps < host.number_of_taps_required {
        host.previous_tap = Some((now, host.initial_location));
        return false;
    }
    host.completed_taps = 0;
    host.previous_tap = None;
    true
}

#[test]
fn tap_movement_and_repetition() {
    let mut tap = UIGestureRecognizerHostObject::new(GestureKind::Tap);
    tap.number_of_taps_required = 2;
    tap.allowable_movement = 3.0;
    let now = Instant::now();
    tap.current_location.x = 4.0;
    assert!(!finish_tap(&mut tap, now));
    tap.current_location.x = 2.0;
    assert!(!finish_tap(&mut tap, now));
    assert!(finish_tap(&mut tap, now + Duration::from_millis(100)));
    assert!(!finish_tap(&mut tap, now + Duration::from_secs(1)));
    assert!(!finish_tap(&mut tap, now + Duration::from_secs(2)));
}

// https://developer.apple.com/documentation/uikit/uiswipegesturerecognizer/numberoftouchesrequired
#[test]
fn swipe_never_uses_another_fingers_start_position() {
    let mut swipe = UIGestureRecognizerHostObject::new(GestureKind::Swipe);
    let a = id::from_bits(1);
    let b = id::from_bits(2);
    let point = |x| CGPoint { x, y: 10.0 };
    for count in [1, 2] {
        swipe.number_of_touches_required = count;
        assert!(!update_discrete(&mut swipe, a, UITouchPhaseBegan, point(120.0)));
        assert!(!update_discrete(&mut swipe, b, UITouchPhaseBegan, point(20.0)));
        assert!(!update_discrete(&mut swipe, a, UITouchPhaseEnded, point(120.0)));
        assert!(!update_discrete(&mut swipe, b, UITouchPhaseEnded, point(20.0)));
        assert_eq!(swipe.state, UIGestureRecognizerStateFailed);
    }
    assert!(!update_discrete(&mut swipe, a, UITouchPhaseBegan, point(120.0)));
    assert!(!update_discrete(&mut swipe, b, UITouchPhaseBegan, point(20.0)));
    assert!(!update_discrete(&mut swipe, b, UITouchPhaseEnded, point(60.0)));
    assert!(update_discrete(&mut swipe, a, UITouchPhaseEnded, point(160.0)));
    assert_eq!({ swipe.current_location.x }, 70.0);
}

// https://developer.apple.com/documentation/uikit/uitapgesturerecognizer/numberoftouchesrequired
#[test]
fn tap_requires_overlapping_contacts_and_resets_on_cancel() {
    let mut tap = UIGestureRecognizerHostObject::new(GestureKind::Tap);
    tap.number_of_touches_required = 2;
    let a = id::from_bits(1);
    let b = id::from_bits(2);
    let left = CGPoint { x: 10.0, y: 0.0 };
    let right = CGPoint { x: 50.0, y: 0.0 };
    assert!(!update_discrete(&mut tap, a, UITouchPhaseBegan, left));
    assert!(!update_discrete(&mut tap, b, UITouchPhaseEnded, right));
    assert!(!update_discrete(&mut tap, a, UITouchPhaseEnded, left));
    assert_eq!(tap.state, UIGestureRecognizerStateFailed);
    assert!(!update_discrete(&mut tap, a, UITouchPhaseBegan, left));
    assert!(!update_discrete(&mut tap, b, UITouchPhaseBegan, right));
    assert!(!update_discrete(&mut tap, a, UITouchPhaseCancelled, left));
    assert!(!update_discrete(&mut tap, b, UITouchPhaseEnded, right));
    assert!(tap.active_touches.is_empty());
    assert!(!tap.tracking);
    assert!(!update_discrete(&mut tap, b, UITouchPhaseBegan, right));
    assert!(!update_discrete(&mut tap, a, UITouchPhaseBegan, left));
    assert!(!update_discrete(&mut tap, a, UITouchPhaseEnded, left));
    assert!(update_discrete(&mut tap, b, UITouchPhaseEnded, right));
    assert_eq!({ tap.current_location.x }, 30.0);
    tap.number_of_taps_required = 2;
    let now = Instant::now();
    assert!(!finish_tap(&mut tap, now));
    tap.initial_location.x += 1.0;
    assert!(finish_tap(&mut tap, now + Duration::from_millis(100)));
    assert_eq!({ tap.initial_location.x }, 30.0);
}

fn movement_allowed(a: CGPoint, b: CGPoint, limit: CGFloat) -> bool {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy <= limit * limit
}

/// Routes a touch cancellation to the recognizers on `view`. UIKit moves a
/// gesture that was already under way to `Cancelled` and sends its action one
/// last time; a gesture that had not started simply fails.
pub(super) fn touches_cancelled(env: &mut Environment, view: id, touches: id) {
    if view == nil {
        return;
    }
    let recognizers = recognizers_in_chain(env, view);
    for &recognizer in &recognizers { retain(env, recognizer); }
    for &recognizer in &recognizers {
        continuous_touches(env, recognizer, touches, UITouchPhaseCancelled);
        let (was_active, was_touched) = {
            let host = env
                .objc
                .borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
            let active = matches!(
                host.state,
                UIGestureRecognizerStateBegan | UIGestureRecognizerStateChanged
            );
            // Recognizers that never saw these touches keep their state.
            let touched = host.tracking || active;
            if touched {
                host.state = if active {
                    UIGestureRecognizerStateCancelled
                } else {
                    UIGestureRecognizerStateFailed
                };
                host.tracking = false;
                host.active_touches.clear();
                host.press_started = None;
                host.completed_taps = 0;
                host.previous_tap = None;
            }
            (active, touched)
        };
        if was_touched {
            stop_press_timer(env, recognizer);
        }
        if was_active {
            send_action(env, recognizer);
        }
    }
    for recognizer in recognizers { release(env, recognizer); }
}

fn long_press_timer(env: &mut Environment, recognizer: id, timer: id) {
    let h = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer);
    if h.press_timer != timer { return; }
    let ready = h.enabled && h.view != nil && h.tracking && h.state == 0
        && h.active_touches.len() == h.number_of_touches_required as usize;
    stop_press_timer(env, recognizer);
    if !ready || !delegate_allows_begin(env, recognizer) {
        env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer).state = UIGestureRecognizerStateFailed;
        return;
    }
    // Delegate code may have detached or disabled the recognizer.
    let h = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
    if !h.enabled || h.view == nil || !h.tracking { return; }
    h.state = UIGestureRecognizerStateBegan; // While the finger is still down.
    h.completed_taps = 0;
    h.previous_tap = None;
    let cancel = h.cancels_touches_in_view;
    let touches: Vec<id> = h.active_touches.keys().copied().collect();
    if cancel { super::ui_touch::cancel_for_gesture(env, &touches); }
    send_action(env, recognizer);
}

fn pair_distance_and_angle(a: CGPoint, b: CGPoint) -> (CGFloat, CGFloat) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    ((dx * dx + dy * dy).sqrt(), dy.atan2(dx))
}

/// Wraps an angle into (-pi, pi], so a rotation past half a turn keeps the
/// sign a guest expects instead of jumping by a full turn.
fn wrapped_angle(angle: CGFloat) -> CGFloat {
    let full_turn = 2.0 * std::f32::consts::PI;
    let mut angle = angle % full_turn;
    if angle > std::f32::consts::PI {
        angle -= full_turn;
    }
    if angle < -std::f32::consts::PI {
        angle += full_turn;
    }
    angle
}

/// Change per second since the previous event, clamped to a millisecond so a
/// pair of events in the same tick cannot divide by zero.
fn velocity_per_second(now: Instant, last: Option<Instant>, delta: CGFloat) -> CGFloat {
    match last {
        Some(last) => {
            let seconds = now.duration_since(last).as_secs_f64().max(0.001) as CGFloat;
            delta / seconds
        }
        None => 0.0,
    }
}

fn two_finger_touches(env: &mut Environment, recognizer: id, touches: id, phase: u8) {
    retain(env, recognizer);
    two_finger_touches_inner(env, recognizer, touches, phase);
    release(env, recognizer);
}

fn two_finger_touches_inner(env: &mut Environment, recognizer: id, touches: id, phase: u8) {
    let h = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer);
    if !h.enabled { return; }
    let view = h.view;
    let array: id = msg![env; touches allObjects];
    let count: NSUInteger = msg![env; array count];
    for i in 0..count {
        let touch: id = msg![env; array objectAtIndex:i];
        if phase == 0 && !delegate_allows_touch(env, recognizer, touch) { continue; }
        let point: CGPoint = msg![env; touch locationInView:view];
        let h = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
        if phase == 0 {
            h.active_touches.insert(touch, (point, point));
        } else if let Some((_, current)) = h.active_touches.get_mut(&touch) {
            *current = point;
        }
        if phase == 2 {
            h.active_touches.remove(&touch);
        }
    }

    let h = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
    if h.active_touches.len() < 2 {
        let was_active = h.state == UIGestureRecognizerStateBegan
            || h.state == UIGestureRecognizerStateChanged;
        if phase == 2 {
            h.state = if was_active {
                UIGestureRecognizerStateRecognized
            } else {
                UIGestureRecognizerStateFailed
            };
            h.active_touches.clear();
            h.tracking = false;
        }
        let active = h.enabled && was_active && h.state == UIGestureRecognizerStateRecognized;
        if active { send_action(env, recognizer); }
        return;
    }

    // Two touches: use their distance and angle. Order the pair so the
    // sign of the rotation does not flip between events.
    let mut points: Vec<CGPoint> =
        h.active_touches.values().map(|&(_, current)| current).collect();
    points.sort_by(|a, b| {
        let (ax, ay) = (a.x, a.y);
        let (bx, by) = (b.x, b.y);
        ax.partial_cmp(&bx)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(ay.partial_cmp(&by).unwrap_or(std::cmp::Ordering::Equal))
    });
    let (distance, angle) = pair_distance_and_angle(points[0], points[1]);
    let now = Instant::now();
    if phase == 0 {
        h.pinch_scale = 1.0;
        h.pinch_velocity = 0.0;
        h.pinch_start_distance = distance;
        h.rotation = 0.0;
        h.rotation_velocity = 0.0;
        h.rotation_start_angle = angle;
        h.two_finger_last_move = Some(now);
        h.two_finger_last_distance = distance;
        h.two_finger_last_angle = angle;
        h.state = UIGestureRecognizerStateBegan;
        h.tracking = true;
    } else if phase == 1 {
        if h.pinch_start_distance > 0.0 {
            h.pinch_scale = distance / h.pinch_start_distance;
        }
        h.rotation = wrapped_angle(angle - h.rotation_start_angle);
        h.pinch_velocity = velocity_per_second(
            now,
            h.two_finger_last_move,
            distance - h.two_finger_last_distance,
        );
        // The raw angles jump by a full turn at +-pi, so velocity uses the
        // wrapped difference instead.
        h.rotation_velocity = velocity_per_second(
            now,
            h.two_finger_last_move,
            wrapped_angle(angle - h.two_finger_last_angle),
        );
        h.two_finger_last_move = Some(now);
        h.two_finger_last_distance = distance;
        h.two_finger_last_angle = angle;
        h.state = UIGestureRecognizerStateChanged;
    }
    let dispatch = phase != 2;
    if dispatch { send_action(env, recognizer); }
}

fn long_press_touches(env: &mut Environment, recognizer: id, touches: id, phase: u8) {
    retain(env, recognizer);
    long_press_touches_inner(env, recognizer, touches, phase);
    release(env, recognizer);
}

fn long_press_touches_inner(env: &mut Environment, recognizer: id, touches: id, phase: u8) {
    let h = env.objc.borrow::<UIGestureRecognizerHostObject>(recognizer);
    if !h.enabled { return; }
    let view = h.view;
    let array: id = msg![env; touches allObjects];
    let count: NSUInteger = msg![env; array count];
    let mut failed = false;
    for i in 0..count {
        let touch: id = msg![env; array objectAtIndex:i];
        if phase == 0 && !delegate_allows_touch(env, recognizer, touch) { continue; }
        let point: CGPoint = msg![env; touch locationInView:view];
        let h = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
        if phase == 0 {
            if h.active_touches.is_empty() {
                let follows_tap = h.previous_tap.map(|(when, at)|
                    when.elapsed() <= Duration::from_millis(300) && movement_allowed(at, point, h.allowable_movement)
                ).unwrap_or(false);
                if !follows_tap { h.completed_taps = 0; }
                h.press_started = Some(Instant::now());
                h.state = 0;
                h.tracking = true;
            }
            h.active_touches.insert(touch, (point, point));
        } else if let Some((start, current)) = h.active_touches.get_mut(&touch) {
            *current = point;
            // Once recognised, motion reports Changed rather than failing.
            if h.state == 0 && !movement_allowed(*start, point, h.allowable_movement) { failed = true; }
        }
        if phase == 2 { h.active_touches.remove(&touch); }
    }
    let h = env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer);
    let n = h.active_touches.len();
    if n > 0 {
        let (x, y) = h.active_touches.values().fold((0.0, 0.0), |(x, y), (_, p)| (x + p.x, y + p.y));
        h.current_location = CGPoint { x: x / n as f32, y: y / n as f32 };
    }
    if n > h.number_of_touches_required as usize { failed = true; }
    let active = matches!(h.state, 1 | 2);
    if failed {
        cancel_long_press(env, recognizer);
    } else if phase == 2 && n < h.number_of_touches_required as usize {
        if !active && h.tracking && h.number_of_taps_required > 0
            && h.press_started.map(|at| at.elapsed() <= Duration::from_millis(300)).unwrap_or(false) {
            h.completed_taps = (h.completed_taps + 1).min(h.number_of_taps_required);
            h.previous_tap = Some((Instant::now(), h.current_location));
        }
        h.tracking = false;
        h.state = if active {
            UIGestureRecognizerStateRecognized
        } else {
            UIGestureRecognizerStateFailed
        };
        stop_press_timer(env, recognizer);
        if active { send_action(env, recognizer); }
    } else if active && phase == 1 {
        h.state = UIGestureRecognizerStateChanged;
        send_action(env, recognizer);
    } else if h.state == 0 && h.tracking && h.press_timer == nil && n == h.number_of_touches_required as usize
        && h.completed_taps == h.number_of_taps_required {
        let duration = h.minimum_press_duration;
        let selector = env
            .objc
            .lookup_selector_or_register("_touchHLE_longPressTimer:", &mut env.mem);
        let timer: id = msg_class![env; NSTimer scheduledTimerWithTimeInterval:duration target:recognizer selector:selector userInfo:nil repeats:false];
        retain(env, timer);
        env.objc.borrow_mut::<UIGestureRecognizerHostObject>(recognizer).press_timer = timer;
    }
}

#[cfg(test)]
mod long_press_tests {
    use super::*;
    #[test]
    fn defaults_and_motion_threshold() {
        let h = UIGestureRecognizerHostObject::new(GestureKind::LongPress);
        assert_eq!(h.minimum_press_duration, 0.5);
        assert_eq!(h.number_of_taps_required, 0);
        assert_eq!(h.number_of_touches_required, 1);
        assert!(h.press_timer == nil);
        assert!(movement_allowed(CGPoint { x: 0.0, y: 0.0 }, CGPoint { x: 6.0, y: 8.0 }, h.allowable_movement));
        assert!(!movement_allowed(CGPoint { x: 0.0, y: 0.0 }, CGPoint { x: 6.0, y: 8.1 }, h.allowable_movement));
    }
}

#[cfg(test)]
mod two_finger_tests {
    use super::*;

    #[test]
    fn distance_and_angle_follow_the_touch_pair() {
        let (distance, angle) = pair_distance_and_angle(
            CGPoint { x: 0.0, y: 0.0 },
            CGPoint { x: 3.0, y: 4.0 },
        );
        assert_eq!(distance, 5.0);
        assert!((angle - 4.0f32.atan2(3.0)).abs() < 1e-6);

        let (_, down) = pair_distance_and_angle(
            CGPoint { x: 0.0, y: 0.0 },
            CGPoint { x: 0.0, y: 1.0 },
        );
        assert!((down - std::f32::consts::FRAC_PI_2).abs() < 1e-6);

        // Swapping the pair flips the angle, hence the sort in the caller.
        let (_, flipped) = pair_distance_and_angle(
            CGPoint { x: 3.0, y: 4.0 },
            CGPoint { x: 0.0, y: 0.0 },
        );
        assert!(flipped < 0.0);
    }

    #[test]
    fn velocity_is_change_per_second_since_the_previous_event() {
        let now = Instant::now();
        let last = Some(now - Duration::from_secs(2));
        assert_eq!(velocity_per_second(now, last, 4.0), 2.0);
        assert_eq!(velocity_per_second(now, last, -4.0), -2.0);
        // Two events in the same tick cannot produce an infinite velocity.
        let last = Some(now);
        assert!((velocity_per_second(now, last, 1.0) - 1000.0).abs() < 0.01);
        assert_eq!(velocity_per_second(now, None, 1.0), 0.0);
        // An angle crossing +-pi is a small step, not a whole turn.
        let last = Some(now - Duration::from_secs(1));
        let delta = wrapped_angle(-3.0 - 3.0);
        assert!((velocity_per_second(now, last, delta) - (2.0 * std::f32::consts::PI - 6.0)).abs() < 1e-4);
    }

    #[test]
    fn rotation_wraps_at_half_a_turn() {
        let almost = std::f32::consts::PI - 0.1;
        assert!((wrapped_angle(almost + 0.2) - (-(std::f32::consts::PI - 0.1))).abs() < 1e-5);
        assert!((wrapped_angle(0.5) - 0.5).abs() < 1e-6);
        assert!((wrapped_angle(-0.5) + 0.5).abs() < 1e-6);
    }
}
