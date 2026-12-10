//! The boundary to the sandbox vendor.
//!
//! Everything vendor-specific (URLs, state names, error codes, permission
//! names) lives below this module. The rest of boatparty sees the
//! [`Provider`] trait, the plain data types here and [`ProviderError`].
//! boat is the only implementation; later phases add operations to the
//! trait, not error plumbing.

mod boat;
pub mod error;
pub mod sandbox;
pub mod snapshot;

use std::fmt;
use std::path::Path;
use std::str::FromStr;

pub use error::{
    BillingReason, BusyReason, CapacityReason, ConcurrencyReason, ErrorKind, ProviderError,
    ScopeDenial, StartRefusal, StartWindow,
};
pub use sandbox::{
    CreateSandbox, Deletion, DeletionStatus, Hydration, Resumed, Sandbox, SandboxCost,
    SandboxState, SshAccess, StopOperation, StopStatus,
};
pub use snapshot::{SavedSnapshot, SnapshotAllowance, SnapshotStatus};

use crate::account::ApiKey;
use crate::error::AppError;

/// Overrides the provider's API base URL (tests point it at a local fake).
pub const API_URL_ENV: &str = "BOATPARTY_BOAT_API_URL";

pub fn valid_variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Metadata safe to display. Variable values never cross the provider boundary.
pub struct Environment {
    pub id: String,
    pub name: String,
    pub version: u64,
    pub names: Option<Vec<String>>,
    pub injects_secrets: bool,
    pub isolated_at_creation: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EnvironmentPin {
    pub name: Option<String>,
    pub version: Option<u64>,
}

impl EnvironmentPin {
    pub fn warning(&self, expected: Option<&str>, version: Option<u64>) -> Option<String> {
        // Boat reports this pin for sandboxes created with noEnv.
        if expected.is_none() && self.name.as_deref() == Some("base") && self.version == Some(1) {
            return None;
        }
        if self.name.as_deref() == expected && (version.is_none() || version == self.version) {
            return None;
        }
        let label = |name: Option<&str>, version: Option<u64>| {
            let mut label = name.unwrap_or("none").to_owned();
            if let Some(version) = version {
                label.push_str(&format!(" v{version}"));
            }
            label
        };
        Some(format!(
            "env: {} (expected {})",
            label(self.name.as_deref(), self.version),
            label(expected, version)
        ))
    }
}

/// One sandbox vendor.
pub trait Provider {
    fn environments(&self) -> Result<Vec<Environment>, ProviderError>;
    fn create_environment(&self, name: &str) -> Result<Environment, ProviderError>;
    fn create_builder_environment(&self, name: &str) -> Result<Environment, ProviderError>;
    fn delete_environment(&self, id: &str) -> Result<(), ProviderError>;
    fn change_secret(&self, id: &str, key: &str, value: Option<&str>)
    -> Result<u64, ProviderError>;
    fn upgrade_environment(&self, id: &str, sandbox: &str) -> Result<(), ProviderError>;
    /// Account-wide limits and usage.
    fn limits(&self) -> Result<AccountLimits, ProviderError>;

    /// Check that the credential is valid and allows everything boatparty does.
    fn check_credential(&self) -> Result<CredentialCheck, ProviderError>;

    /// Every sandbox carrying the label `key=value`.
    fn list_by_label(&self, key: &str, value: &str) -> Result<Vec<Sandbox>, ProviderError>;

