/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UITableView`, `UITableViewCell`.

use crate::frameworks::uikit::legacy::{self, Surface, Symbol};
use crate::frameworks::uikit::ui_view::ui_control::UIControlEventTouchUpInside;
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string;
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::frameworks::uikit::ui_view;
use crate::frameworks::uikit::ui_view::ui_scroll_view::UIScrollViewHostObject;
use crate::frameworks::uikit::ui_view_controller::UIViewControllerHostObject;
use crate::frameworks::uikit::ui_nib::{set_archived_properties, Archived};
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, ClassExports, NSZonePtr, Class,
};

/// How many cells `-reloadData` keeps for reuse. A table only ever shows a
/// screenful at a time, so a small pool covers every visible row.
const REUSE_POOL_LIMIT: usize = 32;

#[derive(Default)]
struct UITableViewControllerHostObject {
    superclass: UIViewControllerHostObject,
    /// `UITableViewStyle` passed to `-initWithStyle:` (0 = plain, 1 = grouped),
    /// used by `-loadView` when it lazily creates the managed table view.
    style: i32,
    preserves_selection: bool,
}
impl_HostObject_with_superclass!(UITableViewControllerHostObject);

pub struct UITableViewCellHostObject {
    superclass: ui_view::UIViewHostObject, // <-- Убираем super::
    saved_color: id,
    group: Option<(bool, bool, bool)>,
    label_colors: [id; 2],
    content_view: id,
    /// `UITableViewCellStyle` passed to `-initWithStyle:reuseIdentifier:`
    /// (0 = default, 1 = value1, 2 = value2, 3 = subtitle). Selects the
    /// built-in labels' fonts, colours and layout.
    style: i32,
    /// Highlight drawn behind the content view while the row is selected,
    /// retained. `nil` until `-selectedBackgroundView` is first asked for.
    selected_background_view: id,
    /// Lazily-created default subviews (UIKit's built-in cell labels/image),
    /// each retained while it lives here. `nil` until first requested.
    text_label: id,
    detail_text_label: id,
    image_view: id,
/// Whether the row is selected. Kept separately from the highlight
/// view because `UITableViewCellSelectionStyleNone` still reports a
/// selection even though nothing is drawn.
selected: bool,
/// `UITableViewCellSelectionStyle` (0 = none, 1 = blue, 2 = gray).
selection_style: i32,
/// `UITableViewCellAccessoryType` (0 = none, 1 = disclosure indicator,
/// 2 = disclosure button, 3 = checkmark).
accessory_type: i32,
/// Custom accessory view, retained. Takes precedence over
/// `accessory_type`.
accessory_view: id,
/// Reuse identifier from `-initWithStyle:reuseIdentifier:`, retained.
reuse_identifier: id,
    /// Shows the accessory type: a `UIImageView` or `UIButton`. Retained.
    accessory_symbol: id,
}
impl_HostObject_with_superclass!(UITableViewCellHostObject);

// UITableViewCellAccessoryType
const UITableViewCellAccessoryDisclosureIndicator: i32 = 1;
const UITableViewCellAccessoryDetailDisclosureButton: i32 = 2;
const UITableViewCellAccessoryCheckmark: i32 = 3;
const UITableViewCellAccessoryDetailButton: i32 = 4;
impl Default for UITableViewCellHostObject {
    fn default() -> Self {
        UITableViewCellHostObject {
            superclass: Default::default(),
            saved_color: nil,
            group: None,
            label_colors: [nil; 2],
            content_view: nil,
            style: 0,
            selected_background_view: nil,
            text_label: nil,
            detail_text_label: nil,
            image_view: nil,
selected: false,
selection_style: 1,
accessory_type: 0,
accessory_view: nil,
reuse_identifier: nil,
            accessory_symbol: nil,
        }
    }
}

pub struct UITableViewHostObject {
    /// Inherits all UIScrollView (and therefore UIView) state. Without this
    /// field the table view's host object would not be borrow-compatible with
    /// the superclass methods, which would route through the use-after-free
    /// fallback and corrupt rendering.
    superclass: UIScrollViewHostObject,
    /// Non-retained delegate (`UITableViewDelegate`).
    headers: Vec<id>,
    table_delegate: id,
    /// Non-retained data source (`UITableViewDataSource`).
    data_source: id,
    /// `UITableViewStyle` passed to `-initWithFrame:style:` (0 = plain,
    /// 1 = grouped). Grouped tables inset their cells and draw the section
    /// header titles the data source reports.
    style: i32,
    /// Section header labels created by `-reloadData`, retained while they
    /// are subviews. Removed and released on the next reload.
    section_views: Vec<id>,
    /// Header title per section, as reported by the data source.
    section_titles: Vec<String>,
    /// Index paths of the selected rows, each retained. Empty when
    /// nothing is selected. More than one entry only when
    /// `-setAllowsMultipleSelection:YES` was used.
    selected_paths: Vec<id>,
    /// Whether taps add to the selection instead of replacing it.
    allows_multiple_selection: bool,
    /// Cells handed back by `-reloadData`, keyed by reuse identifier and
    /// retained. `-dequeueReusableCellWithIdentifier:` takes one out.
    reuse_pool: Vec<(String, id)>,
    /// Whether taps select rows. `-setAllowsSelection:` writes this.
    allows_selection: bool,
    /// Touch that started on a row, with its start point, so a drag can be
    /// told apart from a tap.
    selection_touch: Option<(id, CGPoint)>,
    /// Width the rows were last laid out at. A grouped table's cell width
    /// depends on it, so a resize has to lay the rows out again.
    layout_width: f32,
    /// Cells currently laid out, top-to-bottom in the order generated by
    /// `reloadData`. Each cell is retained while it is in this list.
    cells: Vec<id>,
    /// Index paths matching `cells` 1:1.
    cell_index_paths: Vec<id>,
    row_height: f32,
    section_header_height: f32,
    section_footer_height: f32,
    separator_style: NSInteger,
    separator_color: id,
    table_header_view: id,
    table_footer_view: id,
    /// Whether we have performed the implicit first `reloadData`. UIKit
    /// reloads a table the first time it lays out with a data source; touchHLE
    /// has no automatic layout pass, so we trigger that reload ourselves the
    /// first time the table has both a data source and a non-zero size.
    auto_reloaded: bool,
    /// Whether the table has had its first `layoutSubviews`. UIKit's initial
    /// load happens then, after the owning view controller's `-viewDidLoad`
    /// has prepared the data, so the table is reloaded again at that point.
    laid_out: bool,
    /// `UITableView.allowsSelectionDuringEditing` (default: false).
    allows_selection_during_editing: bool,
}
impl Default for UITableViewHostObject {
    fn default() -> Self {
        UITableViewHostObject {
            superclass: Default::default(),
            headers: Vec::new(),
            table_delegate: nil,
            data_source: nil,
            style: 0,
            section_views: Vec::new(),
            section_titles: Vec::new(),
            selected_paths: Vec::new(),
            allows_multiple_selection: false,
            reuse_pool: Vec::new(),
            allows_selection: true,
            selection_touch: None,
            layout_width: 0.0,
            cells: Vec::new(),
            cell_index_paths: Vec::new(),
            row_height: 44.0,
            section_header_height: 22.0,
            section_footer_height: 0.0,
            separator_style: 1, // UITableViewCellSeparatorStyleSingleLine
            separator_color: nil,
            table_header_view: nil,
            table_footer_view: nil,
            auto_reloaded: false,
            laid_out: false,
            allows_selection_during_editing: false,
        }
    }
}
impl_HostObject_with_superclass!(UITableViewHostObject);

/// Log a view and its subviews for `TOUCHHLE_TRACE_TABLE`. Deep trees are
/// capped so one table dump can't flood the log.
fn dump_view_tree(env: &mut crate::Environment, view: id, depth: u32) {
    let indent = "  ".repeat((3 - depth) as usize);
    let class: Class = msg![env; view class];
    let class_name = env.objc.get_class_name(class).to_owned();
    let frame: CGRect = msg![env; view frame];
    let bounds: CGRect = msg![env; view bounds];
    let hidden: bool = msg![env; view isHidden];
    let alpha: f32 = msg![env; view alpha];
    let clips: bool = msg![env; view clipsToBounds];
    let opaque: bool = msg![env; view isOpaque];
    log!(
        "TABLE-DIAG {}{:?} {} frame={:?} bounds={:?} hidden={} alpha={} clips={} opaque={}",
        indent,
        view,
        class_name,
        frame,
        bounds,
        hidden,
        alpha,
        clips,
        opaque
    );
    if class_name.contains("ImageView") {
        let image: id = msg![env; view image];
        if image == nil {
            log!("TABLE-DIAG {}  image=nil", indent);
        } else {
            let size: CGSize = msg![env; image size];
            log!("TABLE-DIAG {}  image_size={:?}", indent, size);
        }
    } else if class_name.contains("Label") {
        let text: id = msg![env; view text];
        if text == nil {
            log!("TABLE-DIAG {}  text=nil", indent);
        } else {
            let text = ns_string::to_rust_string(env, text).into_owned();
            let font: id = msg![env; view font];
            let font_size: f32 = if font == nil {
                -1.0
            } else {
                msg![env; font pointSize]
            };
            let color: id = msg![env; view textColor];
            log!(
                "TABLE-DIAG {}  text={:?} font={} textColor={:?}",
                indent,
                text,
                font_size,
                color
            );
        }
    }
    if depth == 0 {
        return;
    }
    let subviews: id = msg![env; view subviews];
    let count: NSUInteger = msg![env; subviews count];
    for i in 0..count.min(12) {
        let subview: id = msg![env; subviews objectAtIndex:i];
        dump_view_tree(env, subview, depth - 1);
    }
}

/// Perform the implicit first `reloadData` that UIKit does during a table's
/// first layout. Called whenever the data source or size changes; only fires
/// once, and only once both a data source and a usable size are available.
fn maybe_auto_reload(env: &mut crate::Environment, this: id) {
    let bounds: CGRect = msg![env; this bounds];
    let (bw, bh) = (bounds.size.width, bounds.size.height);
    {
        let host = env.objc.borrow::<UITableViewHostObject>(this);
        if host.data_source == nil {
            return;
        }
        // A grouped table's cell width depends on the table's width, so a
        // resize (rotation, split view) has to lay the rows out again.
        if host.auto_reloaded && host.layout_width == bw {
            return;
        }
    }
    if bw <= 0.0 || bh <= 0.0 {
        return;
    }
    {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        host.auto_reloaded = true;
        host.layout_width = bw;
    }
    () = msg![env; this reloadData];
}

/// Drop the cell list and (optionally) remove the cell views from the table.
fn clear_cells(env: &mut crate::Environment, this: id, remove_subviews: bool) {
    // Take the vectors out so we can release without nested borrows.
    let (cells, paths, decorations, selected_paths) = {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        host.selection_touch = None;
        (
            std::mem::take(&mut host.cells),
            std::mem::take(&mut host.cell_index_paths),
            std::mem::take(&mut host.section_views),
            std::mem::take(&mut host.selected_paths),
        )
    };
    for path in selected_paths {
        release(env, path);
    }
    for view in decorations {
        if remove_subviews {
            let _: () = msg![env; view removeFromSuperview];
        }
        release(env, view);
    }
    for cell in cells {
        if remove_subviews {
            let _: () = msg![env; cell removeFromSuperview];
        }
        // A cell that carries a reuse identifier goes back to the pool
        // so the next reload can hand it out again instead of making the
        // data source allocate a new one.
        let identifier: id = msg![env; cell reuseIdentifier];
        if identifier != nil {
            let key = crate::frameworks::foundation::ns_string::to_rust_string(env, identifier)
                .into_owned();
            let pooled = env.objc.borrow::<UITableViewHostObject>(this).reuse_pool.len();
            if pooled < REUSE_POOL_LIMIT {
                env.objc
                    .borrow_mut::<UITableViewHostObject>(this)
                    .reuse_pool
                    .push((key, cell));
                continue;
            }
        }
        release(env, cell);
    }
    for path in paths {
        release(env, path);
    }
}

fn make_rect(x: f32, y: f32, w: f32, h: f32) -> CGRect {
    CGRect {
        origin: CGPoint { x, y },
        size: CGSize {
            width: w,
            height: h,
        },
    }
}

/// Position a `UITableViewCell`'s built-in content view, image view and text
/// labels, mirroring UIKit's default cell layout closely enough to be
/// recognisable: the optional image sits on the left and the text label fills
/// the remaining width. touchHLE has no automatic layout pass, so this is
/// invoked whenever the cell's frame changes or a default subview is created.
fn layout_cell_contents(env: &mut crate::Environment, this: id) {
    let bounds: CGRect = msg![env; this bounds];
    let (w, h) = (bounds.size.width, bounds.size.height);
    let (content_view, image_view, text_label, detail_label) = {
        let host = env.objc.borrow::<UITableViewCellHostObject>(this);
        (
            host.content_view,
            host.image_view,
            host.text_label,
            host.detail_text_label,
        )
    };

    let w = layout_accessory(env, this, w, h);
    if content_view != nil {
        () = msg![env; content_view setFrame:(make_rect(0.0, 0.0, w, h))];
    }

    // The highlight sits behind the content, so it has to track the
    // cell's size as well.
    let selected_background_view =
        env.objc.borrow::<UITableViewCellHostObject>(this).selected_background_view;
    if selected_background_view != nil {
        () = msg![env; selected_background_view setFrame:(make_rect(0.0, 0.0, w, h))];
    }

    let mut text_x = 10.0;
    if image_view != nil {
        let image: id = msg![env; image_view image];
        if image != nil && h > 0.0 {
            // The image keeps its size, unless it's too high for the row.
            let size: CGSize = msg![env; image size];
            let scale = (h / size.height.max(1.0)).min(1.0);
            let (image_w, image_h) = (size.width * scale, size.height * scale);
            let y = ((h - image_h) / 2.0).floor();
            () = msg![env; image_view setFrame:(make_rect(10.0, y, image_w, image_h))];
            text_x = image_w + 20.0;
        } else {
            () = msg![env; image_view setFrame:(make_rect(0.0, 0.0, 0.0, 0.0))];
        }
    }

    let text_w = (w - text_x - 10.0).max(0.0);
    let style = env.objc.borrow::<UITableViewCellHostObject>(this).style;
    if text_label != nil && detail_label != nil && (style == 1 || style == 2) {
        // Value cells put the title and the detail on one line, the detail
        // right-aligned. Value2 gives the title a fixed narrow column.
        let detail_size: CGSize = msg![env; detail_label sizeThatFits:(CGSize { width: text_w, height: h })];
        let detail_w = if style == 2 {
            (text_w - 86.0).max(0.0)
        } else {
            detail_size.width.min(text_w * 0.6).max(0.0)
        };
        let title_w = if style == 2 {
            80.0f32.min(text_w)
        } else {
            (text_w - detail_w - 10.0).max(0.0)
        };
        () = msg![env; text_label setFrame:(make_rect(text_x, 0.0, title_w, h))];
        () = msg![env; detail_label setFrame:(make_rect(w - 10.0 - detail_w, 0.0, detail_w, h))];
    } else if text_label != nil && detail_label != nil && style == 3 {
        // Subtitle: the title sits over the detail, both centred vertically.
        let title: CGSize = msg![env; text_label sizeThatFits:(CGSize { width: text_w, height: h })];
        let detail: CGSize = msg![env; detail_label sizeThatFits:(CGSize { width: text_w, height: h })];
        let title_h = title.height.min(h * 0.6).max(0.0);
        let detail_h = detail.height.min((h - title_h).max(0.0)).max(0.0);
        let y = ((h - title_h - detail_h) / 2.0).max(0.0);
        () = msg![env; text_label setFrame:(make_rect(text_x, y, text_w, title_h))];
        () = msg![env; detail_label setFrame:(make_rect(text_x, y + title_h, text_w, detail_h))];
    } else if text_label != nil && detail_label != nil {
        // Two-line cell: stack the title over the detail text.
        () = msg![env; text_label setFrame:(make_rect(text_x, 0.0, text_w, h * 0.6))];
        () = msg![env; detail_label setFrame:(make_rect(text_x, h * 0.6, text_w, h * 0.4))];
    } else if text_label != nil {
        () = msg![env; text_label setFrame:(make_rect(text_x, 0.0, text_w, h))];
    }
}


/// Puts the accessory at the right of a cell, and returns the width that is
/// left for the content.
/// <https://developer.apple.com/documentation/uikit/uitableviewcell/accessoryview>
fn layout_accessory(env: &mut crate::Environment, this: id, w: f32, h: f32) -> f32 {
    let &UITableViewCellHostObject {
        accessory_view,
        accessory_symbol,
        accessory_type,
        ..
    } = env.objc.borrow(this);
    let view = if accessory_view != nil {
        accessory_view
    } else {
        accessory_symbol
    };
    if view == nil {
        return w;
    }
    let CGSize { width, height } = {
        let frame: CGRect = msg![env; view frame];
        frame.size
    };
    let margin = match accessory_type {
        UITableViewCellAccessoryDetailDisclosureButton if accessory_view == nil => 4.0,
        _ => 10.0,
    };
    let x = w - width - margin;
    let y = ((h - height) / 2.0).floor();
    () = msg![env; view setFrame:(make_rect(x, y, width, height))];
    x.max(0.0)
}

/// Shows the chevron, checkmark or button of the accessory type.
fn update_accessory_symbol(env: &mut crate::Environment, this: id) {
    let &UITableViewCellHostObject {
        accessory_type,
        accessory_symbol: old,
        accessory_view,
        selected,
        group,
        selection_style,
        ..
    } = env.objc.borrow(this);
    () = msg![env; old removeFromSuperview];
    release(env, old);
    let selected = selected && group.is_some() && selection_style != 0;
    let type_ = if accessory_view != nil { 0 } else { accessory_type };
    let view: id = match type_ {
        UITableViewCellAccessoryDisclosureIndicator | UITableViewCellAccessoryCheckmark => {
            let symbol = if type_ == UITableViewCellAccessoryCheckmark {
                Symbol::Checkmark { selected }
            } else {
                Symbol::Chevron { selected }
            };
            let image = legacy::symbol(env, symbol);
            let view: id = msg_class![env; UIImageView alloc];
            msg![env; view initWithImage:image]
        }
        UITableViewCellAccessoryDetailDisclosureButton | UITableViewCellAccessoryDetailButton => {
            // UIButtonTypeDetailDisclosure
            let button: id = msg_class![env; UIButton buttonWithType:2i32];
            let action = env.objc.register_host_selector(
                "_touchHLE_accessoryButtonTapped".to_string(),
                &mut env.mem,
            );
            () = msg![env; button addTarget:this
                                     action:action
                           forControlEvents:UIControlEventTouchUpInside];
            retain(env, button)
        }
        _ => nil,
    };
    env.objc
        .borrow_mut::<UITableViewCellHostObject>(this)
        .accessory_symbol = view;
    if view != nil {
        () = msg![env; this addSubview:view];
    }
}

/// Repaints the background of a cell in a grouped table.
fn paint_row(env: &mut crate::Environment, cell: id) {
    let host = env.objc.borrow::<UITableViewCellHostObject>(cell);
    let selected = host.selected && host.selection_style != 0;
    if let Some((first, last, separator)) = host.group {
        let surface = Surface::Row {
            first,
            last,
            selected,
            separator,
        };
        legacy::paint(env, cell, surface);
    }
}

/// Rows and titles are as wide as the table, also when that changes later.
fn update_width(env: &mut crate::Environment, this: id, old_width: f32) {
    let bounds: CGRect = msg![env; this bounds];
    let width = bounds.size.width;
    let host = env.objc.borrow::<UITableViewHostObject>(this);
    if width == old_width || width <= 0.0 || host.cells.is_empty() {
        return;
    }
    let mut views = host.cells.clone();
    views.extend(&host.headers);
    views.extend([host.table_header_view, host.table_footer_view]);
    for view in views {
        if view == nil {
            continue;
        }
        let mut frame: CGRect = msg![env; view frame];
        frame.size.width = (frame.size.width + width - old_width).max(0.0);
        () = msg![env; view setFrame:frame];
    }
    let mut size: CGSize = msg![env; this contentSize];
    size.width = width;
    () = msg![env; this setContentSize:size];
}

/// Lazily create one of the cell's default subviews (a `UILabel` or
/// `UIImageView`) with a transparent background so the cell shows through,
/// add it to the content view, and store it in `slot`.
fn ensure_cell_subview(env: &mut crate::Environment, this: id, class_name: &str) -> id {
    let content_view = env
        .objc
        .borrow::<UITableViewCellHostObject>(this)
        .content_view;
    let class = env.objc.get_known_class(class_name, &mut env.mem);
    let view: id = msg![env; class alloc];
    let view: id = msg![env; view init];
    let clear: id = msg_class![env; UIColor clearColor];
    () = msg![env; view setBackgroundColor:clear];
    if content_view != nil {
        () = msg![env; content_view addSubview:view];
    }
    view
}

fn set_table_style(env: &mut crate::Environment, table: id, style: i32) {
    env.objc.borrow_mut::<UITableViewHostObject>(table).style = style;
    if style == 1 {
        let color: id = msg_class![env; UIColor groupTableViewBackgroundColor];
        () = msg![env; table setBackgroundColor:color];
    }
}

#[derive(Default)]
struct UIProgressViewHostObject {
    superclass: ui_view::UIViewHostObject,
    progress: f32,
    style: i32,
    track: id,
    fill: id,
}
impl_HostObject_with_superclass!(UIProgressViewHostObject);

fn setup_progress(env: &mut crate::Environment, this: id) {
    let track: id = msg_class![env; UIImageView new];
    let fill: id = msg_class![env; UIImageView new];
    let host = env.objc.borrow_mut::<UIProgressViewHostObject>(this);
    host.track = track;
    host.fill = fill;
    let gray: id = msg_class![env; UIColor lightGrayColor];
    let blue: id = msg_class![env; UIColor colorWithRed:0.12f32 green:0.48f32 blue:0.96f32 alpha:1.0f32];
    () = msg![env; track setBackgroundColor:gray];
    () = msg![env; fill setBackgroundColor:blue];
    for child in [track, fill] {
        () = msg![env; this addSubview:child];
        release(env, child);
    }
    layout_progress(env, this);
}

fn layout_progress(env: &mut crate::Environment, this: id) {
    let mut bounds: CGRect = msg![env; this bounds];
    let host = env.objc.borrow::<UIProgressViewHostObject>(this);
    let (track, fill, progress) = (host.track, host.fill, host.progress);
    () = msg![env; track setFrame:bounds];
    bounds.size.width *= progress;
    () = msg![env; fill setFrame:bounds];
    if legacy::enabled(env) {
        let clear: id = msg_class![env; UIColor clearColor];
        for (view, filled) in [(track, false), (fill, true)] {
            let image: id = msg![env; view image];
            if image == nil {
                () = msg![env; view setBackgroundColor:clear];
                legacy::paint(env, view, Surface::Progress(filled));
            }
        }
    }
}

/// Whether a touch that started at `start` and ended at `end` is a tap rather
/// than a drag. Ten points is the slop UIKit uses before a touch becomes a
/// scroll, and a scroll must never select the row under the finger.
fn is_tap(start: CGPoint, end: CGPoint) -> bool {
    (start.x - end.x).hypot(start.y - end.y) < 10.0
}

/// Turn a completed tap into a selection: ask the delegate whether the row
/// may be selected, then select it and report the selection. A drag of ten
/// points or more, or a touch that ends on a different row, is a scroll.
fn select_tapped_row(env: &mut crate::Environment, table: id, start: CGPoint, end: CGPoint) {
    if !env.objc.borrow::<UITableViewHostObject>(table).allows_selection {
        return;
    }
    if !is_tap(start, end) {
        return;
    }
    let first: id = msg![env; table indexPathForRowAtPoint:start];
    let last: id = msg![env; table indexPathForRowAtPoint:end];
    if first == nil || last == nil {
        return;
    }
    let same: bool = msg![env; first isEqual:last];
    if !same {
        return;
    }
    retain(env, last);
    let delegate = env.objc.borrow::<UITableViewHostObject>(table).table_delegate;
    if delegate != nil {
        retain(env, delegate);
    }
    let selector = env
        .objc
        .register_host_selector("tableView:willSelectRowAtIndexPath:".to_string(), &mut env.mem);
    let path: id = if delegate != nil && msg![env; delegate respondsToSelector:selector] {
        msg![env; delegate tableView:table willSelectRowAtIndexPath:last]
    } else {
        last
    };
    if path != nil {
        retain(env, path);
    }
    release(env, last);
    if path != nil {
        // With multiple selection a tap toggles the row, which is how
        // mail-style lists behave.
        let multiple = env
            .objc
            .borrow::<UITableViewHostObject>(table)
            .allows_multiple_selection;
        let already = if multiple {
            let selected = env
                .objc
                .borrow::<UITableViewHostObject>(table)
                .selected_paths
                .clone();
            let mut found = false;
            for other in selected {
                let equal: bool = msg![env; other isEqual:path];
                if equal {
                    found = true;
                    break;
                }
            }
            found
        } else {
            false
        };
        if already {
            () = msg![env; table deselectRowAtIndexPath:path animated:false];
        } else {
            () = msg![env; table selectRowAtIndexPath:path animated:false scrollPosition:(0i32)];
        }
        // A toggle that turned the row off reports a deselection, so the
        // delegate sees the same pair of calls UIKit would send.
        let name = if already {
            "tableView:didDeselectRowAtIndexPath:"
        } else {
            "tableView:didSelectRowAtIndexPath:"
        };
        let selector = env
            .objc
            .register_host_selector(name.to_string(), &mut env.mem);
        if delegate != nil && msg![env; delegate respondsToSelector:selector] {
            if already {
                () = msg![env; delegate tableView:table didDeselectRowAtIndexPath:path];
            } else {
                () = msg![env; delegate tableView:table didSelectRowAtIndexPath:path];
            }
        }
        release(env, path);
    }
    if delegate != nil {
        release(env, delegate);
    }
}

/// Vertical content offset that brings a row into view for a given
/// `UITableViewScrollPosition` (0 = none, 1 = top, 2 = middle, 3 = bottom),
/// clamped to the scrollable range.
fn scroll_offset_for(
    position: i32,
    row_top: f32,
    row_height: f32,
    view_height: f32,
    content_height: f32,
    current: f32,
) -> f32 {
    let target = match position {
        1 => row_top,
        2 => row_top - (view_height - row_height) * 0.5,
        3 => row_top + row_height - view_height,
        _ => current,
    };
    let max_y = (content_height - view_height).max(0.0);
    target.clamp(0.0, max_y)
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// Добавляем приватный класс, на который ругается NIB-декодер
@implementation UITableViewCellContentView: UIView

- (id)initWithFrame:(CGRect)frame {
    msg_super![env; this initWithFrame:frame]
}

- (id)initWithCoder:(id)coder {
    msg_super![env; this initWithCoder:coder]
}

@end

@implementation UITableViewCell: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UITableViewCellHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame {
    // A cell without a size has the one of a row, so that an app can place its
    // views in it before the table does. Chameleon does the same:
    // https://github.com/BigZaphod/Chameleon/blob/master/UIKit/Classes/UITableViewCell.m
    let mut frame = frame;
    if frame.size.width == 0.0 && frame.size.height == 0.0 {
        frame.size = CGSize { width: 320.0, height: 44.0 };
    }
    let this: id = msg_super![env; this initWithFrame:frame];

    // Честно создаем внутренний content_view.
    // Передаем имя класса напрямую в макрос msg_class!
    let content_view: id = msg_class![env; UITableViewCellContentView alloc];
    let content_frame = make_rect(0.0, 0.0, frame.size.width, frame.size.height);
    let content_view: id = msg![env; content_view initWithFrame:content_frame];

    // Добавляем его как subview (как в iOS)
    () = msg![env; this addSubview:content_view];

    env.objc.borrow_mut::<UITableViewCellHostObject>(this).content_view = content_view;
    this
}

- (id)initWithStyle:(i32)style reuseIdentifier:(id)identifier {
        env.objc.borrow_mut::<UITableViewCellHostObject>(this).style = style;
        if identifier != nil {
            retain(env, identifier);
            let replaced = {
                let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
                std::mem::replace(&mut host.reuse_identifier, identifier)
            };
            if replaced != nil {
                release(env, replaced);
            }
        }
        let frame = <CGRect as Default>::default();
        msg![env; this initWithFrame:frame]
    }

// `-[UITableViewCell initWithFrame:reuseIdentifier:]` is the iOS 2.x
// designated initializer, deprecated in iOS 3.0 in favour of
// `-initWithStyle:reuseIdentifier:`. The header (UIKit's
// `UITableViewCell.h`) still ships the symbol, and several legacy 32-bit
// games (e.g. Cooking Fever, Dungeon Shooter) call it. Apple's reference
// implementation routes it through the frame-only initializer and
// records the reuse identifier — the reuse identifier itself is held by
// the cell so that `+[UITableView dequeueReusableCellWithIdentifier:]`
// can later match it. <https://developer.apple.com/documentation/uikit/uitableviewcell/1623200-initwithframe>
- (id)initWithFrame:(CGRect)frame reuseIdentifier:(id)identifier {
        let this: id = msg![env; this initWithFrame:frame];
        if identifier != nil {
            retain(env, identifier);
            let replaced = {
                let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
                std::mem::replace(&mut host.reuse_identifier, identifier)
            };
            if replaced != nil {
                release(env, replaced);
            }
        }
        this
    }

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    // Custom nib cells already contain their content view and controls.
    // Adding an empty replacement on top intercepts touches to that content.
    // https://developer.apple.com/library/archive/documentation/UserExperience/Conceptual/TableView_iPhone/TableViewCells/TableViewCells.html
    let key = get_static_str(env, "UIContentView");
    let mut content_view: id = msg![env; coder decodeObjectForKey:key];
    if content_view == nil {
        let content_class = env.objc.get_known_class("UITableViewCellContentView", &mut env.mem);
        let subviews = env.objc.borrow::<ui_view::UIViewHostObject>(this).subviews.clone();
        for subview in subviews {
            if msg![env; subview isKindOfClass:content_class] {
                content_view = subview;
                break;
            }
        }
    }
    if content_view != nil {
        retain(env, content_view);
    } else {
        let bounds: CGRect = msg![env; this bounds];
        content_view = msg_class![env; UITableViewCellContentView alloc];
        content_view = msg![env; content_view initWithFrame:bounds];
    }
    let parent: id = msg![env; content_view superview];
    if parent != this {
        () = msg![env; this addSubview:content_view];
    }
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).content_view = content_view;

    for (name, slot) in [("UITextLabel", 0), ("UIDetailTextLabel", 1), ("UIImageView", 2)] {
        let key = get_static_str(env, name);
        let view: id = msg![env; coder decodeObjectForKey:key];
        retain(env, view);
        let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
        match slot {
            0 => host.text_label = view,
            1 => host.detail_text_label = view,
            _ => host.image_view = view,
        }
    }
    this
}

- (())dealloc {
let (
    content_view,
    text_label,
    detail_label,
    image_view,
    selected_background_view,
    accessory_view,
    reuse_identifier,
) = {
    let host = env.objc.borrow::<UITableViewCellHostObject>(this);
    (
        host.content_view,
        host.text_label,
        host.detail_text_label,
        host.image_view,
        host.selected_background_view,
        host.accessory_view,
        host.reuse_identifier,
    )
};
    release(env, content_view);
    if text_label != nil { release(env, text_label); }
    if detail_label != nil { release(env, detail_label); }
    if image_view != nil { release(env, image_view); }
    if selected_background_view != nil { release(env, selected_background_view); }
if accessory_view != nil { release(env, accessory_view); }
if reuse_identifier != nil { release(env, reuse_identifier); }
    
    let accessory_symbol = env.objc.borrow::<UITableViewCellHostObject>(this).accessory_symbol;
    if accessory_symbol != nil { release(env, accessory_symbol); }
    msg_super![env; this dealloc]
}

- (id)reuseIdentifier {
    env.objc.borrow::<UITableViewCellHostObject>(this).reuse_identifier
}

- (id)textLabel {
    let existing = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    if existing != nil {
        return existing;
    }
    let label = ensure_cell_subview(env, this, "UILabel");
    let style = env.objc.borrow::<UITableViewCellHostObject>(this).style;
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).text_label = label;
    // Value2 puts a small blue title in a fixed left column.
    let font: id = if style == 2 {
        msg_class![env; UIFont systemFontOfSize:(12.0f32)]
    } else {
        msg_class![env; UIFont boldSystemFontOfSize:(17.0f32)]
    };
    () = msg![env; label setFont:font];
    if style == 2 {
        let blue: id = msg_class![env; UIColor colorWithRed:(0.22f32) green:(0.33f32) blue:(0.53f32) alpha:(1.0f32)];
        () = msg![env; label setTextColor:blue];
        () = msg![env; label setTextAlignment:(2i32)];
    }
    layout_cell_contents(env, this);
    label
}

- (id)detailTextLabel {
    let style = env.objc.borrow::<UITableViewCellHostObject>(this).style;
    // The default style has no detail label at all.
    if style == 0 {
        return nil;
    }
    let existing = env.objc.borrow::<UITableViewCellHostObject>(this).detail_text_label;
    if existing != nil {
        return existing;
    }
    let label = ensure_cell_subview(env, this, "UILabel");
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).detail_text_label = label;
    let size = if style == 3 {
        14.0f32
    } else if style == 2 {
        15.0f32
    } else {
        17.0f32
    };
    let font: id = msg_class![env; UIFont systemFontOfSize:size];
    () = msg![env; label setFont:font];
    if style == 1 {
        let blue: id = msg_class![env; UIColor colorWithRed:(0.22f32) green:(0.33f32) blue:(0.53f32) alpha:(1.0f32)];
        () = msg![env; label setTextColor:blue];
        () = msg![env; label setTextAlignment:(2i32)];
    } else if style == 3 {
        let gray: id = msg_class![env; UIColor grayColor];
        () = msg![env; label setTextColor:gray];
    }
    layout_cell_contents(env, this);
    label
}

// ---- Deprecated iOS 2.x cell text/image API (replaced by textLabel / imageView
// in iOS 3.0). Forwarded to the default subviews. ----

- (id)text {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    if label == nil { return nil; }
    msg![env; label text]
}
- (())setText:(id)text {
    let label: id = msg![env; this textLabel];
    () = msg![env; label setText:text];
}

- (id)font {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    if label == nil { return nil; }
    msg![env; label font]
}
- (())setFont:(id)font {
    let label: id = msg![env; this textLabel];
    () = msg![env; label setFont:font];
}

- (id)textColor {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    if label == nil { return nil; }
    msg![env; label textColor]
}
- (())setTextColor:(id)color {
    let label: id = msg![env; this textLabel];
    () = msg![env; label setTextColor:color];
}

// Old name for UILabel's highlightedTextColor.
- (id)selectedTextColor {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    if label == nil { return nil; }
    msg![env; label highlightedTextColor]
}
- (())setSelectedTextColor:(id)color {
    let label: id = msg![env; this textLabel];
    () = msg![env; label setHighlightedTextColor:color];
}

- (i32)textAlignment {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    if label == nil { return 0; } // UITextAlignmentLeft
    msg![env; label textAlignment]
}
- (())setTextAlignment:(i32)alignment {
    let label: id = msg![env; this textLabel];
    () = msg![env; label setTextAlignment:alignment];
}

- (i32)lineBreakMode {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    if label == nil { return 4; } // UILineBreakModeTailTruncation (UILabel default)
    msg![env; label lineBreakMode]
}
- (())setLineBreakMode:(i32)mode {
    let label: id = msg![env; this textLabel];
    () = msg![env; label setLineBreakMode:mode];
}

- (id)image {
    let iv = env.objc.borrow::<UITableViewCellHostObject>(this).image_view;
    if iv == nil { return nil; }
    msg![env; iv image]
}
- (())setImage:(id)image {
    let iv: id = msg![env; this imageView];
    () = msg![env; iv setImage:image];
    // The text label's x offset depends on whether an image is present.
    layout_cell_contents(env, this);
}

- (id)selectedImage {
    let iv = env.objc.borrow::<UITableViewCellHostObject>(this).image_view;
    if iv == nil { return nil; }
    msg![env; iv highlightedImage]
}
- (())setSelectedImage:(id)image {
    let iv: id = msg![env; this imageView];
    () = msg![env; iv setHighlightedImage:image];
}

- (id)imageView {
    let existing = env.objc.borrow::<UITableViewCellHostObject>(this).image_view;
    if existing != nil {
        return existing;
    }
    let iv = ensure_cell_subview(env, this, "UIImageView");
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).image_view = iv;
    layout_cell_contents(env, this);
    iv
}

- (())setFrame:(CGRect)frame {
    let old: CGRect = msg![env; this bounds];
    () = msg_super![env; this setFrame:frame];
    if old.size != frame.size {
        paint_row(env, this);
    }
    layout_cell_contents(env, this);
}

- (())layoutSubviews {
    () = msg_super![env; this layoutSubviews];
    layout_cell_contents(env, this);
}

// Теперь возвращаем реальный contentView, а не this
- (id)contentView {
    env.objc.borrow::<UITableViewCellHostObject>(this).content_view
}

- (id)accessoryView {
    env.objc.borrow::<UITableViewCellHostObject>(this).accessory_view
}
- (())setAccessoryView:(id)view {
    retain(env, view);
    let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
    let old = std::mem::replace(&mut host.accessory_view, view);
    if old != view {
        () = msg![env; old removeFromSuperview];
    }
    release(env, old);
    update_accessory_symbol(env, this);
    if view != nil {
        () = msg![env; this addSubview:view];
    }
    layout_cell_contents(env, this);
}
- (i32)accessoryType {
    env.objc.borrow::<UITableViewCellHostObject>(this).accessory_type
}
- (())setAccessoryType:(i32)type_ {
    let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
    if host.accessory_type == type_ { return; }
    host.accessory_type = type_;
    update_accessory_symbol(env, this);
    layout_cell_contents(env, this);
}
// https://developer.apple.com/documentation/uikit/uitableviewdelegate/tableview(_:accessorybuttontappedforrowwith:)
- (())_touchHLE_accessoryButtonTapped {
    let class: Class = msg_class![env; UITableView class];
    let mut table: id = msg![env; this superview];
    while table != nil && !msg![env; table isKindOfClass:class] {
        table = msg![env; table superview];
    }
    let path: id = msg![env; table indexPathForCell:this];
    let delegate: id = msg![env; table delegate];
    let name = "tableView:accessoryButtonTappedForRowWithIndexPath:";
    if path != nil && delegate != nil
        && env.objc.object_has_method_named(&env.mem, delegate, name)
    {
        () = msg![env; delegate tableView:table accessoryButtonTappedForRowWithIndexPath:path];
    }
}
- (i32)selectionStyle { env.objc.borrow::<UITableViewCellHostObject>(this).selection_style }
- (())setSelectionStyle:(i32)style {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).selection_style = style;
    // Turning the highlight off while the row is selected has to remove
    // the highlight that is already showing.
    if style == 0 {
        let view = env.objc.borrow::<UITableViewCellHostObject>(this).selected_background_view;
        if view != nil {
            () = msg![env; view setHidden:true];
        }
    }
}
- (bool)isSelected {
    env.objc.borrow::<UITableViewCellHostObject>(this).selected
}
- (())setSelected:(bool)selected {
    () = msg![env; this setSelected:selected animated:false];
}
- (())setSelected:(bool)selected animated:(bool)_animated {
    let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
    if host.selected == selected { return; }
    host.selected = selected;
    let style = host.selection_style;
    if style == 0 { return; }
    if let Some((first, last, separator)) = host.group {
        let labels = [host.text_label, host.detail_text_label];
        let colors = std::mem::replace(&mut host.label_colors, [nil; 2]);
        for (index, label) in labels.into_iter().enumerate() {
            if selected {
                let old: id = msg![env; label textColor];
                retain(env, old);
                env.objc.borrow_mut::<UITableViewCellHostObject>(this).label_colors[index] = old;
                let white: id = msg_class![env; UIColor whiteColor];
                () = msg![env; label setTextColor:white];
            } else {
                () = msg![env; label setTextColor:(colors[index])];
                release(env, colors[index]);
            }
        }
        legacy::paint(env, this, Surface::Row { first, last, selected, separator });
        update_accessory_symbol(env, this);
        layout_cell_contents(env, this);
        return;
    }
    let view: id = msg![env; this selectedBackgroundView];
    let hidden = !selected;
    () = msg![env; view setHidden:hidden];
}
- (bool)isHighlighted { false }
- (())setHighlighted:(bool)_highlighted {}
- (())setHighlighted:(bool)_highlighted animated:(bool)_animated {}
- (())prepareForReuse {
    // UIKit resets the per-row state here, because the cell is about to be
    // handed to a different row. Without this a recycled cell keeps the
    let view = {
        let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
        host.selected = false;
        host.selected_background_view
    };
    if view != nil {
        () = msg![env; view setHidden:true];
    }
}
- (id)backgroundView { nil }
- (())setBackgroundView:(id)_view {}
- (id)selectedBackgroundView {
    let existing = env.objc.borrow::<UITableViewCellHostObject>(this).selected_background_view;
    if existing != nil {
        return existing;
    }
    let view: id = msg_class![env; UIView alloc];
    let frame: CGRect = msg![env; this bounds];
    let view: id = msg![env; view initWithFrame:frame];
    let gray: id = msg_class![env; UIColor colorWithWhite:(0.85f32) alpha:(1.0f32)];
    () = msg![env; view setBackgroundColor:gray];
    () = msg![env; view setHidden:true];
    () = msg![env; this insertSubview:view atIndex:(0i32)];
    retain(env, view);
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).selected_background_view = view;
    view
}
- (())setSelectedBackgroundView:(id)view {
    if view != nil {
        retain(env, view);
        () = msg![env; this insertSubview:view atIndex:(0i32)];
    }
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UITableViewCellHostObject>(this).selected_background_view,
        view,
    );
    if old != nil {
        () = msg![env; old removeFromSuperview];
        release(env, old);
    }
}
- (())setEditing:(bool)_editing animated:(bool)_animated {}
- (bool)isEditing { false }
- (i32)editingStyle { 0 }
- (bool)showingDeleteConfirmation { false }
- (())setIndentationLevel:(i32)_level {}
- (i32)indentationLevel { 0 }

@end

@implementation UIProgressView: UIView

+ (id)appearance {
    crate::frameworks::uikit::ui_appearance::proxy(env, this)
}


+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<UIProgressViewHostObject>::default(), &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame {
    let this: id = msg_super![env; this initWithFrame:frame];
    setup_progress(env, this);
    this
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    setup_progress(env, this);
    let key = get_static_str(env, "UIProgress");
    if msg![env; coder containsValueForKey:key] {
        let value: f32 = msg![env; coder decodeFloatForKey:key];
        () = msg![env; this setProgress:value];
    }
    this
}

- (id)initWithProgressViewStyle:(i32)style {
    let frame = make_rect(0.0, 0.0, 0.0, if style == 1 { 11.0 } else { 9.0 });
    let this: id = msg![env; this initWithFrame:frame];
    () = msg![env; this setProgressViewStyle:style];
    this
}

- (())layoutSubviews {
    () = msg_super![env; this layoutSubviews];
    layout_progress(env, this);
}

- (f32)progress { env.objc.borrow::<UIProgressViewHostObject>(this).progress }
- (())setProgress:(f32)value {
    env.objc.borrow_mut::<UIProgressViewHostObject>(this).progress = value.clamp(0.0, 1.0);
    layout_progress(env, this);
}
- (())setProgress:(f32)value animated:(bool)_animated {
    () = msg![env; this setProgress:value];
}
- (i32)progressViewStyle { env.objc.borrow::<UIProgressViewHostObject>(this).style }
- (())setProgressViewStyle:(i32)style {
    env.objc.borrow_mut::<UIProgressViewHostObject>(this).style = style;
}
- (id)progressTintColor {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).fill;
    msg![env; view backgroundColor]
}
- (())setProgressTintColor:(id)value {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).fill;
    () = msg![env; view setBackgroundColor:value];
}
- (id)progressImage {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).fill;
    msg![env; view image]
}
- (())setProgressImage:(id)value {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).fill;
    () = msg![env; view setImage:value];
}
- (id)trackTintColor {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).track;
    msg![env; view backgroundColor]
}
- (())setTrackTintColor:(id)value {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).track;
    () = msg![env; view setBackgroundColor:value];
}
- (id)trackImage {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).track;
    msg![env; view image]
}
- (())setTrackImage:(id)value {
    let view = env.objc.borrow::<UIProgressViewHostObject>(this).track;
    () = msg![env; view setImage:value];
}

@end

@implementation UITableView: UIScrollView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UITableViewHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame style:(i32)style {
    let this: id = msg_super![env; this initWithFrame:frame];
    env.objc.borrow_mut::<UITableViewHostObject>(this).style = style;
    this
}

- (i32)style {
    env.objc.borrow::<UITableViewHostObject>(this).style
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    let key = get_static_str(env, "UIStyle");
    let style: i32 = msg![env; coder decodeIntForKey:key];
    let key = get_static_str(env, "UIBackgroundColor");
    if msg![env; coder containsValueForKey:key] {
        env.objc.borrow_mut::<UITableViewHostObject>(this).style = style;
    } else {
        set_table_style(env, this, style);
    }
    let row_height_key = get_static_str(env, "UIRowHeight");
    let has_row_height: bool = msg![env; coder containsValueForKey:row_height_key];
    if has_row_height {
        let row_height: f32 = msg![env; coder decodeFloatForKey:row_height_key];
        if row_height > 0.0 {
            env.objc.borrow_mut::<UITableViewHostObject>(this).row_height = row_height;
        }
    }
    let separator_style_key = get_static_str(env, "UISeparatorStyle");
    let has_separator_style: bool = msg![env; coder containsValueForKey:separator_style_key];
    if has_separator_style {
        let separator_style: NSInteger = msg![env; coder decodeIntegerForKey:separator_style_key];
        env.objc.borrow_mut::<UITableViewHostObject>(this).separator_style = separator_style;
    }
    set_archived_properties(env, this, coder, &[
        ("UIAllowsSelection", "setAllowsSelection:", Archived::Bool),
        ("UIAllowsSelectionDuringEditing", "setAllowsSelectionDuringEditing:", Archived::Bool),
        ("UISeparatorColor", "setSeparatorColor:", Archived::Object),
    ]);
    this
}

- (())layoutSubviews {
    () = msg_super![env; this layoutSubviews];
    let (laid_out, data_source) = {
        let host = env.objc.borrow::<UITableViewHostObject>(this);
        (host.laid_out, host.data_source)
    };
    if !laid_out && data_source != nil {
        env.objc.borrow_mut::<UITableViewHostObject>(this).laid_out = true;
        env.objc.borrow_mut::<UITableViewHostObject>(this).auto_reloaded = true;
        () = msg![env; this reloadData];
    }
}

- (())dealloc {
    clear_cells(env, this, false);
    let header = env.objc.borrow::<UITableViewHostObject>(this).table_header_view;
    let footer = env.objc.borrow::<UITableViewHostObject>(this).table_footer_view;
    let separator_color = env.objc.borrow::<UITableViewHostObject>(this).separator_color;
    if header != nil { release(env, header); }
    if footer != nil { release(env, footer); }
    if separator_color != nil { release(env, separator_color); }
        let pooled = std::mem::take(
            &mut env.objc.borrow_mut::<UITableViewHostObject>(this).reuse_pool,
        );
        for (_, cell) in pooled {
            release(env, cell);
        }
    msg_super![env; this dealloc]
}

- (id)visibleCells {
    // We don't track visibility separately from layout, so report every cell
    // currently materialised by -reloadData.
    let cells = env.objc.borrow::<UITableViewHostObject>(this).cells.clone();
    let array: id = msg_class![env; NSMutableArray array];
    for cell in cells {
        () = msg![env; array addObject:cell];
    }
    array
}

- (id)delegate {
    env.objc.borrow::<UITableViewHostObject>(this).table_delegate
}
- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<UITableViewHostObject>(this).table_delegate = delegate;
}
- (id)dataSource {
    env.objc.borrow::<UITableViewHostObject>(this).data_source
}
- (())setDataSource:(id)data_source {
    env.objc.borrow_mut::<UITableViewHostObject>(this).data_source = data_source;
    maybe_auto_reload(env, this);
}

- (())setFrame:(CGRect)frame {
    let old: CGRect = msg![env; this bounds];
    () = msg_super![env; this setFrame:frame];
    update_width(env, this, old.size.width);
    maybe_auto_reload(env, this);
}

- (())setBounds:(CGRect)bounds {
    let old: CGRect = msg![env; this bounds];
    () = msg_super![env; this setBounds:bounds];
    update_width(env, this, old.size.width);
    maybe_auto_reload(env, this);
}

- (())reloadData {
    // Drop existing cells before recreating them.
    clear_cells(env, this, true);

    let data_source = env.objc.borrow::<UITableViewHostObject>(this).data_source;
    if data_source == nil {
        return;
    }

    let bounds: CGRect = msg![env; this bounds];
    let width = bounds.size.width;
    let (row_height, grouped) = {
        let host = env.objc.borrow::<UITableViewHostObject>(this);
        (host.row_height, host.style != 0)
    };
    // Grouped tables inset their cells and draw a header per section.
    let cell_width = if grouped { (width - 20.0).max(0.0) } else { width };
    let inset = (width - cell_width) / 2.0;

    // Section count defaults to 1 if the data source does not implement
    // -numberOfSectionsInTableView:.
    let sel_num_sections = env.objc.lookup_selector("numberOfSectionsInTableView:");
    let mut num_sections: NSInteger = 1;
    if let Some(sel) = sel_num_sections {
        let responds: bool = msg![env; data_source respondsToSelector:sel];
        if responds {
            num_sections = msg![env; data_source numberOfSectionsInTableView:this];
        }
    }

    let mut y: f32 = 0.0;
    let header = env.objc.borrow::<UITableViewHostObject>(this).table_header_view;
    if header != nil {
        let mut frame: CGRect = msg![env; header frame];
        let h = frame.size.height.max(0.0);
        frame.origin = CGPoint { x: 0.0, y };
        frame.size.width = width;
        () = msg![env; header setFrame:frame];
        () = msg![env; this addSubview:header];
        y += h;
    }

    let mut new_cells: Vec<id> = Vec::new();
    let mut new_paths: Vec<id> = Vec::new();
    let mut section_views: Vec<id> = Vec::new();
    let mut section_titles: Vec<String> = Vec::new();

    // Rows can have individual heights (-tableView:heightForRowAtIndexPath:).
    let delegate = env.objc.borrow::<UITableViewHostObject>(this).table_delegate;
    let delegate_has_row_heights = delegate != nil && {
        let sel = env.objc.lookup_selector("tableView:heightForRowAtIndexPath:");
        match sel {
            Some(sel) => msg![env; delegate respondsToSelector:sel],
            None => false,
        }
    };
    let sel_header_title = env.objc.lookup_selector("tableView:titleForHeaderInSection:");

    // How iOS 2 apps chose the accessories.
    // https://developer.apple.com/documentation/uikit/uitableviewdelegate/tableview(_:accessorytypeforrowwith:)
    let delegate_has_accessory_types = delegate != nil && env.objc.object_has_method_named(
        &env.mem, delegate, "tableView:accessoryTypeForRowWithIndexPath:",
    );

    let host = env.objc.borrow::<UITableViewHostObject>(this);
    let grouped = host.style == 1;
    let separator = host.separator_style != 0;
    let classic = grouped && legacy::enabled(env);
    let header_height = host.section_header_height;
    let inset = if grouped { 10.0 } else { 0.0 };
    let has_titles = env.objc.object_has_method_named(
        &env.mem, data_source, "tableView:titleForHeaderInSection:",
    );
    for section in 0..num_sections {
        if grouped { y += 10.0; }
        let title: id = if has_titles {
            msg![env; data_source tableView:this titleForHeaderInSection:section]
        } else { nil };
        if title != nil && header_height > 0.0 {
            // Ten points of these are the footer of the previous section.
            if classic { y += if section == 0 { 9.0 } else { -1.0 }; }
            let label_width = (width - 2.0 * inset - 16.0).max(0.0);
            let frame = make_rect(inset + 8.0, y, label_width, header_height);
            let label: id = msg_class![env; UILabel alloc];
            let label: id = msg![env; label initWithFrame:frame];
            let clear: id = msg_class![env; UIColor clearColor];
            let font: id = msg_class![env; UIFont boldSystemFontOfSize:16.0f32];
            let color: id = if classic {
                legacy::shadow(env, label, true);
                msg_class![env; UIColor colorWithRed:0.30f32 green:0.34f32 blue:0.42f32 alpha:1.0f32]
            } else { msg_class![env; UIColor darkGrayColor] };
            () = msg![env; label setBackgroundColor:clear];
            () = msg![env; label setTextColor:color];
            () = msg![env; label setText:title];
            let font: id = msg_class![env; UIFont boldSystemFontOfSize:(17.0f32)];
            () = msg![env; label setFont:font];
            let clear: id = msg_class![env; UIColor clearColor];
            () = msg![env; label setBackgroundColor:clear];
            let frame = make_rect(inset + 10.0, y, (cell_width - 20.0).max(0.0), 28.0);
            () = msg![env; label setFrame:frame];
            () = msg![env; this addSubview:label];
            section_views.push(label);
            y += 28.0;
        }

        let row_count: NSInteger = msg![env; data_source
            tableView:this
            numberOfRowsInSection:section];
        for row in 0..row_count {
            let index_path: id = msg_class![env; NSIndexPath
                indexPathForRow:(row as NSUInteger)
                inSection:(section as NSUInteger)];
            retain(env, index_path);

            let cell: id = msg![env; data_source
                tableView:this
                cellForRowAtIndexPath:index_path];
            if cell == nil {
                release(env, index_path);
                continue;
            }
            retain(env, cell);

            let this_row_height: f32 = if delegate_has_row_heights {
                msg![env; delegate tableView:this heightForRowAtIndexPath:index_path]
            } else {
                row_height
            };
            let frame = CGRect {
                origin: CGPoint { x: inset, y },
                size: CGSize { width: cell_width, height: this_row_height },
            };
            if grouped && !classic {
                let white: id = msg_class![env; UIColor whiteColor];
                () = msg![env; cell setBackgroundColor:white];
            }
            () = msg![env; cell setFrame:frame];
            if delegate_has_accessory_types {
                let type_: i32 = msg![env; delegate tableView:this
                            accessoryTypeForRowWithIndexPath:index_path];
                () = msg![env; cell setAccessoryType:type_];
            }
            if classic {
                let first = row == 0;
                let last = row + 1 == row_count;
                let host = env.objc.borrow_mut::<UITableViewCellHostObject>(cell);
                host.group = Some((first, last, separator));
                let clear: id = msg_class![env; UIColor clearColor];
                () = msg![env; cell setBackgroundColor:clear];
                legacy::paint(env, cell, Surface::Row { first, last, selected: false, separator });
            }
            () = msg![env; this addSubview:cell];

            y += this_row_height;
            new_cells.push(cell);
            new_paths.push(index_path);
        }
        if grouped { y += 10.0; }
    }
    if grouped {
        y += 12.0;
    }

    let footer = env.objc.borrow::<UITableViewHostObject>(this).table_footer_view;
    if footer != nil {
        let mut frame: CGRect = msg![env; footer frame];
        let h = frame.size.height.max(0.0);
        frame.origin = CGPoint { x: 0.0, y };
        frame.size.width = width;
        () = msg![env; footer setFrame:frame];
        () = msg![env; this addSubview:footer];
        y += h;
    }

    {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        host.cells = new_cells;
        host.cell_index_paths = new_paths;
        host.section_views = section_views;
        host.section_titles = section_titles;
    }

    let content_size = CGSize { width, height: y };
    () = msg![env; this setContentSize:content_size];

    let trace_table = crate::env_flag_cached!("TOUCHHLE_TRACE_TABLE");
    let cells_for_diag: Vec<id> = if trace_table {
        env.objc.borrow::<UITableViewHostObject>(this).cells.clone()
    } else {
        Vec::new()
    };
    if trace_table {
        // A table that reports rows but draws nothing is usually a cell with a
        // zero frame or a nil background, so report what the rows actually
        // got instead of only how many there were.
        log!(
            "TABLE-DIAG reloadData bounds={:?} sections={} rows={} content_height={:.1}",
            bounds,
            num_sections,
            cells_for_diag.len(),
            y
        );
        for (index, &cell) in cells_for_diag.iter().enumerate() {
            let frame: CGRect = msg![env; cell frame];
            let hidden: bool = msg![env; cell isHidden];
            let alpha: f32 = msg![env; cell alpha];
            let bg: id = msg![env; cell backgroundColor];
            let subviews: id = msg![env; cell subviews];
            let subview_count: NSUInteger = msg![env; subviews count];
            log!(
                "TABLE-DIAG   row {} cell {:?} frame={:?} hidden={} alpha={} bg={:?} subviews={}",
                index,
                cell,
                frame,
                hidden,
                alpha,
                bg,
                subview_count
            );
            dump_view_tree(env, cell, 3);
        }
    }
}

- (())reloadSections:(id)_sections withRowAnimation:(i32)_animation {
    () = msg![env; this reloadData];
}
- (())reloadRowsAtIndexPaths:(id)_paths withRowAnimation:(i32)_animation {
    () = msg![env; this reloadData];
}
- (i32)numberOfSections {
    let data_source = env.objc.borrow::<UITableViewHostObject>(this).data_source;
    if data_source == nil { return 0; }
    let sel = match env.objc.lookup_selector("numberOfSectionsInTableView:") {
        Some(sel) => sel,
        None => return 1,
    };
    let responds: bool = msg![env; data_source respondsToSelector:sel];
    if !responds { return 1; }
    msg![env; data_source numberOfSectionsInTableView:this]
}
- (i32)numberOfRowsInSection:(i32)section {
    let data_source = env.objc.borrow::<UITableViewHostObject>(this).data_source;
    if data_source == nil { return 0; }
    msg![env; data_source tableView:this numberOfRowsInSection:section]
}
- (id)cellForRowAtIndexPath:(id)path {
    if path == nil { return nil; }
    let cell_paths = env.objc.borrow::<UITableViewHostObject>(this).cell_index_paths.clone();
    for (i, other) in cell_paths.into_iter().enumerate() {
        let equal: bool = msg![env; path isEqual:other];
        if equal {
            return env.objc.borrow::<UITableViewHostObject>(this).cells[i];
        }
    }
    nil
}
- (id)dequeueReusableCellWithIdentifier:(id)identifier {
        if identifier == nil {
            return nil;
        }
        let key = crate::frameworks::foundation::ns_string::to_rust_string(env, identifier)
            .into_owned();
        let found = {
            let host = env.objc.borrow::<UITableViewHostObject>(this);
            host.reuse_pool.iter().position(|(k, _)| *k == key)
        };
        let Some(index) = found else {
            return nil;
        };
        let cell = env
            .objc
            .borrow_mut::<UITableViewHostObject>(this)
            .reuse_pool
            .remove(index)
            .1;
        () = msg![env; cell prepareForReuse];
        // The pool's reference is handed to the caller, which returns the
        // cell from `tableView:cellForRowAtIndexPath:`; `-reloadData`
        // retains it there. Autoreleasing keeps it alive until then.
        () = msg![env; cell autorelease];
        cell
    }
- (id)indexPathForCell:(id)cell {
    if cell == nil { return nil; }
    let host = env.objc.borrow::<UITableViewHostObject>(this);
    for (i, &c) in host.cells.iter().enumerate() {
        if c == cell {
            return host.cell_index_paths[i];
        }
    }
    nil
}
- (id)indexPathForSelectedRow {
        let host = env.objc.borrow::<UITableViewHostObject>(this);
        host.selected_paths.first().copied().unwrap_or(nil)
    }
    - (id)indexPathsForSelectedRows {
        let selected = env.objc.borrow::<UITableViewHostObject>(this).selected_paths.clone();
        if selected.is_empty() {
            return nil;
        }
        let array: id = msg_class![env; NSMutableArray array];
        for path in selected {
            () = msg![env; array addObject:path];
        }
        array
    }
- (())selectRowAtIndexPath:(id)path animated:(bool)_animated scrollPosition:(i32)scroll_position {
        let multiple = env.objc.borrow::<UITableViewHostObject>(this).allows_multiple_selection;
        if path == nil {
            let old = std::mem::take(
                &mut env.objc.borrow_mut::<UITableViewHostObject>(this).selected_paths,
            );
            for other in old {
                let cell: id = msg![env; this cellForRowAtIndexPath:other];
                if cell != nil {
                    () = msg![env; cell setSelected:false animated:false];
                }
                release(env, other);
            }
            return;
        }
        let already = {
            let selected = env.objc.borrow::<UITableViewHostObject>(this).selected_paths.clone();
            let mut found = false;
            for other in selected {
                let equal: bool = msg![env; other isEqual:path];
                if equal {
                    found = true;
                    break;
                }
            }
            found
        };
        if already {
            // Already selected: nothing to add, but the caller may still
            // have asked for the row to be scrolled into view.
            if scroll_position != 0 {
                () = msg![env; this scrollToRowAtIndexPath:path atScrollPosition:scroll_position animated:false];
            }
            return;
        }
        retain(env, path);
        if !multiple {
            let old = std::mem::take(
                &mut env.objc.borrow_mut::<UITableViewHostObject>(this).selected_paths,
            );
            for other in old {
                let cell: id = msg![env; this cellForRowAtIndexPath:other];
                if cell != nil {
                    () = msg![env; cell setSelected:false animated:false];
                }
                release(env, other);
            }
        }
        env.objc
            .borrow_mut::<UITableViewHostObject>(this)
            .selected_paths
            .push(path);
        let cell: id = msg![env; this cellForRowAtIndexPath:path];
        if cell != nil {
            () = msg![env; cell setSelected:true animated:false];
        }
        if scroll_position != 0 {
            () = msg![env; this scrollToRowAtIndexPath:path atScrollPosition:scroll_position animated:false];
        }
    }
- (())deselectRowAtIndexPath:(id)path animated:(bool)_animated {
        if path == nil {
            return;
        }
        let selected = env.objc.borrow::<UITableViewHostObject>(this).selected_paths.clone();
        let mut index = None;
        for (i, other) in selected.iter().enumerate() {
            let other_path: id = *other;
            let equal: bool = msg![env; other_path isEqual:path];
            if equal {
                index = Some(i);
                break;
            }
        }
        let Some(index) = index else {
            return;
        };
        let old = env
            .objc
            .borrow_mut::<UITableViewHostObject>(this)
            .selected_paths
            .remove(index);
        let cell: id = msg![env; this cellForRowAtIndexPath:old];
        if cell != nil {
            () = msg![env; cell setSelected:false animated:false];
        }
        release(env, old);
    }
- (id)indexPathForRowAtPoint:(CGPoint)point {
    let (cells, paths) = {
        let host = env.objc.borrow::<UITableViewHostObject>(this);
        (host.cells.clone(), host.cell_index_paths.clone())
    };
    for (i, cell) in cells.into_iter().enumerate() {
        let frame: CGRect = msg![env; cell frame];
        if point.x >= frame.origin.x
            && point.x < frame.origin.x + frame.size.width
            && point.y >= frame.origin.y
            && point.y < frame.origin.y + frame.size.height
        {
            return paths[i];
        }
    }
    nil
}
- (())scrollToRowAtIndexPath:(id)path atScrollPosition:(i32)position animated:(bool)_animated {
        let cell: id = msg![env; this cellForRowAtIndexPath:path];
        if cell == nil {
            return;
        }
        let frame: CGRect = msg![env; cell frame];
        let bounds: CGRect = msg![env; this bounds];
        let content: CGSize = msg![env; this contentSize];
        let view_h = bounds.size.height;
        let current = bounds.origin.y;
        // UITableViewScrollPosition: 0 = none, 1 = top, 2 = middle,
        // 3 = bottom.
        let y = scroll_offset_for(
            position,
            frame.origin.y,
            frame.size.height,
            view_h,
            content.height,
            current,
        );
        let offset = CGPoint {
            x: bounds.origin.x,
            y,
        };
        () = msg![env; this setContentOffset:offset];
    }
- (())setEditing:(bool)_editing animated:(bool)_animated {}
- (bool)isEditing { false }
- (())setAllowsSelection:(bool)allows {
    env.objc.borrow_mut::<UITableViewHostObject>(this).allows_selection = allows;
}
- (bool)allowsSelection {
    env.objc.borrow::<UITableViewHostObject>(this).allows_selection
}
- (())setAllowsSelectionDuringEditing:(bool)allows {
    env.objc
        .borrow_mut::<UITableViewHostObject>(this)
        .allows_selection_during_editing = allows;
}
- (bool)allowsSelectionDuringEditing {
    env.objc
        .borrow::<UITableViewHostObject>(this)
        .allows_selection_during_editing
}
- (())setAllowsMultipleSelection:(bool)allows {
        env.objc
            .borrow_mut::<UITableViewHostObject>(this)
            .allows_multiple_selection = allows;
        if !allows {
            // Dropping back to single selection keeps the first row.
            let extra = {
                let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
                if host.selected_paths.len() > 1 {
                    host.selected_paths.split_off(1)
                } else {
                    Vec::new()
                }
            };
            for path in extra {
                let cell: id = msg![env; this cellForRowAtIndexPath:path];
                if cell != nil {
                    () = msg![env; cell setSelected:false animated:false];
                }
                release(env, path);
            }
        }
    }
    - (bool)allowsMultipleSelection {
        env.objc
            .borrow::<UITableViewHostObject>(this)
            .allows_multiple_selection
    }
- (())touchesBegan:(id)touches withEvent:(id)event {
    let touch: id = msg![env; touches anyObject];
    let point: CGPoint = msg![env; touch locationInView:this];
    env.objc.borrow_mut::<UITableViewHostObject>(this).selection_touch = Some((touch, point));
    msg_super![env; this touchesBegan:touches withEvent:event]
}
- (())touchesEnded:(id)touches withEvent:(id)event {
    // Read the drag state before the scroll view clears it.
    let dragging: bool = msg![env; this isDragging];
    let tracked = env
        .objc
        .borrow_mut::<UITableViewHostObject>(this)
        .selection_touch
        .take();
    () = msg_super![env; this touchesEnded:touches withEvent:event];
    if let Some((touch, start)) = tracked {
        let ended: id = msg![env; touches anyObject];
        if touch == ended && !dragging {
            let end: CGPoint = msg![env; ended locationInView:this];
            select_tapped_row(env, this, start, end);
        }
    }
}
- (())touchesCancelled:(id)touches withEvent:(id)event {
    env.objc.borrow_mut::<UITableViewHostObject>(this).selection_touch = None;
    msg_super![env; this touchesCancelled:touches withEvent:event]
}
- (())setRowHeight:(f32)height {
    env.objc.borrow_mut::<UITableViewHostObject>(this).row_height = height;
}
- (f32)rowHeight {
    env.objc.borrow::<UITableViewHostObject>(this).row_height
}
- (())setSectionHeaderHeight:(f32)height {
    env.objc.borrow_mut::<UITableViewHostObject>(this).section_header_height = height;
}
- (())setSectionFooterHeight:(f32)height {
    env.objc.borrow_mut::<UITableViewHostObject>(this).section_footer_height = height;
}
- (id)tableHeaderView {
    env.objc.borrow::<UITableViewHostObject>(this).table_header_view
}
- (())setTableHeaderView:(id)view {
    if view != nil { retain(env, view); }
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UITableViewHostObject>(this).table_header_view,
        view,
    );
    if old != nil { release(env, old); }
}
- (id)tableFooterView {
    env.objc.borrow::<UITableViewHostObject>(this).table_footer_view
}
- (())setTableFooterView:(id)view {
    if view != nil { retain(env, view); }
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UITableViewHostObject>(this).table_footer_view,
        view,
    );
    if old != nil { release(env, old); }
}
- (())setSeparatorStyle:(i32)style {
    env.objc.borrow_mut::<UITableViewHostObject>(this).separator_style = style as NSInteger;
}
- (i32)separatorStyle {
    env.objc.borrow::<UITableViewHostObject>(this).separator_style
}
- (())setSeparatorColor:(id)color {
    if color != nil { retain(env, color); }
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UITableViewHostObject>(this).separator_color,
        color,
    );
    if old != nil { release(env, old); }
}
- (id)separatorColor {
    env.objc.borrow::<UITableViewHostObject>(this).separator_color
}
- (())registerClass:(id)_class forCellReuseIdentifier:(id)_identifier {}
- (())registerNib:(id)_nib forCellReuseIdentifier:(id)_identifier {}
- (())beginUpdates {}
- (())endUpdates {}
- (())insertRowsAtIndexPaths:(id)_paths withRowAnimation:(i32)_animation {
    () = msg![env; this reloadData];
}
- (())deleteRowsAtIndexPaths:(id)_paths withRowAnimation:(i32)_animation {
    () = msg![env; this reloadData];
}

@end

@implementation UITableViewController: UIViewController

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UITableViewControllerHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithStyle:(i32)style {
    let this: id = msg_super![env; this init];
    env.objc.borrow_mut::<UITableViewControllerHostObject>(this).style = style;
    this
}

// https://developer.apple.com/documentation/uikit/uitableviewcontroller
- (())loadView {
    let name: id = msg![env; this nibName];
    if name != nil || crate::frameworks::uikit::ui_view_controller::has_archived_view(env, this) {
        () = msg_super![env; this loadView];
        let view = crate::frameworks::uikit::ui_view_controller::loaded_view(env, this);
        let class = env.objc.get_known_class("UITableView", &mut env.mem);
        if msg![env; view isKindOfClass:class] {
            // Preserve explicit connections supplied by the archive.
            let delegate: id = msg![env; view delegate];
            if delegate == nil {
                () = msg![env; view setDelegate:this];
            }
            let source: id = msg![env; view dataSource];
            if source == nil {
                () = msg![env; view setDataSource:this];
            }
            return;
        }
    }
    let frame = <CGRect as Default>::default();
    let style = env.objc.borrow::<UITableViewControllerHostObject>(this).style;
    let table_view: id = msg_class![env; UITableView alloc];
    let table_view: id = msg![env; table_view initWithFrame:frame style:style];

    // UITableViewController owns its table view and, per UIKit, makes itself
    // both the data source and the delegate. Without this the table never asks
    // the controller for any rows and renders empty (a blank white screen).
    () = msg![env; table_view setDataSource:this];
    () = msg![env; table_view setDelegate:this];

    // Устанавливаем таблицу как главную view этого контроллера
    () = msg![env; this setView:table_view];
    release(env, table_view);
}

// Теперь tableView ссылается на реальный UITableView
- (id)tableView {
    msg![env; this view]
}

- (())setTableView:(id)view {
    () = msg![env; this setView:view];
}

- (bool)clearsSelectionOnViewWillAppear {
    !env.objc.borrow::<UITableViewControllerHostObject>(this).preserves_selection
}
- (())setClearsSelectionOnViewWillAppear:(bool)clears {
    env.objc.borrow_mut::<UITableViewControllerHostObject>(this).preserves_selection = !clears;
}
- (())viewWillAppear:(bool)animated {
    () = msg_super![env; this viewWillAppear:animated];
    if msg![env; this clearsSelectionOnViewWillAppear] {
        let table: id = msg![env; this tableView];
        let path: id = msg![env; table indexPathForSelectedRow];
        if path != nil {
            () = msg![env; table deselectRowAtIndexPath:path animated:animated];
        }
    }
}

@end

};


#[cfg(test)]
mod tests {
    use super::{is_tap, scroll_offset_for};
    use crate::frameworks::core_graphics::CGPoint;

    fn point(x: f32, y: f32) -> CGPoint {
        CGPoint { x, y }
    }

    #[test]
    fn a_touch_that_barely_moves_is_a_tap() {
        assert!(is_tap(point(10.0, 10.0), point(10.0, 10.0)));
        assert!(is_tap(point(10.0, 10.0), point(13.0, 14.0)));
    }

    #[test]
    fn a_touch_that_moves_ten_points_is_a_drag() {
        assert!(!is_tap(point(10.0, 10.0), point(10.0, 20.0)));
        assert!(!is_tap(point(10.0, 10.0), point(16.0, 18.0)));
    }

    #[test]
    fn scroll_position_top_puts_the_row_at_the_top() {
        assert_eq!(scroll_offset_for(1, 300.0, 44.0, 480.0, 2000.0, 0.0), 300.0);
    }

    #[test]
    fn scroll_position_middle_centres_the_row() {
        // 480pt view, 44pt row: the row's centre lands on the view's centre.
        assert_eq!(scroll_offset_for(2, 300.0, 44.0, 480.0, 2000.0, 0.0), 82.0);
    }

    #[test]
    fn scroll_position_bottom_puts_the_row_at_the_bottom() {
        assert_eq!(scroll_offset_for(3, 1000.0, 44.0, 480.0, 2000.0, 0.0), 564.0);
    }

    #[test]
    fn scroll_position_none_keeps_the_current_offset() {
        assert_eq!(scroll_offset_for(0, 300.0, 44.0, 480.0, 2000.0, 120.0), 120.0);
    }

    #[test]
    fn scroll_offsets_are_clamped_to_the_scrollable_range() {
        // A row near the top cannot scroll above the content start.
        assert_eq!(scroll_offset_for(1, -50.0, 44.0, 480.0, 2000.0, 0.0), 0.0);
        // A row near the bottom cannot scroll past the last screenful.
        assert_eq!(scroll_offset_for(1, 1900.0, 44.0, 480.0, 2000.0, 0.0), 1520.0);
        // Content shorter than the view has no scrollable range at all.
        assert_eq!(scroll_offset_for(1, 100.0, 44.0, 480.0, 200.0, 0.0), 0.0);
    }
}
