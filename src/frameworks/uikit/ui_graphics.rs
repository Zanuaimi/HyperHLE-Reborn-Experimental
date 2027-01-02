/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIGraphics.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_graphics::blend_mode::CGBlendMode;
use crate::frameworks::core_graphics::cg_bitmap_context::{
    CGBitmapContextCreate, CGBitmapContextCreateImage,
};
use crate::frameworks::core_graphics::cg_context::{
    CGContextClearRect, CGContextClipToRect, CGContextFillRect, CGContextRef, CGContextRelease,
    CGContextRestoreGState, CGContextRetain, CGContextSaveGState, CGContextScaleCTM,
    CGContextSetBlendMode, CGContextTranslateCTM,
};
use crate::frameworks::core_graphics::cg_image::{
    kCGImageAlphaNoneSkipFirst, kCGImageAlphaPremultipliedFirst, kCGImageByteOrder32Little,
    CGImageRelease,
};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::mem::{MutVoidPtr, Ptr};
use crate::objc::{id, msg_class, nil};
use crate::{Environment, ThreadId};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct State {
    context_stacks: HashMap<ThreadId, Vec<(CGContextRef, Option<CGFloat>)>>,
    /// Page size while a PDF context is open; `None` otherwise.
    pub(super) pdf_bounds: Option<CGRect>,
}

/// `kCGBlendModeClear` and `kCGBlendModeCopy`. Clear replaces the rect with
/// transparency; Copy replaces it with the fill colour. Other modes still
/// draw normally because the renderer only distinguishes Copy from the rest.
const kCGBlendModeClear: i32 = 16;
const kCGBlendModeCopy: i32 = 17;

/// Largest offscreen bitmap we will allocate (256 MiB). A garbage size from
/// the guest must not exhaust host memory.
const MAX_IMAGE_BYTES: f64 = 256.0 * 1024.0 * 1024.0;

// MARK: - Context stack

pub fn UIGraphicsPushContext(env: &mut Environment, context: CGContextRef) {
    push_context(env, context, None);
}

fn push_context(env: &mut Environment, context: CGContextRef, image_scale: Option<CGFloat>) {
    CGContextRetain(env, context);
    env.framework_state
        .uikit
        .ui_graphics
        .context_stacks
        .entry(env.current_thread)
        .or_default()
        .push((context, image_scale));
}

pub fn UIGraphicsPopContext(env: &mut Environment) {
    let stacks = &mut env.framework_state.uikit.ui_graphics.context_stacks;
    let Some(stack) = stacks.get_mut(&env.current_thread) else {
        return;
    };
    let entry = stack.pop();
    if stack.is_empty() {
        stacks.remove(&env.current_thread);
    }
    if let Some((context, _)) = entry {
        CGContextRelease(env, context);
    }
}

fn current_context(env: &Environment) -> Option<(CGContextRef, Option<CGFloat>)> {
    env.framework_state
        .uikit
        .ui_graphics
        .context_stacks
        .get(&env.current_thread)?
        .last()
        .copied()
}

pub fn UIGraphicsGetCurrentContext(env: &mut Environment) -> CGContextRef {
    current_context(env).map_or(nil, |(context, _)| context)
}

// MARK: - Image context

/// https://developer.apple.com/documentation/uikit/uigraphicsbeginimagecontextwithoptions(_:_:_:)
pub fn UIGraphicsBeginImageContextWithOptions(
    env: &mut Environment,
    size: CGSize,
    opaque: bool,
    scale: CGFloat,
) {
    let scale = if scale == 0.0 {
        super::ui_screen::screen_scale(env)
    } else {
        scale
    };
    let (w, h) = (f64::from(size.width) * f64::from(scale), f64::from(size.height) * f64::from(scale));
    // `!(x >= 1.0)` also rejects NaN. Caps a garbage guest size.
    if !(w >= 1.0 && h >= 1.0) || w * h * 4.0 > MAX_IMAGE_BYTES {
        log!("Warning: UIGraphicsBeginImageContextWithOptions: unusable size, skipping");
        return;
    }
    let width = (size.width * scale).ceil() as u32;
    let height = (size.height * scale).ceil() as u32;
    let alpha = if opaque {
        kCGImageAlphaNoneSkipFirst
    } else {
        kCGImageAlphaPremultipliedFirst
    };
    let context = match width.checked_mul(4) {
        Some(stride) if width > 0 && height > 0 && stride.checked_mul(height).is_some() => {
            CGBitmapContextCreate(
                env,
                MutVoidPtr::null(),
                width,
                height,
                8,
                stride,
                nil,
                kCGImageByteOrder32Little | alpha,
            )
        }
        _ => nil,
    };
    if !context.is_null() {
        CGContextTranslateCTM(env, context, 0.0, height as CGFloat);
        CGContextScaleCTM(env, context, scale, -scale);
    }
    push_context(env, context, Some(scale));
    CGContextRelease(env, context);
}

fn UIGraphicsBeginImageContext(env: &mut Environment, size: CGSize) {
    UIGraphicsBeginImageContextWithOptions(env, size, false, 1.0);
}

