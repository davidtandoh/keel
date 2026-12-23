/// Keep disk probes inside a fixture. `HOME` does not cover the absolute paths
/// that `keel inspect` reads, so without these stubs a test measures whatever
/// the host keeps there and can use up the probe deadline.
/// `bin` must come first on the fixture's `PATH`. Its parent is the fixture.
fn confine_disk_probes(bin: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;

    for (name, script) in [
        (
            "du",
            r#"root=${0%/bin/du}
for path do :; done
case "$path" in "$root"/*) exec /usr/bin/du "$@" ;; esac
printf '0\t%s\n' "$path"
"#,
        ),
        // Not tmpfs, so the host's /tmp is never listed.
        (
            "df",
            r#"for path do :; done
[ "$path" = /tmp ] || exec /bin/df "$@"
printf 'Filesystem Type 1024-blocks Used Available Capacity Mounted on\n'
printf 'fixture fixture 1 0 1 0%% /tmp\n'
"#,
        ),
    ] {
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}
