// Allow the crate to have a non-snake-case name (touchHLE).
// This also allows items in the crate to have non-snake-case names.
#![allow(non_snake_case)]

/// Current version. See `build.rs` for how this is generated.
pub const VERSION: &str = include_str!(concat!(env!("OUT_DIR"), "/version.txt"));

/// Short Git commit hash for this build.
/// It omits the display version and dirty suffix.
/// Falls back to `"git rev. unknown"` outside a Git checkout.
pub const COMMIT_HASH: &str = include_str!(concat!(env!("OUT_DIR"), "/commit_hash.txt"));

// Environment variables set by GitHub Actions
pub const GITHUB_REPOSITORY: Option<&str> = option_env!("GITHUB_REPOSITORY");
pub const GITHUB_SERVER_URL: Option<&str> = option_env!("GITHUB_SERVER_URL");
pub const GITHUB_RUN_ID: Option<&str> = option_env!("GITHUB_RUN_ID");
pub const GITHUB_REF_NAME: Option<&str> = option_env!("GITHUB_REF_NAME");
pub const GITHUB_EVENT_NAME: Option<&str> = option_env!("GITHUB_EVENT_NAME");
pub const GITHUB_RUN_NUMBER: Option<&str> = option_env!("GITHUB_RUN_NUMBER");

/// Update channel this build was published to: `"nightly"` or `"stable"`.
/// Set by the release workflow; `None` for local builds.
pub const RELEASE_CHANNEL: Option<&str> = option_env!("HYPERHLE_RELEASE_CHANNEL");

/// Run number of the workflow run that built this binary, which orders nightly
/// builds. `None` outside GitHub Actions.
pub fn run_number() -> Option<u64> {
    GITHUB_RUN_NUMBER?.parse().ok()
}

pub fn branding() -> &'static str {
    if GITHUB_RUN_ID.is_none() {
        return "";
    }
    if GITHUB_EVENT_NAME == Some("create")
        && VERSION
            .strip_prefix('v')
            .is_some_and(|v| v == env!("CARGO_PKG_VERSION"))
        && GITHUB_REF_NAME.unwrap() == VERSION
    {
        return "";
    }
    if (GITHUB_REPOSITORY, GITHUB_REF_NAME) == (Some("touchHLE/touchHLE"), Some("trunk")) {
        "PREVIEW"
    } else {
        "UNOFFICIAL"
    }
}