/// Snapshot the current image context as a UIImage.
pub fn UIGraphicsGetImageFromCurrentImageContext(env: &mut Environment) -> id {
    let Some((context, Some(scale))) = current_context(env) else {
        return nil;
    };
    if context.is_null() {
        return nil;
    }
    let cg_image = CGBitmapContextCreateImage(env, context);
    let ui_image: id =
        msg_class![env; UIImage imageWithCGImage:cg_image scale:scale orientation:0i32];
    CGImageRelease(env, cg_image);
    ui_image
}

pub fn UIGraphicsEndImageContext(env: &mut Environment) {
    if matches!(current_context(env), Some((_, Some(_)))) {
        UIGraphicsPopContext(env);
    }
}

// MARK: - PDF context (stubs: no PDF is ever produced)

fn UIGraphicsBeginPDFContextToFile(
    env: &mut Environment,
    _path: id, // NSString*
    bounds: CGRect,
    _document_info: id, // NSDictionary*
) {
    log_dbg!("UIGraphicsBeginPDFContextToFile: unsupported, drawing offscreen");
    begin_pdf_context(env, bounds);
}

fn UIGraphicsBeginPDFContextToData(
    env: &mut Environment,
    _data: id, // NSMutableData*
    bounds: CGRect,
    _document_info: id, // NSDictionary*
) {
    log_dbg!("UIGraphicsBeginPDFContextToData: unsupported, drawing offscreen");
    begin_pdf_context(env, bounds);
}

/// Push a detached bitmap so PDF drawing cannot land on the screen.
fn begin_pdf_context(env: &mut Environment, bounds: CGRect) {
    env.framework_state.uikit.ui_graphics.pdf_bounds = None;
    UIGraphicsBeginImageContextWithOptions(env, bounds.size, false, 1.0);
    if UIGraphicsGetCurrentContext(env).is_null() {
        return;
    }
    env.framework_state.uikit.ui_graphics.pdf_bounds = Some(bounds);
}

fn UIGraphicsEndPDFContext(env: &mut Environment) {
    log_dbg!("UIGraphicsEndPDFContext: unsupported");
    let state = &mut env.framework_state.uikit.ui_graphics;
    if state.pdf_bounds.take().is_some() {
        UIGraphicsEndImageContext(env);
    }
}

fn UIGraphicsBeginPDFPage(_env: &mut Environment) {
    log_dbg!("UIGraphicsBeginPDFPage: unsupported");
}

fn UIGraphicsBeginPDFPageWithInfo(
    _env: &mut Environment,
    _bounds: CGRect,
    _page_info: id, // NSDictionary*
) {
    log_dbg!("UIGraphicsBeginPDFPageWithInfo: unsupported");
}

fn UIGraphicsGetPDFContextBounds(env: &mut Environment) -> CGRect {
    env.framework_state
        .uikit
        .ui_graphics
        .pdf_bounds
        .unwrap_or_default()
}

// Annotation calls: with no PDF being produced there is nothing to annotate.

fn UIGraphicsSetPDFContextURLForRect(
    _env: &mut Environment,
    _url: id, // NSURL*
    _rect: CGRect,
) {
    log_dbg!("UIGraphicsSetPDFContextURLForRect: unsupported");
}

fn UIGraphicsAddPDFContextDestinationAtPoint(
    _env: &mut Environment,
    _name: id, // NSString*
    _point: CGPoint,
) {
    log_dbg!("UIGraphicsAddPDFContextDestinationAtPoint: unsupported");
}

fn UIGraphicsSetPDFContextDestinationForRect(
    _env: &mut Environment,
    _name: id, // NSString*
    _rect: CGRect,
) {
    log_dbg!("UIGraphicsSetPDFContextDestinationForRect: unsupported");
}

// MARK: - Rect helpers

/// Fills, or clears for `kCGBlendModeClear`, using the current context.
fn paint_rect(env: &mut Environment, rect: CGRect, blend_mode: i32) {
    let ctx = UIGraphicsGetCurrentContext(env);
    if ctx.is_null() {
        return;
    }
    if blend_mode == kCGBlendModeClear {
        CGContextClearRect(env, ctx, rect);
    } else if blend_mode == kCGBlendModeCopy {
        // Copy must replace the destination, not alpha-blend over it.
        CGContextSaveGState(env, ctx);
        CGContextSetBlendMode(env, ctx, kCGBlendModeCopy);
        CGContextFillRect(env, ctx, rect);
        CGContextRestoreGState(env, ctx);
    } else {
        CGContextFillRect(env, ctx, rect);
    }
}

