//! `cc-store ways <folder>...`: checks whether zex would use what's in these
//! folders, by zex's own rule ([`trust::chain`]). Below a folder others can write
//! to, zex caches nothing, and about 140 tests fail because of that alone.

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use zex_pkg::trust;

/// Whether all of them are fine. Prints each problem once per folder on the way.
pub fn look(folders: &[OsString]) -> io::Result<bool> {
    let mut said = Vec::new();
    for f in folders {
        let f = std::path::absolute(Path::new(f))?;
        // Check something inside it: the folder itself may be `/tmp`, open to all but sticky.
        for u in trust::chain(&f.join("new")) {
            if said.contains(&u.at) {
                continue;
            }
            let mode = std::fs::symlink_metadata(&u.at).map_or(0, |m| m.mode() & 0o7777);
            println!(
                "RED {}: {} (mode {mode:04o})",
                trust::name(&f),
                u.why.of(&u.at)
            );
            said.push(u.at);
        }
    }
    Ok(said.is_empty())
}
