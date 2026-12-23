//! Best-effort invalidation of Cursor Molten's on-disk `model-catalog.json`
//! cache when local BYOK models or picker settings change.
//!
//! Molten (`molten/dist/engine/engine.cjs`) persists the fetched
//! `AvailableModels` response with its fetch timestamp into
//! `model-catalog.json` (for example `~/.grok/build-desktop/model-catalog.json`)
//! and seeds its 10-minute in-memory cache from that file on startup. Removing
//! the validated cache file on catalog writes guarantees a restarted Agents
//! Window fetches the updated catalog immediately instead of displaying stale
//! models for up to 10 minutes.

use std::{
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
};

const MODEL_CATALOG_FILENAME: &str = "model-catalog.json";
const MOLTEN_DAEMON_DIR_ENV: &str = "MOLTEN_GLASS_DAEMON_DIR";
const MAX_BACKEND_SUBDIRS: usize = 64;
const HEADER_PEEK_BYTES: u64 = 512;
const CHANNEL_DIR_PREFIXES: [&str; 2] = [".molten-glass-", ".cursor-agents-"];

/// Removes validated Molten `model-catalog.json` cache files under the current
/// user's home directory (and optional `MOLTEN_GLASS_DAEMON_DIR` override).
///
/// Best-effort: never fails the caller's catalog mutation.
pub(crate) fn invalidate_molten_model_catalog_cache() {
    let env_dir = std::env::var_os(MOLTEN_DAEMON_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let home = dirs::home_dir();
    let removed = invalidate_molten_model_catalog_cache_with(home.as_deref(), env_dir.as_deref());
    if removed > 0 {
        tracing::info!(
            removed,
            "invalidated Molten on-disk model-catalog.json cache after local catalog update"
        );
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

fn invalidate_molten_model_catalog_cache_with(
    home: Option<&Path>,
    env_dir: Option<&Path>,
) -> usize {
    let mut roots = Vec::new();
    if let Some(dir) = env_dir.filter(|dir| dir.is_absolute() && is_real_dir(dir)) {
        roots.push(dir.to_path_buf());
        let build_desktop = dir.join("build-desktop");
        if is_real_dir(&build_desktop) {
            roots.push(build_desktop);
        }
    }
    if let Some(home) = home.filter(|home| home.is_absolute() && is_real_dir(home)) {
        let grok_dir = home.join(".grok");
        if is_real_dir(&grok_dir) {
            for subdir in ["build-desktop", "agent-host-daemon"] {
                let candidate = grok_dir.join(subdir);
                if is_real_dir(&candidate) {
                    roots.push(candidate);
                }
            }
        }
        for subdir in [".molten-glass", ".cursor-agents"] {
            let candidate = home.join(subdir);
            if is_real_dir(&candidate) {
                roots.push(candidate);
            }
        }
        collect_channel_variant_dirs(home, &mut roots);
    }
    roots.sort();
    roots.dedup();

    let mut removed = 0_usize;
    for root in roots {
        if !is_real_dir(&root) {
            continue;
        }
        if remove_validated_catalog_file(&root.join(MODEL_CATALOG_FILENAME)) {
            removed += 1;
        }
        removed += remove_backend_catalog_files(&root.join("backends"));
    }
    removed
}

fn collect_channel_variant_dirs(home: &Path, out: &mut Vec<PathBuf>) {
    if !is_real_dir(home) {
        return;
    }
    let Ok(entries) = fs::read_dir(home) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if CHANNEL_DIR_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            out.push(entry.path());
        }
    }
}

fn remove_backend_catalog_files(backends_dir: &Path) -> usize {
    if !is_real_dir(backends_dir) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(backends_dir) else {
        return 0;
    };
    let mut removed = 0_usize;
    for entry in entries.flatten().take(MAX_BACKEND_SUBDIRS) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        if remove_validated_catalog_file(&entry.path().join(MODEL_CATALOG_FILENAME)) {
            removed += 1;
        }
    }
    removed
}

