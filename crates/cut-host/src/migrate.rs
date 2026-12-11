// SPDX-License-Identifier: GPL-3.0-or-later

//! `cuthulhu-cutd migrate-tokens`: the fork's one-off step for a Pi set up while the fork's Cut
//! Host had no sign-in. Its `cutd.toml` has no `[tokens]` table, which this daemon refuses to start
//! on (`config::Config::load`). The step backs the file up, gives it one client token, and prints
//! that token for the desktops to pair with. Kept in its own file because upstream never had a
//! token-less daemon and has nothing to migrate.
//!
//! Idempotent: a file that already names a client is left untouched, so running it twice (or from
//! an update script on every upgrade) changes nothing the second time.

use std::path::{Path, PathBuf};

/// What a run did.
#[derive(Debug, PartialEq, Eq)]
pub enum Migrated {
    /// The file already had a `[tokens]` table with at least one client. Nothing was written.
    AlreadySignedIn,
    /// A token was added under `client`; the original is at `backup`.
    Added { client: String, token: String, backup: PathBuf },
}

#[derive(Debug)]
pub struct MigrateError(pub String);

impl std::fmt::Display for MigrateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for MigrateError {}

/// The client name the added token is filed under. One token for every desktop: the fork had no
/// per-client names, and an operator who wants them adds lines under it (docs/cut-host.md).
pub const CLIENT: &str = "desktops";

pub fn migrate_tokens(path: &Path) -> Result<Migrated, MigrateError> {
    let text = std::fs::read_to_string(path).map_err(|e| MigrateError(format!("{}: {e}", path.display())))?;
    let table: toml::Table =
        toml::from_str(&text).map_err(|e| MigrateError(format!("{}: not valid TOML ({})", path.display(), first_line(&e))))?;

    let tokens = table.get("tokens");
    match tokens {
        Some(toml::Value::Table(t)) if t.values().any(|v| v.as_str().is_some_and(|s| !s.is_empty())) => {
            return Ok(Migrated::AlreadySignedIn);
        }
        // An empty `[tokens]` table, or one holding only blanks, is a hand edit this step should not
        // guess about: appending a second `[tokens]` header would make the file invalid TOML.
        Some(_) => {
            return Err(MigrateError(format!(
                "{} has a [tokens] entry with no usable token; add a line such as `{CLIENT} = \"<token>\"` under it by hand",
                path.display()
            )))
        }
        None => {}
    }

    // The pre-`[tokens]` single `token = "..."` keeps working as the one client's token, so a
    // desktop that still holds it needs no new pairing.
    let (token, mut kept) = match table.get("token").and_then(|v| v.as_str()) {
        Some(old) if !old.is_empty() => (old.to_string(), without_token_line(&text)),
        _ => (fresh_token()?, text.clone()),
    };

    let backup = backup_path(path);
    std::fs::copy(path, &backup).map_err(|e| MigrateError(format!("backing up to {}: {e}", backup.display())))?;

    if !kept.ends_with('\n') {
        kept.push('\n');
    }
    kept.push_str(&format!(
        "\n# Added by `cuthulhu-cutd migrate-tokens`: every desktop pairs with this token once.\n[tokens]\n{CLIENT} = \"{token}\"\n"
    ));
    // Checked before it replaces anything: a file this step cannot read back would stop the daemon.
    toml::from_str::<toml::Table>(&kept).map_err(|e| MigrateError(format!("the migrated file would not parse ({})", first_line(&e))))?;
    write_secret(path, &kept)?;
    Ok(Migrated::Added { client: CLIENT.into(), token, backup })
}

fn first_line(e: &toml::de::Error) -> String {
    // The full Display quotes the offending source line, which may hold a secret.
    e.to_string().lines().next().unwrap_or_default().to_string()
}

