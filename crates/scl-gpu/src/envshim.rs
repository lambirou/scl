//! Environment variables under their SCL_ names, with the former LARP_ names read as a fallback.
//! A script or a launcher written for the old name keeps working while the new name takes precedence.

pub(crate) fn var(name: &str) -> Result<String, std::env::VarError> {
    match std::env::var(name) {
        Ok(v) => Ok(v),
        Err(std::env::VarError::NotPresent) => {
            let legacy = name.replacen("SCL_", "LARP_", 1);
            if legacy == name {
                Err(std::env::VarError::NotPresent)
            } else {
                std::env::var(&legacy)
            }
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).or_else(|| {
        let legacy = name.replacen("SCL_", "LARP_", 1);
        if legacy == name {
            None
        } else {
            std::env::var_os(legacy)
        }
    })
}
