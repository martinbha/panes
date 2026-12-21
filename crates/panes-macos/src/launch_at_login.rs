use objc2::rc::Retained;
use objc2_foundation::{NSBundle, ns_string};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use panes_platform::{LaunchAtLoginStatus, PlatformError, PlatformResult};

fn main_app_service() -> Option<Retained<SMAppService>> {
    // A standalone executable (for example, cargo run) has no app to register.
    let bundle = NSBundle::mainBundle();
    if bundle.bundleIdentifier().is_none() || !bundle.bundlePath().hasSuffix(ns_string!(".app")) {
        return None;
    }
    // SAFETY: This returns the system service for the current application.
    Some(unsafe { SMAppService::mainAppService() })
}

pub(crate) fn status() -> PlatformResult<LaunchAtLoginStatus> {
    let Some(service) = main_app_service() else {
        return Ok(LaunchAtLoginStatus::Unavailable);
    };
    // SAFETY: The service remains retained during the status query.
    Ok(status_from_native(unsafe { service.status() }))
}

pub(crate) fn set_enabled(enabled: bool) -> PlatformResult<()> {
    let service = main_app_service().ok_or(PlatformError::Unsupported(
        "Open Panes.app from Applications to manage launch at login.",
    ))?;
    // SAFETY: The service remains retained during the status query.
    let status = status_from_native(unsafe { service.status() });
    if !status.is_available() {
        return Err(PlatformError::Unsupported(
            "macOS could not determine the login item status for Panes.",
        ));
    }
    if enabled && status.is_configured() || !enabled && !status.has_registration() {
        return Ok(());
    }

    let result = if enabled {
        // SAFETY: the receiver is the retained main-app service object.
        unsafe { service.registerAndReturnError() }
    } else {
        // SAFETY: the receiver is the retained main-app service object.
        unsafe { service.unregisterAndReturnError() }
    };
    result.map_err(|error| {
        PlatformError::Native(format!(
            "macOS could not turn {} launch at login. {} Check Login Items in System Settings.",
            if enabled { "on" } else { "off" },
            error.localizedDescription()
        ))
    })
}

fn status_from_native(status: SMAppServiceStatus) -> LaunchAtLoginStatus {
    match status {
        // A fresh app can report NotFound until its first successful registration.
        SMAppServiceStatus::NotFound | SMAppServiceStatus::NotRegistered => {
            LaunchAtLoginStatus::Disabled
        }
        SMAppServiceStatus::Enabled => LaunchAtLoginStatus::Enabled,
        SMAppServiceStatus::RequiresApproval => LaunchAtLoginStatus::RequiresApproval,
        _ => LaunchAtLoginStatus::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_test_executable_cannot_register_as_a_login_item() {
        assert_eq!(status(), Ok(LaunchAtLoginStatus::Unavailable));
    }

    #[test]
    fn maps_every_documented_service_status() {
        assert_eq!(
            status_from_native(SMAppServiceStatus::NotRegistered),
            LaunchAtLoginStatus::Disabled
        );
        assert_eq!(
            status_from_native(SMAppServiceStatus::Enabled),
            LaunchAtLoginStatus::Enabled
        );
        assert_eq!(
            status_from_native(SMAppServiceStatus::RequiresApproval),
            LaunchAtLoginStatus::RequiresApproval
        );
        assert_eq!(
            status_from_native(SMAppServiceStatus::NotFound),
            LaunchAtLoginStatus::Disabled
        );
        assert_eq!(
            status_from_native(SMAppServiceStatus(99)),
            LaunchAtLoginStatus::Unavailable
        );
    }
}