fn remove_validated_catalog_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    if !looks_like_molten_catalog_cache(path) {
        tracing::debug!(
            path = %path.display(),
            "skipping model-catalog.json that does not match Molten cache header"
        );
        return false;
    }
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            tracing::warn!(
                %error,
                path = %path.display(),
                "could not remove Molten model-catalog.json cache"
            );
            false
        }
    }
}

fn looks_like_molten_catalog_cache(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file
        .take(HEADER_PEEK_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return false;
    }
    let header = match std::str::from_utf8(&bytes) {
        Ok(header) => header,
        Err(error)
            if error.error_len().is_none()
                && u64::try_from(bytes.len()).is_ok_and(|len| len == HEADER_PEEK_BYTES) =>
        {
            let Ok(prefix) = std::str::from_utf8(&bytes[..error.valid_up_to()]) else {
                return false;
            };
            prefix
        }
        Err(_) => return false,
    };
    let trimmed = header.trim_start();
    trimmed.starts_with('{') && trimmed.contains("\"version\"") && trimmed.contains("\"accounts\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_CACHE: &str =
        r#"{"version":1,"accounts":{"auth-1":{"slots":{"catalog":{"atMs":123,"value":{}}}}}}"#;

    #[test]
    fn removes_valid_molten_catalog_caches_across_standard_and_variant_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        let targets = [
            home.join(".grok/build-desktop/model-catalog.json"),
            home.join(".grok/agent-host-daemon/model-catalog.json"),
            home.join(".molten-glass/model-catalog.json"),
            home.join(".molten-glass-nightly/model-catalog.json"),
            home.join(".cursor-agents/backends/abc123/model-catalog.json"),
        ];
        for path in &targets {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, VALID_CACHE).unwrap();
        }
        let unrelated = home.join(".grok/build-desktop/other.json");
        fs::write(&unrelated, VALID_CACHE).unwrap();
        let non_cache = home.join(".cursor-agents/model-catalog.json");
        fs::write(&non_cache, r#"{"unrelated":true}"#).unwrap();

        let removed = invalidate_molten_model_catalog_cache_with(Some(home), None);
        assert_eq!(removed, targets.len());
        for path in &targets {
            assert!(!path.exists(), "expected {} to be removed", path.display());
        }
        assert!(unrelated.exists(), "sibling files must never be removed");
        assert!(
            non_cache.exists(),
            "non-Molten model-catalog.json must be left untouched"
        );
    }

    #[test]
    fn removes_cache_under_env_override_and_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let env_dir = dir.path().join("custom-daemon");
        let env_cache = env_dir.join("build-desktop/model-catalog.json");
        fs::create_dir_all(env_cache.parent().unwrap()).unwrap();
        fs::write(&env_cache, VALID_CACHE).unwrap();

        #[cfg(unix)]
        let real_outside = {
            let outside = dir.path().join("outside.json");
            fs::write(&outside, VALID_CACHE).unwrap();
            let link_dir = dir.path().join("home/.grok/build-desktop");
            fs::create_dir_all(&link_dir).unwrap();
            std::os::unix::fs::symlink(&outside, link_dir.join("model-catalog.json")).unwrap();
            outside
        };

        let removed = invalidate_molten_model_catalog_cache_with(
            Some(&dir.path().join("home")),
            Some(&env_dir),
        );
        assert_eq!(removed, 1);
        assert!(!env_cache.exists());
        #[cfg(unix)]
        assert!(
            real_outside.exists(),
            "symlinked model-catalog.json targets must never be deleted"
        );
    }

    #[test]
    fn removes_valid_cache_when_multibyte_utf8_straddles_header_peek_limit() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        for split_offset in [510_usize, 511_usize] {
            let prefix = r#"{"version":1,"accounts":{"auth-1":{"label":""#;
            let mut payload = String::from(prefix);
            payload.push_str(&"a".repeat(split_offset - prefix.len()));
            payload.push('中');
            payload.push_str(r#""}}}"#);
            assert!(
                !payload.is_char_boundary(512),
                "test fixture must split a multi-byte UTF-8 sequence across byte 512"
            );

            let target = home.join(".grok/build-desktop/model-catalog.json");
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, &payload).unwrap();

            let removed = invalidate_molten_model_catalog_cache_with(Some(home), None);
            assert_eq!(removed, 1);
            assert!(!target.exists());
        }
    }

    #[test]
    fn preserves_file_with_invalid_utf8_in_header_peek() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let target = home.join(".grok/build-desktop/model-catalog.json");
        fs::create_dir_all(target.parent().unwrap()).unwrap();

        let mut payload = br#"{"version":1,"accounts":{"auth-1":""#.to_vec();
        payload.extend_from_slice(&[0xff, 0xfe]);
        payload.extend_from_slice(br#""}}"#);
        fs::write(&target, &payload).unwrap();

        let removed = invalidate_molten_model_catalog_cache_with(Some(home), None);
        assert_eq!(removed, 0);
        assert!(target.exists());
    }

    #[test]
    fn ignores_relative_env_dir_override() {
        let dir = tempfile::tempdir().unwrap();
        let env_dir = dir.path().join("custom-daemon");
        let cache = env_dir.join("model-catalog.json");
        fs::create_dir_all(&env_dir).unwrap();
        fs::write(&cache, VALID_CACHE).unwrap();

        #[cfg(unix)]
        let relative_env = {
            use std::path::Component;
            let cwd = std::env::current_dir().unwrap();
            let depth = cwd
                .components()
                .filter(|comp| matches!(comp, Component::Normal(_)))
                .count();
            let mut rel = PathBuf::new();
            for _ in 0..depth {
                rel.push("..");
            }
            for comp in env_dir.components() {
                if let Component::Normal(part) = comp {
                    rel.push(part);
                }
            }
            assert!(!rel.is_absolute());
            assert!(rel.join(MODEL_CATALOG_FILENAME).is_file());
            rel
        };
        #[cfg(not(unix))]
        let relative_env = PathBuf::from("relative-molten-daemon");

        let removed = invalidate_molten_model_catalog_cache_with(None, Some(&relative_env));
        assert_eq!(removed, 0);
        assert!(cache.exists());
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinked_parent_directories_and_preserves_outside_targets() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        let outside_grok_cache = outside.join("grok/build-desktop/model-catalog.json");
        let outside_mg_cache = outside.join("molten/model-catalog.json");
        let outside_variant_cache = outside.join("nightly/model-catalog.json");
        let outside_env_bd_cache = outside.join("env-bd/model-catalog.json");
        for path in [
            &outside_grok_cache,
            &outside_mg_cache,
            &outside_variant_cache,
            &outside_env_bd_cache,
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, VALID_CACHE).unwrap();
        }

        let home = dir.path().join("home");
        fs::create_dir_all(&home).unwrap();
        symlink(outside.join("grok"), home.join(".grok")).unwrap();
        symlink(outside.join("molten"), home.join(".molten-glass")).unwrap();
        symlink(outside.join("nightly"), home.join(".molten-glass-nightly")).unwrap();

        let env_dir = dir.path().join("env");
        fs::create_dir_all(&env_dir).unwrap();
        symlink(outside.join("env-bd"), env_dir.join("build-desktop")).unwrap();

        let removed = invalidate_molten_model_catalog_cache_with(Some(&home), Some(&env_dir));
        assert_eq!(removed, 0);
        for path in [
            &outside_grok_cache,
            &outside_mg_cache,
            &outside_variant_cache,
            &outside_env_bd_cache,
        ] {
            assert!(
                path.exists(),
                "symlinked parent target {} must never be deleted",
                path.display()
            );
        }
    }
}
