//! Packages of npm for the copy of a project on the other PC. They are installed
//! there once for each list of them.
use usync_jobs::run::Look;

/// A file that is there once the packages are installed. `None` without npm.
pub fn mark(look: &Look) -> Option<String> {
    let list = look.hash("package-lock.json").or_else(|| look.hash("package.json"))?;
    Some(format!("node_modules\\.usync-{}", &list[..16]))
}

/// The command that installs them. It leaves the mark only when all went well,
/// and npm makes no folder when there is nothing to install.
pub fn install(look: &Look, mark: &str) -> String {
    let how = if look.hash("package-lock.json").is_some() { "ci" } else { "install --no-package-lock" };
    format!("npm {how} --no-audit --no-fund --loglevel=error && (if not exist node_modules md node_modules) && type nul > {mark}")
}