/// The 1-point-wide bands that make up a frame drawn inside `rect`. The side
/// bands stop short of the corners so no pixel is painted twice (which would
/// show with a translucent colour). Empty for a rect with no area.
fn frame_bands(rect: CGRect) -> Vec<CGRect> {
    let (x, y) = (rect.origin.x, rect.origin.y);
    let (w, h) = (rect.size.width, rect.size.height);
    // `!(w > 0.0)` also rejects NaN.
    if !(w > 0.0 && h > 0.0) {
        return Vec::new();
    }
    let r = |x: CGFloat, y: CGFloat, w: CGFloat, h: CGFloat| CGRect {
        origin: CGPoint { x, y },
        size: CGSize {
            width: w,
            height: h,
        },
    };
    // Too thin to hold a hollow frame: paint the whole rect.
    if w <= 2.0 || h <= 2.0 {
        return vec![r(x, y, w, h)];
    }
    vec![
        r(x, y, w, 1.0),
        r(x, y + h - 1.0, w, 1.0),
        r(x, y + 1.0, 1.0, h - 2.0),
        r(x + w - 1.0, y + 1.0, 1.0, h - 2.0),
    ]
}

fn UIRectFill(env: &mut Environment, rect: CGRect) {
    paint_rect(env, rect, 0);
}

fn UIRectFillUsingBlendMode(
    env: &mut Environment,
    rect: CGRect,
    blend_mode: i32, // CGBlendMode
) {
    paint_rect(env, rect, blend_mode);
}

/// Draws a 1-point frame inside `rect` in the current fill colour.
fn UIRectFrame(env: &mut Environment, rect: CGRect) {
    for band in frame_bands(rect) {
        paint_rect(env, band, 0);
    }
}

fn UIRectFrameUsingBlendMode(
    env: &mut Environment,
    rect: CGRect,
    blend_mode: i32, // CGBlendMode
) {
    for band in frame_bands(rect) {
        paint_rect(env, band, blend_mode);
    }
}

fn UIRectClip(env: &mut Environment, rect: CGRect) {
    let ctx = UIGraphicsGetCurrentContext(env);
    if ctx.is_null() {
        return;
    }
    CGContextClipToRect(env, ctx, rect);
}

pub const FUNCTIONS: FunctionExports = &[
    // Context stack
    export_c_func!(UIGraphicsPushContext(_)),
    export_c_func!(UIGraphicsPopContext()),
    export_c_func!(UIGraphicsGetCurrentContext()),
    // Image context
    export_c_func!(UIGraphicsBeginImageContext(_)),
    export_c_func!(UIGraphicsBeginImageContextWithOptions(_, _, _)),
    export_c_func!(UIGraphicsGetImageFromCurrentImageContext()),
    export_c_func!(UIGraphicsEndImageContext()),
    // PDF context stubs
    export_c_func!(UIGraphicsBeginPDFContextToFile(_, _, _)),
    export_c_func!(UIGraphicsBeginPDFContextToData(_, _, _)),
    export_c_func!(UIGraphicsEndPDFContext()),
    export_c_func!(UIGraphicsBeginPDFPage()),
    export_c_func!(UIGraphicsBeginPDFPageWithInfo(_, _)),
    export_c_func!(UIGraphicsGetPDFContextBounds()),
    export_c_func!(UIGraphicsSetPDFContextURLForRect(_, _)),
    export_c_func!(UIGraphicsAddPDFContextDestinationAtPoint(_, _)),
    export_c_func!(UIGraphicsSetPDFContextDestinationForRect(_, _)),
    // Rect helpers
    export_c_func!(UIRectFill(_)),
    export_c_func!(UIRectFillUsingBlendMode(_, _)),
    export_c_func!(UIRectFrame(_)),
    export_c_func!(UIRectFrameUsingBlendMode(_, _)),
    export_c_func!(UIRectClip(_)),
];

#[cfg(test)]
mod tests {
    use super::frame_bands;
    use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> CGRect {
        CGRect {
            origin: CGPoint { x, y },
            size: CGSize {
                width: w,
                height: h,
            },
        }
    }

    #[test]
    fn frame_bands_trace_the_inside_edge() {
        let bands = frame_bands(rect(0.0, 0.0, 10.0, 8.0));
        assert_eq!(bands.len(), 4);
        assert_eq!((bands[0].origin.x, bands[0].origin.y), (0.0, 0.0));
        assert_eq!((bands[0].size.width, bands[0].size.height), (10.0, 1.0));
        assert_eq!((bands[1].origin.x, bands[1].origin.y), (0.0, 7.0));
        assert_eq!((bands[2].origin.x, bands[2].origin.y), (0.0, 1.0));
        assert_eq!((bands[2].size.width, bands[2].size.height), (1.0, 6.0));
        assert_eq!((bands[3].origin.x, bands[3].origin.y), (9.0, 1.0));
    }

    #[test]
    fn frame_bands_degenerate_rects() {
        // Too thin for a hollow frame: fill the whole rect instead.
        assert_eq!(frame_bands(rect(0.0, 0.0, 2.0, 5.0)).len(), 1);
        assert!(frame_bands(rect(0.0, 0.0, 0.0, 5.0)).is_empty());
        assert!(frame_bands(rect(0.0, 0.0, -1.0, 5.0)).is_empty());
        assert!(frame_bands(rect(0.0, 0.0, f32::NAN, 5.0)).is_empty());
    }
}
