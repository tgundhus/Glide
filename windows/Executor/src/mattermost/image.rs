/// A Windows Installer rollback file can only justify a restart hint.
/// It never authenticates an app, window or recipient.
pub(crate) fn rollback(path: &str) -> bool {
    path.to_ascii_lowercase()
        .strip_prefix(r"c:\config.msi\")
        .and_then(|name| name.strip_suffix(".rbf"))
        .is_some_and(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::rollback;

    #[test]
    fn stale_hint_requires_a_local_installer_rollback_image() {
        assert!(rollback(r"C:\Config.Msi\a1B2C3d4.RBF"));
        for path in [
            r"C:\Program Files\Mattermost\Mattermost.exe",
            r"C:\Temp\12345678.rbf",
            r"C:\Config.Msi\0000000g.rbf",
            r"C:\Config.Msi\00000000.rbf.exe",
            r"C:\Config.Msi\sub\12345678.rbf",
        ] {
            assert!(!rollback(path));
        }
    }
}