    /// [`Provider::list_by_label`] with each sandbox's machine time this
    /// month, when the provider reports it.
    fn list_by_label_with_cost(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<(Sandbox, Option<SandboxCost>)>, ProviderError>;

    /// One sandbox. A sandbox that does not exist comes back as
    /// [`SandboxState::Gone`], not as an error.
    fn get(&self, id: &str) -> Result<Sandbox, ProviderError>;

    /// Create a sandbox. Safe to repeat with the same idempotency key.
    fn create(&self, request: &CreateSandbox) -> Result<Sandbox, ProviderError>;

    /// Start a stopped sandbox again with this auto-stop length.
    fn resume(&self, id: &str, ttl_seconds: u64) -> Result<Resumed, ProviderError>;

    /// Stop a sandbox, keeping its disk. Returns once the stop is accepted.
    fn force_stop(&self, id: &str) -> Result<(), ProviderError>;
    fn stop(&self, id: &str) -> Result<(), ProviderError>;

    /// Set the auto-stop deadline to now plus `ttl_seconds`.
    fn set_ttl(&self, id: &str, ttl_seconds: u64) -> Result<(), ProviderError>;

    /// Delete a sandbox and its data. Asynchronous: poll [`Provider::deletion`].
    fn delete(&self, id: &str) -> Result<Deletion, ProviderError>;

    /// The progress of an accepted deletion.
    fn deletion(&self, operation_id: &str) -> Result<Deletion, ProviderError>;

    /// Authorize an OpenSSH public key on a running sandbox and say how to
    /// reach it, including the host key to pin.
    fn authorize_ssh_key(&self, id: &str, public_key: &str) -> Result<SshAccess, ProviderError>;

    /// Write a local file to `remote_path` on a running sandbox by the
    /// provider's bulk route. Any URL or token involved stays inside the
    /// provider and never appears in an error.
    fn upload_file(&self, id: &str, remote_path: &str, file: &Path) -> Result<(), ProviderError>;

    /// Read `remote_path` on a running sandbox into the local `file` by the
    /// provider's bulk route; returns the bytes written. The same secrecy
    /// rule as [`Provider::upload_file`] holds.
    fn download_file(&self, id: &str, remote_path: &str, file: &Path)
    -> Result<u64, ProviderError>;

    /// Freeze a sandbox's disk under `name` (its last snapshot when it is
    /// stopped). Answers at once with the save in progress. Saving an
    /// existing name replaces it only once the new save is ready.
    fn save_snapshot(&self, sandbox_id: &str, name: &str) -> Result<SavedSnapshot, ProviderError>;

    /// One saved snapshot; `None` when no such name exists.
    fn saved_snapshot(&self, name: &str) -> Result<Option<SavedSnapshot>, ProviderError>;

    /// The saved snapshots named exactly `name`, and the account's
    /// saved-snapshot allowance when the provider reports it.
    fn saved_snapshots(
        &self,
        name: &str,
    ) -> Result<(Vec<SavedSnapshot>, Option<SnapshotAllowance>), ProviderError>;

    /// Remove a saved snapshot; `false` when it did not exist. Sandboxes
    /// already started from it are unaffected.
    fn delete_saved_snapshot(&self, name: &str) -> Result<bool, ProviderError>;

    /// Expose a port of a running sandbox on a public HTTPS URL. The same
    /// sandbox and port always get the same URL. A gated URL carries its
    /// access token, so the answer is a secret: no error ever contains it.
    fn desktop_link(&self, id: &str) -> Result<String, ProviderError>;

    fn host_port(&self, id: &str, request: &HostPort) -> Result<HostedPort, ProviderError>;
}

/// A port to expose on a public URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPort {
    pub port: u16,
    /// No access token: anyone who knows the URL can open it.
    pub public: bool,
    /// The service listens on the sandbox's loopback address only.
    pub localhost: bool,
    pub title: Option<String>,
}

/// An exposed port. `url` opens it, token included when it is gated; it is
/// left out of `Debug` so it cannot reach a log by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct HostedPort {
    pub port: u16,
    pub url: String,
    /// Opening the URL needs its access token.
    pub protected: bool,
    pub localhost: bool,
}

impl fmt::Debug for HostedPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostedPort")
            .field("port", &self.port)
            .field("url", &"<redacted>")
            .field("protected", &self.protected)
            .field("localhost", &self.localhost)
            .finish()
    }
}

/// Open the provider described by the account settings with this key.
pub fn connect(api_url: Option<&str>, key: ApiKey) -> Result<Box<dyn Provider>, AppError> {
    let env_url = std::env::var(API_URL_ENV)
        .ok()
        .filter(|value| !value.is_empty());
    let url = env_url.as_deref().or(api_url);
    Ok(Box::new(boat::BoatProvider::new(url, key)?))
}

