use std::path::Path;

#[derive(Debug)]
#[cfg_attr(windows, derive(serde::Deserialize, serde::Serialize))]
pub(crate) struct DeleteFailure {
    pub reason: String,
    pub during_unlock: bool,
    pub access_denied: bool,
}

pub(crate) fn delete_one(path: &Path, unlock: bool, force: bool) -> Result<(), DeleteFailure> {
    if let Some(reason) = ffrm::block_reason(path) {
        return Err(DeleteFailure {
            reason: reason.into(),
            during_unlock: false,
            access_denied: false,
        });
    }

    #[cfg(windows)]
    {
        if unlock {
            ffrm::release_checked(path, force).map_err(|error| windows_failure(error, true))?;
        }
        ffrm::delete_checked(path, true).map_err(|error| windows_failure(error, false))?;
    }

    #[cfg(target_os = "macos")]
    {
        if unlock {
            ffrm::release(path, force).map_err(|reason| DeleteFailure {
                reason,
                during_unlock: true,
                access_denied: false,
            })?;
        }
        ffrm::delete_path(path, true).map_err(|reason| DeleteFailure {
            reason,
            during_unlock: false,
            access_denied: false,
        })?;
    }
    Ok(())
}

#[cfg(windows)]
fn windows_failure(error: ffrm::WindowsOperationError, during_unlock: bool) -> DeleteFailure {
    DeleteFailure {
        reason: error.reason,
        during_unlock,
        access_denied: error.access_denied,
    }
}
