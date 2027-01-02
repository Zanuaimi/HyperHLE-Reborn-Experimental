//! App picker GUI.

mod access_prompt;
mod alert;
mod archive_store;
mod arrangement;
mod classic;
mod home_screen;
pub(crate) mod localization;
mod shortcut;
mod software_update;

use self::arrangement::Arrangement;
use self::home_screen::{run_folder, Drag, FolderContext, FolderResult, GridItem};
use self::localization::{Language, LanguagePreference, LocalizedViews, Text};
use crate::bundle::Bundle;
use crate::guest_clock::{GuestDate, Speed};
use crate::frameworks::core_graphics::cg_affine_transform::{
    CGAffineTransform, CGAffineTransformIdentity,
};
use crate::frameworks::core_graphics::cg_bitmap_context::{
    CGBitmapContextCreate, CGBitmapContextCreateImage,
};
use crate::frameworks::core_graphics::cg_color_space::CGColorSpaceCreateDeviceRGB;
use crate::frameworks::core_graphics::cg_context::{
    CGContextFillRect, CGContextRelease, CGContextScaleCTM, CGContextSetRGBFillColor,
    CGContextTranslateCTM,
};
use crate::frameworks::core_graphics::cg_image::{self, kCGImageAlphaPremultipliedLast};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_run_loop::run_run_loop_single_iteration;
use crate::frameworks::foundation::ns_string;
use crate::frameworks::foundation::NSInteger;
use crate::frameworks::uikit::ui_font::{
    UILineBreakModeClip, UILineBreakModeWordWrap, UITextAlignmentCenter, UITextAlignmentLeft,
    UITextAlignmentRight,
};
use crate::frameworks::uikit::ui_gesture_recognizer::{
    UISwipeGestureRecognizerDirectionLeft, UISwipeGestureRecognizerDirectionRight,
};
use crate::frameworks::uikit::ui_geometry::UIEdgeInsets;
use crate::frameworks::uikit::ui_graphics::{UIGraphicsPopContext, UIGraphicsPushContext};
use crate::frameworks::uikit::ui_keyboard::{
    UIKeyboardTypeDefault, UIKeyboardTypeNumbersAndPunctuation, UIReturnKeyDone,
};
use crate::frameworks::uikit::ui_view::ui_control::ui_button::UIButtonTypeCustom;
use crate::frameworks::uikit::ui_view::ui_control::{
    UIControlEventTouchCancel, UIControlEventTouchDown, UIControlEventTouchDragExit,
    UIControlEventTouchDragInside, UIControlEventTouchDragOutside, UIControlEventTouchUpInside,
    UIControlEventTouchUpOutside, UIControlEventValueChanged, UIControlStateNormal,
};
use crate::fs::BundleData;
use crate::image::{Image, load_image_cached};
use crate::mem::Ptr;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
};
use crate::options::{
    Button, Options, PerformanceOverlayCorner, PerformanceOverlayMode, PresentMode, RendererMode,
    VsyncMode,
};
use crate::paths;
use crate::window::{DeviceFamily, DeviceOrientation};
use crate::Environment;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicI8, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Cached information about a scanned app, stored on disk so the app picker
/// doesn't have to open and parse every `.ipa`/`.app` bundle on every launch.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct CachedApp {
    path: String,
    /// File modification time in nanoseconds since the Unix epoch.
    mtime_ns: u64,
    /// File size in bytes.
    size: u64,
    /// Raw PNG bytes of the app's icon, so it can be re-decoded from the
    /// image cache without re-opening the bundle.
    icon_bytes: Vec<u8>,
    /// Whether iOS would apply the pre-iOS 7 sheen effect to this icon
    /// (`UIPrerenderedIcon` is absent or NO). Needed because the picked icon
    /// bytes are cached before the corners are rounded.
    icon_adds_sheen: bool,
    display_name: String,
    bundle_id: String,
}

/// Path of the app scan cache file, inside the user data directory.
fn app_scan_cache_path() -> PathBuf {
    paths::user_data_base_path().join("app_scan_cache.json")
}

/// Reads the app scan cache from disk. Returns an empty map on any error.
fn read_app_scan_cache() -> HashMap<String, CachedApp> {
    let Ok(text) = std::fs::read_to_string(&app_scan_cache_path()) else {
        return HashMap::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<CachedApp>>(&text) else {
        return HashMap::new();
    };
    list.into_iter().map(|app| (app.path.clone(), app)).collect()
}

/// Writes the app scan cache to disk. Errors are ignored: a failed write just
/// means re-scanning next time.
fn write_app_scan_cache(apps: &[CachedApp]) {
    let Ok(json) = serde_json::to_string(apps) else { return };
    if let Err(error) = std::fs::write(&app_scan_cache_path(), json) {
        log!("Warning: couldn't write app scan cache: {error}");
    }
}

/// File metadata used to decide whether a cached app entry is still valid.
fn file_signature(path: &Path) -> Option<(u64, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((mtime, metadata.len()))
}

/// Pending left (-1) or right (+1) arrow key press, 0 if none. Written by the
/// window event handler and consumed by the picker loop.
static PENDING_ARROW_KEY: AtomicI8 = AtomicI8::new(0);
static PENDING_MOUSE_WHEEL: AtomicI32 = AtomicI32::new(0);

/// Records an arrow key press for the app picker to act on.
pub fn post_arrow_key(dir: i8) {
    PENDING_ARROW_KEY.store(dir, Ordering::Relaxed);
}

pub fn post_mouse_wheel(delta: i32) {
    PENDING_MOUSE_WHEEL.fetch_add(delta, Ordering::Relaxed);
}

struct AppInfo {
    path: PathBuf,
    display_name: String,
    /// `CFBundleIdentifier`, which also names the app's sandbox directory.
    bundle_id: String,
    icon: Option<Image>,
    /// `NSString*`
    display_name_ns_string: Option<id>,
    /// `UIImage*`
    icon_ui_image: Option<id>,
}

fn last_app_record_path() -> PathBuf {
    paths::user_data_base_path().join(paths::LAST_APP_FILE)
}

/// `HYPERHLE_AUTO_LAUNCH` names an app (file name, or a bundle id) inside the
/// apps directory to start immediately, bypassing the home screen. `1` means
/// "the only app there is". Only apps the picker itself would list are
/// accepted, so this can't be used to run something outside the apps folder.
fn auto_launch_app(apps_dir: &Path) -> Option<PathBuf> {
    // Android cannot set environment variables on the app process, so the same
    // request can also be written to a file in the user data directory.
    let request = match std::env::var("HYPERHLE_AUTO_LAUNCH") {
        Ok(value) => value,
        Err(_) => std::fs::read_to_string(
            paths::user_data_base_path().join(paths::AUTO_LAUNCH_FILE),
        )
        .ok()?,
    };
    let request = request.trim().to_string();
    let request = request.as_str();
    if request.is_empty() || request == "0" {
        return None;
    }
    let apps = enumerate_apps(apps_dir).ok()?;
    if request == "1" {
        return match apps.as_slice() {
            [only] => Some(only.path.clone()),
            _ => None,
        };
    }
    apps.iter()
        .find(|app| {
            app.path.file_name().is_some_and(|name| name == request)
                || app.bundle_id == request
                || app.display_name == request
        })
        .map(|app| app.path.clone())
}

fn read_last_app_path() -> Option<PathBuf> {
    let value = std::fs::read_to_string(last_app_record_path()).ok()?;
    Some(PathBuf::from(value.trim()))
}

fn remember_last_app_path(path: &Path) {
    if let Err(error) = std::fs::write(last_app_record_path(), path.to_string_lossy().as_bytes()) {
        log!("Warning: couldn't save last launched app path: {error}");
    }
}

/// App picker entry point. An app named by the auto-launch hook starts without
/// showing the home screen, which is how CI (and the simulator) starts a game
/// on a device where tapping the icon is not scriptable.
pub fn app_picker(
    options: Options,
    show_lock_screen: bool,
) -> Result<(PathBuf, Vec<String>), String> {
    let apps_dir = paths::user_data_base_path().join(paths::APPS_DIR);
    if let Some(app_path) = auto_launch_app(&apps_dir) {
        echo!("Auto-launching: {}", app_path.display());
        let option_args = options_for_shortcut(&options, &app_path);
        return Ok((app_path, option_args));
    }

    let apps = if !apps_dir.is_dir() {
        Err(AppListError::MissingDirectory)
    } else {
        enumerate_apps(&apps_dir).map_err(AppListError::ReadDirectory)
    };

    show_app_picker_gui(options, apps, show_lock_screen)
}

/// Remember the app that a shortcut starts, and get the options for it that the
/// app picker would use.
pub fn options_for_shortcut(options: &Options, app: &Path) -> Vec<String> {
    remember_last_app_path(app);
    let settings = PickerSettings::load(options, crate::window::angle_backend_available());
    settings.start_logging();
    settings.option_args()
}

#[derive(Debug)]
enum AppListError {
    MissingDirectory,
    ReadDirectory(std::io::Error),
}

impl AppListError {
    fn message(&self, language: Language, directory: &Path) -> String {
        let path = directory.display().to_string();
        match self {
            Self::MissingDirectory => language.format(Text::MissingAppsDirectory, &[&path]),
            Self::ReadDirectory(error) => {
                language.format(Text::ReadAppsDirectory, &[&path, &error.to_string()])
            }
        }
    }
}

/// Result of scanning one app bundle: metadata plus the icon's raw bytes
/// (so the icon can be re-decoded from cache without re-opening the bundle).
struct ScanResult {
    path: PathBuf,
    display_name: String,
    bundle_id: String,
    icon_bytes: Option<Vec<u8>>,
    /// See `CachedApp::icon_adds_sheen`.
    icon_adds_sheen: bool,
}

/// Scan a single `.app`/`.ipa` bundle, returning its metadata and icon bytes.
fn scan_one_app(app_path: &Path) -> Option<ScanResult> {
    let (bundle, fs) = BundleData::open_any(app_path)
        .and_then(|bundle_data| {
            Bundle::new_bundle_and_fs_from_host_path(
                bundle_data,
                /* read_only_mode: */ true,
            )
        })
        .ok()?;

    let display_name = bundle.display_name().to_owned();
    let bundle_id = bundle.bundle_identifier().to_owned();

    // Pick the icon exactly like `Bundle::load_icon` does (highest decoded
    // resolution, UIPrerenderedIcon for the sheen), but keep the raw bytes so
    // the scan cache can store them.
    let (icon_bytes, icon_adds_sheen) = match bundle.best_icon_data(&fs) {
        Ok((bytes, add_sheen)) => (Some(bytes), add_sheen),
        Err(e) => {
            log!(
                "Warning: couldn't load icon for app bundle {}: {} (displaying placeholder instead)",
                app_path.display(),
                e
            );
            (None, true)
        }
    };

    Some(ScanResult {
        path: app_path.to_path_buf(),
        display_name,
        bundle_id,
        icon_bytes,
        icon_adds_sheen,
    })
}

fn enumerate_apps(apps_dir: &Path) -> Result<Vec<AppInfo>, std::io::Error> {
    let cache = read_app_scan_cache();
    let mut apps = Vec::new();
    let mut refreshed_cache = Vec::new();
    let mut directories = vec![apps_dir.to_path_buf()];

    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory)? {
            let app_path = entry?.path();
            let extension = app_path.extension();
            if extension == Some(OsStr::new("app")) || extension == Some(OsStr::new("ipa")) {
                let signature = file_signature(&app_path);
                let cached = signature.and_then(|(mtime, size)| {
                    cache.get(app_path.to_str()?).filter(|c| c.mtime_ns == mtime && c.size == size)
                });

                if let Some(cached_app) = cached {
                    // Cache hit: reuse display_name and bundle_id, re-decode the
                    // icon from the image cache (raw RGBA, no PNG decode).
                    let icon = if cached_app.icon_bytes.is_empty() {
                        None
                    } else {
                        load_image_cached(&cached_app.icon_bytes)
                            .ok()
                            .map(|mut image| {
                                image.round_icon_corners(cached_app.icon_adds_sheen);
                                image
                            })
                    };
                    apps.push(AppInfo {
                        path: app_path,
                        display_name: cached_app.display_name.clone(),
                        bundle_id: cached_app.bundle_id.clone(),
                        icon,
                        display_name_ns_string: None,
                        icon_ui_image: None,
                    });
                    refreshed_cache.push(cached_app.clone());
                    continue;
                }

                // Cache miss (or first run): scan the bundle fully.
                let Some(scan) = scan_one_app(&app_path) else {
                    log!(
                        "Warning: couldn't open app bundle {} (skipping)",
                        app_path.display()
                    );
                    continue;
                };

                let icon = scan
                    .icon_bytes
                    .as_ref()
                    .and_then(|bytes| load_image_cached(bytes).ok())
                    .map(|mut image| {
                        image.round_icon_corners(scan.icon_adds_sheen);
                        image
                    });

                apps.push(AppInfo {
                    path: scan.path.clone(),
                    display_name: scan.display_name.clone(),
                    bundle_id: scan.bundle_id.clone(),
                    icon,
                    display_name_ns_string: None,
                    icon_ui_image: None,
                });

                if let Some((mtime, size)) = signature {
                    refreshed_cache.push(CachedApp {
                        path: scan.path.to_string_lossy().to_string(),
                        mtime_ns: mtime,
                        size,
                        icon_bytes: scan.icon_bytes.clone().unwrap_or_default(),
                        icon_adds_sheen: scan.icon_adds_sheen,
                        display_name: scan.display_name.clone(),
                        bundle_id: scan.bundle_id.clone(),
                    });
                }
            } else if app_path.is_dir() {
                directories.push(app_path);
            }
        }
    }

    // Persist the updated cache so the next launch can skip re-scanning.
    write_app_scan_cache(&refreshed_cache);

    apps.sort_by_key(|app| app.display_name.to_uppercase());
    Ok(apps)
}

fn sqlite_file_belongs_to_bundle(
    file_name: &str,
    bundle_id: &str,
    other_bundle_ids: &[&str],
) -> bool {
    let target_prefix = format!("{}_", sqlite_namespace(bundle_id));
    if !file_name.starts_with(target_prefix.as_str()) {
        return false;
    }
    !other_bundle_ids.iter().any(|other_id| {
        if *other_id == bundle_id {
            return false;
        }
        let other_prefix = format!("{}_", sqlite_namespace(other_id));
        other_prefix.len() > target_prefix.len() && file_name.starts_with(other_prefix.as_str())
    })
}

/// Deletes an app completely, like iOS does when an app and its data are
/// removed: the `.app` folder or `.ipa` file in the apps directory, the
/// sandbox folder (`Documents`, `Library`, ...) and the SQLite databases.
fn delete_app(app: &AppInfo, all_apps: &[AppInfo]) -> Result<(), String> {
    // The app goes first. If that fails, its data is kept.
    let removed = if app.path.is_dir() {
        std::fs::remove_dir_all(&app.path)
    } else {
        std::fs::remove_file(&app.path)
    };
    removed.map_err(|e| format!("couldn't delete {}: {}", app.path.display(), e))?;
    echo!("Deleted app: {}", app.path.display());

    // If another installed bundle/IPA shares the exact same bundle identifier,
    // keep the shared sandbox and SQLite databases intact.
    if all_apps
        .iter()
        .any(|other| other.path != app.path && other.bundle_id == app.bundle_id)
    {
        log!(
            "Keeping shared app data for {:?} because another bundle with the same ID remains installed",
            app.bundle_id
        );
        return Ok(());
    }

    // The app is already gone, so failures from here on are only logged.
    if is_plain_name(&app.bundle_id) {
        let sandbox_dir = paths::user_data_base_path()
            .join(paths::SANDBOX_DIR)
            .join(&app.bundle_id);
        if sandbox_dir.exists() {
            match std::fs::remove_dir_all(&sandbox_dir) {
                Ok(()) => echo!("Deleted app data: {}", sandbox_dir.display()),
                Err(e) => log!("Warning: couldn't delete {}: {}", sandbox_dir.display(), e),
            }
        }
    } else {
        log!(
            "Warning: not deleting the data of {:?}, its bundle identifier is not a plain name",
            app.bundle_id
        );
    }

    // touchHLE names each database `{namespace}_{file name}`. Exclude longer
    // sibling namespaces (`com.foo.game_hd_` when deleting `com.foo.game`).
    let other_bundle_ids: Vec<&str> = all_apps
        .iter()
        .filter(|other| other.path != app.path)
        .map(|other| other.bundle_id.as_str())
        .collect();
    let sqlite_dir = paths::user_data_base_path().join(paths::SQLITE_DIR);
    if let Ok(entries) = std::fs::read_dir(&sqlite_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if sqlite_file_belongs_to_bundle(&file_name, &app.bundle_id, &other_bundle_ids)
                && path.is_file()
            {
                if let Err(e) = std::fs::remove_file(&path) {
                    log!("Warning: couldn't delete {}: {}", path.display(), e);
                }
            }
        }
    }
    Ok(())
}

/// The name that libsqlite3.rs uses for an app's databases.
fn sqlite_namespace(bundle_id: &str) -> String {
    bundle_id
        .replace('/', "_")
        .replace('\\', "_")
        .replace(':', "_")
        .replace(' ', "_")
}

/// Whether `name` is one ordinary path component, so that joining it onto a
/// directory can't point somewhere else (e.g. `..` or `a/b`).
fn is_plain_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(_)), None)
        )
}

#[cfg(test)]
mod delete_app_tests {
    use super::*;

    #[test]
    fn sqlite_namespace_matches_libsqlite3() {
        assert_eq!(sqlite_namespace("com.example.game"), "com.example.game");
        assert_eq!(
            sqlite_namespace("com.example.my game"),
            "com.example.my_game"
        );
    }

    #[test]
    fn only_plain_names_are_accepted() {
        assert!(is_plain_name("com.example.game"));
    assert!(!is_plain_name(""));
        assert!(!is_plain_name("."));
        assert!(!is_plain_name(".."));
        assert!(!is_plain_name("a/b"));
        assert!(!is_plain_name("a\\b"));
    }

    #[test]
    fn sqlite_prefix_excludes_longer_sibling_bundle_id() {
        let others = ["com.foo.game_hd", "com.bar.other"];
        assert!(sqlite_file_belongs_to_bundle(
            "com.foo.game_save.sqlite",
            "com.foo.game",
            &others
        ));
        assert!(!sqlite_file_belongs_to_bundle(
            "com.foo.game_hd_save.sqlite",
            "com.foo.game",
            &others
        ));
    }
}

/// Watch state for detecting a newly copied-in .ipa file.
struct IpaWatch {
    last_seen: Vec<(String, u64)>,
    dirty: bool,
    last_change: Option<Instant>,
}

/// List the .ipa files directly inside the apps directory, as (name, size).
///
/// The size matters: a file that is still being copied grows, and must not
/// be opened until it is complete. This is cheap enough to poll every
/// run-loop iteration, unlike a full [enumerate_apps], which opens every
/// app bundle.
fn list_top_level_ipa_files(apps_dir: &Path) -> Vec<(String, u64)> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(apps_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension() == Some(OsStr::new("ipa")) {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                files.push((name, size));
            }
        }
    }
    files.sort();
    files
}

/// How long the .ipa listing must stay unchanged before the app grid is
/// refreshed, so that a file that is still being copied is left alone.
const IPA_COPY_SETTLE_TIME: Duration = Duration::from_millis(500);

#[derive(Default)]
struct AppPickerDelegateHostObject {
    switch_motions: Vec<classic::SwitchMotion>,
    switches: HashMap<id, classic::SwitchTracking>,
    icon_tapped: id,
    // Set by the add-app tile; kept separately from icon_tapped because the
    // picker needs to wait for a newly copied IPA to settle before reloading.
    add_ipa: bool,
    recent_app_tapped: bool,
    status_accessory_tapped: bool,
    access_prompt_confirm: bool,
    access_prompt_cancel: bool,
    access_prompt_submit: bool,
    // Actions used by the built-in Internet Archive store screen.
    archive_store_close: bool,
    archive_store_search: bool,
    archive_store_previous: bool,
    archive_store_next: bool,
    archive_store_back: bool,
    archive_store_retry: bool,
    archive_store_cancel: bool,
    archive_store_item: Option<NSInteger>,
    archive_store_download: Option<NSInteger>,
    archive_store_tab: Option<NSInteger>,
    archive_store_sort: bool,
    archive_store_fuzzy: bool,
    archive_store_queue_action: Option<NSInteger>,
    archive_store_tap: Option<CGPoint>,
    settings_show: bool,
    settings_hide: bool,
    software_update_show: bool,
    settings_open_page: Option<NSInteger>,
    settings_back: bool,
    settings_input_done: Option<NSInteger>,
    settings_input_cancel: Option<NSInteger>,
    software_update_back: bool,
    software_update_action: bool,
    software_update_learn_more: bool,
    software_update_channel: bool,
    scale_hack_default: bool,
    scale_hack1: bool,
    scale_hack2: bool,
    scale_hack3: bool,
    scale_hack4: bool,
    orientation_default: bool,
    orientation_landscape_left: bool,
    orientation_landscape_right: bool,
    orientation_portrait_upside_down: bool,
    analog_stick_tilt_controls: Option<bool>,
    network: Option<bool>,
    game_center_authenticated: Option<bool>,
    show_fps: Option<bool>,
    trace_gl_errors: Option<bool>,
    trace_gl_draws: Option<bool>,
    vsync: Option<VsyncMode>,
    present_mode: Option<PresentMode>,
    fix_texture_min_filter: Option<Option<bool>>,
    present_rotate: Option<Option<u32>>,
    print_fps: Option<bool>,
    popup_errors: Option<bool>,
    controller_to_touch: Option<Option<bool>>,
    manual_value: Option<(NSInteger, String)>,
    overlay_mode: Option<PerformanceOverlayMode>,
    overlay_corner: Option<PerformanceOverlayCorner>,
    cheat_engine: Option<bool>,
    granny_invincible: Option<bool>,
    fruit_ninja_invincible: Option<bool>,
    a8_money: Option<bool>,
    quick_menu: Option<bool>,
    touch_move_merge: Option<bool>,
    /// "Bind buttons" (Settings > Display): the BlueStacks-style overlay.
    bind_buttons: Option<bool>,
    dladdr: Option<bool>,
    zero_memory_on_alloc: Option<bool>,
    ignore_main_runloop_stop: Option<bool>,
    debug_log: Option<bool>,
    speed_tag: Option<i32>,
    log_filter_choice: Option<crate::log::LogFilter>,
    /// `Some(..)` only when the user just flipped the switch: `None` means no
    /// change is pending. The saved state is tri-state (see `PickerSettings`).
    rotation_fix: Option<bool>,
    /// `Some(..)` only when the user just flipped the switch.
    fix_movie_player: Option<bool>,
    /// `Some(..)` only when the user just flipped the switch.
    manual_ui_rotation: Option<bool>,
    preserve_dyld_stubs: Option<bool>,
    corruption_mode: Option<CorruptionMode>,
    corruption_mode_changed: bool,
    corruption_startup_delay: Option<StartupDelayPreset>,
    corruption_cooldown: Option<CooldownPreset>,
    skip_movie_player: Option<bool>,
    /// `Some(..)` only when the user just flipped the "Fix text" switch.
    fix_text: Option<bool>,
    /// `Some(..)` only when the user just flipped the "Legacy GLES buffers"
    /// switch.
    legacy_gles_buffers: Option<bool>,
    /// `Some(..)` only when the user just flipped the "Stretch fix" switch.
    stretch_fix: Option<bool>,
    /// `Some(..)` only when the user just picked an entry of the RAM limiter
    /// dropdown.
    memory_limit_tag: Option<i32>,
    /// `Some(..)` when a key of the custom-size keypad was tapped: a digit
    /// `0`-`9`, or [CUSTOM_LIMIT_BACKSPACE_KEY].
    memory_limit_custom_key: Option<i32>,
    memory_limit_custom_confirm: bool,
    memory_limit_custom_cancel: bool,
    date_tag: Option<i32>,
    date_toggle: bool,
    /// Like `memory_limit_custom_key`, for the date keypad.
    date_custom_key: Option<i32>,
    date_custom_confirm: bool,
    date_custom_cancel: bool,
    preserve_aspect_ratio: Option<bool>,
    show_lock_screen: Option<bool>,
    force_composition: Option<bool>,
    renderer_mode_tag: Option<i32>,
    /// `Some(..)` only when the user just tapped a "GLES 3 mode" segment
    /// (`Some(None)` is Off).
    no_gles3: Option<Option<bool>>,
    fullscreen: Option<bool>,
    device_model_tag: Option<i32>,
    /// Progress along the settings scrollbar track while it is being dragged.
    settings_scroll_to: Option<CGFloat>,
    language_tag: Option<i32>,
    ui_language: Option<LanguagePreference>,
    gles2_mode: Option<Gles2Mode>,
    /// Set when a finger goes down on an app icon (`UIControlEventTouchDown`).
    icon_touch_down: id,
    /// Set when a touch that started on an icon stops being a tap.
    icon_touch_cancelled: bool,
    /// Where the finger on an icon is in `picker_view`.
    icon_touch_point: CGPoint,
    /// Set when a finger that went down on an icon was lifted, wherever it was.
    icon_released: bool,
    /// The view that all others of the picker are in.
    picker_view: id,
    /// The tag of the button that was tapped in an alert.
    alert_button: Option<usize>,
    /// Set when an open folder should close.
    folder_close: bool,
    /// Set when the name of a folder has been typed in.
    folder_named: bool,
    remove_icon: Option<usize>,
    finish_icon_editing: bool,
    delete_cancel: bool,
    delete_confirm: bool,
    /// Set when the user taps the reset row in Settings.
    settings_reset: bool,
    /// Set when the user confirms resetting the settings to their defaults.
    reset_confirm: bool,
    /// Set when the user backs out of resetting the settings to their defaults.
    reset_cancel: bool,
    /// Set when the "settings couldn't be saved" notice is dismissed.
    save_error_dismiss: bool,
    /// Set when the horizontal swipe recognizers fire (old-iOS page change).
    swipe_left: bool,
    swipe_right: bool,
    lock_screen_unlocked: bool,
    lock_slider_progress: f32,
    lock_thumb_range: f32,
    lock_slider_armed: bool,
}
impl HostObject for AppPickerDelegateHostObject {}


/// The choices offered by the "RAM Limiter" dropdown, in display order:
/// `None` is "Default" (the Device model decides), otherwise the cap in MiB.
/// The "Custom…" entry that opens the size keypad is appended by
/// [memory_limit_dropdown_spec] and tagged [MEMORY_LIMIT_CUSTOM_TAG].
const MEMORY_LIMIT_CHOICES: &[Option<u32>] = &[
    None,
    Some(32),
    Some(64),
    Some(128),
    Some(256),
    Some(512),
    Some(1024),
    Some(2048),
];

/// The dropdown tag of the "Custom…" entry, which is not a size of its own.
const MEMORY_LIMIT_CUSTOM_TAG: i32 = MEMORY_LIMIT_CHOICES.len() as i32;

/// The button title of the "RAM Limiter" dropdown for a choice.
fn memory_limit_label(language: Language, choice: Option<u32>) -> String {
    match choice {
        None => language.text(Text::Default).to_owned(),
        Some(mb) if mb >= 1024 && mb % 1024 == 0 => format!("{} GB", mb / 1024),
        Some(mb) => format!("{mb} MB"),
    }
}

/// The dropdown tag of a RAM limiter choice (`0` is "Default").
///
/// A size that isn't one of the presets is a custom one: it keeps the
/// "Custom…" row ticked, so reopening the settings screen still shows where
/// the current value came from.
fn memory_limit_tag(choice: Option<u32>) -> i32 {
    MEMORY_LIMIT_CHOICES
        .iter()
        .position(|candidate| *candidate == choice)
        .map_or(MEMORY_LIMIT_CUSTOM_TAG, |index| index as i32)
}

/// The RAM limiter choice of a dropdown tag.
///
/// The "Custom…" tag has no size of its own (it opens the keypad), so it maps
/// to `None` like any other tag that names no preset.
fn memory_limit_choice(tag: Option<i32>) -> Option<u32> {
    tag.and_then(|tag| MEMORY_LIMIT_CHOICES.get(tag as usize).copied().flatten())
}

/// Digits a custom size may have. Four allows "3072" and still refuses
/// nonsense like a pasted phone number.
const CUSTOM_LIMIT_MAX_DIGITS: usize = 4;
/// Smallest and largest custom sizes, in MiB. The upper bound leaves room for
/// the app's segments, stacks and the null segment inside the guest's 4 GiB
/// address space.
const CUSTOM_LIMIT_MIN_MB: u32 = 1;
const CUSTOM_LIMIT_MAX_MB: u32 = 3072;
/// Keypad tag of the backspace key (`0`-`9` are the digits).
const CUSTOM_LIMIT_BACKSPACE_KEY: i32 = 10;

/// The size a custom-limit keypad input means, in MiB.
///
/// This is the whole point of the keypad: the digits are mebibytes, so "10" is
/// 10 MB and "3000" is about 3 GB. `None` for an empty, non-numeric or
/// zero input, which leaves the previous cap alone; anything above the
/// ceiling is clamped rather than refused, since typing one digit too many
/// shouldn't lose the value.
fn custom_memory_limit_mb(input: &str) -> Option<u32> {
    if input.is_empty()
        || input.len() > CUSTOM_LIMIT_MAX_DIGITS
        || !input.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let mb: u32 = input.parse().ok()?;
    if mb < CUSTOM_LIMIT_MIN_MB {
        return None;
    }
    Some(mb.min(CUSTOM_LIMIT_MAX_MB))
}

/// What the keypad shows above the digits: the size as the dropdown would
/// label it, so "3000" reads as "3000 MB" and "3072" as "3 GB".
fn custom_memory_limit_display(input: &str) -> String {
    if input.is_empty() {
        return "—".to_string();
    }
    match custom_memory_limit_mb(input) {
        // An actual number has the same label in both languages.
        Some(mb) => memory_limit_label(Language::English, Some(mb)),
        // Only reachable for "0": show what was typed so the keypad still
        // echoes the finger presses.
        None => format!("{input} MB"),
    }
}

const DATE_DEFAULT_TAG: i32 = 0;
const DATE_CUSTOM_TAG: i32 = 1;
/// The date keypad takes the eight digits of YYYYMMDD.
const DATE_DIGITS: usize = 8;

fn date_tag(date: Option<GuestDate>) -> i32 {
    if date.is_some() { DATE_CUSTOM_TAG } else { DATE_DEFAULT_TAG }
}

fn date_label(language: Language, date: Option<GuestDate>) -> String {
    date.map_or_else(|| language.text(Text::Default).to_owned(), |date| date.to_string())
}

/// What the date keypad shows above the digits: the date typed so far, with
/// the letters of the format in the places of the missing digits.
fn date_input_display(input: &str) -> String {
    let digits: String = input.chars().chain("YYYYMMDD".chars().skip(input.len())).collect();
    format!("{}-{}-{}", &digits[..4], &digits[4..6], &digits[6..])
}

#[derive(Clone, PartialEq)]
struct PickerSettings {
    scale_hack: Option<NonZeroU32>,
    orientation: Option<DeviceOrientation>,
    fullscreen: bool,
    preserve_aspect_ratio: bool,
    renderer_mode: RendererMode,
    show_lock_screen: bool,
    force_composition: bool,
    show_fps: bool,
    trace_gl_errors: bool,
    trace_gl_draws: bool,
    vsync: VsyncMode,
    present_mode: PresentMode,
    fix_texture_min_filter: Option<bool>,
    present_rotate: Option<u32>,
    print_fps: bool,
    popup_errors: bool,
    deadzone: f32,
    x_tilt_range: f32,
    y_tilt_range: f32,
    x_tilt_offset: f32,
    y_tilt_offset: f32,
    /// `None` lets per-app option profiles provide controller mappings.
    controller_to_touch: Option<bool>,
    /// Manual fields only override profiles after the user commits an edit.
    manual_value_overrides: BTreeSet<NSInteger>,
    button_to_touch: HashMap<Button, (f32, f32)>,
    dpad_to_touch: Option<(f32, f32, f32, f32)>,
    stick_to_touch: Option<(f32, f32, f32, f32)>,
    fps_limit: Option<f64>,
    debug_log: Option<bool>,
    game_speed: Option<Speed>,
    log_filter: crate::log::LogFilter,
    overlay_mode: PerformanceOverlayMode,
    overlay_corner: PerformanceOverlayCorner,
    /// `None` leaves these compatibility fixes to the command line and the
    /// app-specific options files. `Some(..)` is the global preference from
    /// Settings, used unless the selected app's profile specifies otherwise.
    rotation_fix: Option<bool>,
    fix_movie_player: Option<bool>,
    skip_movie_player: Option<bool>,
    manual_ui_rotation: Option<bool>,
    preserve_dyld_stubs: Option<bool>,
    dladdr: Option<bool>,
    zero_memory_on_alloc: Option<bool>,
    ignore_main_runloop_stop: Option<bool>,
    corruption_mode: CorruptionMode,
    corruption_startup_delay: StartupDelayPreset,
    corruption_cooldown: CooldownPreset,
    corruption_bytes_per_burst: u32,
    corruption_max_offset: Option<u32>,
    corruption_seed: u64,
    gles2_mode: Gles2Mode,
    /// `--fix-text`: use the newer Core Text font registration/lookup and
    /// em-based glyph metrics. `None` leaves the legacy text path in charge;
    /// `Some(..)` is an explicit choice from Settings > Graphics.
    fix_text: Option<bool>,
    /// `--no-gles3`: pretend the GPU has no OpenGL ES 3.0 support, so apps
    /// that feature-test for it take their older GLES renderer instead.
    /// `None` leaves the choice to the command line and the app-specific
    /// options files; `Some(..)` is the global preference from Settings >
    /// Graphics, including an explicit "off" for apps without a profile.
    no_gles3: Option<bool>,
    /// `--legacy-gles-buffers`: use the lenient pre-rework emulation of
    /// OpenGL ES buffer objects, for games whose streaming loaders assume a
    /// buffer mapping cannot fail. `None` keeps the default storage policy,
    /// `Some(..)` is an explicit choice from Settings > Graphics.
    legacy_gles_buffers: Option<bool>,
    /// "Stretch fix" (Settings > Graphics): launch the app with
    /// `--landscape-uiscreen-bounds --present-rotate=0`. That makes an app
    /// which allocates its renderbuffer before it is attached to a window see
    /// landscape UIScreen bounds, and stops the presenter from rotating (and
    /// so stretching) the frame a second time. `None` leaves the choice to
    /// the command line and the app-specific profiles; `Some(..)` is an
    /// explicit choice from Settings > Graphics.
    stretch_fix: Option<bool>,
    /// `None` is the date of the host.
    guest_date: Option<GuestDate>,
    /// `None` is "Default" (the Device model decides, unless an options file
    /// sets the cap).
    /// `Some(..)` is an explicit "RAM Limiter" choice, in MiB.
    memory_limit_mb: Option<u32>,
    cheat_engine: bool,
    granny_invincible: Option<bool>,
    fruit_ninja_invincible: Option<bool>,
    a8_money: Option<bool>,
    /// Show the in-game quick menu (the pause button in the top-left corner).
    quick_menu: bool,
    /// Fold queued touch moves into one delivery (`--touch-move-merge=all`).
    /// Off delivers every sample like iOS.
    touch_move_merge: bool,
    /// Show the "Bind buttons" overlay (the gamepad-to-touch markers).
    bind_buttons: bool,
    network: bool,
    game_center_authenticated: bool,
    analog_stick_tilt_controls: bool,
    device_model_tag: Option<i32>,
    language_tag: Option<i32>,
    ui_language: LanguagePreference,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Gles2Mode {
    #[default]
    Off,
    PreferContext,
    Compatibility,
}

impl Gles2Mode {
    fn selected_index(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::PreferContext => 1,
            Self::Compatibility => 2,
        }
    }

    fn short_name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::PreferContext => "prefer-context",
            Self::Compatibility => "compatibility",
        }
    }

    fn from_short_name(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "prefer-context" => Some(Self::PreferContext),
            "compatibility" => Some(Self::Compatibility),
            _ => None,
        }
    }

    fn arguments(self) -> Vec<String> {
        match self {
            Self::Off => Vec::new(),
            Self::PreferContext => vec!["--prefer-gles2-context".to_string()],
            Self::Compatibility => vec!["--gles2-compat".to_string()],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CorruptionMode {
    Off,
    Corrupt,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StartupDelayPreset {
    #[default]
    Immediate,
    FiveSeconds,
    FifteenSeconds,
    ThirtySeconds,
}

impl StartupDelayPreset {
    const ALL: [Self; 4] = [
        Self::Immediate,
        Self::FiveSeconds,
        Self::FifteenSeconds,
        Self::ThirtySeconds,
    ];

    fn short_name(self) -> &'static str {
        match self {
            Self::Immediate => "0",
            Self::FiveSeconds => "5",
            Self::FifteenSeconds => "15",
            Self::ThirtySeconds => "30",
        }
    }

    fn from_short_name(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|preset| preset.short_name() == value)
    }

    fn selected_index(self) -> usize {
        Self::ALL.iter().position(|preset| *preset == self).unwrap()
    }

    fn duration(self) -> std::time::Duration {
        std::time::Duration::from_secs(match self {
            Self::Immediate => 0,
            Self::FiveSeconds => 5,
            Self::FifteenSeconds => 15,
            Self::ThirtySeconds => 30,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CooldownPreset {
    #[default]
    HalfSecond,
    OneSecond,
    FiveSeconds,
    TenSeconds,
}

impl CooldownPreset {
    const ALL: [Self; 4] = [
        Self::HalfSecond,
        Self::OneSecond,
        Self::FiveSeconds,
        Self::TenSeconds,
    ];

    fn short_name(self) -> &'static str {
        match self {
            Self::HalfSecond => "0.5",
            Self::OneSecond => "1",
            Self::FiveSeconds => "5",
            Self::TenSeconds => "10",
        }
    }

    fn from_short_name(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|preset| preset.short_name() == value)
    }

    fn selected_index(self) -> usize {
        Self::ALL.iter().position(|preset| *preset == self).unwrap()
    }

    fn duration(self) -> std::time::Duration {
        match self {
            Self::HalfSecond => std::time::Duration::from_millis(500),
            Self::OneSecond => std::time::Duration::from_secs(1),
            Self::FiveSeconds => std::time::Duration::from_secs(5),
            Self::TenSeconds => std::time::Duration::from_secs(10),
        }
    }
}

impl CorruptionMode {
    fn short_name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Corrupt => "corrupt",
        }
    }

    fn from_short_name(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "corrupt" => Some(Self::Corrupt),
            _ => None,
        }
    }

    fn selected_index(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Corrupt => 1,
        }
    }
}

fn saved_renderer_mode(contents: &str) -> Option<RendererMode> {
    let mut renderer_mode = None;
    let mut legacy_mode = None;
    for line in contents.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "renderer_mode" => {
                if let Ok(mode) = RendererMode::from_short_name(value) {
                    renderer_mode = Some(mode);
                }
            }
            "gles_native" => match value {
                "true" => legacy_mode = Some(RendererMode::NativeGles),
                "false" => legacy_mode = Some(RendererMode::Angle),
                _ => (),
            },
            _ => (),
        }
    }
    renderer_mode.or(legacy_mode)
}

impl PickerSettings {
    /// Command-line options for an app that is started with these settings
    fn option_args(&self) -> Vec<String> {
        let show_fullscreen_row = !crate::window::Window::rotatable_fullscreen();
        let mut option_args = Vec::new();
        // Apply user-specified overrides
        if let Some(scale_hack) = self.scale_hack {
            option_args.push(format!("--scale-hack={}", scale_hack.get()));
        }
        if let Some(orientation) = self.orientation {
            option_args.push(
                match orientation {
                    DeviceOrientation::LandscapeLeft => "--landscape-left",
                    DeviceOrientation::LandscapeRight => "--landscape-right",
                    DeviceOrientation::PortraitUpsideDown => "--upside-down",
                    _ => todo!(),
                }
                .to_string(),
            );
        }
        if self.fullscreen {
            option_args.push("--fullscreen".to_string());
        } else {
            option_args.push("--no-fullscreen".to_string());
        }
        if show_fullscreen_row {
            option_args.push(
                if self.preserve_aspect_ratio {
                    "--preserve-aspect-ratio"
                } else {
                    "--no-preserve-aspect-ratio"
                }
                .to_string(),
            );
        }
        if !self.analog_stick_tilt_controls {
            option_args.push("--disable-analog-stick-tilt-controls".to_string());
        } else {
            option_args.push("--enable-analog-stick-tilt-controls".to_string());
        }
        if self.network {
            option_args.push("--allow-network-access".to_string());
        } else {
            option_args.push("--no-network-access".to_string());
        }
        option_args.push(quick_options_trainer_argument(self.cheat_engine).to_string());
        if let Some(enabled) = self.a8_money {
            let flag = if enabled { "--a8-money" } else { "--no-a8-money" };
            option_args.push(flag.to_string());
        }
        if let Some(enabled) = self.granny_invincible {
            option_args.push(
                if enabled { "--granny-invincible" } else { "--no-granny-invincible" }
                    .to_string(),
            );
        }
        if let Some(enabled) = self.fruit_ninja_invincible {
            option_args.push(
                if enabled {
                    "--fruit-ninja-invincible"
                } else {
                    "--no-fruit-ninja-invincible"
                }
                .to_string(),
            );
        }
        if let Some(enabled) = self.dladdr {
            option_args.push(quick_options_dladdr_argument(enabled).to_string());
        }
        option_args.push(
            if self.quick_menu {
                "--quick-menu"
            } else {
                "--no-quick-menu"
            }
            .to_string(),
        );
        option_args.push(
            if self.bind_buttons {
                "--bind-buttons"
            } else {
                "--no-bind-buttons"
            }
            .to_string(),
        );
        option_args.push(
            if self.game_center_authenticated {
                "--game-center-authenticated"
            } else {
                "--no-game-center-authenticated"
            }
            .to_string(),
        );

        let show_fps = self.show_fps && !crate::gles::perf_overlay::hidden_by_environment();
        let overlay = if show_fps { "on" } else { "off" };
        option_args.push(format!("--overlay={overlay}"));
        option_args.push(format!(
            "--overlay-mode={}",
            self.overlay_mode.short_name()
        ));
        option_args.push(format!(
            "--overlay-corner={}",
            self.overlay_corner.short_name()
        ));

        let force_composition = quick_options_force_composition_argument(self.force_composition);
        option_args.push(force_composition.to_string());

        if let Some(date) = self.guest_date {
            option_args.push(format!("--date={date}"));
        }
        option_args.extend(quick_options_ram_limiter_arguments(self.memory_limit_mb));
        if self.manual_value_overrides.contains(&MANUAL_FPS_LIMIT) {
            option_args.push(format!(
                "--fps-limit={}",
                format_optional_float(self.fps_limit)
            ));
        }

        // The compatibility fixes are only emitted when the Settings screen
        // actually set them (see `quick_options_fix_arguments`).
        option_args.extend(quick_options_fix_arguments(
            self.rotation_fix,
            self.fix_movie_player,
            self.fix_text,
        ));
        if let Some(enabled) = self.skip_movie_player {
            option_args.push((if enabled { "--skip-movie-player" } else { "--no-skip-movie-player" }).to_string());
        }
        // Like the two fixes above, only emitted once the Settings screen made
        // an explicit choice, so an app-specific `--no-gles3` in the options
        // files survives an untouched switch.
        if let Some(arg) = quick_options_no_gles3_argument(self.no_gles3) {
            option_args.push(arg.to_string());
        }
        // Same policy as the switch above: an untouched switch leaves any
        // per-app `--legacy-gles-buffers` in the options files in charge.
        if let Some(enabled) = self.legacy_gles_buffers {
            option_args.push(quick_options_legacy_gles_buffers_argument(enabled).to_string());
        }
        // "Stretch fix": the two options always travel together, so an app
        // that draws in interface orientation gets landscape UIScreen bounds
        // and is not rotated a second time. An untouched switch emits
        // nothing, so app-specific profiles and the command line keep their
        // say, exactly like the other tri-state switches above.
        if let Some(enabled) = self.stretch_fix {
            option_args.extend(quick_options_stretch_fix_arguments(enabled));
        }
        // Always emit the global driver preference. The selected app's options
        // can specify a different driver when required.
        option_args.push(quick_options_renderer_mode_argument(self.renderer_mode).to_string());
        if let Some(speed) = self.game_speed {
            option_args.push(format!("--game-speed={}", speed.label()));
        }
        option_args.push(
            quick_options_trace_gl_errors_argument(self.trace_gl_errors).to_string(),
        );
        option_args.push(
            quick_options_trace_gl_draws_argument(self.trace_gl_draws).to_string(),
        );
        option_args.push(
            if self.touch_move_merge {
                "--touch-move-merge=all"
            } else {
                "--touch-move-merge=0"
            }
            .to_string(),
        );
        option_args.extend(self.gles2_mode.arguments());
        option_args.extend(quick_options_picker_settings_arguments(self));

        if let Some(tag) = self.device_model_tag {
            let tag = tag as NSInteger;
            if tag == DEVICE_TAG_DEFAULT {
                // No override — fall back to the app bundle / built-in default.
            } else if tag == DEVICE_TAG_AUTO {
                option_args.push("--device-family=auto".to_string());
            } else if let Some(family) = crate::window::DeviceFamily::for_tag(tag as usize) {
                option_args.push(format!("--device-family={}", family.option_name()));
            }
        }

        if let Some(arg) = language_argument(self.language_tag) {
            option_args.push(arg);
        }

        if let Some(enabled) = self.debug_log {
            option_args.push(if enabled { "--debug-log" } else { "--no-debug-log" }.to_string());
        }

        option_args.push(format!("--log-filter={}", self.log_filter.name()));
        option_args
    }

    /// Start logging before an app is opened, not just after the guest
    /// environment has been constructed.
    fn start_logging(&self) {
        if let Some(enabled) = self.debug_log {
            crate::log::set_debug_log_enabled(enabled);
        }
        crate::log::start_log_filter(self.log_filter);
    }

    fn load(options: &Options, angle_backend_available: bool) -> Self {
        let path = paths::user_data_base_path().join(paths::PICKER_SETTINGS_FILE);
        match std::fs::read_to_string(path) {
            Ok(contents) => Self::from_saved(options, angle_backend_available, &contents),
            Err(_) => Self::from_options(options, angle_backend_available),
        }
    }

    fn from_saved(options: &Options, angle_backend_available: bool, contents: &str) -> Self {
        let mut settings = Self::from_options(options, angle_backend_available);
        if let Some(mode) = saved_renderer_mode(contents) {
            settings.renderer_mode = mode;
        }
        for line in contents.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "scale_hack" => {
                    settings.scale_hack = match value {
                        "default" => None,
                        _ => value.parse().ok().and_then(NonZeroU32::new),
                    }
                }
                "orientation" => {
                    settings.orientation = match value {
                        "default" => None,
                        "landscape-left" => Some(DeviceOrientation::LandscapeLeft),
                        "landscape-right" => Some(DeviceOrientation::LandscapeRight),
                        "upside-down" => Some(DeviceOrientation::PortraitUpsideDown),
                        _ => settings.orientation,
                    }
                }
                "fullscreen" => set_bool(value, &mut settings.fullscreen),
                "preserve_aspect_ratio" => set_bool(value, &mut settings.preserve_aspect_ratio),
                "show_lock_screen" => set_bool(value, &mut settings.show_lock_screen),
                "force_composition" => set_bool(value, &mut settings.force_composition),
                "show_fps" => set_bool(value, &mut settings.show_fps),
                "trace_gl_errors" => set_bool(value, &mut settings.trace_gl_errors),
                "trace_gl_draws" => set_bool(value, &mut settings.trace_gl_draws),
                "vsync" => {
                    if let Ok(mode) = VsyncMode::from_short_name(value) {
                        settings.vsync = mode;
                    }
                }
                "present_mode" => {
                    if let Ok(mode) = PresentMode::from_short_name(value) {
                        settings.present_mode = mode;
                    }
                }
                "fix_texture_min_filter" => {
                    set_bool_override(value, &mut settings.fix_texture_min_filter)
                }
                "present_rotate" => {
                    settings.present_rotate = match value {
                        "default" => None,
                        _ => value
                            .parse::<u32>()
                            .ok()
                            .filter(|degree| matches!(degree, 0 | 90 | 180 | 270))
                            .or(settings.present_rotate),
                    }
                }
                "print_fps" => set_bool(value, &mut settings.print_fps),
                "popup_errors" => set_bool(value, &mut settings.popup_errors),
                "deadzone" => {
                    settings.deadzone =
                        parse_clamped_f32(value, 0.0, 0.95).unwrap_or(settings.deadzone)
                }
                "x_tilt_range" => {
                    settings.x_tilt_range =
                        parse_clamped_f32(value, -360.0, 360.0).unwrap_or(settings.x_tilt_range)
                }
                "y_tilt_range" => {
                    settings.y_tilt_range =
                        parse_clamped_f32(value, -360.0, 360.0).unwrap_or(settings.y_tilt_range)
                }
                "x_tilt_offset" => {
                    settings.x_tilt_offset =
                        parse_clamped_f32(value, -360.0, 360.0).unwrap_or(settings.x_tilt_offset)
                }
                "y_tilt_offset" => {
                    settings.y_tilt_offset =
                        parse_clamped_f32(value, -360.0, 360.0).unwrap_or(settings.y_tilt_offset)
                }
                "controller_to_touch" => {
                    set_bool_override(value, &mut settings.controller_to_touch)
                }
                "manual_value_overrides" => {
                    settings.manual_value_overrides = parse_manual_value_overrides(value);
                }
                "button_to_touch" => {
                    if let Some(mappings) = parse_button_mappings(value) {
                        settings.button_to_touch = mappings;
                    }
                }
                "dpad_to_touch" => {
                    if let Some(mapping) = parse_touch_region(value) {
                        settings.dpad_to_touch = mapping;
                    }
                }
                "stick_to_touch" => {
                    if let Some(mapping) = parse_touch_region(value) {
                        settings.stick_to_touch = mapping;
                    }
                }
                "fps_limit" => {
                    if let Some(limit) = parse_fps_limit(value) {
                        settings.fps_limit = limit;
                    }
                }
                "corruption_bytes_per_burst" => {
                    settings.corruption_bytes_per_burst = parse_clamped_u32(value, 1, 64)
                        .unwrap_or(settings.corruption_bytes_per_burst)
                }
                "corruption_max_offset" => {
                    if let Some(max_offset) = parse_max_offset(value) {
                        settings.corruption_max_offset = max_offset;
                    }
                }
                "corruption_seed" => {
                    settings.corruption_seed =
                        parse_clamped_u64(value, 0, u64::MAX).unwrap_or(settings.corruption_seed)
                }
                "debug_log" => set_bool_override(value, &mut settings.debug_log),
                "game_speed" => settings.game_speed = Speed::from_label(value),
                "log_filter" => {
                    settings.log_filter =
                        crate::log::LogFilter::from_name(value).unwrap_or_default()
                }
                "overlay_mode" => {
                    if let Some(mode) = PerformanceOverlayMode::from_short_name(value) {
                        settings.overlay_mode = mode;
                    }
                }
                "overlay_corner" => {
                    if let Some(corner) = PerformanceOverlayCorner::from_short_name(value) {
                        settings.overlay_corner = corner;
                    }
                }
                "rotation_fix" => set_bool_override(value, &mut settings.rotation_fix),
                "fix_movie_player" => set_bool_override(value, &mut settings.fix_movie_player),
                "manual_ui_rotation" => set_bool_override(value, &mut settings.manual_ui_rotation),
                "preserve_dyld_stubs" => set_bool_override(value, &mut settings.preserve_dyld_stubs),
                "dladdr" => set_bool_override(value, &mut settings.dladdr),
                "zero_memory_on_alloc" => {
                    set_bool_override(value, &mut settings.zero_memory_on_alloc)
                }
                "ignore_main_runloop_stop" => {
                    set_bool_override(value, &mut settings.ignore_main_runloop_stop)
                }
                "skip_movie_player" => set_bool_override(value, &mut settings.skip_movie_player),
                "fix_text" => set_bool_override(value, &mut settings.fix_text),
                "no_gles3" => set_bool_override(value, &mut settings.no_gles3),
                "legacy_gles_buffers" => {
                    set_bool_override(value, &mut settings.legacy_gles_buffers)
                }
                "stretch_fix" => set_bool_override(value, &mut settings.stretch_fix),
                "guest_date" => settings.guest_date = GuestDate::parse(value),
                "corruption_mode" => {
                    if let Some(mode) = CorruptionMode::from_short_name(value) {
                        settings.corruption_mode = mode;
                    }
                }
                "corruption_startup_delay" => {
                    if let Some(preset) = StartupDelayPreset::from_short_name(value) {
                        settings.corruption_startup_delay = preset;
                    }
                }
                "corruption_cooldown" => {
                    if let Some(preset) = CooldownPreset::from_short_name(value) {
                        settings.corruption_cooldown = preset;
                    }
                }
                "gles2_mode" => {
                    if let Some(mode) = Gles2Mode::from_short_name(value) {
                        settings.gles2_mode = mode;
                    } else if value == "native" {
                        // Older builds wrote `native` for the driver path; keep reading it.
                        settings.gles2_mode = Gles2Mode::Off;
                    }
                    }
                "memory_limit_mb" => {
                    settings.memory_limit_mb = match value {
                        "default" => None,
                        _ => value.parse().ok().filter(|mb| *mb > 0),
                    };
                }
                "cheat_engine" => set_bool(value, &mut settings.cheat_engine),
                "granny_invincible" => set_bool_override(value, &mut settings.granny_invincible),
                "fruit_ninja_invincible" => {
                    set_bool_override(value, &mut settings.fruit_ninja_invincible);
                }
                "a8_money" => set_bool_override(value, &mut settings.a8_money),
                "quick_menu" => set_bool(value, &mut settings.quick_menu),
                "touch_move_merge" => set_bool(value, &mut settings.touch_move_merge),
                "bind_buttons" => set_bool(value, &mut settings.bind_buttons),
                "network" => set_bool(value, &mut settings.network),
                // Not the name of earlier versions. They saved that it's off
                // for everybody who saved anything, and it does more now.
                "game_center_sign_in" => {
                    set_bool(value, &mut settings.game_center_authenticated)
                }
                "analog_stick_tilt_controls" => {
                    set_bool(value, &mut settings.analog_stick_tilt_controls)
                }
                "device_model_tag" => settings.device_model_tag = parse_optional_tag(value),
                "language_tag" => settings.language_tag = parse_optional_tag(value),
                "ui_language" => settings.ui_language = LanguagePreference::from_saved(value),
                _ => (),
            }
        }
        settings.renderer_mode =
            quick_options_renderer_mode_state(settings.renderer_mode, angle_backend_available).0;
        settings.overlay_mode = settings.overlay_mode.for_current_platform();
        let (width, height) = picker_touch_screen_size(options, &settings);
        clamp_touch_mappings(&mut settings, width, height);
        settings
    }

    /// The settings a fresh install starts with, and the settings that
    /// "Reset all settings" restores. Both must match, or a reset would leave
    /// the picker looking different from a first launch.
    ///
    /// Only the emulator's own factory values are used; command-line flags and
    /// app-specific options files are deliberately ignored here, because the
    /// picker's saved values are layered on top of them at launch.
    fn factory_defaults(angle_backend_available: bool) -> Self {
        Self::from_options(&Options::default(), angle_backend_available)
    }

    fn from_options(options: &Options, angle_backend_available: bool) -> Self {
        let (renderer_mode, _) =
            quick_options_renderer_mode_state(options.renderer_mode, angle_backend_available);
        Self {
            bind_buttons: options.bind_buttons,
            scale_hack: None,
            orientation: None,
            fullscreen: options.fullscreen,
            preserve_aspect_ratio: options.preserve_aspect_ratio,
            renderer_mode,
            show_lock_screen: true,
            force_composition: options.force_composition,
            show_fps: options.performance_overlay_enabled,
            trace_gl_errors: options.trace_gl_errors,
            trace_gl_draws: options.trace_gl_draws,
            vsync: options.vsync,
            present_mode: options.present_mode,
            fix_texture_min_filter: None,
            present_rotate: options.present_rotate,
            print_fps: options.print_fps,
            popup_errors: options.popup_errors,
            deadzone: options.deadzone.clamp(0.0, 0.95),
            x_tilt_range: options.x_tilt_range.clamp(-360.0, 360.0),
            y_tilt_range: options.y_tilt_range.clamp(-360.0, 360.0),
            x_tilt_offset: options.x_tilt_offset.clamp(-360.0, 360.0),
            y_tilt_offset: options.y_tilt_offset.clamp(-360.0, 360.0),
            controller_to_touch: None,
            manual_value_overrides: BTreeSet::new(),
            button_to_touch: options.button_to_touch.clone(),
            dpad_to_touch: options.dpad_to_touch,
            stick_to_touch: options.stick_to_touch,
            fps_limit: options.fps_limit,
            debug_log: options.debug_log.then_some(true),
            game_speed: None,
            log_filter: options.log_filter,
            quick_menu: options.quick_menu,
            touch_move_merge: options.touch_move_merge != 0,
            memory_limit_mb: options.memory_limit_mb,
            overlay_mode: options.performance_overlay_mode.for_current_platform(),
            overlay_corner: options.performance_overlay_corner,
            // An explicit CLI choice is preserved; otherwise app profiles can
            // continue to supply their compatibility defaults at launch.
            rotation_fix: options.rotation_fix.then_some(true),
            fix_movie_player: options.fix_movie_player.then_some(true),
            skip_movie_player: options.skip_movie_player.then_some(true),
            manual_ui_rotation: options.manual_ui_rotation.then_some(true),
            preserve_dyld_stubs: options.preserve_dyld_stubs.then_some(true),
            dladdr: options.dladdr.then_some(true),
            zero_memory_on_alloc: options.zero_memory_on_alloc.then_some(true),
            ignore_main_runloop_stop: options.ignore_main_runloop_stop.then_some(true),
            fix_text: options.fix_text.then_some(true),
            no_gles3: options.no_gles3.then_some(true),
            legacy_gles_buffers: options.legacy_gles_buffers.then_some(true),
            stretch_fix: stretch_fix_requested(options),
            guest_date: None,
            corruption_mode: CorruptionMode::Off,
            corruption_startup_delay: StartupDelayPreset::default(),
            corruption_cooldown: CooldownPreset::default(),
            corruption_bytes_per_burst: options.corruption.bytes_per_burst.clamp(1, 64),
            corruption_max_offset: options
                .corruption
                .max_offset
                .map(|value| value.clamp(1, 1_048_576)),
            corruption_seed: options.corruption.seed,
            gles2_mode: Gles2Mode::Off,
            cheat_engine: quick_options_trainer_enabled(options),
            granny_invincible: options.granny_invincible.then_some(true),
            fruit_ninja_invincible: options.fruit_ninja_invincible.then_some(true),
            a8_money: options.a8_money.then_some(true),
            network: options.network_access,
            game_center_authenticated: options.game_center_authenticated,
            analog_stick_tilt_controls: options.analog_stick_tilt_controls,
            device_model_tag: None,
            language_tag: None,
            ui_language: LanguagePreference::Auto,
        }
    }

    fn save(&self) -> std::io::Result<()> {
        let path = paths::user_data_base_path().join(paths::PICKER_SETTINGS_FILE);
        atomic_write_picker_settings(&path, self.saved_contents().as_bytes())
    }

    fn saved_contents(&self) -> String {
        let orientation = match self.orientation {
            None => "default",
            Some(DeviceOrientation::LandscapeLeft) => "landscape-left",
            Some(DeviceOrientation::LandscapeRight) => "landscape-right",
            Some(DeviceOrientation::PortraitUpsideDown) => "upside-down",
            Some(DeviceOrientation::Portrait) => "default",
        };
        format!(
            "# Saved by the graphical settings screen.\n\
             scale_hack={}\n\
             orientation={orientation}\n\
             fullscreen={}\n\
             preserve_aspect_ratio={}\n\
             renderer_mode={}\n\
             show_lock_screen={}\n\
             force_composition={}\n\
             show_fps={}\n\
             trace_gl_errors={}\n\
             trace_gl_draws={}\n\
             vsync={}\n\
             present_mode={}\n\
             fix_texture_min_filter={}\n\
             present_rotate={}\n\
             print_fps={}\n\
             popup_errors={}\n\
             deadzone={}\n\
             x_tilt_range={}\n\
             y_tilt_range={}\n\
             x_tilt_offset={}\n\
             y_tilt_offset={}\n\
             controller_to_touch={}\n\
             manual_value_overrides={}\n\
             button_to_touch={}\n\
             dpad_to_touch={}\n\
             stick_to_touch={}\n\
             fps_limit={}\n\
             debug_log={}\n\
             game_speed={}\n\
             log_filter={}\n\
             overlay_mode={}\n\
             overlay_corner={}\n\
             rotation_fix={}\n\
             fix_movie_player={}\n\
             manual_ui_rotation={}\n\
             preserve_dyld_stubs={}\n\
             dladdr={}\n\
             zero_memory_on_alloc={}\n\
             ignore_main_runloop_stop={}\n\
             skip_movie_player={}\n\
             fix_text={}\n\
             no_gles3={}\n\
             corruption_mode={}\n\
             corruption_startup_delay={}\n\
             corruption_cooldown={}\n\
             corruption_bytes_per_burst={}\n\
             corruption_max_offset={}\n\
             corruption_seed={}\n\
             gles2_mode={}\n\
             legacy_gles_buffers={}\n\
             stretch_fix={}\n\
             guest_date={}\n\
             memory_limit_mb={}\n\
             cheat_engine={}\n\
             granny_invincible={}\n\
             fruit_ninja_invincible={}\n\
             a8_money={}\n\
             quick_menu={}\n\
             touch_move_merge={}\n\
             bind_buttons={}\n\
             network={}\n\
             game_center_sign_in={}\n\
             analog_stick_tilt_controls={}\n\
             device_model_tag={}\n\
             language_tag={}\n\
             ui_language={}\n",
            self.scale_hack
                .map_or_else(|| "default".to_string(), |n| n.to_string()),
            self.fullscreen,
            self.preserve_aspect_ratio,
            self.renderer_mode.short_name(),
            self.show_lock_screen,
            self.force_composition,
            self.show_fps,
            self.trace_gl_errors,
            self.trace_gl_draws,
            vsync_short_name(self.vsync),
            present_mode_short_name(self.present_mode),
            optional_bool(self.fix_texture_min_filter),
            self.present_rotate
                .map_or_else(|| "default".to_string(), |value| value.to_string()),
            self.print_fps,
            self.popup_errors,
            self.deadzone,
            self.x_tilt_range,
            self.y_tilt_range,
            self.x_tilt_offset,
            self.y_tilt_offset,
            optional_bool(self.controller_to_touch),
            self.manual_value_overrides
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
            format_button_mappings(&self.button_to_touch),
            format_touch_region(self.dpad_to_touch),
            format_touch_region(self.stick_to_touch),
            self.fps_limit
                .map_or_else(|| "off".to_string(), |value| value.to_string()),
            optional_bool(self.debug_log),
            self.game_speed.map_or("default", Speed::label),
            self.log_filter.name(),
            self.overlay_mode.short_name(),
            self.overlay_corner.short_name(),
            optional_bool(self.rotation_fix),
            optional_bool(self.fix_movie_player),
            optional_bool(self.manual_ui_rotation),
            optional_bool(self.preserve_dyld_stubs),
            optional_bool(self.dladdr),
            optional_bool(self.zero_memory_on_alloc),
            optional_bool(self.ignore_main_runloop_stop),
            optional_bool(self.skip_movie_player),
            optional_bool(self.fix_text),
            optional_bool(self.no_gles3),
            self.corruption_mode.short_name(),
            self.corruption_startup_delay.short_name(),
            self.corruption_cooldown.short_name(),
            self.corruption_bytes_per_burst,
            self.corruption_max_offset
                .map_or_else(|| "unbounded".to_string(), |value| value.to_string()),
            self.corruption_seed,
            self.gles2_mode.short_name(),
            optional_bool(self.legacy_gles_buffers),
            optional_bool(self.stretch_fix),
            self.guest_date
                .map_or_else(|| "default".to_string(), |date| date.to_string()),
            self.memory_limit_mb
                .map_or_else(|| "default".to_string(), |mb| mb.to_string()),
            self.cheat_engine,
            optional_bool(self.granny_invincible),
            optional_bool(self.fruit_ninja_invincible),
            optional_bool(self.a8_money),
            self.quick_menu,
            self.touch_move_merge,
            self.bind_buttons,
            self.network,
            self.game_center_authenticated,
            self.analog_stick_tilt_controls,
            optional_tag(self.device_model_tag),
            optional_tag(self.language_tag),
            self.ui_language.saved(),
        )
    }
}

fn atomic_write_picker_settings(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    loop {
        let number = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".picker-settings-{}-{number}.tmp",
            std::process::id()
        ));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let result = file.write_all(contents).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| std::fs::rename(&temp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        return result;
    }
}

fn set_bool(value: &str, setting: &mut bool) {
    match value {
        "true" => *setting = true,
        "false" => *setting = false,
        _ => (),
    }
}

/// Reads a tri-state setting from the picker settings file. Only explicit
/// `true`/`false` values are overrides; `default` (or an unknown value) leaves
/// the value derived from the command line untouched, so a CLI flag is not
/// silently cancelled by a saved "untouched switch" line.
fn set_bool_override(value: &str, setting: &mut Option<bool>) {
    match value {
        "true" => *setting = Some(true),
        "false" => *setting = Some(false),
        _ => (),
    }
}

fn optional_bool(value: Option<bool>) -> &'static str {
    match value {
        None => "default",
        Some(true) => "true",
        Some(false) => "false",
    }
}

fn parse_optional_tag(value: &str) -> Option<i32> {
    if value == "default" {
        None
    } else {
        value.parse().ok()
    }
}

fn vsync_short_name(mode: VsyncMode) -> &'static str {
    match mode {
        VsyncMode::Auto => "auto",
        VsyncMode::On => "on",
        VsyncMode::Off => "off",
    }
}

fn present_mode_short_name(mode: PresentMode) -> &'static str {
    match mode {
        PresentMode::Auto => "auto",
        PresentMode::Direct => "direct",
        PresentMode::Readback => "readback",
    }
}

/// "GLES 3 mode" segment: 0 Off (no argument), 1 No GLES3, 2 GLES3.
fn gles3_selected_index(no_gles3: Option<bool>) -> usize {
    match no_gles3 {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    }
}

fn vsync_selected_index(mode: VsyncMode) -> usize {
    match mode {
        VsyncMode::Auto => 0,
        VsyncMode::On => 1,
        VsyncMode::Off => 2,
    }
}

fn present_mode_selected_index(mode: PresentMode) -> usize {
    match mode {
        PresentMode::Auto => 0,
        PresentMode::Direct => 1,
        PresentMode::Readback => 2,
    }
}

fn texture_filter_selected_index(value: Option<bool>) -> usize {
    match value {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    }
}

fn present_rotate_selected_index(value: Option<u32>) -> usize {
    match value {
        None => 0,
        Some(0) => 1,
        Some(90) => 2,
        Some(180) => 3,
        Some(270) => 4,
        Some(_) => 0,
    }
}

fn controller_to_touch_selected_index(value: Option<bool>) -> usize {
    match value {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    }
}

fn parse_button(value: &str) -> Option<Button> {
    Button::from_short_name(value.trim())
}

fn button_name(button: Button) -> &'static str {
    button.short_name()
}

const CONTROLLER_BUTTONS: [Button; 10] = [
    Button::DPadLeft,
    Button::DPadUp,
    Button::DPadRight,
    Button::DPadDown,
    Button::Start,
    Button::A,
    Button::B,
    Button::X,
    Button::Y,
    Button::LeftShoulder,
];

fn format_button_mappings(mappings: &HashMap<Button, (f32, f32)>) -> String {
    CONTROLLER_BUTTONS
        .iter()
        .filter_map(|button| {
            mappings
                .get(button)
                .map(|(x, y)| format!("{},{x},{y}", button_name(*button)))
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn parse_button_mappings(value: &str) -> Option<HashMap<Button, (f32, f32)>> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("none") {
        return Some(HashMap::new());
    }
    let mut mappings = HashMap::new();
    for entry in value.split(';') {
        let mut fields = entry.split(',');
        let button = parse_button(fields.next()?)?;
        let x = parse_finite_f32(fields.next()?)?;
        let y = parse_finite_f32(fields.next()?)?;
        if fields.next().is_some() {
            return None;
        }
        mappings.insert(button, (x, y));
    }
    Some(mappings)
}

fn parse_touch_region(value: &str) -> Option<Option<(f32, f32, f32, f32)>> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("none") {
        return Some(None);
    }
    let values: Vec<f32> = value
        .split(',')
        .map(parse_finite_f32)
        .collect::<Option<_>>()?;
    let [x, y, width, height]: [f32; 4] = values.try_into().ok()?;
    Some(Some((x, y, width, height)))
}

fn format_touch_region(region: Option<(f32, f32, f32, f32)>) -> String {
    region.map_or_else(
        || "off".to_string(),
        |(x, y, width, height)| format!("{x},{y},{width},{height}"),
    )
}

fn parse_finite_f32(value: &str) -> Option<f32> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| !value.is_nan())
        .map(|value| value.clamp(-(f32::MAX as f64), f32::MAX as f64) as f32)
}

fn parse_clamped_f32(value: &str, minimum: f32, maximum: f32) -> Option<f32> {
    Some(parse_finite_f32(value)?.clamp(minimum, maximum))
}

fn parse_clamped_u32(value: &str, minimum: u32, maximum: u32) -> Option<u32> {
    Some(parse_clamped_unsigned(value, u64::from(minimum), u64::from(maximum))? as u32)
}

fn parse_clamped_u64(value: &str, minimum: u64, maximum: u64) -> Option<u64> {
    parse_clamped_unsigned(value, minimum, maximum)
}

fn parse_clamped_unsigned(value: &str, minimum: u64, maximum: u64) -> Option<u64> {
    let value = value.trim();
    if let Some(digits) = value.strip_prefix('-') {
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        return Some(minimum);
    }
    let digits = value.strip_prefix('+').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = digits.parse::<u128>().unwrap_or(u128::MAX);
    Some(value.clamp(u128::from(minimum), u128::from(maximum)) as u64)
}

fn parse_fps_limit(value: &str) -> Option<Option<f64>> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("unlimited") {
        return Some(None);
    }
    let value = value.parse::<f64>().ok().filter(|value| !value.is_nan())?;
    Some(Some(value.clamp(1.0, 240.0)))
}

fn parse_max_offset(value: &str) -> Option<Option<u32>> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("unbounded") {
        return Some(None);
    }
    Some(Some(parse_clamped_u32(value, 1, 1_048_576)?))
}

fn format_optional_float(value: Option<f64>) -> String {
    value.map_or_else(|| "off".to_string(), |value| value.to_string())
}

fn picker_touch_screen_size(options: &Options, settings: &PickerSettings) -> (f32, f32) {
    let family = settings
        .device_model_tag
        .filter(|tag| *tag != DEVICE_TAG_DEFAULT && *tag != DEVICE_TAG_AUTO)
        .and_then(|tag| usize::try_from(tag).ok())
        .and_then(DeviceFamily::for_tag)
        .or(options.device_family)
        .unwrap_or(DeviceFamily::iPhone);
    let (mut width, mut height) = options
        .host_screen_size
        .unwrap_or_else(|| family.portrait_size());
    let orientation = settings.orientation.unwrap_or(options.initial_orientation);
    if matches!(
        orientation,
        DeviceOrientation::LandscapeLeft | DeviceOrientation::LandscapeRight
    ) {
        std::mem::swap(&mut width, &mut height);
    }
    (width as f32, height as f32)
}

fn clamp_touch_mappings(settings: &mut PickerSettings, width: f32, height: f32) {
    for (x, y) in settings.button_to_touch.values_mut() {
        *x = clamp_screen_coordinate(*x, width);
        *y = clamp_screen_coordinate(*y, height);
    }
    for mapping in [&mut settings.dpad_to_touch, &mut settings.stick_to_touch] {
        if let Some((x, y, region_width, region_height)) = mapping {
            *x = clamp_screen_coordinate(*x, width);
            *y = clamp_screen_coordinate(*y, height);
            *region_width = clamp_screen_coordinate(*region_width, width - *x);
            *region_height = clamp_screen_coordinate(*region_height, height - *y);
        }
    }
}

fn clamp_screen_coordinate(value: f32, maximum: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, maximum)
    } else {
        0.0
    }
}

fn manual_button_tag(button: Button) -> NSInteger {
    MANUAL_BUTTON_TOUCH_BASE
        + CONTROLLER_BUTTONS
            .iter()
            .position(|candidate| *candidate == button)
            .unwrap() as NSInteger
}

fn manual_button_for_tag(tag: NSInteger) -> Option<Button> {
    let index = usize::try_from(tag.checked_sub(MANUAL_BUTTON_TOUCH_BASE)?).ok()?;
    CONTROLLER_BUTTONS.get(index).copied()
}

fn is_manual_value_tag(tag: NSInteger) -> bool {
    matches!(
        tag,
        MANUAL_DEADZONE
            | MANUAL_X_TILT_RANGE
            | MANUAL_Y_TILT_RANGE
            | MANUAL_X_TILT_OFFSET
            | MANUAL_Y_TILT_OFFSET
            | MANUAL_DPAD_TOUCH
            | MANUAL_STICK_TOUCH
            | MANUAL_FPS_LIMIT
            | MANUAL_CORRUPTION_INTENSITY
            | MANUAL_CORRUPTION_MAX_OFFSET
            | MANUAL_CORRUPTION_SEED
    ) || manual_button_for_tag(tag).is_some()
}

fn parse_manual_value_overrides(value: &str) -> BTreeSet<NSInteger> {
    value
        .split(',')
        .filter_map(|tag| tag.parse::<NSInteger>().ok())
        .filter(|tag| is_manual_value_tag(*tag))
        .collect()
}

fn is_controller_mapping_tag(tag: NSInteger) -> bool {
    matches!(tag, MANUAL_DPAD_TOUCH | MANUAL_STICK_TOUCH) || manual_button_for_tag(tag).is_some()
}

fn manual_value_text(settings: &PickerSettings, tag: NSInteger) -> Option<String> {
    if is_controller_mapping_tag(tag) && settings.controller_to_touch.is_none() {
        return Some("App default".to_string());
    }
    if matches!(
        tag,
        MANUAL_X_TILT_RANGE | MANUAL_Y_TILT_RANGE | MANUAL_X_TILT_OFFSET | MANUAL_Y_TILT_OFFSET
    ) && !settings.manual_value_overrides.contains(&tag)
    {
        return Some("App default".to_string());
    }
    Some(match tag {
        MANUAL_DEADZONE => settings.deadzone.to_string(),
        MANUAL_X_TILT_RANGE => settings.x_tilt_range.to_string(),
        MANUAL_Y_TILT_RANGE => settings.y_tilt_range.to_string(),
        MANUAL_X_TILT_OFFSET => settings.x_tilt_offset.to_string(),
        MANUAL_Y_TILT_OFFSET => settings.y_tilt_offset.to_string(),
        MANUAL_DPAD_TOUCH => format_touch_region(settings.dpad_to_touch),
        MANUAL_STICK_TOUCH => format_touch_region(settings.stick_to_touch),
        MANUAL_FPS_LIMIT => settings
            .fps_limit
            .map_or_else(|| "Unlimited".to_string(), |value| value.to_string()),
        MANUAL_CORRUPTION_INTENSITY => settings.corruption_bytes_per_burst.to_string(),
        MANUAL_CORRUPTION_MAX_OFFSET => settings
            .corruption_max_offset
            .map_or_else(|| "Unbounded".to_string(), |value| value.to_string()),
        MANUAL_CORRUPTION_SEED => settings.corruption_seed.to_string(),
        _ => {
            let button = manual_button_for_tag(tag)?;
            settings
                .button_to_touch
                .get(&button)
                .map_or_else(|| "off".to_string(), |(x, y)| format!("{x},{y}"))
        }
    })
}

fn manual_value_description(tag: NSInteger, width: f32, height: f32) -> String {
    match tag {
        MANUAL_DEADZONE => "Default: 0.10; range: 0–0.95.".to_string(),
        MANUAL_X_TILT_RANGE | MANUAL_Y_TILT_RANGE => {
            "Default: 60°; range: −360° to 360°. Type App default to use profile values.".to_string()
        }
        MANUAL_X_TILT_OFFSET | MANUAL_Y_TILT_OFFSET => {
            "Default: 0°; range: −360° to 360°. Type App default to use profile values.".to_string()
        }
        MANUAL_DPAD_TOUCH | MANUAL_STICK_TOUCH => format!(
            "Default: App default; type off or x,y,w,h; region must stay inside 0–{width:.0} × 0–{height:.0} points."
        ),
        MANUAL_FPS_LIMIT => "Default: 60; enter 1–240 or Unlimited.".to_string(),
        MANUAL_CORRUPTION_INTENSITY => "Default: 8 bytes per burst; range: 1–64.".to_string(),
        MANUAL_CORRUPTION_MAX_OFFSET => {
            "Default: Unbounded; enter 1–1,048,576 or Unbounded.".to_string()
        }
        MANUAL_CORRUPTION_SEED => format!("Default: 0; range: 0–{}.", u64::MAX),
        _ => format!(
            "Default: App default; type off or x,y in points (x 0–{width:.0}, y 0–{height:.0})."
        ),
    }
}

fn apply_manual_value(
    settings: &mut PickerSettings,
    tag: NSInteger,
    text: &str,
    screen_width: f32,
    screen_height: f32,
) -> Option<String> {
    if text.trim().eq_ignore_ascii_case("app default") {
        if !is_controller_mapping_tag(tag)
            && !matches!(
                tag,
                MANUAL_X_TILT_RANGE
                    | MANUAL_Y_TILT_RANGE
                    | MANUAL_X_TILT_OFFSET
                    | MANUAL_Y_TILT_OFFSET
            )
        {
            return None;
        }
        settings.manual_value_overrides.remove(&tag);
        if is_controller_mapping_tag(tag) {
            for button in CONTROLLER_BUTTONS {
                settings
                    .manual_value_overrides
                    .remove(&manual_button_tag(button));
            }
            settings.manual_value_overrides.remove(&MANUAL_DPAD_TOUCH);
            settings.manual_value_overrides.remove(&MANUAL_STICK_TOUCH);
            settings.controller_to_touch = None;
        }
        return manual_value_text(settings, tag);
    }
    match tag {
        MANUAL_DEADZONE => settings.deadzone = parse_clamped_f32(text, 0.0, 0.95)?,
        MANUAL_X_TILT_RANGE => settings.x_tilt_range = parse_clamped_f32(text, -360.0, 360.0)?,
        MANUAL_Y_TILT_RANGE => settings.y_tilt_range = parse_clamped_f32(text, -360.0, 360.0)?,
        MANUAL_X_TILT_OFFSET => settings.x_tilt_offset = parse_clamped_f32(text, -360.0, 360.0)?,
        MANUAL_Y_TILT_OFFSET => settings.y_tilt_offset = parse_clamped_f32(text, -360.0, 360.0)?,
        MANUAL_DPAD_TOUCH | MANUAL_STICK_TOUCH => {
            let mapping = parse_touch_region(text)?;
            let target = if tag == MANUAL_DPAD_TOUCH {
                &mut settings.dpad_to_touch
            } else {
                &mut settings.stick_to_touch
            };
            *target = mapping;
            clamp_touch_mappings(settings, screen_width, screen_height);
        }
        MANUAL_FPS_LIMIT => settings.fps_limit = parse_fps_limit(text)?,
        MANUAL_CORRUPTION_INTENSITY => {
            settings.corruption_bytes_per_burst = parse_clamped_u32(text, 1, 64)?
        }
        MANUAL_CORRUPTION_MAX_OFFSET => settings.corruption_max_offset = parse_max_offset(text)?,
        MANUAL_CORRUPTION_SEED => settings.corruption_seed = parse_clamped_u64(text, 0, u64::MAX)?,
        _ => {
            let button = manual_button_for_tag(tag)?;
            let value = text.trim();
            if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("none") {
                settings.button_to_touch.remove(&button);
            } else {
                let mut values = value.split(',');
                let x = parse_finite_f32(values.next()?)?.clamp(0.0, screen_width);
                let y = parse_finite_f32(values.next()?)?.clamp(0.0, screen_height);
                if values.next().is_some() {
                    return None;
                }
                settings.button_to_touch.insert(button, (x, y));
            }
        }
    }
    settings.manual_value_overrides.insert(tag);
    if is_controller_mapping_tag(tag) {
        settings.controller_to_touch = Some(true);
    }
    manual_value_text(settings, tag)
}

fn manual_value_row(
    settings: &PickerSettings,
    tag: NSInteger,
    title: String,
    screen_width: f32,
    screen_height: f32,
    enabled: bool,
    text_keyboard: bool,
) -> SettingsRow {
    SettingsRow::ManualValue {
        title,
        description: manual_value_description(tag, screen_width, screen_height),
        tag,
        value: manual_value_text(settings, tag).unwrap(),
        enabled,
        text_keyboard,
    }
}

fn manual_value_enabled(tag: NSInteger, settings: &PickerSettings) -> bool {
    if tag == MANUAL_DEADZONE {
        settings
            .controller_to_touch
            .map_or(true, |enabled| enabled && settings.stick_to_touch.is_some())
    } else if matches!(
        tag,
        MANUAL_X_TILT_RANGE | MANUAL_Y_TILT_RANGE | MANUAL_X_TILT_OFFSET | MANUAL_Y_TILT_OFFSET
    ) {
        settings.analog_stick_tilt_controls
    } else if matches!(tag, MANUAL_DPAD_TOUCH | MANUAL_STICK_TOUCH)
        || manual_button_for_tag(tag).is_some()
    {
        settings.controller_to_touch != Some(false)
    } else if matches!(
        tag,
        MANUAL_CORRUPTION_INTENSITY | MANUAL_CORRUPTION_MAX_OFFSET | MANUAL_CORRUPTION_SEED
    ) {
        settings.corruption_mode == CorruptionMode::Corrupt
    } else {
        true
    }
}

fn refresh_manual_value_fields(
    env: &mut Environment,
    fields: &[(NSInteger, id, id, id, id)],
    width: f32,
    height: f32,
    settings: &mut PickerSettings,
) {
    clamp_touch_mappings(settings, width, height);
    for &(tag, field, description_label, value_label, _) in fields {
        if let Some(value) = manual_value_text(settings, tag) {
            let value = ns_string::from_rust_string(env, value);
            () = msg![env; field setText:value];
            () = msg![env; value_label setText:value];
            release(env, value);
        }
        let enabled = manual_value_enabled(tag, settings);
        () = msg![env; field setEnabled:enabled];
        // The row itself always opens its page; only the field on it is disabled.
        let description =
            ns_string::from_rust_string(env, manual_value_description(tag, width, height));
        () = msg![env; description_label setText:description];
        release(env, description);
    }
}

fn optional_tag(tag: Option<i32>) -> String {
    tag.map_or_else(|| "default".to_string(), |tag| tag.to_string())
}

pub const DYLIB: crate::dyld::HostDylib = crate::dyld::HostDylib {
    // Not a real iOS dylib obviously. This shouldn't really be in the list of
    // dylibs if we can avoid it somehow (TODO?).
    path: "/.touchHLE/AppPickerHelpers.dylib",
    aliases: &[],
    class_exports: &[CLASSES],
    constant_exports: &[],
    function_exports: &[],
};

/// Be careful! These classes go in the normal class list, just like everything
/// else, so an app could try to instantiate them. Don't give them special
/// powers that could be exploited!
const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation _touchHLE_AppPickerDelegate: NSObject

- (())iconTapped:(id)sender {
    // There is no allocWithZone: that creates AppPickerDelegateHostObject, so
    // this downcast effectively acts as an assertion that this class is being
    // used within the app picker, so it can't be abused. :)
    let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(this);
    host_obj.icon_tapped = sender;
}

- (())addIpa {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).add_ipa = true;
}

- (())statusAccessoryTapped {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).status_accessory_tapped = true;
}
- (())accessPromptConfirm {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).access_prompt_confirm = true;
}
- (())accessPromptCancel {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).access_prompt_cancel = true;
}

- (())archiveStoreClose {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_close = true;
}
- (())archiveStoreSearch {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_search = true;
}
- (())archiveStorePrevious {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_previous = true;
}
- (())archiveStoreNext {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_next = true;
}
- (())archiveStoreBack {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_back = true;
}
- (())archiveStoreRetry {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_retry = true;
}
- (())archiveStoreCancel {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_cancel = true;
}
- (())archiveStoreItem:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_item = Some(tag);
}
- (())archiveStoreDownload:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_download = Some(tag);
}
- (())archiveStoreTab:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_tab = Some(tag);
}
- (())archiveStoreSort {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_sort = true;
}
- (())archiveStoreFuzzy {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_fuzzy = true;
}
- (())archiveStoreQueueAction:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_queue_action = Some(tag);
}
- (())archiveStoreTap:(id)sender {
    let view: id = msg![env; sender view];
    let point: CGPoint = msg![env; sender locationInView:view];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).archive_store_tap = Some(point);
}
- (())textFieldShouldReturn:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
        {
            let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(this);
            if tag == access_prompt::FIELD_TAG {
                host.access_prompt_submit = true;
            } else if !is_manual_value_tag(tag) {
                host.archive_store_search = true;
            }
        }
    let _: bool = msg![env; sender resignFirstResponder];
}
- (())textFieldDidEndEditing:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    if is_manual_value_tag(tag) {
        let text: id = msg![env; sender text];
        let value = ns_string::to_rust_string(env, text).into_owned();
        env.objc
            .borrow_mut::<AppPickerDelegateHostObject>(this)
            .manual_value = Some((tag, value));
    }
}

- (())settingsShow {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_show = true;
}
- (())settingsHide {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_hide = true;
}
- (())settingsOpenPage:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_open_page = Some(tag);
}
- (())settingsInputDone:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_input_done = Some(tag);
}
- (())settingsInputCancel:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_input_cancel = Some(tag);
}
- (())settingsBack {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_back = true;
}
- (())softwareUpdateShow {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).software_update_show = true;
}
- (())softwareUpdateBack {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).software_update_back = true;
}
- (())softwareUpdateAction {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).software_update_action = true;
}
- (())softwareUpdateChannel {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).software_update_channel = true;
}

- (())softwareUpdateLearnMore {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).software_update_learn_more = true;
}
- (())scaleHackDefault {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).scale_hack_default = true;
}
- (())scaleHack1 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).scale_hack1 = true;
}
- (())scaleHack2 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).scale_hack2 = true;
}
- (())scaleHack3 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).scale_hack3 = true;
}
- (())scaleHack4 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).scale_hack4 = true;
}
- (())corruptionOff {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_mode = Some(CorruptionMode::Off);
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_mode_changed = true;
}
- (())corruptionOn {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_mode = Some(CorruptionMode::Corrupt);
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_mode_changed = true;
}
- (())corruptionStartupImmediate {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_startup_delay = Some(StartupDelayPreset::Immediate);
}
- (())corruptionStartup5 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_startup_delay = Some(StartupDelayPreset::FiveSeconds);
}
- (())corruptionStartup15 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_startup_delay = Some(StartupDelayPreset::FifteenSeconds);
}
- (())corruptionStartup30 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_startup_delay = Some(StartupDelayPreset::ThirtySeconds);
}
- (())corruptionCooldownHalf {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_cooldown = Some(CooldownPreset::HalfSecond);
}
- (())corruptionCooldown1 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_cooldown = Some(CooldownPreset::OneSecond);
}
- (())corruptionCooldown5 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_cooldown = Some(CooldownPreset::FiveSeconds);
}
- (())corruptionCooldown10 {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).corruption_cooldown = Some(CooldownPreset::TenSeconds);
}
- (())gles2Off {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).gles2_mode = Some(Gles2Mode::Off);
}
- (())gles2Prefer {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).gles2_mode = Some(Gles2Mode::PreferContext);
}
- (())gles2Compatibility {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).gles2_mode = Some(Gles2Mode::Compatibility);
}
- (())orientationDefault {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).orientation_default = true;
}
- (())orientationLandscapeLeft {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).orientation_landscape_left = true;
}
- (())orientationLandscapeRight {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).orientation_landscape_right = true;
}
- (())orientationPortraitUpsideDown {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).orientation_portrait_upside_down = true;
}
- (())switchDown:(id)sender withEvent:(id)event {
    classic::switch_down(env, this, sender, event);
}
- (())switchDrag:(id)sender withEvent:(id)event {
    classic::switch_drag(env, this, sender, event);
}
- (())switchUp:(id)sender withEvent:(id)event {
    classic::switch_up(env, this, sender, event);
}
- (())switchCancel:(id)sender {
    classic::switch_up(env, this, sender, nil);
}
- (())analogStickTiltControls:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).analog_stick_tilt_controls = Some(switch_state);
}
- (())network:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).network = Some(switch_state);
}
- (())gameCenterAuthenticated:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).game_center_authenticated = Some(switch_state);
}
- (())traceGLErrors:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc
        .borrow_mut::<AppPickerDelegateHostObject>(this)
        .trace_gl_errors = Some(switch_state);
}
- (())traceGLDraws:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc
        .borrow_mut::<AppPickerDelegateHostObject>(this)
        .trace_gl_draws = Some(switch_state);
}
- (())controllerToTouchDefault {
    env.objc
        .borrow_mut::<AppPickerDelegateHostObject>(this)
        .controller_to_touch = Some(None);
}
- (())controllerToTouchOn {
    env.objc
        .borrow_mut::<AppPickerDelegateHostObject>(this)
        .controller_to_touch = Some(Some(true));
}
- (())controllerToTouchOff {
    env.objc
        .borrow_mut::<AppPickerDelegateHostObject>(this)
        .controller_to_touch = Some(Some(false));
}
- (())printFPS:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).print_fps = Some(switch_state);
}
- (())popupErrors:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).popup_errors = Some(switch_state);
}
- (())vsyncAuto { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).vsync = Some(VsyncMode::Auto); }
- (())vsyncOn { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).vsync = Some(VsyncMode::On); }
- (())vsyncOff { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).vsync = Some(VsyncMode::Off); }
- (())presentModeAuto { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_mode = Some(PresentMode::Auto); }
- (())presentModeDirect { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_mode = Some(PresentMode::Direct); }
- (())presentModeReadback { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_mode = Some(PresentMode::Readback); }
- (())textureFilterDefault { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).fix_texture_min_filter = Some(None); }
- (())textureFilterOn { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).fix_texture_min_filter = Some(Some(true)); }
- (())textureFilterOff { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).fix_texture_min_filter = Some(Some(false)); }
- (())presentRotateDefault { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_rotate = Some(None); }
- (())presentRotate0 { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_rotate = Some(Some(0)); }
- (())presentRotate90 { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_rotate = Some(Some(90)); }
- (())presentRotate180 { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_rotate = Some(Some(180)); }
- (())presentRotate270 { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).present_rotate = Some(Some(270)); }
- (())rotationFix:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).rotation_fix = Some(switch_state);
}
- (())manualUIRotation:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).manual_ui_rotation = Some(switch_state);
}
- (())preserveDYLDStubs:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).preserve_dyld_stubs = Some(switch_state);
}
- (())zeroMemoryOnAlloc:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).zero_memory_on_alloc = Some(switch_state);
}
- (())ignoreMainRunLoopStop:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).ignore_main_runloop_stop = Some(switch_state);
}
- (())dladdr:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).dladdr = Some(switch_state);
}
- (())moviePlayerFix:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).fix_movie_player = Some(switch_state);
}
- (())skipMoviePlayer:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).skip_movie_player = Some(switch_state);
}
- (())fixText:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).fix_text = Some(switch_state);
}
- (())preserveAspectRatio:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).preserve_aspect_ratio = Some(switch_state);
}
- (())showLockScreen:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).show_lock_screen = Some(switch_state);
}
- (())forceComposition:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).force_composition = Some(switch_state);
}
- (())rendererMode:(id)sender { // UIButton*
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).renderer_mode_tag = Some(tag as i32);
}
- (())gles3Default { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).no_gles3 = Some(None); }
- (())gles3Disabled { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).no_gles3 = Some(Some(true)); }
- (())gles3Enabled { env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).no_gles3 = Some(Some(false)); }
- (())legacyGlesBuffers:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).legacy_gles_buffers = Some(switch_state);
}
- (())stretchFix:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).stretch_fix = Some(switch_state);
}
- (())overlayModeFull {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).overlay_mode = Some(PerformanceOverlayMode::Full);
}
- (())overlayModeMinimal {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).overlay_mode = Some(PerformanceOverlayMode::Minimal);
}
- (())overlayModeTitleBar {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).overlay_mode = Some(PerformanceOverlayMode::TitleBar);
}
- (())overlayCornerTopLeft {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).overlay_corner = Some(PerformanceOverlayCorner::TopLeft);
}
- (())overlayCornerTopRight {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).overlay_corner = Some(PerformanceOverlayCorner::TopRight);
}
- (())overlayCornerBottomRight {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).overlay_corner = Some(PerformanceOverlayCorner::BottomRight);
}
- (())overlayCornerBottomLeft {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).overlay_corner = Some(PerformanceOverlayCorner::BottomLeft);
}
- (())memoryLimit:(id)sender { // UIButton*
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).memory_limit_tag = Some(tag as i32);
}
- (())memoryLimitCustomKey:(id)sender { // UIButton*
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).memory_limit_custom_key = Some(tag as i32);
}
- (())memoryLimitCustomConfirm {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).memory_limit_custom_confirm = true;
}
- (())memoryLimitCustomCancel {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).memory_limit_custom_cancel = true;
}
- (())date:(id)sender { // UIButton*
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).date_tag = Some(tag as i32);
}
- (())dateToggle {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).date_toggle = true;
}
- (())dateCustomKey:(id)sender { // UIButton*
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).date_custom_key = Some(tag as i32);
}
- (())dateCustomConfirm {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).date_custom_confirm = true;
}
- (())dateCustomCancel {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).date_custom_cancel = true;
}
- (())showFPS:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).show_fps = Some(switch_state);
    env.window_mut().set_show_fps_counter(switch_state);
}
- (())cheatEngine:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).cheat_engine = Some(switch_state);
}
- (())a8Money:(id)switch {
    let enabled: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).a8_money = Some(enabled);
}
- (())grannyInvincible:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).granny_invincible = Some(switch_state);
}
- (())fruitNinjaInvincible:(id)switch {
    let enabled: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).fruit_ninja_invincible = Some(enabled);
}
- (())quickMenu:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).quick_menu = Some(switch_state);
}
- (())touchMoveMerge:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).touch_move_merge = Some(switch_state);
}
- (())bindButtons:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).bind_buttons = Some(switch_state);
}
- (())debugLog:(id)switch {
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).debug_log = Some(switch_state);
}
- (())gameSpeed:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).speed_tag = Some(tag as i32);
}
- (())logFilter:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).log_filter_choice =
        crate::log::LogFilter::ALL.get(tag as usize).copied();
}
- (())fullscreen:(id)switch { // UISwitch*
    let switch_state: bool = msg![env; switch isSelected];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).fullscreen = Some(switch_state);
}
- (())deviceModel:(id)sender { // UIButton*
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).device_model_tag = Some(tag as i32);
}
- (())language:(id)sender { // UIButton*
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).language_tag = Some(tag as i32);
}
- (())uiLanguage:(id)sender {
    let tag: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).ui_language =
        LanguagePreference::ALL.get(tag as usize).copied();
}
- (())iconTouchDown:(id)sender forEvent:(id)event { // UIButton*
    note_icon_touch(env, this, sender, event);
    let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(this);
    host.icon_touch_down = sender;
    host.icon_released = false;
}
- (())iconDragged:(id)sender forEvent:(id)event { // UIButton*
    note_icon_touch(env, this, sender, event);
}
- (())iconReleased:(id)_sender { // UIButton*
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).icon_released = true;
}
- (())iconTouchCancelled:(id)_sender { // UIButton*
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).icon_touch_cancelled = true;
}
- (())removeIcon:(id)sender {
    let index: NSInteger = msg![env; sender tag];
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).remove_icon = Some(index as usize);
}
- (())finishIconEditing {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).finish_icon_editing = true;
}
- (())deleteCancel {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).delete_cancel = true;
}
- (())resetSettingsTapped {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_reset = true;
}
- (())settingsScroll:(id)sender forEvent:(id)event {
    // The settings screen keeps its track while it is closed, so ignore drags
    // on the hidden one.
    let hidden: bool = msg![env; sender isHidden];
    if !hidden {
        if let Some(position) = dropdown_scroll_position(env, sender, event) {
            let bounds: CGRect = msg![env; sender bounds];
            let progress = (position / bounds.size.height).clamp(0.0, 1.0);
            env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).settings_scroll_to = Some(progress);
        }
    }
}
- (())deleteConfirm {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).delete_confirm = true;
}
- (())resetSettingsConfirm {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).reset_confirm = true;
}
- (())resetSettingsCancel {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).reset_cancel = true;
}
- (())saveErrorDismiss {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).save_error_dismiss = true;
}
- (())swipeLeft {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).swipe_left = true;
}
- (())swipeRight {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).swipe_right = true;
}
- (())lockSliderDown:(id)sender {
    let value: f32 = msg![env; sender value];
    let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(this);
    host.lock_slider_armed = (value - host.lock_slider_progress).abs() <= host.lock_thumb_range;
}
- (())lockSliderChanged:(id)sender {
    let value: f32 = msg![env; sender value];
    let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(this);
    if host.lock_slider_armed { host.lock_slider_progress = value; }
}
- (())lockSliderReleased {
    let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(this);
    host.lock_screen_unlocked = host.lock_slider_armed && host.lock_slider_progress >= 0.96;
    host.lock_slider_armed = false;
}
- (())lockSliderCancelled {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).lock_slider_armed = false;
}
- (())openRecentApp {
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(this).recent_app_tapped = true;
}

@end

};

fn show_app_picker_gui(
    mut options: Options,
    apps: Result<Vec<AppInfo>, AppListError>,
    show_lock_screen: bool,
) -> Result<(PathBuf, Vec<String>), String> {
    if std::env::consts::OS == "ios" && options.scale_hack.get() == 1 {
        options.scale_hack = NonZeroU32::new(3).unwrap();
    }

    let icon = {
        let bytes: &[u8] = match crate::branding() {
            "" | "UNOFFICIAL" => {
                include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/res/icon.png"))
            }
            "PREVIEW" => {
                include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/res/icon_preview.png"))
            }
            _ => panic!(),
        };
        let mut image = Image::from_bytes(bytes).unwrap();
        // Should match Bundle::load_icon(): the corner radius scales with the
        // icon's resolution.
        image.round_icon_corners(/* add_sheen: */ true);
        image
    };
    let environment = Environment::new_without_app(options, icon)?;
    Ok(environment.run_app_picker(move |env| app_picker_inner(env, apps, show_lock_screen)))
}

fn app_picker_inner(
    env: &mut Environment,
    mut apps: Result<Vec<AppInfo>, AppListError>,
    show_lock_screen: bool,
) -> (PathBuf, Vec<String>) {
    let mut option_args = Vec::new();
    let angle_backend_available = crate::window::angle_backend_available();
    let mut picker_settings = PickerSettings::load(&env.options, angle_backend_available);
    let arabic_available = localization::prepare_arabic_fonts(env);
    let resolve_language = |preference: LanguagePreference| {
        let language = preference.resolve(localization::system_language());
        if language == Language::Arabic && !arabic_available {
            Language::English
        } else {
            language
        }
    };
    let mut ui_language = resolve_language(picker_settings.ui_language);
    crate::achievements::set_language(ui_language);
    let mut localized = LocalizedViews::default();
    let apps_dir = paths::user_data_base_path().join(paths::APPS_DIR);
    // Note that objects are generally not released in this code, because they
    // don't need to be: the entire Environment is thrown away at the end.

    // Bypassing UIApplicationMain!
    let ui_application: id = msg_class![env; UIApplication new];
    let delegate = env
        .objc
        .get_known_class("_touchHLE_AppPickerDelegate", &mut env.mem);
    let delegate = env.objc.alloc_object(
        delegate,
        Box::<AppPickerDelegateHostObject>::default(),
        &mut env.mem,
    );
    () = msg![env; ui_application setDelegate:delegate];

    let screen: id = msg_class![env; UIScreen mainScreen];
    let bounds: CGRect = msg![env; screen bounds];

    let window: id = msg_class![env; UIWindow alloc];
    let window: id = msg![env; window initWithFrame:bounds];

    let app_frame: CGRect = msg![env; screen applicationFrame];

    // Wallpaper
    let mut found_wallpaper = false;
    let mut wallpaper_view: Option<id> = None;
    for candidate in paths::WALLPAPER_FILES {
        let candidate = paths::user_data_base_path().join(candidate);
        if !candidate.exists() {
            continue;
        }
        found_wallpaper = true;

        let image = match std::fs::read(&candidate) {
            Ok(image) => image,
            Err(e) => {
                log!("Warning: couldn't read {}: {}", candidate.display(), e);
                break;
            }
        };
        let image = match Image::from_bytes(&image) {
            Ok(image) => image,
            Err(e) => {
                log!("Warning: couldn't decode {}: {}", candidate.display(), e);
                break;
            }
        };

        let image = cg_image::from_image(env, image);
        let image: id = msg_class![env; UIImage imageWithCGImage:image];
        let wallpaper: id = msg_class![env; UIImageView alloc];
        let wallpaper: id = msg![env; wallpaper initWithImage:image];
        // The wallpaper also covers the status bar strip above the
        // application frame, like the old iOS home screen.
        let status_offset = app_frame.origin.y;
        () = msg![env; wallpaper setFrame:(CGRect {
            origin: CGPoint {
                x: 0.0,
                y: 0.0,
            },
            size: CGSize {
                width: app_frame.size.width,
                height: app_frame.size.height + status_offset,
            },
        })];
        () = msg![env; wallpaper setAlpha:(1.0 as CGFloat)];
        () = msg![env; window addSubview:wallpaper];
        wallpaper_view = Some(wallpaper);
        break;
    }
    if !found_wallpaper {
        let CGSize { width, height } = app_frame.size;
        log!(
            "No wallpaper found; filename can be one of: {}; ideal size is {}×{} pixels",
            paths::WALLPAPER_FILES.join(", "),
            width,
            height,
        );
    }

    // Old-iOS status bar, drawn in the strip above the application frame. It
    // sits above the wallpaper, while the (transparent) main view is added
    // after it: the home screen shows the bar through the main view, but the
    // opaque Settings screen covers it when open.
    let (status_bar, status_time_label, status_charge_view) = if app_frame.origin.y >= 12.0 {
        let (bar, time, charge) =
            make_status_bar(env, delegate, bounds.size.width, app_frame.origin.y);
        () = msg![env; window addSubview:bar];
        // The level is cached at window creation, so reading it here is safe
        // even on Android (no JNI on this coroutine stack).
        update_battery_indicator(env, charge, crate::window::cached_battery_status());
        (Some(bar), Some(time), Some(charge))
    } else {
        (None, None, None)
    };

    let main_view: id = msg_class![env; UIView alloc];
    let main_view: id = msg![env; main_view initWithFrame:app_frame];
    () = msg![env; window addSubview:main_view];
    if let Some(bar) = status_bar {
        () = msg![env; window bringSubviewToFront:bar];
    }

    // Old-iOS home screen paging: swipe left/right anywhere on the home screen.
    // The recognizers are attached to the main view, so touches that land on
    // icons or on the dock are seen too.
    let swipe_left_selector = env.objc.lookup_selector_or_register("swipeLeft", &mut env.mem);
    let swipe_right_selector = env.objc.lookup_selector_or_register("swipeRight", &mut env.mem);
    let swipe_left: id = msg_class![env; UISwipeGestureRecognizer alloc];
    let swipe_left: id = msg![env;
        swipe_left initWithTarget:delegate action:swipe_left_selector];
    () = msg![env; swipe_left setDirection:UISwipeGestureRecognizerDirectionLeft];
    () = msg![env; main_view addGestureRecognizer:swipe_left];
    let swipe_right: id = msg_class![env; UISwipeGestureRecognizer alloc];
    let swipe_right: id = msg![env;
        swipe_right initWithTarget:delegate action:swipe_right_selector];
    () = msg![env; swipe_right setDirection:UISwipeGestureRecognizerDirectionRight];
    () = msg![env; main_view addGestureRecognizer:swipe_right];

    // Resolve the last launched app for the dock shortcut. The record is a
    // path under the apps directory, and is ignored if that app was removed.
    let remembered_app_path = read_last_app_path();
    let recent_app = apps.as_mut().ok().and_then(|apps| {
        let app = apps.iter_mut().find(|app| {
            remembered_app_path
                .as_ref()
                .is_some_and(|path| path == &app.path)
        })?;
        let image = if let Some(icon) = app.icon.as_ref() {
            let cg_image = cg_image::from_image(env, icon.clone());
            msg_class![env; UIImage imageWithCGImage:cg_image]
        } else {
            make_icon_from_text(
                env,
                &app.display_name.chars().take(2).collect::<String>(),
                28.0,
                0.0,
                (0.35, 0.35, 0.35, 1.0),
            )
        };
        Some((app.path.clone(), app.display_name.clone(), image))
    });
    let mut apps_error_label = nil;
    let mut icon_grid_stuff = match &mut apps {
        Ok(ref mut apps) => {
            env.objc
                .borrow_mut::<AppPickerDelegateHostObject>(delegate)
                .picker_view = main_view;
            let mut icon_grid_stuff = make_icon_grid(
                env, delegate, main_view, app_frame, &mut localized, ui_language,
            );
            icon_grid_stuff.arrange(apps, &apps_dir);
            update_icon_grid(env, &mut icon_grid_stuff, apps, 0, 0);
            Some(icon_grid_stuff)
        }
        Err(e) => {
            let label_frame = CGRect {
                origin: CGPoint { x: 10.0, y: 10.0 },
                size: CGSize {
                    width: app_frame.size.width - 20.0,
                    height: app_picker_grid_bottom(app_frame.size.height) - 20.0,
                },
            };
            let label: id = msg_class![env; UILabel alloc];
            let label: id = msg![env; label initWithFrame:label_frame];
            let text = ns_string::from_rust_string(env, e.message(ui_language, &apps_dir));
            () = msg![env; label setText:text];
            release(env, text);
            () = msg![env; label setTextAlignment:UITextAlignmentCenter];
            () = msg![env; label setNumberOfLines:0]; // unlimited
            let text_color: id = msg_class![env; UIColor lightGrayColor];
            () = msg![env; label setTextColor:text_color];
            let bg_color: id = msg_class![env; UIColor clearColor];
            () = msg![env; label setBackgroundColor:bg_color];
            () = msg![env; main_view addSubview:label];
            apps_error_label = label;
            None
        }
    };

    // Old-iOS page dots, and the dock with the shortcuts that aren't apps.
    let mut page_dots = Vec::new();
    if let Some(ref grid) = icon_grid_stuff {
        page_dots = make_page_dots(env, main_view, app_frame.size, grid.pages.len());
        update_page_dots(env, &page_dots, 0);
    }
    let dock = make_dock(
        env,
        delegate,
        main_view,
        app_frame.size,
        recent_app
            .as_ref()
            .map(|(_, name, image)| (name.as_str(), *image)),
        &mut localized,
    );
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    env.window_mut()
        .set_preserve_aspect_ratio(picker_settings.preserve_aspect_ratio);
    let renderer_mode_dropdown_enabled = renderer_mode_dropdown_enabled();
    let show_fullscreen_row = !crate::window::Window::rotatable_fullscreen();
    let overlay_hidden_by_environment = crate::gles::perf_overlay::hidden_by_environment();
    let initial_quick_options_show_fps = picker_settings.show_fps && !overlay_hidden_by_environment;
    env.window_mut().set_performance_overlay_settings(
        initial_quick_options_show_fps,
        picker_settings.overlay_mode,
        picker_settings.overlay_corner,
    );
    let mut settings = setup_settings(
        env,
        delegate,
        main_view,
        app_frame,
        &picker_settings,
        renderer_mode_dropdown_enabled,
        initial_quick_options_show_fps,
        show_fullscreen_row,
        &mut localized,
        ui_language,
    );
    let mut quick_options_show_fps = initial_quick_options_show_fps;
    let mut device_state = DropdownState {
        selected: picker_settings.device_model_tag,
        ..Default::default()
    };
    let mut renderer_state = DropdownState {
        selected: Some(renderer_mode_tag(picker_settings.renderer_mode)),
        ..Default::default()
    };
    let mut language_state = DropdownState {
        selected: picker_settings.language_tag,
        ..Default::default()
    };
    let mut memory_limit_state = DropdownState {
        selected: Some(memory_limit_tag(picker_settings.memory_limit_mb)),
        ..Default::default()
    };
    let mut log_filter_state = DropdownState {
        selected: Some(picker_settings.log_filter as i32),
        ..Default::default()
    };
    let mut ui_language_state = DropdownState {
        selected: Some(picker_settings.ui_language as i32),
        ..Default::default()
    };
    let mut date_state = DropdownState {
        selected: Some(date_tag(picker_settings.guest_date)),
        ..Default::default()
    };
    let mut last_saved_picker_settings = picker_settings.clone();


    let mut next_settings_save = Instant::now();

    update_scale_hack_buttons(
        env,
        &settings.scale_hack_buttons,
        picker_settings.scale_hack,
    );
    update_orientation_buttons(
        env,
        &settings.orientation_buttons,
        picker_settings.orientation,
    );
    update_performance_overlay_buttons(
        env,
        &settings.overlay_mode_buttons,
        &settings.overlay_corner_buttons,
        picker_settings.overlay_mode,
        picker_settings.overlay_corner,
    );
    update_segment_buttons(
        env,
        &settings.corruption_mode_buttons,
        picker_settings.corruption_mode.selected_index() as usize,
    );
    update_segment_buttons(
        env,
        &settings.corruption_startup_delay_buttons,
        picker_settings.corruption_startup_delay.selected_index(),
    );
    update_segment_buttons(
        env,
        &settings.corruption_cooldown_buttons,
        picker_settings.corruption_cooldown.selected_index(),
    );
    update_segment_buttons(
        env,
        &settings.gles2_mode_buttons,
        picker_settings.gles2_mode.selected_index() as usize,
    );
    update_segment_buttons(
        env,
        &settings.vsync_buttons,
        vsync_selected_index(picker_settings.vsync),
    );
    update_segment_buttons(
        env,
        &settings.gles3_buttons,
        gles3_selected_index(picker_settings.no_gles3),
    );
    update_segment_buttons(
        env,
        &settings.present_mode_buttons,
        present_mode_selected_index(picker_settings.present_mode),
    );
    update_segment_buttons(
        env,
        &settings.texture_filter_buttons,
        texture_filter_selected_index(picker_settings.fix_texture_min_filter),
    );
    update_segment_buttons(
        env,
        &settings.present_rotate_buttons,
        present_rotate_selected_index(picker_settings.present_rotate),
    );
    update_segment_buttons(
        env,
        &settings.controller_to_touch_buttons,
        controller_to_touch_selected_index(picker_settings.controller_to_touch),
    );
    let (touch_screen_width, touch_screen_height) =
        picker_touch_screen_size(&env.options, &picker_settings);
    refresh_manual_value_fields(
        env,
        &settings.manual_value_fields,
        touch_screen_width,
        touch_screen_height,
        &mut picker_settings,
    );
    refresh_dropdown(
        env,
        &settings.device_dropdown,
        &device_model_label_for_tag(ui_language, device_state.selected),
        &device_state,
    );
    refresh_dropdown(
        env,
        &settings.language_dropdown,
        language_label_for_tag(ui_language, language_state.selected),
        &language_state,
    );
    refresh_dropdown(
        env,
        &settings.renderer_dropdown,
        &renderer_mode_label_for_tag(renderer_state.selected),
        &renderer_state,
    );
    refresh_dropdown(
        env,
        &settings.memory_limit_dropdown,
        &memory_limit_label(ui_language, picker_settings.memory_limit_mb),
        &memory_limit_state,
    );
    refresh_ui_language_dropdown(
        env, &settings, ui_language, picker_settings.ui_language, &ui_language_state,
    );

    refresh_speed(env, &settings, ui_language, picker_settings.game_speed);
    refresh_date(env, &settings, ui_language, picker_settings.guest_date, &date_state);
    refresh_log_filter_dropdown(
        env,
        &settings,
        ui_language,
        picker_settings.log_filter,
        &log_filter_state,
    );

    // Built after the settings screen, so that it is drawn on top of it.
    let delete_dialog = make_delete_dialog(
        env,
        delegate,
        main_view,
        app_frame.size,
        "deleteCancel",
        "deleteConfirm",
        &mut localized,
    );
    let save_error_dialog = make_delete_dialog(
        env,
        delegate,
        main_view,
        app_frame.size,
        "saveErrorDismiss",
        "saveErrorDismiss",
        &mut localized,
    );
    // Same for the RAM limiter's "Custom…" keypad.
    let custom_limit_dialog =
        make_keypad_dialog(env, delegate, main_view, app_frame.size, &mut localized, &RAM_KEYPAD);
    let date_dialog =
        make_keypad_dialog(env, delegate, main_view, app_frame.size, &mut localized, &DATE_KEYPAD);
    let mut date_input = String::new();
    // What has been typed into the keypad so far, in decimal digits.
    let mut custom_limit_input = String::new();

    // Same shape as `reset_dialog`, but built after it: the two look alike, and
    // the one sharing its layout must be on top of its twin's dimmer.
    let reset_dialog = make_delete_dialog(
        env,
        delegate,
        main_view,
        app_frame.size,
        "resetSettingsCancel",
        "resetSettingsConfirm",
        &mut localized,
    );
    localized.update(env, ui_language);
    () = msg![env; window makeKeyAndVisible];

    let mut current_page: usize = 0;
    // Discard arrow presses made before the picker was shown.
    PENDING_ARROW_KEY.store(0, Ordering::Relaxed);
    PENDING_MOUSE_WHEEL.store(0, Ordering::Relaxed);
    // If the user taps the dock's "Add .ipa" shortcut, this records the .ipa
    // files that existed at that moment; once a new one shows up, the app list
    // is re-enumerated.
    let mut awaited_ipa: Option<IpaWatch> = None;
    // The app icon under a finger that may turn into a long press, and when
    // the finger went down.
    let mut press: Option<(id, Instant)> = None;
    // The icon of the last long press. The release that ends it is not a tap.
    let mut long_pressed_icon: Option<id> = None;
    // The icon under a finger, and where it went down.
    let mut icon_touch: Option<(id, CGPoint)> = None;
    let mut drag: Option<Drag> = None;
    // Resolve the actual path again at confirmation, even if an import refreshed the grid.
    let mut pending_delete: Option<PathBuf> = None;

    // The status bar clock and battery only need refreshing now and then.
    let mut status_time = status_bar_time_string();
    let mut status_time_updated_at = Instant::now();
    let mut status_battery_updated_at = Instant::now();

    let mut chrome_views: Vec<id> = Vec::with_capacity(2 + page_dots.len());
    if let Some(bar) = status_bar {
        chrome_views.push(bar);
    }
    chrome_views.push(dock);
    chrome_views.extend(page_dots.iter().copied());

    let main_run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    if show_lock_screen && picker_settings.show_lock_screen {
        run_lock_screen(
            env,
            main_run_loop,
            delegate,
            main_view,
            app_frame.size,
            icon_grid_stuff.as_ref(),
            status_bar,
            status_time_label,
            dock,
            &page_dots,
        );
        if let Some(ref grid) = icon_grid_stuff {
            play_home_screen_unlock_animation(
                env,
                main_run_loop,
                delegate,
                grid,
                app_frame.size,
                wallpaper_view,
                &chrome_views,
            );
            PENDING_ARROW_KEY.store(0, Ordering::Relaxed);
        }
    }
    let folder_context = FolderContext {
        run_loop: main_run_loop,
        delegate,
        main_view,
        screen_size: app_frame.size,
        apps_dir: &apps_dir,
    };
    // If an app is picked, this loop returns. If the user quits touchHLE, the
    // process exits.
    let app_path = loop {
        run_run_loop_single_iteration(env, main_run_loop);
        update_settings_scrollbar(env, &settings);

        classic::advance_switches(env, delegate);

        if status_time_updated_at.elapsed() >= Duration::from_secs(10) {
            status_time_updated_at = Instant::now();
            let now = status_bar_time_string();
            if now != status_time {
                status_time = now;
                if let Some(label) = status_time_label {
                    let text = ns_string::from_rust_string(env, status_time.clone());
                    () = msg![env; label setText:text];
                    release(env, text);
                }
            }
        }

        // Keep the battery indicator in sync with the real battery level. The
        // refresh itself must happen on the SDL thread on Android (SDL's
        // battery query uses JNI), and the picker runs on a coroutine stack.
        if let Some(charge) = status_charge_view {
            if status_battery_updated_at.elapsed() >= Duration::from_secs(30) {
                status_battery_updated_at = Instant::now();
                if env.window.is_some() {
                    env.on_parent_stack_in_coroutine(|_, _| crate::window::refresh_battery_cache());
                }
                update_battery_indicator(env, charge, crate::window::cached_battery_status());
            }
        }

        // Left/right arrow keys switch pages, like a swipe does.
        let arrow = PENDING_ARROW_KEY.swap(0, Ordering::Relaxed);
        if arrow != 0 && drag.is_none() {
            if let Some(grid) = icon_grid_stuff.as_mut() {
                let settings_view = settings.main_view;
                let settings_open: bool = !msg![env; settings_view isHidden];
                let new_page = if arrow > 0 {
                    current_page + 1
                } else {
                    current_page.wrapping_sub(1)
                };
                if !settings_open && pending_delete.is_none() && new_page < grid.pages.len() {
                    slide_to_page(
                        env,
                        main_run_loop,
                        delegate,
                        grid,
                        apps.as_mut().unwrap(),
                        new_page,
                        arrow as CGFloat,
                    );
                    current_page = new_page;
                    update_page_dots(env, &page_dots, current_page);
                }
            }
        }

        // Swipes are recognized when the finger lifts, so they can end on an
        // icon without opening it.
        let (swipe_left, swipe_right) = {
            let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
            (
                std::mem::take(&mut host_obj.swipe_left),
                std::mem::take(&mut host_obj.swipe_right),
            )
        };
        if (swipe_left || swipe_right) && drag.is_none() {
            {
                let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
                host_obj.icon_tapped = nil;
                host_obj.icon_touch_down = nil;
                host_obj.icon_touch_cancelled = false;
                host_obj.add_ipa = false;
                host_obj.settings_show = false;
                host_obj.settings_hide = false;
            }
            press = None;
            long_pressed_icon = None;
            icon_touch = None;
            if let Some(grid) = icon_grid_stuff.as_mut() {
                let settings_view = settings.main_view;
                let settings_open: bool = !msg![env; settings_view isHidden];
                let new_page = if swipe_left {
                    current_page + 1
                } else {
                    current_page.saturating_sub(1)
                };
                if !settings_open
                    && pending_delete.is_none()
                    && new_page < grid.pages.len()
                    && new_page != current_page
                {
                    slide_to_page(
                        env,
                        main_run_loop,
                        delegate,
                        grid,
                        apps.as_mut().unwrap(),
                        new_page,
                        if swipe_left { 1.0 } else { -1.0 },
                    );
                    current_page = new_page;
                    update_page_dots(env, &page_dots, current_page);
                }
            }
            continue;
        }

        let (touch_down_icon, touch_cancelled, released, finger, mut icon_tapped) = {
            let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
            (
                std::mem::take(&mut host_obj.icon_touch_down),
                std::mem::take(&mut host_obj.icon_touch_cancelled),
                std::mem::take(&mut host_obj.icon_released),
                host_obj.icon_touch_point,
                std::mem::take(&mut host_obj.icon_tapped),
            )
        };
        if touch_down_icon != nil {
            icon_touch = Some((touch_down_icon, finger));
            press = Some((touch_down_icon, Instant::now()));
            long_pressed_icon = None;
        }
        if touch_cancelled {
            press = None;
        }
        if let Some(grid) = icon_grid_stuff.as_mut() {
            if let Some((button, pressed_at)) = press {
                if pressed_at.elapsed() >= APP_LONG_PRESS_DURATION && grid.icon_map.contains_key(&button) {
                    press = None;
                    long_pressed_icon = Some(button);
                    grid.set_editing(env, true);
                }
            }
            let (done, remove) = {
                let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
                (std::mem::take(&mut host.finish_icon_editing), host.remove_icon.take())
            };
            if done && pending_delete.is_none() && drag.is_none() {
                grid.set_editing(env, false);
            }
            if grid.editing_since.is_some() && pending_delete.is_none() {
                grid.animate_editing(env);
                if let Some(app) = remove.and_then(|i| apps.as_ref().ok()?.get(i)) {
                    pending_delete = Some(app.path.clone());
                    let name = app.display_name.clone();
                    grid.update_edit_done_visibility(env, true);
                    set_dialog_content(
                        env,
                        &delete_dialog,
                        &ui_language.format(Text::DeleteAppQuestion, &[&name]),
                        ui_language.text(Text::DeleteAppMessage),
                        Some(ui_language.text(Text::Delete)),
                    );
                    show_delete_dialog(env, main_run_loop, delegate, &delete_dialog);
                } else if let Ok(apps) = apps.as_mut() {
                    if let (None, Some((icon, from))) = (&drag, icon_touch) {
                        if let Some(&index) = grid.icon_map.get(&icon) {
                            drag = Drag::start(env, main_view, icon, index, (from, finger));
                        }
                    }
                    if let Some(dragged) = drag.as_mut() {
                        let page = current_page;
                        grid.drag_to(
                            env,
                            &folder_context,
                            apps,
                            &mut current_page,
                            dragged,
                            finger,
                        );
                        if released {
                            let dragged = drag.take().unwrap();
                            grid.drop_icon(env, &folder_context, apps, &mut current_page, dragged);
                            // That was not a tap.
                            icon_tapped = nil;
                        }
                        if page != current_page || page_dots.len() != grid.pages.len() {
                            rebuild_page_dots(
                                env,
                                main_view,
                                app_frame.size,
                                &mut page_dots,
                                grid.pages.len(),
                            );
                            update_page_dots(env, &page_dots, current_page);
                        }
                    }
                }
            }
        }
        if released {
            icon_touch = None;
        }
        if icon_tapped != nil {
            press = None;
            // The release that ends a long press is not a tap.
            if long_pressed_icon.take() == Some(icon_tapped) {
                continue;
            }
            let (Some(grid), Ok(apps)) = (icon_grid_stuff.as_mut(), apps.as_mut()) else {
                continue;
            };
            if let Some(folder) = grid.folder_for_icon(icon_tapped) {
                let result = run_folder(
                    env,
                    &folder_context,
                    grid,
                    apps,
                    folder,
                    &mut current_page,
                );
                rebuild_page_dots(
                    env,
                    main_view,
                    app_frame.size,
                    &mut page_dots,
                    grid.pages.len(),
                );
                update_page_dots(env, &page_dots, current_page);
                icon_touch = None;
                match result {
                    FolderResult::Closed => (),
                    FolderResult::Launch(app, icon_frame, icon_image) => {
                        let app_path = apps[app].path.clone();
                        remember_last_app_path(&app_path);
                        echo!("Picked: {}", app_path.display());
                        play_app_launch_animation(
                            env,
                            main_run_loop,
                            delegate,
                            main_view,
                            app_frame.size,
                            icon_frame,
                            icon_image,
                        );
                        break app_path;
                    }
                    FolderResult::Delete(app) => {
                        env.objc
                            .borrow_mut::<AppPickerDelegateHostObject>(delegate)
                            .remove_icon = Some(app);
                    }
                    FolderResult::Menu(app) => {
                        shortcut::offer_shortcut(env, &folder_context, &apps[app], ui_language);
                    }
                    FolderResult::Drag(dragged) => drag = Some(dragged),
                }
                continue;
            }
            if grid.editing_since.is_some() {
                if let Some(app) = grid.app_for_icon(icon_tapped) {
                    shortcut::offer_shortcut(env, &folder_context, &apps[app], ui_language);
                }
                continue;
            }
            match grid.app_for_icon(icon_tapped) {
                Some(app_idx) => {
                    let app = &apps[app_idx];
                    let app_path = app.path.clone();
                    remember_last_app_path(&app_path);
                    echo!("Picked: {}", app_path.display());
                    // iOS-style launch: the icon travels to the middle of the
                    // screen while the screen fades to black.
                    let icon_image: id = msg![env; icon_tapped currentImage];
                    let icon_frame: CGRect = msg![env; icon_tapped frame];
                    play_app_launch_animation(
                        env,
                        main_run_loop,
                        delegate,
                        main_view,
                        app_frame.size,
                        icon_frame,
                        icon_image,
                    );
                        break app_path;
                }
                None => (), // Tapped on a black space
            }
            continue;
        }
        let status_accessory_tapped = {
            let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
            std::mem::take(&mut host.status_accessory_tapped)
        };
        if status_accessory_tapped {
            let downloaded = access_prompt::run_access_prompt(
                env,
                main_run_loop,
                delegate,
                main_view,
                app_frame,
            ) && archive_store::run_archive_store(
                env,
                main_run_loop,
                delegate,
                main_view,
                app_frame,
                &apps_dir,
            );
            // Both screens use nested event loops. Do not let their touches or
            // swipes leak back into the home screen.
            {
                let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
                host.icon_tapped = nil;
                host.icon_touch_down = nil;
                host.icon_touch_cancelled = false;
                host.swipe_left = false;
                host.swipe_right = false;
                host.status_accessory_tapped = false;
            }
            PENDING_ARROW_KEY.store(0, Ordering::Relaxed);
            press = None;
            long_pressed_icon = None;
            if downloaded {
                awaited_ipa = None;
                if let Some(grid) = icon_grid_stuff.as_mut() {
                    let page_count =
                        reload_app_grid(env, grid, &mut apps, &mut current_page, &apps_dir);
                    rebuild_page_dots(env, main_view, app_frame.size, &mut page_dots, page_count);
                    update_page_dots(env, &page_dots, current_page);
                }
            }
            continue;
        }

        let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        let recent_app_tapped = std::mem::take(&mut host_obj.recent_app_tapped);
        let add_ipa = std::mem::take(&mut host_obj.add_ipa);
        // Read every flag the settings screen set here, in one go.
        let reset_request = if std::mem::take(&mut host_obj.reset_cancel) {
            ResetSettingsRequest::Cancel
        } else if std::mem::take(&mut host_obj.settings_reset) {
            ResetSettingsRequest::Ask
        } else if std::mem::take(&mut host_obj.reset_confirm) {
            ResetSettingsRequest::Confirm
        } else if std::mem::take(&mut host_obj.save_error_dismiss) {
            ResetSettingsRequest::DismissError
        } else {
            ResetSettingsRequest::None
        };
        // The reset handlers below need `env`, so the borrow ends here and is
        // taken again for the handlers that still need `host_obj`.
        let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        if recent_app_tapped {
            if let Some((path, _, _)) = recent_app.as_ref() {
                echo!("Picked last launched app: {}", path.display());
if BundleData::open_any(path)
.and_then(|data| Bundle::new_bundle_and_fs_from_host_path(data, true))
.is_err()
{
log!("Warning: Couldn't inspect the last app's bundle; some app-specific options may not be applied");
}
                break path.clone();
            }
        }
        if add_ipa {
            // Snapshot the .ipa files that exist right now, so that when the
            // system file picker finishes, we can detect the new file and
            // refresh the app grid.
            awaited_ipa = Some(IpaWatch {
                last_seen: list_top_level_ipa_files(&apps_dir),
                dirty: false,
                last_change: None,
            });
            // MainActivity (Android) opens the system file picker and copies
            // the picked file into the apps directory. On other platforms,
            // the apps directory is opened in the file manager instead.
            if let Err(e) = crate::window::launch_ipa_picker(env) {
                echo!("Couldn't open IPA picker: {}", e);
            }
        } else if std::mem::take(&mut host_obj.settings_show) {
            set_settings_page(env, &mut settings, 0);
            if let Some(bar) = status_bar { () = msg![env; bar setUserInteractionEnabled:false]; }
            show_settings_screen(env, main_run_loop, delegate, &settings);
        } else if std::mem::take(&mut host_obj.settings_hide) {
            // Commit an active manual field before leaving Settings; otherwise
            // tapping Done could hide the field before UIKit ends editing.
            for &(_, field, _, _, _) in &settings.manual_value_fields {
                let _: bool = msg![env; field resignFirstResponder];
            }
            if let Some((tag, text)) = {
                let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
                std::mem::take(&mut host_obj.manual_value)
            } {
                let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
                apply_manual_value(&mut picker_settings, tag, &text, width, height);
                refresh_manual_value_fields(
                    env,
                    &settings.manual_value_fields,
                    width,
                    height,
                    &mut picker_settings,
                );
            }
            if renderer_state.open {
                renderer_state.open = false;
                refresh_dropdown(
                    env,
                    &settings.renderer_dropdown,
                    &renderer_mode_label_for_tag(renderer_state.selected),
                    &renderer_state,
                );
            }
            if device_state.open {
                device_state.open = false;
                refresh_dropdown(
                    env,
                    &settings.device_dropdown,
                    &device_model_label_for_tag(ui_language, device_state.selected),
                    &device_state,
                );
            }
            if language_state.open {
                language_state.open = false;
                refresh_dropdown(
                    env,
                    &settings.language_dropdown,
                    language_label_for_tag(ui_language, language_state.selected),
                    &language_state,
                );
            }
            if log_filter_state.open {
                log_filter_state.open = false;
                refresh_log_filter_dropdown(
                    env,
                    &settings,
                    ui_language,
                    picker_settings.log_filter,
                    &log_filter_state,
                );
            }
            if ui_language_state.open {
                ui_language_state.open = false;
                refresh_ui_language_dropdown(
                    env, &settings, ui_language, picker_settings.ui_language, &ui_language_state,
                );
            }
            if memory_limit_state.open {
                memory_limit_state.open = false;
                refresh_dropdown(
                    env,
                    &settings.memory_limit_dropdown,
                    &memory_limit_label(ui_language, picker_settings.memory_limit_mb),
                    &memory_limit_state,
                );
            }
            set_settings_page(env, &mut settings, 0);
            hide_settings_screen(env, main_run_loop, delegate, &settings);
            if let Some(bar) = status_bar { () = msg![env; bar setUserInteractionEnabled:true]; }
        } else if let Some(tag) = host_obj.settings_open_page.take() {
            if tag == SETTINGS_SOFTWARE_UPDATE_TAG {
                host_obj.software_update_show = true;
            } else {
                set_settings_page(env, &mut settings, tag as usize);
            }
        } else if let Some(tag) = host_obj.settings_input_done.take() {
            // Resigning commits the text through textFieldDidEndEditing:.
            for &(field_tag, field, _, _, _) in &settings.manual_value_fields {
                if field_tag == tag {
                    let _: bool = msg![env; field resignFirstResponder];
                }
            }
            let parent = settings.page_parents[settings.current_page];
            set_settings_page(env, &mut settings, parent);
        } else if let Some(tag) = host_obj.settings_input_cancel.take() {
            for &(field_tag, field, _, _, _) in &settings.manual_value_fields {
                if field_tag == tag {
                    let _: bool = msg![env; field resignFirstResponder];
                }
            }
            // Discard whatever resigning reported and restore the old text.
            env.objc
                .borrow_mut::<AppPickerDelegateHostObject>(delegate)
                .manual_value = None;
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
            let parent = settings.page_parents[settings.current_page];
            set_settings_page(env, &mut settings, parent);
        } else if std::mem::take(&mut host_obj.settings_back) {
            // Leaving an input page with Back discards what was typed, like Cancel.
            let mut editing = false;
            for &(_, field, _, _, _) in &settings.manual_value_fields {
                let first: bool = msg![env; field isFirstResponder];
                if first {
                    editing = true;
                    let _: bool = msg![env; field resignFirstResponder];
                }
            }
            if editing {
                env.objc
                    .borrow_mut::<AppPickerDelegateHostObject>(delegate)
                    .manual_value = None;
                let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
                refresh_manual_value_fields(
                    env,
                    &settings.manual_value_fields,
                    width,
                    height,
                    &mut picker_settings,
                );
            }
            let parent = settings.page_parents[settings.current_page];
            set_settings_page(env, &mut settings, parent);
        } else if std::mem::take(&mut host_obj.software_update_show) {
            software_update::run_software_update(
                env,
                main_run_loop,
                delegate,
                main_view,
                app_frame,
                ui_language,
            );
        } else if std::mem::take(&mut host_obj.scale_hack_default) {
            picker_settings.scale_hack = None;
            update_scale_hack_buttons(
                env,
                &settings.scale_hack_buttons,
                picker_settings.scale_hack,
            );
        } else if std::mem::take(&mut host_obj.scale_hack1) {
            picker_settings.scale_hack = NonZeroU32::new(1);
            update_scale_hack_buttons(
                env,
                &settings.scale_hack_buttons,
                picker_settings.scale_hack,
            );
        } else if std::mem::take(&mut host_obj.scale_hack2) {
            picker_settings.scale_hack = NonZeroU32::new(2);
            update_scale_hack_buttons(
                env,
                &settings.scale_hack_buttons,
                picker_settings.scale_hack,
            );
        } else if std::mem::take(&mut host_obj.scale_hack3) {
            picker_settings.scale_hack = NonZeroU32::new(3);
            update_scale_hack_buttons(
                env,
                &settings.scale_hack_buttons,
                picker_settings.scale_hack,
            );
        } else if std::mem::take(&mut host_obj.scale_hack4) {
            picker_settings.scale_hack = NonZeroU32::new(4);
            update_scale_hack_buttons(
                env,
                &settings.scale_hack_buttons,
                picker_settings.scale_hack,
            );
        } else if std::mem::take(&mut host_obj.orientation_default) {
            picker_settings.orientation = None;
            update_orientation_buttons(
                env,
                &settings.orientation_buttons,
                picker_settings.orientation,
            );
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if std::mem::take(&mut host_obj.orientation_landscape_left) {
            picker_settings.orientation = Some(DeviceOrientation::LandscapeLeft);
            update_orientation_buttons(
                env,
                &settings.orientation_buttons,
                picker_settings.orientation,
            );
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if std::mem::take(&mut host_obj.orientation_landscape_right) {
            picker_settings.orientation = Some(DeviceOrientation::LandscapeRight);
            update_orientation_buttons(
                env,
                &settings.orientation_buttons,
                picker_settings.orientation,
            );
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if std::mem::take(&mut host_obj.orientation_portrait_upside_down) {
            picker_settings.orientation = Some(DeviceOrientation::PortraitUpsideDown);
            update_orientation_buttons(
                env,
                &settings.orientation_buttons,
                picker_settings.orientation,
            );
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if let Some(tag) = std::mem::take(&mut host_obj.memory_limit_tag) {
            memory_limit_state.selected = Some(tag);
            memory_limit_state.open = false;
            if tag == MEMORY_LIMIT_CUSTOM_TAG {
                // The "Custom…" row opens a keypad instead of setting a size.
                // It starts from the current cap, so an existing custom value
                // is easy to adjust.
                custom_limit_input = picker_settings.memory_limit_mb
                    .map(|mb| mb.to_string())
                    .unwrap_or_default();
                show_keypad_dialog(
                    env,
                    &custom_limit_dialog,
                    &custom_memory_limit_display(&custom_limit_input),
                );
            } else {
                picker_settings.memory_limit_mb = memory_limit_choice(Some(tag));
                refresh_dropdown(
                    env,
                    &settings.memory_limit_dropdown,
                    &memory_limit_label(ui_language, picker_settings.memory_limit_mb),
                    &memory_limit_state,
                );
            }
        } else if let Some(key) = std::mem::take(&mut host_obj.memory_limit_custom_key) {
            if key == CUSTOM_LIMIT_BACKSPACE_KEY {
                let _ = custom_limit_input.pop();
            } else if (0..=9).contains(&key)
                && custom_limit_input.len() < CUSTOM_LIMIT_MAX_DIGITS
                // A leading zero would make "010" out of "10".
                && !(custom_limit_input.is_empty() && key == 0)
            {
                custom_limit_input.push(char::from(b'0' + key as u8));
            }
            set_keypad_dialog_text(
                env,
                &custom_limit_dialog,
                &custom_memory_limit_display(&custom_limit_input),
            );
        } else if std::mem::take(&mut host_obj.memory_limit_custom_confirm) {
            if let Some(mb) = custom_memory_limit_mb(&custom_limit_input) {
                picker_settings.memory_limit_mb = Some(mb);
                memory_limit_state.selected = Some(MEMORY_LIMIT_CUSTOM_TAG);
                hide_keypad_dialog(env, &custom_limit_dialog);
                refresh_dropdown(
                    env,
                    &settings.memory_limit_dropdown,
                    &memory_limit_label(ui_language, picker_settings.memory_limit_mb),
                    &memory_limit_state,
                );
            }
            // An empty or zero size leaves the dialog open: there is nothing
            // to apply, and closing it would look like it had been applied.
        } else if std::mem::take(&mut host_obj.memory_limit_custom_cancel) {
            hide_keypad_dialog(env, &custom_limit_dialog);
            memory_limit_state.selected = Some(memory_limit_tag(picker_settings.memory_limit_mb));
            refresh_dropdown(
                env,
                &settings.memory_limit_dropdown,
                &memory_limit_label(ui_language, picker_settings.memory_limit_mb),
                &memory_limit_state,
            );
        } else if let Some(tag) = std::mem::take(&mut host_obj.device_model_tag) {
            device_state.selected = Some(tag);
            picker_settings.device_model_tag = device_state.selected;
            device_state.open = false;
            refresh_dropdown(
                env,
                &settings.device_dropdown,
                &device_model_label_for_tag(ui_language, device_state.selected),
                &device_state,
            );
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if let Some(progress) = std::mem::take(&mut host_obj.settings_scroll_to) {
            let scroll = settings.scroll_view;
            let offset: CGPoint = msg![env; scroll contentOffset];
            let new_y = settings_scroll_offset_at(env, &settings, progress);
            () = msg![env; scroll setContentOffset:(CGPoint { x: offset.x, y: new_y })];
        } else if let Some(tag) = std::mem::take(&mut host_obj.renderer_mode_tag) {
            renderer_state.selected = Some(tag);
            renderer_state.open = false;
            picker_settings.renderer_mode = renderer_mode_from_tag(Some(tag));
            refresh_dropdown(
                env,
                &settings.renderer_dropdown,
                &renderer_mode_label_for_tag(renderer_state.selected),
                &renderer_state,
            );
        } else if let Some(tag) = std::mem::take(&mut host_obj.language_tag) {
            language_state.selected = Some(tag);
            language_state.open = false;
            refresh_dropdown(
                env,
                &settings.language_dropdown,
                language_label_for_tag(ui_language, language_state.selected),
                &language_state,
            );
        } else if let Some(tag) = host_obj.speed_tag.take() {
            picker_settings.game_speed = speed_for_tag(tag);
            refresh_speed(env, &settings, ui_language, picker_settings.game_speed);
        } else if let Some(tag) = host_obj.date_tag.take() {
            date_state.open = false;
            if tag == DATE_CUSTOM_TAG {
                date_input = picker_settings
                    .guest_date
                    .map(|date| date.to_string().replace('-', ""))
                    .unwrap_or_default();
                show_keypad_dialog(env, &date_dialog, &date_input_display(&date_input));
            } else {
                picker_settings.guest_date = None;
            }
            date_state.selected = Some(date_tag(picker_settings.guest_date));
            refresh_date(env, &settings, ui_language, picker_settings.guest_date, &date_state);
        } else if std::mem::take(&mut host_obj.date_toggle) {
            date_state.open = !date_state.open;
            refresh_date(env, &settings, ui_language, picker_settings.guest_date, &date_state);
        } else if let Some(key) = host_obj.date_custom_key.take() {
            if key == CUSTOM_LIMIT_BACKSPACE_KEY {
                let _ = date_input.pop();
            } else if (0..=9).contains(&key) && date_input.len() < DATE_DIGITS {
                date_input.push(char::from(b'0' + key as u8));
            }
            set_keypad_dialog_text(env, &date_dialog, &date_input_display(&date_input));
        } else if std::mem::take(&mut host_obj.date_custom_confirm) {
            // Anything but a complete, existing date leaves the keypad open.
            if let Some(date) = GuestDate::parse(&date_input) {
                picker_settings.guest_date = Some(date);
                date_state.selected = Some(DATE_CUSTOM_TAG);
                hide_keypad_dialog(env, &date_dialog);
                refresh_date(env, &settings, ui_language, picker_settings.guest_date, &date_state);
            }
        } else if std::mem::take(&mut host_obj.date_custom_cancel) {
            hide_keypad_dialog(env, &date_dialog);
        } else if let Some(mode) = host_obj.log_filter_choice.take() {
            picker_settings.log_filter = mode;
            log_filter_state.selected = Some(mode as i32);
            log_filter_state.open = false;
            refresh_log_filter_dropdown(
                env,
                &settings,
                ui_language,
                mode,
                &log_filter_state,
            );
        } else if let Some(preference) = host_obj.ui_language.take() {
            picker_settings.ui_language = preference;
            ui_language_state.selected = Some(preference as i32);
            ui_language_state.open = false;
            refresh_ui_language_dropdown(env, &settings, ui_language, preference, &ui_language_state);
        } else if host_obj.delete_cancel || host_obj.delete_confirm {
            let confirm = host_obj.delete_confirm && !host_obj.delete_cancel;
            host_obj.delete_cancel = false;
            host_obj.delete_confirm = false;
            if let Some(path) = pending_delete.take() {
                hide_delete_dialog(env, main_run_loop, delegate, &delete_dialog);
                if confirm {
                    let result = apps
                        .as_ref()
                        .ok()
                        .and_then(|list| {
                            list.iter()
                                .find(|app| app.path == path)
                                .map(|app| delete_app(app, list))
                        })
                        .unwrap_or_else(|| Err("the app is no longer in the list".to_string()));
                    match result {
                        Ok(()) => {
                            if let Some(grid) = icon_grid_stuff.as_mut() {
                                let page_count = reload_app_grid(
                                    env,
                                    grid,
                                    &mut apps,
                                    &mut current_page,
                                    &apps_dir,
                                );
                                if apps.as_ref().is_ok_and(|list| list.is_empty()) {
                                    grid.set_editing(env, false);
                                }
                                rebuild_page_dots(
                                    env,
                                    main_view,
                                    app_frame.size,
                                    &mut page_dots,
                                    page_count,
                                );
                                update_page_dots(env, &page_dots, current_page);
                            }
                        }
                        Err(e) => echo!("Couldn't delete app: {}", e),
                    }
                }
                if let Some(grid) = icon_grid_stuff.as_ref() {
                    grid.update_edit_done_visibility(env, false);
                }
            }
        } else if let Some(mode) = std::mem::take(&mut host_obj.vsync) {
            picker_settings.vsync = mode;
            update_segment_buttons(env, &settings.vsync_buttons, vsync_selected_index(mode));
        } else if let Some(mode) = std::mem::take(&mut host_obj.present_mode) {
            picker_settings.present_mode = mode;
            update_segment_buttons(
                env,
                &settings.present_mode_buttons,
                present_mode_selected_index(mode),
            );
        } else if let Some(value) = std::mem::take(&mut host_obj.fix_texture_min_filter) {
            picker_settings.fix_texture_min_filter = value;
            update_segment_buttons(
                env,
                &settings.texture_filter_buttons,
                texture_filter_selected_index(value),
            );
        } else if let Some(value) = std::mem::take(&mut host_obj.present_rotate) {
            picker_settings.present_rotate = value;
            update_segment_buttons(
                env,
                &settings.present_rotate_buttons,
                present_rotate_selected_index(value),
            );
        } else if let Some(enabled) = std::mem::take(&mut host_obj.print_fps) {
            picker_settings.print_fps = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.popup_errors) {
            picker_settings.popup_errors = enabled;
        } else if let Some(mode) = std::mem::take(&mut host_obj.controller_to_touch) {
            picker_settings.controller_to_touch = mode;
            update_segment_buttons(
                env,
                &settings.controller_to_touch_buttons,
                controller_to_touch_selected_index(mode),
            );
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if let Some((tag, text)) = std::mem::take(&mut host_obj.manual_value) {
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            apply_manual_value(&mut picker_settings, tag, &text, width, height);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if let Some(enabled) = std::mem::take(&mut host_obj.analog_stick_tilt_controls) {
            picker_settings.analog_stick_tilt_controls = enabled;
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if let Some(enabled) = std::mem::take(&mut host_obj.network) {
            picker_settings.network = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.game_center_authenticated) {
            picker_settings.game_center_authenticated = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.quick_menu) {
            picker_settings.quick_menu = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.touch_move_merge) {
            picker_settings.touch_move_merge = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.bind_buttons) {
            picker_settings.bind_buttons = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.debug_log) {
            picker_settings.debug_log = Some(enabled);
        } else if let Some(enabled) = std::mem::take(&mut host_obj.cheat_engine) {
            picker_settings.cheat_engine = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.fruit_ninja_invincible) {
            picker_settings.fruit_ninja_invincible = Some(enabled);
        } else if let Some(enabled) = std::mem::take(&mut host_obj.show_fps) {
            quick_options_show_fps = enabled;
            picker_settings.show_fps = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.trace_gl_errors) {
            picker_settings.trace_gl_errors = enabled;
        } else if let Some(enabled) = std::mem::take(&mut host_obj.trace_gl_draws) {
            picker_settings.trace_gl_draws = enabled;
        } else if let Some(mode) = std::mem::take(&mut host_obj.overlay_mode) {
            picker_settings.overlay_mode = mode;
            update_performance_overlay_buttons(
                env,
                &settings.overlay_mode_buttons,
                &settings.overlay_corner_buttons,
                picker_settings.overlay_mode,
                picker_settings.overlay_corner,
            );
            env.window_mut().set_performance_overlay_settings(
                quick_options_show_fps,
                picker_settings.overlay_mode,
                picker_settings.overlay_corner,
            );
        } else if let Some(corner) = std::mem::take(&mut host_obj.overlay_corner) {
            picker_settings.overlay_corner = corner;
            update_performance_overlay_buttons(
                env,
                &settings.overlay_mode_buttons,
                &settings.overlay_corner_buttons,
                picker_settings.overlay_mode,
                picker_settings.overlay_corner,
            );
            env.window_mut().set_performance_overlay_settings(
                quick_options_show_fps,
                picker_settings.overlay_mode,
                picker_settings.overlay_corner,
            );
        } else if let Some(rotation_fix) = std::mem::take(&mut host_obj.rotation_fix) {
            picker_settings.rotation_fix = Some(rotation_fix);
        } else if let Some(fix_movie_player) = std::mem::take(&mut host_obj.fix_movie_player) {
            picker_settings.fix_movie_player = Some(fix_movie_player);
        } else if let Some(skip_movie_player) = std::mem::take(&mut host_obj.skip_movie_player) {
            picker_settings.skip_movie_player = Some(skip_movie_player);
        } else if let Some(fix_text) = std::mem::take(&mut host_obj.fix_text) {
            picker_settings.fix_text = Some(fix_text);
        } else if let Some(manual_ui_rotation) = std::mem::take(&mut host_obj.manual_ui_rotation) {
            picker_settings.manual_ui_rotation = Some(manual_ui_rotation);
        } else if let Some(preserve_dyld_stubs) = std::mem::take(&mut host_obj.preserve_dyld_stubs) {
            picker_settings.preserve_dyld_stubs = Some(preserve_dyld_stubs);
        } else if let Some(dladdr) = std::mem::take(&mut host_obj.dladdr) {
            picker_settings.dladdr = Some(dladdr);
        } else if let Some(v) = std::mem::take(&mut host_obj.zero_memory_on_alloc) {
            picker_settings.zero_memory_on_alloc = Some(v);
        } else if let Some(v) = std::mem::take(&mut host_obj.ignore_main_runloop_stop) {
            picker_settings.ignore_main_runloop_stop = Some(v);
        } else if std::mem::take(&mut host_obj.corruption_mode_changed) {
            picker_settings.corruption_mode =
                host_obj.corruption_mode.unwrap_or(CorruptionMode::Off);
            update_segment_buttons(
                env,
                &settings.corruption_mode_buttons,
                picker_settings.corruption_mode.selected_index() as usize,
            );
            let (width, height) = picker_touch_screen_size(&env.options, &picker_settings);
            refresh_manual_value_fields(
                env,
                &settings.manual_value_fields,
                width,
                height,
                &mut picker_settings,
            );
        } else if let Some(preset) = std::mem::take(&mut host_obj.corruption_startup_delay) {
            picker_settings.corruption_startup_delay = preset;
            update_segment_buttons(
                env,
                &settings.corruption_startup_delay_buttons,
                preset.selected_index(),
            );
        } else if let Some(preset) = std::mem::take(&mut host_obj.corruption_cooldown) {
            picker_settings.corruption_cooldown = preset;
            update_segment_buttons(
                env,
                &settings.corruption_cooldown_buttons,
                preset.selected_index(),
            );
        } else if let Some(mode) = std::mem::take(&mut host_obj.gles2_mode) {
            picker_settings.gles2_mode = mode;
            update_segment_buttons(
                env,
                &settings.gles2_mode_buttons,
                picker_settings.gles2_mode.selected_index() as usize,
            );
        } else if let Some(preserve_aspect_ratio) =
            std::mem::take(&mut host_obj.preserve_aspect_ratio)
        {
            picker_settings.preserve_aspect_ratio = preserve_aspect_ratio;
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            env.window_mut()
                .set_preserve_aspect_ratio(preserve_aspect_ratio);
        } else if let Some(enabled) = std::mem::take(&mut host_obj.show_lock_screen) {
            picker_settings.show_lock_screen = enabled;
        } else if let Some(force_composition) = std::mem::take(&mut host_obj.force_composition) {
            picker_settings.force_composition = force_composition;
        } else if let Some(no_gles3) = std::mem::take(&mut host_obj.no_gles3) {
            picker_settings.no_gles3 = no_gles3;
            update_segment_buttons(env, &settings.gles3_buttons, gles3_selected_index(no_gles3));
        } else if let Some(legacy_gles_buffers) =
            std::mem::take(&mut host_obj.legacy_gles_buffers)
        {
            picker_settings.legacy_gles_buffers = Some(legacy_gles_buffers);
        } else if let Some(enabled) = std::mem::take(&mut host_obj.stretch_fix) {
            picker_settings.stretch_fix = Some(enabled);
        } else if let Some(enabled) = std::mem::take(&mut host_obj.a8_money) {
            picker_settings.a8_money = Some(enabled);
        } else if let Some(enabled) = std::mem::take(&mut host_obj.granny_invincible) {
            picker_settings.granny_invincible = Some(enabled);
        } else if let Some(fullscreen) = std::mem::take(&mut host_obj.fullscreen) {
            picker_settings.fullscreen = fullscreen;
        }

        let wheel = PENDING_MOUSE_WHEEL.swap(0, Ordering::Relaxed);
        if wheel != 0 && ui_language_state.open {
            if let Some(dropdown) = &settings.ui_language_dropdown {
                ui_language_state.scroll = (ui_language_state.scroll - wheel as isize)
                    .clamp(0, dropdown_max_scroll(dropdown.items.len()));
                refresh_ui_language_dropdown(
                    env, &settings, ui_language, picker_settings.ui_language, &ui_language_state,
                );
            }
        } else if wheel != 0 {
            let language_open = language_state.open;
            let memory_limit_open = memory_limit_state.open;
            let dropdown = if language_open {
                Some((&mut language_state, &settings.language_dropdown))
            } else if device_state.open {
                Some((&mut device_state, &settings.device_dropdown))
            } else if memory_limit_open {
                Some((&mut memory_limit_state, &settings.memory_limit_dropdown))
            } else {
                None
            };
            if let Some((state, dropdown)) = dropdown {
                state.scroll = (state.scroll - wheel as isize)
                    .clamp(0, dropdown_max_scroll(dropdown.items.len()));
                let label = if language_open {
                    language_label_for_tag(ui_language, state.selected).to_owned()
                } else if memory_limit_open {
                    memory_limit_label(ui_language, memory_limit_choice(state.selected))
                } else {
                    device_model_label_for_tag(ui_language, state.selected)
                };
                refresh_dropdown(env, dropdown, &label, state);
            } else if !msg![env; (settings.main_view) isHidden] {
                let scroll = settings.scroll_view;
                let offset: CGPoint = msg![env; scroll contentOffset];
                let bounds: CGRect = msg![env; scroll bounds];
                let content_size: CGSize = msg![env; scroll contentSize];
                let max_y = (content_size.height - bounds.size.height).max(0.0);
                let new_y = (offset.y - wheel as CGFloat * 40.0).clamp(0.0, max_y);
                if new_y != offset.y {
                    () = msg![env; scroll setContentOffset:(CGPoint { x: offset.x, y: new_y })];
                }
            }
        }

        picker_settings.device_model_tag = device_state.selected;
        picker_settings.language_tag = language_state.selected;

        let mut drafts = SettingsDrafts {
            picker_settings: picker_settings.clone(),
            last_saved_picker_settings: last_saved_picker_settings.clone(),
            device_state: device_state.clone(),
            language_state: language_state.clone(),
            log_filter_state: log_filter_state.clone(),
            ui_language_state: ui_language_state.clone(),
            renderer_state: renderer_state.clone(),
            memory_limit_state: memory_limit_state.clone(),
            date_state: date_state.clone(),
        };
        handle_reset_settings_request(
            env,
            reset_request,
            main_run_loop,
            delegate,
            ui_language,
            (&settings, &reset_dialog, &save_error_dialog, &mut drafts),
        );
        picker_settings = drafts.picker_settings;
        last_saved_picker_settings = drafts.last_saved_picker_settings;
        device_state = drafts.device_state;
        language_state = drafts.language_state;
        log_filter_state = drafts.log_filter_state;
        ui_language_state = drafts.ui_language_state;
        renderer_state = drafts.renderer_state;
        memory_limit_state = drafts.memory_limit_state;
        date_state = drafts.date_state;

        // The choice buttons update after Back is handled, so keep the value
        // rows and checkmarks in step while Settings is open.
        let settings_hidden: bool = msg![env; (settings.main_view) isHidden];
        if !settings_hidden {
            refresh_option_values(env, &settings);
        }

        if is_dialog_visible(env, &reset_dialog) || is_dialog_visible(env, &save_error_dialog) {
            // While a confirmation or error dialog is up, only the dialog's
            // own buttons may change the settings.
        } else if picker_settings != last_saved_picker_settings
            && Instant::now() >= next_settings_save
        {
            match picker_settings.save() {
                Ok(()) => last_saved_picker_settings = picker_settings.clone(),
                Err(error) => {
                    log!("Warning: couldn't save app picker settings: {error}");
                    next_settings_save = Instant::now() + Duration::from_secs(1);
                }
            }
        }

        let language = resolve_language(picker_settings.ui_language);
        if language != ui_language {
            ui_language = language;
            crate::achievements::set_language(language);
            localized.update(env, language);
            if let (Some(grid), Ok(apps)) = (&mut icon_grid_stuff, &apps) {
                grid.set_language(env, language, apps);
            }
            if let Err(error) = &apps {
                let text = ns_string::from_rust_string(env, error.message(language, &apps_dir));
                () = msg![env; apps_error_label setText:text];
                release(env, text);
            }
            update_dropdown_titles(env, &settings.device_dropdown, device_model_dropdown_spec(language));
            update_dropdown_titles(env, &settings.language_dropdown, language_dropdown_spec(language));
            update_dropdown_titles(env, &settings.memory_limit_dropdown, memory_limit_dropdown_spec(language));
            refresh_dropdown(
                env, &settings.device_dropdown,
                &device_model_label_for_tag(language, device_state.selected),
                &device_state,
            );
            refresh_dropdown(
                env, &settings.language_dropdown,
                language_label_for_tag(language, language_state.selected),
                &language_state,
            );
            refresh_dropdown(
                env, &settings.memory_limit_dropdown,
                &memory_limit_label(language, picker_settings.memory_limit_mb),
                &memory_limit_state,
            );
            update_dropdown_titles(env, &settings.speed_dropdown, speed_dropdown_spec(language));
            refresh_speed(env, &settings, language, picker_settings.game_speed);
            update_dropdown_titles(env, &settings.date_dropdown, date_dropdown_spec(language));
            refresh_date(env, &settings, language, picker_settings.guest_date, &date_state);
            update_dropdown_titles(
                env,
                &settings.log_filter_dropdown,
                log_filter_dropdown_spec(language),
            );
            refresh_log_filter_dropdown(
                env,
                &settings,
                language,
                picker_settings.log_filter,
                &log_filter_state,
            );
            if let Some(dropdown) = &settings.ui_language_dropdown {
                update_dropdown_titles(env, dropdown, ui_language_dropdown_spec(language));
            }
            refresh_ui_language_dropdown(
                env, &settings, language, picker_settings.ui_language, &ui_language_state,
            );
        }

        // Detect .ipa files copied in by the "+" tile flow and refresh the
        // grid once the new file has finished copying (its size stops
        // changing and has stayed stable for a moment).
        if let Some(watch) = &mut awaited_ipa {
            let new_listing = list_top_level_ipa_files(&apps_dir);
            if new_listing != watch.last_seen {
                watch.last_seen = new_listing;
                watch.dirty = true;
                watch.last_change = Some(Instant::now());
            } else if watch.dirty
                && watch
                    .last_change
                    .is_some_and(|t| t.elapsed() >= IPA_COPY_SETTLE_TIME)
            {
                watch.dirty = false;
                if let Some(grid) = icon_grid_stuff.as_mut() {
                    let page_count =
                        reload_app_grid(env, grid, &mut apps, &mut current_page, &apps_dir);
                    rebuild_page_dots(env, main_view, app_frame.size, &mut page_dots, page_count);
                    update_page_dots(env, &page_dots, current_page);
                }
            }
        }
    };

    // Apply user-specified overrides
    if let Some(scale_hack) = picker_settings.scale_hack {
        option_args.push(format!("--scale-hack={}", scale_hack.get()));
    }
    if let Some(orientation) = picker_settings.orientation {
        option_args.push(
            match orientation {
                DeviceOrientation::LandscapeLeft => "--landscape-left",
                DeviceOrientation::LandscapeRight => "--landscape-right",
                DeviceOrientation::PortraitUpsideDown => "--upside-down",
                _ => todo!(),
            }
            .to_string(),
        );
    }
    if picker_settings.fullscreen {
        option_args.push("--fullscreen".to_string());
    } else {
        option_args.push("--no-fullscreen".to_string());
    }
    if show_fullscreen_row {
        option_args.push(
            if picker_settings.preserve_aspect_ratio {
                "--preserve-aspect-ratio"
            } else {
                "--no-preserve-aspect-ratio"
            }
            .to_string(),
        );
    }
    if !picker_settings.analog_stick_tilt_controls {
        option_args.push("--disable-analog-stick-tilt-controls".to_string());
    } else {
        option_args.push("--enable-analog-stick-tilt-controls".to_string());
    }
    if picker_settings.network {
        option_args.push("--allow-network-access".to_string());
    } else {
        option_args.push("--no-network-access".to_string());
    }
    option_args.push(quick_options_trainer_argument(picker_settings.cheat_engine).to_string());
    if let Some(enabled) = picker_settings.a8_money {
        option_args.push(if enabled { "--a8-money" } else { "--no-a8-money" }.to_string());
    }
    if let Some(enabled) = picker_settings.granny_invincible {
        option_args.push(
            if enabled { "--granny-invincible" } else { "--no-granny-invincible" }.to_string(),
        );
    }
    // Saved diagnostic switches override command-line and options-file values.
    option_args
        .push(quick_options_trace_gl_errors_argument(picker_settings.trace_gl_errors).to_string());
    option_args
        .push(quick_options_trace_gl_draws_argument(picker_settings.trace_gl_draws).to_string());
    option_args.push(
        if picker_settings.quick_menu {
            "--quick-menu"
        } else {
            "--no-quick-menu"
        }
        .to_string(),
    );
    option_args.push(
        if picker_settings.touch_move_merge {
            "--touch-move-merge=all"
        } else {
            "--touch-move-merge=0"
        }
        .to_string(),
    );
    option_args.push(
        if picker_settings.bind_buttons {
            "--bind-buttons"
        } else {
            "--no-bind-buttons"
        }
        .to_string(),
    );
    option_args.push(
        if picker_settings.game_center_authenticated {
            "--game-center-authenticated"
        } else {
            "--no-game-center-authenticated"
        }
        .to_string(),
    );

    env.window_mut().set_performance_overlay_settings(
        quick_options_show_fps,
        picker_settings.overlay_mode,
        picker_settings.overlay_corner,
    );
    option_args.push(format!(
        "--overlay={}",
        if quick_options_show_fps { "on" } else { "off" }
    ));
    option_args.push(format!(
        "--overlay-mode={}",
        picker_settings.overlay_mode.short_name()
    ));
    option_args.push(format!(
        "--overlay-corner={}",
        picker_settings.overlay_corner.short_name()
    ));

    option_args.push(
        quick_options_force_composition_argument(picker_settings.force_composition).to_string(),
    );

    // Always passed explicitly so the picker's renderer choice is applied;
    // this app's bundled defaults and options files still override it.
    option_args
        .push(quick_options_renderer_mode_argument(picker_settings.renderer_mode).to_string());
    if let Some(speed) = picker_settings.game_speed {
        option_args.push(format!("--game-speed={}", speed.label()));
    }
    option_args.extend(quick_options_ram_limiter_arguments(
        picker_settings.memory_limit_mb,
    ));

    // Compatibility fix switches are only emitted when the Settings screen
    // actually set them.
    option_args.extend(quick_options_fix_arguments(
        picker_settings.rotation_fix,
        picker_settings.fix_movie_player,
        picker_settings.fix_text,
    ));
    option_args.extend(
        quick_options_no_gles3_argument(picker_settings.no_gles3).map(str::to_string),
    );
    if let Some(enabled) = picker_settings.manual_ui_rotation {
        option_args.push(quick_options_manual_ui_rotation_argument(enabled).to_string());
    }
    if let Some(enabled) = picker_settings.skip_movie_player {
        option_args.push(
            if enabled {
                "--skip-movie-player"
            } else {
                "--no-skip-movie-player"
            }
            .to_string(),
        );
    }
    if let Some(enabled) = picker_settings.preserve_dyld_stubs {
        option_args.push(quick_options_preserve_dyld_stubs_argument(enabled).to_string());
    }
    if let Some(enabled) = picker_settings.zero_memory_on_alloc {
        option_args.push(quick_options_zero_memory_argument(enabled).to_string());
    }
    if let Some(enabled) = picker_settings.ignore_main_runloop_stop {
        option_args.push(quick_options_ignore_runloop_stop_argument(enabled).to_string());
    }
    if let Some(enabled) = picker_settings.dladdr {
        option_args.push(quick_options_dladdr_argument(enabled).to_string());
    }
    // Same policy as the other switches: an untouched switch leaves any
    // per-app `--legacy-gles-buffers` in the options files in charge.
    if let Some(enabled) = picker_settings.legacy_gles_buffers {
        option_args.push(quick_options_legacy_gles_buffers_argument(enabled).to_string());
    }
    if let Some(enabled) = picker_settings.stretch_fix {
        option_args.extend(quick_options_stretch_fix_arguments(enabled));
    }

    if let Some(tag) = device_state.selected {
        let tag = tag as NSInteger;
        if tag == DEVICE_TAG_DEFAULT {
            // No override — fall back to the app bundle / built-in default.
        } else if tag == DEVICE_TAG_AUTO {
            option_args.push("--device-family=auto".to_string());
        } else if let Some(family) = crate::window::DeviceFamily::for_tag(tag as usize) {
            option_args.push(format!("--device-family={}", family.option_name()));
        }
    }

    if let Some(arg) = language_argument(language_state.selected) {
        option_args.push(arg);
    }

    option_args.extend(quick_options_picker_settings_arguments(&picker_settings));
    option_args.extend(picker_settings.gles2_mode.arguments());
    if let Some(enabled) = picker_settings.debug_log {
        option_args.push(if enabled { "--debug-log" } else { "--no-debug-log" }.to_string());
        // Start logging before the selected bundle is opened, not just
        // after the guest environment has been constructed.
        crate::log::set_debug_log_enabled(enabled);
    }

    option_args.push(format!("--log-filter={}", picker_settings.log_filter.name()));
    crate::log::start_log_filter(picker_settings.log_filter);

    // Return the environment so some parts of it can be salvaged.
    (app_path, option_args)
}

/// Old-iOS home screen layout: a fixed 4×4 icon grid above a row of page dots,
/// and a translucent dock along the bottom edge.
const APP_PICKER_ICON_COLS: usize = 4;
const APP_PICKER_ICON_ROWS: usize = 4;
const APP_PICKER_GRID_TOP: CGFloat = 6.0;
const APP_PICKER_SIDE_MARGIN: CGFloat = 10.0;
const APP_PICKER_ICON_MAX_SIZE: CGFloat = 60.0;
const APP_PICKER_ICON_MIN_SIZE: CGFloat = 24.0;
const APP_PICKER_ICON_GAP_X_MIN: CGFloat = 10.0;
const APP_PICKER_ICON_GAP_X_MAX: CGFloat = 20.0;
const APP_PICKER_LABEL_HEIGHT: CGFloat = 14.0;
const APP_PICKER_LABEL_TOP_GAP: CGFloat = 2.0;
const APP_PICKER_ROW_GAP_MIN: CGFloat = 2.0;
const APP_PICKER_CONTROLS_ROW_HEIGHT: CGFloat = 36.0;
/// Total height of the dock area, from the top of the dock icons to the
/// bottom of the screen. On iOS 6 the dock icons sit on the glass shelf:
/// their tops are 79pt from the bottom of the screen (57pt icon plus
/// 22pt below the icon), and the shelf itself is only the bottom 44pt
/// of that area (see `DOCK_GLASS_HEIGHT`).
const APP_PICKER_DOCK_HEIGHT: CGFloat = 79.0;
const APP_PICKER_EDIT_DONE_HEIGHT: CGFloat = 28.0;

const PAGE_DOT_SIZE: CGFloat = 7.0;
const PAGE_DOT_GAP: CGFloat = 9.0;

/// Side length of the bitmap used for app and dock icons. The on-screen size
/// is chosen separately by [app_picker_layout] so that the grid always fits.
const ICON_SIZE: CGSize = CGSize {
    width: 72.0,
    height: 72.0,
};

/// Top edge of a page dot in the row above the dock.
fn app_picker_dots_top(app_height: CGFloat) -> CGFloat {
    app_picker_grid_bottom(app_height) + (APP_PICKER_CONTROLS_ROW_HEIGHT - PAGE_DOT_SIZE) / 2.0
}

fn app_picker_edit_done_frame(screen_size: CGSize) -> CGRect {
    let width = 48.0;
    let right_margin = 5.0;
    let top = app_picker_grid_bottom(screen_size.height)
        + (APP_PICKER_CONTROLS_ROW_HEIGHT - APP_PICKER_EDIT_DONE_HEIGHT) / 2.0;
    rect(
        screen_size.width - right_margin - width,
        top,
        width,
        APP_PICKER_EDIT_DONE_HEIGHT,
    )
}

/// The page dots and the edit-mode Done button sit below the icon grid.
fn app_picker_grid_bottom(app_height: CGFloat) -> CGFloat {
    app_height - APP_PICKER_DOCK_HEIGHT - APP_PICKER_CONTROLS_ROW_HEIGHT
}

/// Geometry of the 4×4 icon grid.
#[derive(Clone, Copy, Debug)]
struct AppPickerLayout {
    /// Side length of one (square) icon cell.
    icon_size: CGFloat,
    /// Horizontal distance between icon cells.
    icon_gap_x: CGFloat,
    /// Vertical distance between icon rows.
    icon_gap_y: CGFloat,
    /// Top-left corner of the first icon cell.
    grid_origin: CGPoint,
    /// Size of an icon label, also used to space the rows.
    label_size: CGSize,
}

fn app_picker_layout(screen_width: CGFloat, screen_height: CGFloat) -> AppPickerLayout {
    let cols = APP_PICKER_ICON_COLS as CGFloat;
    let rows = APP_PICKER_ICON_ROWS as CGFloat;
    let inner_width = (screen_width - APP_PICKER_SIDE_MARGIN * 2.0).max(1.0);
    let row_chrome = APP_PICKER_LABEL_TOP_GAP + APP_PICKER_LABEL_HEIGHT;
    let available_height = (app_picker_grid_bottom(screen_height) - APP_PICKER_GRID_TOP).max(1.0);

    // The icons must fit both across (four columns) and down (four rows plus
    // labels). Small screens get smaller icons rather than fewer cells.
    let icon_by_width = (inner_width - APP_PICKER_ICON_GAP_X_MIN * (cols - 1.0)) / cols;
    let icon_by_height =
        (available_height - rows * row_chrome - APP_PICKER_ROW_GAP_MIN * (rows - 1.0)) / rows;
    let icon_size = icon_by_width
        .min(icon_by_height)
        .clamp(APP_PICKER_ICON_MIN_SIZE, APP_PICKER_ICON_MAX_SIZE)
        .floor();
    let icon_gap_x =
        ((inner_width - icon_size * cols) / (cols - 1.0)).clamp(0.0, APP_PICKER_ICON_GAP_X_MAX);
    let grid_width = icon_size * cols + icon_gap_x * (cols - 1.0);
    let cell_height = icon_size + row_chrome;
    let icon_gap_y =
        ((available_height - rows * cell_height) / (rows - 1.0)).max(APP_PICKER_ROW_GAP_MIN);

    AppPickerLayout {
        icon_size,
        icon_gap_x,
        icon_gap_y,
        grid_origin: CGPoint {
            x: (screen_width - grid_width) / 2.0,
            y: APP_PICKER_GRID_TOP,
        },
        label_size: CGSize {
            width: icon_size + icon_gap_x,
            height: APP_PICKER_LABEL_HEIGHT,
        },
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn classic_phone_picker_has_four_by_four_grid() {
        // A visible status bar leaves `UIScreen.applicationFrame` at 320x460.
        let layout = app_picker_layout(320.0, 460.0);
        assert_eq!(APP_PICKER_ICON_COLS, 4);
        assert_eq!(APP_PICKER_ICON_ROWS, 4);
        assert_eq!(layout.icon_size, 60.0);

        let last_row_bottom = layout.grid_origin.y
            + 4.0 * layout.icon_size
            + 3.0 * layout.icon_gap_y
            + 4.0 * (APP_PICKER_LABEL_TOP_GAP + APP_PICKER_LABEL_HEIGHT);
        assert!(last_row_bottom <= app_picker_grid_bottom(460.0) + 0.5);
    }

    #[test]
    fn edit_done_fits_between_the_icon_grid_and_dock() {
        for height in [460.0, 548.0] {
            let frame = app_picker_edit_done_frame(CGSize {
                width: 320.0,
                height,
            });
            assert!(frame.origin.y > app_picker_grid_bottom(height));
            assert!(frame.origin.y + frame.size.height < height - APP_PICKER_DOCK_HEIGHT);
        }
    }

    #[test]
    fn pages_hold_one_gridful_of_apps() {
        assert_eq!(compute_pages(16, 0), vec![0..0]);
        assert_eq!(compute_pages(16, 16), vec![0..16]);
        assert_eq!(compute_pages(16, 17), vec![0..16, 16..17]);
    }

    #[test]
    fn dock_matches_ios6_springboard_geometry() {
        // Measured on the iOS 6 reference screenshot (320pt wide screen):
        // 57pt icons starting 16pt from the edge, the glass shelf's top
        // edge 44pt from the bottom cutting across the icons 22pt above
        // their bottoms, and the labels 16pt from the bottom.
        assert_eq!(DOCK_ICON_SIZE, 57.0);
        assert_eq!(DOCK_SIDE_MARGIN, 16.0);
        assert_eq!(DOCK_ICON_GAP, 20.0);
        assert_eq!(DOCK_GLASS_HEIGHT, 44.0);
        assert_eq!(APP_PICKER_DOCK_HEIGHT, 79.0);

        // The shelf is a fixed 320pt wide: 16 + 57 + 20 + 57 + 20 + 57
        // + 20 + 57 + 16. On a wider screen it stays 320pt wide and
        // centred instead of stretching to fill the screen.
        let shelf_width = DOCK_SIDE_MARGIN * 2.0
            + DOCK_ICON_SIZE * 4.0
            + DOCK_ICON_GAP * 3.0;
        assert_eq!(shelf_width, 320.0);
        let shelf_x = ((568.0 - shelf_width) / 2.0).max(0.0);
        assert_eq!(shelf_x, 124.0);

        // The icons sit on the shelf: their tops are the top of the dock
        // area, 22pt of each icon is inside the shelf and the rest
        // protrudes above it.
        assert_eq!(DOCK_ICON_TOP, 0.0);
        let icon_bottom_from_dock_top = DOCK_ICON_TOP + DOCK_ICON_SIZE;
        let glass_top_from_dock_top = APP_PICKER_DOCK_HEIGHT - DOCK_GLASS_HEIGHT;
        assert_eq!(icon_bottom_from_dock_top - glass_top_from_dock_top, 22.0);
        assert_eq!(glass_top_from_dock_top - DOCK_ICON_TOP, 35.0);

        // Icon bottom, label and the bottom margin stack up to the dock
        // height, with the label 16pt from the bottom of the screen.
        let label_top = icon_bottom_from_dock_top + DOCK_LABEL_GAP;
        assert_eq!(APP_PICKER_DOCK_HEIGHT - label_top, 16.0);
        assert_eq!(
            APP_PICKER_DOCK_HEIGHT - (label_top + DOCK_LABEL_HEIGHT),
            4.0
        );

        // The reflection fills the 22pt of shelf below the icon down to
        // the bottom of the dock.
        let reflection_height = DOCK_ICON_SIZE * DOCK_REFLECTION_FRACTION as CGFloat;
        assert!((reflection_height - 22.0).abs() < 0.5);
        let reflection_bottom_from_bottom =
            APP_PICKER_DOCK_HEIGHT - (icon_bottom_from_dock_top + reflection_height);
        assert!(reflection_bottom_from_bottom.abs() < 0.5);
    }

    #[test]
    fn dock_labels_stay_on_screen_and_do_not_overlap() {
        // On a 320pt wide screen the four dock icons are 57pt with a
        // 20pt gap, starting 16pt from the edge.
        let width = 320.0;
        let count = 4.0;
        let gap = DOCK_ICON_GAP;
        assert_eq!(gap, 20.0);
        let step = DOCK_ICON_SIZE + gap;
        // `make_dock` centres the row, which lands on the side margin
        // when the gap is derived from it.
        let row_width = DOCK_ICON_SIZE * count + gap * (count - 1.0);
        let shelf_width = row_width + DOCK_SIDE_MARGIN * 2.0;
        assert_eq!(shelf_width, 320.0);
        let shelf_x = ((width - shelf_width) / 2.0).max(0.0);
        assert_eq!(shelf_x, 0.0);
        let first_x = shelf_x + DOCK_SIDE_MARGIN;
        assert_eq!(first_x, DOCK_SIDE_MARGIN);

        // Each label is only a little wider than its icon, so the
        // rightmost label (the recent app's, with the longest name)
        // stays on screen and neighbouring labels do not overlap.
        let label_width = DOCK_ICON_SIZE + DOCK_LABEL_SIDE_EXTRA * 2.0;
        assert_eq!(label_width, 77.0);
        assert!(label_width <= step);
        let last_icon_x = first_x + step * 3.0;
        let last_label_left = last_icon_x - DOCK_LABEL_SIDE_EXTRA;
        let last_label_right = last_label_left + label_width;
        assert!(last_label_left >= 0.0);
        assert!(last_label_right <= width);
        let first_label_left = first_x - DOCK_LABEL_SIDE_EXTRA;
        assert!(first_label_left >= 0.0);
    }
}

/// One full set of icon-grid cells on its own container view. Two of these
/// exist so that one page can slide out while the next slides in.
struct PageContainer {
    view: id,
    /// (icon button, name label) pairs.
    cells: Vec<(id, id)>,
}

struct IconGridStuff {
    containers: Vec<PageContainer>,
    /// Index into `containers` of the container currently on screen.
    visible: usize,
    /// Width of the picker screen, used by the page slide animation.
    screen_width: CGFloat,
    placeholder_icon: Option<id>,
    arrangement: Arrangement,
    /// What is on the home screen, in the order of `arrangement`.
    items: Vec<GridItem>,
    /// The items on each page
    pages: Vec<std::ops::Range<usize>>,
    /// Icons of folders, by the paths of the apps in them.
    folder_images: HashMap<Vec<PathBuf>, id>,
    /// The item that a finger drags. It is hidden in the grid.
    dragged: Option<usize>,
    /// The item that the dragged one would make a folder with.
    folder_target: Option<usize>,
    /// Maps an on-screen icon cell's button to the item it shows.
    icon_map: HashMap<id, usize>,
    badges: HashMap<id, id>,
    edit_done: id,
    editing_since: Option<Instant>,
    jiggle_frame: u64,
    language: Language,
}

fn make_icon_grid(
    env: &mut Environment,
    delegate: id,
    main_view: id,
    app_frame: CGRect,
    localized: &mut LocalizedViews,
    language: Language,
) -> IconGridStuff {
    let layout = app_picker_layout(app_frame.size.width, app_frame.size.height);
    let num_cols = APP_PICKER_ICON_COLS;
    let num_rows = APP_PICKER_ICON_ROWS;
    let cell_step_x = layout.icon_size + layout.icon_gap_x;
    let cell_step_y =
        layout.icon_size + APP_PICKER_LABEL_TOP_GAP + layout.label_size.height + layout.icon_gap_y;

    let mut badges = HashMap::new();
    let mut containers = Vec::new();
    for container_idx in 0..2 {
        // The container is a full-screen view, so moving it slides all its cells.
        let clear: id = msg_class![env; UIColor clearColor];
        let container = new_view(
            env,
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: app_frame.size,
            },
            clear,
        );
        if container_idx != 0 {
            () = msg![env; container setHidden:true];
        }
        () = msg![env; main_view addSubview:container];

        let mut cells = Vec::new();
        for i in 0..(num_cols * num_rows) {
            let col = i % num_cols;
            let row = i / num_cols;

            let origin = CGPoint {
                x: layout.grid_origin.x + (col as CGFloat) * cell_step_x,
                y: layout.grid_origin.y + (row as CGFloat) * cell_step_y,
            };
            let (icon_button, label, badge) =
                make_icon_cell(env, delegate, container, &layout, origin);
            badges.insert(icon_button, badge);
            cells.push((icon_button, label));
        }
        containers.push(PageContainer {
            view: container,
            cells,
        });
    }

    let edit_done = make_alert_button(
        env,
        delegate,
        app_picker_edit_done_frame(app_frame.size),
        "",
        classic::Finish::BarButton,
        true,
        "finishIconEditing",
    );
    let label: id = msg![env; edit_done titleLabel];
    let font: id = msg_class![env; UIFont boldSystemFontOfSize:12.0f32];
    () = msg![env; label setFont:font];
    localized.button(edit_done, Text::Done);
    () = msg![env; edit_done setHidden:true];
    () = msg![env; main_view addSubview:edit_done];
    IconGridStuff {
        badges,
        edit_done,
        editing_since: None,
        jiggle_frame: u64::MAX,
        containers,
        visible: 0,
        screen_width: app_frame.size.width,
        placeholder_icon: None,
        arrangement: Arrangement::load(),
        items: Vec::new(),
        pages: Vec::new(),
        folder_images: HashMap::new(),
        dragged: None,
        folder_target: None,
        icon_map: HashMap::new(),
        language,
    }
}

/// Makes an app icon at `origin`, its name below, and the badge that deletes
/// the app.
fn make_icon_cell(
    env: &mut Environment,
    delegate: id,
    parent: id,
    layout: &AppPickerLayout,
    origin: CGPoint,
) -> (id, id, id) {
    // The icon image view is inset slightly so the rounded corners aren't
    // clipped.
    let icon_inset = (layout.icon_size * 0.03).max(0.0);

    // Rounding is needed here to avoid a blurry or offset image.
    let icon_frame = rect(
        origin.x.round(),
        origin.y.round(),
        layout.icon_size,
        layout.icon_size,
    );
    let icon_button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; icon_button setFrame:icon_frame];
    let image_view: id = msg![env; icon_button imageView];
    let bounds: CGRect = msg![env; icon_button bounds];
    () = msg![env; image_view setFrame:(CGRect {
        origin: CGPoint {
            x: icon_inset,
            y: icon_inset,
        },
        size: CGSize {
            width: (bounds.size.width - icon_inset * 2.0).max(1.0),
            height: (bounds.size.height - icon_inset * 2.0).max(1.0),
        },
    })];
    let layer: id = msg![env; image_view layer];
    let gravity = ns_string::get_static_str(env, "resizeAspect");
    () = msg![env; layer setContentsGravity:gravity];
    // Finger-down starts a possible long press; leaving the icon or
    // lifting the finger outside it cancels that.
    for (selector, events) in [
        ("iconTapped:", UIControlEventTouchUpInside),
        ("iconTouchDown:forEvent:", UIControlEventTouchDown),
        (
            "iconTouchCancelled:",
            UIControlEventTouchDragExit
                | UIControlEventTouchUpOutside
                | UIControlEventTouchCancel,
        ),
        (
            "iconDragged:forEvent:",
            UIControlEventTouchDragInside | UIControlEventTouchDragOutside,
        ),
        (
            "iconReleased:",
            UIControlEventTouchUpInside
                | UIControlEventTouchUpOutside
                | UIControlEventTouchCancel,
        ),
    ] {
        let selector = env.objc.lookup_selector_or_register(selector, &mut env.mem);
        () = msg![env; icon_button addTarget:delegate
                                      action:selector
                            forControlEvents:events];
    }
    () = msg![env; parent addSubview:icon_button];

    // Rounding is needed here to avoid blurry text.
    let label_frame = CGRect {
        origin: CGPoint {
            x: (icon_frame.origin.x
                - (layout.label_size.width - layout.icon_size) / 2.0)
                .round(),
            y: (icon_frame.origin.y + layout.icon_size + APP_PICKER_LABEL_TOP_GAP)
                .round(),
        },
        size: layout.label_size,
    };
    let label: id = msg_class![env; UILabel alloc];
    let label: id = msg![env; label initWithFrame:label_frame];
    () = msg![env; label setTextAlignment:UITextAlignmentCenter];
    let font_size: CGFloat = layout.label_size.height - 3.0;
    let font: id = msg_class![env; UIFont boldSystemFontOfSize:font_size];
    () = msg![env; label setFont:font];
    // White with a soft shadow, like the old iOS home screen.
    let text_color: id = msg_class![env; UIColor whiteColor];
    () = msg![env; label setTextColor:text_color];
    let shadow_color = ui_color(env, 0.0, 0.0, 0.0, 0.7);
    () = msg![env; label setShadowColor:shadow_color];
    () = msg![env; label setShadowOffset:(CGSize {
        width: 0.0,
        height: 1.0,
    })];
    let bg_color: id = msg_class![env; UIColor clearColor];
    () = msg![env; label setBackgroundColor:bg_color];
    () = msg![env; parent addSubview:label];

    // As in FJSpringBoard, center a 44pt hit area on the icon's upper-left corner.
    let badge: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; badge setFrame:(rect(icon_frame.origin.x - 19.0, icon_frame.origin.y - 19.0, 44.0, 44.0))];
    let badge_image = classic::remove_badge_image(env);
    () = msg![env; badge setImage:badge_image forState:UIControlStateNormal];
    let remove_selector = env.objc.lookup_selector_or_register("removeIcon:", &mut env.mem);
    () = msg![env; badge addTarget:delegate action:remove_selector forControlEvents:UIControlEventTouchUpInside];
    () = msg![env; badge setHidden:true];
    () = msg![env; parent addSubview:badge];
    (icon_button, label, badge)
}

/// Work out which apps go on each page of the icon grid. Every page is a full
/// 4×4 grid; the "+" tile and Settings live in the dock instead of taking
/// grid slots.
fn compute_pages(total_slots: usize, total_app_count: usize) -> Vec<std::ops::Range<usize>> {
    let total_slots = total_slots.max(1);
    let page_count = ((total_app_count + total_slots - 1) / total_slots).max(1);
    (0..page_count)
        .map(|page_idx| {
            let start = page_idx * total_slots;
            start..(start + total_slots).min(total_app_count)
        })
        .collect()
}

/// Renders a rounded, glossed app icon with the given background colour.
/// `draw` paints on top of the background at bitmap resolution, in
/// top-left-origin coordinates (y grows downwards).
fn make_icon(
    env: &mut Environment,
    bg_color: (CGFloat, CGFloat, CGFloat, CGFloat),
    draw: impl FnOnce(&mut Environment, id),
) -> id {
    make_icon_with_sheen(env, bg_color, true, draw)
}

fn make_icon_with_sheen(
    env: &mut Environment,
    bg_color: (CGFloat, CGFloat, CGFloat, CGFloat),
    add_sheen: bool,
    draw: impl FnOnce(&mut Environment, id),
) -> id {
    let ui_scale = env.options.ui_scale.get() as CGFloat;
    let color_space = CGColorSpaceCreateDeviceRGB(env);
    let context = CGBitmapContextCreate(
        env,
        Ptr::null(),
        (ICON_SIZE.width as u32).saturating_mul(env.options.ui_scale.get()),
        (ICON_SIZE.height as u32).saturating_mul(env.options.ui_scale.get()),
        8,
        4 * (ICON_SIZE.width as u32).saturating_mul(env.options.ui_scale.get()),
        color_space,
        kCGImageAlphaPremultipliedLast,
    );
    UIGraphicsPushContext(env, context);

    let scaled_width = ICON_SIZE.width * ui_scale;
    let scaled_height = ICON_SIZE.height * ui_scale;

    // The bitmap's rows are stored bottom-up; flip the transform so the
    // background and `draw` can use screen-like top-down coordinates.
    CGContextTranslateCTM(env, context, 0.0, scaled_height);
    CGContextScaleCTM(env, context, 1.0, -1.0);

    let (r, g, b, a) = bg_color;
    CGContextSetRGBFillColor(env, context, r, g, b, a);
    CGContextFillRect(
        env,
        context,
        CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: scaled_width,
                height: scaled_height,
            },
        },
    );

    draw(env, context);

    UIGraphicsPopContext(env);

    let cg_image = CGBitmapContextCreateImage(env, context);
    // Same gloss and (resolution-scaled) corner radius as `Bundle::load_icon()`.
    cg_image::borrow_image_mut(&mut env.objc, cg_image)
        .round_icon_corners(add_sheen);
    CGContextRelease(env, context);

    let ui_image: id = msg_class![env; UIImage imageWithCGImage:cg_image];
    release(env, cg_image);

    ui_image
}

/// Builds an icon with white text in the middle, e.g. "+" or "WWW".
fn make_icon_from_text(
    env: &mut Environment,
    text: &str,
    font_size: CGFloat,
    baseline_offset: CGFloat,
    bg_color: (CGFloat, CGFloat, CGFloat, CGFloat),
) -> id {
    make_icon(env, bg_color, |env, context| {
        let ui_scale = env.options.ui_scale.get() as CGFloat;
        let scaled_width = ICON_SIZE.width * ui_scale;
        let scaled_height = ICON_SIZE.height * ui_scale;
        let font: id = msg_class![env; UIFont systemFontOfSize:(font_size * ui_scale)];
        let string: id = ns_string::from_rust_string(env, text.to_string());
        let size: CGSize = msg![env; string sizeWithFont:font];
        CGContextSetRGBFillColor(env, context, 1.0, 1.0, 1.0, 1.0); // white
        let origin = CGPoint {
            x: scaled_width / 2.0 - size.width / 2.0,
            y: scaled_height / 2.0 - size.height / 2.0 + baseline_offset * ui_scale,
        };
        let _: CGSize = msg![env; string drawAtPoint:origin withFont:font];
        release(env, string);
    })
}

/// Fills one page container (`container_idx`) of the icon grid with the apps
/// of `page_idx`. The other container is left alone, so it can keep showing
/// the previous page while a slide animation runs.
fn update_icon_grid(
    env: &mut Environment,
    icon_grid_stuff: &mut IconGridStuff,
    apps: &mut [AppInfo],
    page_idx: usize,
    container_idx: usize,
) {
    let cells = icon_grid_stuff.containers[container_idx].cells.clone();
    for &(icon_button, _) in &cells {
        icon_grid_stuff.icon_map.remove(&icon_button);
    }

    let item_range = icon_grid_stuff.pages[page_idx].clone();
    let mut icon_iter = cells.iter();

    for index in item_range {
        let &(icon_button, label) = icon_iter.next().unwrap();
        let (image, text) = icon_grid_stuff.item_content(env, apps, index, label);
        () = msg![env; icon_button setImage:image forState:UIControlStateNormal];
        () = msg![env; label setText:text];
        let dragged = icon_grid_stuff.dragged == Some(index);
        let alpha: CGFloat = if dragged { 0.0 } else { 1.0 };
        () = msg![env; icon_button setAlpha:alpha];
        () = msg![env; label setAlpha:alpha];

        let badge = icon_grid_stuff.badges[&icon_button];
        let mut show_badge = false;
        // Folders can only be deleted by emptying them.
        if let GridItem::App(app) = icon_grid_stuff.items[index] {
            () = msg![env; badge setTag:(app as NSInteger)];
            let name = &apps[app].display_name;
            set_delete_badge_label(env, badge, icon_grid_stuff.language, name);
            show_badge = icon_grid_stuff.editing_since.is_some() && !dragged;
        }
        () = msg![env; badge setHidden:(!show_badge)];
        icon_grid_stuff.icon_map.insert(icon_button, index);
    }

    // Blank the unused cells at the end of the last page.
    for &(icon_button, label) in icon_iter {
        let badge = icon_grid_stuff.badges[&icon_button];
        () = msg![env; badge setHidden:true];
        () = msg![env; icon_button setImage:nil forState:UIControlStateNormal];
        () = msg![env; label setText:(ns_string::get_static_str(env, ""))];
    }
}

/// Name for below an icon, as an autoreleased `NSString*`
fn label_text(env: &mut Environment, name: &str, label: id) -> id {
    let font: id = msg![env; label font];
    let frame: CGRect = msg![env; label frame];
    let truncated = truncate_label_text(env, name, font, frame.size.width);
    let text = ns_string::from_rust_string(env, truncated);
    autorelease(env, text)
}

fn app_label_text(env: &mut Environment, app: &mut AppInfo, label: id) -> id {
    if let Some(text) = app.display_name_ns_string {
        return text;
    }
    let text = label_text(env, &app.display_name, label);
    let text = retain(env, text);
    app.display_name_ns_string = Some(text);
    text
}

fn set_delete_badge_label(env: &mut Environment, badge: id, language: Language, name: &str) {
    let label = ns_string::from_rust_string(env, language.format(Text::DeleteApp, &[name]));
    () = msg![env; badge setAccessibilityLabel:label];
    release(env, label);
}

impl IconGridStuff {
    fn set_language(&mut self, env: &mut Environment, language: Language, apps: &[AppInfo]) {
        self.language = language;
        for &button in self.icon_map.keys() {
            let app = self.app_for_icon(button);
            if let Some(app) = app.and_then(|app| apps.get(app)) {
                set_delete_badge_label(env, self.badges[&button], language, &app.display_name);
            }
        }
    }

    fn set_editing(&mut self, env: &mut Environment, editing: bool) {
        self.editing_since = editing.then(Instant::now);
        self.jiggle_frame = u64::MAX;
        self.update_edit_done_visibility(env, false);
        for container in &self.containers {
            for &(icon, _) in &container.cells {
                let badge = self.badges[&icon];
                () = msg![env; badge setHidden:(!editing || self.app_for_icon(icon).is_none())];
                if !editing {
                    () = msg![env; icon setTransform:CGAffineTransformIdentity];
                }
            }
        }
    }

    fn update_edit_done_visibility(&self, env: &mut Environment, delete_dialog_open: bool) {
        let hidden = self.editing_since.is_none() || delete_dialog_open;
        () = msg![env; (self.edit_done) setHidden:hidden];
    }

    fn animate_editing(&mut self, env: &mut Environment) {
        let cells = self.containers[self.visible].cells.clone();
        self.animate_icons(env, &cells);
    }

    /// Make the icons of an array of cells jiggle.
    fn animate_icons(&mut self, env: &mut Environment, cells: &[(id, id)]) {
        let Some(since) = self.editing_since else { return };
        let elapsed = since.elapsed().as_secs_f32();
        let frame = (elapsed * 30.0) as u64;
        if self.jiggle_frame == frame { return; }
        self.jiggle_frame = frame;
        for (index, &(icon, _)) in cells.iter().enumerate() {
            let phase = std::f32::consts::TAU * elapsed / 0.30 + index as f32 * 1.7;
            let mut transform = CGAffineTransform::make_rotation(2.0f32.to_radians() * phase.sin());
            // An icon grows when another one is about to go into it.
            if self.folder_target.is_some()
                && self.folder_target == self.icon_map.get(&icon).copied()
            {
                transform = transform.concat(CGAffineTransform::make_scale(1.2, 1.2));
            }
            () = msg![env; icon setTransform:transform];
        }
    }
}

/// Construct and display the iOS 6 lock screen over the picker wallpaper.
/// A rightward swipe dismisses the lock screen; a pulsing label recreates the
/// animated “slide to unlock” treatment.
fn run_lock_screen(
    env: &mut Environment,
    run_loop: id,
    delegate: id,
    parent: id,
    size: CGSize,
    grid: Option<&IconGridStuff>,
    status_bar: Option<id>,
    status_time_label: Option<id>,
    dock: id,
    page_dots: &[id],
) {
    if let Some(grid) = grid {
        for container in &grid.containers {
            let container_view = container.view;
            () = msg![env; container_view setHidden:true];
        }
    }
    () = msg![env; dock setHidden:true];
    for &dot in page_dots {
        () = msg![env; dot setHidden:true];
    }
    let clear: id = msg_class![env; UIColor clearColor];
    let lock = new_view(env, rect(0.0, 0.0, size.width, size.height), clear);
    if let Some(bar) = status_bar {
        // iOS 6 greys out the status strip on the lock screen. Use exactly the
        // clock panel's top tint so the two blend into one pane of glass.
        let status_glass = ui_color(env, 0.0, 0.0, 0.0, 0.62);
        () = msg![env; bar setBackgroundColor:status_glass];
    }

    // iOS 6 lock screen proportions: a dark glass panel over the top of the
    // screen holding the clock and date, and a glass strip along the bottom
    // holding the unlock slider. Both gradients are pre-rendered
    // bitmaps — the compositor can't draw gradients, and the previous
    // strip-stacking approach produced visible banding.
    let header_height = (size.height * 0.21).round();
    let header_image = make_vertical_gradient_image(
        env,
        size.width,
        header_height,
        &[
            (0.0, (0.0, 0.0, 0.0, 0.34)),
            (0.45, (0.0, 0.0, 0.0, 0.44)),
            (1.0, (0.0, 0.0, 0.0, 0.62)),
        ],
    );
    let header_view: id = msg_class![env; UIImageView alloc];
    let header_view: id =
        msg![env; header_view initWithFrame:(rect(0.0, 0.0, size.width, header_height))];
    () = msg![env; header_view setImage:header_image];
    () = msg![env; header_view setUserInteractionEnabled:false];
    let header_layer: id = msg![env; header_view layer];
    let stretch = ns_string::get_static_str(env, "resize");
    () = msg![env; header_layer setContentsGravity:stretch];
    () = msg![env; lock addSubview:header_view];
    // Thin light line along the top of the panel, separating it from the
    // (now grey) status strip above.
    let top_edge_color = ui_color(env, 1.0, 1.0, 1.0, 0.10);
    let top_edge = new_view(env, rect(0.0, 0.0, size.width, 1.0), top_edge_color);
    () = msg![env; lock addSubview:top_edge];
    // Bright hairline along the panel's lower edge with a soft shadow under
    // it, the way the iOS 6 lock screen separates the panel from the
    // wallpaper.
    let header_edge_color = ui_color(env, 1.0, 1.0, 1.0, 0.14);
    let header_edge = new_view(
        env,
        rect(0.0, header_height - 1.0, size.width, 1.0),
        header_edge_color,
    );
    () = msg![env; lock addSubview:header_edge];
    let header_shadow_color = ui_color(env, 0.0, 0.0, 0.0, 0.30);
    let header_shadow = new_view(env, rect(0.0, header_height, size.width, 1.0), header_shadow_color);
    () = msg![env; lock addSubview:header_shadow];

    let white: id = msg_class![env; UIColor whiteColor];
    let shadow = ui_color(env, 0.0, 0.0, 0.0, 0.55);
    let clock_font_size = (size.height * 0.135).round();
    // Text is drawn with its baseline at the frame's top plus the font's
    // ascent, so the frame has to start above the cap line of the digits.
    let clock_top = (header_height * 0.17 - clock_font_size * 0.24).max(0.0);
    let clock_height = (clock_font_size * 1.18).round();
    let clock = new_label(
        env,
        rect(0.0, clock_top, size.width, clock_height),
        &lock_screen_time_string(),
        clock_font_size,
        false,
        white,
    );
    () = msg![env; clock setTextAlignment:UITextAlignmentCenter];
    () = msg![env; clock setShadowColor:shadow];
    () = msg![env; clock setShadowOffset:(CGSize { width: 0.0, height: 1.0 })];
    () = msg![env; lock addSubview:clock];
    let date_font_size = (size.height * 0.042).round();
    // Cap line of the date: a little over one line above the panel's bottom
    // edge, so the descenders keep a strip of glass below them. Text starts
    // about half an em under its frame's top, hence the lift.
    let date_cap_top = header_height - date_font_size * 1.3;
    let date_top = (date_cap_top - date_font_size * 0.5).round();
    let date = new_label(
        env,
        rect(8.0, date_top, size.width - 16.0, (date_font_size * 1.7).round()),
        &lock_screen_date_string(),
        date_font_size,
        false,
        white,
    );
    () = msg![env; date setTextAlignment:UITextAlignmentCenter];
    () = msg![env; date setShadowColor:shadow];
    () = msg![env; date setShadowOffset:(CGSize { width: 0.0, height: 1.0 })];
    () = msg![env; lock addSubview:date];

    let bar_height = (size.height * 0.185).round();
    let bar_top = size.height - bar_height;
    let bar_image = make_vertical_gradient_image(
        env,
        size.width,
        bar_height,
        &[
            (0.0, (0.06, 0.07, 0.08, 0.60)),
            (0.10, (0.0, 0.0, 0.0, 0.50)),
            (1.0, (0.0, 0.0, 0.0, 0.68)),
        ],
    );
    let bar_view: id = msg_class![env; UIImageView alloc];
    let bar_view: id =
        msg![env; bar_view initWithFrame:(rect(0.0, bar_top, size.width, bar_height))];
    () = msg![env; bar_view setImage:bar_image];
    () = msg![env; bar_view setUserInteractionEnabled:false];
    let bar_layer: id = msg![env; bar_view layer];
    () = msg![env; bar_layer setContentsGravity:stretch];
    () = msg![env; lock addSubview:bar_view];
    let bar_edge_color = ui_color(env, 1.0, 1.0, 1.0, 0.18);
    let bar_edge = new_view(env, rect(0.0, bar_top, size.width, 1.0), bar_edge_color);
    () = msg![env; lock addSubview:bar_edge];

    // iOS 6 slider: a wide rounded-glass capsule centred in the strip. It is a
    // rounded rectangle with a brushed rim, not a fully round pill, and it
    // hangs slightly above the centre of the strip.
    let track_inset = 22.0;
    let track_width = (size.width - track_inset * 2.0).max(40.0);
    let track_height = (bar_height * 0.575).round();
    let track_top = bar_top + (bar_height * 0.155).round();
    let track_corner = ((track_height * 0.16).round() as f32).max(4.0);
    let track = new_view(
        env,
        rect(track_inset, track_top, track_width, track_height),
        clear,
    );
    let track_background: id = msg_class![env; UIImageView alloc];
    let track_background: id = msg![env; track_background initWithFrame:(rect(
        0.0,
        0.0,
        track_width,
        track_height,
    ))];
    let track_image = make_lock_track_image(env, track_width, track_height, track_corner);
    () = msg![env; track_background setImage:track_image];
    () = msg![env; track_background setUserInteractionEnabled:false];
    let track_background_layer: id = msg![env; track_background layer];
    () = msg![env; track_background_layer setContentsGravity:stretch];
    () = msg![env; track addSubview:track_background];
    () = msg![env; lock addSubview:track];
    // The silver thumb nearly fills the capsule's height, as in iOS 6.
    let thumb_margin = (track_height * 0.05).round();
    let thumb_height = track_height - thumb_margin * 2.0;
    let thumb_width = (thumb_height * 1.18).round();
    let label_margin = 16.0;
    // Render one label per glyph. The custom renderer does not reliably clip
    // duplicate full-string labels, so animating individual glyph alpha gives
    // a clean left-to-right sheen without any overprinted text.
    let shimmer_text = "slide to unlock";
    let label_font_size = (track_height * 0.45).round();
    let font: id = msg_class![env; UIFont systemFontOfSize:label_font_size];
    let whole_text = ns_string::from_rust_string(env, shimmer_text.to_string());
    let whole_size: CGSize = msg![env; whole_text sizeWithFont:font];
    release(env, whole_text);
    let mut shimmer_letters = Vec::new();
    let mut prefix = String::new();
    let mut prefix_width = 0.0 as CGFloat;
    // Centre the label in the space between the thumb and the capsule's far
    // end, so the glass shows the same gap on either side of the text.
    let text_left = thumb_margin + thumb_width + label_margin;
    let text_right = (track_width - label_margin).max(text_left);
    let text_start = text_left + ((text_right - text_left) - whole_size.width).max(0.0) * 0.5;
    for glyph in shimmer_text.chars() {
        prefix.push(glyph);
        let prefix_string = ns_string::from_rust_string(env, prefix.clone());
        let size: CGSize = msg![env; prefix_string sizeWithFont:font];
        release(env, prefix_string);
        let glyph_width = (size.width - prefix_width).max(1.0);
        let glyph_text = glyph.to_string();
        let color = ui_color(env, 1.0, 1.0, 1.0, 0.86);
        let letter = new_label(
            env,
            rect(text_start + prefix_width, 0.0, glyph_width + 0.5, track_height),
            &glyph_text,
            label_font_size,
            false,
            color,
        );
        () = msg![env; letter setTextAlignment:UITextAlignmentCenter];
        // These cells are sized to each glyph's advance in the full string.
        // Its standalone ink bounds can be slightly wider than that advance.
        () = msg![env; letter setLineBreakMode:UILineBreakModeClip];
        () = msg![env; track addSubview:letter];
        shimmer_letters.push(letter);
        prefix_width = size.width;
    }
    let thumb_image = make_lock_thumb_image(env);
    let knob: id = msg_class![env; UIImageView alloc];
    let knob: id = msg![env; knob initWithImage:thumb_image];
    () = msg![env; knob setFrame:(rect(thumb_margin, thumb_margin, thumb_width, thumb_height))];
    () = msg![env; track addSubview:knob];
    let arrow_image = make_lock_arrow_image(env);
    let arrow_view: id = msg_class![env; UIImageView alloc];
    let arrow_view: id = msg![env; arrow_view initWithImage:arrow_image];
    let arrow_width = (thumb_width * 0.66).round();
    let arrow_height = (thumb_height * 0.72).round();
    () = msg![env; arrow_view setFrame:(rect(
        (thumb_width - arrow_width) * 0.5,
        (thumb_height - arrow_height) * 0.5,
        arrow_width,
        arrow_height,
    ))];
    () = msg![env; knob addSubview:arrow_view];

    // A nearly transparent UISlider is the actual touch surface. Its value
    // drives the visible thumb continuously, so the arrow follows the finger
    // instead of only reacting after a swipe has already ended.
    let slider: id = msg_class![env; UISlider alloc];
    // Align UISlider's touch-value endpoints with the centers of the wide
    // custom thumb so the visual knob stays directly under the finger.
    let slider_start = thumb_margin + thumb_width * 0.5 - 11.5;
    let slider_width = track_width - slider_start * 2.0;
    let slider: id = msg![env; slider initWithFrame:(rect(
        slider_start,
        0.0,
        slider_width,
        track_height,
    ))];
    () = msg![env; slider setValue:0.0f32];
    // Keep the control itself fully hit-testable, but hide its stock blue/gray
    // track and thumb so only our custom glass slider is visible.
    let slider_parts: id = msg![env; slider subviews];
    let slider_part_count: usize = msg![env; slider_parts count];
    for index in 0..slider_part_count {
        let part: id = msg![env; slider_parts objectAtIndex:(index as usize)];
        () = msg![env; part setAlpha:(0.0 as CGFloat)];
    }
    let slider_selector = env.objc.lookup_selector_or_register("lockSliderChanged:", &mut env.mem);
    () = msg![env; slider addTarget:delegate
                              action:slider_selector
                    forControlEvents:UIControlEventValueChanged];
    for (name, events) in [
        ("lockSliderDown:", UIControlEventTouchDown),
        ("lockSliderReleased", UIControlEventTouchUpInside | UIControlEventTouchUpOutside),
        ("lockSliderCancelled", UIControlEventTouchCancel),
    ] {
        let action = env.objc.lookup_selector_or_register(name, &mut env.mem);
        () = msg![env; slider addTarget:delegate action:action forControlEvents:events];
    }
    env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate).lock_thumb_range =
        thumb_width * 0.5 / (track_width - thumb_width - thumb_margin * 2.0).max(1.0);
    () = msg![env; track addSubview:slider];
    () = msg![env; parent addSubview:lock];

    {
        let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        host.lock_screen_unlocked = false;
        host.lock_slider_progress = 0.0;
    }
    let started = Instant::now();
    let mut clock_updated = Instant::now();
    let mut shimmer_updated = Instant::now() - Duration::from_millis(34);
    let mut last_knob_progress = -1.0f32;
    loop {
        run_run_loop_single_iteration(env, run_loop);
        let (unlocked, mut progress) = {
            let host = env.objc.borrow::<AppPickerDelegateHostObject>(delegate);
            (host.lock_screen_unlocked, host.lock_slider_progress)
        };
        if unlocked {
            break;
        }
        let tracking: bool = msg![env; slider tracking];
        if !tracking && progress > 0.0 {
            // A partial swipe eases back to the start; a completed one is
            // handled above by the unlock transition.
            progress = (progress - 0.055).max(0.0);
            () = msg![env; slider setValue:progress];
            env.objc
                .borrow_mut::<AppPickerDelegateHostObject>(delegate)
                .lock_slider_progress = progress;
        }
        if shimmer_updated.elapsed() >= Duration::from_millis(33) {
            shimmer_updated = Instant::now();
            let elapsed = started.elapsed().as_secs_f64();
            let sweep = (elapsed % 2.4) / 2.4 * (shimmer_letters.len() as f64 + 4.0) - 2.0;
            for (index, &letter) in shimmer_letters.iter().enumerate() {
                let distance = (index as f64 - sweep).abs();
                let glow = (1.0 - distance / 2.2).clamp(0.0, 1.0) as CGFloat;
                () = msg![env; letter setAlpha:((0.58 + glow * 0.42) * (1.0 - 3.5 * progress).max(0.0))];
            }
        }
        if progress != last_knob_progress {
            last_knob_progress = progress;
            let mut knob_frame: CGRect = msg![env; knob frame];
            let travel = (track_width - thumb_width - thumb_margin * 2.0).max(0.0);
            knob_frame.origin.x = thumb_margin + travel * progress as CGFloat;
            () = msg![env; knob setFrame:knob_frame];
        }
        if clock_updated.elapsed() >= Duration::from_secs(1) {
            clock_updated = Instant::now();
            // Keep both clocks on the same timestamp while the lock screen is
            // modal; the outer picker event loop is paused until unlock.
            let text = ns_string::from_rust_string(env, lock_screen_time_string());
            () = msg![env; clock setText:text];
            if let Some(status_time_label) = status_time_label {
                () = msg![env; status_time_label setText:text];
            }
            release(env, text);
        }
    }
    {
        let host = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        host.lock_screen_unlocked = false;
        host.lock_slider_progress = 0.0;
        host.swipe_right = false;
        host.swipe_left = false;
    }
    animate_for(
        env,
        run_loop,
        delegate,
        Duration::from_millis(480),
        |env, t| {
            let p = ease_in_out_cubic(t) as CGFloat;
            let mut frame: CGRect = msg![env; lock frame];
            frame.origin.y = -size.height * p;
            () = msg![env; lock setFrame:frame];
        },
    );
    () = msg![env; lock setHidden:true];
    if let Some(bar) = status_bar {
        () = msg![env; bar setBackgroundColor:clear];
    }
    if let Some(grid) = grid {
        let active_container = grid.containers[grid.visible].view;
        () = msg![env; active_container setHidden:false];
    }
    () = msg![env; dock setHidden:false];
    for &dot in page_dots {
        () = msg![env; dot setHidden:false];
    }
}

fn make_lock_thumb_image(env: &mut Environment) -> id {
    let bytes: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/res/lock_thumb.png"));
    let image = Image::from_bytes(bytes).unwrap();
    let cg_image = cg_image::from_image(env, image);
    let ui_image: id = msg_class![env; UIImage imageWithCGImage:cg_image];
    release(env, cg_image);
    ui_image
}

/// Signed distance from a pixel centre to a rounded rectangle. Negative inside,
/// positive outside, in bitmap pixels.
#[allow(clippy::too_many_arguments)]
fn rounded_rect_distance(
    x: f32,
    y: f32,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    height: f32,
    radius: f32,
) -> f32 {
    let radius = radius.min(width * 0.5).min(height * 0.5).max(0.0);
    let half_width = width * 0.5 - radius;
    let half_height = height * 0.5 - radius;
    let qx = (x - origin_x - width * 0.5).abs() - half_width;
    let qy = (y - origin_y - height * 0.5).abs() - half_height;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - radius
}

/// Renders the lock screen's slider track: a dark glass capsule with a
/// brushed-metal rim, brightest along its top edge. The compositor can't draw
/// gradients or borders, so the whole shelf is baked into one bitmap.
fn make_lock_track_image(
    env: &mut Environment,
    width: CGFloat,
    height: CGFloat,
    corner: f32,
) -> id {
    let ui_scale = env.options.ui_scale.get().max(1) as f32;
    let pixel_width = ((width as f32 * ui_scale).round() as u32).max(1);
    let pixel_height = ((height as f32 * ui_scale).round() as u32).max(1);
    let radius = corner * ui_scale;
    let rim = (1.2 * ui_scale).max(1.0);
    let mut pixels = vec![0u8; (pixel_width * pixel_height * 4) as usize];
    for y in 0..pixel_height {
        let t = (y as f32 + 0.5) / pixel_height as f32;
        for x in 0..pixel_width {
            let distance = rounded_rect_distance(
                x as f32 + 0.5,
                y as f32 + 0.5,
                0.0,
                0.0,
                pixel_width as f32,
                pixel_height as f32,
                radius,
            );
            let coverage = (0.5 - distance).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            // Dark glass body, a touch lighter at the top where the light falls.
            let shade = 0.055 + 0.05 * (1.0 - t).powf(1.6);
            let (mut red, mut green, mut blue) = (shade * 0.94, shade * 0.96, shade);
            let mut alpha = 0.94;
            if distance > -rim {
                // Brushed metal: bright along the top edge, dim at the bottom.
                let light = 0.24 + 0.48 * (1.0 - t).powf(1.4);
                red = light;
                green = light;
                blue = light;
                alpha = 0.88;
            }
            let alpha = alpha * coverage;
            let offset = ((y * pixel_width + x) * 4) as usize;
            pixels[offset] = (red.clamp(0.0, 1.0) * alpha * 255.0).round() as u8;
            pixels[offset + 1] = (green.clamp(0.0, 1.0) * alpha * 255.0).round() as u8;
            pixels[offset + 2] = (blue.clamp(0.0, 1.0) * alpha * 255.0).round() as u8;
            pixels[offset + 3] = (alpha * 255.0).round() as u8;
        }
    }
    let image = Image::from_pixels(pixel_width, pixel_height, pixels);
    let cg_image = cg_image::from_image(env, image);
    let ui_image: id =
        msg_class![env; UIImage imageWithCGImage:cg_image scale:(ui_scale as CGFloat)];
    release(env, cg_image);
    ui_image
}

fn make_lock_arrow_image(env: &mut Environment) -> id {
    let bytes: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/res/lock_arrow.png"));
    let image = Image::from_bytes(bytes).unwrap();
    let cg_image = cg_image::from_image(env, image);
    let ui_image: id = msg_class![env; UIImage imageWithCGImage:cg_image];
    release(env, cg_image);
    ui_image
}

#[cfg(unix)]
fn lock_screen_calendar_parts() -> (i32, i32, i32, i32, i32, i32) {
    unsafe {
        let mut now: libc::time_t = 0;
        libc::time(&mut now);
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return (14, 50, 3, 0, 21, 2026);
        }
        (
            tm.tm_hour,
            tm.tm_min,
            tm.tm_wday,
            tm.tm_mon,
            tm.tm_mday,
            tm.tm_year + 1900,
        )
    }
}
#[cfg(not(unix))]
fn lock_screen_calendar_parts() -> (i32, i32, i32, i32, i32, i32) {
    (14, 50, 3, 0, 21, 2026)
}
fn lock_screen_time_string() -> String {
    let (hour, minute, ..) = lock_screen_calendar_parts();
    format!("{:02}:{:02}", hour, minute)
}
fn lock_screen_date_string() -> String {
    let (_, _, weekday, month, day, _) = lock_screen_calendar_parts();
    let weekdays = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let months = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    format!(
        "{}, {} {}",
        weekdays[weekday.clamp(0, 6) as usize],
        months[month.clamp(0, 11) as usize],
        day
    )
}

/// Builds a fake old-iOS status bar: signal bars, carrier, clock and battery.
/// Returns the bar itself, the clock label and the battery charge bar, which
/// the event loop updates.
fn make_status_bar(
    env: &mut Environment,
    delegate: id,
    width: CGFloat,
    height: CGFloat,
) -> (id, id, id) {
    let clear: id = msg_class![env; UIColor clearColor];
    let bar = new_view(env, rect(0.0, 0.0, width, height), clear);
    let white: id = msg_class![env; UIColor whiteColor];
    let shadow = ui_color(env, 0.0, 0.0, 0.0, 0.7);

    // Signal strength: four white bars of increasing height.
    let signal_width: CGFloat = 3.0;
    let signal_gap: CGFloat = 1.5;
    let signal_bottom = height - 4.0;
    for (idx, signal_height) in [4.0 as CGFloat, 6.0, 8.0, 10.0].iter().enumerate() {
        let signal = new_view(
            env,
            rect(
                5.0 + idx as CGFloat * (signal_width + signal_gap),
                signal_bottom - *signal_height,
                signal_width,
                *signal_height,
            ),
            white,
        );
        () = msg![env; bar addSubview:signal];
    }

    let carrier = new_label(
        env,
        rect(27.0, 1.0, width * 0.35, height - 2.0),
        "HyperHLE",
        12.0,
        true,
        white,
    );
    () = msg![env; carrier setShadowColor:shadow];
    () = msg![env; carrier setShadowOffset:(CGSize {
        width: 0.0,
        height: 1.0,
    })];
    () = msg![env; bar addSubview:carrier];

    let time = new_label(
        env,
        rect(0.0, 1.0, width, height - 2.0),
        &status_bar_time_string(),
        12.0,
        true,
        white,
    );
    () = msg![env; time setTextAlignment:UITextAlignmentCenter];
    () = msg![env; time setShadowColor:shadow];
    () = msg![env; time setShadowOffset:(CGSize {
        width: 0.0,
        height: 1.0,
    })];
    () = msg![env; bar addSubview:time];

    // Battery: a white rounded shell with a black inside and a charge bar.
    let battery = new_view(
        env,
        rect(width - BATTERY_RIGHT_INSET, 5.0, 24.0, 11.0),
        white,
    );
    let battery_layer: id = msg![env; battery layer];
    () = msg![env; battery_layer setCornerRadius:(2.5 as CGFloat)];
    () = msg![env; bar addSubview:battery];

    let black: id = msg_class![env; UIColor blackColor];
    let battery_inner = new_view(
        env,
        rect(width - BATTERY_RIGHT_INSET + 1.5, 6.5, 21.0, 8.0),
        black,
    );
    () = msg![env; bar addSubview:battery_inner];
    let charge = new_view(
        env,
        rect(
            width - BATTERY_CHARGE_LEFT,
            7.5,
            BATTERY_CHARGE_MAX_WIDTH,
            6.0,
        ),
        white,
    );
    () = msg![env; bar addSubview:charge];
    let nub = new_view(
        env,
        rect(width - BATTERY_RIGHT_INSET + 24.5, 8.5, 2.0, 4.0),
        white,
    );
    () = msg![env; bar addSubview:nub];
    access_prompt::add_status_target(env, delegate, bar, width);

    (bar, time, charge)
}

/// Left edge of the battery shell, measured from the right of the screen.
const BATTERY_RIGHT_INSET: CGFloat = 31.0;
/// Left edge of the charge bar, measured from the right of the screen.
const BATTERY_CHARGE_LEFT: CGFloat = 28.5;
/// Width of the charge bar when the battery is full.
const BATTERY_CHARGE_MAX_WIDTH: CGFloat = 15.0;

/// Updates the status bar's battery charge bar for the given percentage and
/// charging state, like the old iOS status bar: the fill grows with the level
/// and turns red when the battery is low.
fn update_battery_indicator(
    env: &mut Environment,
    charge_view: id,
    level: Option<(i32, crate::window::BatteryState)>,
) {
    let (percent, charging) = match level {
        Some((percent, state)) if percent >= 0 => {
            let charging = matches!(
                state,
                crate::window::BatteryState::Charging | crate::window::BatteryState::Full
            );
            (percent.clamp(0, 100) as CGFloat, charging)
        }
        // No battery information (a desktop, or SDL couldn't read the level):
        // show a full battery, as the picker always did before the level was
        // wired up. SDL reports -1 when the level is unknown.
        _ => (100.0, false),
    };
    let full: id = msg_class![env; UIColor whiteColor];
    let color: id = if charging {
        ui_color(env, 0.20, 0.85, 0.30, 1.0)
    } else if percent <= 20.0 {
        ui_color(env, 0.90, 0.15, 0.15, 1.0)
    } else {
        full
    };
    () = msg![env; charge_view setBackgroundColor:color];
    let width = if percent <= 0.0 {
        0.0
    } else {
        (BATTERY_CHARGE_MAX_WIDTH * percent / 100.0).max(1.5)
    };
    let frame: CGRect = msg![env; charge_view frame];
    () = msg![env; charge_view setFrame:(rect(
        frame.origin.x,
        7.5,
        width,
        6.0
    ))];
}

#[cfg(unix)]
fn status_bar_time_string() -> String {
    // SAFETY: `localtime_r` only writes into the provided `tm`.
    let tm = unsafe {
        let mut now: libc::time_t = 0;
        libc::time(&mut now);
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return "9:41".to_string();
        }
        tm
    };
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

#[cfg(not(unix))]
fn status_bar_time_string() -> String {
    "9:41".to_string()
}

/// Creates the page-dot row. The caller fills in the current page with
/// [update_page_dots].
fn make_page_dots(
    env: &mut Environment,
    main_view: id,
    screen_size: CGSize,
    page_count: usize,
) -> Vec<id> {
    let mut dots = Vec::with_capacity(page_count);
    // Old iOS only shows the indicator when there is more than one page.
    if page_count <= 1 {
        return dots;
    }
    let count = page_count as CGFloat;
    let total_width = PAGE_DOT_SIZE * count + PAGE_DOT_GAP * (count - 1.0);
    let first_x = (screen_size.width - total_width) / 2.0;
    let y = app_picker_dots_top(screen_size.height);
    let inactive = ui_color(env, 0.75, 0.75, 0.75, 0.45);
    for idx in 0..page_count {
        let dot = new_view(
            env,
            rect(
                first_x + idx as CGFloat * (PAGE_DOT_SIZE + PAGE_DOT_GAP),
                y,
                PAGE_DOT_SIZE,
                PAGE_DOT_SIZE,
            ),
            inactive,
        );
        let layer: id = msg![env; dot layer];
        () = msg![env; layer setCornerRadius:(PAGE_DOT_SIZE / 2.0)];
        () = msg![env; main_view addSubview:dot];
        dots.push(dot);
    }
    dots
}

/// Highlights the dot of the current page.
fn update_page_dots(env: &mut Environment, dots: &[id], current_page: usize) {
    let active: id = msg_class![env; UIColor whiteColor];
    let inactive = ui_color(env, 0.75, 0.75, 0.75, 0.45);
    for (idx, &dot) in dots.iter().enumerate() {
        let color = if idx == current_page {
            active
        } else {
            inactive
        };
        () = msg![env; dot setBackgroundColor:color];
    }
}

/// Re-creates the page dots after the number of pages changes.
fn rebuild_page_dots(
    env: &mut Environment,
    main_view: id,
    screen_size: CGSize,
    dots: &mut Vec<id>,
    page_count: usize,
) {
    for &dot in dots.iter() {
        () = msg![env; dot removeFromSuperview];
    }
    dots.clear();
    *dots = make_page_dots(env, main_view, screen_size, page_count);
}

/// Side length of a dock icon. The iOS 6 springboard uses 57pt icons
/// (measured on the reference screenshot: the Phone icon is 57pt wide,
/// starting 16pt from the left edge).
const DOCK_ICON_SIZE: CGFloat = 57.0;
/// Distance from the top edge of the dock area to the top of the icons.
/// The icons sit on the glass shelf, so their tops are the top of the
/// dock area: most of each icon protrudes above the shelf, exactly as
/// on iOS 6, where the shelf's top edge cuts across the lower third
/// of the icons.
const DOCK_ICON_TOP: CGFloat = 0.0;
/// Height of the glass shelf at the bottom of the dock area. On iOS 6
/// the shelf's top edge is 44pt from the bottom of the screen, 22pt
/// above the bottoms of the icons (so 22pt of each 57pt icon is inside
/// the shelf and 35pt protrudes above it).
const DOCK_GLASS_HEIGHT: CGFloat = 44.0;
const DOCK_LABEL_HEIGHT: CGFloat = 12.0;
const DOCK_LABEL_FONT_SIZE: CGFloat = 11.0;
/// Gap between the bottom of an icon and the top of its label. On iOS 6
/// the icon bottoms are 22pt from the bottom of the screen and the
/// labels start 16pt from the bottom, a 6pt gap; the reflection fills
/// that gap and continues behind the label.
const DOCK_LABEL_GAP: CGFloat = 6.0;
/// How much wider a dock label is than its icon (10pt on each side).
/// This is the same rule as the icon grid (`icon_size + icon_gap_x`,
/// where the gap is at most 20pt), so neighbouring labels tile without
/// overlapping and a long name truncates inside its own label instead
/// of spilling over the neighbouring label or off the screen edge.
const DOCK_LABEL_SIDE_EXTRA: CGFloat = 10.0;
/// Horizontal margin between the edge of the glass shelf and the
/// outermost dock icon (16pt in the iOS 6 springboard).
const DOCK_SIDE_MARGIN: CGFloat = 16.0;
/// Horizontal gap between dock icons. On the 320pt wide iPhone the
/// four 57pt icons with a 20pt gap fill the shelf exactly
/// (16 + 57 + 20 + 57 + 20 + 57 + 20 + 57 + 16 = 320). The gap is
/// fixed, not stretched to fill the screen: on a wider screen the
/// shelf stays 320pt wide and centred, with the icons clustered
/// in the middle, instead of being spread out to the edges.
const DOCK_ICON_GAP: CGFloat = 20.0;
/// Height of the reflection under an icon, as a fraction of the icon
/// size. On iOS 6 the reflection fills the 22pt of shelf below the 57pt
/// icon down to the bottom of the 79pt dock (`22.0 / 57.0`), so the
/// icon's glyph is mirrored in the glass behind its label.
const DOCK_REFLECTION_FRACTION: f32 = 22.0 / 57.0;
/// Fraction of the source icon's height that is foreshortened into the
/// [DOCK_REFLECTION_FRACTION] reflection on the tilted shelf, reaching
/// far enough up the icon to mirror the `+`, gear, and folder glyphs.
const DOCK_REFLECTION_SAMPLE_FRACTION: f32 = 0.56;
/// Peak opacity of the reflection below the icon; it fades to zero over
/// [DOCK_REFLECTION_FRACTION] of the icon's height.
const DOCK_REFLECTION_OPACITY: f32 = 0.68;
/// How much the reflection is weighted towards the icon's bright pixels. The
/// dock icons are mostly dark, and a straight mirror of them reads as a black
/// slab on the glass, so dark pixels are faded down (a floor of
/// `1.0 - DOCK_REFLECTION_CONTRAST`) while bright pixels are kept.
const DOCK_REFLECTION_CONTRAST: f32 = 0.40;
/// How far the reflected colour is lifted towards white so that the dark
/// grey dock icons (`0.25` luma) still read as a distinct glossy silver
/// reflection against the grey glass shelf.
const DOCK_REFLECTION_LIFT: f32 = 0.36;
/// Top horizontal inset (on each side) of the 3D perspective trapezoid
/// dock shelf on iOS 6 (10pt at the back/top edge, tapering out to 0pt
/// at the 4pt front bevel).
const DOCK_SHELF_TOP_INSET: f32 = 10.0;
/// Height of the vertical front bevel at the bottom of the iOS 6 dock
/// shelf (4pt at the bottom of the 44pt shelf).
const DOCK_SHELF_BEVEL_HEIGHT: f32 = 4.0;

/// Builds the old-iOS dock at the bottom of the home screen. The shortcuts
/// live outside the paged grid, so they stay in place while pages slide.
///
/// The dock is a full-width pane of translucent "glass" at the bottom of
/// the dock area, exactly like the iOS 6 springboard: a dark vertical
/// gradient, a bright lip along the top edge of the shelf with a hairline
/// shadow under it, and each icon mirrored and faded below itself so it
/// appears to stand on the glass. The icons themselves sit on the shelf,
/// protruding above it, so the wallpaper shows behind their upper parts.
fn make_dock(
    env: &mut Environment,
    delegate: id,
    main_view: id,
    screen_size: CGSize,
    recent_app: Option<(&str, id)>,
    localized: &mut LocalizedViews,
) -> id {
    let width = screen_size.width;
    let height = APP_PICKER_DOCK_HEIGHT;
    let top = screen_size.height - height;
    let clear: id = msg_class![env; UIColor clearColor];
    let dock = new_view(env, rect(0.0, top, width, height), clear);

    // The dock is a compact 320pt wide shelf centred on the screen,
    // exactly as on the 320pt wide iPhone: four 57pt icons with a
    // fixed 20pt gap and a 16pt margin inside the shelf. It is not
    // stretched to fill a wider screen.
    let count: CGFloat = 4.0;
    let gap = DOCK_ICON_GAP;
    let row_width = DOCK_ICON_SIZE * count + gap * (count - 1.0);
    let shelf_width = row_width + DOCK_SIDE_MARGIN * 2.0;
    let shelf_x = ((width - shelf_width) / 2.0).max(0.0);
    let first_x = shelf_x + DOCK_SIDE_MARGIN;

    // The Core Animation compositor can't draw gradients, so the glass shelf
    // is pre-rendered into a bitmap and stretched across the bottom of the
    // dock area. The area above the shelf stays transparent, so the icons
    // protruding above it show the wallpaper behind them, as on iOS 6.
    let glass_image = make_dock_glass_image(env, shelf_width, DOCK_GLASS_HEIGHT);
    let glass_view: id = msg_class![env; UIImageView alloc];
    let glass_view: id = msg![env; glass_view initWithFrame:(rect(
        shelf_x,
        height - DOCK_GLASS_HEIGHT,
        shelf_width,
        DOCK_GLASS_HEIGHT
    ))];
    () = msg![env; glass_view setImage:glass_image];
    () = msg![env; glass_view setUserInteractionEnabled:false];
    let glass_layer: id = msg![env; glass_view layer];
    let resize_gravity = ns_string::get_static_str(env, "resize");
    () = msg![env; glass_layer setContentsGravity:resize_gravity];
    () = msg![env; dock addSubview:glass_view];

    let plus_image = make_icon_from_text(env, "+", 50.0, -6.0, (0.25, 0.25, 0.25, 1.0));
    let settings_image = make_settings_app_icon(env);
    let recent_placeholder = make_icon_from_text(env, "▶", 34.0, 0.0, (0.25, 0.25, 0.25, 1.0));
    let browse_image = make_browse_app_icon(env);
    let step = DOCK_ICON_SIZE + gap;
    let add_label = make_dock_item(env, delegate, dock, first_x, plus_image, "", "addIpa", true);
    localized.bind_label(add_label, Text::AddIpa);
    let settings_label = make_dock_item(
        env,
        delegate,
        dock,
        first_x + step,
        settings_image,
        "",
        "settingsShow",
        true,
    );
    localized.bind_label(settings_label, Text::Settings);
    let (recent_label, recent_image) = recent_app
        .map(|(name, image)| (name, image))
        .unwrap_or(("", recent_placeholder));
    // The recent-app shortcut is not a dock app of its own: on iOS 6 a
    // dock icon's reflection is the springboard's mirror of a system
    // dock icon, and mirroring a photographic app icon here only
    // produced a bright, broken smear behind its label. It gets no
    // reflection.
    let recent_label = make_dock_item(
        env,
        delegate,
        dock,
        first_x + step * 3.0,
        recent_image,
        recent_label,
        "openRecentApp",
        false,
    );
    if recent_app.is_none() {
        localized.bind_label(recent_label, Text::RecentApp);
    }
    let browse_label = make_dock_item(
        env,
        delegate,
        dock,
        first_x + step * 2.0,
        browse_image,
        "",
        "addIpa",
        true,
    );
    localized.bind_label(browse_label, Text::Browse);
    () = msg![env; main_view addSubview:dock];
    dock
}

/// Adds one icon + label shortcut to the dock, with a mirrored reflection
/// below the icon when `reflect` is set.
fn make_dock_item(
    env: &mut Environment,
    delegate: id,
    dock: id,
    x: CGFloat,
    image: id,
    label_text: &str,
    action: &str,
    reflect: bool,
) -> id {
    // The reflection goes in first so that the icon is composited over the
    // top edge of it, like a real reflection in a glass shelf.
    let reflection_image = if reflect {
        make_dock_reflection_image(env, image)
    } else {
        nil
    };
    if reflection_image != nil {
        let reflection_height = DOCK_ICON_SIZE * DOCK_REFLECTION_FRACTION as CGFloat;
        let reflection_view: id = msg_class![env; UIImageView alloc];
        let reflection_view: id = msg![env; reflection_view initWithFrame:(rect(
            x,
            DOCK_ICON_TOP + DOCK_ICON_SIZE,
            DOCK_ICON_SIZE,
            reflection_height
        ))];
        () = msg![env; reflection_view setImage:reflection_image];
        () = msg![env; reflection_view setUserInteractionEnabled:false];
        let reflection_layer: id = msg![env; reflection_view layer];
        let gravity = ns_string::get_static_str(env, "resize");
        () = msg![env; reflection_layer setContentsGravity:gravity];
        () = msg![env; dock addSubview:reflection_view];
    }

    let icon_button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; icon_button setFrame:(rect(
        x,
        DOCK_ICON_TOP,
        DOCK_ICON_SIZE,
        DOCK_ICON_SIZE
    ))];
    () = msg![env; icon_button setImage:image forState:UIControlStateNormal];
    let image_view: id = msg![env; icon_button imageView];
    () = msg![env; image_view setFrame:(rect(0.0, 0.0, DOCK_ICON_SIZE, DOCK_ICON_SIZE))];
    let layer: id = msg![env; image_view layer];
    let gravity = ns_string::get_static_str(env, "resizeAspect");
    () = msg![env; layer setContentsGravity:gravity];
    let selector = env.objc.lookup_selector_or_register(action, &mut env.mem);
    () = msg![env; icon_button addTarget:delegate
                                  action:selector
                        forControlEvents:UIControlEventTouchUpInside];
    () = msg![env; dock addSubview:icon_button];

    // The label is only a little wider than the icon (see
    // `DOCK_LABEL_SIDE_EXTRA`), so even the rightmost label stays on
    // screen and a long name truncates inside its own label.
    let label_width = DOCK_ICON_SIZE + DOCK_LABEL_SIDE_EXTRA * 2.0;
    let label_font: id = msg_class![env; UIFont boldSystemFontOfSize:DOCK_LABEL_FONT_SIZE];
    let truncated_label = truncate_label_text(env, label_text, label_font, label_width);
    let white: id = msg_class![env; UIColor whiteColor];
    let label = new_label(
        env,
        rect(
            x - (label_width - DOCK_ICON_SIZE) / 2.0,
            DOCK_ICON_TOP + DOCK_ICON_SIZE + DOCK_LABEL_GAP,
            label_width,
            DOCK_LABEL_HEIGHT,
        ),
        &truncated_label,
        DOCK_LABEL_FONT_SIZE,
        true,
        white,
    );
    () = msg![env; label setTextAlignment:UITextAlignmentCenter];
    let shadow = ui_color(env, 0.0, 0.0, 0.0, 0.8);
    () = msg![env; label setShadowColor:shadow];
    () = msg![env; label setShadowOffset:(CGSize {
        width: 0.0,
        height: 1.0,
    })];
    () = msg![env; dock addSubview:label];
    label
}

/// Renders a smooth vertical gradient into a `UIImage`, given colour stops as
/// `(position, (r, g, b, a))` pairs with straight (non-premultiplied)
/// colours, ordered by ascending position.
///
/// The Core Animation compositor can't draw gradients, and stacking dozens of
/// translucent strips (as the lock screen used to) bands visibly, so panels
/// like the lock screen's glass are baked into one bitmap instead.
fn make_vertical_gradient_image(
    env: &mut Environment,
    width: CGFloat,
    height: CGFloat,
    stops: &[(f32, (f32, f32, f32, f32))],
) -> id {
    if stops.is_empty() {
        return nil;
    }
    let ui_scale = env.options.ui_scale.get().max(1) as f32;
    let pixel_width = ((width as f32 * ui_scale).round() as u32).max(1);
    let pixel_height = ((height as f32 * ui_scale).round() as u32).max(1);
    let last_stop = stops.len() - 1;

    let mut pixels = vec![0u8; (pixel_width * pixel_height * 4) as usize];
    for y in 0..pixel_height {
        let t = y as f32 / (pixel_height.saturating_sub(1).max(1)) as f32;
        let (r, g, b, a) = if last_stop == 0 {
            stops[0].1
        } else {
            let mut lo = 0;
            while lo < last_stop && stops[lo + 1].0 < t {
                lo += 1;
            }
            let hi = (lo + 1).min(last_stop);
            let (p0, c0) = stops[lo];
            let (p1, c1) = stops[hi];
            let span = (p1 - p0).max(f32::EPSILON);
            let f = ((t - p0) / span).clamp(0.0, 1.0);
            (
                c0.0 + (c1.0 - c0.0) * f,
                c0.1 + (c1.1 - c0.1) * f,
                c0.2 + (c1.2 - c0.2) * f,
                c0.3 + (c1.3 - c0.3) * f,
            )
        };
        // The compositor blends premultiplied textures.
        let (pr, pg, pb) = (r * a, g * a, b * a);
        let bytes = [
            (pr.clamp(0.0, 1.0) * 255.0).round() as u8,
            (pg.clamp(0.0, 1.0) * 255.0).round() as u8,
            (pb.clamp(0.0, 1.0) * 255.0).round() as u8,
            (a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
        for x in 0..pixel_width {
            let i = ((y * pixel_width + x) * 4) as usize;
            pixels[i..i + 4].copy_from_slice(&bytes);
        }
    }

    let image = Image::from_pixels(pixel_width, pixel_height, pixels);
    let cg_image = cg_image::from_image(env, image);
    let ui_image: id =
        msg_class![env; UIImage imageWithCGImage:cg_image scale:(ui_scale as CGFloat)];
    release(env, cg_image);
    ui_image
}

/// Renders the iOS 6 dock's 3D perspective trapezoid "glass" shelf into a
/// bitmap.
///
/// On iOS 6 (`SBDockView`), the dock is not a flat full-width bar: the top
/// 40pt surface is a perspective trapezoid whose left and right edges are
/// inset by 10pt at the back/top edge and slope outward to full width at
/// the front, with a 1pt silver-white border along the top and both
/// slanted sides, a horizontal radial spotlight, a diagonal specular gloss
/// split across the pane, and a 4pt vertical front bevel along the bottom.
/// All colours are premultiplied, matching the compositor's blending.
fn make_dock_glass_image(env: &mut Environment, width: CGFloat, height: CGFloat) -> id {
    let ui_scale = env.options.ui_scale.get().max(1) as f32;
    let pixel_width = ((width as f32 * ui_scale).round() as u32).max(1);
    let pixel_height = ((height as f32 * ui_scale).round() as u32).max(1);
    let width_points = (width as f32).max(1.0);
    let height_points = (height as f32).max(1.0);
    let bevel_top = (height_points - DOCK_SHELF_BEVEL_HEIGHT).max(1.0);
    let half_width = (width_points * 0.5).max(1.0);

    let mut pixels = vec![0u8; (pixel_width * pixel_height * 4) as usize];
    for y in 0..pixel_height {
        let y_points = (y as f32 + 0.5) / ui_scale;
        for x in 0..pixel_width {
            let x_points = (x as f32 + 0.5) / ui_scale;
            // Normalized distance from the horizontal centre of the shelf
            // (`0.0` in the middle, `1.0` at the left/right edges).
            let u = ((x_points - half_width).abs() / half_width).clamp(0.0, 1.0);
            let spot = (1.0 - u).powf(1.15);

            let (r, g, b, a) = if y_points < bevel_top {
                // Upper slanted trapezoid surface (`0..40pt`): the side
                // edges taper inward by `DOCK_SHELF_TOP_INSET` (10pt) at
                // `y = 0` and reach full width at `y = bevel_top`.
                let t_face = (y_points / bevel_top).clamp(0.0, 1.0);
                let inset = DOCK_SHELF_TOP_INSET * (1.0 - t_face);
                let dist_side = (x_points - inset).min(width_points - inset - x_points);
                if dist_side < -0.5 / ui_scale {
                    continue;
                }
                let edge_cov = ((dist_side + 0.5 / ui_scale) * ui_scale).clamp(0.0, 1.0);

                let base_alpha = 0.62 + 0.08 * t_face;
                let lum_below = 0.20 + 0.25 * spot;

                // Diagonal specular gloss line running from the bottom-left
                // of the upper face through `(width / 2, 21.3pt)` to the
                // top-right, dividing the brighter frosted upper-left pane
                // from the shaded lower-right pane.
                let gloss_y = 21.3 - 0.147 * (x_points - half_width);
                let gloss_mask = ((gloss_y - y_points + 0.4) / 0.8).clamp(0.0, 1.0);
                let gloss_boost = gloss_mask * (0.04 + 0.10 * spot);

                let lum = lum_below + gloss_boost;
                let mut r = lum * 0.98;
                let mut g = lum;
                let mut b = lum * 1.02;
                let mut a = base_alpha;

                // Crisp 1pt silver-white border along the back (top) edge
                // and down both slanted side edges of the trapezoid.
                let top_border = (1.0 - y_points / 1.1).clamp(0.0, 1.0);
                let side_border = (1.0 - dist_side.max(0.0) / 1.1).clamp(0.0, 1.0);
                let border = top_border.max(side_border);
                if border > 0.0 {
                    let b_alpha = border * (0.22 + 0.22 * spot);
                    r = r * (1.0 - b_alpha) + b_alpha;
                    g = g * (1.0 - b_alpha) + b_alpha;
                    b = b * (1.0 - b_alpha) + b_alpha;
                    a += b_alpha * (1.0 - a);
                }

                (r, g, b, a * edge_cov)
            } else {
                // 4pt vertical front bevel at the bottom of the shelf
                // (`40..44pt`), spanning the full width.
                let bevel_y = y_points - bevel_top;
                let mut lum = 0.30 + 0.32 * spot;
                if bevel_y < 0.8 {
                    lum += 0.05 * (1.0 - bevel_y / 0.8);
                } else if bevel_y > DOCK_SHELF_BEVEL_HEIGHT - 0.8 {
                    lum += 0.06 * ((bevel_y - (DOCK_SHELF_BEVEL_HEIGHT - 0.8)) / 0.8);
                }
                (lum * 0.98, lum, lum * 1.01, 0.72)
            };

            // Premultiply RGB by alpha for the compositor.
            let i = ((y * pixel_width + x) * 4) as usize;
            let a_clamped = a.clamp(0.0, 1.0);
            pixels[i] = ((r.clamp(0.0, 1.0) * a_clamped) * 255.0).round() as u8;
            pixels[i + 1] = ((g.clamp(0.0, 1.0) * a_clamped) * 255.0).round() as u8;
            pixels[i + 2] = ((b.clamp(0.0, 1.0) * a_clamped) * 255.0).round() as u8;
            pixels[i + 3] = (a_clamped * 255.0).round() as u8;
        }
    }

    let image = Image::from_pixels(pixel_width, pixel_height, pixels);
    let cg_image = cg_image::from_image(env, image);
    let ui_image: id = msg_class![env; UIImage imageWithCGImage:cg_image scale:(ui_scale as CGFloat)];
    release(env, cg_image);
    ui_image
}

/// Builds the faded, mirrored copy of a dock icon that sits under it, like
/// the reflection the classic iOS dock gave its icons in the glass.
///
/// The compositor has no layer masking, so the fade is baked into the pixels:
/// only the bottom part of the icon is mirrored and its alpha (including the
/// premultiplied colour channels) is ramped down towards the bottom edge.
fn make_dock_reflection_image(env: &mut Environment, icon: id) -> id {
    if icon == nil {
        return nil;
    }
    let cg_image_ref: cg_image::CGImageRef = msg![env; icon CGImage];
    if cg_image_ref.is_null() {
        return nil;
    }
    let (source_pixels, (width, height)) = {
        let image = cg_image::borrow_image(&env.objc, cg_image_ref);
        (image.pixels().to_vec(), image.dimensions())
    };
    if width == 0 || height == 0 {
        return nil;
    }

    let reflection_height =
        ((height as f32 * DOCK_REFLECTION_FRACTION).round() as u32).clamp(1, height);
    let sample_span = (height as f32 * DOCK_REFLECTION_SAMPLE_FRACTION).max(1.0);
    let mut pixels = vec![0u8; (width * reflection_height * 4) as usize];
    for y in 0..reflection_height {
        let t = y as f32 / reflection_height as f32;
        // Row 0 of the reflection mirrors the bottom row of the icon,
        // foreshortening the bottom `DOCK_REFLECTION_SAMPLE_FRACTION` of
        // the icon into the 22pt reflection on the tilted shelf.
        let source_offset = ((t * sample_span).round() as u32).min(height - 1);
        let source_y = height - 1 - source_offset;
        // A thin contact shadow along the very top of the reflection (`t < 0.06`)
        // separates the bottom edge of the icon from its reflection in the
        // glass shelf, as on iOS 6.
        let contact = (t / 0.06).clamp(0.35, 1.0);
        let fade = DOCK_REFLECTION_OPACITY * (1.0 - t).powf(1.15) * contact;
        let ghost_floor = 1.0 - DOCK_REFLECTION_CONTRAST;
        for x in 0..width {
            let src = ((source_y * width + x) * 4) as usize;
            let dst = ((y * width + x) * 4) as usize;
            // Source pixels are premultiplied, so undo that to get the colours
            // the icon actually shows.
            let source_alpha = source_pixels[src + 3] as f32 / 255.0;
            if source_alpha <= 0.0 {
                continue;
            }
            let mut lift = [0.0f32; 3];
            let mut luma = 0.0f32;
            for channel in 0..3 {
                let straight =
                    (source_pixels[src + channel] as f32 / 255.0 / source_alpha).min(1.0);
                luma += straight * [0.299, 0.587, 0.114][channel];
                lift[channel] = straight + (1.0 - straight) * DOCK_REFLECTION_LIFT;
            }
            // Dark pixels (the icon's body) fade out, bright ones (glyphs and
            // the gloss) are mirrored, like a real reflection in glass.
            let ghost = ghost_floor + DOCK_REFLECTION_CONTRAST * luma;
            let alpha = source_alpha * fade * ghost;
            for channel in 0..3 {
                pixels[dst + channel] = (lift[channel] * alpha * 255.0).round().min(255.0) as u8;
            }
            pixels[dst + 3] = (alpha * 255.0).round().min(255.0) as u8;
        }
    }

    let image = Image::from_pixels(width, reflection_height, pixels);
    let cg_image = cg_image::from_image(env, image);
    let scale: CGFloat = msg![env; icon scale];
    let ui_image: id = msg_class![env; UIImage imageWithCGImage:cg_image scale:scale];
    release(env, cg_image);
    ui_image
}

/// Helper to build a `CGRect` from its components.
fn rect(x: CGFloat, y: CGFloat, width: CGFloat, height: CGFloat) -> CGRect {
    CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width, height },
    }
}

fn ui_color(env: &mut Environment, r: CGFloat, g: CGFloat, b: CGFloat, a: CGFloat) -> id {
    let color: id = msg_class![env; UIColor colorWithRed:r green:g blue:b alpha:a];
    color
}

/// Creates a plain `UIView` with the given frame and background colour.
fn new_view(env: &mut Environment, frame: CGRect, bg: id) -> id {
    let view: id = msg_class![env; UIView alloc];
    let view: id = msg![env; view initWithFrame:frame];
    () = msg![env; view setBackgroundColor:bg];
    view
}

/// Creates a transparent `UILabel` with the given text and style.
fn new_label(
    env: &mut Environment,
    frame: CGRect,
    text: &str,
    font_size: CGFloat,
    bold: bool,
    text_color: id,
) -> id {
    let label: id = msg_class![env; UILabel alloc];
    let label: id = msg![env; label initWithFrame:frame];
    let ns_text = ns_string::from_rust_string(env, text.to_string());
    () = msg![env; label setText:ns_text];
    let font: id = if bold {
        msg_class![env; UIFont boldSystemFontOfSize:font_size]
    } else {
        msg_class![env; UIFont systemFontOfSize:font_size]
    };
    () = msg![env; label setFont:font];
    () = msg![env; label setTextColor:text_color];
    let clear: id = msg_class![env; UIColor clearColor];
    () = msg![env; label setBackgroundColor:clear];
    label
}

fn new_setting_description_label(
    env: &mut Environment,
    frame: CGRect,
    text: &str,
    text_color: id,
) -> id {
    // UILabel has no attributed text, so a description with "Pros:", "Cons:"
    // or "Conflicts with:" lines becomes a container of one label per line,
    // each tinted green, red or brown.
    if text.contains("\nPros:") {
        let container: id = msg_class![env; UIView alloc];
        let container: id = msg![env; container initWithFrame:frame];
        let mut y = 0.0;
        for line in text.lines() {
            let color = if line.starts_with("Pros:") {
                ui_color(env, 0.0, 0.5, 0.1, 1.0)
            } else if line.starts_with("Cons:") {
                ui_color(env, 0.75, 0.1, 0.1, 1.0)
            } else if line.starts_with("Conflicts with:") {
                ui_color(env, 0.55, 0.33, 0.1, 1.0)
            } else {
                text_color
            };
            let height = settings_text_height(
                env,
                line,
                SETTINGS_DESCRIPTION_FONT_SIZE,
                frame.size.width,
            );
            let label = new_setting_description_label(
                env,
                rect(0.0, y, frame.size.width, height),
                line,
                color,
            );
            () = msg![env; container addSubview:label];
            y += height;
        }
        return container;
    }
    let label = new_label(
        env,
        frame,
        text,
        SETTINGS_DESCRIPTION_FONT_SIZE,
        false,
        text_color,
    );
    () = msg![env; label setTextAlignment:UITextAlignmentLeft];
    () = msg![env; label setLineBreakMode:UILineBreakModeWordWrap];
    () = msg![env; label setNumberOfLines:0];
    label
}

/// Truncates `text` with a trailing horizontal ellipsis (`…`) when its
/// rendered width in `font` exceeds `max_width`, matching the single-line
/// tail truncation used on the iOS 6 SpringBoard for long app names.
fn truncate_label_text(env: &mut Environment, text: &str, font: id, max_width: CGFloat) -> String {
    if max_width <= 0.0 || text.chars().count() <= 1 {
        return text.to_string();
    }
    let full_ns = ns_string::from_rust_string(env, text.to_string());
    let full_size: CGSize = msg![env; full_ns sizeWithFont:font];
    release(env, full_ns);
    if full_size.width <= max_width {
        return text.to_string();
    }
    let mut best = String::new();
    let mut prefix = String::new();
    for ch in text.chars() {
        prefix.push(ch);
        let candidate = format!("{}…", prefix);
        let cand_ns = ns_string::from_rust_string(env, candidate.clone());
        let cand_size: CGSize = msg![env; cand_ns sizeWithFont:font];
        release(env, cand_ns);
        if cand_size.width > max_width {
            break;
        }
        best = candidate;
    }
    if best.is_empty() {
        text.to_string()
    } else {
        best
    }
}

fn set_view_x(env: &mut Environment, view: id, x: CGFloat) {
    let mut frame: CGRect = msg![env; view frame];
    frame.origin.x = x;
    () = msg![env; view setFrame:frame];
}

fn new_setting_title_label(
    env: &mut Environment,
    frame: CGRect,
    text: &str,
    font_size: CGFloat,
    text_color: id,
) -> id {
    let label = new_label(env, frame, text, font_size, false, text_color);
    () = msg![env; label setTextAlignment:UITextAlignmentLeft];
    () = msg![env; label setLineBreakMode:UILineBreakModeWordWrap];
    () = msg![env; label setNumberOfLines:0];
    label
}

fn lerp_f(a: CGFloat, b: CGFloat, t: CGFloat) -> CGFloat {
    a + (b - a) * t
}

fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

fn ease_in_out_cubic(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Duration of the iOS 4-style radial icon fly-in when the picker opens.
const HOME_UNLOCK_DURATION: Duration = Duration::from_millis(600);
/// Initial scale of each icon and label at the start of the unlock fly-in.
const HOME_UNLOCK_START_SCALE: CGFloat = 1.65;
/// Fraction of the unlock duration by which the outermost corner icons are
/// staggered behind the innermost icons.
const HOME_UNLOCK_MAX_STAGGER: f64 = 0.22;
/// Base off-screen push distance as a fraction of the longer screen dimension,
/// ensuring even the innermost cells start outside the screen bounds.
const HOME_UNLOCK_BASE_PUSH_FACTOR: CGFloat = 0.55;
/// Extra radial distance multiplier applied to each cell's offset from the
/// grid center so outer rows/columns stay separated from inner ones in flight.
const HOME_UNLOCK_RADIAL_MULT: CGFloat = 1.85;
/// Duration of the page slide after a swipe or arrow-key press.
const PAGE_SLIDE_DURATION: Duration = Duration::from_millis(320);
/// Duration of the "app icon zooms to the middle, screen fades to black"
/// animation played when an app is picked.
/// Duration of the icon's move to the middle of the screen.
const APP_LAUNCH_MOVE_DURATION: Duration = Duration::from_millis(600);
/// How long the icon rests in the middle before it dissolves.
const APP_LAUNCH_CENTER_HOLD_DURATION: Duration = Duration::from_millis(400);
/// Duration of the dissolve of the icon into the black screen.
const APP_LAUNCH_DISSOLVE_DURATION: Duration = Duration::from_millis(500);
/// How long the black screen stays up before the app takes over.
const APP_LAUNCH_BLACK_HOLD_DURATION: Duration = Duration::from_millis(250);
/// Side length of the app icon at the centre of the launch animation.
const APP_LAUNCH_ICON_SIZE: CGFloat = 120.0;
/// How long an app icon must be held down before its delete dialog opens.
const APP_LONG_PRESS_DURATION: Duration = Duration::from_millis(500);

/// Runs the main run loop for `duration`, calling `step` with the linear
/// progress (0.0 to 1.0) before every iteration. Taps delivered while the
/// animation runs are dropped, because they would land on moving views.
fn animate_for(
    env: &mut Environment,
    run_loop: id,
    delegate: id,
    duration: Duration,
    mut step: impl FnMut(&mut Environment, f64),
) {
    let start = Instant::now();
    loop {
        let t = (start.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0);
        step(env, t);
        run_run_loop_single_iteration(env, run_loop);
        let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        host_obj.icon_tapped = nil;
        host_obj.icon_touch_down = nil;
        if t >= 1.0 {
            break;
        }
    }
}

/// Precomputed trajectory of one icon-grid cell for the iOS 4-style home
/// screen unlock animation.
#[derive(Clone, Copy, Debug)]
struct UnlockCellTarget {
    /// Initial X displacement (off-screen) relative to the resting slot.
    start_dx: CGFloat,
    /// Initial Y displacement (off-screen) relative to the resting slot.
    start_dy: CGFloat,
    /// Resting vertical distance from the icon center to its label center,
    /// so the label stays attached below the scaled icon during flight.
    label_offset_y: CGFloat,
    /// Normalized radial distance from the grid center (`0.0..=1.0`), used
    /// to stagger outer icons slightly behind inner ones.
    norm_dist: f64,
}

fn compute_unlock_cell_targets(
    icon_centers: &[CGPoint],
    label_offsets_y: &[CGFloat],
    screen_size: CGSize,
) -> Vec<UnlockCellTarget> {
    if icon_centers.is_empty() {
        return Vec::new();
    }
    let mut min_x = icon_centers[0].x;
    let mut max_x = icon_centers[0].x;
    let mut min_y = icon_centers[0].y;
    let mut max_y = icon_centers[0].y;
    for c in icon_centers {
        min_x = min_x.min(c.x);
        max_x = max_x.max(c.x);
        min_y = min_y.min(c.y);
        max_y = max_y.max(c.y);
    }
    let grid_center = CGPoint {
        x: (min_x + max_x) / 2.0,
        y: (min_y + max_y) / 2.0,
    };

    let mut max_dist: CGFloat = 0.0;
    let mut raw: Vec<(CGFloat, CGFloat, CGFloat)> = Vec::with_capacity(icon_centers.len());
    for c in icon_centers {
        let vx = c.x - grid_center.x;
        let vy = c.y - grid_center.y;
        let dist = (vx * vx + vy * vy).sqrt();
        max_dist = max_dist.max(dist);
        raw.push((vx, vy, dist));
    }

    let base_push = screen_size.width.max(screen_size.height) * HOME_UNLOCK_BASE_PUSH_FACTOR;
    raw.into_iter()
        .zip(label_offsets_y.iter().copied())
        .map(|((vx, vy, dist), label_offset_y)| {
            let (ux, uy) = if dist > 1e-3 {
                (vx / dist, vy / dist)
            } else {
                (0.0, -1.0)
            };
            let start_dx = ux * base_push + vx * HOME_UNLOCK_RADIAL_MULT;
            let start_dy = uy * base_push + vy * HOME_UNLOCK_RADIAL_MULT;
            let norm_dist = if max_dist > 1e-3 {
                (dist / max_dist) as f64
            } else {
                0.0
            };
            UnlockCellTarget {
                start_dx,
                start_dy,
                label_offset_y,
                norm_dist,
            }
        })
        .collect()
}

/// Returns `(dx, dy, label_dy, scale, alpha)` for `target` at global
/// animation progress `t` (`0.0..=1.0`).
fn unlock_cell_state_at(
    target: &UnlockCellTarget,
    t: f64,
) -> (CGFloat, CGFloat, CGFloat, CGFloat, CGFloat) {
    let t = t.clamp(0.0, 1.0);
    let delay = target.norm_dist * HOME_UNLOCK_MAX_STAGGER;
    let span = (1.0 - HOME_UNLOCK_MAX_STAGGER).max(1e-6);
    let local_t = ((t - delay) / span).clamp(0.0, 1.0);
    let p = ease_out_cubic(local_t) as CGFloat;
    let rem = 1.0 - p;
    let dx = target.start_dx * rem;
    let dy = target.start_dy * rem;
    let scale = lerp_f(HOME_UNLOCK_START_SCALE, 1.0, p);
    let label_dy = dy + target.label_offset_y * (scale - 1.0);
    let alpha = (local_t * 2.0).min(1.0) as CGFloat;
    (dx, dy, label_dy, scale, alpha)
}

fn apply_unlock_step(
    env: &mut Environment,
    cells: &[(id, id)],
    targets: &[UnlockCellTarget],
    wallpaper: Option<id>,
    chrome_views: &[id],
    t: f64,
) {
    let chrome_alpha = ease_out_cubic(t.clamp(0.0, 1.0)) as CGFloat;
    if let Some(wallpaper) = wallpaper {
        () = msg![env; wallpaper setAlpha:chrome_alpha];
    }
    for &view in chrome_views {
        () = msg![env; view setAlpha:chrome_alpha];
    }

    for (&(icon_button, label), target) in cells.iter().zip(targets.iter()) {
        let (dx, dy, label_dy, scale, alpha) = unlock_cell_state_at(target, t);
        let icon_transform = CGAffineTransform::make_scale(scale, scale)
            .concat(CGAffineTransform::make_translation(dx, dy));
        let label_transform = CGAffineTransform::make_scale(scale, scale)
            .concat(CGAffineTransform::make_translation(dx, label_dy));
        () = msg![env; icon_button setTransform:icon_transform];
        () = msg![env; icon_button setAlpha:alpha];
        () = msg![env; label setTransform:label_transform];
        () = msg![env; label setAlpha:alpha];
    }
}

/// Plays the iOS 4-style home screen unlock animation when the picker opens:
/// app icons and their labels fly in radially from outside the screen into
/// their grid slots, with inner icons leading and outer corners settling
/// right after.
#[allow(clippy::too_many_arguments)]
fn play_home_screen_unlock_animation(
    env: &mut Environment,
    run_loop: id,
    delegate: id,
    grid: &IconGridStuff,
    screen_size: CGSize,
    wallpaper: Option<id>,
    chrome_views: &[id],
) {
    let cells = grid.containers[grid.visible].cells.clone();
    let mut icon_centers = Vec::with_capacity(cells.len());
    let mut label_offsets_y = Vec::with_capacity(cells.len());
    for &(icon_button, label) in &cells {
        let icon_frame: CGRect = msg![env; icon_button frame];
        let label_frame: CGRect = msg![env; label frame];
        let icon_center = CGPoint {
            x: icon_frame.origin.x + icon_frame.size.width / 2.0,
            y: icon_frame.origin.y + icon_frame.size.height / 2.0,
        };
        let label_center_y = label_frame.origin.y + label_frame.size.height / 2.0;
        icon_centers.push(icon_center);
        label_offsets_y.push(label_center_y - icon_center.y);
    }
    let targets = compute_unlock_cell_targets(&icon_centers, &label_offsets_y, screen_size);

    // Render the initial off-screen state once before starting the timer so
    // first-frame texture creation doesn't eat into the animation duration.
    apply_unlock_step(env, &cells, &targets, wallpaper, chrome_views, 0.0);
    run_run_loop_single_iteration(env, run_loop);
    {
        let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        host_obj.icon_tapped = nil;
        host_obj.icon_touch_down = nil;
    }

    animate_for(env, run_loop, delegate, HOME_UNLOCK_DURATION, |env, t| {
        apply_unlock_step(env, &cells, &targets, wallpaper, chrome_views, t);
    });

    if let Some(wallpaper) = wallpaper {
        () = msg![env; wallpaper setAlpha:(1.0 as CGFloat)];
    }
    for &view in chrome_views {
        () = msg![env; view setAlpha:(1.0 as CGFloat)];
    }
    for &(icon_button, label) in &cells {
        () = msg![env; icon_button setTransform:CGAffineTransformIdentity];
        () = msg![env; icon_button setAlpha:(1.0 as CGFloat)];
        () = msg![env; label setTransform:CGAffineTransformIdentity];
        () = msg![env; label setAlpha:(1.0 as CGFloat)];
    }
}

/// Plays the iOS-style launch animation: the tapped icon travels to the middle
/// of the screen while the screen fades to black. The app then starts on top.
fn play_app_launch_animation(
    env: &mut Environment,
    run_loop: id,
    delegate: id,
    main_view: id,
    screen_size: CGSize,
    icon_frame: CGRect,
    icon: id,
) {
    let black: id = msg_class![env; UIColor blackColor];
    let overlay = new_view(
        env,
        rect(0.0, 0.0, screen_size.width, screen_size.height),
        black,
    );
    () = msg![env; overlay setAlpha:(0.0 as CGFloat)];
    () = msg![env; main_view addSubview:overlay];

    let icon_view: id = msg_class![env; UIImageView alloc];
    let icon_view: id = msg![env; icon_view initWithImage:icon];
    () = msg![env; icon_view setFrame:icon_frame];
    () = msg![env; main_view addSubview:icon_view];

    let target_x = (screen_size.width - APP_LAUNCH_ICON_SIZE) / 2.0;
    let target_y = (screen_size.height - APP_LAUNCH_ICON_SIZE) / 2.0;
    // 1. The icon travels to the middle of the screen and grows.
    animate_for(
        env,
        run_loop,
        delegate,
        APP_LAUNCH_MOVE_DURATION,
        |env, t| {
            let p = ease_in_out_cubic(t.min(1.0)) as CGFloat;
            let frame = rect(
                lerp_f(icon_frame.origin.x, target_x, p),
                lerp_f(icon_frame.origin.y, target_y, p),
                lerp_f(icon_frame.size.width, APP_LAUNCH_ICON_SIZE, p),
                lerp_f(icon_frame.size.height, APP_LAUNCH_ICON_SIZE, p),
            );
            () = msg![env; icon_view setFrame:frame];
            // The black background fades in behind the moving icon.
            () = msg![env; overlay setAlpha:(p as CGFloat)];
        },
    );
    // 2. The icon rests in the middle for a moment.
    animate_for(
        env,
        run_loop,
        delegate,
        APP_LAUNCH_CENTER_HOLD_DURATION,
        |_env, _t| {},
    );
    // 3. The icon dissolves into the black background.
    animate_for(
        env,
        run_loop,
        delegate,
        APP_LAUNCH_DISSOLVE_DURATION,
        |env, t| {
            let p = ease_in_out_cubic(t.min(1.0));
            () = msg![env; icon_view setAlpha:((1.0 - p) as CGFloat)];
        },
    );
    // 4. Hold on the black screen before the app takes over.
    animate_for(
        env,
        run_loop,
        delegate,
        APP_LAUNCH_BLACK_HOLD_DURATION,
        |_env, _t| {},
    );
}

/// Slides the icon grid to `new_page`. `direction` is +1.0 when moving to a
/// later page (the new page comes in from the right) and -1.0 for an earlier
/// one. The two page containers swap roles at the end.
fn slide_to_page(
    env: &mut Environment,
    run_loop: id,
    delegate: id,
    grid: &mut IconGridStuff,
    apps: &mut [AppInfo],
    new_page: usize,
    direction: CGFloat,
) {
    let front = grid.visible;
    let back = front ^ 1;
    let width = grid.screen_width;
    update_icon_grid(env, grid, apps, new_page, back);

    let front_view = grid.containers[front].view;
    let back_view = grid.containers[back].view;
    set_view_x(env, back_view, direction * width);
    () = msg![env; back_view setHidden:false];

    animate_for(env, run_loop, delegate, PAGE_SLIDE_DURATION, |env, t| {
        let p = classic::spring(t) as CGFloat;
        set_view_x(env, front_view, -direction * width * p);
        set_view_x(env, back_view, direction * width * (1.0 - p));
    });

    set_view_x(env, front_view, 0.0);
    () = msg![env; front_view setHidden:true];
    grid.visible = back;
}

/// Returns `(scale, alpha)` at progress `t` (`0.0..=1.0`) for the centered
/// pop-in (`open == true`) or pop-out (`open == false`) animation shared by
/// the Delete dialog and the Settings screen.
fn pop_dialog_state_at(t: f64, open: bool) -> (CGFloat, CGFloat) {
    let t = t.clamp(0.0, 1.0);
    let visible = if open {
        classic::spring(t)
    } else {
        1.0 - classic::spring(t)
    };
    let scale = DELETE_DIALOG_START_SCALE + (1.0 - DELETE_DIALOG_START_SCALE) * visible;
    (scale as CGFloat, visible as CGFloat)
}

/// Hides or restores Settings scroll rows that sit outside `main_view` while
/// `main_view` is scaled below full size, since the compositor does not clip
/// `UIScrollView` children to its bounds.
fn set_offscreen_scroll_items_hidden(
    env: &mut Environment,
    settings: &SettingsStuff,
    hide_offscreen: bool,
) {
    if !hide_offscreen {
        for &(view, _, _) in &settings.page_items[settings.current_page] {
            () = msg![env; view setHidden:false];
        }
        return;
    }
    let scroll_view = settings.scroll_view;
    let offset: CGPoint = msg![env; scroll_view contentOffset];
    let offset_y = offset.y;
    let top_limit = settings.scroll_origin_y;
    let bottom_limit = settings.full_height - 20.0;
    for &(view, top_y, bottom_y) in &settings.page_items[settings.current_page] {
        let top_in_settings = settings.scroll_origin_y + top_y - offset_y;
        let bottom_in_settings = settings.scroll_origin_y + bottom_y - offset_y;
        let offscreen = bottom_in_settings <= top_limit || top_in_settings >= bottom_limit;
        () = msg![env; view setHidden:offscreen];
    }
}

/// The scroll offset the settings list would have at `progress` from the top
/// of its scrollbar track (`0.0` at the top, `1.0` at the bottom).
fn settings_scroll_offset_at(
    env: &mut Environment,
    settings: &SettingsStuff,
    progress: CGFloat,
) -> CGFloat {
    let scroll = settings.scroll_view;
    let bounds: CGRect = msg![env; scroll bounds];
    let content_size: CGSize = msg![env; scroll contentSize];
    let (thumb_height, _) = settings_scrollbar_thumb_metrics(settings, bounds, content_size);
    let travel = (settings.list_height - thumb_height).max(0.0);
    let max_y = (content_size.height - bounds.size.height).max(0.0);
    // Keep the thumb under the finger: the finger's position along the track
    // is read as the position of the middle of the thumb.
    let finger = progress * settings.list_height;
    let thumb_top = (finger - thumb_height / 2.0).clamp(0.0, travel);
    let scrolled = if travel > 0.0 {
        thumb_top / travel
    } else {
        0.0
    };
    (scrolled * max_y).clamp(0.0, max_y)
}
/// How tall the settings scrollbar thumb is, and whether the list is long
/// enough to need one.
fn settings_scrollbar_thumb_metrics(
    settings: &SettingsStuff,
    bounds: CGRect,
    content_size: CGSize,
) -> (CGFloat, bool) {
    let list_height = settings.list_height;
    let content_height = content_size.height.max(bounds.size.height);
    // A list that fits needs no thumb: the track alone says there is nothing
    // more to scroll.
    if content_height - list_height < 1.0 {
        return (0.0, false);
    }
    (
        (list_height * list_height / content_height).max(48.0),
        true,
    )
}
/// Puts the settings scrollbar in step with `scroll_view`: the thumb spans the
/// part of the list that is on screen and moves down the track as it scrolls.
fn update_settings_scrollbar(env: &mut Environment, settings: &SettingsStuff) {
    let settings_view = settings.main_view;
    let hidden: bool = msg![env; settings_view isHidden];
    if hidden {
        return;
    }
    let scroll = settings.scroll_view;
    let bounds: CGRect = msg![env; scroll bounds];
    let content_size: CGSize = msg![env; scroll contentSize];
    let offset: CGPoint = msg![env; scroll contentOffset];
    let list_height = settings.list_height;
    let (thumb_height, scrolled_available) =
        settings_scrollbar_thumb_metrics(settings, bounds, content_size);
    if !scrolled_available {
        () = msg![env; (settings.scrollbar_thumb) setHidden:true];
        return;
    }
    () = msg![env; (settings.scrollbar_thumb) setHidden:false];
    let travel = (list_height - thumb_height).max(0.0);
    let max_y = (content_size.height - bounds.size.height).max(0.0);
    let scrolled = (offset.y / max_y).clamp(0.0, 1.0);
    let thumb_frame = CGRect {
        origin: CGPoint {
            x: settings.scrollbar_x,
            y: settings.list_top + scrolled * travel,
        },
        size: CGSize {
            width: SETTINGS_SCROLLBAR_WIDTH,
            height: thumb_height,
        },
    };
    () = msg![env; (settings.scrollbar_thumb) setFrame:thumb_frame];
}
/// Opens the Settings screen with the same centered pop-in animation as
/// [show_delete_dialog]: the screen dims while the view grows from the center
/// and fades in over [DELETE_DIALOG_APPEAR_DURATION].
/// Tag of the "Software Update" category, which opens its own screen rather
/// than a Settings page.
const SETTINGS_SOFTWARE_UPDATE_TAG: NSInteger = 1000;

/// Section header, category title and icon name, in the order the categories
/// appear on the first Settings page.
const SETTINGS_CATEGORIES: [(&str, &str, &str); 11] = [
    ("DISPLAY", "Display", "display"),
    ("GRAPHICS", "Graphics", "graphics"),
    ("FIXES", "Fixes", "fixes"),
    ("PERFORMANCE DISPLAY", "Performance Display", "performance"),
    ("INPUT", "Input", "input"),
    ("CORRUPTION", "Corruption", "corruption"),
    ("DEVICE", "Device", "device"),
    ("EMULATION", "Emulation", "emulation"),
    ("DEBUGGING", "Debugging", "debugging"),
    ("GENERAL", "General", "general"),
    ("HACKS", "Hacks", "general"),
];

/// The localized name of a category from its English title.
fn settings_category_title(language: Language, title: &'static str) -> &'static str {
    let key = match title {
        "Display" => Text::Display,
        "Graphics" => Text::Graphics,
        "Fixes" => Text::Fixes,
        "Performance Display" => Text::PerformanceDisplay,
        "Input" => Text::Input,
        "Corruption" => Text::Corruption,
        "Device" => Text::Device,
        "Emulation" => Text::Emulation,
        "Debugging" => Text::Debugging,
        "General" => Text::General,
        "Hacks" => Text::Hacks,
        _ => return title,
    };
    language.text(key)
}

fn settings_category_icon(env: &mut Environment, icon: &str) -> id {
    macro_rules! icon_bytes {
        ($name:literal) => {
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/res/settings_icons/",
                $name,
                ".png"
            ))
            .as_slice()
        };
    }
    let bytes: &[u8] = match icon {
        "display" => icon_bytes!("display"),
        "graphics" => icon_bytes!("graphics"),
        "fixes" => icon_bytes!("fixes"),
        "performance" => icon_bytes!("performance"),
        "input" => icon_bytes!("input"),
        "corruption" => icon_bytes!("corruption"),
        "device" => icon_bytes!("device"),
        "emulation" => icon_bytes!("emulation"),
        "debugging" => icon_bytes!("debugging"),
        "general" => icon_bytes!("general"),
        _ => icon_bytes!("software-update"),
    };
    let image = Image::from_bytes(bytes).unwrap();
    let cg_image = cg_image::from_image(env, image);
    let ui_image: id = msg_class![env; UIImage imageWithCGImage:cg_image];
    release(env, cg_image);
    ui_image
}

/// Puts each value row's text and each list's checkmark in step with the
/// segment buttons that hold the real state.
fn refresh_option_values(env: &mut Environment, settings: &SettingsStuff) {
    for (label, buttons, titles) in &settings.option_values {
        let mut text = "";
        for (i, &button) in buttons.iter().enumerate() {
            let selected: bool = msg![env; button isSelected];
            if selected {
                text = titles[i].as_str();
            }
        }
        let text = ns_string::from_rust_string(env, text.to_string());
        () = msg![env; (*label) setText:text];
        release(env, text);
    }
    for &(check, button) in &settings.option_checks {
        let selected: bool = msg![env; button isSelected];
        () = msg![env; check setHidden:(!selected)];
    }
}

/// Shows one Settings page: `0` is the category list, anything else is the
/// rows of one category.
fn set_settings_page(env: &mut Environment, settings: &mut SettingsStuff, page: usize) {
    if page >= settings.page_items.len() || page == settings.current_page {
        return;
    }
    for &(view, _, _) in &settings.scroll_items {
        () = msg![env; view setHidden:true];
    }
    settings.current_page = page;
    settings.scroll_items = settings.page_items[page].clone();
    for &(view, _, _) in &settings.scroll_items {
        () = msg![env; view setHidden:false];
    }
    let scroll = settings.scroll_view;
    let size: CGSize = msg![env; scroll contentSize];
    let new_size = CGSize { width: size.width, height: settings.page_heights[page] };
    () = msg![env; scroll setContentSize:new_size];
    () = msg![env; scroll setContentOffset:(CGPoint { x: 0.0, y: 0.0 })];
    let title = ns_string::from_rust_string(env, settings.page_titles[page].clone());
    () = msg![env; (settings.title_label) setText:title];
    release(env, title);
    let back_alpha = if page == 0 { 0.0 } else { 1.0 };
    () = msg![env; (settings.back_button) setAlpha:(back_alpha as CGFloat)];
    () = msg![env; (settings.back_button) setUserInteractionEnabled:(page != 0)];
    () = msg![env; (settings.done_button) setAlpha:(1.0 - back_alpha as CGFloat)];
    () = msg![env; (settings.done_button) setUserInteractionEnabled:(page == 0)];
    let parent = settings.page_parents[page];
    let back_title = match settings.page_titles[parent].as_str() {
        name if name.len() <= 9 => name.to_string(),
        _ => settings.back_label.to_string(),
    };
    set_picker_button_title(env, settings.back_button, &format!("  {back_title}"));
    refresh_option_values(env, settings);
    update_settings_scrollbar(env, settings);
}

fn show_settings_screen(
    env: &mut Environment,
    run_loop: id,
    delegate: id,
    settings: &SettingsStuff,
) {
    let dimmer = settings.dimmer;
    let settings_view = settings.main_view;
    let (start_scale, _) = pop_dialog_state_at(0.0, true);
    let initial_transform = CGAffineTransform::make_scale(start_scale, start_scale);
    () = msg![env; dimmer setAlpha:(0.0 as CGFloat)];
    () = msg![env; dimmer setHidden:false];
    () = msg![env; settings_view setTransform:initial_transform];
    () = msg![env; settings_view setAlpha:(0.0 as CGFloat)];
    () = msg![env; settings_view setHidden:false];

    // Render one invisible frame before starting the timer so first-time
    // texture creation for Settings rows doesn't eat into the pop-in duration.
    run_run_loop_single_iteration(env, run_loop);
    {
        let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        host_obj.icon_tapped = nil;
        host_obj.icon_touch_down = nil;
        host_obj.settings_show = false;
        host_obj.settings_hide = false;
    }

    set_offscreen_scroll_items_hidden(env, settings, true);
    update_settings_scrollbar(env, settings);
    animate_for(
        env,
        run_loop,
        delegate,
        DELETE_DIALOG_APPEAR_DURATION,
        |env, t| {
            let (scale, alpha) = pop_dialog_state_at(t, true);
            let transform = CGAffineTransform::make_scale(scale, scale);
            () = msg![env; settings_view setTransform:transform];
            () = msg![env; settings_view setAlpha:alpha];
            () = msg![env; dimmer setAlpha:alpha];
        },
    );
    () = msg![env; settings_view setTransform:CGAffineTransformIdentity];
    () = msg![env; settings_view setAlpha:(1.0 as CGFloat)];
    () = msg![env; dimmer setHidden:true];
    set_offscreen_scroll_items_hidden(env, settings, false);
    {
        let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        host_obj.settings_show = false;
        host_obj.settings_hide = false;
    }
}

/// Closes the Settings screen with the same centered pop-out animation as
/// [hide_delete_dialog].
fn hide_settings_screen(
    env: &mut Environment,
    run_loop: id,
    delegate: id,
    settings: &SettingsStuff,
) {
    let dimmer = settings.dimmer;
    let settings_view = settings.main_view;
    () = msg![env; dimmer setAlpha:(1.0 as CGFloat)];
    () = msg![env; dimmer setHidden:false];
    set_offscreen_scroll_items_hidden(env, settings, true);

    animate_for(
        env,
        run_loop,
        delegate,
        DELETE_DIALOG_DISAPPEAR_DURATION,
        |env, t| {
            let (scale, alpha) = pop_dialog_state_at(t, false);
            let transform = CGAffineTransform::make_scale(scale, scale);
            () = msg![env; settings_view setTransform:transform];
            () = msg![env; settings_view setAlpha:alpha];
            () = msg![env; dimmer setAlpha:alpha];
        },
    );
    () = msg![env; dimmer setHidden:true];
    () = msg![env; settings_view setHidden:true];
    () = msg![env; settings_view setTransform:CGAffineTransformIdentity];
    () = msg![env; settings_view setAlpha:(1.0 as CGFloat)];
    set_offscreen_scroll_items_hidden(env, settings, false);
    {
        let host_obj = env.objc.borrow_mut::<AppPickerDelegateHostObject>(delegate);
        host_obj.settings_show = false;
        host_obj.settings_hide = false;
    }
}

/// Loads a flat monochrome dock icon, applying the same rounded mask and
/// subtle gloss as the original gray picker icons.
fn make_dock_asset_icon(env: &mut Environment, bytes: &[u8]) -> id {
    let mut image = Image::from_bytes(bytes).unwrap();
    image.round_icon_corners(/* add_sheen: */ true);
    let cg_image = cg_image::from_image(env, image);
    let ui_image: id = msg_class![env; UIImage imageWithCGImage:cg_image];
    release(env, cg_image);
    ui_image
}

fn make_settings_app_icon(env: &mut Environment) -> id {
    let bytes: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/res/settings_icon.png"
    ));
    make_dock_asset_icon(env, bytes)
}

fn make_browse_app_icon(env: &mut Environment) -> id {
    let bytes: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/res/browse_icon.png"));
    make_dock_asset_icon(env, bytes)
}

/// Blue for the selected segment, light grey for the others (iOS style).
fn update_segment_buttons(env: &mut Environment, buttons: &[id], selected_idx: usize) {
    for (idx, &button) in buttons.iter().enumerate() {
        let selected = idx == selected_idx;
        () = msg![env; button setSelected:selected];
        let title_color: id = if selected { msg_class![env; UIColor whiteColor] }
            else { classic::rgb(env, classic::HEADER) };
        let label: id = msg![env; button titleLabel];
        classic::etch(env, label, !selected);
        () = msg![env; button setTitleColor:title_color forState:UIControlStateNormal];
    }
}

fn update_scale_hack_buttons(env: &mut Environment, buttons: &[id], value: Option<NonZeroU32>) {
    update_segment_buttons(env, buttons, value.map_or(0, |v| v.get() as usize));
}

fn update_orientation_buttons(
    env: &mut Environment,
    buttons: &[id],
    value: Option<DeviceOrientation>,
) {
    update_segment_buttons(
        env,
        buttons,
        value.map_or(0, |v| match v {
            DeviceOrientation::LandscapeLeft => 1,
            DeviceOrientation::LandscapeRight => 2,
            DeviceOrientation::PortraitUpsideDown => 3,
            _ => panic!(),
        }),
    );
}

fn update_performance_overlay_buttons(
    env: &mut Environment,
    mode_buttons: &[id],
    corner_buttons: &[id],
    mode: PerformanceOverlayMode,
    corner: PerformanceOverlayCorner,
) {
    update_segment_buttons(
        env,
        mode_buttons,
        match mode {
            PerformanceOverlayMode::Full => 0,
            PerformanceOverlayMode::Minimal => 1,
            PerformanceOverlayMode::TitleBar => 2,
        },
    );
    update_segment_buttons(
        env,
        corner_buttons,
        match corner {
            PerformanceOverlayCorner::TopLeft => 0,
            PerformanceOverlayCorner::TopRight => 1,
            PerformanceOverlayCorner::BottomRight => 2,
            PerformanceOverlayCorner::BottomLeft => 3,
        },
    );
}

/// One row of the settings screen.
#[derive(Clone)]
enum SettingsRow {
    /// A category on the first Settings page: icon name, title, and the page
    /// it opens (or `SETTINGS_SOFTWARE_UPDATE_TAG`).
    Category(&'static str, &'static str, NSInteger),
    /// A title, description, and row of segment buttons.
    Segmented(
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
    ),
    /// The "Device model" row (its dropdown is a root-level overlay).
    DeviceDropdown(&'static str, &'static str),
    /// The "Language" row (its dropdown is a root-level overlay).
    LanguageDropdown(&'static str, &'static str),
    /// The "Launcher language" row (its dropdown is a root-level overlay).
    UiLanguageDropdown(&'static str, &'static str),
    /// The log filter row (its dropdown opens a list like the other rows).
    SpeedDropdown(&'static str, &'static str),
    LogFilterDropdown(&'static str, &'static str),
    /// Title and description with switch: selector, initial state, enabled.
    Toggle(&'static str, &'static str, &'static str, bool, bool),
    /// Renderer mode dropdown.
    RendererDropdown(&'static str, &'static str),
    /// The "RAM Limiter" row (its dropdown is a root-level overlay).
    MemoryLimitDropdown(&'static str, &'static str),
    /// The "Date" row (its dropdown opens a list with a custom keypad).
    DateDropdown(&'static str, &'static str),
    /// A full-width action row with centered red text, like the old-iOS
    /// "Delete Account" cell.
    Button {
        title: &'static str,
        selector: &'static str,
    },
    /// A single-line value committed when its text field resigns first responder.
    ManualValue {
        title: String,
        description: String,
        tag: NSInteger,
        value: String,
        enabled: bool,
        text_keyboard: bool,
    },
}

const SETTINGS_NAV_BAR_HEIGHT: CGFloat = 44.0;
const SETTINGS_TOP_PADDING: CGFloat = 12.0;
const SETTINGS_GROUP_INSET: CGFloat = 16.0;
const SETTINGS_ROW_SIDE_INSET: CGFloat = 16.0;
const SETTINGS_DESCRIPTION_FONT_SIZE: CGFloat = 11.0;
const SETTINGS_HEADER_HEIGHT: CGFloat = 28.0;
/// Width of the dropdown lists (list plus scrollbar).
const MANUAL_DEADZONE: NSInteger = 1001;
const MANUAL_X_TILT_RANGE: NSInteger = 1002;
const MANUAL_Y_TILT_RANGE: NSInteger = 1003;
const MANUAL_X_TILT_OFFSET: NSInteger = 1004;
const MANUAL_Y_TILT_OFFSET: NSInteger = 1005;
const MANUAL_BUTTON_TOUCH_BASE: NSInteger = 1100;
const MANUAL_DPAD_TOUCH: NSInteger = 1007;
const MANUAL_STICK_TOUCH: NSInteger = 1008;
const MANUAL_FPS_LIMIT: NSInteger = 1009;
const MANUAL_CORRUPTION_INTENSITY: NSInteger = 1010;
const MANUAL_CORRUPTION_MAX_OFFSET: NSInteger = 1011;
const MANUAL_CORRUPTION_SEED: NSInteger = 1012;

fn settings_text_height(
    env: &mut Environment,
    text: &str,
    font_size: CGFloat,
    width: CGFloat,
) -> CGFloat {
    let string = ns_string::from_rust_string(env, text.to_string());
    let font: id = msg_class![env; UIFont systemFontOfSize:font_size];
    let size: CGSize = msg![env; string sizeWithFont:font
                                      constrainedToSize:(CGSize { width, height: CGFloat::MAX })
                                          lineBreakMode:UILineBreakModeWordWrap];
    release(env, string);
    size.height
}

/// Height of a row whose title sits beside a control and whose description
/// runs the full width underneath both. `setup_settings` lays the same row out
/// with the same numbers, so the two must stay in step.
fn control_row_height(
    env: &mut Environment,
    title: &str,
    description: &str,
    inner_width: CGFloat,
    title_font_size: CGFloat,
    control_width: CGFloat,
    control_height: CGFloat,
) -> CGFloat {
    let side = SETTINGS_ROW_SIDE_INSET;
    let title_width = inner_width - 2.0 * side - control_width - 8.0;
    let description_width = inner_width - 2.0 * side;
    settings_text_height(env, title, title_font_size, title_width).max(control_height)
        + settings_text_height(
            env,
            description,
            SETTINGS_DESCRIPTION_FONT_SIZE,
            description_width,
        )
        + 20.0
}

fn settings_row_height(env: &mut Environment, row: &SettingsRow, inner_width: CGFloat) -> CGFloat {
    let side = SETTINGS_ROW_SIDE_INSET;
    match row {
        SettingsRow::Segmented(..) => 44.0,
        SettingsRow::Toggle(title, description, _, _, _) => {
            control_row_height(env, title, description, inner_width, 16.0, 94.0, 27.0)
        }
        SettingsRow::DeviceDropdown(..)
        | SettingsRow::LanguageDropdown(..)
        | SettingsRow::UiLanguageDropdown(..)
        | SettingsRow::SpeedDropdown(..)
        | SettingsRow::LogFilterDropdown(..)
        | SettingsRow::RendererDropdown(..)
        | SettingsRow::MemoryLimitDropdown(..)
        | SettingsRow::DateDropdown(..) => 44.0,
        SettingsRow::Button { title, .. } => {
            settings_text_height(env, title, 16.0, inner_width - 2.0 * side) + 24.0
        }
        SettingsRow::Category(..) => 44.0,
        SettingsRow::ManualValue { .. } => 44.0,
    }
}

/// The views of the Settings screen that the event loop needs to update.
struct SettingsStuff {
    /// Dims the picker behind the Settings screen while it pops in or out.
    dimmer: id,
    /// Full-screen settings view (hidden until the Settings tile is tapped).
    main_view: id,
    /// Scrollable list of grouped rows below the navigation bar.
    scroll_view: id,
    /// `(view, top_y, bottom_y)` for each child added directly to
    /// `scroll_view`, used to hide off-screen rows while scaled.
    scroll_items: Vec<(id, CGFloat, CGFloat)>,
    /// `scroll_items`, `page_heights` and titles for every page; page 0 lists the categories.
    page_items: Vec<Vec<(id, CGFloat, CGFloat)>>,
    page_heights: Vec<CGFloat>,
    page_titles: Vec<String>,
    /// Localized "Back", for the back button of pages whose parent title is long.
    back_label: &'static str,
    current_page: usize,
    page_parents: Vec<usize>,
    option_values: Vec<(id, Vec<id>, Vec<String>)>,
    option_checks: Vec<(id, id)>,
    title_label: id,
    back_button: id,
    done_button: id,
    /// Total height of `main_view`, including the status bar strip.
    full_height: CGFloat,
    /// Vertical origin of `scroll_view` inside `main_view`.
    scroll_origin_y: CGFloat,
    /// The thumb of the scrollbar down the right edge of the settings list,
    /// moved to follow `scroll_view`'s offset.
    scrollbar_thumb: id,
    /// Left edge of the scrollbar, which is in `main_view` coordinates.
    scrollbar_x: CGFloat,
    /// Top and height of `scroll_view` inside `main_view`.
    list_top: CGFloat,
    list_height: CGFloat,
    scale_hack_buttons: [id; 5],
    orientation_buttons: [id; 4],
    overlay_mode_buttons: Vec<id>,
    overlay_corner_buttons: Vec<id>,
    corruption_mode_buttons: Vec<id>,
    corruption_startup_delay_buttons: Vec<id>,
    corruption_cooldown_buttons: Vec<id>,
    gles2_mode_buttons: Vec<id>,
    vsync_buttons: Vec<id>,
    gles3_buttons: Vec<id>,
    present_mode_buttons: Vec<id>,
    texture_filter_buttons: Vec<id>,
    present_rotate_buttons: Vec<id>,
    controller_to_touch_buttons: Vec<id>,
    /// `(selector, switch)` for each toggle row, so a reset can put every
    /// switch back where the new settings say it should be.
    toggle_switches: Vec<(&'static str, id)>,
    manual_value_fields: Vec<(NSInteger, id, id, id, id)>,
    /// The "Device model" dropdown.
    device_dropdown: SettingsDropdown,
    /// The "Language" dropdown.
    language_dropdown: SettingsDropdown,
    /// The "Renderer Mode" dropdown.
    renderer_dropdown: SettingsDropdown,
    /// The "Launcher language" dropdown (Android only).
    ui_language_dropdown: Option<SettingsDropdown>,
    speed_dropdown: SettingsDropdown,
    log_filter_dropdown: SettingsDropdown,
    date_dropdown: SettingsDropdown,
    /// The "RAM Limiter" dropdown.
    memory_limit_dropdown: SettingsDropdown,
}

/// The views of one settings dropdown: a button in a settings row, and a list
/// that opens over the whole Settings screen when the button is tapped.
struct SettingsDropdown {
    /// The row's current-value label.
    value: id,
    /// One label per choice, in the order of the spec's entries.
    labels: Vec<id>,
    /// One checkmark per choice.
    checks: Vec<id>,
    /// One button per choice.
    items: Vec<id>,
}

/// A page of choices opened from a value row, built after the category pages.
struct PendingOptionPage {
    page: usize,
    parent: usize,
    title: String,
    description: String,
    /// `(title, selector, tag)` for each choice.
    entries: Vec<(String, &'static str, NSInteger)>,
    /// `None` for a segmented setting, else which dropdown this page backs.
    kind: Option<u8>,
    value: id,
    row_button: id,
    /// `(tag, value, enabled, text_keyboard)` for a text input page.
    input: Option<(NSInteger, String, bool, bool)>,
}

/// The title, value text, chevron and tap target of a row that opens a list.
/// Returns the value label and the tap button.
fn dropdown_value_row(
    env: &mut Environment,
    delegate: id,
    group: id,
    [inner_width, side, row_y, row_height]: [CGFloat; 4],
    title: &str,
    option_page: usize,
    [black, value_blue, gray_text]: [id; 3],
) -> (id, id) {
    let label_view = new_label(
        env,
        rect(side, row_y, inner_width * 0.5 - side, row_height),
        title,
        16.0,
        true,
        black,
    );
    () = msg![env; label_view setTextAlignment:UITextAlignmentLeft];
    () = msg![env; group addSubview:label_view];
    let value_label = new_label(
        env,
        rect(inner_width * 0.5, row_y, inner_width * 0.5 - 34.0, row_height),
        "",
        16.0,
        false,
        value_blue,
    );
    () = msg![env; value_label setTextAlignment:UITextAlignmentRight];
    () = msg![env; group addSubview:value_label];
    let chevron = new_label(
        env,
        rect(inner_width - 34.0, row_y, 24.0, row_height),
        "\u{203A}",
        26.0,
        false,
        gray_text,
    );
    () = msg![env; chevron setTextAlignment:UITextAlignmentRight];
    () = msg![env; group addSubview:chevron];
    let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; button setFrame:(rect(0.0, row_y, inner_width, row_height))];
    () = msg![env; button setTag:(option_page as NSInteger)];
    let action = env.objc.lookup_selector_or_register("settingsOpenPage:", &mut env.mem);
    () = msg![env; button addTarget:delegate
                             action:action
                   forControlEvents:UIControlEventTouchUpInside];
    () = msg![env; group addSubview:button];
    (value_label, button)
}

/// What a settings dropdown offers, and which delegate selectors its buttons
/// call (the `&'static str` names are looked up when the views are built).
struct DropdownSpec {
    /// `(title, tag)` for each choice, in display order.
    entries: Vec<(String, NSInteger)>,
    item_selector: &'static str,
}

/// The state that the picker keeps for one settings dropdown.
#[derive(Clone, Default)]
struct DropdownState {
    /// The tag of the chosen entry, or `None` for the default.
    selected: Option<i32>,
    /// Whether the list is currently open.
    open: bool,
    /// Index of the first visible entry in the list.
    scroll: isize,
}

/// Makes the dropdown match `state`: the list open or closed, the selection
/// highlighted, the list scrolled, and the button titled with `label`.
fn refresh_dropdown(
    env: &mut Environment,
    dropdown: &SettingsDropdown,
    label: &str,
    state: &DropdownState,
) {
    let text = ns_string::from_rust_string(env, label.to_string());
    () = msg![env; (dropdown.value) setText:text];
    release(env, text);
    for (&item, &check) in dropdown.items.iter().zip(&dropdown.checks) {
        let tag: NSInteger = msg![env; item tag];
        let selected = state.selected.is_some_and(|v| v as NSInteger == tag);
        () = msg![env; check setHidden:(!selected)];
    }
}

fn refresh_ui_language_dropdown(
    env: &mut Environment,
    settings: &SettingsStuff,
    language: Language,
    preference: LanguagePreference,
    state: &DropdownState,
) {
    if let Some(dropdown) = &settings.ui_language_dropdown {
        refresh_dropdown(env, dropdown, language.text(preference.title()), state);
    }
}

// Tag zero inherits app options. Selecting 1x explicitly overrides them.
fn speed_tag(speed: Option<Speed>) -> i32 {
    Speed::ALL.iter().position(|&s| Some(s) == speed).map_or(0, |i| i as i32 + 1)
}

fn speed_for_tag(tag: i32) -> Option<Speed> {
    Speed::ALL.get(usize::try_from(tag).ok()?.checked_sub(1)?).copied()
}

fn speed_dropdown_spec(language: Language) -> DropdownSpec {
    let mut entries = vec![(language.text(Text::Default).to_owned(), 0)];
    entries.extend(Speed::ALL.into_iter().map(|s| {
        (s.label().to_owned(), speed_tag(Some(s)) as NSInteger)
    }));
    DropdownSpec {
        entries,
        item_selector: "gameSpeed:",
    }
}

fn refresh_speed(
    env: &mut Environment,
    settings: &SettingsStuff,
    language: Language,
    speed: Option<Speed>,
) {
    let state = DropdownState {
        selected: Some(speed_tag(speed)),
        ..Default::default()
    };
    let title = speed.map_or(language.text(Text::Default), Speed::label);
    refresh_dropdown(env, &settings.speed_dropdown, title, &state);
}

fn date_dropdown_spec(language: Language) -> DropdownSpec {
    DropdownSpec {
        entries: vec![
            (language.text(Text::Default).to_owned(), DATE_DEFAULT_TAG as NSInteger),
            (language.text(Text::Custom).to_owned(), DATE_CUSTOM_TAG as NSInteger),
        ],
        item_selector: "date:",
    }
}

fn refresh_date(
    env: &mut Environment,
    settings: &SettingsStuff,
    language: Language,
    date: Option<GuestDate>,
    state: &DropdownState,
) {
    refresh_dropdown(env, &settings.date_dropdown, &date_label(language, date), state);
}

fn log_filter_title(language: Language, mode: crate::log::LogFilter) -> &'static str {
    if mode == crate::log::LogFilter::Default {
        language.text(Text::Default)
    } else {
        mode.title()
    }
}

fn refresh_log_filter_dropdown(
    env: &mut Environment,
    settings: &SettingsStuff,
    language: Language,
    mode: crate::log::LogFilter,
    state: &DropdownState,
) {
    refresh_dropdown(
        env,
        &settings.log_filter_dropdown,
        log_filter_title(language, mode),
        state,
    );
    let label = settings.log_filter_dropdown.value;
    if mode == crate::log::LogFilter::UndefinedInstruction {
        let font: id = msg_class![env; UIFont systemFontOfSize:(11.0 as CGFloat)];
        () = msg![env; label setFont:font];
    } else {
        let font: id = msg_class![env; UIFont systemFontOfSize:(16.0 as CGFloat)];
        () = msg![env; label setFont:font];
        localization::fit_arabic_label(env, label, log_filter_title(language, mode));
    }
}

fn set_picker_button_title(env: &mut Environment, button: id, title: &str) {
    let text = ns_string::from_rust_string(env, title.to_owned());
    () = msg![env; button setTitle:text forState:UIControlStateNormal];
    release(env, text);
    let label: id = msg![env; button titleLabel];
    localization::fit_arabic_label(env, label, title);
}

fn update_dropdown_titles(env: &mut Environment, dropdown: &SettingsDropdown, spec: DropdownSpec) {
    for (&label, (title, _)) in dropdown.labels.iter().zip(spec.entries) {
        let text = ns_string::from_rust_string(env, title);
        () = msg![env; label setText:text];
        release(env, text);
    }
}

/// The largest scroll offset for a list of `item_count` entries.
fn dropdown_max_scroll(item_count: usize) -> isize {
    (item_count as isize - DEVICE_MENU_VISIBLE_ITEMS as isize).max(0)
}

/// Remember where the finger on an icon is.
fn note_icon_touch(env: &mut Environment, delegate: id, icon: id, event: id) {
    let touches: id = msg![env; event touchesForView:icon];
    let touch: id = msg![env; touches anyObject];
    if touch == nil {
        return;
    }
    let view = env
        .objc
        .borrow::<AppPickerDelegateHostObject>(delegate)
        .picker_view;
    let point: CGPoint = msg![env; touch locationInView:view];
    env.objc
        .borrow_mut::<AppPickerDelegateHostObject>(delegate)
        .icon_touch_point = point;
}

fn dropdown_scroll_position(env: &mut Environment, sender: id, event: id) -> Option<CGFloat> {
    let touches: id = msg![env; event touchesForView:sender];
    let touch: id = msg![env; touches anyObject];
    (touch != nil).then(|| {
        let point: CGPoint = msg![env; touch locationInView:sender];
        point.y
    })
}

/// Builds the Settings screen: a navigation bar with a "Done" button, and a
/// scrollable list of grouped sections in the style of the iOS Settings app.
fn setup_settings(
    env: &mut Environment,
    delegate: id,
    super_view: id,
    app_frame: CGRect,
    picker_settings: &PickerSettings,
    renderer_mode_dropdown_enabled: bool,
    show_fps: bool,
    show_fullscreen_row: bool,
    localized: &mut LocalizedViews,
    language: Language,
) -> SettingsStuff {
    let width = app_frame.size.width;
    let height = app_frame.size.height;
    let (manual_screen_width, manual_screen_height) =
        picker_touch_screen_size(&env.options, picker_settings);
    // The Settings screen covers the whole window, including the status bar
    // strip above the application frame. Nothing is clipped by the emulator,
    // so scrolled content must not be able to show up in that strip.
    let status_offset = app_frame.origin.y;
    let full_height = height + status_offset;
    let full_frame = rect(0.0, -status_offset, width, full_height);

    let dim_color = ui_color(env, 0.0, 0.0, 0.0, 0.4);
    let dimmer = new_view(env, full_frame, dim_color);
    () = msg![env; dimmer setHidden:true];
    () = msg![env; super_view addSubview:dimmer];

    let grouped_bg = classic::rgb(env, [211, 215, 224]);
    let settings_view = new_view(env, full_frame, grouped_bg);
    () = msg![env; settings_view setHidden:true];
    () = msg![env; super_view addSubview:settings_view];
    classic::stripes(env, settings_view, full_frame.size);

    let clear: id = msg_class![env; UIColor clearColor];
    let black: id = msg_class![env; UIColor blackColor];
    let white: id = msg_class![env; UIColor whiteColor];
    let gray_text = classic::rgb(env, classic::HEADER);
    let inner_width = width - 2.0 * SETTINGS_GROUP_INSET;
    let cell_fill = classic::rgb(env, classic::CELL);
    let switch_images = classic::SwitchImages::new(env);
    let status_color = classic::rgb(env, [70, 97, 131]);
    let nav_bar = new_view(env, rect(0.0, 0.0, width, status_offset + SETTINGS_NAV_BAR_HEIGHT), status_color);
    classic::bar(env, nav_bar, rect(0.0, status_offset, width, SETTINGS_NAV_BAR_HEIGHT), classic::Finish::Navigation);
    () = msg![env; settings_view addSubview:nav_bar];

    let title = localized.label(
        env,
        rect(60.0, status_offset, width - 120.0, SETTINGS_NAV_BAR_HEIGHT),
        Text::Settings,
        20.0,
        true,
        white,
    );
    () = msg![env; title setTextAlignment:UITextAlignmentCenter];
    classic::etch(env, title, false);
    () = msg![env; settings_view addSubview:title];

    let back_btn: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; back_btn setFrame:(rect(6.0, status_offset + 7.0, 68.0, 30.0))];
    set_picker_button_title(env, back_btn, &format!("  {}", language.text(Text::Settings)));
    () = msg![env; back_btn layoutSubviews];
    () = msg![env; back_btn setTitleColor:white forState:UIControlStateNormal];
    let back_label: id = msg![env; back_btn titleLabel];
    let back_font: id = msg_class![env; UIFont boldSystemFontOfSize:(12.0 as CGFloat)];
    classic::back_button(env, back_btn, classic::Finish::BarButton, 5.0);
    classic::etch(env, back_label, false);
    () = msg![env; back_label setFont:back_font];
    let back_sel = env.objc.lookup_selector_or_register("settingsBack", &mut env.mem);
    () = msg![env; back_btn addTarget:delegate
                               action:back_sel
                     forControlEvents:UIControlEventTouchUpInside];

    let done: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; done setFrame:(rect(width - 57.0, status_offset + 7.0, 52.0, 30.0))];
    localized.button(done, Text::Done);
    // FIXME: manually calling layoutSubviews shouldn't be needed?
    () = msg![env; done layoutSubviews];
    () = msg![env; done setTitleColor:white forState:UIControlStateNormal];
    let done_label: id = msg![env; done titleLabel];
    let done_font: id = msg_class![env; UIFont boldSystemFontOfSize:(13.0 as CGFloat)];
    classic::button(env, done, classic::Finish::Selected, 5.0);
    classic::etch(env, done_label, false);
    () = msg![env; done_label setFont:done_font];
    let hide_selector = env.objc.lookup_selector_or_register("settingsHide", &mut env.mem);
    () = msg![env; done addTarget:delegate
                           action:hide_selector
                 forControlEvents:UIControlEventTouchUpInside];
    () = msg![env; settings_view addSubview:done];
    () = msg![env; settings_view addSubview:back_btn];
    () = msg![env; back_btn setAlpha:(0.0 as CGFloat)];
    () = msg![env; back_btn setUserInteractionEnabled:false];

    let back: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; back setFrame:(rect(5.0, status_offset + 7.0, 76.0, 30.0))];
    localized.button(back, Text::Settings);
    let insets = UIEdgeInsets {
        top: 0.0,
        left: 11.0,
        bottom: 0.0,
        right: 3.0,
    };
    () = msg![env; back setContentEdgeInsets:insets];
    () = msg![env; back layoutSubviews];
    () = msg![env; back setTitleColor:white forState:UIControlStateNormal];
    let back_label: id = msg![env; back titleLabel];
    classic::back_button(env, back, classic::Finish::BarButton, 5.0);
    classic::etch(env, back_label, false);
    () = msg![env; back_label setFont:done_font];
    let back_selector = env.objc.lookup_selector_or_register("settingsBack", &mut env.mem);
    () = msg![env; back addTarget:delegate
                           action:back_selector
                 forControlEvents:UIControlEventTouchUpInside];
    () = msg![env; back setHidden:true];
    () = msg![env; settings_view addSubview:back];

    // Scrollable content below the navigation bar.
    let scroll: id = msg_class![env; UIScrollView alloc];
    let list_top = SETTINGS_NAV_BAR_HEIGHT + status_offset;
    let list_height = height - SETTINGS_NAV_BAR_HEIGHT;
    let scrollbar_x = width - SETTINGS_SCROLLBAR_WIDTH;
    // The list stops short of the scrollbar, so rows never draw over it.
    let scroll: id = msg![env; scroll initWithFrame:(rect(
        0.0,
        list_top,
        width - SETTINGS_SCROLLBAR_WIDTH,
        list_height,
    ))];
    () = msg![env; scroll setBackgroundColor:clear];
    // Clip the scrolled content so it never slides up over the navigation bar.
    () = msg![env; scroll setClipsToBounds:true];
    // Rows are laid out for the list's width, so sideways scrolling only
    // wobbles the list under a diagonal drag. Directional lock keeps a
    // slightly sideways vertical drag on the vertical axis.
    () = msg![env; scroll setAlwaysBounceHorizontal:false];
    () = msg![env; scroll setShowsHorizontalScrollIndicator:false];
    () = msg![env; scroll setDirectionalLockEnabled:true];
    () = msg![env; settings_view addSubview:scroll];
    // A scrollbar down the right edge, like the ones beside the dropdown
    // lists, so a long list of settings shows where you are in it. Dragging
    // it scrolls the list; `settingsScroll:forEvent:` reports the drag.
    let track_button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; track_button setFrame:(rect(
        width - SETTINGS_SCROLLBAR_HIT_WIDTH,
        list_top,
        SETTINGS_SCROLLBAR_HIT_WIDTH,
        list_height,
    ))];
    () = msg![env; track_button setBackgroundColor:clear];
    let scroll_selector = env.objc
        .lookup_selector("settingsScroll:forEvent:")
        .unwrap();
    let scroll_events = UIControlEventTouchDown
        | UIControlEventTouchDragInside
        | UIControlEventTouchDragExit
        | UIControlEventTouchDragOutside;
    () = msg![env; track_button addTarget:delegate
                              action:scroll_selector
                    forControlEvents:scroll_events];
    () = msg![env; settings_view addSubview:track_button];
    // Built in locals: `new_view` borrows `env`, so `ui_color` can't be called
    // in its argument list.
    let track_color = ui_color(env, 0.55, 0.58, 0.62, 0.18);
    let thumb_color = ui_color(env, 0.30, 0.32, 0.36, 0.75);
    let track = new_view(
        env,
        rect(scrollbar_x, list_top, SETTINGS_SCROLLBAR_WIDTH, list_height),
        track_color,
    );
    () = msg![env; settings_view addSubview:track];
    let scrollbar_thumb = new_view(
        env,
        rect(scrollbar_x, list_top, SETTINGS_SCROLLBAR_WIDTH, 0.0),
        thumb_color,
    );
    () = msg![env; settings_view addSubview:scrollbar_thumb];
    () = msg![env; settings_view bringSubviewToFront:scrollbar_thumb];
    () = msg![env; settings_view bringSubviewToFront:track_button];
    // The navigation bar must stay on top of the scrolled content.
    () = msg![env; settings_view bringSubviewToFront:nav_bar];
    () = msg![env; settings_view bringSubviewToFront:back];
    () = msg![env; settings_view bringSubviewToFront:done];
    () = msg![env; settings_view bringSubviewToFront:back_btn];

    let mut sections: Vec<(&'static str, Vec<SettingsRow>)> = Vec::new();
    let mut display_rows = vec![
        SettingsRow::Segmented(
            "Scale hack",
            "Renders at a larger internal size, then scales down.\nPros: sharper edges.\nCons: slower; can break some graphics.\nConflicts with: none known.",
            &[
                ("Default", "scaleHackDefault"),
                ("Off", "scaleHack1"),
                ("2×", "scaleHack2"),
                ("3×", "scaleHack3"),
                ("4×", "scaleHack4"),
            ],
        ),
        SettingsRow::Segmented(
            "Orientation",
            "Turns the game screen. Default lets the game choose.\nPros: fixes games that start sideways.\nCons: wrong choice shows the game rotated.\nConflicts with: Manual UI rotation (it stops the window rotating).",
            &[
                ("Default", "orientationDefault"),
                ("←", "orientationLandscapeLeft"),
                ("→", "orientationLandscapeRight"),
                ("↓", "orientationPortraitUpsideDown"),
            ],
        ),
        SettingsRow::Segmented(
            "VSync",
            "Wait for the display before showing each frame. Default: Auto (platform default).",
            &[("Auto", "vsyncAuto"), ("On", "vsyncOn"), ("Off", "vsyncOff")],
        ),
    ];
    display_rows.push(SettingsRow::Toggle(
        "Bind buttons",
        "Place on-screen markers for each controller button and drag them over the game's touch controls.",
        "bindButtons:",
        picker_settings.bind_buttons,
        true,
    ));
    if show_fullscreen_row {
        display_rows.push(SettingsRow::Toggle(
            "Fullscreen (override)",
            "Choose whether the game fills the screen. This overrides the app’s saved setting.",
            "fullscreen:",
            picker_settings.fullscreen,
            true,
        ));
    }
    sections.push(("DISPLAY", display_rows));
    // Compatibility fixes for the app about to launch. A flipped switch is
    // applied first, so the app's bundled defaults still override it; each
    // applies on the next launch.
    let fix_rows = vec![
        SettingsRow::Toggle(
            "Preserve DYLD stubs",
            "Keeps the app's own linker stubs.\nPros: needed by engines that checksum their code (Earn to Die).\nCons: other games can break; leave off unless an app needs it.\nConflicts with: none known.",
            "preserveDYLDStubs:",
            picker_settings.preserve_dyld_stubs.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Enable dladdr()",
            "Answers dladdr() for real instead of failing.\nPros: needed by apps that resolve their own images (Earn to Die, Shadow Fight).\nCons: resolving images and symbols can hang some legacy titles at startup.\nConflicts with: none known.",
            "dladdr:",
            picker_settings.dladdr.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Manual UI rotation",
            "The game rotates itself; the window stays portrait.\nPros: needed by Exploration.\nCons: games that do not rotate themselves look sideways.\nConflicts with: Orientation (the window no longer rotates).",
            "manualUIRotation:",
            picker_settings.manual_ui_rotation.unwrap_or(false),
            true,
        ),
        // Opt-in, and may be enabled per-app in the options files. Leaving the
        // switch alone keeps those defaults; a flipped switch is applied first,
        // so a bundled default for this app still wins.
        SettingsRow::Toggle(
            "Rotation fix",
            "Follows the app's own autorotation.\nPros: fixes upside-down or quarter-turned images.\nCons: may rotate games that were already correct.\nConflicts with: none known.",
            "rotationFix:",
            picker_settings.rotation_fix.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Movie player fix",
            "Changes how in-game videos load and show.\nPros: may fix missing or stuck videos.\nCons: can stop videos in other games.\nConflicts with: none known.",
            "moviePlayerFix:",
            picker_settings.fix_movie_player.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Skip movie player",
            "Skips in-game videos altogether.\nPros: gets past videos that are stuck or missing.\nCons: videos do not play.\nConflicts with: Movie player fix.",
            "skipMoviePlayer:",
            picker_settings.skip_movie_player.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Fix text",
            "Uses the newer text drawing path.\nPros: fixes missing words in some Unity menus.\nCons: text can vanish in other games.\nConflicts with: none known.",
            "fixText:",
            picker_settings.fix_text.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Clear memory on allocation",
            "Zeroes memory on every allocation.\nPros: fixes crashes in games that assume new memory is empty.\nCons: slightly slower.\nConflicts with: none known.",
            "zeroMemoryOnAlloc:",
            picker_settings.zero_memory_on_alloc.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Ignore run loop stop",
            "Ignores attempts to stop the main run loop.\nPros: fixes games that freeze, quit or stick on a screen.\nCons: games that stop it on purpose may not exit cleanly.\nConflicts with: none known.",
            "ignoreMainRunLoopStop:",
            picker_settings.ignore_main_runloop_stop.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Touch move merge",
            "While your finger drags, the screen reports many tiny moves per frame. Off (default): the game gets every one, like iOS, so on-screen joysticks and drag pads follow your finger smoothly. On: they are squashed into one big jump per frame. Turn on only if a game falls behind your finger or replays old drags late.",
            "touchMoveMerge:",
            picker_settings.touch_move_merge,
            true,
        ),
    ];
    sections.push(("FIXES", fix_rows));
    let overlay_mode_options: &'static [(&'static str, &'static str)] =
        if cfg!(any(target_os = "android", target_os = "ios")) {
            &[
                ("Full", "overlayModeFull"),
                ("Minimal", "overlayModeMinimal"),
            ]
        } else {
            &[
                ("Full", "overlayModeFull"),
                ("Minimal", "overlayModeMinimal"),
                ("Title bar", "overlayModeTitleBar"),
            ]
        };
    let mut graphics_rows = vec![
        SettingsRow::RendererDropdown(
            "Renderer Mode",
            "Android only. ANGLE translates the game’s graphics calls; Native GLES uses your device’s graphics driver. If one has problems, try the other.",
        ),
        SettingsRow::Segmented(
            "GLES2 compatibility",
            "Changes how ES 1.1/2.0 graphics are handled. Prefer Context upgrades an app’s ES 1.1 request to ES 2.0; GL2.1 uses an older, incomplete compatibility backend. Either choice can break games.",
            &[
                ("Off", "gles2Off"),
                ("Prefer context", "gles2Prefer"),
                ("GL2.1", "gles2Compatibility"),
            ],
        ),
        SettingsRow::Segmented(
            "GLES 3 mode",
            "Which OpenGL ES version the game is told this device supports. Off: leave it to the game's built-in defaults. No GLES3: hide OpenGL ES 3.0 so a game that also ships an ES 2.0 mode uses that; try it for a black screen, missing objects or garbled colors. GLES3: force real ES 3.0 support on, overriding a built-in default that hides it.",
            &[("Off", "gles3Default"), ("No GLES3", "gles3Disabled"), ("GLES3", "gles3Enabled")],
        ),
        SettingsRow::Toggle(
            "Legacy GLES buffers",
            "Uses the lenient pre-rework emulation of OpenGL ES buffer objects. Some games with streaming loaders assume a buffer mapping cannot fail; turn this on if one hangs or crashes while loading.",
            "legacyGlesBuffers:",
            picker_settings.legacy_gles_buffers.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Stretch fix",
            "Fixes apps that build their renderbuffer from UIScreen.bounds and get displayed stretched. Default: Off.",
            "stretchFix:",
            picker_settings.stretch_fix.unwrap_or(false),
            true,
        ),
        SettingsRow::Toggle(
            "Force Composition",
            "Sends the image through an extra layer.\nPros: may fix some graphics problems.\nCons: slower.\nConflicts with: none known.",
            "forceComposition:",
            picker_settings.force_composition,
            true,
        ),
        SettingsRow::Segmented(
            "Presentation mode",
            "How frames reach the screen. Default: Auto.\nPros: Direct is fastest; Readback helps broken drivers.\nCons: Readback is slow.\nConflicts with: none known.",
            &[
                ("Auto", "presentModeAuto"),
                ("Direct", "presentModeDirect"),
                ("Readback", "presentModeReadback"),
            ],
        ),
        SettingsRow::Segmented(
            "Texture min-filter fix",
            "Overrides incomplete mipmap filtering for level-zero textures. Default: App default.",
            &[
                ("App default", "textureFilterDefault"),
                ("On", "textureFilterOn"),
                ("Off", "textureFilterOff"),
            ],
        ),
        SettingsRow::Segmented(
            "Presentation rotation",
            "Forces the displayed image rotation.\nPros: fixes a wrongly turned picture.\nCons: wrong choice rotates a correct one.\nConflicts with: none known.",
            &[
                ("App", "presentRotateDefault"),
                ("0°", "presentRotate0"),
                ("90°", "presentRotate90"),
                ("180°", "presentRotate180"),
                ("270°", "presentRotate270"),
            ],
        ),
        manual_value_row(
            picker_settings,
            MANUAL_FPS_LIMIT,
            "FPS limit".to_string(),
            manual_screen_width,
            manual_screen_height,
            true,
            false,
        ),
        SettingsRow::Toggle(
            "Log FPS to console",
            "Prints the current frame rate once per second. Default: Off.",
            "printFPS:",
            picker_settings.print_fps,
            true,
        ),
    ];
    graphics_rows.push(SettingsRow::Toggle(
        "Show slide to unlock",
        "Shows the old iPhone lock screen before the game starts.",
        "showLockScreen:",
        picker_settings.show_lock_screen,
        true,
    ));
    if show_fullscreen_row {
        graphics_rows.push(SettingsRow::Toggle(
            "Keep aspect ratio on resize",
            "On desktop, keep the game’s proportions when resizing the window instead of stretching the image.",
            "preserveAspectRatio:",
            picker_settings.preserve_aspect_ratio,
            true,
        ));
    }
    sections.push(("GRAPHICS", graphics_rows));
    sections.push((
        "PERFORMANCE DISPLAY",
        vec![
            SettingsRow::Toggle(
                "Performance display",
                "Shows performance information such as FPS while the game runs.",
                "showFPS:",
                show_fps,
                true,
            ),
            SettingsRow::Segmented(
                "Display mode",
                "Choose how much performance information appears on screen. Title bar is only useful on desktop.",
                overlay_mode_options,
            ),
            SettingsRow::Segmented(
                "Screen corner",
                "Choose where the on-screen performance display appears.",
                &[
                    ("Top\nLeft", "overlayCornerTopLeft"),
                    ("Top\nRight", "overlayCornerTopRight"),
                    ("Bottom\nRight", "overlayCornerBottomRight"),
                    ("Bottom\nLeft", "overlayCornerBottomLeft"),
                ],
            ),
        ],
    ));
    let input_rows = vec![
        SettingsRow::Segmented(
            "Controller to touch",
            "Default: App profile (off unless it defines mappings). On uses the settings below; Off disables profile mappings.",
            &[
                ("App\ndefault", "controllerToTouchDefault"),
                ("On", "controllerToTouchOn"),
                ("Off", "controllerToTouchOff"),
            ],
        ),
        manual_value_row(
            picker_settings,
            MANUAL_DEADZONE,
            "Controller deadzone".to_string(),
            manual_screen_width,
            manual_screen_height,
            manual_value_enabled(MANUAL_DEADZONE, picker_settings),
            true,
        ),
        manual_value_row(
            picker_settings,
            MANUAL_X_TILT_RANGE,
            "Tilt X range".to_string(),
            manual_screen_width,
            manual_screen_height,
            picker_settings.analog_stick_tilt_controls,
            false,
        ),
        manual_value_row(
            picker_settings,
            MANUAL_Y_TILT_RANGE,
            "Tilt Y range".to_string(),
            manual_screen_width,
            manual_screen_height,
            picker_settings.analog_stick_tilt_controls,
            false,
        ),
        manual_value_row(
            picker_settings,
            MANUAL_X_TILT_OFFSET,
            "Tilt X offset".to_string(),
            manual_screen_width,
            manual_screen_height,
            picker_settings.analog_stick_tilt_controls,
            false,
        ),
        manual_value_row(
            picker_settings,
            MANUAL_Y_TILT_OFFSET,
            "Tilt Y offset".to_string(),
            manual_screen_width,
            manual_screen_height,
            picker_settings.analog_stick_tilt_controls,
            false,
        ),
    ];
    sections.push(("INPUT", input_rows));
    sections.push((
        "CORRUPTION",
        {
            let mut rows = vec![
            SettingsRow::Segmented(
                "Corruption engine",
                "Changes a few bytes of live game memory.\nPros: fun for glitch hunting.\nCons: glitches and crashes.\nConflicts with: none known.",
                &[("Off", "corruptionOff"), ("On", "corruptionOn")],
            ),
            SettingsRow::Segmented(
                "Startup delay",
                "Wait this long after the game first runs before corruption starts. The timer pauses while the game is not running.",
                &[("0s", "corruptionStartupImmediate"), ("5s", "corruptionStartup5"), ("15s", "corruptionStartup15"), ("30s", "corruptionStartup30")],
            ),
            SettingsRow::Segmented(
                "Cooldown",
                "Wait this long between corruption bursts while the game is running.",
                &[("0.5s", "corruptionCooldownHalf"), ("1s", "corruptionCooldown1"), ("5s", "corruptionCooldown5"), ("10s", "corruptionCooldown10")],
            ),
            ];
            let enabled = picker_settings.corruption_mode == CorruptionMode::Corrupt;
            rows.extend([
                manual_value_row(
                    picker_settings,
                    MANUAL_CORRUPTION_INTENSITY,
                    "Bytes per burst".to_string(),
                    manual_screen_width,
                    manual_screen_height,
                    enabled,
                    true,
                ),
                manual_value_row(
                    picker_settings,
                    MANUAL_CORRUPTION_MAX_OFFSET,
                    "Maximum allocation offset".to_string(),
                    manual_screen_width,
                    manual_screen_height,
                    enabled,
                    false,
                ),
                manual_value_row(
                    picker_settings,
                    MANUAL_CORRUPTION_SEED,
                    "Random seed".to_string(),
                    manual_screen_width,
                    manual_screen_height,
                    enabled,
                    true,
                ),
            ]);
            rows
        },
    ));
    sections.push((
        "DEVICE",
        vec![
            SettingsRow::DeviceDropdown(
                "Device model",
                "Choose which iPhone, iPad, or iPod touch model the game sees. Some games only support certain models.",
            ),
            SettingsRow::LanguageDropdown(
                "Language",
                "Choose the language order reported to the game. The game decides which languages it supports.",
            ),
            SettingsRow::DateDropdown(
                language.text(Text::Date),
                language.text(Text::DateHint),
            ),
        ],
    ));
    sections.push((
        "EMULATION",
        vec![
            SettingsRow::MemoryLimitDropdown(
                "RAM Limiter",
                "Caps game memory. Default follows the Device model.\nPros: tests low-memory behavior.\nCons: games may crash when the cap is hit.\nConflicts with: none known.",
            ),
            SettingsRow::Toggle(
                "Debug log",
                "Shows extra debug messages in the log.\nPros: more detail when diagnosing problems.\nCons: can create very large logs.\nConflicts with: none known.",
                "debugLog:",
                picker_settings.debug_log.unwrap_or(false),
                true,
            ),
            SettingsRow::SpeedDropdown(
                language.text(Text::GameSpeed),
                "Default uses the app's speed. Choose 1x for normal timing. Other speeds affect timers, the FPS limit and audio sync.",
            ),
            SettingsRow::LogFilterDropdown(
                "Select log",
                "Choose which log messages are shown. Default keeps the normal log; the other choices narrow it or show specific diagnostics.",
            ),
            SettingsRow::Toggle(
                "Cheat Engine",
                "Allows the in-game trainer to be used where a game expects one. Leave off unless a game needs it.",
                "cheatEngine:",
                picker_settings.cheat_engine,
                true,
            ),
            SettingsRow::Toggle(
                "Quick menu",
                "Shows a pause button in the top-left corner while an app runs. It opens a menu for the settings worth changing mid-game and an Exit button that returns to the picker.",
                "quickMenu:",
                picker_settings.quick_menu,
                true,
            ),
            SettingsRow::Toggle(
                "Network access",
                "Lets the game use the network.\nPros: needed by online features.\nCons: games can wait on servers that no longer exist.\nConflicts with: none known.",
                "network:",
                picker_settings.network,
                true,
            ),
            SettingsRow::Toggle(
                "Local Game Center sign-in",
                "Tells the game that a local player is signed in. Online Game Center services are not provided.",
                "gameCenterAuthenticated:",
                picker_settings.game_center_authenticated,
                true,
            ),
        ],
    ));
    sections.push((
        "DEBUGGING",
        vec![
            SettingsRow::Toggle(
                "Error popups",
                "Show error dialogs or log errors only. Default: Show.",
                "popupErrors:",
                picker_settings.popup_errors,
                true,
            ),
            SettingsRow::Toggle(
                "Trace GL errors",
                "Logs where OpenGL errors occur.\nPros: helps find graphics bugs.\nCons: changes what glGetError() returns to the game.\nConflicts with: none known.",
                "traceGLErrors:",
                picker_settings.trace_gl_errors,
                true,
            ),
            SettingsRow::Toggle(
                "Trace GL draws",
                "Logs draw state for debugging. May create large logs and cache up to 16 MiB.",
                "traceGLDraws:",
                picker_settings.trace_gl_draws,
                true,
            ),
        ],
    ));
    sections.push((
        "HACKS",
        vec![
            SettingsRow::Toggle(
                language.text(Text::Asphalt8MoneyHack),
                "Gives the player plenty of in-game money.\nPros: skip grinding.\nCons: changes game progress.\nConflicts with: none known.",
                "a8Money:",
                picker_settings.a8_money.unwrap_or(false),
                true,
            ),
            SettingsRow::Toggle(
                language.text(Text::GrannyInvincible),
                "Makes the player invulnerable.\nPros: explore without taking damage.\nCons: changes gameplay.\nConflicts with: none known.",
                "grannyInvincible:",
                picker_settings.granny_invincible.unwrap_or(false),
                true,
            ),
            SettingsRow::Toggle(
                language.text(Text::FruitNinjaInvincible),
                "Prevents bombs and missed fruit from ending a round.\nPros: runs last longer.\nCons: changes gameplay.\nConflicts with: none known.",
                "fruitNinjaInvincible:",
                picker_settings.fruit_ninja_invincible.unwrap_or(false),
                true,
            ),
        ],
    ));
    if cfg!(target_os = "android") {
        sections.push((
            "GENERAL",
            vec![
                SettingsRow::UiLanguageDropdown(
                    "Launcher language",
                    "Language of this launcher. Automatic follows the system language.",
                ),
            ],
        ));
    }
    // The actions that undo something sit last, on their own, in red.
    sections.push((
        "RESET",
        vec![SettingsRow::Button {
            title: "Reset all settings",
            selector: "resetSettingsTapped",
        }],
    ));

    // Page 0 lists the categories (iOS 6 Settings style); each section above
    // becomes the page one category opens.
    let reset_rows = sections.pop().expect("the reset section is last").1;
    sections.sort_by_key(|(header, _)| {
        SETTINGS_CATEGORIES
            .iter()
            .position(|(h, _, _)| h == header)
            .unwrap_or(usize::MAX)
    });
    let mut category_rows = Vec::new();
    let mut page_titles = vec![language.text(Text::Settings).to_string()];
    let mut pages: Vec<(usize, &'static str, Vec<SettingsRow>)> = Vec::new();
    for (index, (header, rows)) in sections.into_iter().enumerate() {
        let (_, title, icon) = SETTINGS_CATEGORIES
            .iter()
            .find(|(h, _, _)| *h == header)
            .expect("every settings section is a category");
        let title = settings_category_title(language, title);
        category_rows.push(SettingsRow::Category(title, icon, (index + 1) as NSInteger));
        page_titles.push(title.to_string());
        pages.push((index + 1, "", rows));
    }
    if cfg!(target_os = "android") {
        category_rows.push(SettingsRow::Category(
            language.text(Text::SoftwareUpdate),
            "software-update",
            SETTINGS_SOFTWARE_UPDATE_TAG,
        ));
    }
    let mut sections = vec![(0, "", category_rows), (0, "", reset_rows)];
    sections.extend(pages);

    let side = SETTINGS_ROW_SIDE_INSET;
    let mut scale_hack_buttons: Vec<id> = Vec::new();
    let mut orientation_buttons: Vec<id> = Vec::new();
    let mut device_dropdown: Option<SettingsDropdown> = None;
    let mut language_dropdown: Option<SettingsDropdown> = None;
    let mut renderer_dropdown: Option<SettingsDropdown> = None;
    let mut ui_language_dropdown: Option<SettingsDropdown> = None;
    let mut speed_dropdown: Option<SettingsDropdown> = None;
    let mut log_filter_dropdown: Option<SettingsDropdown> = None;
    let mut memory_limit_dropdown: Option<SettingsDropdown> = None;
    let mut date_dropdown: Option<SettingsDropdown> = None;
    let mut overlay_mode_buttons = Vec::new();
    let mut overlay_corner_buttons = Vec::new();
    let mut corruption_mode_buttons = Vec::new();
    let mut corruption_startup_delay_buttons = Vec::new();
    let mut corruption_cooldown_buttons = Vec::new();
    let mut gles2_mode_buttons = Vec::new();
    let mut vsync_buttons = Vec::new();
    let mut gles3_buttons = Vec::new();
    let mut present_mode_buttons = Vec::new();
    let mut texture_filter_buttons = Vec::new();
    let mut present_rotate_buttons = Vec::new();
    let mut controller_to_touch_buttons = Vec::new();
    let mut toggle_switches: Vec<(&'static str, id)> = Vec::new();
    let mut manual_value_fields = Vec::new();
    let mut scroll_items: Vec<(id, CGFloat, CGFloat)> = Vec::new();

    let mut y: CGFloat = SETTINGS_TOP_PADDING;
    let mut current_page = 0;
    let category_page_count = sections.iter().map(|section| section.0).max().unwrap_or(0);
    let value_blue = classic::rgb(env, classic::VALUE);
    let mut pending_options: Vec<PendingOptionPage> = Vec::new();
    let mut option_values: Vec<(id, Vec<id>, Vec<String>)> = Vec::new();
    let mut option_checks: Vec<(id, id)> = Vec::new();
    let mut page_parents = vec![0usize; page_titles.len()];
    // (number of scroll_items, content height) at the end of each page.
    let mut page_ends: Vec<(usize, CGFloat)> = Vec::new();
    for (page_index, header, rows) in sections {
        if page_index != current_page {
            page_ends.push((scroll_items.len(), y));
            current_page = page_index;
            y = SETTINGS_TOP_PADDING;
        }
        if !header.is_empty() {
        let header_label = new_label(
            env,
            rect(85.0, status_offset, width - 170.0, SETTINGS_NAV_BAR_HEIGHT),
            header,
            20.0,
            true,
            gray_text,
        );
        classic::etch(env, header_label, true);
        () = msg![env; scroll addSubview:header_label];
        scroll_items.push((header_label, y, y + 23.0));
        y += SETTINGS_HEADER_HEIGHT;
        }

        let row_heights: Vec<CGFloat> = rows
            .iter()
            .map(|row| settings_row_height(env, row, inner_width))
            .collect();
        let group_height: CGFloat = row_heights.iter().sum();
        let outline_color = ui_color(env, 0.66, 0.67, 0.69, 1.0);
        let outline = new_view(
            env,
            rect(
                SETTINGS_GROUP_INSET - 1.0,
                y - 1.0,
                inner_width + 2.0,
                group_height + 2.0,
            ),
            outline_color,
        );
        let outline_layer: id = msg![env; outline layer];
        () = msg![env; outline_layer setCornerRadius:(11.0 as CGFloat)];
        () = msg![env; scroll addSubview:outline];
        scroll_items.push((outline, y, y + group_height));
        let group = new_view(
            env,
            rect(SETTINGS_GROUP_INSET, y, inner_width, group_height),
            cell_fill,
        );
        let group_layer: id = msg![env; group layer];
        () = msg![env; group_layer setCornerRadius:(10.0 as CGFloat)];
        () = msg![env; scroll addSubview:group];
        scroll_items.push((group, y, y + group_height));

        let row_count = rows.len();
        let mut row_y: CGFloat = 0.0;
        for (index, row) in rows.iter().enumerate() {
            let row_height = row_heights[index];
            match row.clone() {
                SettingsRow::Segmented(title, description, buttons) => {
                    // A value row; the choices live on a page of their own.
                    let option_page = category_page_count + 1 + pending_options.len();
                    let entries = buttons.iter().map(|&(t, sel)| (t.to_string(), sel, 0)).collect();
                    let label_view = new_label(
                        env,
                        rect(side, row_y, inner_width * 0.5 - side, row_height),
                        title,
                        16.0,
                        true,
                        black,
                    );
                    () = msg![env; label_view setTextAlignment:UITextAlignmentLeft];
                    () = msg![env; group addSubview:label_view];
                    let value_label = new_label(
                        env,
                        rect(inner_width * 0.5, row_y, inner_width * 0.5 - 34.0, row_height),
                        "",
                        16.0,
                        false,
                        value_blue,
                    );
                    () = msg![env; value_label setTextAlignment:UITextAlignmentRight];
                    () = msg![env; group addSubview:value_label];
                    pending_options.push(PendingOptionPage {
                        page: option_page,
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries,
                        kind: None,
                        value: value_label,
                        row_button: nil,
                        input: None,
                    });
                    let chevron = new_label(
                        env,
                        rect(inner_width - 34.0, row_y, 24.0, row_height),
                        "\u{203A}",
                        26.0,
                        false,
                        gray_text,
                    );
                    () = msg![env; chevron setTextAlignment:UITextAlignmentRight];
                    () = msg![env; group addSubview:chevron];
                    let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
                    () = msg![env; button setFrame:(rect(0.0, row_y, inner_width, row_height))];
                    () = msg![env; button setTag:(option_page as NSInteger)];
                    let action_sel =
                        env.objc.lookup_selector_or_register("settingsOpenPage:", &mut env.mem);
                    () = msg![env; button addTarget:delegate
                                             action:action_sel
                                   forControlEvents:UIControlEventTouchUpInside];
                    () = msg![env; group addSubview:button];
                    let _ = description;
                }
                SettingsRow::DeviceDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = device_model_dropdown_spec(language);
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(0),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::LanguageDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = language_dropdown_spec(language);
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(1),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::UiLanguageDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = ui_language_dropdown_spec(language);
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(2),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::SpeedDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = speed_dropdown_spec(language);
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(6),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::LogFilterDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = log_filter_dropdown_spec(language);
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(5),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::MemoryLimitDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = memory_limit_dropdown_spec(language);
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(3),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::DateDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = date_dropdown_spec(language);
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(7),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::RendererDropdown(title, description) => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let spec = renderer_mode_dropdown_spec();
                    let item_selector = spec.item_selector;
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description: description.to_string(),
                        entries: spec
                            .entries
                            .into_iter()
                            .map(|(t, tag)| (t, item_selector, tag))
                            .collect(),
                        kind: Some(4),
                        value: value_label,
                        row_button,
                        input: None,
                    });
                }
                SettingsRow::Toggle(title, description, selector_name, default_state, enabled) => {
                    // Keep every switch the same size; the title gives way to
                    // it, while the description runs the full width under the
                    // title instead of being squeezed into a narrow column.
                    let switch_width: CGFloat = classic::SWITCH_WIDTH;
                    let title_width = inner_width - 2.0 * side - switch_width - 8.0;
                    let description_width = inner_width - 2.0 * side;
                    let title_height = settings_text_height(env, title, 16.0, title_width);
                    let band_height = title_height.max(27.0);
                    let description_height = settings_text_height(
                        env,
                        description,
                        SETTINGS_DESCRIPTION_FONT_SIZE,
                        description_width,
                    );
                    let title_view = new_setting_title_label(
                        env,
                        rect(side, row_y + 8.0, title_width, title_height),
                        title,
                        16.0,
                        black,
                    );
                    () = msg![env; group addSubview:title_view];
                    let description_view = new_setting_description_label(
                        env,
                        rect(
                            side,
                            row_y + 8.0 + band_height + 4.0,
                            description_width,
                            description_height,
                        ),
                        description,
                        gray_text,
                    );
                    () = msg![env; group addSubview:description_view];

                    let selector = env.objc.lookup_selector_or_register(selector_name, &mut env.mem);
                    let switch = classic::make_switch(
                        env,
                        delegate,
                        rect(inner_width - side - switch_width, row_y + 8.0, switch_width, band_height),
                        &switch_images,
                        localized,
                        selector,
                        default_state,
                        enabled,
                    );
                    let name = ns_string::from_rust_string(env, title.to_string());
                    () = msg![env; switch setAccessibilityLabel:name];
                    release(env, name);
                    () = msg![env; group addSubview:switch];
                    toggle_switches.push((selector_name, switch));
                }
                SettingsRow::Button { title, selector } => {
                    let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
                    () = msg![env; button setFrame:(rect(side, row_y, inner_width - 2.0 * side, row_height))];
                    let clear: id = msg_class![env; UIColor clearColor];
                    () = msg![env; button setBackgroundColor:clear];
                    let text = ns_string::from_rust_string(env, title.to_string());
                    () = msg![env; button setTitle:text forState:UIControlStateNormal];
                    release(env, text);
                    let red = ui_color(env, 0.88, 0.18, 0.20, 1.0);
                    () = msg![env; button setTitleColor:red forState:UIControlStateNormal];
                    // FIXME: manually calling layoutSubviews shouldn't be
                    // needed?
                    () = msg![env; button layoutSubviews];
                    let label: id = msg![env; button titleLabel];
                    let font: id = msg_class![env; UIFont systemFontOfSize:(16.0 as CGFloat)];
                    () = msg![env; label setFont:font];
                    () = msg![env; label setTextAlignment:UITextAlignmentCenter];
                    let selector = env.objc.lookup_selector(selector).unwrap();
                    () = msg![env; button addTarget:delegate
                action:selector
                forControlEvents:UIControlEventTouchUpInside];
                    () = msg![env; group addSubview:button];
                }
                SettingsRow::ManualValue {
                    title,
                    description,
                    tag,
                    value,
                    enabled,
                    text_keyboard,
                } => {
                    let (value_label, row_button) = dropdown_value_row(
                        env,
                        delegate,
                        group,
                        [inner_width, side, row_y, row_height],
                        &title,
                        category_page_count + 1 + pending_options.len(),
                        [black, value_blue, gray_text],
                    );
                    let text = ns_string::from_rust_string(env, value.clone());
                    () = msg![env; value_label setText:text];
                    release(env, text);
                    pending_options.push(PendingOptionPage {
                        page: category_page_count + 1 + pending_options.len(),
                        parent: current_page,
                        title: title.to_string(),
                        description,
                        entries: Vec::new(),
                        kind: None,
                        value: value_label,
                        row_button,
                        input: Some((tag, value, enabled, text_keyboard)),
                    });
                }
                SettingsRow::Category(label_text, icon, tag) => {
                    let icon_image = settings_category_icon(env, icon);
                    classic::picture(
                        env,
                        group,
                        rect(side - 4.0, row_y + (row_height - 29.0) / 2.0, 29.0, 29.0),
                        icon_image,
                    );
                    let label_view = new_label(
                        env,
                        rect(side + 36.0, row_y, inner_width - side - 70.0, row_height),
                        label_text,
                        17.0,
                        true,
                        black,
                    );
                    () = msg![env; label_view setTextAlignment:UITextAlignmentLeft];
                    () = msg![env; group addSubview:label_view];
                    let chevron = new_label(
                        env,
                        rect(inner_width - 34.0, row_y, 24.0, row_height),
                        "\u{203A}",
                        26.0,
                        false,
                        gray_text,
                    );
                    () = msg![env; chevron setTextAlignment:UITextAlignmentRight];
                    () = msg![env; group addSubview:chevron];
                    let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
                    () = msg![env; button setFrame:(rect(0.0, row_y, inner_width, row_height))];
                    () = msg![env; button setTag:tag];
                    let action_sel =
                        env.objc.lookup_selector_or_register("settingsOpenPage:", &mut env.mem);
                    () = msg![env; button addTarget:delegate
                                             action:action_sel
                                   forControlEvents:UIControlEventTouchUpInside];
                    () = msg![env; group addSubview:button];
                }
            }
            row_y += row_height;
            // Hairline separator between rows, inset from the left like iOS.
            if index + 1 < row_count {
                let separator_color = classic::rgb(env, [183, 183, 183]);
                let separator = new_view(
                    env,
                    rect(0.0, row_y - 1.0, inner_width, 1.0),
                    separator_color,
                );
                () = msg![env; group addSubview:separator];
            }
        }
    }

    page_ends.push((scroll_items.len(), y));
    for pending in pending_options {
        let PendingOptionPage {
            page: option_page,
            parent,
            title,
            description,
            entries: buttons,
            kind,
            value: value_label,
            row_button,
            input,
        } = pending;
        y = SETTINGS_TOP_PADDING;
        if let Some((tag, value, enabled, text_keyboard)) = input {
            let outline_color = ui_color(env, 0.66, 0.67, 0.69, 1.0);
            let outline = new_view(
                env,
                rect(SETTINGS_GROUP_INSET - 1.0, y - 1.0, inner_width + 2.0, 46.0),
                outline_color,
            );
            let outline_layer: id = msg![env; outline layer];
            () = msg![env; outline_layer setCornerRadius:(11.0 as CGFloat)];
            () = msg![env; scroll addSubview:outline];
            scroll_items.push((outline, y, y + 44.0));
            let group = new_view(env, rect(SETTINGS_GROUP_INSET, y, inner_width, 44.0), cell_fill);
            let group_layer: id = msg![env; group layer];
            () = msg![env; group_layer setCornerRadius:(10.0 as CGFloat)];
            () = msg![env; scroll addSubview:group];
            scroll_items.push((group, y, y + 44.0));
            let field: id = msg_class![env; UITextField alloc];
            let field: id = msg![env; field initWithFrame:(rect(
                side,
                6.0,
                inner_width - 2.0 * side,
                32.0,
            ))];
            let value_text = ns_string::from_rust_string(env, value);
            () = msg![env; field setText:value_text];
            release(env, value_text);
            () = msg![env; field setTextColor:black];
            () = msg![env; field setTextAlignment:UITextAlignmentLeft];
            let field_font_size: CGFloat = if tag == MANUAL_CORRUPTION_SEED { 12.0 } else { 16.0 };
            let field_font: id = msg_class![env; UIFont systemFontOfSize:field_font_size];
            () = msg![env; field setFont:field_font];
            () = msg![env; field setTag:tag];
            () = msg![env; field setDelegate:delegate];
            () = msg![env; field setEnabled:enabled];
            () = msg![env; field setKeyboardType:(
                if text_keyboard {
                    UIKeyboardTypeNumbersAndPunctuation
                } else {
                    UIKeyboardTypeDefault
                }
            )];
            () = msg![env; field setReturnKeyType:UIReturnKeyDone];
            // The field's internal label otherwise starts at zero size.
            () = msg![env; field layoutSubviews];
            () = msg![env; group addSubview:field];
            let description_height = settings_text_height(
                env,
                &description,
                SETTINGS_DESCRIPTION_FONT_SIZE,
                inner_width - 2.0 * side,
            ) + 24.0;
            let description_view = new_setting_description_label(
                env,
                rect(
                    SETTINGS_GROUP_INSET + side,
                    y + 54.0,
                    inner_width - 2.0 * side,
                    description_height,
                ),
                &description,
                gray_text,
            );
            () = msg![env; scroll addSubview:description_view];
            scroll_items.push((description_view, y + 54.0, y + 54.0 + description_height));
            manual_value_fields.push((tag, field, description_view, value_label, row_button));
            y += 54.0 + description_height + 8.0;
            for (button_title, selector, left) in [
                (Text::Cancel, "settingsInputCancel:", SETTINGS_GROUP_INSET),
                (
                    Text::Done,
                    "settingsInputDone:",
                    SETTINGS_GROUP_INSET + inner_width / 2.0 + 4.0,
                ),
            ] {
                let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
                () = msg![env; button setFrame:(rect(left, y, inner_width / 2.0 - 4.0, 44.0))];
                () = msg![env; button setBackgroundColor:cell_fill];
                let button_layer: id = msg![env; button layer];
                () = msg![env; button_layer setCornerRadius:(10.0 as CGFloat)];
                let button_text = language.text(button_title).to_string();
                let text = ns_string::from_rust_string(env, button_text);
                () = msg![env; button setTitle:text forState:UIControlStateNormal];
                release(env, text);
                localized.button(button, button_title);
                () = msg![env; button setTitleColor:value_blue forState:UIControlStateNormal];
                () = msg![env; button layoutSubviews];
                let label: id = msg![env; button titleLabel];
                let font: id = msg_class![env; UIFont boldSystemFontOfSize:(17.0 as CGFloat)];
                () = msg![env; label setFont:font];
                () = msg![env; button setTag:tag];
                let action = env.objc.lookup_selector_or_register(selector, &mut env.mem);
                () = msg![env; button addTarget:delegate
                                         action:action
                               forControlEvents:UIControlEventTouchUpInside];
                () = msg![env; scroll addSubview:button];
                scroll_items.push((button, y, y + 44.0));
            }
            y += 44.0;
            debug_assert_eq!(option_page, page_titles.len());
            page_titles.push(title.to_string());
            page_parents.push(parent);
            page_ends.push((scroll_items.len(), y));
            continue;
        }
        let rows_height = buttons.len() as CGFloat * 44.0;
        let outline_color = ui_color(env, 0.66, 0.67, 0.69, 1.0);
        let outline = new_view(
            env,
            rect(SETTINGS_GROUP_INSET - 1.0, y - 1.0, inner_width + 2.0, rows_height + 2.0),
            outline_color,
        );
        let outline_layer: id = msg![env; outline layer];
        () = msg![env; outline_layer setCornerRadius:(11.0 as CGFloat)];
        () = msg![env; scroll addSubview:outline];
        scroll_items.push((outline, y, y + rows_height));
        let group = new_view(
            env,
            rect(SETTINGS_GROUP_INSET, y, inner_width, rows_height),
            cell_fill,
        );
        let group_layer: id = msg![env; group layer];
        () = msg![env; group_layer setCornerRadius:(10.0 as CGFloat)];
        () = msg![env; scroll addSubview:group];
        scroll_items.push((group, y, y + rows_height));
        let mut seg_buttons: Vec<id> = Vec::new();
        let mut titles: Vec<String> = Vec::new();
        let mut labels: Vec<id> = Vec::new();
        let mut checks: Vec<id> = Vec::new();
        for (i, (button_title, selector, tag)) in buttons.iter().enumerate() {
            let (button_title, selector, tag) = (button_title.as_str(), *selector, *tag);
            let row_top = i as CGFloat * 44.0;
            let label_view = new_label(
                env,
                rect(side, row_top, inner_width - side - 44.0, 44.0),
                &button_title,
                17.0,
                true,
                black,
            );
            () = msg![env; label_view setTextAlignment:UITextAlignmentLeft];
            () = msg![env; group addSubview:label_view];
            let check_picture = classic::check_image(env);
            let check = classic::picture(
                env,
                group,
                rect(inner_width - 40.0, row_top + 12.0, 20.0, 20.0),
                check_picture,
            );
            let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
            () = msg![env; button setFrame:(rect(0.0, row_top, inner_width, 44.0))];
            let choose = env.objc.lookup_selector_or_register(selector, &mut env.mem);
            () = msg![env; button addTarget:delegate
                                     action:choose
                           forControlEvents:UIControlEventTouchUpInside];
            let picked =
                env.objc.lookup_selector_or_register("settingsBack", &mut env.mem);
            () = msg![env; button addTarget:delegate
                                     action:picked
                           forControlEvents:UIControlEventTouchUpInside];
            () = msg![env; group addSubview:button];
            if i + 1 < buttons.len() {
                let separator_color = classic::rgb(env, [183, 183, 183]);
                let separator = new_view(
                    env,
                    rect(0.0, row_top + 43.0, inner_width, 1.0),
                    separator_color,
                );
                () = msg![env; group addSubview:separator];
            }
            () = msg![env; button setTag:tag];
            seg_buttons.push(button);
            titles.push(button_title.to_string());
            labels.push(label_view);
            checks.push(check);
            if kind.is_none() {
                option_checks.push((check, button));
            }
        }
        let description_height = settings_text_height(
            env,
            &description,
            SETTINGS_DESCRIPTION_FONT_SIZE,
            inner_width - 2.0 * side,
        );
        let description_view = new_setting_description_label(
            env,
            rect(
                SETTINGS_GROUP_INSET + side,
                y + rows_height + 10.0,
                inner_width - 2.0 * side,
                description_height,
            ),
            &description,
            gray_text,
        );
        () = msg![env; scroll addSubview:description_view];
        scroll_items.push((
            description_view,
            y + rows_height + 10.0,
            y + rows_height + 10.0 + description_height,
        ));
        y += rows_height + 10.0 + description_height;
        if let Some(kind) = kind {
            let dropdown = SettingsDropdown {
                value: value_label,
                labels,
                checks,
                items: seg_buttons,
            };
            match kind {
                0 => device_dropdown = Some(dropdown),
                1 => language_dropdown = Some(dropdown),
                2 => ui_language_dropdown = Some(dropdown),
                3 => memory_limit_dropdown = Some(dropdown),
                4 => {
                    () = msg![env; row_button setEnabled:renderer_mode_dropdown_enabled];
                    renderer_dropdown = Some(dropdown);
                }
                6 => speed_dropdown = Some(dropdown),
                5 => log_filter_dropdown = Some(dropdown),
                7 => date_dropdown = Some(dropdown),
                _ => unreachable!(),
            }
        } else {
        option_values.push((value_label, seg_buttons.clone(), titles));
                        match buttons[0].1 {
                            "scaleHackDefault" => scale_hack_buttons = seg_buttons,
                            "orientationDefault" => orientation_buttons = seg_buttons,
                            "overlayModeFull" => overlay_mode_buttons = seg_buttons,
                            "overlayCornerTopLeft" => overlay_corner_buttons = seg_buttons,
                            "corruptionOff" => corruption_mode_buttons = seg_buttons,
                            "corruptionStartupImmediate" => {
                                corruption_startup_delay_buttons = seg_buttons
                            }
                            "corruptionCooldownHalf" => corruption_cooldown_buttons = seg_buttons,
                            "gles2Off" => gles2_mode_buttons = seg_buttons,
                            "vsyncAuto" => vsync_buttons = seg_buttons,
                            "gles3Default" => gles3_buttons = seg_buttons,
                            "presentModeAuto" => present_mode_buttons = seg_buttons,
                            "textureFilterDefault" => texture_filter_buttons = seg_buttons,
                            "presentRotateDefault" => present_rotate_buttons = seg_buttons,
                            "controllerToTouchDefault" => controller_to_touch_buttons = seg_buttons,
                            _ => unreachable!(),
                        }

        }
        debug_assert_eq!(option_page, page_titles.len());
        page_titles.push(title.to_string());
        page_parents.push(parent);
        page_ends.push((scroll_items.len(), y));
    }
    let mut page_items: Vec<Vec<(id, CGFloat, CGFloat)>> = Vec::new();
    let mut page_heights: Vec<CGFloat> = Vec::new();
    let mut start = 0;
    for (end, page_y) in page_ends {
        page_items.push(scroll_items[start..end].to_vec());
        page_heights.push(page_y + 24.0);
        start = end;
    }
    // Footer with the build identifier, at the bottom of the categories.
    let footer_y = page_heights[0] - 24.0;
    let footer = new_label(
        env,
        rect(0.0, footer_y, width - SETTINGS_SCROLLBAR_WIDTH, 18.0),
        &format!("{} ({})", crate::DISPLAY_NAME, crate::COMMIT_HASH),
        12.0,
        false,
        gray_text,
    );
    () = msg![env; footer setTextAlignment:UITextAlignmentCenter];
    () = msg![env; scroll addSubview:footer];
    page_items[0].push((footer, footer_y, footer_y + 18.0));
    page_heights[0] += 30.0;
    // Only the categories show until one is opened.
    for page in &page_items[1..] {
        for &(view, _, _) in page {
            () = msg![env; view setHidden:true];
        }
    }
    let scroll_items = page_items[0].clone();
    // Content width must match the scroll view's width: wider content
    // would give the list a sideways scroll range.
    let content_size = CGSize { width: width - SETTINGS_SCROLLBAR_WIDTH, height: page_heights[0] };
    () = msg![env; scroll setContentSize:content_size];

    SettingsStuff {
        dimmer,
        main_view: settings_view,
        scroll_view: scroll,
        scroll_items,
        page_items,
        page_heights,
        page_titles,
        back_label: language.text(Text::Back),
        current_page: 0,
        page_parents,
        option_values,
        option_checks,
        title_label: title,
        back_button: back_btn,
        done_button: done,
        full_height,
        scroll_origin_y: SETTINGS_NAV_BAR_HEIGHT + status_offset,
        scrollbar_thumb,
        scrollbar_x,
        list_top,
        list_height,
        scale_hack_buttons: scale_hack_buttons.try_into().unwrap(),
        orientation_buttons: orientation_buttons.try_into().unwrap(),
        overlay_mode_buttons,
        overlay_corner_buttons,
        corruption_mode_buttons,
        corruption_startup_delay_buttons,
        corruption_cooldown_buttons,
        gles2_mode_buttons,
        vsync_buttons,
        gles3_buttons,
        present_mode_buttons,
        texture_filter_buttons,
        present_rotate_buttons,
        controller_to_touch_buttons,
        toggle_switches,
        manual_value_fields,
        device_dropdown: device_dropdown
            .expect("the settings screen always has a device model row"),
        language_dropdown: language_dropdown
            .expect("the settings screen always has a language row"),
        renderer_dropdown: renderer_dropdown
            .expect("the settings screen always has a renderer mode row"),
        ui_language_dropdown,
        speed_dropdown: speed_dropdown.expect("Emulation has a Game speed row"),
        log_filter_dropdown: log_filter_dropdown.expect("Emulation has a Select log row"),
        date_dropdown: date_dropdown.expect("Device has a date row"),
        memory_limit_dropdown: memory_limit_dropdown
            .expect("the settings screen always has a RAM limiter row"),
    }
}

/// Sentinel button tags for the device-model dropdown. Model buttons use their
/// picker tag (`DeviceFamily::tag`, at most 20) as their tag, so the sentinels
/// are placed well above that range.
const DEVICE_TAG_DEFAULT: NSInteger = 1000;
const DEVICE_TAG_AUTO: NSInteger = 1001;

/// How many rows of the device-model dropdown are visible at once before the
/// list has to be scrolled.
const DEVICE_MENU_VISIBLE_ITEMS: usize = 6;
/// Width of the scrollbar down the right edge of the settings list.
const SETTINGS_SCROLLBAR_WIDTH: CGFloat = 10.0;
/// How wide the scrollbar's touch area is. The visible track stays
/// narrow, but the strip you can grab is wider so it is easy to hit
/// on a phone.
const SETTINGS_SCROLLBAR_HIT_WIDTH: CGFloat = 28.0;

/// The choices shown in the device-model dropdown, in display order, as
/// `(title, tag)` pairs: "Default" (no override), "Auto" (match host screen),
/// then one entry per [crate::window::DeviceFamily] in `ALL_SELECTABLE` order.
/// Model titles include portrait pixel resolution and use each model's own
/// picker tag, so saved settings survive changes to the display order.
fn device_model_entries(language: Language) -> Vec<(String, NSInteger)> {
    use crate::window::DeviceFamily;
    let mut entries: Vec<(String, NSInteger)> = Vec::new();
    entries.push((language.text(Text::Default).to_owned(), DEVICE_TAG_DEFAULT));
    entries.push((language.text(Text::Auto).to_owned(), DEVICE_TAG_AUTO));
    for family in DeviceFamily::ALL_SELECTABLE {
        let Some(tag) = family.tag() else {
            continue;
        };
        entries.push((device_model_resolution_label(family), tag as NSInteger));
    }
    entries
}

fn device_model_resolution_label(family: &crate::window::DeviceFamily) -> String {
    let (width, height) = family.portrait_size();
    let scale = family.scale_factor() as u32;
    format!(
        "{} ({}x{}px)",
        family.display_name(),
        width * scale,
        height * scale
    )
}

/// The spec of the "Device model" dropdown.
fn device_model_dropdown_spec(language: Language) -> DropdownSpec {
    DropdownSpec {
        entries: device_model_entries(language),
        item_selector: "deviceModel:",
    }
}

/// The languages offered by the "Language" dropdown, as `(title, value)`.
/// `value` is what `--preferred-languages=` gets. `None` means "Auto": no
/// override, so the game sees the host's own language settings. English is
/// the fallback.
const LANGUAGE_CHOICES: &[(Text, Option<&str>)] = &[
    (Text::Auto, None),
    (Text::English, Some("en")),
    (Text::Russian, Some("ru,en")),
    (Text::German, Some("de,en")),
    (Text::French, Some("fr,en")),
    (Text::Spanish, Some("es,en")),
    (Text::Italian, Some("it,en")),
    (Text::Portuguese, Some("pt,en")),
    (Text::Dutch, Some("nl,en")),
    (Text::Swedish, Some("sv,en")),
    (Text::Danish, Some("da,en")),
    (Text::Norwegian, Some("no,en")),
    (Text::Finnish, Some("fi,en")),
    (Text::Turkish, Some("tr,en")),
    (Text::Japanese, Some("ja,en")),
    (Text::Chinese, Some("zh-Hans,zh,en")),
];

const RENDERER_MODE_ANGLE_TAG: NSInteger = 2000;
const RENDERER_MODE_NATIVE_GLES_TAG: NSInteger = 2001;

fn renderer_mode_dropdown_spec() -> DropdownSpec {
    DropdownSpec {
        entries: vec![
            ("ANGLE".to_string(), RENDERER_MODE_ANGLE_TAG),
            ("Native GLES".to_string(), RENDERER_MODE_NATIVE_GLES_TAG),
        ],
        item_selector: "rendererMode:",
    }
}

fn renderer_mode_tag(mode: RendererMode) -> i32 {
    match mode {
        RendererMode::Angle => RENDERER_MODE_ANGLE_TAG as i32,
        RendererMode::NativeGles => RENDERER_MODE_NATIVE_GLES_TAG as i32,
    }
}

fn renderer_mode_from_tag(tag: Option<i32>) -> RendererMode {
    match tag.map(|tag| tag as NSInteger) {
        Some(RENDERER_MODE_NATIVE_GLES_TAG) => RendererMode::NativeGles,
        _ => RendererMode::Angle,
    }
}

/// Human-readable renderer mode label for the selected dropdown item.
fn renderer_mode_label_for_tag(tag: Option<i32>) -> String {
    match renderer_mode_from_tag(tag) {
        RendererMode::Angle => "ANGLE",
        RendererMode::NativeGles => "Native GLES",
    }
    .to_string()
}

/// The spec of the "Language" dropdown.
fn language_dropdown_spec(language: Language) -> DropdownSpec {
    DropdownSpec {
        entries: LANGUAGE_CHOICES
            .iter()
            .enumerate()
            .map(|(idx, &(title, _))| (language.text(title).to_owned(), idx as NSInteger))
            .collect(),
        item_selector: "language:",
    }
}

fn log_filter_dropdown_spec(language: Language) -> DropdownSpec {
    DropdownSpec {
        entries: crate::log::LogFilter::ALL
            .iter()
            .map(|&mode| (log_filter_title(language, mode).to_owned(), mode as NSInteger))
            .collect(),
        item_selector: "logFilter:",
    }
}

fn ui_language_dropdown_spec(language: Language) -> DropdownSpec {
    DropdownSpec {
        entries: LanguagePreference::ALL
            .iter()
            .map(|&preference| (language.text(preference.title()).to_owned(), preference as NSInteger))
            .collect(),
        item_selector: "uiLanguage:",
    }
}

/// The spec of the "RAM Limiter" dropdown: the presets, then a "Custom…" row
/// at the bottom that opens the size keypad.
fn memory_limit_dropdown_spec(language: Language) -> DropdownSpec {
    DropdownSpec {
        entries: MEMORY_LIMIT_CHOICES
            .iter()
            .enumerate()
            .map(|(idx, choice)| (memory_limit_label(language, *choice), idx as NSInteger))
            .chain(std::iter::once((
                language.text(Text::Custom).to_owned(),
                MEMORY_LIMIT_CUSTOM_TAG as NSInteger,
            )))
            .collect(),
        item_selector: "memoryLimit:",
    }
}

/// The button title of the language dropdown for the chosen tag.
fn language_label_for_tag(language: Language, tag: Option<i32>) -> &'static str {
    let idx = tag.unwrap_or(0) as usize;
    language.text(LANGUAGE_CHOICES.get(idx).map_or(Text::Auto, |choice| choice.0))
}

/// The launch argument for the chosen language, or `None` for "Auto".
fn language_argument(tag: Option<i32>) -> Option<String> {
    let idx = tag?;
    let &(_, codes) = LANGUAGE_CHOICES.get(idx as usize)?;
    codes.map(|codes| format!("--preferred-languages={codes}"))
}

/// Human-readable label for a device-model choice tag, used as the dropdown
/// button title.
fn device_model_label_for_tag(language: Language, tag: Option<i32>) -> String {
    use crate::window::DeviceFamily;
    match tag.map(|t| t as NSInteger) {
        None | Some(DEVICE_TAG_DEFAULT) => language.text(Text::Default).to_owned(),
        Some(DEVICE_TAG_AUTO) => language.text(Text::Auto).to_owned(),
        Some(idx) => DeviceFamily::for_tag(idx as usize)
            .map(|family| device_model_resolution_label(&family))
            .unwrap_or_else(|| language.text(Text::Default).to_owned()),
    }
}

/// Re-reads the apps directory and redraws the icon grid to match. The current
/// page is kept if it still exists. If the directory can't be read, nothing
/// changes. Returns the new number of pages, for the page dots.
fn reload_app_grid(
    env: &mut Environment,
    grid: &mut IconGridStuff,
    apps: &mut Result<Vec<AppInfo>, AppListError>,
    current_page: &mut usize,
    apps_dir: &Path,
) -> usize {
    let mut new_apps = match enumerate_apps(apps_dir) {
        Ok(new_apps) => new_apps,
        Err(e) => {
            log!("Warning: couldn't reload the apps directory: {}", e);
            return grid.pages.len();
        }
    };
    grid.arrange(&new_apps, apps_dir);
    if *current_page >= grid.pages.len() {
        *current_page = grid.pages.len() - 1;
    }
    let visible = grid.visible;
    update_icon_grid(env, grid, &mut new_apps, *current_page, visible);
    *apps = Ok(new_apps);
    grid.pages.len()
}

/// Width and height of the delete dialog's box, and the height of its row of
/// buttons at the bottom.
const DELETE_DIALOG_WIDTH: CGFloat = 284.0;
const DELETE_DIALOG_HEIGHT: CGFloat = 166.0;
const DELETE_DIALOG_BUTTON_HEIGHT: CGFloat = 44.0;

/// The confirmation shown after a long press on an app icon.
struct DeleteDialog {
    /// Covers the picker. Tapping it cancels.
    dimmer: id,
    /// The alert box, with its title, message and buttons.
    panel: id,
    /// The dialog's title, set each time it opens.
    title: id,
    /// The explanatory line under the title.
    message: id,
    /// The action buttons.
    cancel: id,
    confirm: id,
}

/// Builds one button of an alert box.
fn make_alert_button(
    env: &mut Environment,
    delegate: id,
    frame: CGRect,
    title: &str,
    finish: classic::Finish,
    bold: bool,
    selector: &str,
) -> id {
    let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; button setFrame:frame];
    let clear: id = msg_class![env; UIColor clearColor];
    () = msg![env; button setBackgroundColor:clear];
    let text = ns_string::from_rust_string(env, title.to_string());
    () = msg![env; button setTitle:text forState:UIControlStateNormal];
    release(env, text);
    let white: id = msg_class![env; UIColor whiteColor];
    () = msg![env; button setTitleColor:white forState:UIControlStateNormal];
    // FIXME: manually calling layoutSubviews shouldn't be needed?
    () = msg![env; button layoutSubviews];
    let label: id = msg![env; button titleLabel];
    let font: id = if bold {
        msg_class![env; UIFont boldSystemFontOfSize:(17.0 as CGFloat)]
    } else {
        msg_class![env; UIFont systemFontOfSize:(17.0 as CGFloat)]
    };
    () = msg![env; label setFont:font];
    classic::button(env, button, finish, 6.0);
    classic::etch(env, label, false);
    let sel = env.objc.lookup_selector_or_register(selector, &mut env.mem);
    () = msg![env; button addTarget:delegate
                             action:sel
                   forControlEvents:UIControlEventTouchUpInside];
    button
}

/// Builds an alert dialog matching the old-iOS Settings screen: a white
/// grouped card with a soft gray outline, separators, and blue/red text actions.
/// [set_dialog_content] fills in the text when it opens, so the title, message
/// and confirm button are deliberately left empty here.
#[allow(clippy::too_many_arguments)]
fn make_delete_dialog(
    env: &mut Environment,
    delegate: id,
    main_view: id,
    screen_size: CGSize,
    cancel_selector: &str,
    confirm_selector: &str,
    localized: &mut LocalizedViews,
) -> DeleteDialog {
    let dimmer: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; dimmer setFrame:(rect(0.0, 0.0, screen_size.width, screen_size.height))];
    let dim_color = ui_color(env, 0.0, 0.0, 0.0, 0.4);
    () = msg![env; dimmer setBackgroundColor:dim_color];
    let cancel_sel = env.objc.lookup_selector_or_register(cancel_selector, &mut env.mem);
    () = msg![env; dimmer addTarget:delegate
                             action:cancel_sel
                   forControlEvents:UIControlEventTouchUpInside];
    () = msg![env; dimmer setHidden:true];
    () = msg![env; main_view addSubview:dimmer];

    let panel_frame = rect(
        (screen_size.width - DELETE_DIALOG_WIDTH) / 2.0,
        (screen_size.height - DELETE_DIALOG_HEIGHT) / 2.0,
        DELETE_DIALOG_WIDTH,
        DELETE_DIALOG_HEIGHT,
    );
    let white: id = msg_class![env; UIColor whiteColor];
    let panel = classic::alert_panel(env, panel_frame);
    () = msg![env; panel setHidden:true];
    () = msg![env; main_view addSubview:panel];

    let title = new_label(
        env,
        rect(12.0, 14.0, DELETE_DIALOG_WIDTH - 24.0, 44.0),
        "",
        17.0,
        true,
        white,
    );
    classic::etch(env, title, false);
    () = msg![env; title setTextAlignment:UITextAlignmentCenter];
    () = msg![env; title setNumberOfLines:2];
    () = msg![env; panel addSubview:title];

    let message_color = white;
    let message = new_label(
        env,
        rect(12.0, 58.0, DELETE_DIALOG_WIDTH - 24.0, 52.0),
        "",
        14.0,
        false,
        message_color,
    );
    classic::etch(env, message, false);
    () = msg![env; message setTextAlignment:UITextAlignmentCenter];
    () = msg![env; message setNumberOfLines:3];
    () = msg![env; panel addSubview:message];

    let button_y = DELETE_DIALOG_HEIGHT - DELETE_DIALOG_BUTTON_HEIGHT - 6.0;
    let half = DELETE_DIALOG_WIDTH / 2.0;
    let cancel = make_alert_button(
        env,
        delegate,
        rect(7.0, button_y, half - 10.0, DELETE_DIALOG_BUTTON_HEIGHT),
        "",
        classic::Finish::BarButton,
        true,
        cancel_selector,
    );
    localized.button(cancel, Text::Cancel);
    () = msg![env; panel addSubview:cancel];
    let confirm = make_alert_button(
        env,
        delegate,
        rect(half + 3.0, button_y, half - 10.0, DELETE_DIALOG_BUTTON_HEIGHT),
        "Action",
        classic::Finish::BarButton,
        false,
        confirm_selector,
    );
    () = msg![env; panel addSubview:confirm];

    DeleteDialog {
        dimmer,
        panel,
        title,
        message,
        cancel,
        confirm,
    }
}

/// How long the delete dialog takes to appear, and the scale its box starts
/// from (it grows to full size while it fades in).
const DELETE_DIALOG_APPEAR_DURATION: Duration = Duration::from_millis(200);
const DELETE_DIALOG_START_SCALE: f64 = 0.8;

/// Opens `dialog` with the old iOS alert pop-in: the screen dims and the box
/// grows and fades in. `title`, `message` and the buttons must be set first
/// (see [set_dialog_content]).
fn show_delete_dialog(env: &mut Environment, run_loop: id, delegate: id, dialog: &DeleteDialog) {
    () = msg![env; (dialog.dimmer) setAlpha:(0.0 as CGFloat)];
    () = msg![env; (dialog.dimmer) setHidden:false];
    () = msg![env; (dialog.panel) setAlpha:(0.0 as CGFloat)];
    () = msg![env; (dialog.panel) setHidden:false];

    animate_for(
        env,
        run_loop,
        delegate,
        DELETE_DIALOG_APPEAR_DURATION,
        |env, t| {
            let (scale, alpha) = pop_dialog_state_at(t, true);
            let transform = CGAffineTransform::make_scale(scale, scale);
            () = msg![env; (dialog.panel) setTransform:transform];
            () = msg![env; (dialog.panel) setAlpha:alpha];
            () = msg![env; (dialog.dimmer) setAlpha:alpha];
        },
    );
}

/// Fills in a dialog's text and buttons. `confirm` is the title of the red
/// action button, or `None` for a single-button notice.
fn set_dialog_content(
    env: &mut Environment,
    dialog: &DeleteDialog,
    title: &str,
    message: &str,
    confirm: Option<&str>,
) {
    let title_text = ns_string::from_rust_string(env, title.to_string());
    () = msg![env; (dialog.title) setText:title_text];
    release(env, title_text);
    let message_text = ns_string::from_rust_string(env, message.to_string());
    () = msg![env; (dialog.message) setText:message_text];
    release(env, message_text);
    let cancel_width = match confirm {
        Some(confirm) => {
            let text = ns_string::from_rust_string(env, confirm.to_string());
            () = msg![env; (dialog.confirm) setTitle:text forState:UIControlStateNormal];
            release(env, text);
            () = msg![env; (dialog.confirm) setHidden:false];
            DELETE_DIALOG_WIDTH / 2.0
        }
        None => {
            () = msg![env; (dialog.confirm) setHidden:true];
            DELETE_DIALOG_WIDTH
        }
    };
    let frame: CGRect = msg![env; (dialog.cancel) frame];
    () = msg![env; (dialog.cancel) setFrame:(CGRect {
        origin: frame.origin,
        size: CGSize {
            width: cancel_width,
            height: frame.size.height,
        },
    })];
}

/// How long the delete dialog takes to disappear. It is the reverse of
/// [show_delete_dialog]: the box shrinks and fades out, and the screen clears.
const DELETE_DIALOG_DISAPPEAR_DURATION: Duration = Duration::from_millis(150);

/// Closes the delete dialog with the reverse of its pop-in animation. This
/// returns once the dialog is hidden.
fn hide_delete_dialog(env: &mut Environment, run_loop: id, delegate: id, dialog: &DeleteDialog) {
    animate_for(
        env,
        run_loop,
        delegate,
        DELETE_DIALOG_DISAPPEAR_DURATION,
        |env, t| {
            let (scale, alpha) = pop_dialog_state_at(t, false);
            let transform = CGAffineTransform::make_scale(scale, scale);
            () = msg![env; (dialog.panel) setTransform:transform];
            () = msg![env; (dialog.panel) setAlpha:alpha];
            () = msg![env; (dialog.dimmer) setAlpha:alpha];
        },
    );
    () = msg![env; (dialog.dimmer) setHidden:true];
    () = msg![env; (dialog.panel) setHidden:true];
}

/// Whether `dialog` is currently on screen. Used to pause saving while a
/// dialog is up, so only the dialog's own buttons change the settings.
fn is_dialog_visible(env: &mut Environment, dialog: &DeleteDialog) -> bool {
    !msg![env; (dialog.panel) isHidden]
}

/// The value a settings switch named `selector` must show for `settings`.
/// Returns `None` for a name that no switch uses.
fn toggle_value_for_selector(settings: &PickerSettings, selector: &str) -> Option<bool> {
    Some(match selector {
        "cheatEngine:" => settings.cheat_engine,
        "quickMenu:" => settings.quick_menu,
        "touchMoveMerge:" => settings.touch_move_merge,
        "bindButtons:" => settings.bind_buttons,
        "network:" => settings.network,
        "gameCenterAuthenticated:" => settings.game_center_authenticated,
        "analogStickTiltControls:" => settings.analog_stick_tilt_controls,
        "fullscreen:" => settings.fullscreen,
        "preserveAspectRatio:" => settings.preserve_aspect_ratio,
        "forceComposition:" => settings.force_composition,
        "showFPS:" => settings.show_fps,
        "traceGLErrors:" => settings.trace_gl_errors,
        "traceGLDraws:" => settings.trace_gl_draws,
        "printFPS:" => settings.print_fps,
        "popupErrors:" => settings.popup_errors,
        "rotationFix:" => settings.rotation_fix.unwrap_or(false),
        "manualUIRotation:" => settings.manual_ui_rotation.unwrap_or(false),
        "preserveDYLDStubs:" => settings.preserve_dyld_stubs.unwrap_or(false),
        "dladdr:" => settings.dladdr.unwrap_or(false),
        "zeroMemoryOnAlloc:" => settings.zero_memory_on_alloc.unwrap_or(false),
        "ignoreMainRunLoopStop:" => settings.ignore_main_runloop_stop.unwrap_or(false),
        "moviePlayerFix:" => settings.fix_movie_player.unwrap_or(false),
        "skipMoviePlayer:" => settings.skip_movie_player.unwrap_or(false),
        "fixText:" => settings.fix_text.unwrap_or(false),
        "legacyGlesBuffers:" => settings.legacy_gles_buffers.unwrap_or(false),
        "stretchFix:" => settings.stretch_fix.unwrap_or(false),
        "a8Money:" => settings.a8_money.unwrap_or(false),
        "grannyInvincible:" => settings.granny_invincible.unwrap_or(false),
        "debugLog:" => settings.debug_log.unwrap_or(false),
        "showLockScreen:" => settings.show_lock_screen,
        _ => return None,
    })
}

/// Puts every control on the Settings screen back in step with `settings`.
/// Needed after a reset, which replaces all the settings at once. The caller
/// refreshes the remaining dropdowns because it owns their scroll state.
fn refresh_settings_controls(
    env: &mut Environment,
    settings: &SettingsStuff,
    picker_settings: &PickerSettings,
) {
    update_scale_hack_buttons(
        env,
        &settings.scale_hack_buttons,
        picker_settings.scale_hack,
    );
    update_orientation_buttons(
        env,
        &settings.orientation_buttons,
        picker_settings.orientation,
    );
    update_performance_overlay_buttons(
        env,
        &settings.overlay_mode_buttons,
        &settings.overlay_corner_buttons,
        picker_settings.overlay_mode,
        picker_settings.overlay_corner,
    );
    update_segment_buttons(
        env,
        &settings.corruption_mode_buttons,
        picker_settings.corruption_mode.selected_index() as usize,
    );
    update_segment_buttons(
        env,
        &settings.corruption_startup_delay_buttons,
        picker_settings.corruption_startup_delay.selected_index(),
    );
    update_segment_buttons(
        env,
        &settings.corruption_cooldown_buttons,
        picker_settings.corruption_cooldown.selected_index(),
    );
    update_segment_buttons(
        env,
        &settings.gles2_mode_buttons,
        picker_settings.gles2_mode.selected_index() as usize,
    );
    update_segment_buttons(
        env,
        &settings.vsync_buttons,
        vsync_selected_index(picker_settings.vsync),
    );
    update_segment_buttons(
        env,
        &settings.gles3_buttons,
        gles3_selected_index(picker_settings.no_gles3),
    );
    update_segment_buttons(
        env,
        &settings.present_mode_buttons,
        present_mode_selected_index(picker_settings.present_mode),
    );
    update_segment_buttons(
        env,
        &settings.texture_filter_buttons,
        texture_filter_selected_index(picker_settings.fix_texture_min_filter),
    );
    update_segment_buttons(
        env,
        &settings.present_rotate_buttons,
        present_rotate_selected_index(picker_settings.present_rotate),
    );
    update_segment_buttons(
        env,
        &settings.controller_to_touch_buttons,
        controller_to_touch_selected_index(picker_settings.controller_to_touch),
    );
    for &(selector, switch) in &settings.toggle_switches {
        if let Some(value) = toggle_value_for_selector(picker_settings, selector) {
            classic::set_switch(env, switch, value);
        }
    }
    let (width, height) = picker_touch_screen_size(&env.options, picker_settings);
    refresh_manual_value_fields(
        env,
        &settings.manual_value_fields,
        width,
        height,
        &mut picker_settings.clone(),
    );
    refresh_dropdown(
        env,
        &settings.renderer_dropdown,
        &renderer_mode_label_for_tag(Some(renderer_mode_tag(picker_settings.renderer_mode))),
        &DropdownState {
            selected: Some(renderer_mode_tag(picker_settings.renderer_mode)),
            open: false,
            scroll: 0,
        },
    );
}

/// Whether the picker can offer a choice of renderer. The reset restores the
/// default that `PickerSettings::load` starts from, so it needs the same flag.
fn renderer_mode_dropdown_enabled() -> bool {
    cfg!(target_os = "android") && crate::window::angle_backend_available()
}
/// The settings the reset handler may change. Bundled so that the handler
/// takes few arguments; the caller copies them in and back out.
struct SettingsDrafts {
    picker_settings: PickerSettings,
    last_saved_picker_settings: PickerSettings,
    device_state: DropdownState,
    language_state: DropdownState,
    log_filter_state: DropdownState,
    ui_language_state: DropdownState,
    renderer_state: DropdownState,
    memory_limit_state: DropdownState,
    date_state: DropdownState,
}
/// Applies the reset settings screen request now that `env` and the
/// delegate's host object are no longer borrowed at the same time.
fn handle_reset_settings_request(
    env: &mut Environment,
    request: ResetSettingsRequest,
    main_run_loop: id,
    delegate: id,
    language: Language,
    screen: (
        &SettingsStuff,
        &DeleteDialog,
        &DeleteDialog,
        &mut SettingsDrafts,
    ),
) {
    let (settings, reset_dialog, save_error_dialog, drafts) = screen;
    let picker_settings = &mut drafts.picker_settings;
    let last_saved_picker_settings = &mut drafts.last_saved_picker_settings;
    let device_state = &mut drafts.device_state;
    let language_state = &mut drafts.language_state;
    let log_filter_state = &mut drafts.log_filter_state;
    let ui_language_state = &mut drafts.ui_language_state;
    let renderer_state = &mut drafts.renderer_state;
    let memory_limit_state = &mut drafts.memory_limit_state;
    let date_state = &mut drafts.date_state;
    match request {
        ResetSettingsRequest::None => {}
        ResetSettingsRequest::Ask => {
            set_dialog_content(
                env,
                reset_dialog,
                "Reset all settings?",
                "This resets every setting to its default. Apps and their saved data are kept.",
                Some("Reset"),
            );
            show_delete_dialog(env, main_run_loop, delegate, reset_dialog);
        }
        ResetSettingsRequest::Confirm => {
            hide_delete_dialog(env, main_run_loop, delegate, reset_dialog);
            let defaults = PickerSettings::factory_defaults(renderer_mode_dropdown_enabled());
            // Persist first: if the write fails, the live settings and the
            // controls must keep showing what is actually on disk.
            match defaults.save() {
                Ok(()) => {
                    *picker_settings = defaults;
                    *last_saved_picker_settings = picker_settings.clone();
                    refresh_settings_controls(env, settings, picker_settings);
                    device_state.selected = picker_settings.device_model_tag;
                    language_state.selected = picker_settings.language_tag;
                    renderer_state.selected =
                        Some(renderer_mode_tag(picker_settings.renderer_mode));
                    refresh_dropdown(
                        env,
                        &settings.renderer_dropdown,
                        &renderer_mode_label_for_tag(renderer_state.selected),
                        renderer_state,
                    );
                    refresh_dropdown(
                        env,
                        &settings.device_dropdown,
                        &device_model_label_for_tag(language, device_state.selected),
                        device_state,
                    );
                    refresh_dropdown(
                        env,
                        &settings.language_dropdown,
                        language_label_for_tag(language, language_state.selected),
                        language_state,
                    );
                    refresh_speed(env, settings, language, picker_settings.game_speed);
                    date_state.selected = Some(date_tag(picker_settings.guest_date));
                    refresh_date(env, settings, language, picker_settings.guest_date, date_state);
                    log_filter_state.selected = Some(picker_settings.log_filter as i32);
                    refresh_log_filter_dropdown(
                        env,
                        settings,
                        language,
                        picker_settings.log_filter,
                        log_filter_state,
                    );
                    ui_language_state.selected = Some(picker_settings.ui_language as i32);
                    refresh_ui_language_dropdown(
                        env,
                        settings,
                        language,
                        picker_settings.ui_language,
                        ui_language_state,
                    );
                    memory_limit_state.selected =
                        Some(memory_limit_tag(picker_settings.memory_limit_mb));
                    refresh_dropdown(
                        env,
                        &settings.memory_limit_dropdown,
                        &memory_limit_label(language, picker_settings.memory_limit_mb),
                        memory_limit_state,
                    );
                }
                Err(error) => {
                    log!("Warning: couldn't save app picker settings: {error}");
                    set_dialog_content(
                        env,
                        save_error_dialog,
                        "Settings not saved",
                        "The settings couldn't be saved to disk, so they were kept as they were.",
                        None,
                    );
                    show_delete_dialog(env, main_run_loop, delegate, save_error_dialog);
                }
            }
        }
        ResetSettingsRequest::Cancel => {
            hide_delete_dialog(env, main_run_loop, delegate, reset_dialog);
        }
        ResetSettingsRequest::DismissError => {
            hide_delete_dialog(env, main_run_loop, delegate, save_error_dialog);
        }
    }
}

/// What the settings screen asked for this frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetSettingsRequest {
    None,
    Ask,
    Confirm,
    Cancel,
    DismissError,
}

/// Size of the custom-size keypad card, before it is shrunk to fit the screen.
const CUSTOM_LIMIT_DIALOG_WIDTH: CGFloat = 300.0;
const CUSTOM_LIMIT_DIALOG_HEIGHT: CGFloat = 320.0;
/// Height of the Cancel/Set row at the bottom of the card.
const CUSTOM_LIMIT_ACTION_HEIGHT: CGFloat = 40.0;
/// Where the keypad starts inside the card: below the title, hint and value.
const CUSTOM_LIMIT_KEYPAD_TOP: CGFloat = 84.0;

/// The texts of a [KeypadDialog] and the delegate selectors its buttons call.
struct KeypadSpec {
    title: Text,
    hint: Text,
    key_selector: &'static str,
    cancel_selector: &'static str,
    confirm_selector: &'static str,
}
const RAM_KEYPAD: KeypadSpec = KeypadSpec {
    title: Text::RamLimiter,
    hint: Text::RamSizeHint,
    key_selector: "memoryLimitCustomKey:",
    cancel_selector: "memoryLimitCustomCancel",
    confirm_selector: "memoryLimitCustomConfirm",
};
const DATE_KEYPAD: KeypadSpec = KeypadSpec {
    title: Text::Date,
    hint: Text::DateHint,
    key_selector: "dateCustomKey:",
    cancel_selector: "dateCustomCancel",
    confirm_selector: "dateCustomConfirm",
};

/// The "Custom…" keypad: a dimmed screen and a card showing the value being
/// typed above a tray of digit keys, in the style of the delete dialog below.
/// It is hidden until [show_keypad_dialog].
struct KeypadDialog {
    /// Covers the picker. Tapping it cancels.
    dimmer: id,
    /// The card with the digits and the value.
    panel: id,
    /// Shows what the typed digits currently mean ("10 MB", "2012-12-25").
    value: id,
}

/// Builds one key of a keypad.
fn make_keypad_key(
    env: &mut Environment,
    delegate: id,
    frame: CGRect,
    title: &str,
    tag: NSInteger,
    color: id,
    selector: &'static str,
) -> id {
    let button: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; button setFrame:frame];
    let clear: id = msg_class![env; UIColor clearColor];
    () = msg![env; button setBackgroundColor:clear];
    let text = ns_string::from_rust_string(env, title.to_string());
    () = msg![env; button setTitle:text forState:UIControlStateNormal];
    release(env, text);
    () = msg![env; button setTitleColor:color forState:UIControlStateNormal];
    // FIXME: manually calling layoutSubviews shouldn't be needed?
    () = msg![env; button layoutSubviews];
    let label: id = msg![env; button titleLabel];
    let font: id = msg_class![env; UIFont boldSystemFontOfSize:(20.0 as CGFloat)];
    () = msg![env; label setFont:font];
    // The key's meaning travels as the button's tag, so one delegate method
    // handles every digit plus Delete.
    () = msg![env; button setTag:tag];
    let sel = env.objc.lookup_selector_or_register(selector, &mut env.mem);
    () = msg![env; button addTarget:delegate
                             action:sel
                   forControlEvents:UIControlEventTouchUpInside];
    button
}

/// Builds a keypad (see [KeypadDialog]).
fn make_keypad_dialog(
    env: &mut Environment,
    delegate: id,
    main_view: id,
    screen_size: CGSize,
    localized: &mut LocalizedViews,
    spec: &KeypadSpec,
) -> KeypadDialog {
    let dimmer: id = msg_class![env; UIButton buttonWithType:UIButtonTypeCustom];
    () = msg![env; dimmer setFrame:(rect(0.0, 0.0, screen_size.width, screen_size.height))];
    let dim_color = ui_color(env, 0.0, 0.0, 0.0, 0.4);
    () = msg![env; dimmer setBackgroundColor:dim_color];
    let cancel_sel = env.objc.lookup_selector_or_register(spec.cancel_selector, &mut env.mem);
    () = msg![env; dimmer addTarget:delegate
                             action:cancel_sel
                   forControlEvents:UIControlEventTouchUpInside];
    () = msg![env; dimmer setHidden:true];
    () = msg![env; main_view addSubview:dimmer];

    // Like the delete dialog, but the card shrinks to fit: the keypad has to
    // work on a 480x320 screen as well as on a tall one.
    let width = (screen_size.width - 24.0)
        .min(CUSTOM_LIMIT_DIALOG_WIDTH)
        .max(190.0);
    let height = (screen_size.height - 24.0)
        .min(CUSTOM_LIMIT_DIALOG_HEIGHT)
        .max(220.0);
    let white: id = msg_class![env; UIColor whiteColor];
    let panel = classic::alert_panel(
        env,
        rect(
            (screen_size.width - width) / 2.0,
            (screen_size.height - height) / 2.0,
            width,
            height,
        ),
    );
    () = msg![env; panel setHidden:true];
    () = msg![env; main_view addSubview:panel];

    let black = white;
    let title = localized.label(
        env,
        rect(10.0, 8.0, width - 20.0, 22.0),
        spec.title,
        16.0,
        true,
        black,
    );
    () = msg![env; title setTextAlignment:UITextAlignmentCenter];
    () = msg![env; panel addSubview:title];

    let hint_color = white;
    let hint = localized.label(
        env,
        rect(10.0, 30.0, width - 20.0, 16.0),
        spec.hint,
        11.0,
        false,
        hint_color,
    );
    () = msg![env; hint setTextAlignment:UITextAlignmentCenter];
    () = msg![env; panel addSubview:hint];

    let blue = white;
    let value = new_label(
        env,
        rect(10.0, 48.0, width - 20.0, 30.0),
        "—",
        22.0,
        true,
        blue,
    );
    () = msg![env; value setTextAlignment:UITextAlignmentCenter];
    () = msg![env; panel addSubview:value];

    // 1-9, then Delete and 0, so the layout matches a phone keypad.
    let keys = [
        ["1", "2", "3"],
        ["4", "5", "6"],
        ["7", "8", "9"],
        ["", "0", ""],
    ];
    let keypad_height = (height - CUSTOM_LIMIT_ACTION_HEIGHT - CUSTOM_LIMIT_KEYPAD_TOP)
        .max(4.0 * 28.0);
    let key_height = keypad_height / 4.0;
    let key_width = width / 3.0;
    for (row, row_keys) in keys.iter().enumerate() {
        for (column, key) in row_keys.iter().enumerate() {
            let backspace = (row, column) == (3, 0);
            if key.is_empty() && !backspace {
                continue;
            }
            let tag = if backspace {
                CUSTOM_LIMIT_BACKSPACE_KEY as NSInteger
            } else {
                key.parse::<NSInteger>().unwrap_or(0)
            };
            let button = make_keypad_key(
                env,
                delegate,
                rect(
                    column as CGFloat * key_width,
                    CUSTOM_LIMIT_KEYPAD_TOP + row as CGFloat * key_height,
                    key_width,
                    key_height,
                ),
                key,
                tag,
                blue,
                spec.key_selector,
            );
            if backspace {
                localized.button(button, Text::Backspace);
            }
            () = msg![env; panel addSubview:button];
        }
    }

    let separator_color = ui_color(env, 0.82, 0.83, 0.85, 1.0);
    let actions_top = height - CUSTOM_LIMIT_ACTION_HEIGHT;
    let separator = new_view(env, rect(0.0, actions_top, width, 1.0), separator_color);
    () = msg![env; panel addSubview:separator];
    let half = width / 2.0;
    let v_separator = new_view(
        env,
        rect(half, actions_top, 1.0, CUSTOM_LIMIT_ACTION_HEIGHT),
        separator_color,
    );
    () = msg![env; panel addSubview:v_separator];
    let cancel = make_alert_button(
        env,
        delegate,
        rect(6.0, actions_top + 2.0, half - 9.0, CUSTOM_LIMIT_ACTION_HEIGHT - 6.0),
        "",
        classic::Finish::BarButton,
        false,
        spec.cancel_selector,
    );
    localized.button(cancel, Text::Cancel);
    () = msg![env; panel addSubview:cancel];
    let set = make_alert_button(
        env,
        delegate,
        rect(half + 3.0, actions_top + 2.0, half - 9.0, CUSTOM_LIMIT_ACTION_HEIGHT - 6.0),
        "",
        classic::Finish::Selected,
        true,
        spec.confirm_selector,
    );
    localized.button(set, Text::Set);
    () = msg![env; panel addSubview:set];

    KeypadDialog {
        dimmer,
        panel,
        value,
    }
}

/// Shows the keypad with `text` as its value line.
fn show_keypad_dialog(env: &mut Environment, dialog: &KeypadDialog, text: &str) {
    set_keypad_dialog_text(env, dialog, text);
    () = msg![env; (dialog.dimmer) setHidden:false];
    () = msg![env; (dialog.panel) setHidden:false];
}

/// Hides the keypad without changing the setting.
fn hide_keypad_dialog(env: &mut Environment, dialog: &KeypadDialog) {
    () = msg![env; (dialog.dimmer) setHidden:true];
    () = msg![env; (dialog.panel) setHidden:true];
}

/// Updates the value line of the keypad.
fn set_keypad_dialog_text(env: &mut Environment, dialog: &KeypadDialog, text: &str) {
    let text = ns_string::from_rust_string(env, text.to_owned());
    () = msg![env; (dialog.value) setText:text];
    release(env, text);
}

fn quick_options_trainer_enabled(options: &Options) -> bool {
    !options.trainer_disabled
}

fn quick_options_trainer_argument(enabled: bool) -> &'static str {
    if enabled {
        "--trainer"
    } else {
        "--no-trainer"
    }
}

fn quick_options_trace_gl_errors_argument(enabled: bool) -> &'static str {
    if enabled {
        "--trace-gl-errors"
    } else {
        "--no-trace-gl-errors"
    }
}

fn quick_options_trace_gl_draws_argument(enabled: bool) -> &'static str {
    if enabled {
        "--trace-gl-draws"
    } else {
        "--no-trace-gl-draws"
    }
}

fn quick_options_force_composition_argument(enabled: bool) -> &'static str {
    if enabled {
        "--force-composition"
    } else {
        "--no-force-composition"
    }
}

/// Returns the effective renderer mode and whether it can be changed in the picker.
fn quick_options_renderer_mode_state(
    renderer_mode: RendererMode,
    angle_available: bool,
) -> (RendererMode, bool) {
    let mode = if renderer_mode == RendererMode::Angle && !angle_available {
        RendererMode::NativeGles
    } else {
        renderer_mode
    };
    (mode, angle_available)
}

fn quick_options_rotation_fix_argument(enabled: bool) -> &'static str {
    if enabled {
        "--rotation-fix"
    } else {
        "--no-rotation-fix"
    }
}

/// "GLES 3 mode": `--no-gles3` pretends the GPU has no OpenGL ES 3.0
/// support, `--gles3` forces the default on. Off (`None`) passes no flag
/// at all, so an options-file default for the app still applies.
fn quick_options_no_gles3_argument(no_gles3: Option<bool>) -> Option<&'static str> {
    no_gles3.map(|no| if no { "--no-gles3" } else { "--gles3" })
}

fn quick_options_legacy_gles_buffers_argument(enabled: bool) -> &'static str {
    if enabled {
        "--legacy-gles-buffers"
    } else {
        "--no-legacy-gles-buffers"
    }
}

/// Whether the options already ask for the "Stretch fix" pair, so the
/// Settings switch starts out on instead of "untouched".
fn stretch_fix_requested(options: &Options) -> Option<bool> {
    (options.landscape_uiscreen_bounds_enabled() && options.present_rotate == Some(0)).then_some(true)
}

/// Launch arguments for the "Stretch fix" switch. The fix is the pair
/// `--landscape-uiscreen-bounds --present-rotate=0`: an app that asks
/// `UIScreen` for its size while its view is still detached gets landscape
/// bounds, and its frame is presented without the automatic rotation that
/// stretched the portrait buffer into a landscape window. The "off" pair
/// names both options explicitly, like the other tri-state switches, so a
/// global default (or a `TOUCHHLE_LANDSCAPE_UISCREEN_BOUNDS` from the
/// environment) is cleared when the user turned the switch off.
fn quick_options_stretch_fix_arguments(enabled: bool) -> Vec<String> {
    if enabled {
        vec![
            "--landscape-uiscreen-bounds".to_string(),
            "--present-rotate=0".to_string(),
        ]
    } else {
        vec![
            "--no-landscape-uiscreen-bounds".to_string(),
            "--no-present-rotate".to_string(),
        ]
    }
}

fn quick_options_fix_movie_player_argument(enabled: bool) -> &'static str {
    if enabled {
        "--fix-movie-player"
    } else {
        "--no-fix-movie-player"
    }
}

fn quick_options_manual_ui_rotation_argument(enabled: bool) -> &'static str {
    if enabled {
        "--manual-ui-rotation"
    } else {
        "--no-manual-ui-rotation"
    }
}
fn quick_options_preserve_dyld_stubs_argument(enabled: bool) -> &'static str {
    if enabled {
        "--preserve-dyld-stubs"
    } else {
        "--no-preserve-dyld-stubs"
    }
}
fn quick_options_zero_memory_argument(enabled: bool) -> &'static str {
    if enabled {
        "--zero-memory-on-alloc"
    } else {
        "--zero-memory-on-free"
    }
}
fn quick_options_ignore_runloop_stop_argument(enabled: bool) -> &'static str {
    if enabled {
        "--ignore-main-runloop-stop"
    } else {
        "--no-ignore-main-runloop-stop"
    }
}
fn quick_options_dladdr_argument(enabled: bool) -> &'static str {
    if enabled {
        "--dladdr"
    } else {
        "--no-dladdr"
    }
}
fn quick_options_fix_text_argument(enabled: bool) -> &'static str {
    if enabled {
        "--fix-text"
    } else {
        "--no-fix-text"
    }
}

/// Launch arguments for the compatibility fix switches. An untouched switch
/// (`None`) emits nothing; explicitly set switches supply global defaults.
/// App-specific options (e.g. GTA III) are applied after these arguments.
fn quick_options_fix_arguments(
    rotation_fix: Option<bool>,
    fix_movie_player: Option<bool>,
    fix_text: Option<bool>,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(enabled) = rotation_fix {
        args.push(quick_options_rotation_fix_argument(enabled).to_string());
    }
    if let Some(enabled) = fix_movie_player {
        args.push(quick_options_fix_movie_player_argument(enabled).to_string());
    }
    if let Some(enabled) = fix_text {
        args.push(quick_options_fix_text_argument(enabled).to_string());
    }
    args
}

fn quick_options_picker_settings_arguments(settings: &PickerSettings) -> Vec<String> {
    let mut args = vec![
        format!("--vsync={}", vsync_short_name(settings.vsync)),
        format!(
            "--present-mode={}",
            present_mode_short_name(settings.present_mode)
        ),
        if settings.print_fps {
            "--print-fps".to_string()
        } else {
            "--no-print-fps".to_string()
        },
        if settings.popup_errors {
            "--error-popup".to_string()
        } else {
            "--no-error-popup".to_string()
        },
    ];
    for (tag, name, value) in [
        (MANUAL_DEADZONE, "deadzone", settings.deadzone),
        (MANUAL_X_TILT_RANGE, "x-tilt-range", settings.x_tilt_range),
        (MANUAL_Y_TILT_RANGE, "y-tilt-range", settings.y_tilt_range),
        (
            MANUAL_X_TILT_OFFSET,
            "x-tilt-offset",
            settings.x_tilt_offset,
        ),
        (
            MANUAL_Y_TILT_OFFSET,
            "y-tilt-offset",
            settings.y_tilt_offset,
        ),
    ] {
        if settings.manual_value_overrides.contains(&tag) {
            args.push(format!("--{name}={value}"));
        }
    }
    if settings.manual_value_overrides.contains(&MANUAL_FPS_LIMIT) {
        args.push(format!(
            "--fps-limit={}",
            format_optional_float(settings.fps_limit)
        ));
    }
    if let Some(enabled) = settings.fix_texture_min_filter {
        args.push(if enabled {
            "--fix-texture-min-filter".to_string()
        } else {
            "--no-fix-texture-min-filter".to_string()
        });
    }
    if let Some(degrees) = settings.present_rotate {
        args.push(format!("--present-rotate={degrees}"));
    }
    if let Some(enabled) = settings.controller_to_touch {
        args.push("--no-controller-to-touch".to_string());
        if enabled {
            for button in CONTROLLER_BUTTONS {
                if let Some((x, y)) = settings.button_to_touch.get(&button) {
                    args.push(format!("--button-to-touch={},{x},{y}", button_name(button)));
                }
            }
            if let Some((x, y, width, height)) = settings.dpad_to_touch {
                args.push(format!("--dpad-to-touch={x},{y},{width},{height}"));
            }
            if let Some((x, y, width, height)) = settings.stick_to_touch {
                args.push(format!("--stick-to-touch={x},{y},{width},{height}"));
            }
        }
    }
    args.extend(quick_options_corruption_arguments(
        settings.corruption_mode,
        settings.corruption_startup_delay,
        settings.corruption_cooldown,
        settings.corruption_bytes_per_burst,
        settings.corruption_max_offset,
        settings.corruption_seed,
    ));
    args
}

/// Launch argument for the Emulation section's RAM limiter. `None` means
/// "Default": nothing is emitted, so the command line and the app-specific
/// options files stay in charge.
fn quick_options_ram_limiter_arguments(memory_limit_mb: Option<u32>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(mb) = memory_limit_mb {
        args.push(format!("--memory-limit={mb}"));
    }
    args
}


fn quick_options_corruption_arguments(
    mode: CorruptionMode,
    startup_delay: StartupDelayPreset,
    cooldown: CooldownPreset,
    bytes_per_burst: u32,
    max_offset: Option<u32>,
    seed: u64,
) -> Vec<String> {
    if mode == CorruptionMode::Off {
        return vec!["--no-corrupt-game".to_string()];
    }
    let mut args = vec!["--corrupt-game".to_string()];
    args.push(format!("--corrupt-intensity={bytes_per_burst}"));
    args.push(format!(
        "--corrupt-start-delay={}",
        startup_delay.duration().as_secs_f64()
    ));
    args.push(format!(
        "--corrupt-cooldown={}",
        cooldown.duration().as_secs_f64()
    ));
    args.push(format!("--corrupt-seed={seed}"));
    args.push(max_offset.map_or_else(
        || "--no-corrupt-max-offset".to_string(),
        |offset| format!("--corrupt-max-offset={offset}"),
    ));
    args
}

/// Explicit launch argument so the picker choice overrides option-file values.
fn quick_options_renderer_mode_argument(mode: RendererMode) -> &'static str {
    match mode {
        RendererMode::Angle => "--renderer-mode=angle",
        RendererMode::NativeGles => "--renderer-mode=native-gles",
    }
}

#[cfg(test)]
mod quick_options_trainer_tests {
    use super::*;

    #[test]
    fn trainer_toggle_defaults_off_and_emits_explicit_launch_option() {
        let mut options = Options::default();

        let mut enabled = quick_options_trainer_enabled(&options);
        assert!(!enabled);
        assert_eq!(quick_options_trainer_argument(enabled), "--no-trainer");

        options.parse_argument("--trainer").unwrap();
        enabled = quick_options_trainer_enabled(&options);
        assert!(enabled);
        assert_eq!(quick_options_trainer_argument(enabled), "--trainer");

        options.parse_argument("--no-trainer").unwrap();
        enabled = quick_options_trainer_enabled(&options);
        assert!(!enabled);
        assert_eq!(quick_options_trainer_argument(enabled), "--no-trainer");
    }
}

#[cfg(test)]
mod device_model_resolution_tests {
    use super::*;
    use crate::window::DeviceFamily;

    #[test]
    fn device_model_labels_show_portrait_pixel_resolution() {
        let entries = device_model_entries(Language::English);
        for family in DeviceFamily::ALL_SELECTABLE {
            let tag = family.tag().unwrap() as NSInteger;
            let (label, _) = entries
                .iter()
                .find(|(_, entry_tag)| *entry_tag == tag)
                .unwrap();
            assert!(label.ends_with("px)"));
            assert_eq!(&device_model_label_for_tag(Language::English, Some(tag as i32)), label);
        }

        for (family, expected) in [
            (DeviceFamily::iPhone3GS, "iPhone 3GS (320x480px)"),
            (DeviceFamily::iPhone4, "iPhone 4 (640x960px)"),
            (DeviceFamily::iPad3, "iPad 3 (1536x2048px)"),
        ] {
            assert_eq!(device_model_resolution_label(&family), expected);
        }
    }
}

#[cfg(test)]
mod saved_renderer_mode_tests {
    use super::*;

    #[test]
    fn migrates_legacy_values_and_prefers_current_setting() {
        assert_eq!(
            saved_renderer_mode("gles_native=true"),
            Some(RendererMode::NativeGles)
        );
        assert_eq!(
            saved_renderer_mode("gles_native=false"),
            Some(RendererMode::Angle)
        );
        assert_eq!(
            saved_renderer_mode("renderer_mode=native-gles\ngles_native=false"),
            Some(RendererMode::NativeGles)
        );
        assert_eq!(
            saved_renderer_mode("gles_native=false\nrenderer_mode=native-gles"),
            Some(RendererMode::NativeGles)
        );
    }
}

#[cfg(test)]
mod quick_options_renderer_mode_tests {
    use super::*;

    #[test]
    fn renderer_mode_dropdown_tags_round_trip() {
        let angle_tag = renderer_mode_tag(RendererMode::Angle);
        let native_tag = renderer_mode_tag(RendererMode::NativeGles);
        assert_eq!(renderer_mode_from_tag(Some(angle_tag)), RendererMode::Angle);
        assert_eq!(
            renderer_mode_from_tag(Some(native_tag)),
            RendererMode::NativeGles
        );
        assert_eq!(renderer_mode_label_for_tag(Some(angle_tag)), "ANGLE");
        assert_eq!(renderer_mode_label_for_tag(Some(native_tag)), "Native GLES");
        assert_eq!(
            renderer_mode_dropdown_spec().entries,
            vec![
                ("ANGLE".to_string(), RENDERER_MODE_ANGLE_TAG),
                ("Native GLES".to_string(), RENDERER_MODE_NATIVE_GLES_TAG),
            ]
        );
    }

    #[test]
    fn renderer_mode_follows_backend_availability_and_option_state() {
        let mut options = Options::default();

        let (mut mode, mut dropdown_enabled) =
            quick_options_renderer_mode_state(options.renderer_mode, true);
        assert_eq!(mode, RendererMode::Angle);
        assert!(dropdown_enabled);
        assert_eq!(
            quick_options_renderer_mode_argument(mode),
            "--renderer-mode=angle"
        );

        (mode, dropdown_enabled) = quick_options_renderer_mode_state(options.renderer_mode, false);
        assert_eq!(mode, RendererMode::NativeGles);
        assert!(!dropdown_enabled);
        assert_eq!(
            quick_options_renderer_mode_argument(mode),
            "--renderer-mode=native-gles"
        );

        options.parse_argument("--gles-native").unwrap();
        (mode, dropdown_enabled) = quick_options_renderer_mode_state(options.renderer_mode, true);
        assert_eq!(mode, RendererMode::NativeGles);
        assert!(dropdown_enabled);
        assert_eq!(
            quick_options_renderer_mode_argument(mode),
            "--renderer-mode=native-gles"
        );

        options.parse_argument("--no-gles-native").unwrap();
        (mode, dropdown_enabled) = quick_options_renderer_mode_state(options.renderer_mode, true);
        assert_eq!(mode, RendererMode::Angle);
        assert!(dropdown_enabled);
        assert_eq!(
            quick_options_renderer_mode_argument(mode),
            "--renderer-mode=angle"
        );
    }
}

#[cfg(test)]
mod quick_options_trace_gl_errors_tests {
    use super::*;

    #[test]
    fn switch_emits_explicit_arguments_both_ways() {
        assert_eq!(
            quick_options_trace_gl_errors_argument(true),
            "--trace-gl-errors"
        );
        assert_eq!(
            quick_options_trace_gl_errors_argument(false),
            "--no-trace-gl-errors"
        );
    }
}

#[cfg(test)]
mod quick_options_trace_gl_draws_tests {
    use super::*;

    #[test]
    fn switch_emits_explicit_arguments_both_ways() {
        assert_eq!(
            quick_options_trace_gl_draws_argument(true),
            "--trace-gl-draws"
        );
        assert_eq!(
            quick_options_trace_gl_draws_argument(false),
            "--no-trace-gl-draws"
        );
    }
}

#[cfg(test)]
mod quick_options_force_composition_tests {
    use super::*;

    #[test]
    fn switch_argument_explicitly_sets_or_clears_the_option() {
        assert_eq!(
            quick_options_force_composition_argument(true),
            "--force-composition"
        );
        assert_eq!(
            quick_options_force_composition_argument(false),
            "--no-force-composition"
        );
    }
}

#[cfg(test)]
mod quick_options_no_gles3_tests {
    use super::*;

    #[test]
    fn switch_emits_explicit_arguments_both_ways() {
        assert_eq!(quick_options_no_gles3_argument(Some(true)), Some("--no-gles3"));
        assert_eq!(quick_options_no_gles3_argument(Some(false)), Some("--gles3"));
        // Off: no flag at all.
        assert_eq!(quick_options_no_gles3_argument(None), None);
    }

    #[test]
    fn gles3_mode_segments_map_to_the_setting() {
        assert_eq!(gles3_selected_index(None), 0);
        assert_eq!(gles3_selected_index(Some(true)), 1);
        assert_eq!(gles3_selected_index(Some(false)), 2);
    }

    #[test]
    fn an_untouched_switch_keeps_options_file_defaults() {
        // "default" (what a never-flipped switch is saved as) must not emit
        // anything, so an app-specific --no-gles3 in the options files still
        // applies; flipping the switch sets the global preference.
        let mut setting = None;
        set_bool_override(optional_bool(setting), &mut setting);
        assert_eq!(setting, None);

        set_bool_override("true", &mut setting);
        assert_eq!(setting, Some(true));
        set_bool_override("false", &mut setting);
        assert_eq!(setting, Some(false));
    }
}

#[cfg(test)]
mod quick_options_legacy_gles_buffers_tests {
    use super::*;

    #[test]
    fn switch_emits_explicit_arguments_both_ways() {
        assert_eq!(
            quick_options_legacy_gles_buffers_argument(true),
            "--legacy-gles-buffers"
        );
        assert_eq!(
            quick_options_legacy_gles_buffers_argument(false),
            "--no-legacy-gles-buffers"
        );
    }

    #[test]
    fn the_saved_file_round_trips_all_three_states() {
        assert_eq!(optional_bool(None), "default");
        assert_eq!(optional_bool(Some(true)), "true");
        assert_eq!(optional_bool(Some(false)), "false");

        let mut setting = None;
        set_bool_override(optional_bool(setting), &mut setting);
        assert_eq!(setting, None);
        set_bool_override("true", &mut setting);
        assert_eq!(setting, Some(true));
        set_bool_override("false", &mut setting);
        assert_eq!(setting, Some(false));
    }
}

#[cfg(test)]
mod quick_options_stretch_fix_tests {
    use super::*;

    #[test]
    fn switch_emits_the_landscape_bounds_and_zero_rotation_pair() {
        assert_eq!(
            quick_options_stretch_fix_arguments(true),
            vec!["--landscape-uiscreen-bounds", "--present-rotate=0"]
        );
        // Turning it off names both options explicitly, so a global default
        // (an earlier launch's argument, or the environment variable the
        // Options default reads) is cleared instead of staying in effect.
        assert_eq!(
            quick_options_stretch_fix_arguments(false),
            vec!["--no-landscape-uiscreen-bounds", "--no-present-rotate"]
        );
    }

    #[test]
    fn the_arguments_parse_back_into_the_same_options() {
        // Start from the "off" state explicitly so the test does not depend
        // on TOUCHHLE_LANDSCAPE_UISCREEN_BOUNDS or any default.
        let mut options = Options::default();
        for arg in quick_options_stretch_fix_arguments(false) {
            assert!(options.parse_argument(&arg).unwrap(), "{arg}");
        }
        assert_eq!(options.landscape_uiscreen_bounds, Some(false));
        assert!(options.parse_argument("--landscape-uiscreen-bounds").unwrap());
        assert_eq!(options.landscape_uiscreen_bounds, Some(true));
        assert!(options.parse_argument("--no-landscape-uiscreen-bounds").unwrap());
        assert_eq!(options.landscape_uiscreen_bounds, Some(false));
        assert_eq!(options.present_rotate, None);

        for arg in quick_options_stretch_fix_arguments(true) {
            assert!(options.parse_argument(&arg).unwrap(), "{arg}");
        }
        assert_eq!(options.landscape_uiscreen_bounds, Some(true));
        assert_eq!(options.present_rotate, Some(0));

        // An earlier option may have picked another angle; the "off"
        // arguments have to clear it rather than leave it in place.
        assert!(options.parse_argument("--present-rotate=180").unwrap());
        for arg in quick_options_stretch_fix_arguments(false) {
            assert!(options.parse_argument(&arg).unwrap(), "{arg}");
        }
        assert_eq!(options.landscape_uiscreen_bounds, Some(false));
        assert_eq!(options.present_rotate, None);
    }
}

#[cfg(test)]
mod quick_options_fix_tests {
    use super::*;

    #[test]
    fn switches_emit_explicit_arguments_both_ways() {
        assert_eq!(quick_options_rotation_fix_argument(true), "--rotation-fix");
        assert_eq!(
            quick_options_rotation_fix_argument(false),
            "--no-rotation-fix"
        );
        assert_eq!(
            quick_options_fix_movie_player_argument(true),
            "--fix-movie-player"
        );
        assert_eq!(
            quick_options_fix_movie_player_argument(false),
            "--no-fix-movie-player"
        );
        assert_eq!(quick_options_fix_text_argument(true), "--fix-text");
        assert_eq!(quick_options_fix_text_argument(false), "--no-fix-text");

        assert_eq!(
            quick_options_manual_ui_rotation_argument(true),
            "--manual-ui-rotation"
        );
        assert_eq!(
            quick_options_manual_ui_rotation_argument(false),
            "--no-manual-ui-rotation"
        );
        assert_eq!(
            quick_options_preserve_dyld_stubs_argument(true),
            "--preserve-dyld-stubs"
        );
        assert_eq!(
            quick_options_preserve_dyld_stubs_argument(false),
            "--no-preserve-dyld-stubs"
        );
        assert_eq!(quick_options_dladdr_argument(true), "--dladdr");
        assert_eq!(quick_options_dladdr_argument(false), "--no-dladdr");
        assert!(quick_options_fix_arguments(None, None, None).is_empty());
        assert_eq!(
            quick_options_fix_arguments(Some(true), None, None),
            vec!["--rotation-fix"]
        );
        assert_eq!(
            quick_options_fix_arguments(None, Some(false), None),
            vec!["--no-fix-movie-player"]
        );
        assert_eq!(
            quick_options_fix_arguments(Some(false), Some(true), Some(true)),
            vec!["--no-rotation-fix", "--fix-movie-player", "--fix-text"]
        );
        assert_eq!(
            quick_options_fix_arguments(None, None, Some(false)),
            vec!["--no-fix-text"]
        );
    }

    #[test]
    fn saved_gles2_and_corruption_modes_round_trip() {
        for mode in [CorruptionMode::Off, CorruptionMode::Corrupt] {
            assert_eq!(
                CorruptionMode::from_short_name(mode.short_name()),
                Some(mode)
            );
        }
        for mode in [
            Gles2Mode::Off,
            Gles2Mode::PreferContext,
            Gles2Mode::Compatibility,
        ] {
            assert_eq!(Gles2Mode::from_short_name(mode.short_name()), Some(mode));
        }
    }

    #[test]
    fn corruption_mode_arguments_override_profiles_and_include_manual_values() {
        assert_eq!(
            quick_options_corruption_arguments(
                CorruptionMode::Off,
                StartupDelayPreset::default(),
                CooldownPreset::default(),
                8,
                None,
                0,
            ),
            vec!["--no-corrupt-game"]
        );
        assert_eq!(
            quick_options_corruption_arguments(
                CorruptionMode::Corrupt,
                StartupDelayPreset::FiveSeconds,
                CooldownPreset::OneSecond,
                12,
                Some(4096),
                23,
            ),
            vec![
                "--corrupt-game",
                "--corrupt-intensity=12",
                "--corrupt-start-delay=5",
                "--corrupt-cooldown=1",
                "--corrupt-seed=23",
                "--corrupt-max-offset=4096",
            ]
        );
        assert_eq!(
            quick_options_corruption_arguments(
                CorruptionMode::Corrupt,
                StartupDelayPreset::default(),
                CooldownPreset::default(),
                8,
                None,
                0,
            ),
            vec![
                "--corrupt-game",
                "--corrupt-intensity=8",
                "--corrupt-start-delay=0",
                "--corrupt-cooldown=0.5",
                "--corrupt-seed=0",
                "--no-corrupt-max-offset",
            ]
        );
    }

    #[test]
    fn saved_overrides_round_trip_without_cancelling_cli_flags() {
        // An untouched switch is saved as "default" and must not emit an
        // argument, so app-specific defaults (e.g. GTA III) still apply.
        let mut setting = None;
        assert_eq!(optional_bool(setting), "default");
        set_bool_override(optional_bool(setting), &mut setting);
        assert_eq!(setting, None);

        set_bool_override("true", &mut setting);
        assert_eq!(setting, Some(true));
        set_bool_override("false", &mut setting);
        assert_eq!(setting, Some(false));

        // A flag passed on the command line is an explicit choice that a
        // saved "default" line must not erase.
        let mut setting = Some(true);
        set_bool_override("default", &mut setting);
        assert_eq!(setting, Some(true));

        // Unknown values must not turn an explicit override into a default
        // (or the other way round).
        set_bool_override("garbage", &mut setting);
        assert_eq!(setting, Some(true));
    }

    #[test]
    fn gles2_modes_emit_their_distinct_arguments() {
        assert!(Gles2Mode::Off.arguments().is_empty());
        assert_eq!(
            Gles2Mode::PreferContext.arguments(),
            ["--prefer-gles2-context"]
        );
        assert_eq!(Gles2Mode::Compatibility.arguments(), ["--gles2-compat"]);
    }

    #[test]
    fn compatibility_mode_does_not_emit_prefer_context() {
        let args = Gles2Mode::Compatibility.arguments();
        assert!(args.contains(&"--gles2-compat".to_string()));
        assert!(!args.contains(&"--prefer-gles2-context".to_string()));
    }
}

#[cfg(test)]
mod manual_settings_tests {
    use super::*;

    #[test]
    fn atomic_settings_write_keeps_other_data_and_cleans_up_after_failure() {
        let dir = std::env::temp_dir().join(format!("picker-write-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("settings.txt");
        let app_data = dir.join("app-data.txt");
        std::fs::write(&settings_path, "old").unwrap();
        std::fs::write(&app_data, "saved game").unwrap();

        atomic_write_picker_settings(&settings_path, b"new").unwrap();
        assert_eq!(std::fs::read(&settings_path).unwrap(), b"new");
        assert!(atomic_write_picker_settings(&dir, b"failure").is_err());
        assert_eq!(std::fs::read(&settings_path).unwrap(), b"new");
        assert_eq!(std::fs::read(&app_data).unwrap(), b"saved game");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        std::fs::remove_file(settings_path).unwrap();
        std::fs::remove_file(app_data).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    fn settings() -> PickerSettings {
        PickerSettings::from_options(&Options::default(), true)
    }

    #[test]
    fn manual_values_clamp_and_invalid_text_preserves_previous_value() {
        let mut settings = settings();
        let oversized_integer = "9".repeat(200);
        assert_eq!(
            apply_manual_value(&mut settings, MANUAL_DEADZONE, "2", 320.0, 480.0),
            Some("0.95".to_string())
        );
        assert_eq!(settings.deadzone, 0.95);
        assert_eq!(
            apply_manual_value(&mut settings, MANUAL_DEADZONE, "not a number", 320.0, 480.0),
            None
        );
        assert_eq!(settings.deadzone, 0.95);
        assert_eq!(
            apply_manual_value(&mut settings, MANUAL_DEADZONE, "App default", 320.0, 480.0),
            None
        );
        assert_eq!(settings.deadzone, 0.95);
        assert_eq!(
            apply_manual_value(&mut settings, MANUAL_FPS_LIMIT, "999", 320.0, 480.0),
            Some("240".to_string())
        );
        assert_eq!(
            apply_manual_value(&mut settings, MANUAL_FPS_LIMIT, "1e1000", 320.0, 480.0),
            Some("240".to_string())
        );
        assert_eq!(
            apply_manual_value(&mut settings, MANUAL_FPS_LIMIT, "Unlimited", 320.0, 480.0),
            Some("Unlimited".to_string())
        );
        assert_eq!(
            apply_manual_value(
                &mut settings,
                MANUAL_CORRUPTION_MAX_OFFSET,
                "unbounded",
                320.0,
                480.0
            ),
            Some("Unbounded".to_string())
        );
        assert_eq!(
            apply_manual_value(
                &mut settings,
                MANUAL_CORRUPTION_INTENSITY,
                &oversized_integer,
                320.0,
                480.0,
            ),
            Some("64".to_string())
        );
        assert_eq!(
            apply_manual_value(
                &mut settings,
                MANUAL_CORRUPTION_SEED,
                &oversized_integer,
                320.0,
                480.0,
            ),
            Some(u64::MAX.to_string())
        );
        assert_eq!(
            apply_manual_value(&mut settings, MANUAL_CORRUPTION_SEED, "-1", 320.0, 480.0),
            Some("0".to_string())
        );
    }

    #[test]
    fn touch_manual_values_stay_within_current_screen() {
        let mut settings = settings();
        let button_tag = manual_button_tag(Button::A);
        assert_eq!(
            apply_manual_value(&mut settings, button_tag, "999,-1", 320.0, 480.0),
            Some("320,0".to_string())
        );
        assert_eq!(settings.button_to_touch[&Button::A], (320.0, 0.0));
        assert_eq!(settings.controller_to_touch, Some(true));
        assert!(settings.manual_value_overrides.contains(&button_tag));
        assert_eq!(
            apply_manual_value(&mut settings, button_tag, "App default", 320.0, 480.0,),
            Some("App default".to_string())
        );
        assert_eq!(settings.controller_to_touch, None);
        assert!(!settings.manual_value_overrides.contains(&button_tag));
        assert_eq!(
            apply_manual_value(
                &mut settings,
                MANUAL_DPAD_TOUCH,
                "300,470,50,50",
                320.0,
                480.0
            ),
            Some("300,470,20,10".to_string())
        );
        assert_eq!(settings.dpad_to_touch, Some((300.0, 470.0, 20.0, 10.0)));
    }

    #[test]
    fn controller_deadzone_enablement_tracks_stick_mapping_not_tilt() {
        let mut settings = settings();
        settings.analog_stick_tilt_controls = false;
        settings.controller_to_touch = Some(true);
        settings.stick_to_touch = Some((0.0, 0.0, 100.0, 100.0));
        assert!(manual_value_enabled(MANUAL_DEADZONE, &settings));
        settings.stick_to_touch = None;
        assert!(!manual_value_enabled(MANUAL_DEADZONE, &settings));
        assert!(!manual_value_enabled(MANUAL_X_TILT_RANGE, &settings));
        settings.controller_to_touch = None;
        assert!(manual_value_enabled(MANUAL_DEADZONE, &settings));
    }

    #[test]
    fn manual_override_persistence_ignores_unknown_tags() {
        let saved = format!("{MANUAL_DEADZONE},999999,{MANUAL_X_TILT_OFFSET}");
        assert_eq!(
            parse_manual_value_overrides(&saved),
            BTreeSet::from([MANUAL_DEADZONE, MANUAL_X_TILT_OFFSET])
        );
    }

    #[test]
    fn reset_restores_factory_defaults_not_the_command_line() {
        // "Reset all settings" must land on the same baseline as a first
        // launch, whatever the command line said when this picker started.
        let defaults = PickerSettings::factory_defaults(false);
        assert_eq!(defaults.fps_limit, Some(60.0));
        assert_eq!(defaults.scale_hack, None);
        assert_eq!(defaults.orientation, None);
        assert!(!defaults.fullscreen);
        assert_eq!(defaults.renderer_mode, RendererMode::NativeGles);
        assert_eq!(defaults.preserve_dyld_stubs, None);
        assert_eq!(defaults.dladdr, None);
        assert_eq!(defaults.zero_memory_on_alloc, Some(true));
    }

    #[test]
    fn picker_settings_emit_explicit_values_and_preserve_app_defaults() {
        let mut settings = settings();
        settings.fix_texture_min_filter = None;
        settings.present_rotate = None;
        let default_args = quick_options_picker_settings_arguments(&settings);
        assert!(!default_args
            .iter()
            .any(|arg| arg.starts_with("--present-rotate=")));
        assert!(!default_args
            .iter()
            .any(|arg| arg.contains("fix-texture-min-filter")));
        assert!(!default_args.contains(&"--no-controller-to-touch".to_string()));
        assert!(default_args.contains(&"--no-corrupt-game".to_string()));
        assert!(!default_args
            .iter()
            .any(|arg| arg.starts_with("--deadzone=")));
        assert!(!default_args
            .iter()
            .any(|arg| arg.starts_with("--x-tilt-offset=")));
        assert!(!default_args
            .iter()
            .any(|arg| arg.starts_with("--fps-limit=")));
        assert!(!default_args
            .iter()
            .any(|arg| arg == "--preserve-dyld-stubs" || arg == "--dladdr"));
        assert_eq!(
            manual_value_text(&settings, MANUAL_X_TILT_OFFSET).as_deref(),
            Some("App default")
        );
        assert_eq!(
            manual_value_text(&settings, manual_button_tag(Button::A)).as_deref(),
            Some("App default")
        );

        settings.vsync = VsyncMode::On;
        settings.present_mode = PresentMode::Readback;
        settings.fix_texture_min_filter = Some(false);
        settings.present_rotate = Some(90);
        settings.deadzone = 0.25;
        settings.x_tilt_range = 120.0;
        settings.fps_limit = Some(120.0);
        settings.print_fps = true;
        settings.popup_errors = false;
        settings.controller_to_touch = Some(true);
        settings.button_to_touch.insert(Button::A, (12.0, 34.0));
        settings.dpad_to_touch = Some((1.0, 2.0, 3.0, 4.0));
        settings.manual_value_overrides.extend([
            MANUAL_DEADZONE,
            MANUAL_X_TILT_RANGE,
            MANUAL_FPS_LIMIT,
        ]);
        let args = quick_options_picker_settings_arguments(&settings);
        for expected in [
            "--vsync=on",
            "--present-mode=readback",
            "--no-fix-texture-min-filter",
            "--present-rotate=90",
            "--deadzone=0.25",
            "--x-tilt-range=120",
            "--fps-limit=120",
            "--print-fps",
            "--no-error-popup",
            "--button-to-touch=A,12,34",
            "--dpad-to-touch=1,2,3,4",
        ] {
            assert!(args.iter().any(|arg| arg == expected), "missing {expected}");
        }
        assert_eq!(
            args.iter()
                .filter(|arg| arg.as_str() == "--no-controller-to-touch")
                .count(),
            1
        );
        settings.controller_to_touch = None;
        let app_default_args = quick_options_picker_settings_arguments(&settings);
        assert!(!app_default_args.contains(&"--no-controller-to-touch".to_string()));
        assert!(!app_default_args
            .iter()
            .any(|arg| arg.starts_with("--button-to-touch=")));
        assert_eq!(
            apply_manual_value(
                &mut settings,
                MANUAL_X_TILT_OFFSET,
                "App default",
                320.0,
                480.0
            ),
            Some("App default".to_string())
        );
        assert!(!settings
            .manual_value_overrides
            .contains(&MANUAL_X_TILT_OFFSET));
    }
}

#[cfg(test)]
mod limiter_option_tests {
    use super::*;

    #[test]
    fn game_speed_survives_save_and_reset_preserves_inheritance() {
        let options = Options::default();
        let mut settings = PickerSettings::factory_defaults(true);
        assert_eq!(settings.game_speed, None);
        for speed in Speed::ALL.into_iter().map(Some).chain(std::iter::once(None)) {
            settings.game_speed = speed;
            let saved = settings.saved_contents();
            assert_eq!(saved.matches("game_speed=").count(), 1);
            assert_eq!(saved.matches("fps_limit=").count(), 1);
            let restored = PickerSettings::from_saved(&options, true, &saved);
            assert_eq!(restored.game_speed, speed);
            assert_eq!(restored.fps_limit, settings.fps_limit);
        }
        for old in ["", "game_speed=invalid", "game_speed=default"] {
            assert_eq!(PickerSettings::from_saved(&options, true, old).game_speed, None);
        }
    }

    #[test]
    fn speed_dropdown_round_trips_and_keeps_default_distinct_from_normal() {
        let entries = speed_dropdown_spec(Language::English).entries;
        assert_eq!(entries.len(), Speed::ALL.len() + 1);
        assert_eq!(speed_for_tag(0), None);
        assert_eq!(speed_for_tag(-1), None);
        assert_eq!(Speed::from_label("default"), None);
        for speed in Speed::ALL {
            let tag = speed_tag(Some(speed));
            let (label, item_tag) = &entries[tag as usize];
            assert_eq!(*item_tag, tag as NSInteger);
            assert_eq!(speed_for_tag(tag), Some(speed));
            assert_eq!(Speed::from_label(label), Some(speed));
        }
    }

    #[test]
    fn ram_limiter_choices_map_to_labels_and_tags() {
        assert_eq!(memory_limit_label(Language::English, None), "Default");
        assert_eq!(memory_limit_label(Language::English, Some(128)), "128 MB");
        assert_eq!(memory_limit_label(Language::English, Some(512)), "512 MB");
        assert_eq!(memory_limit_label(Language::English, Some(1024)), "1 GB");
        assert_eq!(memory_limit_label(Language::English, Some(2048)), "2 GB");

        assert_eq!(memory_limit_label(Language::English, Some(32)), "32 MB");
        assert_eq!(memory_limit_label(Language::English, Some(64)), "64 MB");
        assert_eq!(memory_limit_label(Language::English, Some(3000)), "3000 MB");
        // A size that isn't a round number of gigabytes stays in megabytes.
        assert_eq!(memory_limit_label(Language::English, Some(1536)), "1536 MB");
        assert_eq!(memory_limit_label(Language::English, Some(3072)), "3 GB");

        for (idx, choice) in MEMORY_LIMIT_CHOICES.iter().enumerate() {
            assert_eq!(memory_limit_tag(*choice), idx as i32);
            assert_eq!(memory_limit_choice(Some(idx as i32)), *choice);
        }
        // A size that isn't a preset keeps the "Custom…" row ticked.
        assert_eq!(memory_limit_tag(Some(10)), MEMORY_LIMIT_CUSTOM_TAG);
        assert_eq!(memory_limit_tag(Some(3000)), MEMORY_LIMIT_CUSTOM_TAG);
        // The "Custom…" row names no size of its own, so it applies nothing.
        assert_eq!(memory_limit_choice(Some(MEMORY_LIMIT_CUSTOM_TAG)), None);
        assert_eq!(memory_limit_choice(Some(i32::MAX)), None);
    }

    #[test]
fn ram_limiter_arguments_are_only_emitted_for_explicit_choices() {
    assert!(quick_options_ram_limiter_arguments(None).is_empty());
    assert_eq!(
        quick_options_ram_limiter_arguments(Some(1024)),
        vec!["--memory-limit=1024"]
    );
    assert_eq!(
        quick_options_ram_limiter_arguments(Some(256)),
        vec!["--memory-limit=256"]
    );
}
#[test]
    fn custom_ram_limiter_sizes_are_typed_in_megabytes() {
        assert_eq!(custom_memory_limit_mb("10"), Some(10));
        assert_eq!(custom_memory_limit_mb("3000"), Some(3000));
        assert_eq!(custom_memory_limit_mb("1"), Some(1));
        assert_eq!(custom_memory_limit_mb("3072"), Some(3072));
        // One digit too many is clamped rather than refused.
        assert_eq!(custom_memory_limit_mb("5000"), Some(CUSTOM_LIMIT_MAX_MB));
        // Nothing to apply.
        assert_eq!(custom_memory_limit_mb(""), None);
        assert_eq!(custom_memory_limit_mb("0"), None);
        assert_eq!(custom_memory_limit_mb("0000"), None);
        assert_eq!(custom_memory_limit_mb("12a"), None);
        assert_eq!(custom_memory_limit_mb("12345"), None);
        // The keypad echoes the size the way the dropdown would name it.
        assert_eq!(custom_memory_limit_display(""), "—");
        assert_eq!(custom_memory_limit_display("10"), "10 MB");
        assert_eq!(custom_memory_limit_display("3000"), "3000 MB");
        assert_eq!(custom_memory_limit_display("3072"), "3 GB");
        assert_eq!(custom_memory_limit_display("0"), "0 MB");
    }

    #[test]
    fn the_ram_limiter_dropdown_ends_with_a_custom_row() {
        let spec = memory_limit_dropdown_spec(Language::English);
        assert_eq!(spec.entries.len(), MEMORY_LIMIT_CHOICES.len() + 1);
        let (title, tag) = spec.entries.last().unwrap();
        assert_eq!(title.as_str(), "Custom…");
        assert_eq!(*tag, MEMORY_LIMIT_CUSTOM_TAG as NSInteger);
        // Every preset keeps the tag its position gives it.
        for (idx, (title, tag)) in spec.entries.iter().enumerate().take(MEMORY_LIMIT_CHOICES.len())
        {
            assert_eq!(*tag, idx as NSInteger);
            assert_eq!(title.as_str(), memory_limit_label(Language::English, MEMORY_LIMIT_CHOICES[idx]).as_str());
        }
    }

}

#[cfg(test)]
mod unlock_animation_tests {
    use super::*;

    #[test]
    fn ios4_unlock_flies_in_radially_from_off_screen_to_grid_slots() {
        let screen = CGSize {
            width: 320.0,
            height: 460.0,
        };
        let mut centers = Vec::new();
        let mut label_offsets = Vec::new();
        for row in 0..4 {
            for col in 0..3 {
                centers.push(CGPoint {
                    x: 69.0 + (col as CGFloat) * 91.0,
                    y: 80.0 + (row as CGFloat) * 88.0,
                });
                label_offsets.push(44.0);
            }
        }
        let targets = compute_unlock_cell_targets(&centers, &label_offsets, screen);
        assert_eq!(targets.len(), 12);

        // Every cell starts completely off-screen at t = 0.0 and lands at its
        // resting slot with identity scale and full opacity at t = 1.0.
        for (center, target) in centers.iter().zip(targets.iter()) {
            let (dx0, dy0, _, scale0, alpha0) = unlock_cell_state_at(target, 0.0);
            let start_x = center.x + dx0;
            let start_y = center.y + dy0;
            let off_screen = start_x < -ICON_SIZE.width / 2.0
                || start_x > screen.width + ICON_SIZE.width / 2.0
                || start_y < -ICON_SIZE.height / 2.0
                || start_y > screen.height + ICON_SIZE.height / 2.0;
            assert!(off_screen);
            assert!((scale0 - HOME_UNLOCK_START_SCALE).abs() < 1e-4);
            assert_eq!(alpha0, 0.0);

            let (dx1, dy1, label_dy1, scale1, alpha1) = unlock_cell_state_at(target, 1.0);
            assert!(dx1.abs() < 1e-4);
            assert!(dy1.abs() < 1e-4);
            assert!(label_dy1.abs() < 1e-4);
            assert!((scale1 - 1.0).abs() < 1e-4);
            assert!((alpha1 - 1.0).abs() < 1e-4);
        }

        // Corner cells are staggered behind inner cells.
        assert!(targets[0].norm_dist > targets[4].norm_dist);
    }
}

#[cfg(test)]
mod pop_dialog_animation_tests {
    use super::*;

    #[test]
    fn settings_and_delete_share_centered_pop_profile_and_timing() {
        assert_eq!(DELETE_DIALOG_APPEAR_DURATION, Duration::from_millis(200));
        assert_eq!(DELETE_DIALOG_DISAPPEAR_DURATION, Duration::from_millis(150));

        let (open_scale_0, open_alpha_0) = pop_dialog_state_at(0.0, true);
        assert!((open_scale_0 - DELETE_DIALOG_START_SCALE as CGFloat).abs() < 1e-5);
        assert_eq!(open_alpha_0, 0.0);

        let (open_scale_1, open_alpha_1) = pop_dialog_state_at(1.0, true);
        assert!((open_scale_1 - 1.0).abs() < 1e-5);
        assert!((open_alpha_1 - 1.0).abs() < 1e-5);

        let (close_scale_0, close_alpha_0) = pop_dialog_state_at(0.0, false);
        assert!((close_scale_0 - 1.0).abs() < 1e-5);
        assert!((close_alpha_0 - 1.0).abs() < 1e-5);

        let (close_scale_1, close_alpha_1) = pop_dialog_state_at(1.0, false);
        assert!((close_scale_1 - DELETE_DIALOG_START_SCALE as CGFloat).abs() < 1e-5);
        assert_eq!(close_alpha_1, 0.0);

        let (mid_open_scale, mid_open_alpha) = pop_dialog_state_at(0.5, true);
        let (mid_close_scale, mid_close_alpha) = pop_dialog_state_at(0.5, false);
        assert!(mid_open_scale > 0.95 && mid_open_alpha > 0.85);
        assert!((mid_open_alpha + mid_close_alpha - 1.0).abs() < 1e-5);
        assert!(mid_close_scale < 0.85);
    }
}

#[cfg(test)]
mod settings_category_tests {
    use super::*;

    #[test]
    fn every_category_has_a_localized_title_and_an_icon_file() {
        for (_, title, icon) in SETTINGS_CATEGORIES {
            // Unmapped titles fall through unchanged, which is untranslated.
            let arabic = settings_category_title(Language::Arabic, title);
            assert_ne!(arabic, title, "{title} has no Arabic title");
            let path = format!("res/settings_icons/{icon}.png");
            assert!(std::path::Path::new(&path).exists(), "missing {path}");
        }
    }
}

#[cfg(test)]
mod settings_reset_tests {
    use super::*;

    #[test]
    fn reset_mapping_covers_the_explicit_fix_and_debug_switches() {
        let mut settings = PickerSettings::factory_defaults(false);
        settings.skip_movie_player = Some(true);
        settings.fix_text = Some(true);
        settings.legacy_gles_buffers = Some(true);
        settings.debug_log = Some(true);
        for selector in [
            "skipMoviePlayer:",
            "fixText:",
            "legacyGlesBuffers:",
            "debugLog:",
        ] {
            assert_eq!(toggle_value_for_selector(&settings, selector), Some(true));
        }
    }
}