/// What the user should run to get a credential with the right scope.
pub fn credential_help() -> CredentialHelp {
    boat::credential_help()
}

/// Check that a pasted credential has the provider's key format, without
/// echoing it. Returns a reason when it does not.
pub fn check_key_format(key: &str) -> Result<(), String> {
    boat::check_key_format(key)
}

/// The name of the only provider, as written in `account.toml`.
pub const PROVIDER_NAME: &str = "boat";

/// Sandbox machine sizes, smallest first (the order compares them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MachineSize {
    Small,
    Default,
    Large,
    XLarge,
}

impl MachineSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Default, Self::Large, Self::XLarge];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Default => "default",
            Self::Large => "large",
            Self::XLarge => "xlarge",
        }
    }
}

impl fmt::Display for MachineSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MachineSize {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|size| size.as_str() == value)
            .ok_or_else(|| {
                format!("unknown machine size {value:?}; expected small, default, large or xlarge")
            })
    }
}

/// Usage of one rolling start window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowUsage {
    pub limit: u64,
    pub used: u64,
    pub remaining: u64,
}

/// Starts used and left in each rolling window. A `None` window is unlimited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartUsage {
    pub unlimited: bool,
    pub minute: Option<WindowUsage>,
    pub hour: Option<WindowUsage>,
    pub day: Option<WindowUsage>,
}

/// VM time included in the plan for the current billing period.
#[derive(Debug, Clone, PartialEq)]
pub struct IncludedTime {
    /// Hours of a `default` machine included this period.
    pub vm_hours: f64,
    /// Hours of a `default` machine left this period.
    pub vm_hours_remaining: f64,
    /// When the included amounts reset (RFC 3339), if known.
    pub period_end: Option<String>,
}

/// Whether the account can create a machine of one size now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeAvailability {
    pub size: MachineSize,
    pub available: bool,
    pub reason: Option<String>,
}

/// Prices the account pays past its plan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OveragePrices {
    /// Dollars per hour of a `default` machine.
    pub vm_hour_dollars: Option<f64>,
    /// Dollars per day for each saved snapshot above the included count.
    pub saved_snapshot_day_dollars: Option<f64>,
}

/// A start window that is full now, as the provider reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFull {
    pub window: StartWindow,
    /// When the window has room again (RFC 3339), if known.
    pub frees_at: Option<String>,
}

/// Account-wide limits and usage.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountLimits {
    pub can_start: bool,
    pub start_blocked_reason: Option<String>,
    pub starts: StartUsage,
    /// Set only while a start window is full.
    pub window_full: Option<WindowFull>,
    pub running_sandboxes: u64,
    pub max_running_sandboxes: u64,
    pub included: Option<IncludedTime>,
    pub sizes: Vec<SizeAvailability>,
    pub overage: OveragePrices,
    /// What the next start costs now: 0 inside every limit, `None` when it would be refused.
    pub next_start_dollars: Option<f64>,
    /// The account pays for starts past its plan's limits (boat's extra
    /// starts are on and below their monthly cap), so a full window does not
    /// stop a start; the provider still refuses past its own hard caps.
    pub extra_starts: bool,
}

/// The outcome of checking a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialCheck {
    /// Valid and allows every permission boatparty needs.
    Complete,
    /// Valid, but these permissions are missing.
    MissingPermissions(Vec<String>),
    /// Valid, but limited to particular sandboxes or environments.
    RestrictedResources,
    /// Rejected by the provider.
    Invalid,
    /// Past its expiry.
    Expired,
}

/// How to obtain a credential with the right scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialHelp {
    /// Every permission boatparty needs.
    pub permissions: Vec<&'static str>,
    /// A command that creates such a credential and prints it.
    pub create_command: String,
    /// A command that creates such a credential and stores it with `boatparty login`.
    pub create_and_login_command: String,
    /// The provider CLI and its arguments that create such a credential and
    /// print it as JSON with the key in `secret` (for `login --create-key`).
    pub create_program: &'static str,
    pub create_args: Vec<String>,
}