/// The file without its top-level `token = ...` line, which is moving under `[tokens]`.
fn without_token_line(text: &str) -> String {
    let mut out = String::new();
    let mut top_level = true;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with('[') {
            top_level = false;
        }
        if top_level && (t.starts_with("token ") || t.starts_with("token=")) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// `cutd.toml.bak-pre-tokens`, or with a number when that is taken: an earlier backup is never
/// overwritten, since it may be the only copy of what the file held before any migration.
fn backup_path(path: &Path) -> PathBuf {
    let base = format!("{}.bak-pre-tokens", path.display());
    let mut candidate = PathBuf::from(&base);
    let mut n = 1;
    while candidate.exists() {
        candidate = PathBuf::from(format!("{base}.{n}"));
        n += 1;
    }
    candidate
}

fn fresh_token() -> Result<String, MigrateError> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| MigrateError("the system random source failed".into()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Atomically, with the file readable by its owner only: it now holds a secret that lets a client
/// move a blade. The owner is the original file's, not whoever ran this: run with `sudo`, a
/// root-owned 0600 file is one the daemon's own `cuthulhu` account can no longer read.
fn write_secret(path: &Path, text: &str) -> Result<(), MigrateError> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".{}.migrating", path.file_name().and_then(|n| n.to_str()).unwrap_or("cutd.toml")));
    std::fs::write(&tmp, text).map_err(|e| MigrateError(format!("writing {}: {e}", tmp.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let restrict = || -> std::io::Result<()> {
            let original = std::fs::metadata(path)?;
            std::os::unix::fs::chown(&tmp, Some(original.uid()), Some(original.gid()))?;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
        };
        if let Err(e) = restrict() {
            let _ = std::fs::remove_file(&tmp);
            return Err(MigrateError(format!("giving {} the original's owner: {e}", tmp.display())));
        }
    }
    std::fs::rename(&tmp, path).map_err(|e| MigrateError(format!("replacing {}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn file(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cutd.toml");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn a_tokenless_file_gains_a_token_the_daemon_accepts_and_keeps_a_backup() {
        let original = "bind = \"192.168.1.10:7878\"\ncert_dir = \"/var/lib/cuthulhu\"\n";
        let (_dir, path) = file(original);
        assert!(Config::load(&path).is_err(), "the precondition: the daemon refuses this file");

        let Migrated::Added { client, token, backup } = migrate_tokens(&path).unwrap() else { panic!("expected a token") };
        assert_eq!(client, CLIENT);
        assert_eq!(token.len(), 64);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);

        let config = Config::load(&path).unwrap();
        assert_eq!(config.tokens.get(CLIENT), Some(&token));
        assert_eq!(config.bind.to_string(), "192.168.1.10:7878", "the rest of the file is kept");
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let (_dir, path) = file("bind = \"127.0.0.1:7878\"\n");
        migrate_tokens(&path).unwrap();
        let after_first = std::fs::read_to_string(&path).unwrap();
        assert_eq!(migrate_tokens(&path).unwrap(), Migrated::AlreadySignedIn);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after_first);
    }

    #[test]
    fn a_file_already_signed_in_is_left_alone() {
        let text = "bind = \"127.0.0.1:7878\"\n\n[tokens]\nlaptop = \"abc\"\n";
        let (dir, path) = file(text);
        assert_eq!(migrate_tokens(&path).unwrap(), Migrated::AlreadySignedIn);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no backup for a file left alone");
    }

    #[test]
    fn the_old_single_token_moves_under_tokens_so_its_desktops_keep_working() {
        let (_dir, path) = file("token = \"old-secret\"\nbind = \"127.0.0.1:7878\"\n");
        let Migrated::Added { token, .. } = migrate_tokens(&path).unwrap() else { panic!("expected a migration") };
        assert_eq!(token, "old-secret");
        let config = Config::load(&path).unwrap();
        assert_eq!(config.tokens.get(CLIENT).map(String::as_str), Some("old-secret"));
    }

    #[test]
    fn an_empty_tokens_table_is_refused_rather_than_doubled() {
        let text = "bind = \"127.0.0.1:7878\"\n\n[tokens]\n";
        let (_dir, path) = file(text);
        assert!(migrate_tokens(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn backups_never_overwrite_each_other() {
        let (_dir, path) = file("bind = \"127.0.0.1:7878\"\n");
        std::fs::write(backup_path(&path), "earlier").unwrap();
        let Migrated::Added { backup, .. } = migrate_tokens(&path).unwrap() else { panic!() };
        assert!(backup.to_string_lossy().ends_with(".bak-pre-tokens.1"));
        assert_eq!(std::fs::read_to_string(format!("{}.bak-pre-tokens", path.display())).unwrap(), "earlier");
    }
}
